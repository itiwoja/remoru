//! `ChatHandler` の統合テスト（外部 CLI 不要の `FakeHarness` を使用）。
//!
//! Issue #15 の受け入れ条件（ストリーミング・保存・中断・異常終了・ハーネス切替・切断再同期・再起動回復）を
//! WebSocket 経由でエンドツーエンドに検証する。

use std::collections::VecDeque;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use remoru_protocol::chat::{
    AiModel, ChatAbort, ChatChunk, ChatDone, ChatSend, ChatSendResponse, ChatStatus, HarnessStatus,
    ShellExec, ShellExit, Usage,
};
use remoru_protocol::conn::{ActiveRun, ClientOs, ConnHello, ConnResync, ConnWelcome, RunKind};
use remoru_protocol::hist::{HistKind, HistLoad, HistLoadResponse, HistMore, HistRole, HistStatus};
use remoru_protocol::repo::{RepoStatus, TreeDelete};
use remoru_protocol::{Envelope, ErrorCode, HarnessKind, PROTOCOL_VERSION, Part, ToolState};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

use crate::gateway::config::{GatewayConfig, WS_PATH};
use crate::gateway::token::{PairingToken, load_or_create_token};
use crate::gateway::web::TestAssets;
use crate::gateway::{GatewayState, HostInfoProvider, router};
use crate::gitops::GitOps;
use crate::harness::registry::HarnessRegistry;
use crate::harness::{
    AbortSignal, Harness, HarnessError, Run, RunDone, RunEvent, RunRequest, SigninBeginOutcome,
    abort_channel,
};
use crate::id::new_ulid;
use crate::session::{
    RuntimeHostInfo, build_dispatcher_with_harnesses, build_dispatcher_with_host_info,
    build_runtime_host_info_with_registry,
};
use crate::store::handle::StoreHandle;
use crate::store::model::{NewMessage, RepoRecord};

type WsClient =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// `FakeHarness` の 1 回の `start()` 内で順に実行するステップ。
enum FakeStep {
    Part(Part),
    SessionId(String),
    Done(RunDone),
    /// `AbortSignal::cancelled()` を待ち、中断観測を記録してから `Done(aborted)` を送る。
    WaitAbort,
    /// `AbortSignal::cancelled()` を待って `on_abort` を通知した後、`release` が通知されるまで完了を送らず待機する。
    WaitAbortThenRelease {
        on_abort: Arc<Notify>,
        release: Arc<Notify>,
        late_session_id: Option<String>,
    },
    /// テスト側から `Notify::notify_one()` されるまで待機する。
    WaitNotify(Arc<Notify>),
    /// `Done` を送らずに送信チャネルを閉じる（ストリーム途中切断）。
    DropStream,
}

/// `FakeHarness::start()` が即座に返すエラー種別。
enum FakeStartError {
    CliNotFound,
    NotSignedIn,
}

impl FakeStartError {
    fn into_harness_error(self) -> HarnessError {
        match self {
            Self::CliNotFound => HarnessError::CliNotFound {
                command: "fake".to_string(),
            },
            Self::NotSignedIn => HarnessError::NotSignedIn("偽ハーネス未サインイン".to_string()),
        }
    }
}

/// `FakeHarness::start()` 1 回分のシナリオ。
enum FakeRunPlan {
    Steps(Vec<FakeStep>),
    StartError(FakeStartError),
}

/// `FakeHarness::signin_status()` の応答モード。
#[derive(Clone)]
enum FakeSigninMode {
    SignedIn,
    SignedOut,
    Empty,
    NotSignedInError(String),
    Error(String),
    DelayedSignedIn {
        delay: Duration,
        started: Arc<Notify>,
    },
}

/// 外部 CLI を起動せずにイベントストリームと中断を再現するテスト用ハーネス。
struct FakeHarness {
    kind: HarnessKind,
    plans: Arc<Mutex<VecDeque<FakeRunPlan>>>,
    requests: Arc<Mutex<Vec<RunRequest>>>,
    abort_count: Arc<AtomicUsize>,
    signin_mode: Arc<Mutex<FakeSigninMode>>,
}

impl FakeHarness {
    fn new(kind: HarnessKind) -> Arc<Self> {
        Arc::new(Self {
            kind,
            plans: Arc::new(Mutex::new(VecDeque::new())),
            requests: Arc::new(Mutex::new(Vec::new())),
            abort_count: Arc::new(AtomicUsize::new(0)),
            signin_mode: Arc::new(Mutex::new(FakeSigninMode::SignedIn)),
        })
    }

    fn push_steps(&self, steps: Vec<FakeStep>) {
        self.plans
            .lock()
            .expect("plans mutex poisoned")
            .push_back(FakeRunPlan::Steps(steps));
    }

    fn push_start_error(&self, err: FakeStartError) {
        self.plans
            .lock()
            .expect("plans mutex poisoned")
            .push_back(FakeRunPlan::StartError(err));
    }

    fn set_signin_mode(&self, mode: FakeSigninMode) {
        *self.signin_mode.lock().expect("signin_mode mutex poisoned") = mode;
    }

    fn requests(&self) -> Vec<RunRequest> {
        self.requests
            .lock()
            .expect("requests mutex poisoned")
            .clone()
    }

    fn abort_count(&self) -> usize {
        self.abort_count.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Harness for FakeHarness {
    fn kind(&self) -> HarnessKind {
        self.kind
    }

    async fn models(&self) -> Result<Vec<AiModel>, HarnessError> {
        Ok(Vec::new())
    }

    async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError> {
        let mode = self
            .signin_mode
            .lock()
            .expect("signin_mode mutex poisoned")
            .clone();
        match mode {
            FakeSigninMode::SignedIn => Ok(vec![HarnessStatus {
                harness: self.kind,
                provider: None,
                signed_in: true,
            }]),
            FakeSigninMode::SignedOut => Ok(vec![HarnessStatus {
                harness: self.kind,
                provider: None,
                signed_in: false,
            }]),
            FakeSigninMode::Empty => Ok(Vec::new()),
            FakeSigninMode::NotSignedInError(msg) => Err(HarnessError::NotSignedIn(msg)),
            FakeSigninMode::Error(msg) => Err(HarnessError::Io(std::io::Error::other(msg))),
            FakeSigninMode::DelayedSignedIn { delay, started } => {
                started.notify_one();
                tokio::time::sleep(delay).await;
                Ok(vec![HarnessStatus {
                    harness: self.kind,
                    provider: None,
                    signed_in: true,
                }])
            }
        }
    }

    async fn signin_begin(
        &self,
        _provider: Option<&str>,
        _abort: AbortSignal,
    ) -> Result<SigninBeginOutcome, HarnessError> {
        Ok(SigninBeginOutcome::AlreadySignedIn)
    }

    async fn signin_token(
        &self,
        _provider: Option<&str>,
        _token: &str,
    ) -> Result<(), HarnessError> {
        Ok(())
    }

    async fn start(&self, req: RunRequest) -> Result<Run, HarnessError> {
        self.requests
            .lock()
            .expect("requests mutex poisoned")
            .push(req);

        let plan = self
            .plans
            .lock()
            .expect("plans mutex poisoned")
            .pop_front()
            .expect("FakeHarness にシナリオが積まれていません");

        let steps = match plan {
            FakeRunPlan::StartError(err) => return Err(err.into_harness_error()),
            FakeRunPlan::Steps(steps) => steps,
        };

        let (tx, rx) = mpsc::channel(64);
        let (abort_handle, mut abort_signal) = abort_channel();
        let abort_count = Arc::clone(&self.abort_count);

        tokio::spawn(async move {
            for step in steps {
                match step {
                    FakeStep::Part(part) => {
                        if tx.send(RunEvent::Part(part)).await.is_err() {
                            break;
                        }
                    }
                    FakeStep::SessionId(sid) => {
                        if tx.send(RunEvent::SessionId(sid)).await.is_err() {
                            break;
                        }
                    }
                    FakeStep::Done(done) => {
                        let _ = tx.send(RunEvent::Done(done)).await;
                        break;
                    }
                    FakeStep::WaitAbort => {
                        abort_signal.cancelled().await;
                        abort_count.fetch_add(1, Ordering::SeqCst);
                        let _ = tx.send(RunEvent::Done(RunDone::aborted(None))).await;
                        break;
                    }
                    FakeStep::WaitAbortThenRelease {
                        on_abort,
                        release,
                        late_session_id,
                    } => {
                        abort_signal.cancelled().await;
                        abort_count.fetch_add(1, Ordering::SeqCst);
                        on_abort.notify_one();
                        release.notified().await;
                        if let Some(sid) = late_session_id {
                            let _ = tx.send(RunEvent::SessionId(sid)).await;
                        }
                        let _ = tx.send(RunEvent::Done(RunDone::aborted(None))).await;
                        break;
                    }
                    FakeStep::WaitNotify(notify) => {
                        notify.notified().await;
                    }
                    FakeStep::DropStream => {
                        break;
                    }
                }
            }
        });

        Ok(Run::new(rx, abort_handle))
    }
}

/// WebSocket 経由で `ChatHandler` をテストするための統合ハーネス。
struct ChatTestHarness {
    root: Option<TempDir>,
    db_path: PathBuf,
    worktree_dir: PathBuf,
    session_id: String,
    token: PairingToken,
    addr: SocketAddr,
    store: StoreHandle,
    gateway: GatewayState,
    host_info: Arc<RuntimeHostInfo>,
    welcome: ConnWelcome,
    ws: WsClient,
    req_seq: AtomicU64,
    server_handle: tokio::task::JoinHandle<()>,
    dispatcher_handle: tokio::task::JoinHandle<()>,
}

impl ChatTestHarness {
    async fn start(harnesses: Vec<Arc<dyn Harness>>) -> Self {
        let root = TempDir::new().expect("一時ディレクトリの作成に失敗");
        let data_dir = root.path().join("data");
        let worktree_dir = root.path().join("wt-main");
        fs::create_dir_all(&data_dir).expect("data ディレクトリの作成に失敗");
        fs::create_dir_all(&worktree_dir).expect("worktree ディレクトリの作成に失敗");

        let db_path = data_dir.join("remoru.redb");
        let store = StoreHandle::open(&db_path)
            .await
            .expect("ストアのオープンに失敗");
        let token = load_or_create_token(&data_dir).expect("トークンの作成に失敗");

        let host_info =
            build_runtime_host_info_with_registry(HarnessRegistry::from_harnesses(harnesses));
        let (gateway, inbound_rx) = GatewayState::new(
            store.clone(),
            token.clone(),
            GatewayConfig::default(),
            Arc::clone(&host_info) as Arc<dyn HostInfoProvider>,
        );

        let repo_id = new_ulid();
        let session_id = new_ulid();
        store
            .put_repo(
                repo_id.clone(),
                RepoRecord {
                    name: "demo".to_string(),
                    remote_url: "https://example.com/demo.git".to_string(),
                    path: worktree_dir.to_string_lossy().to_string(),
                    default_harness: HarnessKind::Pi,
                    clone_state: RepoStatus::Ready,
                    created_at: 1,
                },
            )
            .await
            .expect("リポジトリ登録に失敗");
        store
            .create_worktree_with_session(
                repo_id,
                "main".to_string(),
                session_id.clone(),
                worktree_dir.to_string_lossy().to_string(),
                1,
            )
            .await
            .expect("ワークツリーとセッションの登録に失敗");

        let dispatcher =
            build_dispatcher_with_host_info(store.clone(), gateway.sender(), &host_info);
        let dispatcher_handle = tokio::spawn(dispatcher.run(inbound_rx));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("テスト用 TCP リスナーのバインドに失敗");
        let addr = listener.local_addr().expect("ローカルアドレス取得に失敗");
        let app = router(gateway.clone(), Arc::new(TestAssets));
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (ws, welcome) = connect_and_hello(addr, &token).await;

        Self {
            root: Some(root),
            db_path,
            worktree_dir,
            session_id,
            token,
            addr,
            store,
            gateway,
            host_info,
            welcome,
            ws,
            req_seq: AtomicU64::new(10),
            server_handle,
            dispatcher_handle,
        }
    }

    async fn send_req(&mut self, kind: &str, data: serde_json::Value) -> String {
        let n = self.req_seq.fetch_add(1, Ordering::Relaxed);
        let id = format!("c-{n:06}");
        send_envelope(&mut self.ws, &id, kind, data).await;
        id
    }

    async fn recv_matching(
        &mut self,
        wait: Duration,
        mut pred: impl FnMut(&Envelope) -> bool,
    ) -> Envelope {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !rem.is_zero(),
                "期待するメッセージの受信がタイムアウトしました"
            );
            let env = recv_envelope(&mut self.ws, rem).await;
            if pred(&env) {
                return env;
            }
        }
    }

