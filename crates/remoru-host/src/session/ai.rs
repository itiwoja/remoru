//! `ai.*` メッセージのディスパッチャハンドラ（`ai.models` / `ai.signin.begin` / `ai.signin.token` / `ai.signin.status`）。
//!
//! 仕様は docs/design/05_api.md「AI・チャット・シェル」、
//! docs/design/01_requirements.md「AI サインイン」。

#[cfg(test)]
#[path = "ai/tests.rs"]
mod tests;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use remoru_protocol::chat::{
    AiModels, AiModelsResponse, AiSigninBegin, AiSigninStatusResponse, AiSigninToken, HarnessStatus,
};
use remoru_protocol::{Envelope, ErrorBody, ErrorCode, HarnessKind};
use tokio::sync::watch;

use crate::harness::registry::HarnessRegistry;
use crate::harness::{
    AbortHandle, AbortSignal, HarnessError, SigninBeginOutcome, SigninCodeSubmitter,
    SigninWaitOutcome, abort_channel, looks_like_oauth_code_input, validate_provider_id,
    validate_token,
};

use super::{DispatchContext, MessageHandler};

/// トークン保存前や世代交代時に、中断した認証処理の停止完了を待つ上限時間。
/// `ManagedChild::terminate()` の SIGTERM 猶予（5 秒）と OpenCode の OAuth 取消
/// （既定のリクエストタイムアウト 15 秒）の両方を収める。
const SIGNIN_CANCEL_WAIT_TIMEOUT: Duration = Duration::from_secs(20);

/// 手動認証コード（`code#state` 等）を PTY へ渡したあと、CLI がトークン交換・保存を終えるまで待つ上限時間。
const SIGNIN_CODE_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(60);

/// 進行中（開始中を含む）ブラウザログイン 1 件の追跡情報。
struct ActiveSignin {
    generation: u64,
    harness: HarnessKind,
    provider: Option<String>,
    abort: AbortHandle,
    superseded: bool,
    code_input: Option<SigninCodeSubmitter>,
    code_claimed: bool,
    outcome_tx: watch::Sender<Option<SigninWaitOutcome>>,
    outcome_rx: watch::Receiver<Option<SigninWaitOutcome>>,
    finished_rx: watch::Receiver<bool>,
}

/// `ai.signin.token` が手動認証コード入力待ちの進行中サインインを引き取ったハンドル。
struct ClaimedCodeSignin {
    submitter: SigninCodeSubmitter,
    abort: AbortHandle,
    outcome_rx: watch::Receiver<Option<SigninWaitOutcome>>,
    finished_rx: watch::Receiver<bool>,
}

/// 進行中サインインの共有レジストリ。最後の所有者（`AiHandler`）が drop されたときに全件を中断する。
#[derive(Default)]
struct ActiveSigninRegistry {
    entries: Mutex<Vec<ActiveSignin>>,
    next_generation: AtomicU64,
}

/// 1 件のサインイン試行の生存期間を表すリース。
///
/// 開始処理およびバックグラウンド監視（子プロセス停止・OAuth 取消を含む）が完全に終わって
/// drop されたタイミングでレジストリから除去し、停止待ちの呼び出し元へ完了を通知する。
struct ActiveSigninLease {
    generation: u64,
    abort: AbortHandle,
    finished_tx: watch::Sender<bool>,
    registry: Weak<ActiveSigninRegistry>,
}

impl ActiveSigninLease {
    fn is_current(&self) -> bool {
        self.registry
            .upgrade()
            .is_some_and(|reg| reg.is_current(self.generation))
    }

    fn attach_code_input(&self, code_input: SigninCodeSubmitter) -> bool {
        self.registry
            .upgrade()
            .is_some_and(|reg| reg.attach_code_input(self.generation, code_input))
    }

    fn finish_with_outcome(&self, outcome: SigninWaitOutcome) -> (bool, bool) {
        self.registry.upgrade().map_or((false, false), |reg| {
            reg.finish_with_outcome(self.generation, outcome)
        })
    }

    fn abort(&self) {
        self.abort.abort();
    }
}

impl Drop for ActiveSigninLease {
    fn drop(&mut self) {
        if let Some(reg) = self.registry.upgrade() {
            reg.remove_by_generation(self.generation);
        }
        let _ = self.finished_tx.send(true);
    }
}

