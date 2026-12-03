//! `chat.*` メッセージのディスパッチャハンドラ（`chat.send` / `chat.chunk` / `chat.done` / `chat.abort`）。
//!
//! 仕様は docs/design/05_api.md「AI・チャット・シェル」「再接続と再同期」、
//! docs/design/01_requirements.md「チャット（AI）」、docs/design/04_data.md「メッセージ」「パート」。

#[cfg(test)]
#[path = "chat/tests.rs"]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use remoru_protocol::chat::{
    ChatAbort, ChatChunk, ChatDone, ChatSend, ChatSendResponse, ChatStatus,
};
use remoru_protocol::conn::{ActiveRun, RunKind};
use remoru_protocol::hist::{HistKind, HistRole, HistStatus};
use remoru_protocol::{Envelope, ErrorCode, HarnessKind, PROTOCOL_VERSION, Part};
use tokio::sync::watch;

use crate::filesvc::RunWatchGuard;
use crate::harness::registry::HarnessRegistry;
use crate::harness::{AbortHandle, Harness, RunDone, RunEvent, RunRequest};
use crate::id::new_ulid;
use crate::store::error::StoreError;
use crate::store::model::NewMessage;

use super::{
    DispatchContext, MessageHandler, RunControl, SessionExclusiveGuard, SessionStartGuard,
};

/// 続けて届いた `Part::Text` を 1 パートへまとめてストア保存する間隔（docs/design/03_architecture.md・04_data.md）。
const TEXT_FLUSH_INTERVAL: Duration = Duration::from_millis(500);

/// 巻き戻し前に、対象セッションの実行中タスク（AI・シェル）が中断完了するのを待つ上限。
const REWIND_ABORT_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// 実行中のチャット 1 件の管理情報。
struct ActiveChatEntry {
    session_id: String,
    /// `harness.start()` の完了前は `None`。完了後にセットされる。
    abort: Option<AbortHandle>,
    /// `harness.start()` の完了前に中断要求が届いた場合のフラグ。
    abort_requested: bool,
    /// 実行タスクが終わる（`chat.done` を記録し終える）と送信側が drop され、`changed()` が Err を返す。
    done_rx: watch::Receiver<()>,
}

