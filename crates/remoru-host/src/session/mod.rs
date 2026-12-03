//! 認証済み WebSocket メッセージのディスパッチャ（M2 以降の共通土台）。
//!
//! gateway の `inbound_rx` から届く `Envelope` を `Envelope.kind` で各ドメインのハンドラへ振り分ける。
//! #8 は `repo.*` / `tree.*` を登録し、以降の #10（`shell.*`）・#11（`hist.*`）などは
//! [`build_dispatcher`] にハンドラ登録を追記するだけで差し込める。
//!
//! `repo.*` / `tree.*`（git を長く待ちうる操作）と `chat.send`（サインイン確認〜実行登録までを
//! 削除と直列化する必要がある操作）は専用キューと 1 本のワーカータスクで順に処理し、
//! それ以外（`chat.abort` / `shell.*` / `hist.*` など）は受信ループのその場で処理する。
//! git やサインイン確認が詰まっても `chat.abort` / `shell.abort` などは止まらない。

mod ai;
mod chat;
mod hist;
mod shell;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use remoru_protocol::conn::ActiveRun;
use remoru_protocol::{
    Envelope, ErrorBody, ErrorCode, ErrorDetails, HarnessKind, PROTOCOL_VERSION,
};
use tokio::sync::{Notify, mpsc};

use crate::filesvc::{FileService, FileWatchManager, RunWatchGuard};
use crate::gateway::{GatewaySender, HostInfoProvider};
use crate::harness::registry::HarnessRegistry;
use crate::store::error::StoreError;
use crate::store::handle::StoreHandle;
use crate::store::model::JournalEntry;

/// 専用キューで順に処理する `Envelope.kind` のプレフィックス（git を待つ操作）。
const SERIAL_KIND_PREFIXES: &[&str] = &["repo.", "tree."];

/// 専用キューで順に処理する完全一致の `Envelope.kind`。
///
/// `chat.send` は `signin_status()` の待ちから `active_runs` 登録までを `tree.delete` / `repo.delete` と
/// 直列化し、削除中の中断対象から漏れないようにする。`chat.abort` は即時処理のまま維持する。
const SERIAL_EXACT_KINDS: &[&str] = &["chat.send"];

/// 専用キューに積める件数の上限。超えたら INTERNAL を返して捨てる。
const SERIAL_QUEUE_CAPACITY: usize = 256;

/// セッションで動いている実行（シェル・AI）を止める口。
///
/// ハーネスやシェルごとの違いは実装側に閉じ込め、呼び出し側はセッション ID だけを渡す。
#[async_trait]
pub trait RunControl: Send + Sync {
    /// `session_ids` のセッションで動いている実行をすべて中断し、終わりの記録まで待つ。
    ///
    /// すべての対象実行の終了を確認できたら `true`、`timeout` 内に終わらない実行が残ったら `false` を返す。
    async fn abort_and_wait(&self, session_ids: &[String], timeout: Duration) -> bool;
}

/// セッション単位の実行開始・巻き戻し排他ゲートの内部状態。
#[derive(Default)]
struct SessionGateState {
    /// `active_runs` 登録完了前の開始処理に入っているリクエスト数。
    starting: usize,
    /// 巻き戻しなどの排他操作が進行中（または開始処理の完了待ち中）か。
    exclusive: bool,
}

#[derive(Default)]
struct SessionGateEntry {
    state: Mutex<SessionGateState>,
    notify: Notify,
}

/// セッション単位で「新規実行の開始フェーズ（`active_runs` 登録まで）」と「巻き戻し排他」を調整するゲート。
///
/// - 通常実行（`shell.exec` / 非 rewind の `chat.send`）は [`try_enter_start`] をノンブロッキングで取り、
///   `active_runs` 登録と実行タスクの spawn まで保持する。排他中なら即 `None` を返すため、
///   ディスパッチャの受信ループを止めずに拒否できる。
/// - 巻き戻しは [`enter_exclusive`] で `exclusive = true` を立てたうえで `starting == 0` を待つ。
///   これにより、`active_runs` 登録前の実行が中断対象から漏れるのを防ぎ、巻き戻し中の新規実行も遮断する。
#[derive(Default)]
pub struct SessionRunGate {
    entries: Arc<Mutex<HashMap<String, Arc<SessionGateEntry>>>>,
}

