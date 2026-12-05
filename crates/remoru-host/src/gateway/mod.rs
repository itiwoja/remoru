#![allow(dead_code)] // 呼び出し側（#15 の session）ができたら外す

//! WebSocket の受付・Origin 検査・トークン認証・同時接続 1 台の管理を行うゲートウェイ層。
//!
//! 仕様は docs/design/05_api.md「共通」「接続」および
//! docs/design/01_requirements.md「接続」「セキュリティ」・03_architecture.md「配置」。

pub mod config;
pub mod error;
pub mod link;
pub mod origin;
pub mod token;
pub mod web;
mod ws;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod web_tests;

use std::collections::{BTreeMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::Router;
use axum::http::{HeaderValue, header};
use axum::routing::get;
use remoru_protocol::conn::{ActiveRun, ConnWelcome, HostStatus};
use remoru_protocol::{Envelope, ErrorBody, ErrorCode, HarnessKind, PROTOCOL_VERSION};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};

use tower_http::compression::CompressionLayer;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::store::error::StoreError;
use crate::store::handle::StoreHandle;
use crate::store::model::JournalEntry;

use config::{GatewayConfig, WS_PATH};
use error::Result;
use token::{PairingToken, PairingTokenSource};
use web::SharedWebSource;

/// `conn.welcome` と `host.status` に載せるホストの動的情報を外から渡すためのトレイト。
#[async_trait]
pub trait HostInfoProvider: Send + Sync {
    /// 利用可能なハーネスの一覧（`conn.welcome.capabilities`）。
    async fn capabilities(&self) -> Vec<HarnessKind>;

    /// 切断中も含めて動いている実行の一覧（`conn.welcome.activeRuns`）。
    async fn active_runs(&self) -> Vec<ActiveRun>;

    /// 実行中のタスク数（`host.status.activeRuns`）。既定では `active_runs` の件数を返す。
    async fn active_run_count(&self) -> u64 {
        self.active_runs().await.len() as u64
    }
}

/// 既定の [`HostInfoProvider`]（使えるハーネスは空、実行中は 0 件）。
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultHostInfo;

#[async_trait]
impl HostInfoProvider for DefaultHostInfo {
    async fn capabilities(&self) -> Vec<HarnessKind> {
        Vec::new()
    }

    async fn active_runs(&self) -> Vec<ActiveRun> {
        Vec::new()
    }
}

/// `inbound_tx` へのノンブロッキング送信結果。
pub(super) enum InboundTrySend {
    Sent,
    Full(Box<Envelope>),
    Closed,
}

/// `chat.chunk` / `shell.chunk` の貯め 1 件ぶん（再同期の後に続きとして送る）。
#[derive(Debug, Clone)]
pub(super) struct ChunkBufferEntry {
    /// 実行内での通し番号。再送とライブ送信の重複抑止に使う
    index: u64,
    /// 再同期のたびに複製しないよう `Arc` で共有する
    envelope: Arc<Envelope>,
    /// `envelope` を JSON 化したときのバイト数（貯めの上限の勘定用）
    bytes: usize,
}

/// 実行（`runId`）ごとの `chat.chunk` / `shell.chunk` の貯め。
#[derive(Debug, Default)]
struct RunChunkBuffer {
    entries: VecDeque<Arc<ChunkBufferEntry>>,
    /// 貯めを作った順番（全体の上限を超えたとき、小さい＝古い実行から捨てる）
    order: u64,
    next_index: u64,
    total_bytes: usize,
    /// 上限を超えて古い分を捨てたことがあるか（`chat.done` / `shell.exit` の `truncated`）
    truncated: bool,
}

/// 全実行の chunk 貯め。
#[derive(Debug, Default)]
struct ChunkBuffers {
    runs: BTreeMap<String, RunChunkBuffer>,
    /// 全実行の貯めの合計バイト数
    total_bytes: usize,
    next_order: u64,
}

impl ChunkBuffers {
    fn remove(&mut self, run_id: &str) {
        if let Some(buf) = self.runs.remove(run_id) {
            self.total_bytes = self.total_bytes.saturating_sub(buf.total_bytes);
        }
    }