    async fn send_chat(
        &mut self,
        harness: HarnessKind,
        model: &str,
        effort: Option<&str>,
        text: &str,
    ) -> Envelope {
        let req_id = self
            .send_req(
                "chat.send",
                serde_json::to_value(ChatSend {
                    session_id: self.session_id.clone(),
                    harness,
                    model: model.to_string(),
                    effort: effort.map(str::to_string),
                    text: text.to_string(),
                    rewind_from_seq: None,
                })
                .expect("ChatSend のシリアライズに失敗"),
            )
            .await;
        self.recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_id.as_str())
        })
        .await
    }

    async fn send_chat_ok(
        &mut self,
        harness: HarnessKind,
        model: &str,
        effort: Option<&str>,
        text: &str,
    ) -> ChatSendResponse {
        let reply = self.send_chat(harness, model, effort, text).await;
        assert!(
            reply.error.is_none(),
            "chat.send が失敗しました: {:?}",
            reply.error
        );
        serde_json::from_value(reply.data).expect("ChatSendResponse のデシリアライズに失敗")
    }

    async fn abort_chat_ok(&mut self, run_id: &str) {
        let req_id = self
            .send_req(
                "chat.abort",
                serde_json::to_value(ChatAbort {
                    run_id: run_id.to_string(),
                })
                .expect("ChatAbort のシリアライズに失敗"),
            )
            .await;
        let reply = self
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(
            reply.error.is_none(),
            "chat.abort が失敗しました: {:?}",
            reply.error
        );
    }

    async fn hist_load(&mut self) -> HistLoadResponse {
        let req_id = self
            .send_req(
                "hist.load",
                serde_json::to_value(HistLoad {
                    session_id: self.session_id.clone(),
                })
                .expect("HistLoad のシリアライズに失敗"),
            )
            .await;
        let reply = self
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(
            reply.error.is_none(),
            "hist.load が失敗しました: {:?}",
            reply.error
        );
        serde_json::from_value(reply.data).expect("HistLoadResponse のデシリアライズに失敗")
    }

    async fn disconnect(&mut self) {
        let _ = self.ws.close(None).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while self.gateway.connected_clients() > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "クライアント切断がゲートウェイに反映されませんでした"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn reconnect(&mut self) -> ConnWelcome {
        let (ws, welcome) = connect_and_hello(self.addr, &self.token).await;
        self.ws = ws;
        self.welcome = welcome.clone();
        welcome
    }

    /// サーバ・ディスパッチャ・ストアを閉じて、`TempDir` と DB パスだけを返す（再オープン検証用）。
    fn shutdown_keep_db(mut self) -> (TempDir, PathBuf, String) {
        let root = self.root.take().expect("TempDir が既に取得済みです");
        let db_path = self.db_path.clone();
        let session_id = self.session_id.clone();
        self.server_handle.abort();
        self.dispatcher_handle.abort();
        drop(self);
        (root, db_path, session_id)
    }
}

impl Drop for ChatTestHarness {
    fn drop(&mut self) {
        self.server_handle.abort();
        self.dispatcher_handle.abort();
    }
}

async fn connect_and_hello(addr: SocketAddr, token: &PairingToken) -> (WsClient, ConnWelcome) {
    let url = format!("ws://{addr}{WS_PATH}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("WebSocket 接続に失敗");
    let hello = Envelope {
        v: PROTOCOL_VERSION,
        id: "c-000001".to_string(),
        kind: "conn.hello".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::to_value(ConnHello {
            token: token.as_str().to_string(),
            client_version: "0.1.0".to_string(),
            client_os: ClientOs::Linux,
            user_agent: None,
        })
        .expect("ConnHello のシリアライズに失敗"),
        error: None,
    };
    ws.send(ClientMessage::Text(
        serde_json::to_string(&hello)
            .expect("hello JSON 化に失敗")
            .into(),
    ))
    .await
    .expect("conn.hello の送信に失敗");

    let welcome = loop {
        let env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        if env.kind == "conn.welcome" {
            assert!(
                env.error.is_none(),
                "conn.welcome にエラーが含まれています: {:?}",
                env.error
            );
            break serde_json::from_value::<ConnWelcome>(env.data)
                .expect("ConnWelcome のデシリアライズに失敗");
        }
    };

    (ws, welcome)
}

async fn send_envelope(ws: &mut WsClient, id: &str, kind: &str, data: serde_json::Value) {
    let env = Envelope {
        v: PROTOCOL_VERSION,
        id: id.to_string(),
        kind: kind.to_string(),
        r#ref: None,
        seq: None,
        data,
        error: None,
    };
    ws.send(ClientMessage::Text(
        serde_json::to_string(&env)
            .expect("Envelope の JSON 化に失敗")
            .into(),
    ))
    .await
    .expect("WebSocket 送信に失敗");
}

async fn recv_envelope(ws: &mut WsClient, wait: Duration) -> Envelope {
    let frame = timeout(wait, ws.next())
        .await
        .expect("WebSocket 受信がタイムアウトしました")
        .expect("WebSocket ストリームが閉じました")
        .expect("WebSocket 受信エラー");
    match frame {
        ClientMessage::Text(text) => {
            serde_json::from_str(&text).expect("Envelope のデシリアライズに失敗")
        }
        other => panic!("想定外のフレーム: {other:?}"),
    }
}

async fn reopen_store_with_retry(path: &Path) -> StoreHandle {
    // StoreHandle ドロップ後の専用書き込みスレッド終了とファイルロック解放を待つ
    let mut last_err = None;
    for _ in 0..50 {
        match StoreHandle::open(path).await {
            Ok(store) => return store,
            Err(err) => {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
    panic!("ストアの再オープンに失敗しました: {last_err:?}");
}

// =========================================================================
// A. ストリーミングと保存
// =========================================================================

#[tokio::test]
async fn chat_streaming_parts_order_tool_upsert_and_session_id() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    let expected_parts = vec![
        Part::Text {
            text: "こんにちは、".to_string(),
        },
        Part::Text {
            text: "世界".to_string(),
        },
        Part::Tool {
            tool_id: "tool-1".to_string(),
            name: "read".to_string(),
            summary: "src/main.rs を読み込み中".to_string(),
            state: ToolState::Running,
        },
        Part::Tool {
            tool_id: "tool-1".to_string(),
            name: "read".to_string(),
            summary: "src/main.rs を読んだ".to_string(),
            state: ToolState::Done,
        },
        Part::FileEdit {
            path: "src/main.rs".to_string(),
            added: 10,
            removed: 2,
        },
        Part::Text {
            text: "完了しました".to_string(),
        },
    ];
    let usage = Usage {
        input: 120,
        output: 45,
    };
    let mut steps = vec![FakeStep::SessionId("pi-conv-001".to_string())];
    steps.extend(expected_parts.iter().cloned().map(FakeStep::Part));
    steps.push(FakeStep::Done(RunDone::completed(Some(usage.clone()))));
    pi.push_steps(steps);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    let send_res = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", Some("high"), "実装して")
        .await;
    assert_eq!(send_res.run_id.len(), 26, "runId は ULID であるべき");
    assert!(send_res.harness_context_fresh);

    let mut received_parts = Vec::new();
    let done_env = loop {
        let env = recv_envelope(&mut h.ws, Duration::from_secs(5)).await;
        match env.kind.as_str() {
            "chat.chunk" => {
                assert!(env.seq.is_none(), "chat.chunk には seq を付けない");
                let chunk: ChatChunk =
                    serde_json::from_value(env.data).expect("ChatChunk のデシリアライズに失敗");
                assert_eq!(chunk.session_id, h.session_id);
                assert_eq!(chunk.run_id, send_res.run_id);
                received_parts.push(chunk.part);
            }
            "chat.done" => break env,
            _ => {}
        }
    };

    // 届いた順に chat.chunk が配信されていること
    assert_eq!(received_parts, expected_parts);

    // chat.done は ★ イベント（seq 付き）であること
    let done_seq = done_env
        .seq
        .expect("chat.done は ★ イベントとして seq が付くべき");
    let done: ChatDone =
        serde_json::from_value(done_env.data).expect("ChatDone のデシリアライズに失敗");
    assert_eq!(done.session_id, h.session_id);
    assert_eq!(done.run_id, send_res.run_id);
    assert_eq!(done.status, ChatStatus::Completed);
    assert!(done.error.is_none());
    assert_eq!(done.usage, Some(usage));
    assert!(!done.truncated);

    // ジャーナルに chat.done が記録されていること
    let journal = h.store.list_journal().await.expect("ジャーナル取得に失敗");
    let entry = journal
        .iter()
        .find(|j| j.seq == done_seq)
        .expect("chat.done がジャーナルに存在しません");
    assert_eq!(entry.record.event_type, "chat.done");

    // RunRequest に cwd・model・effort・text・session_id がそのまま渡っていること
    let reqs = pi.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].cwd, h.worktree_dir);
    assert_eq!(reqs[0].model, "gpt-5");
    assert_eq!(reqs[0].effort.as_deref(), Some("high"));
    assert_eq!(reqs[0].text, "実装して");
    assert_eq!(reqs[0].session_id, None);

    // RunEvent::SessionId が sess.harness_sessions に保存されていること
    let sess = h
        .store
        .find_session(h.session_id.clone())
        .await
        .expect("find_session に失敗")
        .expect("セッションが存在するはず");
    assert_eq!(
        sess.record.harness_session_id(HarnessKind::Pi),
        Some("pi-conv-001")
    );

    // hist.load の結果（新しい順：assistant → user）と parts[] を検証する
    let hist = h.hist_load().await;
    assert_eq!(hist.messages.len(), 2);

    let assistant = &hist.messages[0];
    let user = &hist.messages[1];

    assert_eq!(user.role, HistRole::User);
    assert_eq!(user.kind, HistKind::Chat);
    assert_eq!(user.content, "実装して");
    assert_eq!(user.harness, Some(HarnessKind::Pi));
    assert_eq!(user.model.as_deref(), Some("gpt-5"));
    assert_eq!(user.effort.as_deref(), Some("high"));
    assert_eq!(user.status, HistStatus::Complete);
    assert_eq!(user.parts, None);

    assert_eq!(assistant.role, HistRole::Assistant);
    assert_eq!(assistant.kind, HistKind::Chat);
    assert_eq!(assistant.harness, Some(HarnessKind::Pi));
    assert_eq!(assistant.model.as_deref(), Some("gpt-5"));
    assert_eq!(assistant.effort.as_deref(), Some("high"));
    assert_eq!(assistant.status, HistStatus::Complete);

    // 連続 text は連結され、同一 toolId は上書きされてパート数が増えず、text → tool → file_edit → text の順が保たれること
    assert_eq!(
        assistant.parts,
        Some(vec![
            Part::Text {
                text: "こんにちは、世界".to_string(),
            },
            Part::Tool {
                tool_id: "tool-1".to_string(),
                name: "read".to_string(),
                summary: "src/main.rs を読んだ".to_string(),
                state: ToolState::Done,
            },
            Part::FileEdit {
                path: "src/main.rs".to_string(),
                added: 10,
                removed: 2,
            },
            Part::Text {
                text: "完了しました".to_string(),
            },
        ])
    );
}

#[tokio::test]
async fn chat_text_chunks_batched_every_500ms_during_run() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    let gate = Arc::new(Notify::new());
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "前半1-".to_string(),
        }),
        FakeStep::Part(Part::Text {
            text: "前半2".to_string(),
        }),
        FakeStep::WaitNotify(Arc::clone(&gate)),
        FakeStep::Part(Part::Text {
            text: "後半1-".to_string(),
        }),
        FakeStep::Part(Part::Text {
            text: "後半2".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;
    let send_res = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "まとめて保存テスト")
        .await;

    // 前半の 2 チャンクが個別に chat.chunk として届くこと
    let mut first_batch = Vec::new();
    while first_batch.len() < 2 {
        let env = h
            .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.chunk")
            .await;
        let chunk: ChatChunk =
            serde_json::from_value(env.data).expect("ChatChunk のデシリアライズに失敗");
        assert_eq!(chunk.run_id, send_res.run_id);
        first_batch.push(chunk.part);
    }
    assert_eq!(
        first_batch,
        vec![
            Part::Text {
                text: "前半1-".to_string()
            },
            Part::Text {
                text: "前半2".to_string()
            },
        ]
    );

    // 500ms フラッシュ間隔の経過を待つと、完了前でも 1 パートへまとめてストア保存されていること。
    // CI の遅いマシンでも揺れないよう、決まった時間だけ待つのではなく、保存されるまで最大 3 秒確かめ直す
    let expected = Some(vec![Part::Text {
        text: "前半1-前半2".to_string(),
    }]);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mid_hist = loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let hist = h.hist_load().await;
        if hist.messages[0].parts == expected || tokio::time::Instant::now() >= deadline {
            break hist;
        }
    };
    let mid_assistant = &mid_hist.messages[0];
    assert_eq!(mid_assistant.role, HistRole::Assistant);
    assert_eq!(mid_assistant.status, HistStatus::Running);
    assert_eq!(mid_assistant.parts, expected);

    // 後半を流して完了させる
    gate.notify_one();
    let done_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    let done: ChatDone =
        serde_json::from_value(done_env.data).expect("ChatDone のデシリアライズに失敗");
    assert_eq!(done.status, ChatStatus::Completed);

    // 完了後は前半 1 パート + 後半 1 パートの計 2 パートにまとまっていること
    let final_hist = h.hist_load().await;
    let final_assistant = &final_hist.messages[0];
    assert_eq!(final_assistant.status, HistStatus::Complete);
    assert_eq!(
        final_assistant.parts,
        Some(vec![
            Part::Text {
                text: "前半1-前半2".to_string(),
            },
            Part::Text {
                text: "後半1-後半2".to_string(),
            },
        ])
    );
}