impl SessionRunGate {
    pub fn new() -> Self {
        Self::default()
    }

    fn get_or_create(&self, session_id: &str) -> Arc<SessionGateEntry> {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            map.entry(session_id.to_string())
                .or_insert_with(|| Arc::new(SessionGateEntry::default())),
        )
    }

    /// セッションの開始フェーズへ入る（ノンブロッキング）。
    ///
    /// すでに排他中なら `None` を返す。取得したガードは `active_runs` 登録完了まで保持する。
    pub fn try_enter_start(&self, session_id: &str) -> Option<SessionStartGuard> {
        let entry = self.get_or_create(session_id);
        {
            let mut state = entry
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.exclusive {
                return None;
            }
            state.starting += 1;
        }
        Some(SessionStartGuard {
            gate: Arc::clone(&self.entries),
            session_id: session_id.to_string(),
            entry,
        })
    }

    /// セッションの排他権を取り、先行する開始処理（`starting`）がすべて `active_runs` 登録を終えるまで待つ。
    ///
    /// `timeout` 内に取得できなければキャンセル安全に状態を戻して `None` を返す。
    pub async fn enter_exclusive(
        &self,
        session_id: &str,
        timeout: Duration,
    ) -> Option<SessionExclusiveGuard> {
        let entry = self.get_or_create(session_id);
        let gate = Arc::clone(&self.entries);
        let sid = session_id.to_string();

        let acquire = async move {
            loop {
                let notified = entry.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                {
                    let mut state = entry
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if !state.exclusive {
                        state.exclusive = true;
                        break;
                    }
                }
                notified.await;
            }

            // exclusive=true を立てた直後に RAII ガードを作り、以降の待機がタイムアウトで
            // キャンセルされても必ず exclusive=false に戻す。
            let guard = SessionExclusiveGuard {
                gate,
                session_id: sid,
                entry: Arc::clone(&entry),
            };

            loop {
                let notified = entry.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                {
                    let state = entry
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if state.starting == 0 {
                        break;
                    }
                }
                notified.await;
            }

            guard
        };

        tokio::time::timeout(timeout, acquire).await.ok()
    }
}

fn cleanup_session_gate_if_idle(
    gate: &Mutex<HashMap<String, Arc<SessionGateEntry>>>,
    session_id: &str,
    entry: &Arc<SessionGateEntry>,
) {
    let mut map = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(current) = map.get(session_id)
        && Arc::ptr_eq(current, entry)
        && Arc::strong_count(current) == 2
    {
        let state = entry
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.starting == 0 && !state.exclusive {
            drop(state);
            map.remove(session_id);
        }
    }
}

/// セッションの開始フェーズを保持する RAII ガード。
pub struct SessionStartGuard {
    gate: Arc<Mutex<HashMap<String, Arc<SessionGateEntry>>>>,
    session_id: String,
    entry: Arc<SessionGateEntry>,
}

impl Drop for SessionStartGuard {
    fn drop(&mut self) {
        let should_notify = {
            let mut state = self
                .entry
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.starting = state.starting.saturating_sub(1);
            state.starting == 0
        };
        if should_notify {
            self.entry.notify.notify_waiters();
        }
        cleanup_session_gate_if_idle(&self.gate, &self.session_id, &self.entry);
    }
}

/// セッションの排他権を保持する RAII ガード。
pub struct SessionExclusiveGuard {
    gate: Arc<Mutex<HashMap<String, Arc<SessionGateEntry>>>>,
    session_id: String,
    entry: Arc<SessionGateEntry>,
}