    /// 合計が `max_total` 以下になるまで、最も古い実行の先頭から捨てる。
    fn evict_to(&mut self, max_total: usize) {
        while self.total_bytes > max_total {
            let Some(buf) = self
                .runs
                .values_mut()
                .filter(|buf| !buf.entries.is_empty())
                .min_by_key(|buf| buf.order)
            else {
                self.total_bytes = 0;
                break;
            };
            if let Some(evicted) = buf.entries.pop_front() {
                buf.total_bytes = buf.total_bytes.saturating_sub(evicted.bytes);
                self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
                buf.truncated = true;
            }
        }
    }
}

/// 実行ごとの chunk の貯めの上限（10MB）。超えたら古い分から捨てて末尾を残す。
const CHUNK_BUFFER_MAX_BYTES: usize = 10 * 1024 * 1024;

/// 全実行を合わせた chunk の貯めの上限（64MB）。超えたら最も古い実行の先頭から捨てる。
const CHUNK_BUFFER_TOTAL_MAX_BYTES: usize = 64 * 1024 * 1024;

/// 送信チャネル（`outbound_tx`）に流すメッセージ。
#[derive(Debug)]
pub(super) enum OutboundMessage {
    /// 通常のエンベロープ（★ イベントは `seq` 付き）。
    Envelope(Envelope),
    /// `chat.chunk` / `shell.chunk`（貯めへの記録済み）。
    Chunk(ChunkDelivery),
}

/// チャネルに流す chunk 1 件ぶん。
#[derive(Debug)]
pub(super) struct ChunkDelivery {
    run_id: String,
    index: u64,
    envelope: Arc<Envelope>,
}

/// 現在接続中の 1 台のクライアントへの送信口と追い出し通知。
struct ActiveConnection {
    id: u64,
    outbound_tx: mpsc::Sender<OutboundMessage>,
    supersede_tx: Option<oneshot::Sender<()>>,
}

/// 接続の世代番号と現在アクティブな接続を原子的に管理するスロット。
struct ConnectionSlot {
    latest_gen: u64,
    active: Option<ActiveConnection>,
}

struct GatewayInner {
    store: StoreHandle,
    token: Arc<dyn PairingTokenSource>,
    config: GatewayConfig,
    info_provider: Arc<dyn HostInfoProvider>,
    started_at: Instant,
    next_msg_seq: AtomicU64,
    inbound_tx: mpsc::Sender<Envelope>,
    slot: Mutex<ConnectionSlot>,
    chunk_buffers: Mutex<ChunkBuffers>,
    status_changed_tx: watch::Sender<u64>,
    /// ★ イベントの「ジャーナル追記 → 送信キュー投入」を直列化し、seq の昇順で送る
    journal_lock: tokio::sync::Mutex<()>,
    /// 認証前（`conn.hello` 待ち）の接続数の上限
    pending_auth: Arc<Semaphore>,
    /// 送信キューが詰まって切った接続の世代番号（切断理由の判定用）
    stalled_conn: AtomicU64,
}

/// ゲートウェイの共有状態。
///
/// [`router`] に渡して WebSocket 接続を受け付けるとともに、
/// ホストから現在のクライアントへの送信口（[`GatewaySender`]）を提供する。
#[derive(Clone)]
pub struct GatewayState {
    inner: Arc<GatewayInner>,
}

impl std::fmt::Debug for GatewayState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayState")
            .field("config", &self.inner.config)
            .field("connected_clients", &self.connected_clients())
            .finish_non_exhaustive()
    }
}

impl GatewayState {
    /// ゲートウェイの状態と、認証済みクライアントからの `Envelope` を受け取る受信口を作る。
    pub fn new(
        store: StoreHandle,
        token: PairingToken,
        config: GatewayConfig,
        info_provider: Arc<dyn HostInfoProvider>,
    ) -> (Self, mpsc::Receiver<Envelope>) {
        Self::with_token_source(store, Arc::new(token), config, info_provider)
    }