// =========================================================================
// B. 中断
// =========================================================================

#[tokio::test]
async fn chat_abort_propagates_to_harness_preserves_partial_parts_and_handles_unknown_or_finished()
{
    let pi = FakeHarness::new(HarnessKind::Pi);
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "途中までの回答".to_string(),
        }),
        FakeStep::WaitAbort,
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;
    let send_res = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "長い処理")
        .await;

    // 最初のチャンクが届くのを待つ（WaitAbort に到達していることを保証）
    let first_chunk_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.chunk")
        .await;
    let first_chunk: ChatChunk =
        serde_json::from_value(first_chunk_env.data).expect("ChatChunk のデシリアライズに失敗");
    assert_eq!(
        first_chunk.part,
        Part::Text {
            text: "途中までの回答".to_string()
        }
    );

    // chat.abort を送る
    h.abort_chat_ok(&send_res.run_id).await;

    // chat.done(aborted) が ★ イベントとして届くこと
    let done_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    assert!(done_env.seq.is_some());
    let done: ChatDone =
        serde_json::from_value(done_env.data).expect("ChatDone のデシリアライズに失敗");
    assert_eq!(done.run_id, send_res.run_id);
    assert_eq!(done.status, ChatStatus::Aborted);
    assert!(done.error.is_none());

    // ハーネスの AbortSignal まで中断が伝わっていること
    assert_eq!(pi.abort_count(), 1);

    // 履歴の assistant メッセージが interrupted で、途中までのパートが残っていること
    let hist = h.hist_load().await;
    let assistant = &hist.messages[0];
    assert_eq!(assistant.role, HistRole::Assistant);
    assert_eq!(assistant.status, HistStatus::Interrupted);
    assert_eq!(
        assistant.parts,
        Some(vec![Part::Text {
            text: "途中までの回答".to_string(),
        }])
    );

    // 完了済みの runId に対する chat.abort も成功応答（error: null）
    h.abort_chat_ok(&send_res.run_id).await;

    // 未知の runId に対する chat.abort も成功応答（error: null）
    h.abort_chat_ok("01UNKNOWNRUNID000000000000").await;
}

#[tokio::test]
async fn tree_delete_aborts_running_chat_before_removing_session() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "削除前に動いていた応答".to_string(),
        }),
        FakeStep::WaitAbort,
    ]);

    let root = TempDir::new().expect("一時ディレクトリの作成に失敗");
    let data_dir = root.path().join("data");
    let repos_root = root.path().join("repos");
    fs::create_dir_all(&data_dir).expect("data ディレクトリ作成に失敗");
    fs::create_dir_all(&repos_root).expect("repos_root 作成に失敗");

    let repo_id = new_ulid();
    let session_id = new_ulid();
    // main_path は実体を作らず、git CLI を使わずにワークツリー削除だけを通す
    let main_path = repos_root.join(&repo_id).join("main");
    let wt_path = repos_root.join(&repo_id).join("wt-feat");
    fs::create_dir_all(&wt_path).expect("ワークツリーディレクトリ作成に失敗");

    let db_path = data_dir.join("remoru.redb");
    let store = StoreHandle::open(&db_path)
        .await
        .expect("ストアのオープンに失敗");
    let token = load_or_create_token(&data_dir).expect("トークンの作成に失敗");
    let (gateway, inbound_rx) =
        GatewayState::with_default_info(store.clone(), token.clone(), GatewayConfig::default());

    store
        .put_repo(
            repo_id.clone(),
            RepoRecord {
                name: "demo".to_string(),
                remote_url: "https://example.com/demo.git".to_string(),
                path: main_path.to_string_lossy().to_string(),
                default_harness: HarnessKind::Pi,
                clone_state: RepoStatus::Ready,
                created_at: 1,
            },
        )
        .await
        .expect("リポジトリ登録に失敗");
    store
        .create_worktree_with_session(
            repo_id,
            "feat/chat".to_string(),
            session_id.clone(),
            wt_path.to_string_lossy().to_string(),
            1,
        )
        .await
        .expect("ワークツリーとセッションの登録に失敗");

    let gitops = Arc::new(GitOps::with_repos_root(store.clone(), repos_root));
    let dispatcher = build_dispatcher_with_harnesses(
        store.clone(),
        gateway.sender(),
        gitops,
        vec![Arc::clone(&pi) as Arc<dyn Harness>],
    );
    let dispatcher_handle = tokio::spawn(dispatcher.run(inbound_rx));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("TCP リスナーのバインドに失敗");
    let addr = listener.local_addr().expect("ローカルアドレス取得に失敗");
    let app = router(gateway.clone(), Arc::new(TestAssets));
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (mut ws, _welcome) = connect_and_hello(addr, &token).await;

    // chat.send を開始
    send_envelope(
        &mut ws,
        "c-000010",
        "chat.send",
        serde_json::to_value(ChatSend {
            session_id: session_id.clone(),
            harness: HarnessKind::Pi,
            model: "gpt-5".to_string(),
            effort: None,
            text: "削除テスト".to_string(),
            rewind_from_seq: None,
        })
        .expect("ChatSend のシリアライズに失敗"),
    )
    .await;

    let send_reply = loop {
        let env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        if env.r#ref.as_deref() == Some("c-000010") {
            break env;
        }
    };
    assert!(send_reply.error.is_none());
    let send_res: ChatSendResponse =
        serde_json::from_value(send_reply.data).expect("ChatSendResponse のデシリアライズに失敗");

    // 実行が始まったこと（最初の chunk）を確認する
    loop {
        let env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        if env.kind == "chat.chunk" {
            break;
        }
    }

    // tree.delete を送り、削除完了の応答より前に chat.done(aborted) が出ることを確かめる
    send_envelope(
        &mut ws,
        "c-000011",
        "tree.delete",
        serde_json::to_value(TreeDelete {
            session_id: session_id.clone(),
        })
        .expect("TreeDelete のシリアライズに失敗"),
    )
    .await;

    let mut aborted_done_before_delete: Option<ChatDone> = None;
    let delete_reply = loop {
        let env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        if env.kind == "chat.done" {
            assert!(env.seq.is_some());
            let done: ChatDone =
                serde_json::from_value(env.data).expect("ChatDone のデシリアライズに失敗");
            aborted_done_before_delete = Some(done);
        } else if env.r#ref.as_deref() == Some("c-000011") {
            break env;
        }
    };

    assert!(
        delete_reply.error.is_none(),
        "tree.delete が失敗しました: {:?}",
        delete_reply.error
    );
    let done = aborted_done_before_delete
        .expect("tree.delete の完了応答より前に chat.done(aborted) が届くべき");
    assert_eq!(done.run_id, send_res.run_id);
    assert_eq!(done.status, ChatStatus::Aborted);
    assert_eq!(pi.abort_count(), 1);
    assert!(!wt_path.exists(), "ワークツリー実体が削除されていること");
    assert!(
        store
            .find_session(session_id)
            .await
            .expect("find_session に失敗")
            .is_none(),
        "セッションが DB から削除されていること"
    );

    server_handle.abort();
    dispatcher_handle.abort();
}

