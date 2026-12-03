//! 認証済み WebSocket メッセージのディスパッチャ（M2 以降の共通土台）。
//!
//! gateway の `inbound_rx` から届く `Envelope` を `Envelope.kind` で各ドメインのハンドラへ振り分ける。
//! #8 は `repo.*` / `tree.*` を登録し、以降の #10（`shell.*`）・#11（`hist.*`）などは
//! [`build_dispatcher`] にハンドラ登録を追記するだけで差し込める。

mod shell;

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use remoru_protocol::conn::ActiveRun;
use remoru_protocol::{
    Envelope, ErrorBody, ErrorCode, ErrorDetails, HarnessKind, PROTOCOL_VERSION,
};
use tokio::sync::mpsc;

use crate::gateway::{GatewaySender, HostInfoProvider};
use crate::store::error::StoreError;
use crate::store::handle::StoreHandle;
use crate::store::model::JournalEntry;

/// ハンドラへ渡す実行コンテキスト（ストアとゲートウェイ送信口）。
#[derive(Clone, Debug)]
pub struct DispatchContext {
    store: StoreHandle,
    gateway: GatewaySender,
}

#[allow(dead_code)]
impl DispatchContext {
    pub fn new(store: StoreHandle, gateway: GatewaySender) -> Self {
        Self { store, gateway }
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

    /// 1 件の `Envelope` を該当ハンドラへ振り分ける。
    pub async fn dispatch(&self, envelope: Envelope) {
        if let Some(handler) = self.exact_handlers.get(&envelope.kind) {
            handler.handle(&self.ctx, envelope).await;
            return;
        }
        for (prefix, handler) in &self.prefix_handlers {
            if envelope.kind.starts_with(prefix.as_str()) {
                handler.handle(&self.ctx, envelope).await;
                return;
            }
        }
        tracing::debug!(kind = %envelope.kind, "未登録のメッセージ種別を受信しました");
        let msg = format!("未対応のメッセージ種別です: {}", envelope.kind);
        self.ctx
            .reply_error(&envelope, ErrorCode::InvalidParam, msg, None)
            .await;
    }

    /// `inbound_rx` が閉じるまで受信メッセージを順に振り分け続ける。
    pub async fn run(self, mut inbound_rx: mpsc::Receiver<Envelope>) {
        while let Some(envelope) = inbound_rx.recv().await {
            self.dispatch(envelope).await;
        }
    }
}

/// 本番ランタイム用の [`HostInfoProvider`]。
///
/// 実行中のシェル一覧を [`shell::ShellHandler`] から直接参照して返す。
pub struct RuntimeHostInfo {
    shell_handler: Arc<shell::ShellHandler>,
}

#[async_trait]
impl HostInfoProvider for RuntimeHostInfo {
    async fn capabilities(&self) -> Vec<HarnessKind> {
        Vec::new()
    }

    async fn active_runs(&self) -> Vec<ActiveRun> {
        self.shell_handler.active_runs()
    }
}

/// [`GatewayState`] と [`Dispatcher`] で同じシェル実行状態を共有するための [`RuntimeHostInfo`] を作る。
pub fn build_runtime_host_info() -> Arc<RuntimeHostInfo> {
    Arc::new(RuntimeHostInfo {
        shell_handler: Arc::new(shell::ShellHandler::new()),
    })
}

/// 既定のディスパッチャを組み立てる。
///
/// 後続の #10（`shell.*`）・#11（`hist.*`）などはここにハンドラ登録を追記する。
#[allow(dead_code)]
pub fn build_dispatcher(store: StoreHandle, gateway: GatewaySender) -> Dispatcher {
    build_dispatcher_with_shell(store, gateway, Arc::new(shell::ShellHandler::new()))
}

/// [`RuntimeHostInfo`] と同じ `ShellHandler` を共有するディスパッチャを組み立てる。
pub fn build_dispatcher_with_host_info(
    store: StoreHandle,
    gateway: GatewaySender,
    host_info: &RuntimeHostInfo,
) -> Dispatcher {
    build_dispatcher_with_shell(store, gateway, Arc::clone(&host_info.shell_handler))
}

fn build_dispatcher_with_shell(
    store: StoreHandle,
    gateway: GatewaySender,
    shell_handler: Arc<shell::ShellHandler>,
) -> Dispatcher {
    let ctx = DispatchContext::new(store.clone(), gateway);
    let mut dispatcher = Dispatcher::new(ctx);

    // #8 gitops（repo.* / tree.*）
    let gitops = Arc::new(crate::gitops::GitOps::new(store));
    dispatcher.register_prefix("repo.", Arc::clone(&gitops) as Arc<dyn MessageHandler>);
    dispatcher.register_prefix("tree.", gitops);

    // 後続のハンドラ登録（#10 shell.* / #11 hist.* など）はここに追記する
    // #10 shell.*
    dispatcher.register_prefix("shell.", shell_handler);

    // #11 hist.*
    let hist = Arc::new(hist::HistHandler::new(dispatcher.ctx.store().clone()));
    dispatcher.register_prefix("hist.", hist);

    dispatcher
}

mod hist;
