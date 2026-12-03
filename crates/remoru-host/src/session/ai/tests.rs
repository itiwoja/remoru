//! `AiHandler` および 3 ハーネス（Pi / OpenCode / Claude Code）のサインイン・モデル一覧統合テスト。
//!
//! 外部の本番 CLI には一切依存せず、偽の CLI スクリプト・モック OpenCode HTTP サーバー・
//! `FakeAiHarness` を使って WebSocket 経由でエンドツーエンドに検証する。

use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use remoru_protocol::chat::{
    AiModel, AiModels, AiModelsResponse, AiSigninBegin, AiSigninBeginResponse,
    AiSigninStatusResponse, AiSigninToken, HarnessStatus,
};
use remoru_protocol::conn::{ClientOs, ConnHello, ConnResync, ConnWelcome};
use remoru_protocol::{Envelope, ErrorCode, HarnessKind, PROTOCOL_VERSION};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

use crate::gateway::config::{GatewayConfig, WS_PATH};
use crate::gateway::token::{PairingToken, load_or_create_token};
use crate::gateway::web::TestAssets;
use crate::gateway::{GatewayState, HostInfoProvider, router};
use crate::harness::claude_code::ClaudeCodeHarness;
use crate::harness::opencode::OpenCodeHarness;
use crate::harness::pi::PiHarness;
use crate::harness::registry::HarnessRegistry;
use crate::harness::{
    AbortSignal, Harness, HarnessError, PendingSignin, Run, RunRequest, SigninBeginOutcome,
    SigninWaitOutcome,
};
use crate::session::{build_dispatcher_with_host_info, build_runtime_host_info_with_registry};
use crate::store::handle::StoreHandle;

type WsClient =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// WebSocket 経由で `ai.*` ハンドラを検証するためのテストハーネス。
struct AiTestServer {
    _root: TempDir,
    token: PairingToken,
    addr: SocketAddr,
    store: StoreHandle,
    gateway: GatewayState,
    welcome: ConnWelcome,
    ws: WsClient,
    req_seq: AtomicU64,
    server_handle: tokio::task::JoinHandle<()>,
    dispatcher_handle: tokio::task::JoinHandle<()>,
}

impl AiTestServer {
    async fn start(harnesses: Vec<Arc<dyn Harness>>) -> Self {
        let root = TempDir::new().expect("一時ディレクトリの作成に失敗");
        let data_dir = root.path().join("data");
        fs::create_dir_all(&data_dir).expect("data ディレクトリの作成に失敗");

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
            _root: root,
            token,
            addr,
            store,
            gateway,
            welcome,
            ws,
            req_seq: AtomicU64::new(10),
            server_handle,
            dispatcher_handle,
        }
    }

    async fn send_req(&mut self, kind: &str, data: Value) -> String {
        let n = self.req_seq.fetch_add(1, Ordering::Relaxed);
        let id = format!("c-{n:06}");
        send_envelope(&mut self.ws, &id, kind, data).await;
        id
    }

    async fn request(&mut self, kind: &str, data: Value) -> Envelope {
        let req_id = self.send_req(kind, data).await;
        self.recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_id.as_str())
        })
        .await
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
}

impl Drop for AiTestServer {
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
            assert!(env.error.is_none());
            break serde_json::from_value::<ConnWelcome>(env.data)
                .expect("ConnWelcome のデシリアライズに失敗");
        }
    };

    (ws, welcome)
}

async fn send_envelope(ws: &mut WsClient, id: &str, kind: &str, data: Value) {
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

fn write_executable_script(dir: &Path, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, content).expect("偽 CLI スクリプトの書き込みに失敗");
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("実行権限の付与に失敗");
    path
}

// =========================================================================
// 偽の Harness を使ったプロトコル・ディスパッチャ検証
// =========================================================================

struct FakeAiHarness {
    kind: HarnessKind,
    models: Mutex<Result<Vec<AiModel>, &'static str>>,
    signed_in: AtomicBool,
    begin_delay: Mutex<Option<(Duration, Arc<Notify>)>>,
    pending_completion: Mutex<Option<oneshot::Sender<SigninWaitOutcome>>>,
    next_begin_expired: AtomicBool,
    token_registered: AtomicBool,
}

impl FakeAiHarness {
    fn new(kind: HarnessKind, signed_in: bool) -> Arc<Self> {
        Arc::new(Self {
            kind,
            models: Mutex::new(Ok(vec![AiModel {
                id: "demo/model-1".to_string(),
                efforts: vec!["low".to_string(), "high".to_string()],
                default_effort: Some("low".to_string()),
            }])),
            signed_in: AtomicBool::new(signed_in),
            begin_delay: Mutex::new(None),
            pending_completion: Mutex::new(None),
            next_begin_expired: AtomicBool::new(false),
            token_registered: AtomicBool::new(false),
        })
    }

    fn set_begin_delay(&self, delay: Duration, started: Arc<Notify>) {
        *self.begin_delay.lock().unwrap() = Some((delay, started));
    }

    fn finish_pending(&self, outcome: SigninWaitOutcome) {
        if matches!(outcome, SigninWaitOutcome::Completed) {
            self.signed_in.store(true, Ordering::SeqCst);
        }
        if let Some(tx) = self.pending_completion.lock().unwrap().take() {
            let _ = tx.send(outcome);
        }
    }
}

#[async_trait]
impl Harness for FakeAiHarness {
    fn kind(&self) -> HarnessKind {
        self.kind
    }

    async fn models(&self) -> Result<Vec<AiModel>, HarnessError> {
        match &*self.models.lock().unwrap() {
            Ok(list) => Ok(list.clone()),
            Err(msg) => Err(HarnessError::CliNotFound {
                command: (*msg).to_string(),
            }),
        }
    }

    async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError> {
        Ok(vec![HarnessStatus {
            harness: self.kind,
            provider: (self.kind == HarnessKind::Pi).then(|| "anthropic".to_string()),
            signed_in: self.signed_in.load(Ordering::SeqCst),
        }])
    }

    async fn signin_begin(
        &self,
        provider: Option<&str>,
        mut abort: AbortSignal,
    ) -> Result<SigninBeginOutcome, HarnessError> {
        if self.kind == HarnessKind::Pi && provider.is_none() {
            return Err(HarnessError::InvalidParam("provider 必須".to_string()));
        }
        let delay = self.begin_delay.lock().unwrap().clone();
        if let Some((dur, started)) = delay {
            started.notify_one();
            tokio::select! {
                biased;
                () = abort.cancelled() => return Ok(SigninBeginOutcome::Cancelled),
                () = tokio::time::sleep(dur) => {}
            }
        }
        if abort.is_aborted() {
            return Ok(SigninBeginOutcome::Cancelled);
        }
        if self.next_begin_expired.swap(false, Ordering::SeqCst) {
            return Err(HarnessError::SigninExpired(
                "期限切れのサインイン URL".to_string(),
            ));
        }
        if self.signed_in.load(Ordering::SeqCst) {
            return Ok(SigninBeginOutcome::AlreadySignedIn);
        }
        let (inner_tx, inner_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();
        *self.pending_completion.lock().unwrap() = Some(inner_tx);
        tokio::spawn(async move {
            let outcome = tokio::select! {
                biased;
                () = abort.cancelled() => SigninWaitOutcome::Cancelled,
                res = inner_rx => res.unwrap_or(SigninWaitOutcome::Cancelled),
            };
            let _ = done_tx.send(outcome);
        });
        Ok(SigninBeginOutcome::Pending(PendingSignin {
            response: AiSigninBeginResponse {
                auth_url: "https://auth.example.test/device".to_string(),
                user_code: Some("TEST-1234".to_string()),
                expires_in: 600,
            },
            completion: done_rx,
            code_input: None,
        }))
    }

    async fn signin_token(&self, _provider: Option<&str>, token: &str) -> Result<(), HarnessError> {
        if token.trim().is_empty() {
            return Err(HarnessError::InvalidParam("トークンが空です".to_string()));
        }
        self.token_registered.store(true, Ordering::SeqCst);
        self.signed_in.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn start(&self, _req: RunRequest) -> Result<Run, HarnessError> {
        unreachable!("AiHandler のテストでは start は呼ばれない")
    }
}

#[tokio::test]
async fn ai_models_returns_models_and_validates_harness_and_params() {
    let pi = FakeAiHarness::new(HarnessKind::Pi, true);
    let mut server = AiTestServer::start(vec![Arc::clone(&pi) as Arc<dyn Harness>]).await;

    // 正常取得
    let reply = server
        .request(
            "ai.models",
            serde_json::to_value(AiModels {
                harness: HarnessKind::Pi,
            })
            .unwrap(),
        )
        .await;
    assert!(reply.error.is_none());
    let resp: AiModelsResponse = serde_json::from_value(reply.data).unwrap();
    assert_eq!(resp.models.len(), 1);
    assert_eq!(resp.models[0].id, "demo/model-1");
    assert_eq!(resp.models[0].efforts, vec!["low", "high"]);
    assert_eq!(resp.models[0].default_effort.as_deref(), Some("low"));

    // 未登録のハーネス → HARNESS_UNAVAILABLE
    let reply = server
        .request(
            "ai.models",
            serde_json::to_value(AiModels {
                harness: HarnessKind::ClaudeCode,
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );

    // パラメータ不正 → INVALID_PARAM
    let reply = server
        .request("ai.models", json!({ "harness": "unknown-harness" }))
        .await;
    assert_eq!(
        reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::InvalidParam)
    );
}

#[tokio::test]
async fn ai_signin_begin_does_not_block_dispatcher_and_journals_status_for_resync() {
    let pi = FakeAiHarness::new(HarnessKind::Pi, false);
    let claude = FakeAiHarness::new(HarnessKind::ClaudeCode, true);
    let started = Arc::new(Notify::new());
    pi.set_begin_delay(Duration::from_millis(300), Arc::clone(&started));

    let mut server = AiTestServer::start(vec![
        Arc::clone(&pi) as Arc<dyn Harness>,
        Arc::clone(&claude) as Arc<dyn Harness>,
    ])
    .await;

    // 遅い ai.signin.begin を送る
    let begin_req_id = server
        .send_req(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
            })
            .unwrap(),
        )
        .await;
    timeout(Duration::from_secs(2), started.notified())
        .await
        .expect("signin_begin が開始されるはず");

    // 認証 URL 待ち中でも別リクエスト（ai.models）が即座に応答する（ディスパッチャが止まらない）
    let models_start = tokio::time::Instant::now();
    let models_reply = server
        .request(
            "ai.models",
            serde_json::to_value(AiModels {
                harness: HarnessKind::ClaudeCode,
            })
            .unwrap(),
        )
        .await;
    assert!(models_reply.error.is_none());
    assert!(
        models_start.elapsed() < Duration::from_millis(200),
        "signin.begin 待ちでディスパッチャが詰まってはいけません（経過: {:?}）",
        models_start.elapsed()
    );

    // begin の応答を受け取る
    let begin_reply = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(begin_req_id.as_str())
        })
        .await;
    assert!(begin_reply.error.is_none());
    let begin_resp: AiSigninBeginResponse = serde_json::from_value(begin_reply.data).unwrap();
    assert_eq!(begin_resp.auth_url, "https://auth.example.test/device");
    assert_eq!(begin_resp.user_code.as_deref(), Some("TEST-1234"));
    assert_eq!(begin_resp.expires_in, 600);

    // 切断中にブラウザ認証が完了したとする → ジャーナルに ★ イベントが残り、conn.resync で回収できる
    let seq_before = server.welcome.current_seq;
    server.disconnect().await;
    pi.finish_pending(SigninWaitOutcome::Completed);

    // ジャーナルに ai.signin.status が記録されるのを待つ
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let recorded_seq = loop {
        let entries = server.store.list_journal().await.unwrap();
        if let Some(found) = entries
            .iter()
            .find(|e| e.seq > seq_before && e.record.event_type == "ai.signin.status")
        {
            break found.seq;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ai.signin.status がジャーナルに記録されませんでした"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let welcome2 = server.reconnect().await;
    assert!(welcome2.current_seq >= recorded_seq);

    let resync_id = server
        .send_req(
            "conn.resync",
            serde_json::to_value(ConnResync {
                last_seq: seq_before,
            })
            .unwrap(),
        )
        .await;
    let mut saw_status_event = false;
    loop {
        let env = recv_envelope(&mut server.ws, Duration::from_secs(5)).await;
        if env.kind == "ai.signin.status" && env.seq == Some(recorded_seq) {
            let status: AiSigninStatusResponse = serde_json::from_value(env.data).unwrap();
            assert!(
                status
                    .statuses
                    .iter()
                    .any(|s| s.harness == HarnessKind::Pi && s.signed_in)
            );
            saw_status_event = true;
        }
        if env.r#ref.as_deref() == Some(resync_id.as_str()) {
            assert!(env.error.is_none());
            break;
        }
    }
    assert!(
        saw_status_event,
        "再接続時の conn.resync で ai.signin.status ★ イベントが配信されるべき"
    );
}