#[tokio::test]
async fn tree_delete_during_delayed_signin_serializes_with_chat_send_without_blocking_chat_abort() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    let signin_started = Arc::new(Notify::new());
    pi.set_signin_mode(FakeSigninMode::DelayedSignedIn {
        delay: Duration::from_millis(200),
        started: Arc::clone(&signin_started),
    });
    pi.push_steps(vec![FakeStep::WaitAbort]);

    let root = TempDir::new().expect("一時ディレクトリの作成に失敗");
    let data_dir = root.path().join("data");
    let repos_root = root.path().join("repos");
    fs::create_dir_all(&data_dir).expect("data ディレクトリ作成に失敗");
    fs::create_dir_all(&repos_root).expect("repos_root 作成に失敗");

    let repo_id = new_ulid();
    let session_id = new_ulid();
    let main_path = repos_root.join(&repo_id).join("main");
    let wt_path = repos_root.join(&repo_id).join("wt-serial");
    fs::create_dir_all(&wt_path).expect("ワークツリーディレクトリ作成に失敗");

    let db_path = data_dir.join("remoru.redb");
    let store = StoreHandle::open(&db_path)
        .await
        .expect("ストアのオープンに失敗");
    let token = load_or_create_token(&data_dir).expect("トークンの作成に失敗");
    let host_info = build_runtime_host_info_with_registry(HarnessRegistry::from_harnesses(vec![
        Arc::clone(&pi) as Arc<dyn Harness>,
    ]));
    let (gateway, inbound_rx) = GatewayState::new(
        store.clone(),
        token.clone(),
        GatewayConfig::default(),
        Arc::clone(&host_info) as Arc<dyn HostInfoProvider>,
    );

    store
        .put_repo(
            repo_id.clone(),
            RepoRecord {
                name: "demo".to_string(),
                remote_url: "https://example.com/demo.git".to_string(),
                path: main_path.to_string_lossy().to_string(),
                default_harness: HarnessKind::Pi,
                clone_state: RepoStatus::Ready,
                created_at: 1,
            },
        )
        .await
        .expect("リポジトリ登録に失敗");
    store
        .create_worktree_with_session(
            repo_id,
            "feat/serial".to_string(),
            session_id.clone(),
            wt_path.to_string_lossy().to_string(),
            1,
        )
        .await
        .expect("ワークツリーとセッションの登録に失敗");

    let gitops = Arc::new(GitOps::with_repos_root(store.clone(), repos_root));
    let ai_handler = Arc::new(crate::session::ai::AiHandler::new(
        host_info.registry.clone(),
    ));
    let dispatcher = crate::session::build_dispatcher_with_all_handlers(
        store.clone(),
        gateway.sender(),
        Arc::clone(&host_info.shell_handler),
        Arc::clone(&host_info.chat_handler),
        ai_handler,
        gitops,
    );
    let dispatcher_handle = tokio::spawn(dispatcher.run(inbound_rx));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("TCP リスナーのバインドに失敗");
    let addr = listener.local_addr().expect("ローカルアドレス取得に失敗");
    let app = router(gateway.clone(), Arc::new(TestAssets));
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (mut ws, _welcome) = connect_and_hello(addr, &token).await;

    // 1. signin_status() が 200ms 遅延する chat.send を送信し、受付中に入ったことを確認する
    send_envelope(
        &mut ws,
        "c-000010",
        "chat.send",
        serde_json::to_value(ChatSend {
            session_id: session_id.clone(),
            harness: HarnessKind::Pi,
            model: "gpt-5".to_string(),
            effort: None,
            text: "遅延受付テスト".to_string(),
            rewind_from_seq: None,
        })
        .expect("ChatSend のシリアライズに失敗"),
    )
    .await;
    timeout(Duration::from_secs(5), signin_started.notified())
        .await
        .expect("signin_status の開始通知がタイムアウトしました");

    // 2. chat.send の受付中に同じセッションへ tree.delete を送り、直後に chat.abort も送る
    send_envelope(
        &mut ws,
        "c-000011",
        "tree.delete",
        serde_json::to_value(TreeDelete {
            session_id: session_id.clone(),
        })
        .expect("TreeDelete のシリアライズに失敗"),
    )
    .await;
    send_envelope(
        &mut ws,
        "c-000012",
        "chat.abort",
        serde_json::to_value(ChatAbort {
            run_id: "01NONSERIALCHECK0000000000".to_string(),
        })
        .expect("ChatAbort のシリアライズに失敗"),
    )
    .await;

    let mut abort_replied = false;
    let mut abort_replied_before_send = false;
    let mut send_reply: Option<ChatSendResponse> = None;
    let mut done_before_delete: Option<ChatDone> = None;

    let delete_reply = loop {
        let env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        if env.r#ref.as_deref() == Some("c-000012") {
            assert!(
                env.error.is_none(),
                "chat.abort が失敗しました: {:?}",
                env.error
            );
            abort_replied = true;
            abort_replied_before_send = send_reply.is_none();
        } else if env.r#ref.as_deref() == Some("c-000010") {
            assert!(
                env.error.is_none(),
                "chat.send が失敗しました: {:?}",
                env.error
            );
            send_reply = Some(
                serde_json::from_value(env.data).expect("ChatSendResponse のデシリアライズに失敗"),
            );
        } else if env.kind == "chat.done" {
            assert!(env.seq.is_some(), "chat.done は seq 付きであるべき");
            done_before_delete =
                Some(serde_json::from_value(env.data).expect("ChatDone のデシリアライズに失敗"));
        } else if env.r#ref.as_deref() == Some("c-000011") {
            break env;
        }
    };

    assert!(abort_replied, "chat.abort の応答が届くべき");
    assert!(
        abort_replied_before_send,
        "chat.send が専用キューで待機中でも chat.abort は non-serial として先に完了するべき"
    );
    assert!(
        delete_reply.error.is_none(),
        "tree.delete が失敗しました: {:?}",
        delete_reply.error
    );
    let send_res = send_reply.expect("tree.delete の前に chat.send の応答が届くべき");
    let done =
        done_before_delete.expect("tree.delete の完了応答より前に chat.done(aborted) が届くべき");
    assert_eq!(done.run_id, send_res.run_id);
    assert_eq!(done.status, ChatStatus::Aborted);
    assert_eq!(pi.abort_count(), 1);
    assert!(
        host_info.active_runs().await.is_empty(),
        "削除完了後に実行が取り残されていないこと"
    );
    assert!(!wt_path.exists(), "ワークツリー実体が削除されていること");
    assert!(
        store
            .find_session(session_id.clone())
            .await
            .expect("find_session に失敗")
            .is_none(),
        "セッションが DB から削除されていること"
    );

    // 3. 削除済みのセッションへ chat.send を送ると NOT_FOUND になること
    send_envelope(
        &mut ws,
        "c-000013",
        "chat.send",
        serde_json::to_value(ChatSend {
            session_id,
            harness: HarnessKind::Pi,
            model: "gpt-5".to_string(),
            effort: None,
            text: "削除後の送信".to_string(),
            rewind_from_seq: None,
        })
        .expect("ChatSend のシリアライズに失敗"),
    )
    .await;
    let after_delete_reply = loop {
        let env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        if env.r#ref.as_deref() == Some("c-000013") {
            break env;
        }
    };
    assert_eq!(
        after_delete_reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::NotFound)
    );

    server_handle.abort();
    dispatcher_handle.abort();
}

// =========================================================================
// C. 異常終了
// =========================================================================

#[tokio::test]
async fn chat_abnormal_endings_all_three_patterns_save_partial_and_do_not_retry() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    // パターン 1: RunEvent::Done(failed)
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "失敗前の本文1".to_string(),
        }),
        FakeStep::Done(RunDone::failed(
            ErrorCode::HarnessUnavailable,
            "ハーネスが異常終了しました",
            None,
        )),
    ]);
    // パターン 2: ストリーム途中切断（Done なしで drop）
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "切断前の本文2".to_string(),
        }),
        FakeStep::DropStream,
    ]);
    // パターン 3a: start() が CliNotFound エラーを返す
    pi.push_start_error(FakeStartError::CliNotFound);
    // パターン 3b: start() が NotSignedIn エラーを返す
    pi.push_start_error(FakeStartError::NotSignedIn);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    // --- パターン 1: Done(failed) ---
    let res1 = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "パターン1")
        .await;
    let done1_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    assert!(done1_env.seq.is_some());
    let done1: ChatDone =
        serde_json::from_value(done1_env.data).expect("ChatDone のデシリアライズに失敗");
    assert_eq!(done1.run_id, res1.run_id);
    assert_eq!(done1.status, ChatStatus::Failed);
    assert_eq!(
        done1.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
    let hist1 = h.hist_load().await;
    assert_eq!(hist1.messages[0].status, HistStatus::Failed);
    assert_eq!(
        hist1.messages[0].parts,
        Some(vec![Part::Text {
            text: "失敗前の本文1".to_string()
        }])
    );
    assert_eq!(pi.requests().len(), 1, "自動再送されないこと");

    // --- パターン 2: ストリーム途中切断（DropStream） ---
    let res2 = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "パターン2")
        .await;
    let done2_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    assert!(done2_env.seq.is_some());
    let done2: ChatDone =
        serde_json::from_value(done2_env.data).expect("ChatDone のデシリアライズに失敗");
    assert_eq!(done2.run_id, res2.run_id);
    assert_eq!(done2.status, ChatStatus::Failed);
    assert_eq!(
        done2.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
    let hist2 = h.hist_load().await;
    assert_eq!(hist2.messages[0].status, HistStatus::Failed);
    assert_eq!(
        hist2.messages[0].parts,
        Some(vec![Part::Text {
            text: "切断前の本文2".to_string()
        }])
    );
    assert_eq!(pi.requests().len(), 2, "自動再起動・再送されないこと");

    // --- パターン 3a: start() の Err(CliNotFound) ---
    let res3a = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "パターン3a")
        .await;
    let done3a_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    assert!(done3a_env.seq.is_some());
    let done3a: ChatDone =
        serde_json::from_value(done3a_env.data).expect("ChatDone のデシリアライズに失敗");
    assert_eq!(done3a.run_id, res3a.run_id);
    assert_eq!(done3a.status, ChatStatus::Failed);
    assert_eq!(
        done3a.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
    let hist3a = h.hist_load().await;
    assert_eq!(hist3a.messages[0].status, HistStatus::Failed);
    assert_eq!(hist3a.messages[0].parts, Some(Vec::new()));
    assert_eq!(pi.requests().len(), 3, "自動再起動・再送されないこと");

    // --- パターン 3b: start() の Err(NotSignedIn) ---
    let res3b = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "パターン3b")
        .await;
    let done3b_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    assert!(done3b_env.seq.is_some());
    let done3b: ChatDone =
        serde_json::from_value(done3b_env.data).expect("ChatDone のデシリアライズに失敗");
    assert_eq!(done3b.run_id, res3b.run_id);
    assert_eq!(done3b.status, ChatStatus::Failed);
    assert_eq!(
        done3b.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessNotSignedIn)
    );
    let hist3b = h.hist_load().await;
    assert_eq!(hist3b.messages[0].status, HistStatus::Failed);
    assert_eq!(pi.requests().len(), 4, "自動再起動・再送されないこと");
}

#[tokio::test]
async fn chat_send_rejects_not_signed_in_unavailable_and_unregistered_without_history() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    // Pi だけを登録（OpenCode は未登録）
    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    // 1. signin_status() が全件 false → HARNESS_NOT_SIGNED_IN、履歴は 0 件のまま
    pi.set_signin_mode(FakeSigninMode::SignedOut);
    let reply_signed_out = h
        .send_chat(HarnessKind::Pi, "gpt-5", None, "未ログイン1")
        .await;
    assert_eq!(
        reply_signed_out.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessNotSignedIn)
    );
    assert!(h.hist_load().await.messages.is_empty());
    assert!(pi.requests().is_empty());

    // 2. signin_status() が空ベクタ → HARNESS_NOT_SIGNED_IN、履歴は 0 件のまま
    pi.set_signin_mode(FakeSigninMode::Empty);
    let reply_empty = h
        .send_chat(HarnessKind::Pi, "gpt-5", None, "未ログイン2")
        .await;
    assert_eq!(
        reply_empty.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessNotSignedIn)
    );
    assert!(h.hist_load().await.messages.is_empty());
    assert!(pi.requests().is_empty());

    // 3. signin_status() が Err → HARNESS_UNAVAILABLE、履歴は 0 件のまま
    pi.set_signin_mode(FakeSigninMode::Error("auth check io error".to_string()));
    let reply_err = h
        .send_chat(HarnessKind::Pi, "gpt-5", None, "状態取得失敗")
        .await;
    assert_eq!(
        reply_err.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
    assert!(h.hist_load().await.messages.is_empty());
    assert!(pi.requests().is_empty());

    // 4. 未登録ハーネス → HARNESS_UNAVAILABLE、履歴は 0 件のまま
    let reply_unregistered = h
        .send_chat(HarnessKind::Opencode, "some-model", None, "未登録ハーネス")
        .await;
    assert_eq!(
        reply_unregistered.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
    assert!(h.hist_load().await.messages.is_empty());
}

#[tokio::test]
async fn chat_send_maps_signin_status_not_signed_in_error_without_history() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    pi.set_signin_mode(FakeSigninMode::NotSignedInError(
        "認証トークンが失効しています".to_string(),
    ));
    let reply = h
        .send_chat(HarnessKind::Pi, "gpt-5", None, "未サインインエラー")
        .await;
    assert_eq!(
        reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessNotSignedIn)
    );
    assert!(h.hist_load().await.messages.is_empty());
    assert!(pi.requests().is_empty());
}