impl Drop for SessionExclusiveGuard {
    fn drop(&mut self) {
        {
            let mut state = self
                .entry
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.exclusive = false;
        }
        self.entry.notify.notify_waiters();
        cleanup_session_gate_if_idle(&self.gate, &self.session_id, &self.entry);
    }
}

/// ハンドラへ渡す実行コンテキスト（ストアとゲートウェイ送信口、実行を止める口、ファイル監視、セッションゲート）。
#[derive(Clone)]
pub struct DispatchContext {
    store: StoreHandle,
    gateway: GatewaySender,
    run_controls: Vec<Arc<dyn RunControl>>,
    file_watcher: Arc<FileWatchManager>,
    session_gate: Arc<SessionRunGate>,
}

impl std::fmt::Debug for DispatchContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DispatchContext")
            .field("store", &self.store)
            .field("gateway", &self.gateway)
            .field("run_controls", &self.run_controls.len())
            .finish()
    }
}

#[allow(dead_code)]
impl DispatchContext {
    pub fn new(store: StoreHandle, gateway: GatewaySender) -> Self {
        Self {
            store,
            gateway,
            run_controls: Vec::new(),
            file_watcher: Arc::new(FileWatchManager::new()),
            session_gate: Arc::new(SessionRunGate::new()),
        }
    }

    /// セッションの実行開始フェーズへ入る（排他中なら `None`）。
    pub fn try_enter_session_start(&self, session_id: &str) -> Option<SessionStartGuard> {
        self.session_gate.try_enter_start(session_id)
    }

    /// セッションの巻き戻し排他権を取り、開始処理中の実行が登録を終えるまで待つ。
    pub async fn enter_session_exclusive(
        &self,
        session_id: &str,
        timeout: Duration,
    ) -> Option<SessionExclusiveGuard> {
        self.session_gate.enter_exclusive(session_id, timeout).await
    }

    /// ワークツリー変更監視マネージャを差し替える。
    pub fn with_file_watcher(mut self, file_watcher: Arc<FileWatchManager>) -> Self {
        self.file_watcher = file_watcher;
        self
    }

    /// AI・シェル実行の開始前にワークツリーの監視を始める。
    pub async fn begin_file_watch(
        &self,
        session_id: &str,
        worktree_path: &Path,
    ) -> Option<RunWatchGuard> {
        self.file_watcher
            .begin_run(session_id.to_string(), worktree_path.to_path_buf())
            .await
    }

    /// 実行を止める口を登録する（シェル・将来は AI のチャット）。
    pub fn with_run_control(mut self, control: Arc<dyn RunControl>) -> Self {
        self.run_controls.push(control);
        self
    }

    /// 登録済みのすべての口で `session_ids` の実行を中断し、終わりを待つ。
    ///
    /// すべての対象実行の終了を確認できたら `true`、`timeout` 内に終わらなければ warn を出して `false` を返す。
    pub async fn abort_runs_and_wait(&self, session_ids: &[String], timeout: Duration) -> bool {
        if session_ids.is_empty() || self.run_controls.is_empty() {
            return true;
        }
        let waits = self
            .run_controls
            .iter()
            .map(|control| control.abort_and_wait(session_ids, timeout));
        match tokio::time::timeout(timeout, futures_util::future::join_all(waits)).await {
            Ok(results) if results.iter().all(|&ok| ok) => true,
            Ok(_) | Err(_) => {
                tracing::warn!(
                    sessions = ?session_ids,
                    timeout_ms = timeout.as_millis() as u64,
                    "実行の中断が期限内に終わりませんでした"
                );
                false
            }
        }
    }

    pub fn store(&self) -> &StoreHandle {
        &self.store
    }

    pub fn gateway(&self) -> &GatewaySender {
        &self.gateway
    }