    /// トークンの照合源を差し替えられる版。
    ///
    /// 本番の `serve` は [`token::TokenFileSource`]（`conn.hello` ごとにファイルを読み直す）を渡し、
    /// 稼働中の `remoru host token --reissue / --revoke` が即座に効くようにする。
    pub fn with_token_source(
        store: StoreHandle,
        token: Arc<dyn PairingTokenSource>,
        config: GatewayConfig,
        info_provider: Arc<dyn HostInfoProvider>,
    ) -> (Self, mpsc::Receiver<Envelope>) {
        let inbound_cap = config.inbound_capacity.max(1);
        let (inbound_tx, inbound_rx) = mpsc::channel(inbound_cap);
        let (status_changed_tx, _status_changed_rx) = watch::channel(0u64);
        let pending_auth = Arc::new(Semaphore::new(config.max_pending_auth.max(1)));
        let inner = Arc::new(GatewayInner {
            store,
            token,
            config,
            info_provider,
            started_at: Instant::now(),
            next_msg_seq: AtomicU64::new(1),
            inbound_tx,
            slot: Mutex::new(ConnectionSlot {
                latest_gen: 0,
                active: None,
            }),
            chunk_buffers: Mutex::new(ChunkBuffers::default()),
            status_changed_tx,
            journal_lock: tokio::sync::Mutex::new(()),
            pending_auth,
            stalled_conn: AtomicU64::new(0),
        });
        (Self { inner }, inbound_rx)
    }

    /// 既定の [`DefaultHostInfo`] を使って状態と受信口を作る。
    pub fn with_default_info(
        store: StoreHandle,
        token: PairingToken,
        config: GatewayConfig,
    ) -> (Self, mpsc::Receiver<Envelope>) {
        Self::new(store, token, config, Arc::new(DefaultHostInfo))
    }

    /// ホストから現在のクライアントへ送るための送信口ハンドルを返す。
    pub fn sender(&self) -> GatewaySender {
        GatewaySender {
            inner: Arc::clone(&self.inner),
        }
    }

    /// 現在のクライアントへ `Envelope` を送る。接続が無ければ捨てて `false` を返す。
    pub async fn send(&self, envelope: Envelope) -> bool {
        self.sender().send(envelope).await
    }

    /// ノンブロッキングで現在のクライアントへ `Envelope` を送る。
    /// 接続が無い、または送信キューが満杯なら捨てて `false` を返す。
    pub fn try_send(&self, envelope: Envelope) -> bool {
        self.sender().try_send(envelope)
    }

    /// ★ イベントをジャーナルに記録し、現在のクライアントへ `seq` 付きで送る。
    ///
    /// 接続が無ければジャーナルへの記録だけを行い、再同期（`conn.resync`）で送る。
    pub async fn journal_event(
        &self,
        event_type: &str,
        data: serde_json::Value,
    ) -> std::result::Result<JournalEntry, StoreError> {
        self.sender().journal_event(event_type, data).await
    }

    /// `chat.chunk` / `shell.chunk` を実行ごとの貯めに記録し、現在のクライアントへ送る。
    ///
    /// 接続が無ければ貯めだけを行い、再同期の完了後に続きとして送る。
    pub async fn send_chunk(&self, run_id: &str, envelope: Envelope) -> bool {
        self.sender().send_chunk(run_id, envelope).await
    }

    /// chunk の貯めが上限を超えて古い分を捨てたか（`chat.done` / `shell.exit` の `truncated`）。
    pub fn run_chunks_truncated(&self, run_id: &str) -> bool {
        self.sender().run_chunks_truncated(run_id)
    }

    /// 実行の chunk 貯めを捨てる。`chat.done` / `shell.exit` を記録し終えたら呼ぶ。
    pub fn finish_run(&self, run_id: &str) {
        self.sender().finish_run(run_id)
    }

    /// drop したときに [`Self::finish_run`] 相当を行うガードを返す（`finish_run` の呼び忘れ対策）。
    pub fn run_guard(&self, run_id: &str) -> RunChunkGuard {
        self.sender().run_guard(run_id)
    }