// =========================================================================
// D. ハーネス切り替え
// =========================================================================

#[tokio::test]
async fn chat_harness_switching_context_fresh_and_session_persistence() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    let claude = FakeHarness::new(HarnessKind::ClaudeCode);

    // 1 回目 (Pi)
    pi.push_steps(vec![
        FakeStep::SessionId("pi-sess-100".to_string()),
        FakeStep::Part(Part::Text {
            text: "Pi 1回目".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    // 2 回目 (Pi)
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "Pi 2回目".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    // 3 回目 (Claude Code へ切替)
    claude.push_steps(vec![
        FakeStep::SessionId("claude-sess-200".to_string()),
        FakeStep::Part(Part::Text {
            text: "Claude 1回目".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    // 4 回目 (Claude Code 継続)
    claude.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "Claude 2回目".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![
        Arc::clone(&pi) as Arc<dyn Harness>,
        Arc::clone(&claude) as Arc<dyn Harness>,
    ])
    .await;

    // 1 回目 (Pi): 初回なので fresh = true, session_id = None
    let r1 = h
        .send_chat_ok(HarnessKind::Pi, "pi-model", None, "1回目")
        .await;
    assert!(r1.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // 2 回目 (Pi): 同一ハーネス 2 回目なので fresh = false, 前回の会話 ID が渡る
    let r2 = h
        .send_chat_ok(HarnessKind::Pi, "pi-model", None, "2回目")
        .await;
    assert!(!r2.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // 3 回目 (Claude Code): 別ハーネスなので fresh = true, session_id = None
    let r3 = h
        .send_chat_ok(
            HarnessKind::ClaudeCode,
            "claude-opus",
            Some("medium"),
            "3回目",
        )
        .await;
    assert!(r3.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // 4 回目 (Claude Code): 2 回目なので fresh = false, Claude の会話 ID が渡る
    let r4 = h
        .send_chat_ok(HarnessKind::ClaudeCode, "claude-opus", None, "4回目")
        .await;
    assert!(!r4.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    let pi_reqs = pi.requests();
    assert_eq!(pi_reqs.len(), 2);
    assert_eq!(pi_reqs[0].session_id, None);
    assert_eq!(pi_reqs[1].session_id.as_deref(), Some("pi-sess-100"));

    let claude_reqs = claude.requests();
    assert_eq!(claude_reqs.len(), 2);
    assert_eq!(claude_reqs[0].session_id, None);
    assert_eq!(
        claude_reqs[1].session_id.as_deref(),
        Some("claude-sess-200")
    );

    // StoreHandle を開き直しても harness_sessions が残っていること
    let (_root, db_path, session_id) = h.shutdown_keep_db();
    let reopened = reopen_store_with_retry(&db_path).await;
    let sess = reopened
        .find_session(session_id)
        .await
        .expect("再オープン後の find_session に失敗")
        .expect("セッションが残っているはず");
    assert_eq!(
        sess.record.harness_session_id(HarnessKind::Pi),
        Some("pi-sess-100")
    );
    assert_eq!(
        sess.record.harness_session_id(HarnessKind::ClaudeCode),
        Some("claude-sess-200")
    );
}

// =========================================================================
// E. 切断・再起動
// =========================================================================

#[tokio::test]
async fn chat_disconnect_resync_chunks_and_done_and_welcome_active_runs() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    let claude = FakeHarness::new(HarnessKind::ClaudeCode);

    let after_disconnect = Arc::new(Notify::new());
    let allow_finish = Arc::new(Notify::new());
    let sync_file = Part::FileEdit {
        path: "mid.rs".to_string(),
        added: 2,
        removed: 1,
    };
    let usage = Usage {
        input: 50,
        output: 10,
    };
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "切断前".to_string(),
        }),
        FakeStep::WaitNotify(Arc::clone(&after_disconnect)),
        FakeStep::Part(Part::Text {
            text: "切断中".to_string(),
        }),
        FakeStep::Part(sync_file.clone()),
        FakeStep::WaitNotify(Arc::clone(&allow_finish)),
        FakeStep::Part(Part::Text {
            text: "再接続後".to_string(),
        }),
        FakeStep::Done(RunDone::completed(Some(usage.clone()))),
    ]);

    let mut h = ChatTestHarness::start(vec![
        Arc::clone(&pi) as Arc<dyn Harness>,
        Arc::clone(&claude) as Arc<dyn Harness>,
    ])
    .await;

    // 初期 welcome の capabilities にレジストリのハーネスが載っていること
    assert_eq!(
        h.welcome.capabilities,
        vec![HarnessKind::Pi, HarnessKind::ClaudeCode]
    );
    assert!(h.welcome.active_runs.is_empty());

    let last_seq = h.welcome.current_seq;
    let send_res = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "切断再同期テスト")
        .await;

    // 切断前のチャンクを受信する
    let first_chunk_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.chunk")
        .await;
    let first_chunk: ChatChunk =
        serde_json::from_value(first_chunk_env.data).expect("ChatChunk のデシリアライズに失敗");
    assert_eq!(
        first_chunk.part,
        Part::Text {
            text: "切断前".to_string()
        }
    );

    let page = h
        .store
        .list_messages_latest(h.session_id.clone(), 10)
        .await
        .expect("list_messages_latest に失敗");
    let assistant_seq = page
        .messages
        .iter()
        .find(|m| m.role == HistRole::Assistant)
        .expect("assistant メッセージが見つかりません")
        .seq;

    // 1. 実行途中でクライアントを切断し、切断中に chunk を進める
    h.disconnect().await;
    after_disconnect.notify_one();

    // FileEdit は send_chat_chunk の直後にストアへ保存されるので、それで貯め反映を確実に待つ
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let parts = h
            .store
            .list_parts(h.session_id.clone(), assistant_seq)
            .await
            .expect("list_parts に失敗");
        if parts.iter().any(|p| p.part == sync_file) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "切断中に進んだパートがストアに保存されませんでした"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 2. 実行中のまま再接続：conn.welcome.activeRuns に kind: "chat" が載ること
    let welcome_mid = h.reconnect().await;
    assert_eq!(
        welcome_mid.capabilities,
        vec![HarnessKind::Pi, HarnessKind::ClaudeCode]
    );
    assert_eq!(
        welcome_mid.active_runs,
        vec![ActiveRun {
            run_id: send_res.run_id.clone(),
            session_id: h.session_id.clone(),
            kind: RunKind::Chat,
        }]
    );

    // conn.resync で貯めていた chat.chunk の続きが届くこと
    let resync1_id = h
        .send_req(
            "conn.resync",
            serde_json::to_value(ConnResync { last_seq }).expect("ConnResync のシリアライズに失敗"),
        )
        .await;
    let resync1_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(resync1_id.as_str())
        })
        .await;
    assert!(resync1_reply.error.is_none());

    let mut replayed_chunks = Vec::new();
    while replayed_chunks.len() < 3 {
        let env = h
            .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.chunk")
            .await;
        let chunk: ChatChunk =
            serde_json::from_value(env.data).expect("ChatChunk のデシリアライズに失敗");
        assert_eq!(chunk.run_id, send_res.run_id);
        replayed_chunks.push(chunk.part);
    }
    assert_eq!(
        replayed_chunks,
        vec![
            Part::Text {
                text: "切断前".to_string()
            },
            Part::Text {
                text: "切断中".to_string()
            },
            sync_file.clone(),
        ]
    );

    // 3. もう一度切断して、切断中に chat.done まで完了させる
    h.disconnect().await;
    allow_finish.notify_one();

    let done_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let journal = h.store.list_journal().await.expect("list_journal に失敗");
        let has_done = journal.iter().any(|e| {
            e.record.event_type == "chat.done"
                && e.record.data.get("runId").and_then(|v| v.as_str())
                    == Some(send_res.run_id.as_str())
        });
        if has_done && h.host_info.active_runs().await.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < done_deadline,
            "切断後のチャット完了がジャーナルへ記録されませんでした"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 4. 完了後に再接続し、conn.resync で chat.done（★）が再送されること
    let welcome_after = h.reconnect().await;
    assert!(welcome_after.active_runs.is_empty());
    assert!(welcome_after.current_seq > last_seq);

    let resync2_id = h
        .send_req(
            "conn.resync",
            serde_json::to_value(ConnResync { last_seq }).expect("ConnResync のシリアライズに失敗"),
        )
        .await;
    let mut replayed_done: Option<(u64, ChatDone)> = None;
    let resync2_reply = loop {
        let env = recv_envelope(&mut h.ws, Duration::from_secs(5)).await;
        if env.kind == "chat.done" {
            let seq = env.seq.expect("再送された chat.done にも seq が付くべき");
            let done: ChatDone =
                serde_json::from_value(env.data).expect("ChatDone のデシリアライズに失敗");
            replayed_done = Some((seq, done));
        } else if env.r#ref.as_deref() == Some(resync2_id.as_str()) {
            break env;
        }
    };
    assert!(resync2_reply.error.is_none());
    let (_seq, done) = replayed_done.expect("conn.resync で chat.done が再送されませんでした");
    assert_eq!(done.run_id, send_res.run_id);
    assert_eq!(done.status, ChatStatus::Completed);
    assert_eq!(done.usage, Some(usage));
    assert!(!done.truncated);

    // 5. hist.load で本文とパートを取り直せること
    let hist = h.hist_load().await;
    let assistant = &hist.messages[0];
    assert_eq!(assistant.status, HistStatus::Complete);
    let parts = assistant
        .parts
        .as_ref()
        .expect("assistant.parts が存在するはず");
    let file_idx = parts
        .iter()
        .position(|p| p == &sync_file)
        .expect("FileEdit パートが履歴に含まれているはず");
    let before_text: String = parts[..file_idx]
        .iter()
        .map(|p| match p {
            Part::Text { text } => text.as_str(),
            other => panic!("FileEdit より前は Text のみのはず: {other:?}"),
        })
        .collect();
    assert_eq!(before_text, "切断前切断中");
    assert_eq!(
        &parts[file_idx + 1..],
        &[Part::Text {
            text: "再接続後".to_string()
        }]
    );
}

#[tokio::test]
async fn chat_recover_running_messages_on_restart_marks_running_as_interrupted() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    let wip_file = Part::FileEdit {
        path: "wip.rs".to_string(),
        added: 3,
        removed: 0,
    };
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "実行中の出力".to_string(),
        }),
        FakeStep::Part(wip_file.clone()),
        FakeStep::WaitAbort,
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;
    let send_res = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "実行中状態の確認")
        .await;

    // 1. 実行中のチャットメッセージは status: running でストアに記録されていること
    let page = h
        .store
        .list_messages_latest(h.session_id.clone(), 10)
        .await
        .expect("list_messages_latest に失敗");
    let assistant_seq = page
        .messages
        .iter()
        .find(|m| m.role == HistRole::Assistant)
        .expect("assistant メッセージが見つかりません")
        .seq;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let parts = h
            .store
            .list_parts(h.session_id.clone(), assistant_seq)
            .await
            .expect("list_parts に失敗");
        if parts.iter().any(|p| p.part == wip_file) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "実行中パートがストアに保存されませんでした"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let running_page = h
        .store
        .list_messages_latest(h.session_id.clone(), 10)
        .await
        .expect("list_messages_latest に失敗");
    let running_assistant = running_page
        .messages
        .iter()
        .find(|m| m.seq == assistant_seq)
        .expect("assistant メッセージが見つかりません");
    assert_eq!(running_assistant.status, HistStatus::Running);

    // バックグラウンドの実行タスクが StoreHandle を握り続けないよう、ここで中断して完了させる
    h.abort_chat_ok(&send_res.run_id).await;
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // 2. クラッシュ後の再起動を模し、status: running の chat メッセージとパートを置いた状態で
    //    StoreHandle を閉じ直して再オープンし、自動で interrupted に直ること・パートが残ることを確かめる
    let sess = h
        .store
        .find_session(h.session_id.clone())
        .await
        .expect("find_session に失敗")
        .expect("セッションが存在するはず");
    let crashed_msg = h
        .store
        .append_message(
            sess.repo_id.clone(),
            h.session_id.clone(),
            NewMessage {
                role: HistRole::Assistant,
                kind: HistKind::Chat,
                content: String::new(),
                harness: Some(HarnessKind::Pi),
                model: Some("gpt-5".to_string()),
                effort: None,
                status: HistStatus::Running,
                exit_code: None,
                output_bytes: None,
                output_truncated: None,
                created_at: 100,
            },
        )
        .await
        .expect("append_message に失敗");
    h.store
        .append_part(
            h.session_id.clone(),
            crashed_msg.seq,
            Part::Text {
                text: "再起動前の出力".to_string(),
            },
        )
        .await
        .expect("append_part(text) に失敗");
    h.store
        .append_part(h.session_id.clone(), crashed_msg.seq, wip_file.clone())
        .await
        .expect("append_part(file_edit) に失敗");

    // サーバ・ディスパッチャ・ストアをすべて閉じて開き直す（StoreHandle::open 内で自動修復が走る）
    let (_root, db_path, session_id) = h.shutdown_keep_db();
    let reopened = reopen_store_with_retry(&db_path).await;

    let after = reopened
        .list_messages_latest(session_id.clone(), 10)
        .await
        .expect("再オープン後の list_messages_latest に失敗");
    let recovered_msg = after
        .messages
        .iter()
        .find(|m| m.seq == crashed_msg.seq)
        .expect("再オープン後の assistant メッセージが見つかりません");
    assert_eq!(recovered_msg.status, HistStatus::Interrupted);

    let saved_parts: Vec<Part> = reopened
        .list_parts(session_id.clone(), crashed_msg.seq)
        .await
        .expect("再オープン後の list_parts に失敗")
        .into_iter()
        .map(|e| e.part)
        .collect();
    assert_eq!(
        saved_parts,
        vec![
            Part::Text {
                text: "再起動前の出力".to_string()
            },
            wip_file,
        ]
    );

    // 3. 明示的に store.recover_running_messages() を呼んだ場合も running → interrupted に直ること
    let extra = reopened
        .append_message(
            sess.repo_id,
            session_id.clone(),
            NewMessage {
                role: HistRole::Assistant,
                kind: HistKind::Chat,
                content: String::new(),
                harness: Some(HarnessKind::Pi),
                model: Some("gpt-5".to_string()),
                effort: None,
                status: HistStatus::Running,
                exit_code: None,
                output_bytes: None,
                output_truncated: None,
                created_at: 200,
            },
        )
        .await
        .expect("append_message に失敗");
    let recovered = reopened
        .recover_running_messages()
        .await
        .expect("recover_running_messages に失敗");
    assert_eq!(recovered, 1);

    let after_direct = reopened
        .list_messages_latest(session_id, 10)
        .await
        .expect("list_messages_latest に失敗");
    let extra_after = after_direct
        .messages
        .iter()
        .find(|m| m.seq == extra.seq)
        .expect("追加メッセージが見つかりません");
    assert_eq!(extra_after.status, HistStatus::Interrupted);
}