    /// リクエスト `req` に対する成功応答を送る。
    pub async fn reply_ok(&self, req: &Envelope, data: serde_json::Value) {
        let env = Envelope {
            v: PROTOCOL_VERSION,
            id: self.gateway.next_id(),
            kind: req.kind.clone(),
            r#ref: Some(req.id.clone()),
            seq: None,
            data,
            error: None,
        };
        let _ = self.gateway.send(env).await;
    }

    /// リクエスト `req` に対する空（`data: null`）の成功応答を送る。
    pub async fn reply_empty(&self, req: &Envelope) {
        self.reply_ok(req, serde_json::Value::Null).await;
    }

    /// リクエスト `req` に対するエラー応答を送る。
    pub async fn reply_error(
        &self,
        req: &Envelope,
        code: ErrorCode,
        message: impl Into<String>,
        details: Option<ErrorDetails>,
    ) {
        let env = Envelope {
            v: PROTOCOL_VERSION,
            id: self.gateway.next_id(),
            kind: req.kind.clone(),
            r#ref: Some(req.id.clone()),
            seq: None,
            data: serde_json::Value::Null,
            error: Some(ErrorBody {
                code,
                message: message.into(),
                details,
            }),
        };
        let _ = self.gateway.send(env).await;
    }

    /// 通常のイベント（`ref: null`, `seq: null`）を送る。
    pub async fn send_event(&self, kind: &str, data: serde_json::Value) {
        let env = Envelope {
            v: PROTOCOL_VERSION,
            id: self.gateway.next_id(),
            kind: kind.to_string(),
            r#ref: None,
            seq: None,
            data,
            error: None,
        };
        let _ = self.gateway.send(env).await;
    }

    /// エラー付きイベント（`ref: null`, `seq: null`）を送る。
    pub async fn send_error_event(&self, kind: &str, data: serde_json::Value, error: ErrorBody) {
        let env = Envelope {
            v: PROTOCOL_VERSION,
            id: self.gateway.next_id(),
            kind: kind.to_string(),
            r#ref: None,
            seq: None,
            data,
            error: Some(error),
        };
        let _ = self.gateway.send(env).await;
    }

    /// ★ イベントをジャーナルに記録し、`seq` 付きで送る。
    pub async fn journal_event(
        &self,
        kind: &str,
        data: serde_json::Value,
    ) -> std::result::Result<JournalEntry, StoreError> {
        self.gateway.journal_event(kind, data).await
    }
}

/// 認証済み `Envelope` を処理するハンドラの共通トレイト。
#[async_trait]
pub trait MessageHandler: Send + Sync {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope);
}

/// `Envelope.kind` に応じて登録済みハンドラへ振り分けるディスパッチャ。
pub struct Dispatcher {
    ctx: DispatchContext,
    exact_handlers: HashMap<String, Arc<dyn MessageHandler>>,
    prefix_handlers: Vec<(String, Arc<dyn MessageHandler>)>,
}

#[allow(dead_code)]
impl Dispatcher {
    pub fn new(ctx: DispatchContext) -> Self {
        Self {
            ctx,
            exact_handlers: HashMap::new(),
            prefix_handlers: Vec::new(),
        }
    }

    /// 完全一致の `Envelope.kind`（例: `"repo.list"`）にハンドラを登録する。
    pub fn register(&mut self, kind: impl Into<String>, handler: Arc<dyn MessageHandler>) {
        self.exact_handlers.insert(kind.into(), handler);
    }

    /// プレフィックス一致（例: `"repo."`・`"shell."`・`"hist."`）でハンドラを登録する。
    pub fn register_prefix(&mut self, prefix: impl Into<String>, handler: Arc<dyn MessageHandler>) {
        self.prefix_handlers.push((prefix.into(), handler));
    }

    /// ハンドラへ渡すコンテキスト。
    pub fn context(&self) -> &DispatchContext {
        &self.ctx
    }

