//! WebSocket 接続のハンドシェイク・認証・keepalive・メッセージ中継・再同期（`conn.resync`）。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use remoru_protocol::conn::{ActiveRun, ConnHello, ConnResync, ConnWelcome};
use remoru_protocol::{Envelope, ErrorBody, ErrorCode, HarnessKind, PROTOCOL_VERSION};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior};

use crate::store::error::StoreError;
use crate::store::model::JournalResync;

use super::config::{MAX_FRAME_SIZE, MAX_MESSAGE_SIZE};
use super::origin::{OriginCheck, check_origin};
use super::{GatewayState, InboundTrySend, OutboundMessage, now_epoch_ms};

const MSG_AUTH_FAILED: &str = "認証に失敗しました";
const MSG_PROTOCOL_VERSION_MISMATCH: &str = "プロトコルの版が一致しません";
const MSG_SUPERSEDED: &str = "別の端末が接続したため切断されました";
const MSG_INVALID_HELLO: &str = "接続メッセージの形式が不正です";
const MSG_INVALID_RESYNC: &str = "再同期メッセージの形式が不正です";
const MSG_SEQ_TOO_OLD: &str =
    "再同期の起点がジャーナルより古いため、一覧と履歴を取り直してください";
const MSG_INTERNAL_ERROR: &str = "ホストの内部エラーが発生しました";

/// 受け取った `type` をホスト内で扱う最大文字数。応答にそのまま載るので切り詰める。
const MAX_KIND_CHARS: usize = 128;

/// ライブで送った ★ イベントの seq を覚えておく上限件数（再同期の完了で古い分は捨てる）。
const MAX_LIVE_SEQS: usize = 4096;

/// この接続で送った ★ イベントの記録（再送とライブ送信の重複抑止）。
#[derive(Debug, Default)]
struct DeliveredSeqs {
    /// ライブで送った seq。再同期の再送ではここに入っているものだけを除く
    live: BTreeSet<u64>,
    /// 再同期で送り終えた範囲の上端。これ以下のライブ送信は再送かクライアント既知なので捨てる
    replay_mark: u64,
}

impl DeliveredSeqs {
    fn record_live(&mut self, seq: u64) {
        self.live.insert(seq);
        while self.live.len() > MAX_LIVE_SEQS {
            self.live.pop_first();
        }
    }

    /// 再同期が `upto` まで送り終えたことを記録し、もう要らない記録を捨てる。
    fn finish_replay(&mut self, upto: u64) {
        self.replay_mark = self.replay_mark.max(upto);
        self.live = self.live.split_off(&(self.replay_mark.saturating_add(1)));
    }
}

/// 未登録の `type` などが応答にそのまま載っても膨らまないよう、`kind` を切り詰める。
pub(super) fn limit_kind(env: &mut Envelope) {
    if let Some((idx, _)) = env.kind.char_indices().nth(MAX_KIND_CHARS) {
        env.kind.truncate(idx);
    }
}

/// `/remoru` の WebSocket ハンドラ。
///
/// アップグレード前に Origin 検査を行い、不一致なら HTTP 403 を返す。
pub(super) async fn ws_handler(
    headers: HeaderMap,
    State(state): State<GatewayState>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if check_origin(&headers) != OriginCheck::Allowed {
        tracing::warn!("Origin 検査で WebSocket 接続を拒否しました");
        return StatusCode::FORBIDDEN.into_response();
    }

    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };

    // 認証前の接続数を制限する。枠は conn.hello の処理が終わるまで持つ
    let Some(permit) = state.try_acquire_pending_auth() else {
        tracing::warn!("認証前の接続数が上限に達したため WebSocket 接続を断りました");
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };

    ws.max_message_size(MAX_MESSAGE_SIZE)
        .max_frame_size(MAX_FRAME_SIZE)
        .on_upgrade(move |socket| handle_socket(socket, state, permit))
}

/// 接続終了時に必ずアクティブ接続スロットを解放するガード。
///
/// 自分が登録した世代番号と一致する場合だけスロットを空ける。
struct ActiveConnectionGuard {
    state: GatewayState,
    conn_id: u64,
}

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.state.unregister_connection(self.conn_id);
    }
}

/// 認証に成功し、世代番号とスロットの登録まで完了した接続情報。
struct AuthenticatedConnection {
    hello_id: String,
    hello: ConnHello,
    conn_id: u64,
    outbound_rx: mpsc::Receiver<OutboundMessage>,
    supersede_rx: oneshot::Receiver<()>,
    _active_guard: ActiveConnectionGuard,
}

/// 追い出し割り込みに対応した送信処理の結果。
enum SendOutcome {
    Sent,
    Superseded,
    Failed,
}