#[tokio::test]
async fn chat_done_sets_truncated_when_chunk_buffer_exceeds_10mb() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    // 512 KiB × 22 = 11 MiB > gateway の 10 MiB 上限
    let chunk_text = "a".repeat(512 * 1024);
    let mut steps: Vec<FakeStep> = (0..22)
        .map(|_| {
            FakeStep::Part(Part::Text {
                text: chunk_text.clone(),
            })
        })
        .collect();
    steps.push(FakeStep::Done(RunDone::completed(None)));
    pi.push_steps(steps);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;
    let send_res = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "大容量出力テスト")
        .await;

    let done_env = h
        .recv_matching(Duration::from_secs(15), |e| e.kind == "chat.done")
        .await;
    assert!(done_env.seq.is_some());
    let done: ChatDone =
        serde_json::from_value(done_env.data).expect("ChatDone のデシリアライズに失敗");
    assert_eq!(done.run_id, send_res.run_id);
    assert_eq!(done.status, ChatStatus::Completed);
    assert!(
        done.truncated,
        "10MB を超える chat.chunk を送ったら chat.done.truncated が true になるべき"
    );

    // 終了後は chunk 貯めが解放されること
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while h.gateway.run_chunks_truncated(&send_res.run_id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "chat.done 後に chunk 貯めが解放されませんでした"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// =============================================================================
// Issue #49: 発言の編集・再送信（巻き戻し＋ハーネス会話 ID の作り直し）
// =============================================================================

#[tokio::test]
async fn rewind_deletes_from_seq_and_resends_with_fresh_harness_context() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    let claude = FakeHarness::new(HarnessKind::ClaudeCode);

    // 1 往復目（Pi）: 会話 ID = "pi-conv-1"
    pi.push_steps(vec![
        FakeStep::SessionId("pi-conv-1".to_string()),
        FakeStep::Part(Part::Text {
            text: "最初の応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    // 2 往復目（Claude）: 会話 ID = "cc-conv-1"
    claude.push_steps(vec![
        FakeStep::SessionId("cc-conv-1".to_string()),
        FakeStep::Part(Part::Text {
            text: "消える応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    // 3 往復目（Pi で巻き戻し再送）: 新会話 ID = "pi-conv-2"
    pi.push_steps(vec![
        FakeStep::SessionId("pi-conv-2".to_string()),
        FakeStep::Part(Part::Text {
            text: "やり直した応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    // 4 往復目（Pi 継続）: "pi-conv-2" を引き継ぐ
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "続きの応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    // 5 往復目（Claude 再利用）: クリア済みなので harnessContextFresh == true
    claude.push_steps(vec![
        FakeStep::SessionId("cc-conv-2".to_string()),
        FakeStep::Part(Part::Text {
            text: "新しい Claude 応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![
        Arc::clone(&pi) as Arc<dyn Harness>,
        Arc::clone(&claude) as Arc<dyn Harness>,
    ])
    .await;

    // Turn 1 (seq 1: user, seq 2: assistant)
    let r1 = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "残す発言")
        .await;
    assert!(r1.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // Turn 2 (seq 3: user, seq 4: assistant)
    let r2 = h
        .send_chat_ok(HarnessKind::ClaudeCode, "claude-sonnet-4", None, "消す発言")
        .await;
    assert!(r2.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // シェル実行も追加 (seq 5: shell + shout)
    let shell_req_id = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "printf 'shell-to-delete'".to_string(),
            })
            .unwrap(),
        )
        .await;
    let shell_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(shell_req_id.as_str())
        })
        .await;
    assert!(shell_reply.error.is_none());
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "shell.exit")
        .await;

    // 巻き戻し前: 5 件（1..=5）、両ハーネスの会話 ID が入っている
    let before = h.hist_load().await;
    assert_eq!(before.messages.len(), 5);
    let sess_before = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        sess_before.record.harness_session_id(HarnessKind::Pi),
        Some("pi-conv-1")
    );
    assert_eq!(
        sess_before
            .record
            .harness_session_id(HarnessKind::ClaudeCode),
        Some("cc-conv-1")
    );

    // seq=3 から巻き戻して Pi で再送
    let rewind_req_id = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "編集後の発言".to_string(),
                rewind_from_seq: Some(3),
            })
            .unwrap(),
        )
        .await;
    let rewind_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(rewind_req_id.as_str())
        })
        .await;
    assert!(
        rewind_reply.error.is_none(),
        "巻き戻し chat.send が失敗: {:?}",
        rewind_reply.error
    );
    let r3: ChatSendResponse = serde_json::from_value(rewind_reply.data).unwrap();
    assert!(
        r3.harness_context_fresh,
        "巻き戻し後は harnessContextFresh が true であるべき"
    );
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // Pi の 2 回目の実行には session_id=None が渡されていること
    let pi_reqs = pi.requests();
    assert_eq!(pi_reqs.len(), 2);
    assert_eq!(pi_reqs[1].session_id, None);

    // seq 3, 4, 5 の msg/part/shout は消え、1, 2 が残り、新メッセージは 6, 7（欠番あり）
    for deleted_seq in [3_u64, 4, 5] {
        assert!(
            h.store
                .get_message(h.session_id.clone(), deleted_seq)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            h.store
                .list_parts(h.session_id.clone(), deleted_seq)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            h.store
                .list_shell_chunks(h.session_id.clone(), deleted_seq)
                .await
                .unwrap()
                .is_empty()
        );
    }

    // hist.load / hist.more が欠番（3, 4, 5）を飛ばして正しく返す
    let after = h.hist_load().await;
    let after_seqs: Vec<u64> = after.messages.iter().map(|m| m.seq).collect();
    assert_eq!(after_seqs, vec![7, 6, 2, 1]);
    assert_eq!(after.oldest_seq, Some(1));
    assert!(!after.has_more);

    let more_req_id = h
        .send_req(
            "hist.more",
            serde_json::to_value(HistMore {
                session_id: h.session_id.clone(),
                before_seq: 6,
                limit: 1,
            })
            .unwrap(),
        )
        .await;
    let more_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(more_req_id.as_str())
        })
        .await;
    assert!(more_reply.error.is_none());
    let more_resp: HistLoadResponse = serde_json::from_value(more_reply.data).unwrap();
    assert_eq!(
        more_resp.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![2]
    );
    assert_eq!(more_resp.oldest_seq, Some(2));
    assert!(more_resp.has_more);

    // Turn 4: Pi は新会話 ID ("pi-conv-2") を引き継ぐ
    let r4 = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "続きの質問")
        .await;
    assert!(!r4.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    assert_eq!(pi.requests()[2].session_id.as_deref(), Some("pi-conv-2"));

    // Turn 5: ClaudeCode も巻き戻しでクリアされているため harnessContextFresh == true
    let r5 = h
        .send_chat_ok(HarnessKind::ClaudeCode, "claude-sonnet-4", None, "Claudeへ")
        .await;
    assert!(r5.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    assert_eq!(claude.requests()[1].session_id, None);

    // ホスト再起動（DB 再オープン）後も消したメッセージが復活しない
    let (_root, db_path, session_id) = h.shutdown_keep_db();
    let reopened = reopen_store_with_retry(&db_path).await;
    for deleted_seq in [3_u64, 4, 5] {
        assert!(
            reopened
                .get_message(session_id.clone(), deleted_seq)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn rewind_aborts_running_chat_and_shell_before_rewinding() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    // 1 回目: ずっと実行中（中断待ち）
    pi.push_steps(vec![
        FakeStep::SessionId("pi-running-1".to_string()),
        FakeStep::Part(Part::Text {
            text: "中断される途中出力".to_string(),
        }),
        FakeStep::WaitAbort,
    ]);
    // 2 回目（巻き戻し再送）: 正常完了
    pi.push_steps(vec![
        FakeStep::SessionId("pi-after-rewind".to_string()),
        FakeStep::Part(Part::Text {
            text: "巻き戻し後の新しい応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    // 実行中チャットを開始（seq 1: user, seq 2: assistant running）
    let first_chat = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "最初の質問")
        .await;
    // 最初の chunk が届くまで待つ（ハーネス起動済みを確認）
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.chunk")
        .await;

    // 実行中シェルも同時に開始（seq 3: shell running）
    let shell_req_id = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "echo start; sleep 30".to_string(),
            })
            .unwrap(),
        )
        .await;
    let shell_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(shell_req_id.as_str())
        })
        .await;
    assert!(shell_reply.error.is_none());
    let shell_run_id = shell_reply.data["runId"].as_str().unwrap().to_string();
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "shell.chunk")
        .await;

    // 実行中のまま seq=1 から巻き戻して再送
    let rewind_req_id = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "やり直しの質問".to_string(),
                rewind_from_seq: Some(1),
            })
            .unwrap(),
        )
        .await;

    // 中断された chat.done(aborted) / shell.exit(aborted) / chat.send 応答 / 新 run の chat.done(completed) を待つ
    let mut saw_first_chat_aborted = false;
    let mut saw_shell_aborted = false;
    let mut rewind_run_id: Option<String> = None;
    let mut saw_rewind_completed = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !(saw_first_chat_aborted && saw_shell_aborted && saw_rewind_completed) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "タイムアウト: chat_aborted={saw_first_chat_aborted}, shell_aborted={saw_shell_aborted}, rewind_completed={saw_rewind_completed}"
        );
        let env = recv_envelope(&mut h.ws, rem).await;
        if env.r#ref.as_deref() == Some(rewind_req_id.as_str()) {
            assert!(env.error.is_none(), "巻き戻し失敗: {:?}", env.error);
            let resp: ChatSendResponse = serde_json::from_value(env.data).unwrap();
            assert!(resp.harness_context_fresh);
            rewind_run_id = Some(resp.run_id);
        } else if env.kind == "chat.done" {
            let done: ChatDone = serde_json::from_value(env.data).unwrap();
            if done.run_id == first_chat.run_id && done.status == ChatStatus::Aborted {
                saw_first_chat_aborted = true;
            } else if Some(done.run_id.as_str()) == rewind_run_id.as_deref()
                && done.status == ChatStatus::Completed
            {
                saw_rewind_completed = true;
            }
        } else if env.kind == "shell.exit" {
            let exit: ShellExit = serde_json::from_value(env.data).unwrap();
            if exit.run_id == shell_run_id {
                saw_shell_aborted = true;
            }
        }
    }

    assert_eq!(pi.abort_count(), 1, "実行中チャットが中断されたこと");
    assert_eq!(pi.requests().len(), 2);
    assert_eq!(pi.requests()[1].session_id, None);

    // 巻き戻された seq 1, 2, 3 は消え、新メッセージだけが残っている
    let hist = h.hist_load().await;
    assert_eq!(hist.messages.len(), 2);
    assert_eq!(hist.messages[0].role, HistRole::Assistant);
    assert_eq!(hist.messages[1].role, HistRole::User);
    assert_eq!(hist.messages[1].content, "やり直しの質問");
    assert!(hist.messages[1].seq > 3);
}