    /// ホスト側のメッセージ ID（`h-000001` 形式）を採番する。
    pub fn next_id(&self) -> String {
        let seq = self.inner.next_msg_seq.fetch_add(1, Ordering::Relaxed);
        format!("h-{seq:06}")
    }

    /// `host.status` の内容が変わったことを通知し、接続中クライアントへ即時送信させる。
    pub fn notify_status_changed(&self) {
        self.inner.status_changed_tx.send_modify(|v| {
            *v = v.wrapping_add(1);
        });
    }

    /// 現在認証済みで接続しているクライアントの台数（0 または 1）を返す。
    pub fn connected_clients(&self) -> u64 {
        let guard = self
            .inner
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        u64::from(guard.active.is_some())
    }

    /// ゲートウェイ起動からの経過秒数（`host.status.uptimeSec`）を返す。
    pub fn uptime_sec(&self) -> u64 {
        self.inner.started_at.elapsed().as_secs()
    }

    pub(super) fn config(&self) -> &GatewayConfig {
        &self.inner.config
    }

    pub(super) fn store(&self) -> &StoreHandle {
        &self.inner.store
    }

    pub(super) fn info_provider(&self) -> &dyn HostInfoProvider {
        self.inner.info_provider.as_ref()
    }

    /// 認証前の接続枠を 1 つ取る。上限に達していれば `None`。
    pub(super) fn try_acquire_pending_auth(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.inner.pending_auth)
            .try_acquire_owned()
            .ok()
    }

    /// この世代の接続が送信キューの詰まりで切られたか（切断理由の判定用）。
    pub(super) fn was_stalled(&self, conn_id: u64) -> bool {
        self.inner.stalled_conn.load(Ordering::Acquire) == conn_id
    }

    pub(super) fn verify_token(&self, candidate: &str) -> bool {
        self.inner.token.verify(candidate)
    }

    pub(super) fn try_send_inbound(&self, envelope: Envelope) -> InboundTrySend {
        match self.inner.inbound_tx.try_send(envelope) {
            Ok(()) => InboundTrySend::Sent,
            Err(mpsc::error::TrySendError::Full(env)) => InboundTrySend::Full(Box::new(env)),
            Err(mpsc::error::TrySendError::Closed(_)) => InboundTrySend::Closed,
        }
    }

    pub(super) async fn reserve_inbound(
        &self,
    ) -> std::result::Result<mpsc::Permit<'_, Envelope>, mpsc::error::SendError<()>> {
        self.inner.inbound_tx.reserve().await
    }

    pub(super) fn subscribe_status_changed(&self) -> watch::Receiver<u64> {
        self.inner.status_changed_tx.subscribe()
    }

    /// 新しい認証済み接続の世代番号を確定して登録し、既存の接続があれば追い出し通知を送る。
    ///
    /// 世代番号の採番とスロットの差し替えを同一ロック内で行うため、
    /// 古い世代が新しい世代を上書きすることは起きない。
    pub(super) fn register_connection(
        &self,
    ) -> (u64, mpsc::Receiver<OutboundMessage>, oneshot::Receiver<()>) {
        let outbound_cap = self.inner.config.outbound_capacity.max(1);
        let (outbound_tx, outbound_rx) = mpsc::channel(outbound_cap);
        let (supersede_tx, supersede_rx) = oneshot::channel();

        let (conn_id, previous) = {
            let mut guard = self
                .inner
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.latest_gen = guard.latest_gen.saturating_add(1);
            let conn_id = guard.latest_gen;
            let previous = guard.active.replace(ActiveConnection {
                id: conn_id,
                outbound_tx,
                supersede_tx: Some(supersede_tx),
            });
            (conn_id, previous)
        };

        if let Some(mut old) = previous
            && let Some(tx) = old.supersede_tx.take()
        {
            let _ = tx.send(());
        }

        (conn_id, outbound_rx, supersede_rx)
    }

    /// 自分が現在登録されている世代である場合だけスロットを空ける。
    pub(super) fn unregister_connection(&self, conn_id: u64) {
        let mut guard = self
            .inner
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.active.as_ref().is_some_and(|conn| conn.id == conn_id) {
            guard.active = None;
        }
    }

    /// 再同期で抜けていたイベントを、元の `type`・`seq`・`data` のまま流し直すエンベロープを作る。
    pub(super) fn make_replayed_event(&self, entry: &JournalEntry) -> Envelope {
        Envelope {
            v: PROTOCOL_VERSION,
            id: self.next_id(),
            kind: entry.record.event_type.clone(),
            r#ref: None,
            seq: Some(entry.seq),
            data: entry.record.data.clone(),
            error: None,
        }
    }

    /// `conn.resync` への応答（完了、またはエラー）を作る。
    pub(super) fn make_resync_response(
        &self,
        ref_id: String,
        error: Option<ErrorBody>,
    ) -> Envelope {
        Envelope {
            v: PROTOCOL_VERSION,
            id: self.next_id(),
            kind: "conn.resync".to_string(),
            r#ref: Some(ref_id),
            seq: None,
            data: serde_json::Value::Null,
            error,
        }
    }

    /// 実行ごとの chunk 貯めの内容を返す（再同期の後に続きとして送る用）。
    ///
    /// 中身は `Arc` で共有し、エンベロープ自体は複製しない。
    pub(super) fn snapshot_chunk_buffers(&self) -> BTreeMap<String, Vec<Arc<ChunkBufferEntry>>> {
        let guard = self
            .inner
            .chunk_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .runs
            .iter()
            .map(|(run_id, buf)| (run_id.clone(), buf.entries.iter().cloned().collect()))
            .collect()
    }

    /// 実行の chunk 貯めを捨てる（`chat.done` / `shell.exit` をこの接続へ送ったとき）。
    pub(super) fn remove_run_buffer(&self, run_id: &str) {
        let mut guard = self
            .inner
            .chunk_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(run_id);
    }

    pub(super) fn make_welcome(&self, ref_id: String, welcome: ConnWelcome) -> Envelope {
        let data = serde_json::to_value(welcome).unwrap_or(serde_json::Value::Null);
        Envelope {
            v: PROTOCOL_VERSION,
            id: self.next_id(),
            kind: "conn.welcome".to_string(),
            r#ref: Some(ref_id),
            seq: None,
            data,
            error: None,
        }
    }

    pub(super) fn make_deny(
        &self,
        ref_id: Option<String>,
        code: ErrorCode,
        message: &str,
    ) -> Envelope {
        Envelope {
            v: PROTOCOL_VERSION,
            id: self.next_id(),
            kind: "conn.deny".to_string(),
            r#ref: ref_id,
            seq: None,
            data: serde_json::Value::Null,
            error: Some(ErrorBody {
                code,
                message: message.to_string(),
                details: None,
            }),
        }
    }

    pub(super) fn make_host_status_with_runs(&self, active_runs: u64) -> Envelope {
        let status = HostStatus {
            uptime_sec: self.uptime_sec(),
            active_runs,
            clients: self.connected_clients(),
        };
        let data = serde_json::to_value(status).unwrap_or(serde_json::Value::Null);
        Envelope {
            v: PROTOCOL_VERSION,
            id: self.next_id(),
            kind: "host.status".to_string(),
            r#ref: None,
            seq: None,
            data,
            error: None,
        }
    }

    pub(super) async fn build_host_status(&self) -> Envelope {
        let active_runs = self.info_provider().active_run_count().await;
        self.make_host_status_with_runs(active_runs)
    }
}