#[tokio::test]
async fn ai_signin_begin_already_signed_in_returns_status_and_expired_returns_invalid_param() {
    let pi = FakeAiHarness::new(HarnessKind::Pi, true);
    let claude = FakeAiHarness::new(HarnessKind::ClaudeCode, false);
    claude.next_begin_expired.store(true, Ordering::SeqCst);

    let mut server = AiTestServer::start(vec![
        Arc::clone(&pi) as Arc<dyn Harness>,
        Arc::clone(&claude) as Arc<dyn Harness>,
    ])
    .await;

    // すでにログイン済みの Pi → ログインを開始せず AiSigninStatusResponse を返す
    let reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(reply.error.is_none());
    let status: AiSigninStatusResponse = serde_json::from_value(reply.data).unwrap();
    assert!(
        status
            .statuses
            .iter()
            .any(|s| s.harness == HarnessKind::Pi && s.signed_in)
    );

    // 期限切れの URL → INVALID_PARAM
    let expired_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::ClaudeCode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        expired_reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::InvalidParam)
    );
}

#[tokio::test]
async fn ai_signin_background_expiry_emits_only_non_persistent_error_event() {
    let claude = FakeAiHarness::new(HarnessKind::ClaudeCode, false);
    let mut server = AiTestServer::start(vec![Arc::clone(&claude) as Arc<dyn Harness>]).await;

    let reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::ClaudeCode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert!(reply.error.is_none());

    let journal_before = server.store.list_journal().await.unwrap().len();
    claude.finish_pending(SigninWaitOutcome::Expired);

    // 非永続の INVALID_PARAM エラーイベント 1 通だけを受け取り、★ ジャーナルは増えない
    let err_event = server
        .recv_matching(Duration::from_secs(5), |e| e.kind == "ai.signin.status")
        .await;
    assert_eq!(err_event.seq, None, "期限切れイベントは非永続であるべき");
    assert_eq!(
        err_event.error.as_ref().map(|e| e.code),
        Some(ErrorCode::InvalidParam)
    );
    let status: AiSigninStatusResponse = serde_json::from_value(err_event.data).unwrap();
    assert!(status.statuses.iter().all(|s| !s.signed_in));

    // 追加の ai.signin.status イベントが届かず、ジャーナルも増えていないことを確認する
    let extra = timeout(Duration::from_millis(150), server.ws.next()).await;
    assert!(
        extra.is_err(),
        "期限切れ時に二重配信されてはいけません: {extra:?}"
    );
    let journal_after = server.store.list_journal().await.unwrap().len();
    assert_eq!(
        journal_after, journal_before,
        "期限切れ時に ★ ジャーナルが増えてはいけません"
    );
}

// =========================================================================
// Pi 偽 CLI による begin / token / status / エラー / CLI 不在テスト
// =========================================================================