async fn handle_socket(
    socket: WebSocket,
    state: GatewayState,
    pending_auth: tokio::sync::OwnedSemaphorePermit,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    let auth = wait_for_hello(&mut ws_rx, &mut ws_tx, &state).await;
    drop(pending_auth);
    let Some(auth) = auth else {
        return;
    };

    let AuthenticatedConnection {
        hello_id,
        hello,
        conn_id,
        mut outbound_rx,
        mut supersede_rx,
        _active_guard,
    } = auth;

    let send_timeout = state.config().send_timeout;
    let inbound_send_timeout = state.config().inbound_send_timeout;

    tracing::info!(
        conn_id,
        client_version = %hello.client_version,
        client_os = ?hello.client_os,
        "クライアント接続を認証しました"
    );

    let mut status_changed_rx = state.subscribe_status_changed();
    status_changed_rx.borrow_and_update();

    // inbound チャネル満杯中もクライアントからの pong / Close を読めるよう、有界の一時待機キューを持つ
    let pending_inbound_limit = state.config().inbound_capacity.max(16);
    let mut pre_welcome_inbound: VecDeque<Envelope> = VecDeque::new();

    // welcome 用の情報取得中も、追い出し通知・タイムアウト・クライアント切断を監視する
    let welcome_deadline = Instant::now() + send_timeout;
    let welcome_sleep = tokio::time::sleep_until(welcome_deadline);
    tokio::pin!(welcome_sleep);
    let fetch_fut = fetch_welcome_info(&state);
    tokio::pin!(fetch_fut);

    let welcome_info = loop {
        tokio::select! {
            biased;
            _ = &mut supersede_rx => {
                handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                return;
            }
            _ = &mut welcome_sleep => {
                tracing::warn!(
                    conn_id,
                    "conn.welcome 用の情報取得がタイムアウトしたため切断します"
                );
                drop(_active_guard);
                let deny =
                    state.make_deny(Some(hello_id), ErrorCode::Internal, MSG_INTERNAL_ERROR);
                send_envelope_and_close(&mut ws_tx, &deny, send_timeout).await;
                return;
            }
            res = &mut fetch_fut => break res,
            incoming = ws_rx.next() => {
                match incoming {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => {
                        tracing::info!(
                            conn_id,
                            "conn.welcome 用の情報取得中にクライアントが切断したため終了します"
                        );
                        return;
                    }
                    Some(Ok(Message::Ping(_))) => {
                        let remaining = welcome_deadline.saturating_duration_since(Instant::now());
                        match flush_interruptible(&mut ws_tx, remaining, &mut supersede_rx).await {
                            SendOutcome::Sent => {}
                            SendOutcome::Superseded => {
                                handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                                return;
                            }
                            SendOutcome::Failed => {
                                tracing::warn!(
                                    conn_id,
                                    "conn.welcome 準備中の pong フラッシュに失敗またはタイムアウトしたため切断します"
                                );
                                return;
                            }
                        }
                    }
                    Some(Ok(Message::Pong(_) | Message::Binary(_))) => {}
                    Some(Ok(Message::Text(text))) => {
                        let Ok(mut env) = serde_json::from_str::<Envelope>(text.as_str()) else {
                            tracing::debug!(conn_id, "不正な JSON を受信したため破棄しました");
                            continue;
                        };
                        limit_kind(&mut env);
                        if env.kind == "conn.hello" {
                            tracing::debug!(
                                conn_id,
                                "認証後に重複した conn.hello を受信したため破棄しました"
                            );
                            continue;
                        }
                        if pre_welcome_inbound.len() < pending_inbound_limit {
                            pre_welcome_inbound.push_back(env);
                        } else {
                            tracing::warn!(
                                conn_id,
                                "conn.welcome 準備中に受信キューの上限を超えたため切断します"
                            );
                            drop(_active_guard);
                            let deny = state.make_deny(
                                Some(hello_id),
                                ErrorCode::Internal,
                                MSG_INTERNAL_ERROR,
                            );
                            send_envelope_and_close(&mut ws_tx, &deny, send_timeout).await;
                            return;
                        }
                    }
                }
            }
        }
    };

    let (current_seq, capabilities, active_runs) = match welcome_info {
        Ok(info) => info,
        Err(err) => {
            tracing::error!(conn_id, error = %err, "ジャーナルの最新 seq の取得に失敗しました");
            drop(_active_guard);
            let deny = state.make_deny(Some(hello_id), ErrorCode::Internal, MSG_INTERNAL_ERROR);
            send_envelope_and_close(&mut ws_tx, &deny, send_timeout).await;
            return;
        }
    };
    let active_run_count = active_runs.len() as u64;

    let welcome = state.make_welcome(
        hello_id,
        ConnWelcome {
            host_version: env!("CARGO_PKG_VERSION").to_string(),
            current_seq,
            capabilities,
            active_runs,
        },
    );
    match send_envelope_interruptible(&mut ws_tx, &welcome, send_timeout, &mut supersede_rx).await {
        SendOutcome::Sent => {}
        SendOutcome::Superseded => {
            handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
            return;
        }
        SendOutcome::Failed => {
            tracing::warn!(
                conn_id,
                "conn.welcome の送信に失敗またはタイムアウトしたため切断します"
            );
            return;
        }
    }

    // 接続直後に host.status を 1 回送る
    let initial_status = state.make_host_status_with_runs(active_run_count);
    match send_envelope_interruptible(&mut ws_tx, &initial_status, send_timeout, &mut supersede_rx)
        .await
    {
        SendOutcome::Sent => {}
        SendOutcome::Superseded => {
            handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
            return;
        }
        SendOutcome::Failed => {
            tracing::warn!(
                conn_id,
                "初期 host.status の送信に失敗またはタイムアウトしたため切断します"
            );
            return;
        }
    }

    let ping_interval = state.config().ping_interval;
    let max_missed_pongs = state.config().max_missed_pongs.max(1);
    let status_interval = state.config().status_interval;

    let mut ping_ticker = tokio::time::interval_at(Instant::now() + ping_interval, ping_interval);
    ping_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut status_ticker =
        tokio::time::interval_at(Instant::now() + status_interval, status_interval);
    status_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut missed_pongs: u32 = 0;
    // この接続ですでに送った ★ イベントの記録（再送とライブ送信の重複抑止）
    let mut delivered_seqs = DeliveredSeqs::default();
    // この接続ですでに送った chunk の run ごとの通し番号
    let mut delivered_chunk_index: HashMap<String, u64> = HashMap::new();
    let mut pending_inbound: VecDeque<(Envelope, Instant)> = VecDeque::new();
    for env in pre_welcome_inbound {
        if env.kind == "conn.resync" {
            // welcome 前に届いた conn.resync もここで処理する
            match handle_resync(
                &state,
                &env,
                &mut ws_tx,
                send_timeout,
                &mut supersede_rx,
                &mut delivered_seqs,
                &mut delivered_chunk_index,
            )
            .await
            {
                SendOutcome::Sent => {}
                SendOutcome::Superseded => {
                    handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                    return;
                }
                SendOutcome::Failed => {
                    tracing::warn!(
                        conn_id,
                        "conn.resync の処理中に送信に失敗したため切断します"
                    );
                    return;
                }
            }
            continue;
        }
        if pending_inbound.is_empty() {
            match state.try_send_inbound(env) {
                InboundTrySend::Sent => {}
                InboundTrySend::Full(env) => {
                    pending_inbound.push_back((*env, Instant::now()));
                }
                InboundTrySend::Closed => {
                    tracing::debug!(
                        conn_id,
                        "session 側の受信口が閉じているためメッセージを破棄しました"
                    );
                }
            }
        } else {
            pending_inbound.push_back((env, Instant::now()));
        }
    }

    loop {
        let pending_deadline = pending_inbound
            .front()
            .map(|(_, queued_at)| *queued_at + inbound_send_timeout);

        tokio::select! {
            biased;

            _ = &mut supersede_rx => {
                handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                break;
            }

            permit = state.reserve_inbound(), if !pending_inbound.is_empty() => {
                match permit {
                    Ok(permit) => {
                        if let Some((env, _)) = pending_inbound.pop_front() {
                            permit.send(env);
                        }
                    }
                    Err(_) => {
                        tracing::debug!(
                            conn_id,
                            dropped = pending_inbound.len(),
                            "session 側の受信口が閉じているためメッセージを破棄しました"
                        );
                        pending_inbound.clear();
                    }
                }
            }

            _ = sleep_until_opt(pending_deadline), if pending_deadline.is_some() => {
                tracing::warn!(
                    conn_id,
                    pending = pending_inbound.len(),
                    "session 向けチャネルの送信待ちが上限を超えたため切断します"
                );
                let deny = state.make_deny(None, ErrorCode::Internal, MSG_INTERNAL_ERROR);
                send_envelope_and_close(&mut ws_tx, &deny, send_timeout).await;
                break;
            }

            outbound = outbound_rx.recv() => {
                let Some(message) = outbound else {
                    break;
                };
                let envelope = match classify_outbound(
                    conn_id,
                    message,
                    &mut delivered_seqs,
                    &mut delivered_chunk_index,
                    &state,
                ) {
                    Some(envelope) => envelope,
                    None => continue,
                };
                match send_envelope_interruptible(
                    &mut ws_tx,
                    &envelope,
                    send_timeout,
                    &mut supersede_rx,
                )
                .await
                {
                    SendOutcome::Sent => {}
                    SendOutcome::Superseded => {
                        handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                        break;
                    }
                    SendOutcome::Failed => {
                        tracing::warn!(
                            conn_id,
                            kind = %envelope.kind,
                            "メッセージの送信に失敗またはタイムアウトしたため切断します"
                        );
                        break;
                    }
                }
            }

            _ = ping_ticker.tick() => {
                if missed_pongs >= max_missed_pongs {
                    tracing::warn!(
                        conn_id,
                        missed_pongs,
                        "pong が連続して返らないため接続を切断します"
                    );
                    close_socket(&mut ws_tx, send_timeout).await;
                    break;
                }
                match send_message_interruptible(
                    &mut ws_tx,
                    Message::Ping(Bytes::new()),
                    send_timeout,
                    &mut supersede_rx,
                )
                .await
                {
                    SendOutcome::Sent => {
                        missed_pongs = missed_pongs.saturating_add(1);
                    }
                    SendOutcome::Superseded => {
                        handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                        break;
                    }
                    SendOutcome::Failed => {
                        tracing::warn!(
                            conn_id,
                            "ping の送信に失敗またはタイムアウトしたため切断します"
                        );
                        break;
                    }
                }
            }

            changed = status_changed_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let status = tokio::select! {
                    biased;
                    _ = &mut supersede_rx => {
                        handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                        break;
                    }
                    status = state.build_host_status() => status,
                };
                match send_envelope_interruptible(
                    &mut ws_tx,
                    &status,
                    send_timeout,
                    &mut supersede_rx,
                )
                .await
                {
                    SendOutcome::Sent => {
                        status_ticker.reset();
                    }
                    SendOutcome::Superseded => {
                        handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                        break;
                    }
                    SendOutcome::Failed => {
                        tracing::warn!(
                            conn_id,
                            "host.status の送信に失敗またはタイムアウトしたため切断します"
                        );
                        break;
                    }
                }
            }

            _ = status_ticker.tick() => {
                let status = tokio::select! {
                    biased;
                    _ = &mut supersede_rx => {
                        handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                        break;
                    }
                    status = state.build_host_status() => status,
                };
                match send_envelope_interruptible(
                    &mut ws_tx,
                    &status,
                    send_timeout,
                    &mut supersede_rx,
                )
                .await
                {
                    SendOutcome::Sent => {}
                    SendOutcome::Superseded => {
                        handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                        break;
                    }
                    SendOutcome::Failed => {
                        tracing::warn!(
                            conn_id,
                            "定期 host.status の送信に失敗またはタイムアウトしたため切断します"
                        );
                        break;
                    }
                }
            }

            incoming = ws_rx.next(), if pending_inbound.len() < pending_inbound_limit => {
                match incoming {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => {
                        break;
                    }
                    Some(Ok(Message::Pong(_))) => {
                        missed_pongs = 0;
                    }
                    Some(Ok(Message::Ping(_))) => {
                        // tungstenite が自動生成した Pong を速やかに押し出す
                        match flush_interruptible(&mut ws_tx, send_timeout, &mut supersede_rx).await
                        {
                            SendOutcome::Sent => {}
                            SendOutcome::Superseded => {
                                handle_superseded(conn_id, &state, &mut ws_tx, send_timeout).await;
                                break;
                            }
                            SendOutcome::Failed => {
                                tracing::warn!(
                                    conn_id,
                                    "pong のフラッシュに失敗またはタイムアウトしたため切断します"
                                );
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        tracing::debug!(conn_id, "バイナリフレームを受信したため破棄しました");
                    }
                    Some(Ok(Message::Text(text))) => {
                        let Ok(mut env) = serde_json::from_str::<Envelope>(text.as_str()) else {
                            tracing::debug!(conn_id, "不正な JSON を受信したため破棄しました");
                            continue;
                        };
                        limit_kind(&mut env);
                        if env.kind == "conn.hello" {
                            tracing::debug!(
                                conn_id,
                                "認証後に重複した conn.hello を受信したため破棄しました"
                            );
                            continue;
                        }
                        if env.kind == "conn.resync" {
                            // 再同期はセッションに中継せず、この場でジャーナルの再送と
                            // 実行中 chunk の続き送信までを行う
                            match handle_resync(
                                &state,
                                &env,
                                &mut ws_tx,
                                send_timeout,
                                &mut supersede_rx,
                                &mut delivered_seqs,
                                &mut delivered_chunk_index,
                            )
                            .await
                            {
                                SendOutcome::Sent => {}
                                SendOutcome::Superseded => {
                                    handle_superseded(
                                        conn_id,
                                        &state,
                                        &mut ws_tx,
                                        send_timeout,
                                    )
                                    .await;
                                    break;
                                }
                                SendOutcome::Failed => {
                                    tracing::warn!(
                                        conn_id,
                                        "conn.resync の処理中に送信に失敗したため切断します"
                                    );
                                    break;
                                }
                            }
                            continue;
                        }
                        if pending_inbound.is_empty() {
                            match state.try_send_inbound(env) {
                                InboundTrySend::Sent => {}
                                InboundTrySend::Full(env) => {
                                    pending_inbound.push_back((*env, Instant::now()));
                                }
                                InboundTrySend::Closed => {
                                    tracing::debug!(
                                        conn_id,
                                        "session 側の受信口が閉じているためメッセージを破棄しました"
                                    );
                                }
                            }
                        } else {
                            pending_inbound.push_back((env, Instant::now()));
                        }
                    }
                }
            }
        }
    }

    tracing::info!(conn_id, "クライアント接続を終了しました");
}

async fn fetch_welcome_info(
    state: &GatewayState,
) -> std::result::Result<(u64, Vec<HarnessKind>, Vec<ActiveRun>), StoreError> {
    let current_seq = state.store().current_journal_seq().await?;
    let capabilities = state.info_provider().capabilities().await;
    let active_runs = state.info_provider().active_runs().await;
    Ok((current_seq, capabilities, active_runs))
}

/// `conn.resync` を処理する。
///
/// 1. ジャーナルの期限切れ掃除（7 日分だけ残す）
/// 2. 抜けていたイベントを元の `type`・`seq` のまま送る
/// 3. 完了の応答を返す
/// 4. 実行中の `chat.chunk` / `shell.chunk` の続きをまとめて送る
///
/// の順で行う。`delivered_seqs` と `delivered_chunk_index` はこの接続ですでに送った
/// ★ イベントと chunk の記録で、再送ではライブで送った seq だけを除き、
/// 処理のあとにライブ送信との重複を捨てるために更新する。
async fn handle_resync(
    state: &GatewayState,
    request: &Envelope,
    ws_tx: &mut SplitSink<WebSocket, Message>,
    send_timeout: Duration,
    supersede_rx: &mut oneshot::Receiver<()>,
    delivered_seqs: &mut DeliveredSeqs,
    delivered_chunk_index: &mut HashMap<String, u64>,
) -> SendOutcome {
    let ref_id = request.id.clone();

    // ジャーナルに残すのは 7 日分。掃除に失敗しても再同期自体は続ける
    if let Err(err) = state.store().prune_journal(now_epoch_ms()).await {
        tracing::warn!(error = %err, "ジャーナルの期限切れ掃除に失敗しました");
    }

    let Ok(resync) = serde_json::from_value::<ConnResync>(request.data.clone()) else {
        tracing::debug!("conn.resync の data が不正なため INVALID_PARAM を返します");
        let response = state.make_resync_response(
            ref_id,
            Some(ErrorBody {
                code: ErrorCode::InvalidParam,
                message: MSG_INVALID_RESYNC.to_string(),
                details: None,
            }),
        );
        return send_envelope_interruptible(ws_tx, &response, send_timeout, supersede_rx).await;
    };

    let events = match state.store().resync_journal(resync.last_seq).await {
        Ok(JournalResync::Events(events)) => events,
        Ok(JournalResync::SeqTooOld {
            current_seq,
            oldest_available_seq,
        }) => {
            tracing::info!(
                current_seq,
                oldest_available_seq = ?oldest_available_seq,
                last_seq = resync.last_seq,
                "再同期の起点が古いため SEQ_TOO_OLD を返します"
            );
            let response = state.make_resync_response(
                ref_id,
                Some(ErrorBody {
                    code: ErrorCode::SeqTooOld,
                    message: MSG_SEQ_TOO_OLD.to_string(),
                    details: None,
                }),
            );
            return send_envelope_interruptible(ws_tx, &response, send_timeout, supersede_rx).await;
        }
        Err(err) => {
            tracing::error!(error = %err, "ジャーナルの再同期の読み出しに失敗しました");
            let response = state.make_resync_response(
                ref_id,
                Some(ErrorBody {
                    code: ErrorCode::Internal,
                    message: MSG_INTERNAL_ERROR.to_string(),
                    details: None,
                }),
            );
            return send_envelope_interruptible(ws_tx, &response, send_timeout, supersede_rx).await;
        }
    };

    // 1) 抜けていたイベントを元の type・seq のまま送る
    let mut finished_runs = Vec::new();
    for entry in &events {
        if delivered_seqs.live.contains(&entry.seq) {
            // ライブで送ったものと重複するので再送しない
            continue;
        }
        let envelope = state.make_replayed_event(entry);
        match send_envelope_interruptible(ws_tx, &envelope, send_timeout, supersede_rx).await {
            SendOutcome::Sent => {}
            other => return other,
        }
        if let Some(run_id) = run_end_id(&envelope) {
            finished_runs.push(run_id);
        }
    }
    // 送信キューに残っているライブ送信のうち、再送した範囲のものは捨てさせる
    if let Some(last) = events.last() {
        delivered_seqs.finish_replay(last.seq);
    }

    // 2) 完了の応答
    let done = state.make_resync_response(ref_id, None);
    match send_envelope_interruptible(ws_tx, &done, send_timeout, supersede_rx).await {
        SendOutcome::Sent => {}
        other => return other,
    }

    // 3) 終わった実行の chunk はもう続きを送らないので貯めを捨てる
    for run_id in &finished_runs {
        state.remove_run_buffer(run_id);
        delivered_chunk_index.remove(run_id);
    }

    // 4) 実行中の chunk の続きをまとめて送る
    for (run_id, entries) in state.snapshot_chunk_buffers() {
        if finished_runs.contains(&run_id) {
            continue;
        }
        let Some(last) = entries.last() else {
            continue;
        };
        for entry in &entries {
            let envelope = chunk_with_index(Arc::clone(&entry.envelope), entry.index);
            match send_envelope_interruptible(ws_tx, &envelope, send_timeout, supersede_rx).await {
                SendOutcome::Sent => {}
                other => return other,
            }
        }
        // 貯めを送り切ったので、以後のライブ送信で古い番号の重複を捨てる
        delivered_chunk_index.insert(run_id, last.index);
    }

    SendOutcome::Sent
}

/// 送信チャネルから取り出したメッセージを、この接続の重複抑止の状態と付き合わせて整える。
///
/// - ★ イベント（`seq` 付き）は、再同期で送り終えた範囲なら再送との重複なので捨てる
/// - `chat.done` / `shell.exit` を送るなら、その実行の chunk 貯めを捨てる
/// - chunk は、すでにこの接続へ送った通し番号以下なら再送との重複なので捨てる
fn classify_outbound(
    conn_id: u64,
    message: OutboundMessage,
    delivered_seqs: &mut DeliveredSeqs,
    delivered_chunk_index: &mut HashMap<String, u64>,
    state: &GatewayState,
) -> Option<Envelope> {
    match message {
        OutboundMessage::Envelope(envelope) => {
            if let Some(seq) = envelope.seq
                && seq <= delivered_seqs.replay_mark
            {
                tracing::debug!(
                    conn_id,
                    seq,
                    kind = %envelope.kind,
                    "再送済みの ★ イベントと重複するため破棄しました"
                );
                return None;
            }
            if let Some(seq) = envelope.seq {
                delivered_seqs.record_live(seq);
            }
            if let Some(run_id) = run_end_id(&envelope) {
                state.remove_run_buffer(&run_id);
                delivered_chunk_index.remove(&run_id);
            }
            Some(envelope)
        }
        OutboundMessage::Chunk(delivery) => {
            if let Some(&mark) = delivered_chunk_index.get(&delivery.run_id)
                && delivery.index <= mark
            {
                tracing::debug!(
                    conn_id,
                    run = %delivery.run_id,
                    index = delivery.index,
                    "再送済みの chunk と重複するため破棄しました"
                );
                return None;
            }
            delivered_chunk_index.insert(delivery.run_id, delivery.index);
            Some(chunk_with_index(delivery.envelope, delivery.index))
        }
    }
}

/// JavaScript で正確に表せる番号だけを付ける。範囲外では旧形式として扱う。
fn chunk_with_index(envelope: Arc<Envelope>, index: u64) -> Envelope {
    let mut envelope = Arc::unwrap_or_clone(envelope);
    if let Some(data) = envelope.data.as_object_mut() {
        data.remove("chunkIndex");
        if index <= 9_007_199_254_740_991 {
            data.insert("chunkIndex".to_string(), index.into());
        }
    }
    envelope
}

/// `chat.done` / `shell.exit` の data から `runId` を取り出す（ほかの kind は `None`）。
fn run_end_id(envelope: &Envelope) -> Option<String> {
    if envelope.kind != "chat.done" && envelope.kind != "shell.exit" {
        return None;
    }
    envelope
        .data
        .get("runId")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
    }
}