    fn find_handler(&self, kind: &str) -> Option<&Arc<dyn MessageHandler>> {
        if let Some(handler) = self.exact_handlers.get(kind) {
            return Some(handler);
        }
        self.prefix_handlers
            .iter()
            .find(|(prefix, _)| kind.starts_with(prefix.as_str()))
            .map(|(_, handler)| handler)
    }

    async fn reply_unknown_kind(&self, envelope: &Envelope) {
        tracing::debug!(kind = %envelope.kind, "未登録のメッセージ種別を受信しました");
        let msg = format!("未対応のメッセージ種別です: {}", envelope.kind);
        self.ctx
            .reply_error(envelope, ErrorCode::InvalidParam, msg, None)
            .await;
    }

    /// 1 件の `Envelope` を該当ハンドラへ振り分け、その場で処理を待つ。
    pub async fn dispatch(&self, envelope: Envelope) {
        match self.find_handler(&envelope.kind) {
            Some(handler) => handler.handle(&self.ctx, envelope).await,
            None => self.reply_unknown_kind(&envelope).await,
        }
    }

    /// `inbound_rx` が閉じるまで受信メッセージを振り分け続ける。
    ///
    /// `repo.*` / `tree.*` と `chat.send` は専用キューへ積み、1 本のワーカーが受信順に処理する。
    /// それ以外（`chat.abort` / `shell.*` / `hist.*` など）はこのループのその場で処理する。
    /// 受信口が閉じる（またはこの future が drop される）とキューの送信側が閉じ、
    /// ワーカーは積まれた分を処理して終わる。
    pub async fn run(self, mut inbound_rx: mpsc::Receiver<Envelope>) {
        let (serial_tx, serial_rx) = mpsc::channel(SERIAL_QUEUE_CAPACITY);
        tokio::spawn(run_serial_worker(self.ctx.clone(), serial_rx));

        while let Some(envelope) = inbound_rx.recv().await {
            if !is_serial_kind(&envelope.kind) {
                self.dispatch(envelope).await;
                continue;
            }
            let Some(handler) = self.find_handler(&envelope.kind).cloned() else {
                self.reply_unknown_kind(&envelope).await;
                continue;
            };
            match serial_tx.try_send((handler, envelope)) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full((_, envelope))) => {
                    tracing::warn!(kind = %envelope.kind, "直列処理の待ち行列があふれました");
                    self.ctx
                        .reply_error(
                            &envelope,
                            ErrorCode::Internal,
                            "直列処理の待ち行列があふれました",
                            None,
                        )
                        .await;
                }
                Err(mpsc::error::TrySendError::Closed((_, envelope))) => {
                    tracing::warn!(kind = %envelope.kind, "直列処理のワーカーが止まっています");
                    self.ctx
                        .reply_error(
                            &envelope,
                            ErrorCode::Internal,
                            "直列処理のワーカーが止まっています",
                            None,
                        )
                        .await;
                }
            }
        }
    }
}

/// 専用キューで順に処理すべき `Envelope.kind` かどうかを返す。
///
/// `repo.*` / `tree.*` と `chat.send` を専用キューへ載せ、`chat.abort` などは即時処理する。
fn is_serial_kind(kind: &str) -> bool {
    SERIAL_KIND_PREFIXES.iter().any(|p| kind.starts_with(p)) || SERIAL_EXACT_KINDS.contains(&kind)
}