#[tokio::test]
async fn pi_fake_cli_signin_begin_token_status_and_errors() {
    let dir = TempDir::new().unwrap();
    let auth_path = dir.path().join("pi-agent").join("auth.json");
    let flag_path = dir.path().join("login-completed");

    // 偽 pi CLI:
    // - `--mode rpc`: auth.json にエントリがあればそのプロバイダをモデル一覧で返す
    // - `auth login <provider> --no-browser`: デバイスコード URL を出して flag ファイルを待ち、auth.json へ保存して終了
    let script = format!(
        r#"#!/bin/sh
AUTH_PATH="{auth}"
FLAG_PATH="{flag}"
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  while IFS= read -r line; do
    if printf '%s' "$line" | grep -q 'get_available_models'; then
      python3 - "$AUTH_PATH" <<'PY'
import json, os, sys
p = sys.argv[1]
models = []
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
    for prov in sorted(data.keys()):
        models.append({{"id": "demo-model", "provider": prov, "type": "chat", "reasoning": True}})
print(json.dumps({{"type": "response", "id": "remoru-models", "command": "get_available_models", "success": True, "data": {{"models": models}}}}), flush=True)
PY
    fi
  done
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  PROVIDER="$3"
  if [ "$PROVIDER" = "expired-prov" ]; then
    echo "Open https://auth.example.test/expired"
    echo "expires_in: 0"
    exit 0
  fi
  if [ "$PROVIDER" = "broken-prov" ]; then
    echo "no link printed here" >&2
    exit 1
  fi
  echo "Select login method: Device code login (headless)"
  echo "Open https://auth.example.test/pi-device and enter code: PI88-CODE"
  echo "Waiting for authentication..."
  i=0
  while [ ! -f "$FLAG_PATH" ] && [ "$i" -lt 100 ]; do
    sleep 0.05
    i=$((i + 1))
  done
  mkdir -p "$(dirname "$AUTH_PATH")"
  python3 - "$AUTH_PATH" "$PROVIDER" <<'PY'
import json, os, sys
p, prov = sys.argv[1], sys.argv[2]
data = {{}}
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
data[prov] = {{"type": "oauth", "access": "a", "refresh": "r", "expires": 9999999999999}}
with open(p, "w") as f:
    json.dump(data, f)
PY
  exit 0
fi
exit 1
"#,
        auth = auth_path.display(),
        flag = flag_path.display()
    );
    let fake_pi = write_executable_script(dir.path(), "fake-pi", &script);
    let harness = Arc::new(
        PiHarness::with_command(&fake_pi)
            .with_auth_path(&auth_path)
            .with_rpc_timeout(Duration::from_secs(5)),
    );

    let mut server = AiTestServer::start(vec![harness as Arc<dyn Harness>]).await;

    // 1. 初期状態は未サインイン（★ イベントもジャーナルに記録）
    let status_reply = server.request("ai.signin.status", json!({})).await;
    assert!(status_reply.error.is_none());
    let status: AiSigninStatusResponse = serde_json::from_value(status_reply.data).unwrap();
    assert!(status.statuses.iter().any(|s| s.harness == HarnessKind::Pi
        && s.provider.as_deref() == Some("openai-codex")
        && !s.signed_in));

    // 2. Pi で provider 省略 → INVALID_PARAM
    let missing_prov = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        missing_prov.error.as_ref().map(|e| e.code),
        Some(ErrorCode::InvalidParam)
    );

    // 3. 期限切れ出力 → INVALID_PARAM
    let expired_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("expired-prov".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        expired_reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::InvalidParam)
    );

    // 4. URL の出ない異常終了 → HARNESS_UNAVAILABLE（パニックしない）
    let broken_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("broken-prov".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        broken_reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );

    // 5. ai.signin.begin でデバイスコード URL を取得し、完了後に ★ ai.signin.status が届く
    let begin_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("openai-codex".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(begin_reply.error.is_none());
    let begin_resp: AiSigninBeginResponse = serde_json::from_value(begin_reply.data).unwrap();
    assert_eq!(begin_resp.auth_url, "https://auth.example.test/pi-device");
    assert_eq!(begin_resp.user_code.as_deref(), Some("PI88-CODE"));
    assert_eq!(begin_resp.expires_in, 600);

    fs::write(&flag_path, "done").unwrap();
    let status_event = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.kind == "ai.signin.status"
                && e.seq.is_some()
                && serde_json::from_value::<AiSigninStatusResponse>(e.data.clone())
                    .map(|st| {
                        st.statuses
                            .iter()
                            .any(|s| s.provider.as_deref() == Some("openai-codex") && s.signed_in)
                    })
                    .unwrap_or(false)
        })
        .await;
    assert!(status_event.seq.is_some());

    // 6. すでにログイン済みプロバイダへ再度 begin → 開始せず AiSigninStatusResponse を返す
    let already_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("openai-codex".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(already_reply.error.is_none());
    let already_status: AiSigninStatusResponse =
        serde_json::from_value(already_reply.data).unwrap();
    assert!(
        already_status
            .statuses
            .iter()
            .any(|s| s.provider.as_deref() == Some("openai-codex") && s.signed_in)
    );

    // 7. ai.signin.token で opencode-go を登録 → auth.json（0600）へ保存され signedIn: true
    let ephemeral_input = format!("ephemeral-input-{}", std::process::id());
    let token_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("opencode-go".to_string()),
                token: ephemeral_input,
            })
            .unwrap(),
        )
        .await;
    assert!(token_reply.error.is_none());
    let token_status: AiSigninStatusResponse = serde_json::from_value(token_reply.data).unwrap();
    assert!(
        token_status
            .statuses
            .iter()
            .any(|s| s.provider.as_deref() == Some("opencode-go") && s.signed_in)
    );
    assert!(
        token_status
            .statuses
            .iter()
            .any(|s| s.provider.as_deref() == Some("openai-codex") && s.signed_in),
        "既存の認証エントリが消えていないこと"
    );

    let mode = fs::metadata(&auth_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "auth.json は 0600 で保存されるべき");
    let saved: Value = serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    assert_eq!(saved["opencode-go"]["type"], "api_key");
    assert!(
        saved["opencode-go"]["key"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
}

// =========================================================================
// OpenCode モック HTTP サーバーによる begin / token / status / 期限切れテスト
// =========================================================================

#[derive(Clone)]
struct MockOpenCodeState {
    signed_in: Arc<AtomicBool>,
    oauth_status: Arc<Mutex<String>>,
    begin_expired: Arc<AtomicBool>,
    key_calls: Arc<AtomicUsize>,
    oauth_calls: Arc<AtomicUsize>,
    reject_key_with_400: Arc<AtomicBool>,
}

async fn start_mock_opencode_server(
    state: MockOpenCodeState,
) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/api/integration",
            get(|State(st): State<MockOpenCodeState>| async move {
                let conns = if st.signed_in.load(Ordering::SeqCst) {
                    json!([{ "type": "credential", "id": "cred_1", "label": "Key", "method": "key" }])
                } else {
                    json!([])
                };
                Json(json!({
                    "location": { "directory": "/workspace" },
                    "data": [
                        {
                            "id": "opencode",
                            "name": "OpenCode Console",
                            "methods": [
                                { "type": "key" },
                                { "id": "device", "type": "oauth", "label": "OpenCode Console account" }
                            ],
                            "connections": conns
                        },
                        {
                            "id": "opencode-go",
                            "name": "OpenCode Go",
                            "methods": [
                                { "type": "key" }
                            ],
                            "connections": []
                        }
                    ]
                }))
            }),
        )
        .route(
            "/api/integration/{id}/connect/oauth",
            post(|State(st): State<MockOpenCodeState>| async move {
                st.oauth_calls.fetch_add(1, Ordering::SeqCst);
                let (created, expires) = if st.begin_expired.load(Ordering::SeqCst) {
                    (1_796_274_925_000_i64, 1_796_274_325_000_i64)
                } else {
                    (1_796_274_325_000_i64, 1_796_274_925_000_i64)
                };
                Json(json!({
                    "location": { "directory": "/workspace" },
                    "data": {
                        "attemptID": "con_mock_01",
                        "url": "https://opencode.ai/console/device?user_code=OC42-CODE",
                        "instructions": "Enter code: OC42-CODE",
                        "mode": "auto",
                        "time": { "created": created, "expires": expires }
                    }
                }))
            }),
        )
        .route(
            "/api/integration/{id}/connect/oauth/{attempt}",
            get(|State(st): State<MockOpenCodeState>| async move {
                let status = st.oauth_status.lock().unwrap().clone();
                if status == "complete" {
                    st.signed_in.store(true, Ordering::SeqCst);
                }
                Json(json!({
                    "location": { "directory": "/workspace" },
                    "data": {
                        "status": status,
                        "time": { "created": 1_796_274_325_000_i64, "expires": 1_796_274_925_000_i64 }
                    }
                }))
            })
            .delete(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/api/integration/{id}/connect/key",
            post(
                |State(st): State<MockOpenCodeState>, Json(body): Json<Value>| async move {
                    st.key_calls.fetch_add(1, Ordering::SeqCst);
                    if st.reject_key_with_400.load(Ordering::SeqCst) {
                        // わざと入力を含めた応答を返しても host 側がエラー文へ転載しないことを検証する
                        let echoed = body
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "message": format!("bad key: {echoed}") })),
                        );
                    }
                    if body
                        .get("key")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                    {
                        st.signed_in.store(true, Ordering::SeqCst);
                        return (StatusCode::NO_CONTENT, Json(Value::Null));
                    }
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "message": "missing key" })),
                    )
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn opencode_mock_server_signin_oauth_expiry_and_token() {
    let mock_state = MockOpenCodeState {
        signed_in: Arc::new(AtomicBool::new(false)),
        oauth_status: Arc::new(Mutex::new("pending".to_string())),
        begin_expired: Arc::new(AtomicBool::new(false)),
        key_calls: Arc::new(AtomicUsize::new(0)),
        oauth_calls: Arc::new(AtomicUsize::new(0)),
        reject_key_with_400: Arc::new(AtomicBool::new(false)),
    };
    let (base_url, mock_handle) = start_mock_opencode_server(mock_state.clone()).await;

    let harness = Arc::new(
        OpenCodeHarness::with_server_url(base_url, "test-pass")
            .with_oauth_poll_interval(Duration::from_millis(30)),
    );
    let mut server = AiTestServer::start(vec![harness as Arc<dyn Harness>]).await;

    // 1. 未サインイン状態
    let status_reply = server.request("ai.signin.status", json!({})).await;
    let status: AiSigninStatusResponse = serde_json::from_value(status_reply.data).unwrap();
    assert_eq!(
        status.statuses,
        vec![HarnessStatus {
            harness: HarnessKind::Opencode,
            provider: None,
            signed_in: false,
        }]
    );

    // 2. 開始時点で期限切れのタイムスタンプ → INVALID_PARAM
    mock_state.begin_expired.store(true, Ordering::SeqCst);
    let expired_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Opencode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        expired_reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::InvalidParam)
    );
    mock_state.begin_expired.store(false, Ordering::SeqCst);

    // 3. OAuth 開始 → authUrl / userCode / expiresIn が返り、ポーリングで complete を検知して ★ イベントが飛ぶ
    let begin_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Opencode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert!(begin_reply.error.is_none());
    let begin_resp: AiSigninBeginResponse = serde_json::from_value(begin_reply.data).unwrap();
    assert_eq!(
        begin_resp.auth_url,
        "https://opencode.ai/console/device?user_code=OC42-CODE"
    );
    assert_eq!(begin_resp.user_code.as_deref(), Some("OC42-CODE"));
    assert_eq!(begin_resp.expires_in, 600);

    *mock_state.oauth_status.lock().unwrap() = "complete".to_string();
    let status_event = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.kind == "ai.signin.status"
                && e.seq.is_some()
                && serde_json::from_value::<AiSigninStatusResponse>(e.data.clone())
                    .map(|st| {
                        st.statuses
                            .iter()
                            .any(|s| s.harness == HarnessKind::Opencode && s.signed_in)
                    })
                    .unwrap_or(false)
        })
        .await;
    assert!(status_event.seq.is_some());

    // 4. すでにサインイン済みなら /connect/oauth を呼ばず状態を返す
    let calls_before = mock_state.oauth_calls.load(Ordering::SeqCst);
    let already_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Opencode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert!(already_reply.error.is_none());
    assert_eq!(mock_state.oauth_calls.load(Ordering::SeqCst), calls_before);

    // 5. API キー登録が失敗してもエラー文にトークンが含まれないこと
    mock_state.signed_in.store(false, Ordering::SeqCst);
    mock_state.reject_key_with_400.store(true, Ordering::SeqCst);
    let canary = format!("canary-never-leak-{}", std::process::id());
    let err_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Opencode,
                provider: None,
                token: canary.clone(),
            })
            .unwrap(),
        )
        .await;
    let err = err_reply.error.expect("400 応答はエラーになるべき");
    assert_eq!(err.code, ErrorCode::InvalidParam);
    assert!(
        !err.message.contains(&canary),
        "エラー文にトークンを含めてはいけません"
    );

    // 6. API キー登録成功 → 状態が signedIn: true になり ★ イベントが記録される
    mock_state
        .reject_key_with_400
        .store(false, Ordering::SeqCst);
    let token_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Opencode,
                provider: None,
                token: canary,
            })
            .unwrap(),
        )
        .await;
    assert!(token_reply.error.is_none());
    let token_status: AiSigninStatusResponse = serde_json::from_value(token_reply.data).unwrap();
    assert!(
        token_status
            .statuses
            .iter()
            .any(|s| s.harness == HarnessKind::Opencode && s.signed_in)
    );
    assert!(mock_state.key_calls.load(Ordering::SeqCst) >= 2);

    // 7. ポーリング中にサーバーが expired を返した場合 → INVALID_PARAM エラーイベントと未サインインの ★ イベント
    mock_state.signed_in.store(false, Ordering::SeqCst);
    *mock_state.oauth_status.lock().unwrap() = "expired".to_string();
    let begin_again = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Opencode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert!(begin_again.error.is_none());

    let err_event = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.kind == "ai.signin.status" && e.error.is_some()
        })
        .await;
    assert_eq!(
        err_event.error.as_ref().map(|e| e.code),
        Some(ErrorCode::InvalidParam)
    );

    mock_handle.abort();
}

// =========================================================================
// Claude Code 偽 CLI による begin / token / status テスト
// =========================================================================

#[tokio::test]
async fn claude_code_fake_cli_signin_begin_token_and_status() {
    let dir = TempDir::new().unwrap();
    let config_dir = dir.path().join("claude-cfg");
    let flag_path = dir.path().join("claude-login-done");
    let oauth_marker = dir.path().join("claude-oauth-ok");

    // 偽 claude CLI:
    // - `auth status --json`: settings.json の env にキーがあるか oauth_marker があれば loggedIn: true
    // - `auth login`: URL を出して flag を待ち、oauth_marker を作って終了
    let script = format!(
        r#"#!/bin/sh
CFG_DIR="${{CLAUDE_CONFIG_DIR:-{cfg}}}"
FLAG_PATH="{flag}"
MARKER="{marker}"
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  if [ -f "$MARKER" ]; then
    echo '{{"loggedIn": true, "authMethod": "claude.ai"}}'
    exit 0
  fi
  if [ -f "$CFG_DIR/settings.json" ]; then
    if python3 - "$CFG_DIR/settings.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    d = json.load(f)
env = d.get("env", {{}})
ok = bool(env.get("ANTHROPIC_API_KEY") or env.get("CLAUDE_CODE_OAUTH_TOKEN"))
sys.exit(0 if ok else 1)
PY
    then
      echo '{{"loggedIn": true, "authMethod": "api_key"}}'
      exit 0
    fi
  fi
  echo '{{"loggedIn": false, "authMethod": "none"}}'
  exit 1
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "Opening browser to sign in..."
  echo "If the browser didn't open, visit:"
  echo "https://claude.ai/oauth/authorize?z-fake-session"
  printf "Paste code here if prompted > "
  i=0
  while [ ! -f "$FLAG_PATH" ] && [ "$i" -lt 100 ]; do
    sleep 0.05
    i=$((i + 1))
  done
  touch "$MARKER"
  exit 0
fi
exit 1
"#,
        cfg = config_dir.display(),
        flag = flag_path.display(),
        marker = oauth_marker.display()
    );
    let fake_claude = write_executable_script(dir.path(), "fake-claude", &script);
    let harness = Arc::new(
        ClaudeCodeHarness::with_command(&fake_claude)
            .with_config_dir(&config_dir)
            .with_auth_timeout(Duration::from_secs(5)),
    );

    let mut server = AiTestServer::start(vec![harness as Arc<dyn Harness>]).await;

    // 1. 未サインイン状態
    let status_reply = server.request("ai.signin.status", json!({})).await;
    let status: AiSigninStatusResponse = serde_json::from_value(status_reply.data).unwrap();
    assert_eq!(
        status.statuses,
        vec![HarnessStatus {
            harness: HarnessKind::ClaudeCode,
            provider: None,
            signed_in: false,
        }]
    );

    // 2. ai.signin.begin → URL が返り、完了後に ★ ai.signin.status が届く
    let begin_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::ClaudeCode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert!(begin_reply.error.is_none());
    let begin_resp: AiSigninBeginResponse = serde_json::from_value(begin_reply.data).unwrap();
    assert_eq!(
        begin_resp.auth_url,
        "https://claude.ai/oauth/authorize?z-fake-session"
    );
    assert_eq!(begin_resp.user_code, None);
    assert_eq!(begin_resp.expires_in, 600);

    fs::write(&flag_path, "done").unwrap();
    let status_event = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.kind == "ai.signin.status"
                && e.seq.is_some()
                && serde_json::from_value::<AiSigninStatusResponse>(e.data.clone())
                    .map(|st| {
                        st.statuses
                            .iter()
                            .any(|s| s.harness == HarnessKind::ClaudeCode && s.signed_in)
                    })
                    .unwrap_or(false)
        })
        .await;
    assert!(status_event.seq.is_some());

    // 3. マーカーを消して未サインインへ戻し、ai.signin.token で settings.json へ登録する
    fs::remove_file(&oauth_marker).unwrap();
    fs::create_dir_all(&config_dir).unwrap();
    let settings_path = config_dir.join("settings.json");
    fs::write(&settings_path, r#"{"theme":"dark","env":{"KEEP":"1"}}"#).unwrap();

    let ephemeral_key = format!("ephemeral-claude-{}", std::process::id());
    let token_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::ClaudeCode,
                provider: None,
                token: ephemeral_key,
            })
            .unwrap(),
        )
        .await;
    assert!(token_reply.error.is_none());
    let token_status: AiSigninStatusResponse = serde_json::from_value(token_reply.data).unwrap();
    assert!(
        token_status
            .statuses
            .iter()
            .any(|s| s.harness == HarnessKind::ClaudeCode && s.signed_in)
    );

    let mode = fs::metadata(&settings_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "settings.json は 0600 で保存されるべき");
    let saved: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(saved["theme"], "dark", "既存設定を壊さないこと");
    assert_eq!(saved["env"]["KEEP"], "1", "既存の env を壊さないこと");
    assert!(
        saved["env"]["ANTHROPIC_API_KEY"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // 4. OAuth トークン形式（sk-ant-oat...）は CLAUDE_CODE_OAUTH_TOKEN へ保存される
    let oauth_input = format!("sk-ant-oat-ephemeral-{}", std::process::id());
    let oauth_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::ClaudeCode,
                provider: None,
                token: oauth_input,
            })
            .unwrap(),
        )
        .await;
    assert!(oauth_reply.error.is_none());
    let saved2: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert!(
        saved2["env"]["CLAUDE_CODE_OAUTH_TOKEN"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // 5. 空や改行入りトークンは INVALID_PARAM で拒否される
    let bad_token_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::ClaudeCode,
                provider: None,
                token: "line1\nline2".to_string(),
            })
            .unwrap(),
        )
        .await;
    let bad_err = bad_token_reply.error.expect("改行入りトークンはエラー");
    assert_eq!(bad_err.code, ErrorCode::InvalidParam);
    assert!(!bad_err.message.contains("line1"));
}