#[tokio::test]
async fn rewind_aborted_resend_keeps_partial_parts_and_journals_chat_done() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    pi.push_steps(vec![
        FakeStep::SessionId("pi-1".to_string()),
        FakeStep::Part(Part::Text {
            text: "元の応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "再送の途中出力".to_string(),
        }),
        FakeStep::WaitAbort,
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    h.send_chat_ok(HarnessKind::Pi, "gpt-5", None, "元の質問")
        .await;
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    let req_id = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "編集後の質問".to_string(),
                rewind_from_seq: Some(1),
            })
            .unwrap(),
        )
        .await;
    let reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_id.as_str())
        })
        .await;
    assert!(reply.error.is_none());
    let send_res: ChatSendResponse = serde_json::from_value(reply.data).unwrap();

    // 途中出力が届いたら中断する
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.chunk")
        .await;
    h.abort_chat_ok(&send_res.run_id).await;

    let done_env = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;
    assert!(
        done_env.seq.is_some(),
        "chat.done は ★（seq 付き）で記録されること"
    );
    let done: ChatDone = serde_json::from_value(done_env.data).unwrap();
    assert_eq!(done.run_id, send_res.run_id);
    assert_eq!(done.status, ChatStatus::Aborted);

    // 途中までがストアに残り、ジャーナルにも chat.done がある
    let hist = h.hist_load().await;
    assert_eq!(hist.messages.len(), 2);
    assert_eq!(hist.messages[0].status, HistStatus::Interrupted);
    assert_eq!(
        hist.messages[0].parts,
        Some(vec![Part::Text {
            text: "再送の途中出力".to_string()
        }])
    );

    let journal = h.store.list_journal().await.unwrap();
    assert!(
        journal.iter().any(|entry| {
            entry.record.event_type == "chat.done"
                && entry.record.data["runId"].as_str() == Some(send_res.run_id.as_str())
        }),
        "再送した実行の chat.done がジャーナルに残ること"
    );
}

#[tokio::test]
async fn rewind_rejects_invalid_or_missing_or_other_session_seq() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    pi.push_steps(vec![
        FakeStep::SessionId("pi-keep".to_string()),
        FakeStep::Part(Part::Text {
            text: "応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    // 1 往復目（seq 1: user, seq 2: assistant）
    h.send_chat_ok(HarnessKind::Pi, "gpt-5", None, "残る質問")
        .await;
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // シェルメッセージ（seq 3: shell）
    let shell_req = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "echo hi".to_string(),
            })
            .unwrap(),
        )
        .await;
    let shell_rep = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(shell_req.as_str())
        })
        .await;
    assert!(shell_rep.error.is_none());
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "shell.exit")
        .await;

    // 別セッションを作成し、そこにだけ存在する seq=5 を用意する
    let sess = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    let other_sid = new_ulid();
    h.store
        .create_worktree_with_session(
            sess.repo_id.clone(),
            "other".to_string(),
            other_sid.clone(),
            h.worktree_dir.to_string_lossy().to_string(),
            10,
        )
        .await
        .unwrap();
    for i in 1..=5_u64 {
        h.store
            .append_message(
                sess.repo_id.clone(),
                other_sid.clone(),
                NewMessage {
                    role: HistRole::User,
                    kind: HistKind::Chat,
                    content: format!("other-{i}"),
                    harness: Some(HarnessKind::Pi),
                    model: Some("gpt-5".to_string()),
                    effort: None,
                    status: HistStatus::Complete,
                    exit_code: None,
                    output_bytes: None,
                    output_truncated: None,
                    created_at: 20 + i,
                },
            )
            .await
            .unwrap();
    }

    // 1) rewindFromSeq == 0 -> INVALID_PARAM
    let req_zero = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "編集".to_string(),
                rewind_from_seq: Some(0),
            })
            .unwrap(),
        )
        .await;
    let rep_zero = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_zero.as_str())
        })
        .await;
    assert_eq!(rep_zero.error.unwrap().code, ErrorCode::InvalidParam);

    // 2) 存在しない seq (999) -> NOT_FOUND
    let req_missing = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "編集".to_string(),
                rewind_from_seq: Some(999),
            })
            .unwrap(),
        )
        .await;
    let rep_missing = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_missing.as_str())
        })
        .await;
    assert_eq!(rep_missing.error.unwrap().code, ErrorCode::NotFound);

    // 3) 別セッションにしか存在しない seq (5) -> NOT_FOUND
    let req_other = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "編集".to_string(),
                rewind_from_seq: Some(5),
            })
            .unwrap(),
        )
        .await;
    let rep_other = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_other.as_str())
        })
        .await;
    assert_eq!(rep_other.error.unwrap().code, ErrorCode::NotFound);

    // 4) assistant メッセージの seq (2) -> INVALID_PARAM
    let req_asst = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "編集".to_string(),
                rewind_from_seq: Some(2),
            })
            .unwrap(),
        )
        .await;
    let rep_asst = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_asst.as_str())
        })
        .await;
    assert_eq!(rep_asst.error.unwrap().code, ErrorCode::InvalidParam);

    // 5) shell メッセージの seq (3) -> INVALID_PARAM
    let req_shell = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "編集".to_string(),
                rewind_from_seq: Some(3),
            })
            .unwrap(),
        )
        .await;
    let rep_shell = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_shell.as_str())
        })
        .await;
    assert_eq!(rep_shell.error.unwrap().code, ErrorCode::InvalidParam);

    // どのエラーでも履歴と harness_sessions は壊れていないこと
    let after = h.hist_load().await;
    assert_eq!(after.messages.len(), 3);
    let sess_after = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        sess_after.record.harness_session_id(HarnessKind::Pi),
        Some("pi-keep")
    );
}

#[tokio::test]
async fn rewind_rejects_shell_exec_for_same_session_while_rewinding_without_blocking_other_session()
{
    let on_abort = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let pi = FakeHarness::new(HarnessKind::Pi);
    pi.push_steps(vec![
        FakeStep::SessionId("pi-running-1".to_string()),
        FakeStep::Part(Part::Text {
            text: "実行中".to_string(),
        }),
        FakeStep::WaitAbortThenRelease {
            on_abort: Arc::clone(&on_abort),
            release: Arc::clone(&release),
            late_session_id: Some("pi-stale-after-abort".to_string()),
        },
    ]);
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "巻き戻し後の応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    // 別セッションを作成しておく（巻き戻し中でも影響を受けないことを確かめる）
    let sess = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    let other_sid = new_ulid();
    h.store
        .create_worktree_with_session(
            sess.repo_id.clone(),
            "other-branch".to_string(),
            other_sid.clone(),
            h.worktree_dir.to_string_lossy().to_string(),
            10,
        )
        .await
        .unwrap();

    // 1 回目のチャット実行を開始
    let first_chat = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "元の質問")
        .await;
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.chunk")
        .await;

    // 巻き戻しを送信（旧チャットが中断待ちのまま止まっているので巻き戻し中になる）
    let rewind_req_id = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "やり直し".to_string(),
                rewind_from_seq: Some(1),
            })
            .unwrap(),
        )
        .await;

    // 巻き戻しが旧チャットへ中断を送った（＝巻き戻し排他中に入った）ことを確認
    timeout(Duration::from_secs(5), on_abort.notified())
        .await
        .expect("巻き戻しが旧チャットへ中断を送るべき");

    // 巻き戻し中に同じセッションへ shell.exec を送る → 即座に拒否されるべき
    let same_shell_req = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "echo should-not-run; sleep 30".to_string(),
            })
            .unwrap(),
        )
        .await;
    let same_shell_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(same_shell_req.as_str())
        })
        .await;
    let err = same_shell_reply
        .error
        .expect("巻き戻し中の同セッション shell.exec は拒否されるべき");
    assert_eq!(err.code, ErrorCode::Internal);

    // 同じタイミングで別セッションへの shell.exec はブロックされずに成功する
    let other_shell_req = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: other_sid.clone(),
                command: "echo other-ok".to_string(),
            })
            .unwrap(),
        )
        .await;
    let other_shell_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(other_shell_req.as_str())
        })
        .await;
    assert!(
        other_shell_reply.error.is_none(),
        "別セッションの shell.exec は成功するべき: {:?}",
        other_shell_reply.error
    );

    // 旧チャットを終了させて巻き戻しを完了させる
    release.notify_one();

    let mut saw_old_aborted = false;
    let mut rewind_run_id: Option<String> = None;
    let mut saw_rewind_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(saw_old_aborted && saw_rewind_done) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "巻き戻し完了待ちがタイムアウトしました");
        let env = recv_envelope(&mut h.ws, rem).await;
        if env.r#ref.as_deref() == Some(rewind_req_id.as_str()) {
            assert!(env.error.is_none(), "巻き戻し失敗: {:?}", env.error);
            let resp: ChatSendResponse = serde_json::from_value(env.data).unwrap();
            assert!(resp.harness_context_fresh);
            rewind_run_id = Some(resp.run_id);
        } else if env.kind == "chat.done" {
            let done: ChatDone = serde_json::from_value(env.data).unwrap();
            if done.run_id == first_chat.run_id && done.status == ChatStatus::Aborted {
                saw_old_aborted = true;
            } else if Some(done.run_id.as_str()) == rewind_run_id.as_deref()
                && done.status == ChatStatus::Completed
            {
                saw_rewind_done = true;
            }
        }
    }

    // 履歴に拒否されたシェルが混入しておらず、harness_sessions も復活していないこと
    let hist = h.hist_load().await;
    assert_eq!(hist.messages.len(), 2);
    assert!(hist.messages.iter().all(|m| m.kind == HistKind::Chat));
    let sess_after = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(
        sess_after.record.harness_sessions.is_empty(),
        "中断直後に旧実行が送った SessionId で harness_sessions が復活してはならない: {:?}",
        sess_after.record.harness_sessions
    );
    assert!(
        h.host_info
            .active_runs()
            .await
            .into_iter()
            .all(|r| r.session_id != h.session_id),
        "対象セッションに漏れた active_run が残ってはならない"
    );
}