/// 実行開始または巻き戻し排他の間だけ保持するセッションゲートガード。
enum SessionGateGuard {
    Start(#[allow(dead_code)] SessionStartGuard),
    Exclusive(#[allow(dead_code)] SessionExclusiveGuard),
}

/// `chat.send` / `chat.abort` を扱うハンドラ。
#[derive(Clone)]
pub struct ChatHandler {
    registry: HarnessRegistry,
    active_runs: Arc<Mutex<HashMap<String, ActiveChatEntry>>>,
    rewind_abort_wait_timeout_ms: Arc<AtomicU64>,
}

impl ChatHandler {
    pub fn new(registry: HarnessRegistry) -> Self {
        Self {
            registry,
            active_runs: Arc::new(Mutex::new(HashMap::new())),
            rewind_abort_wait_timeout_ms: Arc::new(AtomicU64::new(
                REWIND_ABORT_WAIT_TIMEOUT.as_millis() as u64,
            )),
        }
    }

    fn rewind_abort_timeout(&self) -> Duration {
        Duration::from_millis(self.rewind_abort_wait_timeout_ms.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn set_rewind_abort_timeout(&self, timeout: Duration) {
        self.rewind_abort_wait_timeout_ms
            .store(timeout.as_millis() as u64, Ordering::Relaxed);
    }

    /// 現在動いているチャット実行の一覧（`conn.welcome.activeRuns` 向け）。
    pub fn active_runs(&self) -> Vec<ActiveRun> {
        let guard = self
            .active_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .iter()
            .map(|(run_id, entry)| ActiveRun {
                run_id: run_id.clone(),
                session_id: entry.session_id.clone(),
                kind: RunKind::Chat,
            })
            .collect()
    }

    /// `chat.send` を受け付け、履歴を作成して実行タスクを切り離す。
    async fn handle_send(&self, ctx: &DispatchContext, req: Envelope) {
        let payload: ChatSend = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    format!("chat.send のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        if payload.text.trim().is_empty() {
            ctx.reply_error(&req, ErrorCode::InvalidParam, "送信する本文が空です", None)
                .await;
            return;
        }

        if payload.model.trim().is_empty() {
            ctx.reply_error(
                &req,
                ErrorCode::InvalidParam,
                "使用するモデルが空です",
                None,
            )
            .await;
            return;
        }

        if payload.rewind_from_seq == Some(0) {
            ctx.reply_error(
                &req,
                ErrorCode::InvalidParam,
                "巻き戻し先の連番は 1 以上を指定してください",
                None,
            )
            .await;
            return;
        }

        let session = match ctx.store().find_session(payload.session_id.clone()).await {
            Ok(Some(entry)) => entry,
            Ok(None) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::NotFound,
                    "指定されたセッションが見つかりません",
                    None,
                )
                .await;
                return;
            }
            Err(err) => {
                ctx.reply_error(&req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        let worktree_path = PathBuf::from(&session.record.worktree_path);
        if !worktree_path.is_dir() {
            ctx.reply_error(
                &req,
                ErrorCode::NotFound,
                "ワークツリーのディレクトリが存在しません",
                None,
            )
            .await;
            return;
        }

        let Some(harness) = self.registry.get(payload.harness) else {
            ctx.reply_error(
                &req,
                ErrorCode::HarnessUnavailable,
                "指定されたハーネスは利用できません",
                None,
            )
            .await;
            return;
        };

        // 履歴を作る前にサインイン状態を確かめる（未サインイン・利用不可なら履歴を一切作らない）
        match harness.signin_status().await {
            Ok(statuses) => {
                if !statuses.iter().any(|s| s.signed_in) {
                    ctx.reply_error(
                        &req,
                        ErrorCode::HarnessNotSignedIn,
                        "指定されたハーネスにサインインしていません",
                        None,
                    )
                    .await;
                    return;
                }
            }
            Err(err) => {
                ctx.reply_error(&req, err.error_code(), err.to_string(), None)
                    .await;
                return;
            }
        }

        let user_new_msg = NewMessage {
            role: HistRole::User,
            kind: HistKind::Chat,
            content: payload.text.clone(),
            harness: Some(payload.harness),
            model: Some(payload.model.clone()),
            effort: payload.effort.clone(),
            status: HistStatus::Complete,
            exit_code: None,
            output_bytes: None,
            output_truncated: None,
            created_at: now_epoch_ms(),
        };
        let assistant_new_msg = NewMessage {
            role: HistRole::Assistant,
            kind: HistKind::Chat,
            content: String::new(),
            harness: Some(payload.harness),
            model: Some(payload.model.clone()),
            effort: payload.effort.clone(),
            status: HistStatus::Running,
            exit_code: None,
            output_bytes: None,
            output_truncated: None,
            created_at: now_epoch_ms(),
        };

        let (
            harness_session_id,
            harness_context_fresh,
            assistant_msg,
            rewind_generation,
            _gate_guard,
        ) = if let Some(rewind_seq) = payload.rewind_from_seq {
            // 巻き戻し対象のメッセージが本セッションの自分のチャット発言か先に検証する
            match ctx
                .store()
                .get_message(session.session_id.clone(), rewind_seq)
                .await
            {
                Ok(None) => {
                    ctx.reply_error(
                        &req,
                        ErrorCode::NotFound,
                        "巻き戻し対象のメッセージが見つかりません",
                        None,
                    )
                    .await;
                    return;
                }
                Ok(Some(target))
                    if target.role != HistRole::User || target.kind != HistKind::Chat =>
                {
                    ctx.reply_error(
                        &req,
                        ErrorCode::InvalidParam,
                        "自分のチャット発言以外は編集・再送信できません",
                        None,
                    )
                    .await;
                    return;
                }
                Ok(Some(_)) => {}
                Err(err) => {
                    ctx.reply_error(&req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                    return;
                }
            }

            let abort_timeout = self.rewind_abort_timeout();
            let deadline = tokio::time::Instant::now() + abort_timeout;

            // 巻き戻し対象セッションに排他ゲートを取り、開始処理中の実行が active_runs へ
            // 登録され終えるのを待つとともに、巻き戻し中の新規実行開始を遮断する。
            let Some(exclusive_guard) = ctx
                .enter_session_exclusive(&session.session_id, abort_timeout)
                .await
            else {
                ctx.reply_error(
                    &req,
                    ErrorCode::Internal,
                    "実行開始処理の完了待ちがタイムアウトしたため巻き戻せませんでした",
                    None,
                )
                .await;
                return;
            };

            // 実行中の AI・シェルを中断して終わりを確認する。
            // 終了を確認できなければ履歴を消さずに失敗を返す。
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if !ctx
                .abort_runs_and_wait(std::slice::from_ref(&session.session_id), remaining)
                .await
            {
                ctx.reply_error(
                    &req,
                    ErrorCode::Internal,
                    "実行中タスクの中断が期限内に終わらなかったため巻き戻せませんでした",
                    None,
                )
                .await;
                return;
            }

            match ctx
                .store()
                .rewind_and_append_chat_messages(
                    session.repo_id.clone(),
                    session.session_id.clone(),
                    rewind_seq,
                    user_new_msg,
                    assistant_new_msg,
                )
                .await
            {
                Ok((_user_msg, assistant_msg, rewind_generation)) => (
                    None,
                    true,
                    assistant_msg,
                    rewind_generation,
                    SessionGateGuard::Exclusive(exclusive_guard),
                ),
                Err(StoreError::NotFound(msg)) => {
                    ctx.reply_error(&req, ErrorCode::NotFound, msg, None).await;
                    return;
                }
                Err(StoreError::InvalidKey(msg)) => {
                    ctx.reply_error(&req, ErrorCode::InvalidParam, msg, None)
                        .await;
                    return;
                }
                Err(err) => {
                    ctx.reply_error(&req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                    return;
                }
            }
        } else {
            // 通常送信も開始ゲートを取り、巻き戻しと交錯しないようにする
            let Some(start_guard) = ctx.try_enter_session_start(&session.session_id) else {
                ctx.reply_error(
                    &req,
                    ErrorCode::Internal,
                    "このセッションは巻き戻し中のためチャットを送信できません",
                    None,
                )
                .await;
                return;
            };

            // ゲート取得後に最新のセッション状態（harness_sessions / rewind_generation）を読み直す
            let current_session = match ctx.store().find_session(session.session_id.clone()).await {
                Ok(Some(entry)) => entry,
                Ok(None) => {
                    ctx.reply_error(
                        &req,
                        ErrorCode::NotFound,
                        "指定されたセッションが見つかりません",
                        None,
                    )
                    .await;
                    return;
                }
                Err(err) => {
                    ctx.reply_error(&req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                    return;
                }
            };

            let harness_session_id = current_session
                .record
                .harness_session_id(payload.harness)
                .map(str::to_string);
            let harness_context_fresh = harness_session_id.is_none();
            let rewind_generation = current_session.record.rewind_generation;

            // user メッセージ → assistant メッセージの順に履歴へ追記する
            let user_msg = match ctx
                .store()
                .append_message(
                    session.repo_id.clone(),
                    session.session_id.clone(),
                    user_new_msg,
                )
                .await
            {
                Ok(rec) => rec,
                Err(err) => {
                    ctx.reply_error(&req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                    return;
                }
            };

            let assistant_msg = match ctx
                .store()
                .append_message(
                    session.repo_id.clone(),
                    session.session_id.clone(),
                    assistant_new_msg,
                )
                .await
            {
                Ok(rec) => rec,
                Err(err) => {
                    tracing::warn!(
                        session_id = %session.session_id,
                        user_seq = user_msg.seq,
                        error = %err,
                        "assistant メッセージの追記に失敗しました（先に追記した user メッセージは残ります）"
                    );
                    ctx.reply_error(&req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                    return;
                }
            };

            (
                harness_session_id,
                harness_context_fresh,
                assistant_msg,
                rewind_generation,
                SessionGateGuard::Start(start_guard),
            )
        };

        let run_req = RunRequest {
            cwd: worktree_path,
            model: payload.model,
            effort: payload.effort,
            text: payload.text,
            session_id: harness_session_id,
        };

        let run_id = new_ulid();
        let (done_tx, done_rx) = watch::channel(());
        {
            let mut guard = self
                .active_runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(
                run_id.clone(),
                ActiveChatEntry {
                    session_id: session.session_id.clone(),
                    abort: None,
                    abort_requested: false,
                    done_rx,
                },
            );
        }
        ctx.gateway().notify_status_changed();

        let resp = serde_json::to_value(ChatSendResponse {
            run_id: run_id.clone(),
            harness_context_fresh,
        })
        .unwrap_or(serde_json::Value::Null);
        ctx.reply_ok(&req, resp).await;

        let file_watch = ctx
            .begin_file_watch(&session.session_id, &run_req.cwd)
            .await;

        let task_ctx = ctx.clone();
        let active_runs = Arc::clone(&self.active_runs);
        let harness_kind = payload.harness;
        tokio::spawn(async move {
            // chat.done と file.changed の記録まで終えたら drop して待ち手に知らせる
            let _done = done_tx;
            run_chat_task(
                task_ctx,
                active_runs,
                harness,
                harness_kind,
                session.repo_id,
                session.session_id,
                run_id,
                assistant_msg.seq,
                rewind_generation,
                run_req,
                file_watch,
            )
            .await;
        });
    }

    /// `chat.abort` を処理し、実行中のチャットへ中断を要求する。
    ///
    /// 終わっている・知らない `runId` でも成功を返す（docs/design/05_api.md）。
    async fn handle_abort(&self, ctx: &DispatchContext, req: Envelope) {
        let payload: ChatAbort = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    format!("chat.abort のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        let handle = {
            let mut guard = self
                .active_runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get_mut(&payload.run_id).and_then(|entry| {
                entry.abort_requested = true;
                entry.abort.clone()
            })
        };
        if let Some(handle) = handle {
            handle.abort();
        }

        ctx.reply_empty(&req).await;
    }
}

#[async_trait]
impl RunControl for ChatHandler {
    async fn abort_and_wait(&self, session_ids: &[String], timeout: Duration) -> bool {
        let (handles, waits): (Vec<AbortHandle>, Vec<(String, watch::Receiver<()>)>) = {
            let mut guard = self
                .active_runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut handles = Vec::new();
            let mut waits = Vec::new();
            for (run_id, entry) in guard.iter_mut() {
                if session_ids.contains(&entry.session_id) {
                    entry.abort_requested = true;
                    if let Some(handle) = &entry.abort {
                        handles.push(handle.clone());
                    }
                    waits.push((run_id.clone(), entry.done_rx.clone()));
                }
            }
            (handles, waits)
        };
        for handle in handles {
            handle.abort();
        }
        if waits.is_empty() {
            return true;
        }
        let run_ids: Vec<String> = waits.iter().map(|(id, _)| id.clone()).collect();
        let all_done = futures_util::future::join_all(waits.into_iter().map(|(_, mut rx)| {
            async move {
                // 送信側（実行タスク）が drop されるまで待つ
                while rx.changed().await.is_ok() {}
            }
        }));
        if tokio::time::timeout(timeout, all_done).await.is_err() {
            tracing::warn!(
                run_ids = ?run_ids,
                timeout_ms = timeout.as_millis() as u64,
                "チャットの中断が期限内に終わりませんでした"
            );
            return false;
        }
        true
    }
}

#[async_trait]
impl MessageHandler for ChatHandler {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope) {
        match envelope.kind.as_str() {
            "chat.send" => self.handle_send(ctx, envelope).await,
            "chat.abort" => self.handle_abort(ctx, envelope).await,
            other => {
                ctx.reply_error(
                    &envelope,
                    ErrorCode::InvalidParam,
                    format!("未対応のメッセージ種別です: {other}"),
                    None,
                )
                .await;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_chat_task(
    ctx: DispatchContext,
    active_runs: Arc<Mutex<HashMap<String, ActiveChatEntry>>>,
    harness: Arc<dyn Harness>,
    harness_kind: HarnessKind,
    repo_id: String,
    session_id: String,
    run_id: String,
    assistant_seq: u64,
    rewind_generation: u64,
    req: RunRequest,
    file_watch: Option<RunWatchGuard>,
) {
    // chat.done を記録した後、関数を抜けるときに chunk の貯めを捨てる（途中で抜けても残さない）
    let _chunks = ctx.gateway().run_guard(&run_id);

    let mut pending_text = String::new();
    let mut flush_deadline: Option<tokio::time::Instant> = None;

    let run_done = match harness.start(req).await {
        Err(err) => RunDone {
            status: ChatStatus::Failed,
            error: Some(err.to_error_body()),
            usage: None,
        },
        Ok(run) => {
            let (mut events, abort_handle) = run.into_parts();
            let already_aborted = {
                let mut guard = active_runs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(entry) = guard.get_mut(&run_id) {
                    entry.abort = Some(abort_handle.clone());
                    entry.abort_requested
                } else {
                    false
                }
            };
            if already_aborted {
                abort_handle.abort();
            }

            let mut done: Option<RunDone> = None;
            loop {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(flush_deadline.unwrap_or_else(tokio::time::Instant::now)),
                        if flush_deadline.is_some() => {
                        flush_pending_text(
                            &ctx,
                            &session_id,
                            assistant_seq,
                            &mut pending_text,
                            &mut flush_deadline,
                        )
                        .await;
                    }
                    ev = events.recv() => {
                        match ev {
                            Some(RunEvent::Part(part)) => {
                                // まず chunk を送り、その後ストアへ保存する
                                send_chat_chunk(&ctx, &session_id, &run_id, part.clone()).await;
                                match part {
                                    Part::Text { text } => {
                                        if !text.is_empty() {
                                            pending_text.push_str(&text);
                                            if flush_deadline.is_none() {
                                                flush_deadline = Some(
                                                    tokio::time::Instant::now() + TEXT_FLUSH_INTERVAL,
                                                );
                                            }
                                        }
                                    }
                                    Part::Tool { ref tool_id, .. } => {
                                        flush_pending_text(
                                            &ctx,
                                            &session_id,
                                            assistant_seq,
                                            &mut pending_text,
                                            &mut flush_deadline,
                                        )
                                        .await;
                                        let tool_id = tool_id.clone();
                                        upsert_tool_part(
                                            &ctx,
                                            &session_id,
                                            assistant_seq,
                                            &tool_id,
                                            part,
                                        )
                                        .await;
                                    }
                                    Part::FileEdit { .. } => {
                                        flush_pending_text(
                                            &ctx,
                                            &session_id,
                                            assistant_seq,
                                            &mut pending_text,
                                            &mut flush_deadline,
                                        )
                                        .await;
                                        append_part_or_warn(&ctx, &session_id, assistant_seq, part)
                                            .await;
                                    }
                                }
                            }
                            Some(RunEvent::SessionId(harness_sid)) => {
                                match ctx
                                    .store()
                                    .set_harness_session_if_generation(
                                        repo_id.clone(),
                                        session_id.clone(),
                                        harness_kind,
                                        harness_sid,
                                        rewind_generation,
                                    )
                                    .await
                                {
                                    Ok(true) => {}
                                    Ok(false) => {
                                        tracing::debug!(
                                            session_id = %session_id,
                                            run_id = %run_id,
                                            harness = ?harness_kind,
                                            rewind_generation,
                                            "巻き戻し済み旧実行のハーネス会話 ID 保存を無視しました"
                                        );
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            harness = ?harness_kind,
                                            error = %err,
                                            "ハーネス会話 ID の保存に失敗しました"
                                        );
                                    }
                                }
                            }
                            Some(RunEvent::Done(d)) => {
                                done = Some(d);
                                break;
                            }
                            None => {
                                // Done が届かずにストリームが閉じた（異常終了・途中切断）
                                break;
                            }
                        }
                    }
                }
            }

            done.unwrap_or_else(|| {
                RunDone::failed(
                    ErrorCode::HarnessUnavailable,
                    "ハーネスからのイベントストリームが途中で終了しました",
                    None,
                )
            })
        }
    };

    // 1. 残っているテキストをすべてストアへ反映する
    flush_pending_text(
        &ctx,
        &session_id,
        assistant_seq,
        &mut pending_text,
        &mut flush_deadline,
    )
    .await;

    // 2. assistant メッセージのステータスを確定する
    let hist_status = chat_status_to_hist_status(run_done.status);
    if let Err(err) = ctx
        .store()
        .update_message_status(session_id.clone(), assistant_seq, hist_status, None)
        .await
    {
        tracing::warn!(
            session_id = %session_id,
            seq = assistant_seq,
            error = %err,
            "チャットメッセージの状態更新に失敗しました"
        );
    }

    // 3. chunk 貯めの切り捨て有無を取得する
    let truncated = ctx.gateway().run_chunks_truncated(&run_id);

    // 4. chat.done を ★ イベントとしてジャーナルに記録し配信する
    let done_payload = ChatDone {
        session_id: session_id.clone(),
        run_id: run_id.clone(),
        status: run_done.status,
        error: run_done.error,
        usage: run_done.usage,
        truncated,
    };
    let done_data = serde_json::to_value(&done_payload).unwrap_or(serde_json::Value::Null);
    if let Err(err) = ctx.journal_event("chat.done", done_data).await {
        tracing::warn!(
            session_id = %session_id,
            run_id = %run_id,
            error = %err,
            "chat.done のジャーナル記録に失敗しました"
        );
    }

    // 5. アクティブ一覧から外して状態変化を通知する
    {
        let mut guard = active_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&run_id);
    }
    ctx.gateway().notify_status_changed();

    // 6. ワークツリー内の変更をまとめて file.changed（★）として 1 回送る（抜けると _chunks → _done の順に drop）
    if let Some(watch) = file_watch {
        watch.finish_and_emit(&ctx).await;
    }
}

fn chat_status_to_hist_status(status: ChatStatus) -> HistStatus {
    match status {
        ChatStatus::Completed => HistStatus::Complete,
        ChatStatus::Aborted => HistStatus::Interrupted,
        ChatStatus::Failed => HistStatus::Failed,
    }
}

async fn send_chat_chunk(ctx: &DispatchContext, session_id: &str, run_id: &str, part: Part) {
    let payload = ChatChunk {
        session_id: session_id.to_string(),
        run_id: run_id.to_string(),
        part,
    };
    let env = Envelope {
        v: PROTOCOL_VERSION,
        id: ctx.gateway().next_id(),
        kind: "chat.chunk".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::to_value(payload).unwrap_or(serde_json::Value::Null),
        error: None,
    };
    let _ = ctx.gateway().send_chunk(run_id, env).await;
}

async fn flush_pending_text(
    ctx: &DispatchContext,
    session_id: &str,
    assistant_seq: u64,
    pending_text: &mut String,
    flush_deadline: &mut Option<tokio::time::Instant>,
) {
    *flush_deadline = None;
    if pending_text.is_empty() {
        return;
    }
    let text = std::mem::take(pending_text);
    append_part_or_warn(ctx, session_id, assistant_seq, Part::Text { text }).await;
}

async fn upsert_tool_part(
    ctx: &DispatchContext,
    session_id: &str,
    assistant_seq: u64,
    tool_id: &str,
    part: Part,
) {
    let existing_part_no = match ctx
        .store()
        .list_parts(session_id.to_string(), assistant_seq)
        .await
    {
        Ok(entries) => entries.into_iter().find_map(|entry| match entry.part {
            Part::Tool { tool_id: id, .. } if id == tool_id => Some(entry.part_no),
            _ => None,
        }),
        Err(err) => {
            tracing::warn!(
                session_id = %session_id,
                seq = assistant_seq,
                tool_id = %tool_id,
                error = %err,
                "既存パートの一覧取得に失敗しました"
            );
            return;
        }
    };

    match existing_part_no {
        Some(part_no) => {
            if let Err(err) = ctx
                .store()
                .put_part(session_id.to_string(), assistant_seq, part_no, part)
                .await
            {
                tracing::warn!(
                    session_id = %session_id,
                    seq = assistant_seq,
                    part_no,
                    tool_id = %tool_id,
                    error = %err,
                    "tool パートの上書き保存に失敗しました"
                );
            }
        }
        None => {
            append_part_or_warn(ctx, session_id, assistant_seq, part).await;
        }
    }
}

async fn append_part_or_warn(
    ctx: &DispatchContext,
    session_id: &str,
    assistant_seq: u64,
    part: Part,
) {
    if let Err(err) = ctx
        .store()
        .append_part(session_id.to_string(), assistant_seq, part)
        .await
    {
        tracing::warn!(
            session_id = %session_id,
            seq = assistant_seq,
            error = %err,
            "チャットパートの保存に失敗しました"
        );
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