#[tokio::test]
async fn cli_signin_url_timeout_returns_error_and_terminates_child() {
    let dir = TempDir::new().unwrap();
    let pid_file = dir.path().join("child.pid");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{{"loggedIn": false}}'
  exit 1
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo $$ > "{pid_file}"
  sleep 30
  exit 0
fi
exit 1
"#,
        pid_file = pid_file.display()
    );
    let fake_cli = write_executable_script(dir.path(), "slow-claude", &script);
    let harness = Arc::new(
        ClaudeCodeHarness::with_command(&fake_cli).with_auth_timeout(Duration::from_millis(250)),
    );
    let mut server = AiTestServer::start(vec![harness as Arc<dyn Harness>]).await;

    let reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::ClaudeCode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );

    // タイムアウト後に子プロセスが放置されていないこと
    if let Ok(pid_str) = fs::read_to_string(&pid_file)
        && let Ok(raw_pid) = pid_str.trim().parse::<i32>()
    {
        let pgid = nix::unistd::Pid::from_raw(raw_pid);
        assert!(
            !crate::harness::process::is_group_alive(pgid),
            "タイムアウト後にログイン子プロセスが残ってはいけません"
        );
    }
}

// =========================================================================
// CLI 不在時は全ハーネスで HARNESS_UNAVAILABLE を返す
// =========================================================================

#[tokio::test]
async fn missing_cli_returns_harness_unavailable_for_all_three_harnesses() {
    let pi = Arc::new(PiHarness::with_command("remoru-missing-pi-cli-xyz"));
    let opencode = Arc::new(OpenCodeHarness::with_command(
        "remoru-missing-opencode-cli-xyz",
    ));
    let claude = Arc::new(ClaudeCodeHarness::with_command(
        "remoru-missing-claude-cli-xyz",
    ));

    let mut server = AiTestServer::start(vec![
        pi as Arc<dyn Harness>,
        opencode as Arc<dyn Harness>,
        claude as Arc<dyn Harness>,
    ])
    .await;

    for (kind, provider) in [
        (HarnessKind::Pi, Some("anthropic".to_string())),
        (HarnessKind::Opencode, None),
        (HarnessKind::ClaudeCode, None),
    ] {
        let models_reply = server
            .request(
                "ai.models",
                serde_json::to_value(AiModels { harness: kind }).unwrap(),
            )
            .await;
        assert_eq!(
            models_reply.error.as_ref().map(|e| e.code),
            Some(ErrorCode::HarnessUnavailable),
            "{kind:?} の ai.models は HARNESS_UNAVAILABLE であるべき"
        );

        let begin_reply = server
            .request(
                "ai.signin.begin",
                serde_json::to_value(AiSigninBegin {
                    harness: kind,
                    provider: provider.clone(),
                })
                .unwrap(),
            )
            .await;
        assert_eq!(
            begin_reply.error.as_ref().map(|e| e.code),
            Some(ErrorCode::HarnessUnavailable),
            "{kind:?} の ai.signin.begin は HARNESS_UNAVAILABLE であるべき"
        );

        let token_reply = server
            .request(
                "ai.signin.token",
                serde_json::to_value(AiSigninToken {
                    harness: kind,
                    provider,
                    token: format!("ephemeral-{}", std::process::id()),
                })
                .unwrap(),
            )
            .await;
        assert_eq!(
            token_reply.error.as_ref().map(|e| e.code),
            Some(ErrorCode::HarnessUnavailable),
            "{kind:?} の ai.signin.token は HARNESS_UNAVAILABLE であるべき"
        );
    }

    // 全ハーネスが CLI 不在でも ai.signin.status は 3 ハーネスすべてを未サインインで返す
    let journal_before = server.store.list_journal().await.unwrap().len();
    let status_reply = server.request("ai.signin.status", json!({})).await;
    assert!(status_reply.error.is_none());
    assert_eq!(status_reply.seq, None);
    let status: AiSigninStatusResponse = serde_json::from_value(status_reply.data).unwrap();
    assert_eq!(
        status.statuses,
        vec![
            HarnessStatus {
                harness: HarnessKind::Pi,
                provider: None,
                signed_in: false,
            },
            HarnessStatus {
                harness: HarnessKind::Opencode,
                provider: None,
                signed_in: false,
            },
            HarnessStatus {
                harness: HarnessKind::ClaudeCode,
                provider: None,
                signed_in: false,
            },
        ]
    );
    assert_eq!(
        server.store.list_journal().await.unwrap().len(),
        journal_before,
        "ai.signin.status の pull 要求で ★ ジャーナルが増えてはいけません"
    );
}

// =========================================================================
// レビュー指摘の回帰テスト（秘密値非漏洩・世代逆転・停止完了待ち・EOF 後タイムアウト・pull 非永続・3 ハーネス揃い）
// =========================================================================

#[derive(Clone, Default)]
struct LogCaptureWriter {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl std::io::Write for LogCaptureWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCaptureWriter {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// 指摘 1 & 5: 外部 CLI の stderr・OpenCode の OAuth 失敗本文（data.message）・HTTP 失敗本文が
/// エラー文・ログ・ジャーナルのいずれにも漏れないこと、および失敗時に ★ が増えないことを確認する。
#[test]
fn signin_failure_never_leaks_external_body_to_error_log_or_journal() {
    let capture = LogCaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("テスト用ランタイムの作成に失敗");

    let _guard = tracing::subscriber::set_default(subscriber);

    rt.block_on(async {
        let dir = TempDir::new().unwrap();
        let cli_canary = format!("cli-secret-canary-{}", std::process::id());
        let oauth_canary = format!("oauth-secret-canary-{}", std::process::id());
        let http_canary = format!("http-secret-canary-{}", std::process::id());
        let secret_url = format!("https://secret.example.test/leak-{}", std::process::id());

        // 1. CLI ログインコマンドが失敗するケース（URL なしで即失敗・URL 出力後に stderr を出して失敗）
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{{"loggedIn": false}}'
  exit 1
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  if [ -f "{dir}/emit-url-then-fail" ]; then
    echo "Open {secret_url}"
    sleep 0.1
    echo "fatal after url: {cli_canary} {secret_url}" >&2
    exit 1
  fi
  echo "fatal: {cli_canary}" >&2
  exit 1
fi
exit 1
"#,
            dir = dir.path().display()
        );
        let fake_claude = write_executable_script(dir.path(), "leak-claude", &script);
        let claude_harness = Arc::new(
            ClaudeCodeHarness::with_command(&fake_claude).with_auth_timeout(Duration::from_secs(5)),
        );

        // 2. OpenCode の OAuth ポーリングが data.message に秘密値・URL を入れて failed を返すケース、
        //    および POST /connect/oauth が 500 で秘密値入り本文を返すケース
        #[derive(Clone)]
        struct LeakOpenCodeState {
            fail_begin_500: Arc<AtomicBool>,
            oauth_msg: String,
            http_msg: String,
        }

        let oc_state = LeakOpenCodeState {
            fail_begin_500: Arc::new(AtomicBool::new(false)),
            oauth_msg: format!("{oauth_canary} {secret_url}"),
            http_msg: format!("server error: {http_canary}"),
        };
        let oc_app = Router::new()
            .route(
                "/api/integration",
                get(|| async {
                    Json(json!({
                        "data": [{
                            "id": "opencode",
                            "methods": [{ "id": "device", "type": "oauth" }],
                            "connections": []
                        }]
                    }))
                }),
            )
            .route(
                "/api/integration/{id}/connect/oauth",
                post(|State(st): State<LeakOpenCodeState>| async move {
                    if st.fail_begin_500.load(Ordering::SeqCst) {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({ "message": st.http_msg })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "data": {
                                "attemptID": "con_leak_01",
                                "url": "https://opencode.ai/console/device",
                                "instructions": "Enter code: LEAK-0001",
                                "time": { "created": 1_796_274_325_000_i64, "expires": 1_796_274_925_000_i64 }
                            }
                        })),
                    )
                }),
            )
            .route(
                "/api/integration/{id}/connect/oauth/{attempt}",
                get(|State(st): State<LeakOpenCodeState>| async move {
                    Json(json!({
                        "data": {
                            "status": "failed",
                            "message": st.oauth_msg,
                            "time": { "created": 1_796_274_325_000_i64, "expires": 1_796_274_925_000_i64 }
                        }
                    }))
                })
                .delete(|| async { StatusCode::NO_CONTENT }),
            )
            .with_state(oc_state.clone());

        let oc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let oc_addr = oc_listener.local_addr().unwrap();
        let oc_handle = tokio::spawn(async move {
            let _ = axum::serve(oc_listener, oc_app).await;
        });
        let opencode_harness = Arc::new(
            OpenCodeHarness::with_server_url(format!("http://{oc_addr}"), "test-pass")
                .with_oauth_poll_interval(Duration::from_millis(20)),
        );

        let mut server = AiTestServer::start(vec![
            claude_harness as Arc<dyn Harness>,
            opencode_harness as Arc<dyn Harness>,
        ])
        .await;

        // A-1. Claude CLI の stderr 秘密値がエラー文に出ない
        let cli_reply = server
            .request(
                "ai.signin.begin",
                serde_json::to_value(AiSigninBegin {
                    harness: HarnessKind::ClaudeCode,
                    provider: None,
                })
                .unwrap(),
            )
            .await;
        let cli_err = cli_reply.error.expect("失敗 CLI はエラー応答を返すべき");
        assert_eq!(cli_err.code, ErrorCode::HarnessUnavailable);
        assert!(!cli_err.message.contains(&cli_canary));