/// 接続直後に `conn.hello` を待ち、プロトコル版とトークンを検証する。
///
/// 認証に成功した時点で await を挟まずに世代番号を確定して登録し、
/// タイムアウト・不正・認証失敗の場合は必要に応じて `conn.deny` を送って閉じ、`None` を返す。
async fn wait_for_hello(
    ws_rx: &mut futures_util::stream::SplitStream<WebSocket>,
    ws_tx: &mut SplitSink<WebSocket, Message>,
    state: &GatewayState,
) -> Option<AuthenticatedConnection> {
    let deadline = Instant::now() + state.config().hello_timeout;
    let send_timeout = state.config().send_timeout;

    loop {
        let next = match tokio::time::timeout_at(deadline, ws_rx.next()).await {
            Ok(item) => item,
            Err(_) => {
                tracing::debug!("conn.hello の受信がタイムアウトしたため切断します");
                close_socket(ws_tx, send_timeout).await;
                return None;
            }
        };

        let msg = match next {
            Some(Ok(msg)) => msg,
            Some(Err(_)) | None => return None,
        };

        match msg {
            Message::Close(_) => return None,
            Message::Ping(_) => {
                let remaining = deadline
                    .saturating_duration_since(Instant::now())
                    .min(send_timeout);
                if flush_with_timeout(ws_tx, remaining).await.is_err() {
                    return None;
                }
            }
            Message::Pong(_) | Message::Binary(_) => {}
            Message::Text(text) => {
                let Ok(env) = serde_json::from_str::<Envelope>(text.as_str()) else {
                    tracing::debug!("conn.hello 待機中に不正な JSON を受信したため破棄しました");
                    continue;
                };
                if env.kind != "conn.hello" {
                    tracing::debug!(
                        kind = %env.kind,
                        "conn.hello より前のメッセージを破棄しました"
                    );
                    continue;
                }

                if env.v != PROTOCOL_VERSION {
                    tracing::warn!(
                        client_version = env.v,
                        expected_version = PROTOCOL_VERSION,
                        "プロトコル版が一致しないため接続を拒否しました"
                    );
                    let deny = state.make_deny(
                        Some(env.id),
                        ErrorCode::ProtocolVersionMismatch,
                        MSG_PROTOCOL_VERSION_MISMATCH,
                    );
                    send_envelope_and_close(ws_tx, &deny, send_timeout).await;
                    return None;
                }

                let Ok(hello) = serde_json::from_value::<ConnHello>(env.data) else {
                    tracing::warn!("conn.hello の data が不正なため接続を拒否しました");
                    let deny =
                        state.make_deny(Some(env.id), ErrorCode::InvalidParam, MSG_INVALID_HELLO);
                    send_envelope_and_close(ws_tx, &deny, send_timeout).await;
                    return None;
                };

                if !state.verify_token(&hello.token) {
                    tracing::warn!(
                        client_version = %hello.client_version,
                        client_os = ?hello.client_os,
                        "ペアリングトークンが一致しないため接続を拒否しました"
                    );
                    let deny =
                        state.make_deny(Some(env.id), ErrorCode::AuthFailed, MSG_AUTH_FAILED);
                    send_envelope_and_close(ws_tx, &deny, send_timeout).await;
                    return None;
                }

                // 認証成功時点で await を挟まずに世代番号を確定して登録する
                let (conn_id, outbound_rx, supersede_rx) = state.register_connection();
                let active_guard = ActiveConnectionGuard {
                    state: state.clone(),
                    conn_id,
                };
                return Some(AuthenticatedConnection {
                    hello_id: env.id,
                    hello,
                    conn_id,
                    outbound_rx,
                    supersede_rx,
                    _active_guard: active_guard,
                });
            }
        }
    }
}