impl ActiveSigninRegistry {
    /// 開始前に新しい世代を確保してレジストリへ登録し、同一対象で先行する開始中・待機中の試行を中断する。
    fn begin(
        self: &Arc<Self>,
        harness: HarnessKind,
        provider: Option<String>,
    ) -> (ActiveSigninLease, AbortSignal) {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let (abort, signal) = abort_channel();
        let (outcome_tx, outcome_rx) = watch::channel(None);
        let (finished_tx, finished_rx) = watch::channel(false);

        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for entry in guard.iter_mut() {
            if targets_overlap(entry.harness, &entry.provider, harness, &provider) {
                entry.superseded = true;
                entry.abort.abort();
            }
        }
        guard.push(ActiveSignin {
            generation,
            harness,
            provider,
            abort: abort.clone(),
            superseded: false,
            code_input: None,
            code_claimed: false,
            outcome_tx,
            outcome_rx,
            finished_rx,
        });

        let lease = ActiveSigninLease {
            generation,
            abort,
            finished_tx,
            registry: Arc::downgrade(self),
        };
        (lease, signal)
    }

    fn is_current(&self, generation: u64) -> bool {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .iter()
            .any(|e| e.generation == generation && !e.superseded)
    }

    fn attach_code_input(&self, generation: u64, code_input: SigninCodeSubmitter) -> bool {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = guard
            .iter_mut()
            .find(|e| e.generation == generation && !e.superseded)
        {
            entry.code_input = Some(code_input);
            true
        } else {
            false
        }
    }

    fn finish_with_outcome(&self, generation: u64, outcome: SigninWaitOutcome) -> (bool, bool) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = guard.iter_mut().find(|e| e.generation == generation) {
            let _ = entry.outcome_tx.send(Some(outcome));
            (!entry.superseded, entry.code_claimed)
        } else {
            (false, false)
        }
    }

    fn claim_code_input(
        &self,
        harness: HarnessKind,
        provider: &Option<String>,
    ) -> Option<ClaimedCodeSignin> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.iter_mut().find(|e| {
            targets_overlap(e.harness, &e.provider, harness, provider)
                && !e.superseded
                && !e.code_claimed
                && e.code_input.is_some()
        })?;
        let submitter = entry.code_input.take()?;
        entry.code_claimed = true;
        Some(ClaimedCodeSignin {
            submitter,
            abort: entry.abort.clone(),
            outcome_rx: entry.outcome_rx.clone(),
            finished_rx: entry.finished_rx.clone(),
        })
    }

    fn cancel_and_collect_waiters(
        &self,
        harness: HarnessKind,
        provider: &Option<String>,
    ) -> Vec<watch::Receiver<bool>> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut waiters = Vec::new();
        for entry in guard.iter_mut() {
            if targets_overlap(entry.harness, &entry.provider, harness, provider) {
                entry.superseded = true;
                entry.abort.abort();
                waiters.push(entry.finished_rx.clone());
            }
        }
        waiters
    }

    /// 対象の進行中（開始中・すでに世代交代済みの後処理中を含む）サインインをすべて中断し、
    /// 終了完了まで待つ。停止を確認できなかったら `false` を返し、呼び出し元は保存を諦める。
    async fn cancel_and_wait(
        &self,
        harness: HarnessKind,
        provider: &Option<String>,
        timeout: Duration,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let waiters = self.cancel_and_collect_waiters(harness, provider);
            if waiters.is_empty() {
                return true;
            }
            let wait_all =
                futures_util::future::join_all(waiters.into_iter().map(|mut rx| async move {
                    while !*rx.borrow_and_update() {
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                }));
            if tokio::time::timeout_at(deadline, wait_all).await.is_err() {
                tracing::warn!(
                    harness = ?harness,
                    "進行中サインインの停止完了待ちがタイムアウトしました"
                );
                return false;
            }
        }
    }

    fn remove_by_generation(&self, generation: u64) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pos) = guard.iter().position(|e| e.generation == generation) {
            guard.swap_remove(pos);
        }
    }
}