        // A-2. URL 出力後に stderr 秘密値・URL を出して終了した CLI のバックグラウンド失敗でも漏れない
        fs::write(dir.path().join("emit-url-then-fail"), "1").unwrap();
        let cli_begin2 = server
            .request(
                "ai.signin.begin",
                serde_json::to_value(AiSigninBegin {
                    harness: HarnessKind::ClaudeCode,
                    provider: None,
                })
                .unwrap(),
            )
            .await;
        assert!(cli_begin2.error.is_none());
        let cli_fail_event = server
            .recv_matching(Duration::from_secs(5), |e| e.kind == "ai.signin.status")
            .await;
        assert_eq!(cli_fail_event.seq, None);
        let cli_fail_err = cli_fail_event
            .error
            .expect("バックグラウンド失敗には error が付くべき");
        assert_eq!(cli_fail_err.code, ErrorCode::HarnessUnavailable);
        assert!(!cli_fail_err.message.contains(&cli_canary));
        assert!(!cli_fail_err.message.contains(&secret_url));

        // B. OpenCode OAuth 開始の HTTP 500 本文がエラー文に出ない
        oc_state.fail_begin_500.store(true, Ordering::SeqCst);
        let http_reply = server
            .request(
                "ai.signin.begin",
                serde_json::to_value(AiSigninBegin {
                    harness: HarnessKind::Opencode,
                    provider: None,
                })
                .unwrap(),
            )
            .await;
        let http_err = http_reply.error.expect("HTTP 500 はエラー応答を返すべき");
        assert_eq!(http_err.code, ErrorCode::HarnessUnavailable);
        assert!(!http_err.message.contains(&http_canary));
        oc_state.fail_begin_500.store(false, Ordering::SeqCst);

        // C. OpenCode OAuth ポーリング失敗で data.message がエラー文・ログ・ジャーナルに出ない＆二重配信しない
        let journal_before = server.store.list_journal().await.unwrap().len();
        let begin_reply = server
            .request(
                "ai.signin.begin",
                serde_json::to_value(AiSigninBegin {
                    harness: HarnessKind::Opencode,
                    provider: None,
                })
                .unwrap(),
            )
            .await;
        assert!(begin_reply.error.is_none());

        let err_event = server
            .recv_matching(Duration::from_secs(5), |e| e.kind == "ai.signin.status")
            .await;
        assert_eq!(err_event.seq, None, "失敗イベントは非永続であるべき");
        let err_body = err_event.error.expect("失敗イベントには error が付くべき");
        assert_eq!(err_body.code, ErrorCode::HarnessUnavailable);
        assert!(!err_body.message.contains(&oauth_canary));
        assert!(!err_body.message.contains(&secret_url));

        // 失敗時の二重配信が無いことと ★ ジャーナルが増えていないこと
        let extra = timeout(Duration::from_millis(150), server.ws.next()).await;
        assert!(extra.is_err(), "失敗時に二重配信されてはいけません");
        let journal_entries = server.store.list_journal().await.unwrap();
        assert_eq!(
            journal_entries.len(),
            journal_before,
            "失敗時に ★ ジャーナルが増えてはいけません"
        );
        for entry in &journal_entries {
            let payload_str = entry.record.data.to_string();
            assert!(!payload_str.contains(&cli_canary));
            assert!(!payload_str.contains(&oauth_canary));
            assert!(!payload_str.contains(&http_canary));
            assert!(!payload_str.contains(&secret_url));
        }

        // ログ全体にも秘密値・認証 URL が一切含まれていないこと
        let logs = String::from_utf8_lossy(&capture.buf.lock().unwrap()).into_owned();
        assert!(!logs.contains(&cli_canary), "ログに CLI 秘密値が漏れました");
        assert!(
            !logs.contains(&oauth_canary),
            "ログに OAuth 失敗本文が漏れました"
        );
        assert!(
            !logs.contains(&http_canary),
            "ログに HTTP 失敗本文が漏れました"
        );
        assert!(
            !logs.contains(&secret_url),
            "ログに認証 URL が漏れました"
        );

        oc_handle.abort();
    });
}

/// 指摘 2: 先行要求 A の URL 取得が遅く後続要求 B が先に返っても、
/// 古い世代 A が新しい世代 B を中断せず破棄され、B の完了が正しく反映されることを確認する。
#[tokio::test]
async fn signin_begin_generation_inversion_discards_older_and_keeps_newer() {
    struct GatedGenerationHarness {
        call_count: AtomicUsize,
        signed_in: AtomicBool,
        a_started: Arc<Notify>,
        a_release: Arc<Notify>,
        a_aborted: Arc<AtomicBool>,
        b_aborted: Arc<AtomicBool>,
        b_finish_tx: Mutex<Option<oneshot::Sender<SigninWaitOutcome>>>,
    }

    #[async_trait]
    impl Harness for GatedGenerationHarness {
        fn kind(&self) -> HarnessKind {
            HarnessKind::ClaudeCode
        }

        async fn models(&self) -> Result<Vec<AiModel>, HarnessError> {
            Ok(vec![])
        }

        async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError> {
            Ok(vec![HarnessStatus {
                harness: HarnessKind::ClaudeCode,
                provider: None,
                signed_in: self.signed_in.load(Ordering::SeqCst),
            }])
        }

        async fn signin_begin(
            &self,
            _provider: Option<&str>,
            mut abort: AbortSignal,
        ) -> Result<SigninBeginOutcome, HarnessError> {
            let n = self.call_count.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // 先行要求 A: わざと中断通知を待たずにゲート解除まで遅らせ、B より後に返る状況を作る
                self.a_started.notify_one();
                self.a_release.notified().await;
                let a_aborted = Arc::clone(&self.a_aborted);
                let (done_tx, done_rx) = oneshot::channel();
                tokio::spawn(async move {
                    abort.cancelled().await;
                    a_aborted.store(true, Ordering::SeqCst);
                    let _ = done_tx.send(SigninWaitOutcome::Cancelled);
                });
                Ok(SigninBeginOutcome::Pending(PendingSignin {
                    response: AiSigninBeginResponse {
                        auth_url: "https://auth.example.test/old-a".to_string(),
                        user_code: None,
                        expires_in: 600,
                    },
                    completion: done_rx,
                    code_input: None,
                }))
            } else {
                // 後続要求 B: 即座に返る
                let b_aborted = Arc::clone(&self.b_aborted);
                let (inner_tx, inner_rx) = oneshot::channel();
                *self.b_finish_tx.lock().unwrap() = Some(inner_tx);
                let (done_tx, done_rx) = oneshot::channel();
                tokio::spawn(async move {
                    let outcome = tokio::select! {
                        biased;
                        () = abort.cancelled() => {
                            b_aborted.store(true, Ordering::SeqCst);
                            SigninWaitOutcome::Cancelled
                        }
                        res = inner_rx => res.unwrap_or(SigninWaitOutcome::Cancelled),
                    };
                    let _ = done_tx.send(outcome);
                });
                Ok(SigninBeginOutcome::Pending(PendingSignin {
                    response: AiSigninBeginResponse {
                        auth_url: "https://auth.example.test/new-b".to_string(),
                        user_code: None,
                        expires_in: 600,
                    },
                    completion: done_rx,
                    code_input: None,
                }))
            }
        }

        async fn signin_token(
            &self,
            _provider: Option<&str>,
            _token: &str,
        ) -> Result<(), HarnessError> {
            Ok(())
        }

        async fn start(&self, _req: RunRequest) -> Result<Run, HarnessError> {
            unreachable!()
        }
    }

    let harness = Arc::new(GatedGenerationHarness {
        call_count: AtomicUsize::new(0),
        signed_in: AtomicBool::new(false),
        a_started: Arc::new(Notify::new()),
        a_release: Arc::new(Notify::new()),
        a_aborted: Arc::new(AtomicBool::new(false)),
        b_aborted: Arc::new(AtomicBool::new(false)),
        b_finish_tx: Mutex::new(None),
    });
    let mut server = AiTestServer::start(vec![Arc::clone(&harness) as Arc<dyn Harness>]).await;

    // 1. 先行要求 A を送り、signin_begin に入ったことを確認
    let req_a = server
        .send_req(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::ClaudeCode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    timeout(Duration::from_secs(2), harness.a_started.notified())
        .await
        .expect("先行要求 A が開始されるはず");

    // 2. 後続要求 B を送り、先に成功応答が返ることを確認
    let reply_b = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::ClaudeCode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert!(reply_b.error.is_none());
    let resp_b: AiSigninBeginResponse = serde_json::from_value(reply_b.data).unwrap();
    assert_eq!(resp_b.auth_url, "https://auth.example.test/new-b");

    // 3. 遅延していた先行要求 A を返す → 古い世代として中断・破棄され、B は生き残る
    harness.a_release.notify_one();
    let reply_a = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(req_a.as_str())
        })
        .await;
    assert!(
        reply_a.error.is_some(),
        "世代逆転した古い要求 A は破棄（エラー応答）されるべき"
    );
    assert!(
        harness.a_aborted.load(Ordering::SeqCst),
        "古い世代 A の PendingSignin は中断されるべき"
    );
    assert!(
        !harness.b_aborted.load(Ordering::SeqCst),
        "新しい世代 B が古い世代 A に中断されてはいけません"
    );

    // 4. 新しい世代 B が完了すると ★ ai.signin.status が届く
    harness.signed_in.store(true, Ordering::SeqCst);
    harness
        .b_finish_tx
        .lock()
        .unwrap()
        .take()
        .unwrap()
        .send(SigninWaitOutcome::Completed)
        .unwrap();

    let status_event = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.kind == "ai.signin.status" && e.seq.is_some()
        })
        .await;
    let status: AiSigninStatusResponse = serde_json::from_value(status_event.data).unwrap();
    assert!(
        status
            .statuses
            .iter()
            .any(|s| s.harness == HarnessKind::ClaudeCode && s.signed_in)
    );
}