/// 専用キューの要求を 1 件ずつ順に処理する。
///
/// 各要求は別タスクで動かして終わりを待つ。ハンドラが panic したらその要求に
/// INTERNAL を返し、次の要求へ進む。キューの送信側が閉じたら終わる。
async fn run_serial_worker(
    ctx: DispatchContext,
    mut serial_rx: mpsc::Receiver<(Arc<dyn MessageHandler>, Envelope)>,
) {
    while let Some((handler, envelope)) = serial_rx.recv().await {
        let task_ctx = ctx.clone();
        let task_env = envelope.clone();
        let joined = tokio::spawn(async move {
            handler.handle(&task_ctx, task_env).await;
        })
        .await;
        if let Err(err) = joined {
            tracing::error!(
                kind = %envelope.kind,
                id = %envelope.id,
                error = %err,
                "直列処理のハンドラが異常終了しました"
            );
            ctx.reply_error(
                &envelope,
                ErrorCode::Internal,
                "処理中に内部エラーが発生しました",
                None,
            )
            .await;
        }
    }
}

/// 本番ランタイム用の [`HostInfoProvider`]。
///
/// 実行中のシェル・チャット一覧と利用可能なハーネス一覧を各ハンドラ・レジストリから直接参照して返す。
pub struct RuntimeHostInfo {
    shell_handler: Arc<shell::ShellHandler>,
    chat_handler: Arc<chat::ChatHandler>,
    registry: HarnessRegistry,
}

#[async_trait]
impl HostInfoProvider for RuntimeHostInfo {
    async fn capabilities(&self) -> Vec<HarnessKind> {
        self.registry.kinds()
    }

    async fn active_runs(&self) -> Vec<ActiveRun> {
        let mut runs = self.shell_handler.active_runs();
        runs.extend(self.chat_handler.active_runs());
        runs
    }
}

fn new_runtime_host_info(registry: HarnessRegistry) -> Arc<RuntimeHostInfo> {
    let chat_handler = Arc::new(chat::ChatHandler::new(registry.clone()));
    Arc::new(RuntimeHostInfo {
        shell_handler: Arc::new(shell::ShellHandler::new()),
        chat_handler,
        registry,
    })
}

/// [`GatewayState`] と [`Dispatcher`] で同じ実行状態を共有するための [`RuntimeHostInfo`] を作る。
pub fn build_runtime_host_info() -> Arc<RuntimeHostInfo> {
    new_runtime_host_info(HarnessRegistry::default_registry())
}

/// テスト用に任意の [`HarnessRegistry`] を差し込んだ [`RuntimeHostInfo`] を作る。
#[cfg(test)]
pub(crate) fn build_runtime_host_info_with_registry(
    registry: crate::harness::registry::HarnessRegistry,
) -> Arc<RuntimeHostInfo> {
    new_runtime_host_info(registry)
}

#[cfg(test)]
impl RuntimeHostInfo {
    /// テスト用に巻き戻し時の中断待ち上限を差し替える。
    pub(crate) fn set_rewind_abort_timeout(&self, timeout: Duration) {
        self.chat_handler.set_rewind_abort_timeout(timeout);
    }

    /// テスト用に `shell.exec` が `active_runs` へ登録する直前で停止するフックを設定する。
    pub(crate) fn set_shell_before_register_hook(
        &self,
        reached: Arc<Notify>,
        release: Arc<Notify>,
    ) {
        self.shell_handler
            .set_before_register_hook(reached, release);
    }
}

/// 既定のディスパッチャを組み立てる。
#[allow(dead_code)]
pub fn build_dispatcher(store: StoreHandle, gateway: GatewaySender) -> Dispatcher {
    let gitops = Arc::new(crate::gitops::GitOps::new(store.clone()));
    build_dispatcher_with_parts(
        store,
        gateway,
        Arc::new(shell::ShellHandler::new()),
        gitops,
        HarnessRegistry::default_registry(),
    )
}

/// [`RuntimeHostInfo`] と同じ `ShellHandler`・`ChatHandler` を共有するディスパッチャを組み立てる。
pub fn build_dispatcher_with_host_info(
    store: StoreHandle,
    gateway: GatewaySender,
    host_info: &RuntimeHostInfo,
) -> Dispatcher {
    let gitops = Arc::new(crate::gitops::GitOps::new(store.clone()));
    let ai_handler = Arc::new(ai::AiHandler::new(host_info.registry.clone()));
    build_dispatcher_with_all_handlers(
        store,
        gateway,
        Arc::clone(&host_info.shell_handler),
        Arc::clone(&host_info.chat_handler),
        ai_handler,
        gitops,
    )
}