/// ホスト側（session など）から現在の 1 台のクライアントへ送るための送信口。
///
/// 接続が無ければメッセージは捨てる。安価に `Clone` できる。
#[derive(Clone)]
pub struct GatewaySender {
    inner: Arc<GatewayInner>,
}

impl std::fmt::Debug for GatewaySender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewaySender")
            .field("connected_clients", &self.connected_clients())
            .finish_non_exhaustive()
    }
}

impl GatewaySender {
    /// 現在の接続の世代番号と送信口を返す。
    fn active_tx(&self) -> Option<(u64, mpsc::Sender<OutboundMessage>)> {
        let guard = self
            .inner
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .active
            .as_ref()
            .map(|conn| (conn.id, conn.outbound_tx.clone()))
    }

    /// 送信キューに積む。[`GatewayConfig::enqueue_timeout`] を超えて詰まっていたら
    /// その接続を切り（再接続と再同期で取り戻させる）、`false` を返す。
    async fn enqueue(
        &self,
        conn_id: u64,
        tx: &mpsc::Sender<OutboundMessage>,
        message: OutboundMessage,
    ) -> bool {
        match tokio::time::timeout(self.inner.config.enqueue_timeout, tx.send(message)).await {
            Ok(Ok(())) => true,
            Ok(Err(_)) => false,
            Err(_) => {
                tracing::warn!(conn_id, "送信キューが詰まったままのため接続を切ります");
                self.inner.kick_stalled(conn_id);
                false
            }
        }
    }