/// 指摘 3: トークン保存の前に進行中（待機中および開始途中）の認証 CLI の終了完了を待ち、
/// 保存したトークンが後から CLI の終了処理に上書きされないことを確認する。
#[tokio::test]
async fn signin_token_waits_for_active_and_starting_cli_exit_before_writing() {
    let dir = TempDir::new().unwrap();
    let auth_path = dir.path().join("pi-agent").join("auth.json");
    let pid_file = dir.path().join("login.pid");
    let started_file = dir.path().join("login.started");

    // 偽 pi CLI:
    // - `openai-codex`: URL を出したあと待機し、SIGTERM を受けると 200ms 後に古い内容を auth.json へ書いて終了する
    // - `anthropic`: URL を出す前（開始途中）に待機し、SIGTERM を受けると 200ms 後に古い内容を auth.json へ書いて終了する
    let script = format!(
        r#"#!/bin/sh
AUTH_PATH="{auth}"
PID_FILE="{pid}"
STARTED_FILE="{started}"
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  while IFS= read -r line; do
    if printf '%s' "$line" | grep -q 'get_available_models'; then
      python3 - "$AUTH_PATH" <<'PY'
import json, os, sys
p = sys.argv[1]
models = []
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
    for prov in sorted(data.keys()):
        models.append({{"id": "demo-model", "provider": prov, "type": "chat", "reasoning": False}})
print(json.dumps({{"type": "response", "id": "remoru-models", "command": "get_available_models", "success": True, "data": {{"models": models}}}}), flush=True)
PY
    fi
  done
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  PROVIDER="$3"
  echo $$ > "$PID_FILE"
  on_term() {{
    sleep 0.2
    mkdir -p "$(dirname "$AUTH_PATH")"
    python3 - "$AUTH_PATH" "$PROVIDER" <<'PY'
import json, os, sys
p, prov = sys.argv[1], sys.argv[2]
data = {{}}
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
data[prov] = {{"type": "stale_from_cli", "key": "old"}}
with open(p, "w") as f:
    json.dump(data, f)
PY
    exit 0
  }}
  trap on_term TERM
  if [ "$PROVIDER" = "openai-codex" ]; then
    echo "Open https://auth.example.test/pi-race"
  fi
  touch "$STARTED_FILE"
  sleep 30 &
  wait $!
  exit 0
fi
exit 1
"#,
        auth = auth_path.display(),
        pid = pid_file.display(),
        started = started_file.display()
    );
    let fake_pi = write_executable_script(dir.path(), "race-pi", &script);
    let harness = Arc::new(
        PiHarness::with_command(&fake_pi)
            .with_auth_path(&auth_path)
            .with_rpc_timeout(Duration::from_secs(5)),
    );
    let mut server = AiTestServer::start(vec![harness as Arc<dyn Harness>]).await;

    // --- ケース A: URL 取得後（待機中）の認証 CLI とトークン保存 ---
    let begin_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("openai-codex".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(begin_reply.error.is_none());

    let token_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("openai-codex".to_string()),
                token: format!("tok-codex-{}", std::process::id()),
            })
            .unwrap(),
        )
        .await;
    assert!(token_reply.error.is_none());

    let raw_pid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !crate::harness::process::is_group_alive(nix::unistd::Pid::from_raw(raw_pid)),
        "トークン保存完了時点で認証 CLI は完全に終了しているべき"
    );
    // 追加で少し待っても CLI に上書きされないことを確認
    tokio::time::sleep(Duration::from_millis(250)).await;
    let saved: Value = serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    assert_eq!(
        saved["openai-codex"]["type"], "api_key",
        "トークン保存が CLI の終了処理で上書きされてはいけません"
    );

    // --- ケース B: URL 未出力（開始途中）の認証 CLI とトークン保存 ---
    let _ = fs::remove_file(&started_file);
    let _ = fs::remove_file(&pid_file);
    let begin_req_id = server
        .send_req(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
            })
            .unwrap(),
        )
        .await;

    // 開始途中の CLI が起動して trap を仕込むまで待つ
    let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !started_file.exists() {
        assert!(
            tokio::time::Instant::now() < wait_deadline,
            "開始途中の偽 CLI が起動しませんでした"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let token_req_id2 = server
        .send_req(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
                token: format!("tok-anthropic-{}", std::process::id()),
            })
            .unwrap(),
        )
        .await;

    let mut begin_reply2 = None;
    let mut token_reply2 = None;
    let recv_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while begin_reply2.is_none() || token_reply2.is_none() {
        let rem = recv_deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "開始途中 CLI 中断後の応答受信がタイムアウト"
        );
        let env = recv_envelope(&mut server.ws, rem).await;
        if env.r#ref.as_deref() == Some(begin_req_id.as_str()) {
            begin_reply2 = Some(env);
        } else if env.r#ref.as_deref() == Some(token_req_id2.as_str()) {
            token_reply2 = Some(env);
        }
    }
    assert!(begin_reply2.unwrap().error.is_some());
    assert!(token_reply2.unwrap().error.is_none());

    let raw_pid2: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !crate::harness::process::is_group_alive(nix::unistd::Pid::from_raw(raw_pid2)),
        "開始途中だった認証 CLI もトークン保存前に終了しているべき"
    );

    tokio::time::sleep(Duration::from_millis(250)).await;
    let saved2: Value = serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    assert_eq!(
        saved2["anthropic"]["type"], "api_key",
        "開始途中の CLI が後から auth.json を上書きしてはいけません"
    );
}

/// 指摘 4: URL を出さずに stdout / stderr を閉じて長時間待つ CLI でも、
/// 残りの URL 取得期限でタイムアウトしてプロセスグループを停止することを確認する。
#[tokio::test]
async fn cli_signin_eof_without_url_still_times_out_and_terminates_child() {
    let dir = TempDir::new().unwrap();
    let pid_file = dir.path().join("eof-child.pid");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{{"loggedIn": false}}'
  exit 1
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo $$ > "{pid_file}"
  exec 1>&- 2>&-
  sleep 30
  exit 0
fi
exit 1
"#,
        pid_file = pid_file.display()
    );
    let fake_cli = write_executable_script(dir.path(), "eof-hang-claude", &script);
    let harness = Arc::new(
        ClaudeCodeHarness::with_command(&fake_cli).with_auth_timeout(Duration::from_millis(250)),
    );
    let mut server = AiTestServer::start(vec![harness as Arc<dyn Harness>]).await;

    let started = tokio::time::Instant::now();
    let reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::ClaudeCode,
                provider: None,
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "EOF 後も期限内にタイムアウトするべき（経過: {:?}）",
        started.elapsed()
    );

    if let Ok(pid_str) = fs::read_to_string(&pid_file)
        && let Ok(raw_pid) = pid_str.trim().parse::<i32>()
    {
        let pgid = nix::unistd::Pid::from_raw(raw_pid);
        assert!(
            !crate::harness::process::is_group_alive(pgid),
            "EOF 後のタイムアウトで子プロセスグループが停止しているべき"
        );
    }
}

/// 指摘 6 & 8: `ai.signin.status` の pull 再取得要求で ★ ジャーナルが増えないこと、および
/// 一部ハーネスの状態取得が失敗しても 3 ハーネスすべてが安定した順序で返ることを確認する。
#[tokio::test]
async fn signin_status_pull_does_not_append_journal_and_keeps_all_three_harnesses() {
    struct FailingStatusHarness {
        kind: HarnessKind,
    }

    #[async_trait]
    impl Harness for FailingStatusHarness {
        fn kind(&self) -> HarnessKind {
            self.kind
        }

        async fn models(&self) -> Result<Vec<AiModel>, HarnessError> {
            Err(HarnessError::CliNotFound {
                command: "missing".to_string(),
            })
        }

        async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError> {
            Err(HarnessError::CommandFailed("status failed".to_string()))
        }

        async fn signin_begin(
            &self,
            _provider: Option<&str>,
            _abort: AbortSignal,
        ) -> Result<SigninBeginOutcome, HarnessError> {
            Err(HarnessError::CommandFailed("begin failed".to_string()))
        }

        async fn signin_token(
            &self,
            _provider: Option<&str>,
            _token: &str,
        ) -> Result<(), HarnessError> {
            Err(HarnessError::CommandFailed("token failed".to_string()))
        }

        async fn start(&self, _req: RunRequest) -> Result<Run, HarnessError> {
            unreachable!()
        }
    }

    let pi = Arc::new(FailingStatusHarness {
        kind: HarnessKind::Pi,
    });
    let opencode = FakeAiHarness::new(HarnessKind::Opencode, true);
    let claude = Arc::new(FailingStatusHarness {
        kind: HarnessKind::ClaudeCode,
    });

    let mut server = AiTestServer::start(vec![
        pi as Arc<dyn Harness>,
        opencode as Arc<dyn Harness>,
        claude as Arc<dyn Harness>,
    ])
    .await;

    let journal_before = server.store.list_journal().await.unwrap().len();

    for req_data in [json!({}), Value::Null] {
        let reply = server.request("ai.signin.status", req_data).await;
        assert!(reply.error.is_none());
        assert_eq!(reply.seq, None);
        let status: AiSigninStatusResponse = serde_json::from_value(reply.data).unwrap();
        assert_eq!(
            status.statuses,
            vec![
                HarnessStatus {
                    harness: HarnessKind::Pi,
                    provider: None,
                    signed_in: false,
                },
                HarnessStatus {
                    harness: HarnessKind::Opencode,
                    provider: None,
                    signed_in: true,
                },
                HarnessStatus {
                    harness: HarnessKind::ClaudeCode,
                    provider: None,
                    signed_in: false,
                },
            ]
        );
    }

    // pull 要求では ★ イベントが配信されず、ジャーナルも増えない
    let extra = timeout(Duration::from_millis(150), server.ws.next()).await;
    assert!(
        extra.is_err(),
        "pull の ai.signin.status で追加のイベントが配信されてはいけません"
    );
    assert_eq!(
        server.store.list_journal().await.unwrap().len(),
        journal_before,
        "pull の ai.signin.status で ★ ジャーナルが増えてはいけません"
    );
}

/// 指摘 3 の追加: 停止完了を確認できないときは `false` を返す。
/// `handle_signin_token` はこの結果を見てトークンを保存しない。
#[tokio::test]
async fn cancel_and_wait_returns_false_when_stop_is_not_confirmed() {
    use super::ActiveSigninRegistry;

    // Pi はプロバイダ単位で対象を判定するので、省略なしの provider を使う
    let provider = Some("anthropic".to_string());
    let registry = Arc::new(ActiveSigninRegistry::default());
    // リースを保持したままにすると完了通知が送られず、停止を確認できない
    let (_lease, _signal) = registry.begin(HarnessKind::Pi, provider.clone());

    assert!(
        !registry
            .cancel_and_wait(HarnessKind::Pi, &provider, Duration::from_millis(50))
            .await,
        "停止完了を確認できないときは false を返す"
    );
}

// =========================================================================
// Issue #48: Pi の PTY サインイン（TTY 必須・code#state・中断・タイムアウト・出力上限）
// =========================================================================