#[tokio::test]
async fn rewind_fails_and_preserves_history_when_abort_times_out() {
    let release_stuck = Arc::new(Notify::new());
    let pi = FakeHarness::new(HarnessKind::Pi);
    // 1 回目: 正常完了して harness_sessions を保存
    pi.push_steps(vec![
        FakeStep::SessionId("pi-keep-before-timeout".to_string()),
        FakeStep::Part(Part::Text {
            text: "最初の応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    // 2 回目: AbortSignal を無視して終了しない実行（タイムアウトを引き起こす）
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "止まらない途中出力".to_string(),
        }),
        FakeStep::WaitNotify(Arc::clone(&release_stuck)),
        FakeStep::SessionId("pi-stale-from-stuck".to_string()),
        FakeStep::Done(RunDone::aborted(None)),
    ]);
    // 3 回目: 旧実行終了後のリトライ巻き戻し（SessionId を送らずに完了）
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "やり直し成功".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;
    // テストを高速・決定的にするため巻き戻し中断タイムアウトを短縮
    h.host_info
        .set_rewind_abort_timeout(Duration::from_millis(150));

    // Turn 1 完了（seq 1: user, seq 2: assistant）
    h.send_chat_ok(HarnessKind::Pi, "gpt-5", None, "最初の質問")
        .await;
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // Turn 2 開始（seq 3: user, seq 4: assistant running）
    let stuck_run = h
        .send_chat_ok(HarnessKind::Pi, "gpt-5", None, "止まらない質問")
        .await;
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.chunk")
        .await;

    let sess_before = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    let gen_before = sess_before.record.rewind_generation;
    assert_eq!(
        sess_before.record.harness_session_id(HarnessKind::Pi),
        Some("pi-keep-before-timeout")
    );

    // 巻き戻しを要求 → 止まらない実行の終了を確認できないため失敗するべき
    let rewind_req = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "やり直し1回目".to_string(),
                rewind_from_seq: Some(1),
            })
            .unwrap(),
        )
        .await;
    let rewind_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(rewind_req.as_str())
        })
        .await;
    let err = rewind_reply
        .error
        .expect("中断がタイムアウトしたら巻き戻しは失敗を返すべき");
    assert_eq!(err.code, ErrorCode::Internal);

    // 履歴は 1 件も消えておらず、harness_sessions・世代も変更されていない
    let hist = h.hist_load().await;
    let seqs: Vec<u64> = hist.messages.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![4, 3, 2, 1]);
    let sess_after_fail = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sess_after_fail.record.rewind_generation, gen_before);
    assert_eq!(
        sess_after_fail.record.harness_session_id(HarnessKind::Pi),
        Some("pi-keep-before-timeout")
    );

    // 止まっていた旧実行を解放して終了させる
    release_stuck.notify_one();
    let stuck_done_env = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.kind == "chat.done" && e.data["runId"].as_str() == Some(stuck_run.run_id.as_str())
        })
        .await;
    let stuck_done: ChatDone = serde_json::from_value(stuck_done_env.data).unwrap();
    assert_eq!(stuck_done.status, ChatStatus::Aborted);

    // 旧実行終了後に再試行すると巻き戻しが成功する
    let retry_req = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "やり直し2回目".to_string(),
                rewind_from_seq: Some(1),
            })
            .unwrap(),
        )
        .await;
    let retry_reply = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(retry_req.as_str())
        })
        .await;
    assert!(retry_reply.error.is_none(), "再試行は成功するべき");
    let retry_resp: ChatSendResponse = serde_json::from_value(retry_reply.data).unwrap();
    assert!(retry_resp.harness_context_fresh);
    h.recv_matching(Duration::from_secs(5), |e| {
        e.kind == "chat.done" && e.data["runId"].as_str() == Some(retry_resp.run_id.as_str())
    })
    .await;

    // 巻き戻し後に旧世代からの SessionId 保存が来ても harness_sessions は復活しない
    let stale_saved = h
        .store
        .set_harness_session_if_generation(
            sess_before.repo_id.clone(),
            h.session_id.clone(),
            HarnessKind::Pi,
            "pi-late-zombie".to_string(),
            gen_before,
        )
        .await
        .unwrap();
    assert!(!stale_saved);
    let sess_final = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(
        sess_final.record.harness_sessions.is_empty(),
        "旧世代の書き込みで harness_sessions が復活してはならない"
    );
    let hist_final = h.hist_load().await;
    assert_eq!(hist_final.messages.len(), 2);
    assert_eq!(hist_final.messages[1].content, "やり直し2回目");
}

#[tokio::test]
async fn rewind_fails_and_preserves_history_when_shell_abort_times_out() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    pi.push_steps(vec![
        FakeStep::SessionId("pi-shell-timeout-keep".to_string()),
        FakeStep::Part(Part::Text {
            text: "元の応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;
    // SIGINT 無視シェルは ABORT_KILL_GRACE(3s) 後に SIGKILL されるため、200ms でタイムアウトする
    h.host_info
        .set_rewind_abort_timeout(Duration::from_millis(200));

    h.send_chat_ok(HarnessKind::Pi, "gpt-5", None, "元の質問")
        .await;
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // SIGINT を無視して 2 秒眠るシェルを起動
    let shell_req = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "trap '' INT; echo started; sleep 2".to_string(),
            })
            .unwrap(),
        )
        .await;
    let shell_rep = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(shell_req.as_str())
        })
        .await;
    assert!(shell_rep.error.is_none());
    let shell_run_id = shell_rep.data["runId"].as_str().unwrap().to_string();
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "shell.chunk")
        .await;

    let rewind_req = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "やり直し".to_string(),
                rewind_from_seq: Some(1),
            })
            .unwrap(),
        )
        .await;
    let rewind_rep = h
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(rewind_req.as_str())
        })
        .await;
    let err = rewind_rep
        .error
        .expect("シェルの中断がタイムアウトしたら巻き戻しは失敗を返すべき");
    assert_eq!(err.code, ErrorCode::Internal);

    // 履歴（seq 1, 2, 3）と harness_sessions がそのまま残っている
    let hist = h.hist_load().await;
    let seqs: Vec<u64> = hist.messages.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![3, 2, 1]);
    let sess = h
        .store
        .find_session(h.session_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        sess.record.harness_session_id(HarnessKind::Pi),
        Some("pi-shell-timeout-keep")
    );

    // 後片付け: シェルの終了を待つ
    h.recv_matching(Duration::from_secs(6), |e| {
        e.kind == "shell.exit" && e.data["runId"].as_str() == Some(shell_run_id.as_str())
    })
    .await;
}

#[tokio::test]
async fn rewind_waits_for_in_flight_shell_registration_and_aborts_it_before_rewinding() {
    let pi = FakeHarness::new(HarnessKind::Pi);
    pi.push_steps(vec![
        FakeStep::SessionId("pi-before-race".to_string()),
        FakeStep::Part(Part::Text {
            text: "最初の応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);
    pi.push_steps(vec![
        FakeStep::Part(Part::Text {
            text: "巻き戻し後の応答".to_string(),
        }),
        FakeStep::Done(RunDone::completed(None)),
    ]);

    let mut h = ChatTestHarness::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    // Turn 1 完了（seq 1: user, seq 2: assistant）
    h.send_chat_ok(HarnessKind::Pi, "gpt-5", None, "最初の質問")
        .await;
    h.recv_matching(Duration::from_secs(5), |e| e.kind == "chat.done")
        .await;

    // 1) 巻き戻しの chat.send が serial_worker 上で signin_status を少し待つようにし、
    //    その間に受信ループで shell.exec が走り出して active_runs 登録直前へ到達する本番同様の並行競合を作る。
    let signin_started = Arc::new(Notify::new());
    pi.set_signin_mode(FakeSigninMode::DelayedSignedIn {
        delay: Duration::from_millis(80),
        started: Arc::clone(&signin_started),
    });

    // shell.exec が cmd.spawn() + append_message() を終え、active_runs 登録直前で止まるフックを設定
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    h.host_info
        .set_shell_before_register_hook(Arc::clone(&reached), Arc::clone(&release));

    // 先に巻き戻しを送り、serial_worker 上で開始されたことを確認
    let rewind_req = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "gpt-5".to_string(),
                effort: None,
                text: "競合後のやり直し".to_string(),
                rewind_from_seq: Some(1),
            })
            .unwrap(),
        )
        .await;
    timeout(Duration::from_secs(5), signin_started.notified())
        .await
        .expect("巻き戻しが serial_worker 上で signin_status に入るべき");

    // 並行して shell.exec を送信し、active_runs 登録直前まで到達させる
    let shell_req = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "echo in-flight; sleep 30".to_string(),
            })
            .unwrap(),
        )
        .await;
    timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("shell.exec が active_runs 登録直前のフックへ到達するべき");

    // signin_status (80ms) が終わって巻き戻しが enter_session_exclusive へ到達するのを十分待つ。
    // ゲートが無ければ、巻き戻しが未登録シェルを見落としてこの間に完了してしまう。
    tokio::time::sleep(Duration::from_millis(160)).await;
    release.notify_one();

    let mut shell_run_id: Option<String> = None;
    let mut saw_shell_aborted = false;
    let mut rewind_run_id: Option<String> = None;
    let mut saw_rewind_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !(saw_shell_aborted && saw_rewind_done) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "タイムアウト: shell_run_id={shell_run_id:?}, saw_shell_aborted={saw_shell_aborted}, rewind_run_id={rewind_run_id:?}, saw_rewind_done={saw_rewind_done}"
        );
        let env = recv_envelope(&mut h.ws, rem).await;
        if env.r#ref.as_deref() == Some(shell_req.as_str()) {
            assert!(
                env.error.is_none(),
                "先行 shell.exec は登録まで完了するべき"
            );
            shell_run_id = Some(env.data["runId"].as_str().unwrap().to_string());
        } else if env.r#ref.as_deref() == Some(rewind_req.as_str()) {
            assert!(env.error.is_none(), "巻き戻し失敗: {:?}", env.error);
            assert!(
                saw_shell_aborted,
                "巻き戻し応答より前に、登録直前だったシェルの中断完了（shell.exit）が起きているべき"
            );
            let resp: ChatSendResponse = serde_json::from_value(env.data).unwrap();
            assert!(resp.harness_context_fresh);
            rewind_run_id = Some(resp.run_id);
        } else if env.kind == "shell.exit" {
            let exit: ShellExit = serde_json::from_value(env.data).unwrap();
            if Some(exit.run_id.as_str()) == shell_run_id.as_deref() {
                assert_eq!(exit.status, remoru_protocol::chat::ShellExitStatus::Aborted);
                saw_shell_aborted = true;
            }
        } else if env.kind == "chat.done" {
            let done: ChatDone = serde_json::from_value(env.data).unwrap();
            if Some(done.run_id.as_str()) == rewind_run_id.as_deref()
                && done.status == ChatStatus::Completed
            {
                saw_rewind_done = true;
            }
        }
    }

    // 漏れたシェルは履歴にも active_runs にも残っていない
    let hist = h.hist_load().await;
    assert_eq!(hist.messages.len(), 2);
    assert!(hist.messages.iter().all(|m| m.kind == HistKind::Chat));
    assert_eq!(hist.messages[1].content, "競合後のやり直し");
    assert!(h.host_info.active_runs().await.is_empty());
}