    /// 現在のクライアントへ `Envelope` を送る。接続が無ければ捨てて `false` を返す。
    ///
    /// 送信キューが [`GatewayConfig::enqueue_timeout`] を超えて詰まっていたら、その接続を切って `false` を返す。
    pub async fn send(&self, envelope: Envelope) -> bool {
        let Some((conn_id, tx)) = self.active_tx() else {
            return false;
        };
        self.enqueue(conn_id, &tx, OutboundMessage::Envelope(envelope))
            .await
    }

    /// ノンブロッキングで現在のクライアントへ `Envelope` を送る。
    /// 接続が無い、または送信キューが満杯なら捨てて `false` を返す。
    pub fn try_send(&self, envelope: Envelope) -> bool {
        let guard = self
            .inner
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(conn) = guard.active.as_ref() else {
            return false;
        };
        conn.outbound_tx
            .try_send(OutboundMessage::Envelope(envelope))
            .is_ok()
    }

    /// `chat.chunk` / `shell.chunk` を実行ごとの貯めに記録してから、現在のクライアントへ送る。
    ///
    /// 接続が無ければ貯めだけを行い、再同期の完了後に続きとして送る。
    /// 貯めが [`CHUNK_BUFFER_MAX_BYTES`] を超えたら古い分から捨てて末尾を残す。
    /// 送信は待たない。送信キューが満杯なら chunk を捨てて接続を切り、
    /// 再接続後の再同期で貯めから続きを送り直させる（抜けたまま進めない）。
    pub async fn send_chunk(&self, run_id: &str, envelope: Envelope) -> bool {
        let envelope = Arc::new(envelope);
        let index = self.inner.buffer_chunk(run_id, Arc::clone(&envelope));
        let Some((conn_id, tx)) = self.active_tx() else {
            return false;
        };
        match tx.try_send(OutboundMessage::Chunk(ChunkDelivery {
            run_id: run_id.to_string(),
            index,
            envelope,
        })) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(
                    conn_id,
                    run = run_id,
                    "送信キューが満杯のため chunk を捨てて接続を切ります（再同期で送り直す）"
                );
                self.inner.kick_stalled(conn_id);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// ★ イベントをジャーナルに記録し、現在のクライアントへ `seq` 付きで送る。
    ///
    /// 接続が無ければジャーナルへの記録だけを行い、再同期（`conn.resync`）で送る。
    /// 追記と送信キューへの投入を同じロックの中で行うため、並行に呼んでも seq の昇順で届く。
    pub async fn journal_event(
        &self,
        event_type: &str,
        data: serde_json::Value,
    ) -> std::result::Result<JournalEntry, StoreError> {
        let _order = self.inner.journal_lock.lock().await;
        let entry = self
            .inner
            .store
            .append_journal(event_type.to_string(), data.clone(), now_epoch_ms())
            .await?;
        let delivered = self
            .send(Envelope {
                v: PROTOCOL_VERSION,
                id: self.next_id(),
                kind: event_type.to_string(),
                r#ref: None,
                seq: Some(entry.seq),
                data,
                error: None,
            })
            .await;
        if !delivered {
            tracing::debug!(
                kind = event_type,
                seq = entry.seq,
                "クライアントへ送れなかったため ★ イベントをジャーナルにだけ記録しました"
            );
        }
        Ok(entry)
    }

    /// chunk の貯めが上限を超えて古い分を捨てたか（`chat.done` / `shell.exit` の `truncated`）。
    pub fn run_chunks_truncated(&self, run_id: &str) -> bool {
        let guard = self
            .inner
            .chunk_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.runs.get(run_id).is_some_and(|buf| buf.truncated)
    }

    /// 実行の chunk 貯めを捨てる。`chat.done` / `shell.exit` を記録し終えたら呼ぶ。
    pub fn finish_run(&self, run_id: &str) {
        let mut guard = self
            .inner
            .chunk_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(run_id);
    }

    /// drop したときに [`Self::finish_run`] 相当を行うガードを返す。
    ///
    /// 実行の開始時に作って実行のタスクに持たせておけば、エラーや panic で
    /// `finish_run` を呼び損ねても貯めが残り続けない。
    pub fn run_guard(&self, run_id: &str) -> RunChunkGuard {
        RunChunkGuard {
            sender: self.clone(),
            run_id: run_id.to_string(),
        }
    }

    /// ホスト側のメッセージ ID（`h-000001` 形式）を採番する。
    pub fn next_id(&self) -> String {
        let seq = self.inner.next_msg_seq.fetch_add(1, Ordering::Relaxed);
        format!("h-{seq:06}")
    }

    /// `host.status` の変化を通知し、接続中クライアントへ即時送信させる。
    pub fn notify_status_changed(&self) {
        self.inner.status_changed_tx.send_modify(|v| {
            *v = v.wrapping_add(1);
        });
    }

    /// 現在認証済みで接続しているクライアントの台数（0 または 1）を返す。
    pub fn connected_clients(&self) -> u64 {
        let guard = self
            .inner
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        u64::from(guard.active.is_some())
    }
}

/// drop したときに実行の chunk 貯めを捨てるガード（[`GatewaySender::run_guard`]）。
#[derive(Debug)]
pub struct RunChunkGuard {
    sender: GatewaySender,
    run_id: String,
}

impl RunChunkGuard {
    /// 対象の実行 ID。
    pub fn run_id(&self) -> &str {
        &self.run_id
    }
}

impl Drop for RunChunkGuard {
    fn drop(&mut self) {
        self.sender.finish_run(&self.run_id);
    }
}

impl GatewayInner {
    /// chunk を実行ごとの貯めに記録し、実行内での通し番号を返す。
    ///
    /// 実行の貯めが [`CHUNK_BUFFER_MAX_BYTES`] を超えたら古い分から捨てて末尾を残し、
    /// `truncated` を true にする（04_data.md のシェル出力と同じ方針）。
    /// 全実行の合計が [`CHUNK_BUFFER_TOTAL_MAX_BYTES`] を超えたら、最も古い実行の先頭から捨てる。
    fn buffer_chunk(&self, run_id: &str, envelope: Arc<Envelope>) -> u64 {
        self.buffer_chunk_with_limits(
            run_id,
            envelope,
            CHUNK_BUFFER_MAX_BYTES,
            CHUNK_BUFFER_TOTAL_MAX_BYTES,
        )
    }