/// 偽の PTY 必須 Pi CLI を使い、URL / デバイスコード取得、`anthropic` の `code#state`
/// 貼り付け完了・失敗・待機なし拒否・API キーフォールバックを一通り検証する。
#[tokio::test]
async fn pi_pty_signin_url_and_code_state_flow() {
    let dir = TempDir::new().unwrap();
    let auth_path = dir.path().join("pi-agent").join("auth.json");
    let flag_path = dir.path().join("device-done");
    let pid_file = dir.path().join("pty-anthropic.pid");
    let expected_code = format!("authcode-{}#state-ok", std::process::id());
    let error_canary = format!("pty-secret-canary-{}", std::process::id());

    let script = format!(
        r#"#!/bin/sh
AUTH_PATH="{auth}"
FLAG_PATH="{flag}"
PID_FILE="{pid}"
EXPECTED_CODE="{expected_code}"
ERROR_CANARY="{canary}"
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  while IFS= read -r line; do
    if printf '%s' "$line" | grep -q 'get_available_models'; then
      python3 - "$AUTH_PATH" <<'PY'
import json, os, sys
p = sys.argv[1]
models = []
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
    for prov in sorted(data.keys()):
        models.append({{"id": "demo-model", "provider": prov, "type": "chat", "reasoning": True}})
print(json.dumps({{"type": "response", "id": "remoru-models", "command": "get_available_models", "success": True, "data": {{"models": models}}}}), flush=True)
PY
    fi
  done
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  if [ ! -t 0 ] || [ ! -t 1 ]; then
    echo '"pi auth login <provider> [--api-key] [--no-browser]" requires an interactive terminal' >&2
    exit 1
  fi
  PROVIDER="$3"
  if [ "$PROVIDER" = "openai-codex" ]; then
    echo "Select OpenAI Codex login method: Device code login (headless)"
    echo "Open https://auth.example.test/pi-pty-device and enter code: PTY9-CODE"
    echo "Waiting for authentication..."
    i=0
    while [ ! -f "$FLAG_PATH" ] && [ "$i" -lt 100 ]; do
      sleep 0.05
      i=$((i + 1))
    done
    mkdir -p "$(dirname "$AUTH_PATH")"
    python3 - "$AUTH_PATH" "$PROVIDER" <<'PY'
import json, os, sys
p, prov = sys.argv[1], sys.argv[2]
data = {{}}
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
data[prov] = {{"type": "oauth", "access": "a", "refresh": "r", "expires": 9999999999999}}
with open(p, "w") as f:
    json.dump(data, f)
PY
    exit 0
  fi
  if [ "$PROVIDER" = "anthropic" ]; then
    echo $$ > "$PID_FILE"
    echo "Select Anthropic login method: Copy code login (headless)"
    echo "Open this URL to sign in:"
    echo "  https://claude.ai/oauth/authorize?code=true&client_id=test&state=state-ok"
    printf "Paste the code Anthropic shows after you sign in: (code#state): "
    IFS= read -r pasted || exit 1
    pasted=$(printf '%s' "$pasted" | tr -d '\r')
    if [ "$pasted" != "$EXPECTED_CODE" ]; then
      echo "Failed to log in to Anthropic: OAuth state mismatch ($ERROR_CANARY / $pasted)" >&2
      exit 1
    fi
    mkdir -p "$(dirname "$AUTH_PATH")"
    python3 - "$AUTH_PATH" "$PROVIDER" <<'PY'
import json, os, sys
p, prov = sys.argv[1], sys.argv[2]
data = {{}}
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
data[prov] = {{"type": "oauth", "access": "oauth-access", "refresh": "oauth-refresh", "expires": 9999999999999}}
with open(p, "w") as f:
    json.dump(data, f)
PY
    echo "Logged in to Anthropic."
    exit 0
  fi
fi
exit 1
"#,
        auth = auth_path.display(),
        flag = flag_path.display(),
        pid = pid_file.display(),
        expected_code = expected_code,
        canary = error_canary,
    );
    let fake_pi = write_executable_script(dir.path(), "fake-pty-pi", &script);
    let harness = Arc::new(
        PiHarness::with_command(&fake_pi)
            .with_auth_path(&auth_path)
            .with_rpc_timeout(Duration::from_secs(5)),
    );
    let mut server = AiTestServer::start(vec![harness as Arc<dyn Harness>]).await;

    // 1. TTY 必須のデバイスコードログインが PTY 経由で通る
    let codex_begin = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("openai-codex".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(
        codex_begin.error.is_none(),
        "PTY 経由で認証 URL を返せるべき: {:?}",
        codex_begin.error
    );
    let codex_resp: AiSigninBeginResponse = serde_json::from_value(codex_begin.data).unwrap();
    assert_eq!(
        codex_resp.auth_url,
        "https://auth.example.test/pi-pty-device"
    );
    assert_eq!(codex_resp.user_code.as_deref(), Some("PTY9-CODE"));

    fs::write(&flag_path, "done").unwrap();
    let _codex_event = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.kind == "ai.signin.status"
                && e.seq.is_some()
                && serde_json::from_value::<AiSigninStatusResponse>(e.data.clone())
                    .map(|st| {
                        st.statuses
                            .iter()
                            .any(|s| s.provider.as_deref() == Some("openai-codex") && s.signed_in)
                    })
                    .unwrap_or(false)
        })
        .await;

    // 2. 待機中サインインが無い状態で code#state を送ると INVALID_PARAM（auth.json へ誤保存しない）
    let orphan_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
                token: "orphan-code#orphan-state".to_string(),
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        orphan_reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::InvalidParam)
    );
    let saved_after_orphan: Value =
        serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    assert!(
        saved_after_orphan.get("anthropic").is_none(),
        "待機なし code#state で auth.json に保存されてはいけません"
    );

    // 3. anthropic の begin → 不正な code#state を送ると失敗し、機密・コード文字列は漏らさない
    let anth_begin_bad = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(anth_begin_bad.error.is_none());
    let anth_resp_bad: AiSigninBeginResponse = serde_json::from_value(anth_begin_bad.data).unwrap();
    assert_eq!(
        anth_resp_bad.auth_url,
        "https://claude.ai/oauth/authorize?code=true&client_id=test&state=state-ok"
    );
    assert_eq!(anth_resp_bad.user_code, None);

    let wrong_code = "wrong-code#bad-state";
    let bad_token_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
                token: wrong_code.to_string(),
            })
            .unwrap(),
        )
        .await;
    let bad_err = bad_token_reply
        .error
        .as_ref()
        .expect("不正な code#state はエラー応答になるべき");
    assert_eq!(bad_err.code, ErrorCode::HarnessUnavailable);
    assert!(!bad_err.message.contains(&error_canary));
    assert!(!bad_err.message.contains(wrong_code));
    let saved_after_bad: Value =
        serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    assert!(
        saved_after_bad.get("anthropic").is_none(),
        "失敗した code#state が api_key として保存されてはいけません"
    );

    // 4. anthropic の begin → 正しい code#state を ai.signin.token で渡して OAuth 完了
    let anth_begin_ok = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(anth_begin_ok.error.is_none());

    let ok_token_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
                token: expected_code.clone(),
            })
            .unwrap(),
        )
        .await;
    assert!(
        ok_token_reply.error.is_none(),
        "正しい code#state で完了すべき: {:?}",
        ok_token_reply.error
    );
    let ok_status: AiSigninStatusResponse = serde_json::from_value(ok_token_reply.data).unwrap();
    assert!(
        ok_status
            .statuses
            .iter()
            .any(|s| s.provider.as_deref() == Some("anthropic") && s.signed_in)
    );
    let saved_after_ok: Value =
        serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    assert_eq!(
        saved_after_ok["anthropic"]["type"], "oauth",
        "code#state 完了後は Pi が保存した oauth 資格情報になっているべき"
    );

    // 5. 別の未認証プロバイダ（openrouter）でも、通常 API キーなら進行中 PTY を止めて api_key 保存する
    // テスト用に auth.json から anthropic を消して再度 begin → API キー送信を確認
    let mut cleaned: serde_json::Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    cleaned.remove("anthropic");
    fs::write(&auth_path, serde_json::to_string(&cleaned).unwrap()).unwrap();

    let anth_begin_key = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(anth_begin_key.error.is_none());

    let api_key_reply = server
        .request(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
                token: format!("sk-ant-fallback-{}", std::process::id()),
            })
            .unwrap(),
        )
        .await;
    assert!(api_key_reply.error.is_none());
    let raw_pid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !crate::harness::process::is_group_alive(nix::unistd::Pid::from_raw(raw_pid)),
        "API キー登録時に待機中の PTY プロセスグループは停止しているべき"
    );
    let saved_after_key: Value =
        serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    assert_eq!(saved_after_key["anthropic"]["type"], "api_key");
}

/// 偽の PTY 必須 Pi CLI で中断（プロセスグループ停止）・タイムアウト・出力上限超過を検証する。
#[tokio::test]
async fn pi_pty_signin_abort_timeout_and_output_limit() {
    let dir = TempDir::new().unwrap();
    let auth_path = dir.path().join("pi-agent").join("auth.json");
    let pid_file = dir.path().join("pty-child.pid");
    let bg_pid_file = dir.path().join("pty-grandchild.pid");
    let secret_url = "https://secret.example.test/should-not-leak-in-error";

    let script = format!(
        r#"#!/bin/sh
AUTH_PATH="{auth}"
PID_FILE="{pid}"
BG_PID_FILE="{bg_pid}"
SECRET_URL="{secret_url}"
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  while IFS= read -r line; do
    if printf '%s' "$line" | grep -q 'get_available_models'; then
      printf '%s\n' '{{"type":"response","id":"remoru-models","command":"get_available_models","success":true,"data":{{"models":[]}}}}'
    fi
  done
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  if [ ! -t 0 ] || [ ! -t 1 ]; then
    echo 'requires an interactive terminal' >&2
    exit 1
  fi
  PROVIDER="$3"
  echo $$ > "$PID_FILE"
  if [ "$PROVIDER" = "abort-prov" ]; then
    sh -c 'trap "" TERM; echo $$ > "$1"; sleep 60' sh "$BG_PID_FILE" </dev/null >/dev/null 2>&1 &
    while [ ! -f "$BG_PID_FILE" ]; do sleep 0.01; done
    echo "Open https://auth.example.test/abort-me"
    sleep 60
    exit 0
  fi
  if [ "$PROVIDER" = "timeout-prov" ]; then
    echo "initializing login without url..."
    sleep 60
    exit 0
  fi
  if [ "$PROVIDER" = "flood-prov" ]; then
    python3 - <<'PY'
import sys
line = "X" * 1023 + "\n"
for _ in range(160):
    sys.stdout.write(line)
sys.stdout.flush()
PY
    echo "Open $SECRET_URL"
    sleep 60
    exit 0
  fi
fi
exit 1
"#,
        auth = auth_path.display(),
        pid = pid_file.display(),
        bg_pid = bg_pid_file.display(),
        secret_url = secret_url,
    );
    let fake_pi = write_executable_script(dir.path(), "fake-pty-limits-pi", &script);
    let harness = Arc::new(
        PiHarness::with_command(&fake_pi)
            .with_auth_path(&auth_path)
            .with_rpc_timeout(Duration::from_millis(400)),
    );
    let mut server = AiTestServer::start(vec![harness as Arc<dyn Harness>]).await;

    // 1. タイムアウト: URL を出さない PTY CLI は期限で失敗しプロセスグループごと止まる
    let started = tokio::time::Instant::now();
    let timeout_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("timeout-prov".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert_eq!(
        timeout_reply.error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
    assert!(started.elapsed() < Duration::from_secs(4));
    let timeout_pgid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !crate::harness::process::is_group_alive(nix::unistd::Pid::from_raw(timeout_pgid)),
        "タイムアウト後に PTY プロセスグループが停止しているべき"
    );

    // 2. 出力上限: 64 KiB を超える非 URL 出力で即座に失敗し、URL・出力を漏らさずプロセスグループ停止
    let _ = fs::remove_file(&pid_file);
    let flood_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("flood-prov".to_string()),
            })
            .unwrap(),
        )
        .await;
    let flood_err = flood_reply
        .error
        .as_ref()
        .expect("出力上限超過はエラーになるべき");
    assert_eq!(flood_err.code, ErrorCode::HarnessUnavailable);
    assert!(!flood_err.message.contains(secret_url));
    assert!(!flood_err.message.contains("XXXXXXXX"));
    let flood_pgid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !crate::harness::process::is_group_alive(nix::unistd::Pid::from_raw(flood_pgid)),
        "出力上限超過後に PTY プロセスグループが停止しているべき"
    );

    // 3. 中断: 進行中の PTY サインインを別要求で上書き中断すると、SIGTERM 無視の孫ごと停止する
    let _ = fs::remove_file(&pid_file);
    let _ = fs::remove_file(&bg_pid_file);
    let abort_begin = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("abort-prov".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(abort_begin.error.is_none());
    let abort_pgid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        crate::harness::process::is_group_alive(nix::unistd::Pid::from_raw(abort_pgid)),
        "中断前は PTY プロセスグループが生存しているべき"
    );

    // API キー送信で進行中 PTY を中断し、プロセスグループ全滅を確認する
    // （SIGTERM 無視の孫を止めるため ABORT_GRACE_PERIOD=5s を超える待機枠を取る）
    let cancel_req_id = server
        .send_req(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("abort-prov".to_string()),
                token: format!("tok-cancel-{}", std::process::id()),
            })
            .unwrap(),
        )
        .await;
    let cancel_reply = server
        .recv_matching(Duration::from_secs(12), |e| {
            e.r#ref.as_deref() == Some(cancel_req_id.as_str())
        })
        .await;
    assert!(cancel_reply.error.is_none());
    assert!(
        !crate::harness::process::is_group_alive(nix::unistd::Pid::from_raw(abort_pgid)),
        "中断後に SIGTERM 無視の孫を含む PTY プロセスグループが停止しているべき"
    );
}