async fn handle_superseded(
    conn_id: u64,
    state: &GatewayState,
    ws_tx: &mut SplitSink<WebSocket, Message>,
    send_timeout: Duration,
) {
    if state.was_stalled(conn_id) {
        tracing::warn!(conn_id, "送信キューが詰まったため接続を切断します");
        close_socket(ws_tx, send_timeout).await;
        return;
    }
    tracing::info!(conn_id, "別の端末が接続したため既存の接続を切断します");
    let deny = state.make_deny(None, ErrorCode::Superseded, MSG_SUPERSEDED);
    send_envelope_and_close(ws_tx, &deny, send_timeout).await;
}

async fn send_message_with_timeout(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    msg: Message,
    send_timeout: Duration,
) -> Result<(), ()> {
    match tokio::time::timeout(send_timeout, ws_tx.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

async fn send_envelope_with_timeout(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    envelope: &Envelope,
    send_timeout: Duration,
) -> Result<(), ()> {
    let json = serde_json::to_string(envelope).map_err(|err| {
        tracing::error!(error = %err, kind = %envelope.kind, "エンベロープの JSON 化に失敗しました");
    })?;
    send_message_with_timeout(ws_tx, Message::Text(json.into()), send_timeout).await
}

async fn flush_with_timeout(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    send_timeout: Duration,
) -> Result<(), ()> {
    match tokio::time::timeout(send_timeout, ws_tx.flush()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

async fn send_message_interruptible(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    msg: Message,
    send_timeout: Duration,
    supersede_rx: &mut oneshot::Receiver<()>,
) -> SendOutcome {
    tokio::select! {
        biased;
        _ = &mut *supersede_rx => SendOutcome::Superseded,
        res = send_message_with_timeout(ws_tx, msg, send_timeout) => {
            if res.is_ok() {
                SendOutcome::Sent
            } else {
                SendOutcome::Failed
            }
        }
    }
}

async fn send_envelope_interruptible(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    envelope: &Envelope,
    send_timeout: Duration,
    supersede_rx: &mut oneshot::Receiver<()>,
) -> SendOutcome {
    let Ok(json) = serde_json::to_string(envelope) else {
        tracing::error!(kind = %envelope.kind, "エンベロープの JSON 化に失敗しました");
        return SendOutcome::Failed;
    };
    send_message_interruptible(
        ws_tx,
        Message::Text(json.into()),
        send_timeout,
        supersede_rx,
    )
    .await
}

async fn flush_interruptible(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    send_timeout: Duration,
    supersede_rx: &mut oneshot::Receiver<()>,
) -> SendOutcome {
    tokio::select! {
        biased;
        _ = &mut *supersede_rx => SendOutcome::Superseded,
        res = flush_with_timeout(ws_tx, send_timeout) => {
            if res.is_ok() {
                SendOutcome::Sent
            } else {
                SendOutcome::Failed
            }
        }
    }
}

async fn send_envelope_and_close(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    envelope: &Envelope,
    send_timeout: Duration,
) {
    if send_envelope_with_timeout(ws_tx, envelope, send_timeout)
        .await
        .is_ok()
    {
        close_socket(ws_tx, send_timeout).await;
    }
}

async fn close_socket(ws_tx: &mut SplitSink<WebSocket, Message>, send_timeout: Duration) {
    if send_message_with_timeout(ws_tx, Message::Close(None), send_timeout)
        .await
        .is_ok()
    {
        let _ = tokio::time::timeout(send_timeout, ws_tx.close()).await;
    }
}

#[cfg(test)]
mod chunk_index_tests {
    use super::*;

    #[tokio::test]
    async fn wire_live_and_resync_keep_same_chunk_indexes() {
        use crate::gateway::{
            DefaultHostInfo, config::GatewayConfig, token::load_or_create_token, web::TestAssets,
        };
        use crate::store::handle::StoreHandle;
        use tokio_tungstenite::tungstenite::Message as ClientMessage;

        let dir = tempfile::tempdir().unwrap();
        let store = StoreHandle::open(&dir.path().join("db.redb"))
            .await
            .unwrap();
        let token = load_or_create_token(dir.path()).unwrap();
        let (state, _inbound) = GatewayState::new(
            store,
            token.clone(),
            GatewayConfig::default(),
            Arc::new(DefaultHostInfo),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/remoru", listener.local_addr().unwrap());
        let router = crate::gateway::router(state.clone(), Arc::new(TestAssets));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let connect = || async {
            let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
            let hello = Envelope {
                v: PROTOCOL_VERSION,
                id: "hello".into(),
                kind: "conn.hello".into(),
                r#ref: None,
                seq: None,
                data: serde_json::json!({"token":token.as_str(), "clientVersion":"test", "clientOs":"linux", "userAgent":null}),
                error: None,
            };
            ws.send(ClientMessage::Text(
                serde_json::to_string(&hello).unwrap().into(),
            ))
            .await
            .unwrap();
            ws
        };
        async fn receive(
            ws: &mut tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
        ) -> Envelope {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(Ok(ClientMessage::Text(text))) = ws.next().await {
                        break serde_json::from_str(&text).unwrap();
                    }
                }
            })
            .await
            .unwrap()
        }
        let mut ws = connect().await;
        assert_eq!(receive(&mut ws).await.kind, "conn.welcome");
        assert_eq!(receive(&mut ws).await.kind, "host.status");
        let chunk = |kind: &str, run: &str| Envelope {
            v: PROTOCOL_VERSION,
            id: "chunk".into(),
            kind: kind.into(),
            r#ref: None,
            seq: None,
            data: serde_json::json!({"runId":run}),
            error: None,
        };
        for (kind, run, index) in [
            ("chat.chunk", "a", 0),
            ("chat.chunk", "a", 1),
            ("shell.chunk", "b", 0),
        ] {
            assert!(state.send_chunk(run, chunk(kind, run)).await);
            let live = receive(&mut ws).await;
            assert_eq!(live.data["chunkIndex"], index);
        }
        drop(ws);
        let mut ws = connect().await;
        assert_eq!(receive(&mut ws).await.kind, "conn.welcome");
        assert_eq!(receive(&mut ws).await.kind, "host.status");
        let resync = Envelope {
            v: PROTOCOL_VERSION,
            id: "resync".into(),
            kind: "conn.resync".into(),
            r#ref: None,
            seq: None,
            data: serde_json::json!({"lastSeq":0}),
            error: None,
        };
        ws.send(ClientMessage::Text(
            serde_json::to_string(&resync).unwrap().into(),
        ))
        .await
        .unwrap();
        assert_eq!(receive(&mut ws).await.kind, "conn.resync");
        for (run, index) in [("a", 0), ("a", 1), ("b", 0)] {
            let replay = receive(&mut ws).await;
            assert_eq!(replay.data["runId"], run);
            assert_eq!(replay.data["chunkIndex"], index);
        }
        assert!(state.send_chunk("a", chunk("chat.chunk", "a")).await);
        assert_eq!(receive(&mut ws).await.data["chunkIndex"], 2);
        server.abort();
    }

    #[test]
    fn live_and_replay_share_safe_index_without_mutating_buffer() {
        for kind in ["chat.chunk", "shell.chunk"] {
            let original = Arc::new(Envelope {
                v: PROTOCOL_VERSION,
                id: "h-1".into(),
                kind: kind.into(),
                r#ref: None,
                seq: None,
                data: serde_json::json!({"runId": "r", "chunkIndex": 999}),
                error: None,
            });
            for index in [0, 1, 9_007_199_254_740_991] {
                let live = chunk_with_index(Arc::clone(&original), index);
                let replay = chunk_with_index(Arc::clone(&original), index);
                assert_eq!(live.data["chunkIndex"], index);
                assert_eq!(live.data, replay.data);
            }
            assert!(
                chunk_with_index(Arc::clone(&original), 9_007_199_254_740_992)
                    .data
                    .get("chunkIndex")
                    .is_none()
            );
            assert_eq!(original.data["chunkIndex"], 999);
        }
    }
}