    fn buffer_chunk_with_limits(
        &self,
        run_id: &str,
        envelope: Arc<Envelope>,
        max_run_bytes: usize,
        max_total_bytes: usize,
    ) -> u64 {
        let bytes = serde_json::to_string(&*envelope)
            .map(|json| json.len())
            .unwrap_or(0);
        let mut guard = self
            .chunk_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let bufs = &mut *guard;
        let order = bufs.next_order;
        let buf = bufs.runs.entry(run_id.to_string()).or_insert_with(|| {
            bufs.next_order = bufs.next_order.wrapping_add(1);
            RunChunkBuffer {
                order,
                ..RunChunkBuffer::default()
            }
        });
        let index = buf.next_index;
        buf.next_index = buf.next_index.wrapping_add(1);
        buf.entries.push_back(Arc::new(ChunkBufferEntry {
            index,
            envelope,
            bytes,
        }));
        buf.total_bytes += bytes;
        bufs.total_bytes += bytes;
        while buf.total_bytes > max_run_bytes {
            match buf.entries.pop_front() {
                Some(evicted) => {
                    buf.total_bytes = buf.total_bytes.saturating_sub(evicted.bytes);
                    bufs.total_bytes = bufs.total_bytes.saturating_sub(evicted.bytes);
                }
                None => {
                    bufs.total_bytes = bufs.total_bytes.saturating_sub(buf.total_bytes);
                    buf.total_bytes = 0;
                    break;
                }
            }
            buf.truncated = true;
        }
        bufs.evict_to(max_total_bytes);
        index
    }