impl Drop for ActiveSigninRegistry {
    fn drop(&mut self) {
        let entries = std::mem::take(
            self.entries
                .get_mut()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for entry in entries {
            entry.abort.abort();
        }
    }
}

fn targets_overlap(
    harness_a: HarnessKind,
    provider_a: &Option<String>,
    harness_b: HarnessKind,
    provider_b: &Option<String>,
) -> bool {
    if harness_a != harness_b {
        return false;
    }
    match harness_a {
        // Claude Code はプロバイダ区別なし（常に同一対象）
        HarnessKind::ClaudeCode => true,
        // Pi はプロバイダ単位で管理する（provider 未指定は不正要求のため既存を止めない）
        HarnessKind::Pi => provider_a.is_some() && provider_a == provider_b,
        // OpenCode は片方が省略されていれば全体対象、両方指定なら一致時のみ
        HarnessKind::Opencode => {
            provider_a.is_none() || provider_b.is_none() || provider_a == provider_b
        }
    }
}

/// `ai.models` / `ai.signin.*` を扱うハンドラ。
///
/// CLI 実行や HTTP 通信で長く待ちうる処理はすべてタスクへ切り離し、
/// ディスパッチャの受信ループや `chat.send` の直列キューを止めない。
#[derive(Clone)]
pub struct AiHandler {
    registry: HarnessRegistry,
    active_signins: Arc<ActiveSigninRegistry>,
    code_exchange_timeout: Duration,
}

impl AiHandler {
    pub fn new(registry: HarnessRegistry) -> Self {
        Self {
            registry,
            active_signins: Arc::new(ActiveSigninRegistry::default()),
            code_exchange_timeout: SIGNIN_CODE_EXCHANGE_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_code_exchange_timeout(mut self, timeout: Duration) -> Self {
        self.code_exchange_timeout = timeout;
        self
    }

    async fn handle_models(&self, ctx: &DispatchContext, req: Envelope) {
        let payload: AiModels = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    format!("ai.models のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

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

        match harness.models().await {
            Ok(models) => {
                let data = serde_json::to_value(AiModelsResponse { models })
                    .unwrap_or(serde_json::Value::Null);
                ctx.reply_ok(&req, data).await;
            }
            Err(err) => {
                ctx.reply_error(&req, err.error_code(), err.to_string(), None)
                    .await;
            }
        }
    }

    async fn handle_signin_begin(&self, ctx: &DispatchContext, req: Envelope) {
        let payload: AiSigninBegin = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(_) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    "ai.signin.begin のパラメータが不正です",
                    None,
                )
                .await;
                return;
            }
        };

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

        let provider_key = normalize_provider(payload.provider.as_deref());
        // 開始前に対象ごとの世代を確保し、開始中の処理もレジストリの管理対象にする
        let (lease, abort_signal) = self.active_signins.begin(payload.harness, provider_key);

        match harness
            .signin_begin(payload.provider.as_deref(), abort_signal)
            .await
        {
            Err(err) => {
                let was_current = lease.is_current();
                drop(lease);
                if !was_current {
                    ctx.reply_error(
                        &req,
                        ErrorCode::HarnessUnavailable,
                        "別のサインイン処理により中断されました",
                        None,
                    )
                    .await;
                } else {
                    ctx.reply_error(
                        &req,
                        err.error_code(),
                        safe_signin_error_message(&err),
                        None,
                    )
                    .await;
                }
            }
            Ok(SigninBeginOutcome::Cancelled) => {
                drop(lease);
                ctx.reply_error(
                    &req,
                    ErrorCode::HarnessUnavailable,
                    "別のサインイン処理により中断されました",
                    None,
                )
                .await;
            }
            Ok(SigninBeginOutcome::AlreadySignedIn) => {
                let was_current = lease.is_current();
                drop(lease);
                let status = collect_all_statuses(&self.registry).await;
                let data = serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
                if was_current {
                    emit_signin_status_journal(ctx, data.clone()).await;
                }
                ctx.reply_ok(&req, data).await;
            }
            Ok(SigninBeginOutcome::Pending(pending)) => {
                let is_current = match pending.code_input {
                    Some(code_input) => lease.attach_code_input(code_input),
                    None => lease.is_current(),
                };
                if !is_current {
                    // 開始中に後続の要求・トークン登録へ世代が移ったため、古い世代の結果は中断・破棄する
                    lease.abort();
                    let _ =
                        tokio::time::timeout(SIGNIN_CANCEL_WAIT_TIMEOUT, pending.completion).await;
                    drop(lease);
                    ctx.reply_error(
                        &req,
                        ErrorCode::HarnessUnavailable,
                        "別のサインイン処理により中断されました",
                        None,
                    )
                    .await;
                    return;
                }

                let resp_data =
                    serde_json::to_value(&pending.response).unwrap_or(serde_json::Value::Null);
                ctx.reply_ok(&req, resp_data).await;

                // ブラウザでの認証完了・期限切れ・失敗をバックグラウンドで監視する。
                // 完了時のみ ai.signin.status（★ イベント）を記録・配信し、
                // 期限切れ・失敗時は非永続のエラーイベント 1 通だけを送る。
                let watcher_ctx = ctx.clone();
                let watcher_registry = self.registry.clone();
                let harness_kind = payload.harness;
                tokio::spawn(async move {
                    let final_outcome = pending
                        .completion
                        .await
                        .unwrap_or(SigninWaitOutcome::Cancelled);
                    let (was_current, was_claimed) =
                        lease.finish_with_outcome(final_outcome.clone());
                    drop(lease);
                    if !was_current || was_claimed {
                        return;
                    }
                    match final_outcome {
                        SigninWaitOutcome::Completed => {
                            let status = collect_all_statuses(&watcher_registry).await;
                            let data =
                                serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
                            emit_signin_status_journal(&watcher_ctx, data).await;
                        }
                        SigninWaitOutcome::Expired => {
                            tracing::warn!(
                                harness = ?harness_kind,
                                code = ?ErrorCode::InvalidParam,
                                "サインイン URL の有効期限が切れました"
                            );
                            let status = collect_all_statuses(&watcher_registry).await;
                            let data =
                                serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
                            watcher_ctx
                                .send_error_event(
                                    "ai.signin.status",
                                    data,
                                    ErrorBody {
                                        code: ErrorCode::InvalidParam,
                                        message: "サインイン URL の有効期限が切れました"
                                            .to_string(),
                                        details: None,
                                    },
                                )
                                .await;
                        }
                        SigninWaitOutcome::Failed(_) => {
                            // 外部の失敗本文はログ・エラー文へ転記せず固定文言＋分類のみ出す
                            tracing::warn!(
                                harness = ?harness_kind,
                                code = ?ErrorCode::HarnessUnavailable,
                                "サインイン処理が失敗しました"
                            );
                            let status = collect_all_statuses(&watcher_registry).await;
                            let data =
                                serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
                            watcher_ctx
                                .send_error_event(
                                    "ai.signin.status",
                                    data,
                                    ErrorBody {
                                        code: ErrorCode::HarnessUnavailable,
                                        message: "サインイン処理が失敗しました".to_string(),
                                        details: None,
                                    },
                                )
                                .await;
                        }
                        SigninWaitOutcome::Cancelled => {}
                    }
                });
            }
        }
    }