/// テスト用に `GitOps`（保存先などを差し替えたもの）を渡してディスパッチャを組み立てる。
#[cfg(test)]
pub(crate) fn build_dispatcher_with_gitops(
    store: StoreHandle,
    gateway: GatewaySender,
    gitops: Arc<crate::gitops::GitOps>,
) -> Dispatcher {
    build_dispatcher_with_parts(
        store,
        gateway,
        Arc::new(shell::ShellHandler::new()),
        gitops,
        HarnessRegistry::default_registry(),
    )
}

/// テスト用に `GitOps` とハーネス一覧を差し替えてディスパッチャを組み立てる。
#[cfg(test)]
pub(crate) fn build_dispatcher_with_harnesses(
    store: StoreHandle,
    gateway: GatewaySender,
    gitops: Arc<crate::gitops::GitOps>,
    harnesses: Vec<Arc<dyn crate::harness::Harness>>,
) -> Dispatcher {
    build_dispatcher_with_parts(
        store,
        gateway,
        Arc::new(shell::ShellHandler::new()),
        gitops,
        HarnessRegistry::from_harnesses(harnesses),
    )
}

#[allow(dead_code)]
fn build_dispatcher_with_parts(
    store: StoreHandle,
    gateway: GatewaySender,
    shell_handler: Arc<shell::ShellHandler>,
    gitops: Arc<crate::gitops::GitOps>,
    registry: HarnessRegistry,
) -> Dispatcher {
    let chat_handler = Arc::new(chat::ChatHandler::new(registry.clone()));
    let ai_handler = Arc::new(ai::AiHandler::new(registry));
    build_dispatcher_with_all_handlers(
        store,
        gateway,
        shell_handler,
        chat_handler,
        ai_handler,
        gitops,
    )
}

fn build_dispatcher_with_all_handlers(
    store: StoreHandle,
    gateway: GatewaySender,
    shell_handler: Arc<shell::ShellHandler>,
    chat_handler: Arc<chat::ChatHandler>,
    ai_handler: Arc<ai::AiHandler>,
    gitops: Arc<crate::gitops::GitOps>,
) -> Dispatcher {
    // 削除の前にシェル・チャットの実行を止められるよう、両ハンドラを実行を止める口として登録する
    let file_watcher = Arc::new(FileWatchManager::new());
    let ctx = DispatchContext::new(store, gateway)
        .with_file_watcher(Arc::clone(&file_watcher))
        .with_run_control(Arc::clone(&shell_handler) as Arc<dyn RunControl>)
        .with_run_control(Arc::clone(&chat_handler) as Arc<dyn RunControl>);
    let mut dispatcher = Dispatcher::new(ctx);

    // #8 gitops（repo.* / tree.*）
    dispatcher.register_prefix("repo.", Arc::clone(&gitops) as Arc<dyn MessageHandler>);
    dispatcher.register_prefix("tree.", gitops);

    // #10 shell.*
    dispatcher.register_prefix("shell.", shell_handler);

    // #11 hist.*
    let hist = Arc::new(hist::HistHandler::new(dispatcher.ctx.store().clone()));
    dispatcher.register_prefix("hist.", hist);

    // #15 chat.*
    dispatcher.register_prefix("chat.", chat_handler);

    // #16 ai.*
    dispatcher.register_prefix("ai.", ai_handler);

    // #18 file.*
    let filesvc = Arc::new(FileService::new(
        dispatcher.ctx.store().clone(),
        file_watcher,
    ));
    dispatcher.register_prefix("file.", filesvc);

    dispatcher
}