    /// 送信キューが詰まった接続を切る。接続ループには追い出しと同じ通知で知らせ、
    /// `stalled_conn` で理由を区別させる。
    fn kick_stalled(&self, conn_id: u64) {
        let old = {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.active.as_ref().is_some_and(|conn| conn.id == conn_id) {
                self.stalled_conn.store(conn_id, Ordering::Release);
                guard.active.take()
            } else {
                None
            }
        };
        if let Some(mut old) = old
            && let Some(tx) = old.supersede_tx.take()
        {
            let _ = tx.send(());
        }
    }
}

/// 現在時刻（UTC epoch ミリ秒）。
fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `/remoru` の WebSocket と `/`・`/assets/*` の Web 配信をまとめたルーターを組み立てる。
///
/// - WebSocket 以外の未知のパスは 404
/// - 全レスポンスに CSP・`X-Content-Type-Options`・`Referrer-Policy` を付ける
///   （docs/design/05_api.md「HTTP（Web の配信）」）
/// - 静的ファイルは `Accept-Encoding` に応じて gzip / br で圧縮する
pub fn router(state: GatewayState, web: SharedWebSource) -> Router {
    let ws_router: Router<()> = Router::new()
        .route(WS_PATH, get(ws::ws_handler))
        .with_state(state);

    let web_router: Router<()> = Router::new()
        .route("/", get(web::index))
        .route(web::ASSETS_ROUTE, get(web::asset))
        .fallback(web::not_found)
        .route_layer(CompressionLayer::new())
        .route_layer(SetResponseHeaderLayer::appending(
            header::VARY,
            HeaderValue::from_static("Accept-Encoding"),
        ))
        .with_state(web);

    Router::new()
        .merge(ws_router)
        .merge(web_router)
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(web::CSP),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
}

/// ループバック（`tailscale serve` の転送先）と Tailscale の IPv4 アドレスだけで待ち受ける。
///
/// `0.0.0.0` では開かない。LAN・公衆側のインターフェースからは届かない。
pub async fn bind_listeners(port: u16) -> Result<Vec<TcpListener>> {
    let mut addrs = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
    addrs.extend(tailscale_ipv4s());
    let mut listeners = Vec::new();
    for ip in addrs {
        listeners.push(TcpListener::bind(SocketAddr::new(ip, port)).await?);
    }
    Ok(listeners)
}

/// `tailscale ip -4` の結果（100.64.0.0/10 のものだけ）。tailscale が無ければ空。
fn tailscale_ipv4s() -> Vec<IpAddr> {
    let Ok(out) = std::process::Command::new("tailscale")
        .args(["ip", "-4"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse::<Ipv4Addr>().ok())
        .filter(|ip| ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]))
        .map(IpAddr::V4)
        .collect()
}

/// 渡されたリスナーすべてでゲートウェイのルーターを待ち受ける。
pub async fn serve(
    listeners: Vec<TcpListener>,
    state: GatewayState,
    web: SharedWebSource,
) -> Result<()> {
    let app = router(state, web);
    let mut set = tokio::task::JoinSet::new();
    for l in listeners {
        let app = app.clone();
        set.spawn(async move { axum::serve(l, app).await });
    }
    while let Some(r) = set.join_next().await {
        r.map_err(std::io::Error::other)??;
    }
    Ok(())
}