    async fn handle_signin_token(&self, ctx: &DispatchContext, req: Envelope) {
        let payload: AiSigninToken = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(_) => {
                // トークン文字列がエラー詳細へ漏れないよう固定文言のみ返す
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    "ai.signin.token のパラメータが不正です",
                    None,
                )
                .await;
                return;
            }
        };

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

        // 入力不正の段階で既存サインインを止めないよう、先に基本パラメータを検査する
        let trimmed_token = match validate_token(&payload.token) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    &req,
                    err.error_code(),
                    safe_signin_error_message(&err),
                    None,
                )
                .await;
                return;
            }
        };
        let provider_key = normalize_provider(payload.provider.as_deref());
        if let Some(prov) = provider_key.as_deref()
            && let Err(err) = validate_provider_id(prov)
        {
            ctx.reply_error(
                &req,
                err.error_code(),
                safe_signin_error_message(&err),
                None,
            )
            .await;
            return;
        }
        if payload.harness == HarnessKind::Pi && provider_key.is_none() {
            ctx.reply_error(
                &req,
                ErrorCode::InvalidParam,
                "サインインのパラメータが不正です",
                None,
            )
            .await;
            return;
        }

        // OAuth の手動認証コード（Anthropic の `code#state` やコールバック URL）が送られた場合は、
        // 進行中の PTY サインインへ渡して OAuth 完了をバックグラウンドタスクで待つ。
        // 応答は完了・失敗・タイムアウト時にそのタスクから返す（呼び出し元やディスパッチャを止めない）。
        if looks_like_oauth_code_input(trimmed_token) {
            if let Some(claimed) = self
                .active_signins
                .claim_code_input(payload.harness, &provider_key)
            {
                let handler = self.clone();
                let task_ctx = ctx.clone();
                let code = trimmed_token.to_string();
                tokio::spawn(async move {
                    handler
                        .complete_code_signin(&task_ctx, &req, &code, claimed)
                        .await;
                });
                return;
            }
            if payload.harness == HarnessKind::Pi {
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    "サインインのコード入力待ちが進行していないか、有効期限が切れました",
                    None,
                )
                .await;
                return;
            }
        }

        // 対象の進行中（開始中を含む）認証処理を停止し、終了完了を待ってからトークンを保存する。
        // 停止を確認できなければ CLI 側が後から認証情報を上書きしうるので、保存しない。
        if !self
            .active_signins
            .cancel_and_wait(payload.harness, &provider_key, SIGNIN_CANCEL_WAIT_TIMEOUT)
            .await
        {
            ctx.reply_error(
                &req,
                ErrorCode::HarnessUnavailable,
                "進行中のサインインを停止できなかったため、トークンを登録しませんでした",
                None,
            )
            .await;
            return;
        }

        if let Err(err) = harness
            .signin_token(payload.provider.as_deref(), &payload.token)
            .await
        {
            ctx.reply_error(
                &req,
                err.error_code(),
                safe_signin_error_message(&err),
                None,
            )
            .await;
            return;
        }

        let status = collect_all_statuses(&self.registry).await;
        let data = serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
        emit_signin_status_journal(ctx, data.clone()).await;
        ctx.reply_ok(&req, data).await;
    }

    async fn complete_code_signin(
        &self,
        ctx: &DispatchContext,
        req: &Envelope,
        code: &str,
        mut claimed: ClaimedCodeSignin,
    ) {
        let submit_res = claimed.submitter.submit(code).await;
        let wait_limit = if submit_res.is_ok() {
            self.code_exchange_timeout
        } else {
            // 書き込み直前に期限切れ等で終了していた場合の結果を取りこぼさない
            Duration::from_secs(1)
        };

        let waited = tokio::time::timeout(wait_limit, async {
            loop {
                if let Some(outcome) = claimed.outcome_rx.borrow_and_update().clone() {
                    return outcome;
                }
                if claimed.outcome_rx.changed().await.is_err() {
                    return SigninWaitOutcome::Cancelled;
                }
            }
        })
        .await;

        let outcome = match waited {
            Ok(outcome) => outcome,
            Err(_) => {
                claimed.abort.abort();
                let _ = tokio::time::timeout(SIGNIN_CANCEL_WAIT_TIMEOUT, async {
                    while !*claimed.finished_rx.borrow_and_update() {
                        if claimed.finished_rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
                ctx.reply_error(
                    req,
                    ErrorCode::HarnessUnavailable,
                    "認証コードの確認がタイムアウトしました",
                    None,
                )
                .await;
                return;
            }
        };

        // リース解放（子プロセス回収・資格情報保存の完了）を待ってから最新状態を取得する
        let _ = tokio::time::timeout(SIGNIN_CANCEL_WAIT_TIMEOUT, async {
            while !*claimed.finished_rx.borrow_and_update() {
                if claimed.finished_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;

        match outcome {
            SigninWaitOutcome::Completed => {
                let status = collect_all_statuses(&self.registry).await;
                let data = serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
                emit_signin_status_journal(ctx, data.clone()).await;
                ctx.reply_ok(req, data).await;
            }
            SigninWaitOutcome::Expired => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    "サインイン URL の有効期限が切れました",
                    None,
                )
                .await;
            }
            SigninWaitOutcome::Failed(_) => {
                ctx.reply_error(
                    req,
                    ErrorCode::HarnessUnavailable,
                    "サインイン処理が失敗しました",
                    None,
                )
                .await;
            }
            SigninWaitOutcome::Cancelled => {
                ctx.reply_error(
                    req,
                    ErrorCode::HarnessUnavailable,
                    "別のサインイン処理により中断されました",
                    None,
                )
                .await;
            }
        }
    }

    async fn handle_signin_status(&self, ctx: &DispatchContext, req: Envelope) {
        if !matches!(
            req.data,
            serde_json::Value::Null | serde_json::Value::Object(_)
        ) {
            ctx.reply_error(
                &req,
                ErrorCode::InvalidParam,
                "ai.signin.status のパラメータが不正です",
                None,
            )
            .await;
            return;
        }

        // 設計書 05_api.md: C→H の再取得要求では現在の状態を通常応答だけで返す（★ は配信しない）
        let status = collect_all_statuses(&self.registry).await;
        let data = serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
        ctx.reply_ok(&req, data).await;
    }
}

#[async_trait]
impl MessageHandler for AiHandler {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope) {
        let handler = self.clone();
        let ctx = ctx.clone();
        match envelope.kind.as_str() {
            "ai.models" => {
                tokio::spawn(async move {
                    handler.handle_models(&ctx, envelope).await;
                });
            }
            "ai.signin.begin" => {
                tokio::spawn(async move {
                    handler.handle_signin_begin(&ctx, envelope).await;
                });
            }
            "ai.signin.token" => {
                tokio::spawn(async move {
                    handler.handle_signin_token(&ctx, envelope).await;
                });
            }
            "ai.signin.status" => {
                tokio::spawn(async move {
                    handler.handle_signin_status(&ctx, envelope).await;
                });
            }
            other => {
                let msg = format!("未対応のメッセージ種別です: {other}");
                ctx.reply_error(&envelope, ErrorCode::InvalidParam, msg, None)
                    .await;
            }
        }
    }
}

/// 登録済み全ハーネスのサインイン状態を並列に取得し、安定した順序（Pi → OpenCode → Claude Code）で集約する。
///
/// 個別ハーネスの状態取得が失敗した場合でも一覧から落とさず、未サインインの 1 件を返す。
async fn collect_all_statuses(registry: &HarnessRegistry) -> AiSigninStatusResponse {
    let harnesses = registry.all();
    let futs = harnesses.into_iter().map(|harness| async move {
        let kind = harness.kind();
        (kind, harness.signin_status().await)
    });
    let results = futures_util::future::join_all(futs).await;
    let mut statuses = Vec::new();
    for (kind, res) in results {
        match res {
            Ok(list) if !list.is_empty() => statuses.extend(list),
            Ok(_) => {
                statuses.push(HarnessStatus {
                    harness: kind,
                    provider: None,
                    signed_in: false,
                });
            }
            Err(err) => {
                tracing::warn!(
                    harness = ?kind,
                    error_code = ?err.error_code(),
                    "ハーネスのサインイン状態取得に失敗したため未サインインとして扱います"
                );
                statuses.push(HarnessStatus {
                    harness: kind,
                    provider: None,
                    signed_in: false,
                });
            }
        }
    }
    AiSigninStatusResponse { statuses }
}

fn safe_signin_error_message(err: &HarnessError) -> &'static str {
    match err {
        HarnessError::CliNotFound { .. } => "ハーネスの CLI が見つかりません",
        HarnessError::NotSignedIn(_) => "ハーネスにサインインしていません",
        HarnessError::SpawnFailed(_) => "ハーネスの起動に失敗しました",
        HarnessError::Io(_) => "ハーネスとの入出力に失敗しました",
        HarnessError::Protocol(_) => "ハーネスからの応答を解釈できませんでした",
        HarnessError::CommandFailed(_) => "ハーネスの認証コマンドが失敗しました",
        HarnessError::InvalidParam(_) => "サインインのパラメータが不正です",
        HarnessError::SigninExpired(_) => "サインイン URL の有効期限が切れました",
    }
}

async fn emit_signin_status_journal(ctx: &DispatchContext, data: serde_json::Value) {
    if let Err(err) = ctx.journal_event("ai.signin.status", data).await {
        tracing::warn!(
            error = %err,
            "ai.signin.status のジャーナル記録に失敗しました"
        );
    }
}

fn normalize_provider(provider: Option<&str>) -> Option<String> {
    provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