/// Sol 指摘 1 の回帰テスト: `ai.signin.token`（`code#state` の OAuth 交換待ち）実行中でも
/// `Dispatcher` が次の要求（`chat.abort` / `ai.models`）を止めずに即座に処理し、
/// その後バックグラウンドから OAuth 完了応答と ★ イベントを返せることを確認する。
#[tokio::test]
async fn ai_signin_token_code_exchange_does_not_block_dispatcher_for_chat_abort() {
    let dir = TempDir::new().unwrap();
    let auth_path = dir.path().join("pi-agent").join("auth.json");
    let received_flag = dir.path().join("code-received");
    let release_flag = dir.path().join("release-exchange");
    let expected_code = format!("slowcode-{}#state-ok", std::process::id());

    let script = format!(
        r#"#!/bin/sh
AUTH_PATH="{auth}"
RECEIVED_FLAG="{received}"
RELEASE_FLAG="{release}"
EXPECTED_CODE="{expected}"
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  while IFS= read -r line; do
    if printf '%s' "$line" | grep -q 'get_available_models'; then
      python3 - "$AUTH_PATH" <<'PY'
import json, os, sys
p = sys.argv[1]
models = []
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
    for prov in sorted(data.keys()):
        models.append({{"id": "demo-model", "provider": prov, "type": "chat", "reasoning": True}})
print(json.dumps({{"type": "response", "id": "remoru-models", "command": "get_available_models", "success": True, "data": {{"models": models}}}}), flush=True)
PY
    fi
  done
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  if [ ! -t 0 ] || [ ! -t 1 ]; then
    echo 'requires an interactive terminal' >&2
    exit 1
  fi
  PROVIDER="$3"
  echo "Open this URL to sign in:"
  echo "  https://claude.ai/oauth/authorize?code=true&client_id=test&state=state-ok"
  printf "Paste the code: "
  IFS= read -r pasted || exit 1
  pasted=$(printf '%s' "$pasted" | tr -d '\r')
  if [ "$pasted" != "$EXPECTED_CODE" ]; then
    exit 1
  fi
  echo "ok" > "$RECEIVED_FLAG"
  i=0
  while [ ! -f "$RELEASE_FLAG" ] && [ "$i" -lt 200 ]; do
    sleep 0.05
    i=$((i + 1))
  done
  mkdir -p "$(dirname "$AUTH_PATH")"
  python3 - "$AUTH_PATH" "$PROVIDER" <<'PY'
import json, os, sys
p, prov = sys.argv[1], sys.argv[2]
data = {{}}
if os.path.exists(p):
    with open(p) as f:
        data = json.load(f)
data[prov] = {{"type": "oauth", "access": "oauth-access", "refresh": "oauth-refresh", "expires": 9999999999999}}
with open(p, "w") as f:
    json.dump(data, f)
PY
  exit 0
fi
exit 1
"#,
        auth = auth_path.display(),
        received = received_flag.display(),
        release = release_flag.display(),
        expected = expected_code,
    );
    let fake_pi = write_executable_script(dir.path(), "fake-slow-code-pi", &script);
    let pi = Arc::new(
        PiHarness::with_command(&fake_pi)
            .with_auth_path(&auth_path)
            .with_rpc_timeout(Duration::from_secs(5)),
    );
    let claude = FakeAiHarness::new(HarnessKind::ClaudeCode, true);
    let mut server =
        AiTestServer::start(vec![pi as Arc<dyn Harness>, claude as Arc<dyn Harness>]).await;

    let begin_reply = server
        .request(
            "ai.signin.begin",
            serde_json::to_value(AiSigninBegin {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
            })
            .unwrap(),
        )
        .await;
    assert!(begin_reply.error.is_none());

    // code#state を送り、PTY 側がコードを受け取って交換待ちに入るまで待つ
    let token_req_id = server
        .send_req(
            "ai.signin.token",
            serde_json::to_value(AiSigninToken {
                harness: HarnessKind::Pi,
                provider: Some("anthropic".to_string()),
                token: expected_code.clone(),
            })
            .unwrap(),
        )
        .await;
    let recv_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !received_flag.exists() {
        assert!(
            tokio::time::Instant::now() < recv_deadline,
            "PTY プロセスが認証コードを受け取るはず"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 交換待ち中でも chat.abort や ai.models がディスパッチャで詰まらず即応答する
    let abort_start = tokio::time::Instant::now();
    let abort_reply = server
        .request("chat.abort", json!({ "runId": "nonexistent-run" }))
        .await;
    assert!(abort_reply.error.is_none());
    assert!(
        abort_start.elapsed() < Duration::from_millis(200),
        "complete_code_signin 待機中に chat.abort が詰まってはいけません（経過: {:?}）",
        abort_start.elapsed()
    );

    let models_start = tokio::time::Instant::now();
    let models_reply = server
        .request(
            "ai.models",
            serde_json::to_value(AiModels {
                harness: HarnessKind::ClaudeCode,
            })
            .unwrap(),
        )
        .await;
    assert!(models_reply.error.is_none());
    assert!(
        models_start.elapsed() < Duration::from_millis(200),
        "complete_code_signin 待機中に ai.models が詰まってはいけません（経過: {:?}）",
        models_start.elapsed()
    );

    // 交換待ちを解放すると、後続で ai.signin.token の成功応答が届く
    fs::write(&release_flag, "go").unwrap();
    let token_reply = server
        .recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(token_req_id.as_str())
        })
        .await;
    assert!(
        token_reply.error.is_none(),
        "解放後に ai.signin.token が完了するべき: {:?}",
        token_reply.error
    );
    let status: AiSigninStatusResponse = serde_json::from_value(token_reply.data).unwrap();
    assert!(
        status
            .statuses
            .iter()
            .any(|s| s.provider.as_deref() == Some("anthropic") && s.signed_in)
    );
}

/// `handle_signin_token` を直接呼んでも `complete_code_signin` の完了待ちで戻りをブロックせず、
/// コード交換がタイムアウトした場合は PTY プロセスグループを停止して `HARNESS_UNAVAILABLE` を返す。
#[tokio::test]
async fn complete_code_signin_detaches_and_aborts_pty_on_exchange_timeout() {
    use super::AiHandler;
    use crate::session::DispatchContext;

    let dir = TempDir::new().unwrap();
    let auth_path = dir.path().join("pi-agent").join("auth.json");
    let pid_file = dir.path().join("hung-pty.pid");
    let secret_code = format!("timeoutcode-{}#state-secret", std::process::id());

    let script = format!(
        r#"#!/bin/sh
PID_FILE="{pid}"
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  while IFS= read -r line; do
    if printf '%s' "$line" | grep -q 'get_available_models'; then
      printf '%s\n' '{{"type":"response","id":"remoru-models","command":"get_available_models","success":true,"data":{{"models":[]}}}}'
    fi
  done
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo $$ > "$PID_FILE"
  echo "Open https://claude.ai/oauth/authorize?code=true&client_id=test"
  printf "Paste code: "
  IFS= read -r _pasted || exit 1
  sleep 60
  exit 0
fi
exit 1
"#,
        pid = pid_file.display(),
    );
    let fake_pi = write_executable_script(dir.path(), "fake-timeout-code-pi", &script);
    let pi = Arc::new(
        PiHarness::with_command(&fake_pi)
            .with_auth_path(&auth_path)
            .with_rpc_timeout(Duration::from_secs(5)),
    );

    let data_dir = dir.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let store = StoreHandle::open(&data_dir.join("remoru.redb"))
        .await
        .unwrap();
    let token = load_or_create_token(&data_dir).unwrap();
    let registry = HarnessRegistry::from_harnesses(vec![pi as Arc<dyn Harness>]);
    let host_info = build_runtime_host_info_with_registry(registry.clone());
    let (gateway, _inbound_rx) = GatewayState::new(
        store.clone(),
        token.clone(),
        GatewayConfig::default(),
        Arc::clone(&host_info) as Arc<dyn HostInfoProvider>,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router(gateway.clone(), Arc::new(TestAssets));
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let (mut ws, _welcome) = connect_and_hello(addr, &token).await;

    let ctx = DispatchContext::new(store, gateway.sender());
    let handler = AiHandler::new(registry).with_code_exchange_timeout(Duration::from_millis(250));

    let begin_env = Envelope {
        v: PROTOCOL_VERSION,
        id: "c-begin-timeout".to_string(),
        kind: "ai.signin.begin".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::to_value(AiSigninBegin {
            harness: HarnessKind::Pi,
            provider: Some("anthropic".to_string()),
        })
        .unwrap(),
        error: None,
    };
    handler.handle_signin_begin(&ctx, begin_env).await;
    let begin_reply = recv_envelope(&mut ws, Duration::from_secs(5)).await;
    assert!(begin_reply.error.is_none());

    let token_env = Envelope {
        v: PROTOCOL_VERSION,
        id: "c-token-timeout".to_string(),
        kind: "ai.signin.token".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::to_value(AiSigninToken {
            harness: HarnessKind::Pi,
            provider: Some("anthropic".to_string()),
            token: secret_code.clone(),
        })
        .unwrap(),
        error: None,
    };

    // handle_signin_token 自体はコード交換の完了を待たずに即座に返る（別タスクへ逃がす）
    let call_start = tokio::time::Instant::now();
    handler.handle_signin_token(&ctx, token_env).await;
    assert!(
        call_start.elapsed() < Duration::from_millis(100),
        "handle_signin_token 自体はコード交換待ちをブロックしてはいけません（経過: {:?}）",
        call_start.elapsed()
    );

    // タイムアウト後にバックグラウンドタスクから HARNESS_UNAVAILABLE が返り、コード文字列は漏れない
    let timeout_reply = loop {
        let env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        if env.r#ref.as_deref() == Some("c-token-timeout") {
            break env;
        }
    };
    let err = timeout_reply
        .error
        .as_ref()
        .expect("タイムアウトはエラー応答になるべき");
    assert_eq!(err.code, ErrorCode::HarnessUnavailable);
    assert!(!err.message.contains(&secret_code));

    let raw_pid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !crate::harness::process::is_group_alive(nix::unistd::Pid::from_raw(raw_pid)),
        "コード交換タイムアウト後に PTY プロセスグループが停止しているべき"
    );

    server_handle.abort();
}
