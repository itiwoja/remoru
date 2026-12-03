//! OpenCode サーバー（`opencode serve`）のハーネス実装。
//!
//! 仕様：
//! - `docs/design/03_architecture.md`「技術」の OpenCode・「障害時の動き」のハーネス
//! - `docs/design/01_requirements.md`「チャット（AI）」（権限確認への自動許可・会話 ID での継続）
//! - OpenCode v2 HTTP API（Basic 認証）と SSE（`GET /api/event`）
//!
//! SSE デコードとイベント変換・モデル一覧・サインイン状態・権限応答生成は
//! [`parser`] に、インテグレーション認証（OAuth / API キー）の解析は [`auth`] に切り出している。

pub mod auth;
#[allow(dead_code)]
pub mod parser;
mod server;

#[cfg(test)]
mod tests;

use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use remoru_protocol::{
    HarnessKind,
    chat::{AiModel, HarnessStatus},
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{
    AbortSignal, Harness, HarnessError, PendingSignin, Run, RunDone, RunEvent, RunRequest,
    SigninBeginOutcome, SigninWaitOutcome, abort_channel, validate_token,
};

use auth::{
    OAuthPollStatus, OAuthTarget, parse_integrations, parse_oauth_begin_response,
    parse_oauth_status_response, select_key_integration, select_oauth_target,
};
use parser::{MAX_SSE_EVENT_BYTES, MAX_SSE_LINE_BYTES};
#[cfg(test)]
pub use parser::{
    OpenCodeEventParser, PermissionPrompt, SseDecoder, build_model_ref,
    build_permission_reply_request, parse_models_response, parse_signin_status_response,
};
#[cfg(not(test))]
use parser::{
    OpenCodeEventParser, PermissionPrompt, SseDecoder, build_model_ref,
    build_permission_reply_request, parse_models_response, parse_signin_status_response,
};
use server::{DEFAULT_STARTUP_TIMEOUT, OPENCODE_BASIC_AUTH_USER};

use server::{ServerConfig, ServerEndpoint, ServerManager};

/// 単発 HTTP API（モデル一覧・セッション作成・プロンプト送信・中断・権限応答）の既定タイムアウト。
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// OAuth 完了待ちポーリングの既定間隔。
const DEFAULT_OAUTH_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// OAuth ポーリングで連続通信エラーを許容する最大回数。
const MAX_OAUTH_POLL_CONSECUTIVE_ERRORS: usize = 5;

/// イベントチャネルのバッファ長。
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// HTTP エラー本文をメッセージに含めるときの最大文字数。
const MAX_HTTP_ERROR_BODY_CHARS: usize = 512;

/// OpenCode サーバーを使った [`Harness`] 実装。
///
/// サーバープロセスは初回利用時に 1 つだけ起動して使い回し、異常終了していた場合は
/// 次の `start` / `models` / `signin_status` の呼び出しで自動的に起動し直す。
#[derive(Debug)]
pub struct OpenCodeHarness {
    http: reqwest::Client,
    server: Arc<ServerManager>,
    #[cfg_attr(not(test), allow(dead_code))]
    managed_config: Option<ServerConfig>,
    request_timeout: Duration,
    oauth_poll_interval: Duration,
    sse_max_line_bytes: usize,
    sse_max_event_bytes: usize,
}

impl Default for OpenCodeHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeHarness {
    /// 既定のコマンド名（`opencode`）を PATH から探して使うインスタンスを作る。
    pub fn new() -> Self {
        Self::with_command("opencode")
    }

    /// テストや独自配置向けにコマンド名・パスを指定してインスタンスを作る。
    pub fn with_command(command: impl Into<PathBuf>) -> Self {
        let http = build_http_client();
        let config = ServerConfig::new(command.into(), DEFAULT_STARTUP_TIMEOUT);
        let server = Arc::new(ServerManager::new_managed(config.clone(), http.clone()));
        Self {
            http,
            server,
            managed_config: Some(config),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            oauth_poll_interval: DEFAULT_OAUTH_POLL_INTERVAL,
            sse_max_line_bytes: MAX_SSE_LINE_BYTES,
            sse_max_event_bytes: MAX_SSE_EVENT_BYTES,
        }
    }

    /// 起動済みの OpenCode サーバー（またはモック HTTP サーバー）へ直接接続するインスタンスを作る。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_server_url(base_url: impl Into<String>, password: impl Into<String>) -> Self {
        let http = build_http_client();
        let endpoint = ServerEndpoint {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            password: password.into(),
        };
        Self {
            http,
            server: Arc::new(ServerManager::new_fixed(endpoint)),
            managed_config: None,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            oauth_poll_interval: DEFAULT_OAUTH_POLL_INTERVAL,
            sse_max_line_bytes: MAX_SSE_LINE_BYTES,
            sse_max_event_bytes: MAX_SSE_EVENT_BYTES,
        }
    }

    /// `opencode serve` 起動時の追加 CLI 引数を設定する（主にテスト用）。
    #[allow(dead_code)]
    pub fn with_extra_args(mut self, args: Vec<String>) -> Self {
        if let Some(config) = &mut self.managed_config {
            config.extra_args = args;
            self.server = Arc::new(ServerManager::new_managed(
                config.clone(),
                self.http.clone(),
            ));
        }
        self
    }

    /// OpenCode サーバーの起動待ちタイムアウトを設定する。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        if let Some(config) = &mut self.managed_config {
            config.startup_timeout = timeout;
            self.server = Arc::new(ServerManager::new_managed(
                config.clone(),
                self.http.clone(),
            ));
        }
        self
    }

    /// 単発 HTTP リクエストのタイムアウトを設定する。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// OAuth 完了待ちのポーリング間隔を設定する（主にテスト用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_oauth_poll_interval(mut self, interval: Duration) -> Self {
        self.oauth_poll_interval = interval;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_sse_limits(mut self, max_line_bytes: usize, max_event_bytes: usize) -> Self {
        self.sse_max_line_bytes = max_line_bytes;
        self.sse_max_event_bytes = max_event_bytes;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_shutdown_grace(mut self, grace: Duration) -> Self {
        if let Some(config) = &mut self.managed_config {
            config.shutdown_grace = grace;
            self.server = Arc::new(ServerManager::new_managed(
                config.clone(),
                self.http.clone(),
            ));
        }
        self
    }

    #[cfg(test)]
    pub(crate) fn with_port_picker<F>(mut self, picker: F) -> Self
    where
        F: Fn() -> Result<u16, HarnessError> + Send + Sync + 'static,
    {
        if let Some(config) = &mut self.managed_config {
            config.port_picker = Some(Arc::new(picker));
            self.server = Arc::new(ServerManager::new_managed(
                config.clone(),
                self.http.clone(),
            ));
        }
        self
    }

    /// 管理中の OpenCode サーバーを明示的に停止する。
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn shutdown(&self) {
        self.server.shutdown().await;
    }

    /// サーバーが直前に落ちていた場合のみ 1 回だけ起動し直して GET を行う。
    async fn get_text_with_restart(
        &self,
        path: &str,
        context: &str,
    ) -> Result<String, HarnessError> {
        let mut retried = false;
        loop {
            let endpoint = self.server.ensure_ready().await?;
            let url = format!("{}{path}", endpoint.base_url);
            let res = self
                .http
                .get(&url)
                .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
                .timeout(self.request_timeout)
                .send()
                .await;

            match res {
                Ok(resp) => {
                    if !resp.status().is_success() {
                        return Err(http_error_from_response(resp, context).await);
                    }
                    return resp.text().await.map_err(|err| {
                        HarnessError::Io(std::io::Error::other(format!(
                            "{context}の応答本文の読み取りに失敗しました: {err}"
                        )))
                    });
                }
                Err(err) => {
                    if !retried
                        && (err.is_connect() || err.is_request())
                        && self.server.invalidate_if_dead(&endpoint.base_url).await
                    {
                        retried = true;
                        continue;
                    }
                    return Err(reqwest_err_to_harness(err, context));
                }
            }
        }
    }

    /// 認証系 GET 向け：レスポンス本文をエラー文へ転記せずに GET を行う。
    async fn get_text_with_restart_no_body(
        &self,
        path: &str,
        context: &str,
    ) -> Result<String, HarnessError> {
        let mut retried = false;
        loop {
            let endpoint = self.server.ensure_ready().await?;
            let url = format!("{}{path}", endpoint.base_url);
            let res = self
                .http
                .get(&url)
                .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
                .timeout(self.request_timeout)
                .send()
                .await;

            match res {
                Ok(resp) => {
                    if !resp.status().is_success() {
                        return Err(http_status_error_no_body(resp.status(), context));
                    }
                    return resp.text().await.map_err(|_| {
                        HarnessError::Io(std::io::Error::other(format!(
                            "{context}の応答本文の読み取りに失敗しました"
                        )))
                    });
                }
                Err(err) => {
                    if !retried
                        && (err.is_connect() || err.is_request())
                        && self.server.invalidate_if_dead(&endpoint.base_url).await
                    {
                        retried = true;
                        continue;
                    }
                    return Err(reqwest_signin_err(err, context));
                }
            }
        }
    }

    /// 会話の準備（新規作成またはモデル切替）と SSE 接続を開く。
    ///
    /// プロンプト送信前にサーバーが落ちていた場合のみ 1 回だけ起動し直す。
    async fn prepare_session_and_sse(
        &self,
        req: &RunRequest,
        model_ref: Option<&Value>,
    ) -> Result<(ServerEndpoint, String, reqwest::Response), HarnessError> {
        let mut retried = false;
        loop {
            let endpoint = self.server.ensure_ready().await?;
            match self.try_prepare_once(&endpoint, req, model_ref).await {
                Ok((session_id, sse_resp)) => return Ok((endpoint, session_id, sse_resp)),
                Err(PrepareError::Retryable(err)) if !retried => {
                    if self.server.invalidate_if_dead(&endpoint.base_url).await {
                        retried = true;
                        continue;
                    }
                    return Err(err);
                }
                Err(PrepareError::Retryable(err) | PrepareError::Fatal(err)) => return Err(err),
            }
        }
    }

    async fn try_prepare_once(
        &self,
        endpoint: &ServerEndpoint,
        req: &RunRequest,
        model_ref: Option<&Value>,
    ) -> Result<(String, reqwest::Response), PrepareError> {
        let existing_sid = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let session_id = match existing_sid {
            Some(sid) => {
                if let Some(model) = model_ref {
                    let url = format!("{}/api/session/{sid}/model", endpoint.base_url);
                    let resp = self
                        .http
                        .post(&url)
                        .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
                        .timeout(self.request_timeout)
                        .json(&json!({ "model": model }))
                        .send()
                        .await
                        .map_err(|err| classify_prepare_reqwest_err(err, "モデルの切替"))?;
                    if !resp.status().is_success() {
                        return Err(PrepareError::Fatal(
                            http_error_from_response(resp, "モデルの切替").await,
                        ));
                    }
                }
                sid.to_string()
            }
            None => {
                let cwd = resolve_absolute_dir(&req.cwd);
                let mut body = serde_json::Map::new();
                body.insert(
                    "location".to_string(),
                    json!({ "directory": cwd.to_string_lossy() }),
                );
                if let Some(model) = model_ref {
                    body.insert("model".to_string(), model.clone());
                }

                let url = format!("{}/api/session", endpoint.base_url);
                let resp = self
                    .http
                    .post(&url)
                    .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
                    .timeout(self.request_timeout)
                    .json(&Value::Object(body))
                    .send()
                    .await
                    .map_err(|err| classify_prepare_reqwest_err(err, "会話の作成"))?;
                if !resp.status().is_success() {
                    return Err(PrepareError::Fatal(
                        http_error_from_response(resp, "会話の作成").await,
                    ));
                }
                let text = resp.text().await.map_err(|err| {
                    PrepareError::Fatal(HarnessError::Io(std::io::Error::other(format!(
                        "会話作成の応答本文の読み取りに失敗しました: {err}"
                    ))))
                })?;
                extract_created_session_id(&text).map_err(PrepareError::Fatal)?
            }
        };

        // プロンプト送信より先に SSE 購読を確立し、直後に届くイベントを取りこぼさない
        let sse_url = format!("{}/api/event", endpoint.base_url);
        let sse_fut = self
            .http
            .get(&sse_url)
            .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send();

        let sse_resp = tokio::time::timeout(self.request_timeout, sse_fut)
            .await
            .map_err(|_| {
                PrepareError::Fatal(HarnessError::Protocol(
                    "SSE ストリームの接続がタイムアウトしました".to_string(),
                ))
            })?
            .map_err(|err| classify_prepare_reqwest_err(err, "SSE ストリームの接続"))?;

        if !sse_resp.status().is_success() {
            return Err(PrepareError::Fatal(
                http_error_from_response(sse_resp, "SSE ストリームの接続").await,
            ));
        }

        Ok((session_id, sse_resp))
    }
}

#[async_trait]
impl Harness for OpenCodeHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Opencode
    }

    async fn models(&self) -> Result<Vec<AiModel>, HarnessError> {
        let body = self
            .get_text_with_restart("/api/model", "モデル一覧の取得")
            .await?;
        parse_models_response(&body)
    }

    async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError> {
        let body = self
            .get_text_with_restart("/api/integration", "サインイン状態の取得")
            .await?;
        parse_signin_status_response(&body)
    }

    async fn signin_begin(
        &self,
        provider: Option<&str>,
        mut abort: AbortSignal,
    ) -> Result<SigninBeginOutcome, HarnessError> {
        if abort.is_aborted() {
            return Ok(SigninBeginOutcome::Cancelled);
        }

        // 先に /api/integration を呼んでサーバー側のインテグレーション一覧を初期化しつつ状態を確認する
        let integrations_body = tokio::select! {
            biased;
            () = abort.cancelled() => return Ok(SigninBeginOutcome::Cancelled),
            res = self.get_text_with_restart_no_body("/api/integration", "インテグレーション一覧の取得") => res?,
        };
        let integrations = parse_integrations(&integrations_body)?;

        let (integration_id, method_id) = match select_oauth_target(&integrations, provider)? {
            OAuthTarget::AlreadySignedIn => return Ok(SigninBeginOutcome::AlreadySignedIn),
            OAuthTarget::Selected {
                integration_id,
                method_id,
            } => (integration_id, method_id),
        };

        if abort.is_aborted() {
            return Ok(SigninBeginOutcome::Cancelled);
        }

        let endpoint = tokio::select! {
            biased;
            () = abort.cancelled() => return Ok(SigninBeginOutcome::Cancelled),
            res = self.server.ensure_ready() => res?,
        };
        let connect_url = format!(
            "{}/api/integration/{integration_id}/connect/oauth",
            endpoint.base_url
        );
        let req_fut = self
            .http
            .post(&connect_url)
            .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
            .timeout(self.request_timeout)
            .json(&json!({ "methodID": method_id }))
            .send();
        let resp = tokio::select! {
            biased;
            () = abort.cancelled() => return Ok(SigninBeginOutcome::Cancelled),
            res = req_fut => res.map_err(|err| reqwest_signin_err(err, "OAuth サインインの開始"))?,
        };

        if !resp.status().is_success() {
            return Err(http_status_error_no_body(
                resp.status(),
                "OAuth サインインの開始",
            ));
        }
        let body = resp.text().await.map_err(|_| {
            HarnessError::Io(std::io::Error::other(
                "OAuth サインイン開始応答の読み取りに失敗しました",
            ))
        })?;
        let begin_info = parse_oauth_begin_response(&body)?;

        let poll_ctx = OAuthPollContext {
            http: self.http.clone(),
            endpoint,
            integration_id,
            attempt_id: begin_info.attempt_id,
            request_timeout: self.request_timeout,
            poll_interval: self.oauth_poll_interval,
            expires_in: begin_info.response.expires_in,
        };

        if abort.is_aborted() {
            cancel_oauth_attempt(&poll_ctx).await;
            return Ok(SigninBeginOutcome::Cancelled);
        }

        let (done_tx, done_rx) = oneshot::channel();
        tokio::spawn(poll_oauth_attempt(poll_ctx, abort, done_tx));

        Ok(SigninBeginOutcome::Pending(PendingSignin {
            response: begin_info.response,
            completion: done_rx,
            code_input: None,
        }))
    }

    async fn signin_token(&self, provider: Option<&str>, token: &str) -> Result<(), HarnessError> {
        let token = validate_token(token)?;

        // /api/integration を先に取得してサーバー側のインテグレーション一覧を初期化する
        let integrations_body = self
            .get_text_with_restart_no_body("/api/integration", "インテグレーション一覧の取得")
            .await?;
        let integrations = parse_integrations(&integrations_body)?;
        let integration_id = select_key_integration(&integrations, provider)?;

        let endpoint = self.server.ensure_ready().await?;
        let connect_url = format!(
            "{}/api/integration/{integration_id}/connect/key",
            endpoint.base_url
        );
        let resp = self
            .http
            .post(&connect_url)
            .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
            .timeout(self.request_timeout)
            .json(&json!({ "key": token }))
            .send()
            .await
            .map_err(|err| reqwest_signin_err(err, "API キーの登録"))?;

        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        // トークンがエラー本文へ混入するのを避けるため、レスポンス本文は転載しない
        if status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::NOT_FOUND {
            return Err(HarnessError::InvalidParam(format!(
                "OpenCode への API キー登録が拒否されました（HTTP {status}）"
            )));
        }
        Err(HarnessError::CommandFailed(format!(
            "OpenCode への API キー登録に失敗しました（HTTP {status}）"
        )))
    }

    async fn start(&self, req: RunRequest) -> Result<Run, HarnessError> {
        // 先にサーバーを起動・確認することで、CLI 不在時に確実に CliNotFound を返す
        let _ = self.server.ensure_ready().await?;
        let model_ref = build_model_ref(&req.model, req.effort.as_deref())?;

        let (endpoint, session_id, sse_resp) = self
            .prepare_session_and_sse(&req, model_ref.as_ref())
            .await?;

        let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let (abort_handle, abort_signal) = abort_channel();

        let ctx = StreamContext {
            http: self.http.clone(),
            server: Arc::clone(&self.server),
            endpoint,
            session_id,
            request_timeout: self.request_timeout,
            sse_max_line_bytes: self.sse_max_line_bytes,
            sse_max_event_bytes: self.sse_max_event_bytes,
        };
        tokio::spawn(run_opencode_loop(
            ctx,
            sse_resp,
            req.text,
            event_tx,
            abort_signal,
        ));

        Ok(Run::new(event_rx, abort_handle))
    }
}

struct StreamContext {
    http: reqwest::Client,
    server: Arc<ServerManager>,
    endpoint: ServerEndpoint,
    session_id: String,
    request_timeout: Duration,
    sse_max_line_bytes: usize,
    sse_max_event_bytes: usize,
}

enum PrepareError {
    Retryable(HarnessError),
    Fatal(HarnessError),
}

fn classify_prepare_reqwest_err(err: reqwest::Error, context: &str) -> PrepareError {
    let retryable = err.is_connect() || err.is_request();
    let harness_err = reqwest_err_to_harness(err, context);
    if retryable {
        PrepareError::Retryable(harness_err)
    } else {
        PrepareError::Fatal(harness_err)
    }
}

type PromptFuture<'a> = Pin<Box<dyn Future<Output = Result<(), HarnessError>> + Send + 'a>>;

async fn poll_optional_prompt(fut: &mut Option<PromptFuture<'_>>) -> Result<(), HarnessError> {
    match fut.as_mut() {
        Some(f) => {
            let res = f.await;
            *fut = None;
            res
        }
        None => std::future::pending().await,
    }
}

async fn send_prompt(
    http: &reqwest::Client,
    endpoint: &ServerEndpoint,
    session_id: &str,
    text: String,
    timeout: Duration,
) -> Result<(), HarnessError> {
    let prompt_url = format!("{}/api/session/{session_id}/prompt", endpoint.base_url);
    let resp = http
        .post(&prompt_url)
        .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
        .timeout(timeout)
        .json(&json!({ "text": text }))
        .send()
        .await
        .map_err(|err| reqwest_err_to_harness(err, "プロンプトの送信"))?;

    if !resp.status().is_success() {
        return Err(http_error_from_response(resp, "プロンプトの送信").await);
    }

    Ok(())
}

/// 実行タスク本体。どんな終わり方でも必ず最後に `RunEvent::Done` を 1 回だけ送る。
async fn run_opencode_loop(
    ctx: StreamContext,
    sse_resp: reqwest::Response,
    prompt_text: String,
    event_tx: mpsc::Sender<RunEvent>,
    mut abort_signal: AbortSignal,
) {
    let done =
        drive_opencode_stream(&ctx, sse_resp, prompt_text, &event_tx, &mut abort_signal).await;
    let _ = event_tx.send(RunEvent::Done(done)).await;
}

async fn drive_opencode_stream(
    ctx: &StreamContext,
    mut sse_resp: reqwest::Response,
    prompt_text: String,
    event_tx: &mpsc::Sender<RunEvent>,
    abort_signal: &mut AbortSignal,
) -> RunDone {
    let mut decoder = SseDecoder::with_limits(ctx.sse_max_line_bytes, ctx.sse_max_event_bytes);
    let mut parser = OpenCodeEventParser::new(&ctx.session_id);

    if abort_signal.is_aborted() || event_tx.is_closed() {
        return RunDone::aborted(parser.usage());
    }

    if !send_event_or_abort(
        event_tx,
        abort_signal,
        RunEvent::SessionId(ctx.session_id.clone()),
    )
    .await
    {
        return RunDone::aborted(parser.usage());
    }

    // 監視タスクの中からプロンプトを送信し、送信後に起きた失敗（タイムアウト・HTTP エラー・
    // SSE 切断・解析失敗・サイズ超過・権限許可送信失敗）はすべて対象セッションを中断してから
    // Done(Failed) を 1 回だけ送る。
    let mut prompt_fut: Option<PromptFuture<'_>> = Some(Box::pin(send_prompt(
        &ctx.http,
        &ctx.endpoint,
        &ctx.session_id,
        prompt_text,
        ctx.request_timeout,
    )));

    loop {
        enum LoopStep<B> {
            Aborted,
            Prompt(Result<(), HarnessError>),
            Chunk(Result<Option<B>, reqwest::Error>),
        }

        let step = tokio::select! {
            biased;
            () = abort_signal.cancelled() => LoopStep::Aborted,
            () = event_tx.closed() => LoopStep::Aborted,
            res = poll_optional_prompt(&mut prompt_fut) => LoopStep::Prompt(res),
            res = sse_resp.chunk() => LoopStep::Chunk(res),
        };

        match step {
            LoopStep::Aborted => {
                interrupt_session(
                    &ctx.http,
                    &ctx.endpoint,
                    &ctx.session_id,
                    ctx.request_timeout,
                )
                .await;
                return RunDone::aborted(parser.usage());
            }
            LoopStep::Prompt(Ok(())) => {}
            LoopStep::Prompt(Err(err)) => {
                interrupt_session(
                    &ctx.http,
                    &ctx.endpoint,
                    &ctx.session_id,
                    ctx.request_timeout,
                )
                .await;
                return RunDone::failed(err.error_code(), err.to_string(), parser.usage());
            }
            LoopStep::Chunk(Ok(Some(chunk))) => {
                let events = match decoder.feed(&chunk) {
                    Ok(events) => events,
                    Err(err) => {
                        interrupt_session(
                            &ctx.http,
                            &ctx.endpoint,
                            &ctx.session_id,
                            ctx.request_timeout,
                        )
                        .await;
                        return RunDone::failed(err.error_code(), err.to_string(), parser.usage());
                    }
                };
                if let Some(done) =
                    process_decoded_events(ctx, &mut parser, events, event_tx, abort_signal).await
                {
                    return done;
                }
            }
            LoopStep::Chunk(Ok(None)) => {
                match decoder.finish() {
                    Ok(Some(last_event)) => {
                        if let Some(done) = process_decoded_events(
                            ctx,
                            &mut parser,
                            vec![last_event],
                            event_tx,
                            abort_signal,
                        )
                        .await
                        {
                            return done;
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        interrupt_session(
                            &ctx.http,
                            &ctx.endpoint,
                            &ctx.session_id,
                            ctx.request_timeout,
                        )
                        .await;
                        return RunDone::failed(err.error_code(), err.to_string(), parser.usage());
                    }
                }
                interrupt_session(
                    &ctx.http,
                    &ctx.endpoint,
                    &ctx.session_id,
                    ctx.request_timeout,
                )
                .await;
                let tail = ctx.server.output_tail_for(&ctx.endpoint.base_url).await;
                return parser.finish_on_eof((!tail.is_empty()).then_some(tail.as_str()));
            }
            LoopStep::Chunk(Err(err)) => {
                interrupt_session(
                    &ctx.http,
                    &ctx.endpoint,
                    &ctx.session_id,
                    ctx.request_timeout,
                )
                .await;
                let tail = ctx.server.output_tail_for(&ctx.endpoint.base_url).await;
                let detail = if tail.is_empty() {
                    err.to_string()
                } else {
                    format!("{err}（{tail}）")
                };
                return parser.finish_on_eof(Some(&detail));
            }
        }
    }
}

async fn process_decoded_events(
    ctx: &StreamContext,
    parser: &mut OpenCodeEventParser,
    raw_events: Vec<String>,
    event_tx: &mpsc::Sender<RunEvent>,
    abort_signal: &mut AbortSignal,
) -> Option<RunDone> {
    for raw in raw_events {
        let parsed = match parser.feed_event(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                interrupt_session(
                    &ctx.http,
                    &ctx.endpoint,
                    &ctx.session_id,
                    ctx.request_timeout,
                )
                .await;
                return Some(RunDone::failed(
                    err.error_code(),
                    err.to_string(),
                    parser.usage(),
                ));
            }
        };

        for ev in parsed.events {
            if !send_event_or_abort(event_tx, abort_signal, ev).await {
                interrupt_session(
                    &ctx.http,
                    &ctx.endpoint,
                    &ctx.session_id,
                    ctx.request_timeout,
                )
                .await;
                return Some(RunDone::aborted(parser.usage()));
            }
        }

        if let Some(prompt) = parsed.permission_request {
            enum ReplyStep {
                Aborted,
                Replied(Result<(), HarnessError>),
            }

            let reply_step = tokio::select! {
                biased;
                () = abort_signal.cancelled() => ReplyStep::Aborted,
                () = event_tx.closed() => ReplyStep::Aborted,
                res = send_permission_approval(&ctx.http, &ctx.endpoint, &prompt, ctx.request_timeout) => {
                    ReplyStep::Replied(res)
                }
            };
            match reply_step {
                ReplyStep::Aborted => {
                    interrupt_session(
                        &ctx.http,
                        &ctx.endpoint,
                        &ctx.session_id,
                        ctx.request_timeout,
                    )
                    .await;
                    return Some(RunDone::aborted(parser.usage()));
                }
                ReplyStep::Replied(Ok(())) => {}
                ReplyStep::Replied(Err(err)) => {
                    interrupt_session(
                        &ctx.http,
                        &ctx.endpoint,
                        &ctx.session_id,
                        ctx.request_timeout,
                    )
                    .await;
                    return Some(RunDone::failed(
                        err.error_code(),
                        err.to_string(),
                        parser.usage(),
                    ));
                }
            }
        }

        if let Some(done) = parsed.done {
            return Some(done);
        }
    }
    None
}

async fn send_event_or_abort(
    event_tx: &mpsc::Sender<RunEvent>,
    abort_signal: &mut AbortSignal,
    ev: RunEvent,
) -> bool {
    tokio::select! {
        biased;
        () = abort_signal.cancelled() => false,
        res = event_tx.send(ev) => res.is_ok(),
    }
}

/// 権限確認要求に対して自動で許可（`decision: "once"`）を返す。
async fn send_permission_approval(
    http: &reqwest::Client,
    endpoint: &ServerEndpoint,
    prompt: &PermissionPrompt,
    timeout: Duration,
) -> Result<(), HarnessError> {
    let reply = build_permission_reply_request(prompt);
    let url = format!("{}{}", endpoint.base_url, reply.path);
    let resp = http
        .post(&url)
        .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
        .timeout(timeout)
        .json(&reply.body)
        .send()
        .await
        .map_err(|err| {
            tracing::warn!(
                session_id = %prompt.session_id,
                request_id = %prompt.request_id,
                error = %err,
                "OpenCode の権限許可応答の送信に失敗しました"
            );
            reqwest_err_to_harness(err, "権限許可の送信")
        })?;

    if !resp.status().is_success() {
        tracing::warn!(
            session_id = %prompt.session_id,
            request_id = %prompt.request_id,
            status = %resp.status(),
            "OpenCode の権限許可応答が失敗しました"
        );
        return Err(http_error_from_response(resp, "権限許可の送信").await);
    }

    tracing::debug!(
        session_id = %prompt.session_id,
        request_id = %prompt.request_id,
        action = %prompt.action,
        "OpenCode の権限確認を自動許可しました"
    );
    Ok(())
}

/// 実行中のセッションを中断 API で停止する（OpenCode サーバー自体は止めない）。
async fn interrupt_session(
    http: &reqwest::Client,
    endpoint: &ServerEndpoint,
    session_id: &str,
    timeout: Duration,
) {
    let url = format!("{}/api/session/{session_id}/interrupt", endpoint.base_url);
    let res = http
        .post(&url)
        .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&endpoint.password))
        .timeout(timeout)
        .send()
        .await;

    match res {
        Ok(resp) if resp.status().is_success() => {
            tracing::debug!(session_id = %session_id, "OpenCode の実行を中断しました");
        }
        Ok(resp) => {
            tracing::warn!(
                session_id = %session_id,
                status = %resp.status(),
                "OpenCode の中断 API がエラーを返しました"
            );
        }
        Err(err) => {
            tracing::warn!(
                session_id = %session_id,
                error = %err,
                "OpenCode の中断 API 呼び出しに失敗しました"
            );
        }
    }
}

fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn resolve_absolute_dir(cwd: &std::path::Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(cwd) {
        return canon;
    }
    if cwd.is_absolute() {
        return cwd.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(current) => current.join(cwd),
        Err(_) => cwd.to_path_buf(),
    }
}

fn extract_created_session_id(body: &str) -> Result<String, HarnessError> {
    let val: Value = serde_json::from_str(body).map_err(|err| {
        HarnessError::Protocol(format!("会話作成応答の JSON 解析に失敗しました: {err}"))
    })?;
    let sid = val
        .get("data")
        .and_then(|d| d.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HarnessError::Protocol("会話作成応答に data.id がありません".to_string()))?;
    Ok(sid.to_string())
}

async fn http_error_from_response(resp: reqwest::Response, context: &str) -> HarnessError {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| body.trim().to_string());

    let detail = truncate_http_detail(&detail);
    let msg = if detail.is_empty() {
        format!("{context}に失敗しました（HTTP {status}）")
    } else {
        format!("{context}に失敗しました（HTTP {status}）: {detail}")
    };

    if status == reqwest::StatusCode::UNAUTHORIZED {
        HarnessError::Protocol(msg)
    } else {
        HarnessError::CommandFailed(msg)
    }
}

fn http_status_error_no_body(status: reqwest::StatusCode, context: &str) -> HarnessError {
    let msg = format!("{context}に失敗しました（HTTP {status}）");
    if status == reqwest::StatusCode::UNAUTHORIZED {
        HarnessError::Protocol(msg)
    } else {
        HarnessError::CommandFailed(msg)
    }
}

fn reqwest_signin_err(err: reqwest::Error, context: &str) -> HarnessError {
    let kind = if err.is_timeout() {
        "タイムアウト"
    } else if err.is_connect() {
        "接続失敗"
    } else {
        "通信エラー"
    };
    HarnessError::Io(std::io::Error::other(format!(
        "{context}の通信に失敗しました（{kind}）"
    )))
}

fn reqwest_err_to_harness(err: reqwest::Error, context: &str) -> HarnessError {
    HarnessError::Io(std::io::Error::other(format!(
        "{context}の通信に失敗しました: {err}"
    )))
}

struct OAuthPollContext {
    http: reqwest::Client,
    endpoint: ServerEndpoint,
    integration_id: String,
    attempt_id: String,
    request_timeout: Duration,
    poll_interval: Duration,
    expires_in: u64,
}

async fn poll_oauth_attempt(
    ctx: OAuthPollContext,
    mut abort_signal: AbortSignal,
    done_tx: oneshot::Sender<SigninWaitOutcome>,
) {
    let status_url = format!(
        "{}/api/integration/{}/connect/oauth/{}",
        ctx.endpoint.base_url, ctx.integration_id, ctx.attempt_id
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(ctx.expires_in);
    let mut consecutive_errors = 0usize;

    let outcome = loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            cancel_oauth_attempt(&ctx).await;
            break SigninWaitOutcome::Expired;
        }

        let wait_for = (deadline - now).min(ctx.poll_interval);
        tokio::select! {
            biased;
            () = abort_signal.cancelled() => {
                cancel_oauth_attempt(&ctx).await;
                break SigninWaitOutcome::Cancelled;
            }
            () = tokio::time::sleep(wait_for) => {}
        }

        if tokio::time::Instant::now() >= deadline {
            cancel_oauth_attempt(&ctx).await;
            break SigninWaitOutcome::Expired;
        }

        let req_fut = ctx
            .http
            .get(&status_url)
            .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&ctx.endpoint.password))
            .timeout(ctx.request_timeout)
            .send();

        let res = tokio::select! {
            biased;
            () = abort_signal.cancelled() => {
                cancel_oauth_attempt(&ctx).await;
                break SigninWaitOutcome::Cancelled;
            }
            res = req_fut => res,
        };

        match res {
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                break SigninWaitOutcome::Expired;
            }
            Ok(resp) if resp.status().is_success() => {
                consecutive_errors = 0;
                let body = match resp.text().await {
                    Ok(text) => text,
                    Err(_) => {
                        consecutive_errors += 1;
                        if consecutive_errors >= MAX_OAUTH_POLL_CONSECUTIVE_ERRORS {
                            break SigninWaitOutcome::Failed(
                                "OAuth 状態の読み取りに失敗しました".to_string(),
                            );
                        }
                        continue;
                    }
                };
                match parse_oauth_status_response(&body) {
                    Ok(OAuthPollStatus::Pending) => {}
                    Ok(OAuthPollStatus::Complete) => break SigninWaitOutcome::Completed,
                    Ok(OAuthPollStatus::Expired) => break SigninWaitOutcome::Expired,
                    Ok(OAuthPollStatus::Failed) => {
                        break SigninWaitOutcome::Failed(
                            "OpenCode の OAuth 認証に失敗しました".to_string(),
                        );
                    }
                    Err(_) => {
                        break SigninWaitOutcome::Failed(
                            "OAuth 状態応答の解釈に失敗しました".to_string(),
                        );
                    }
                }
            }
            Ok(resp) => {
                consecutive_errors += 1;
                let status = resp.status();
                if consecutive_errors >= MAX_OAUTH_POLL_CONSECUTIVE_ERRORS {
                    break SigninWaitOutcome::Failed(format!(
                        "OAuth 状態の確認に失敗しました（HTTP {status}）"
                    ));
                }
            }
            Err(_) => {
                consecutive_errors += 1;
                if consecutive_errors >= MAX_OAUTH_POLL_CONSECUTIVE_ERRORS {
                    break SigninWaitOutcome::Failed(
                        "OAuth 状態の確認通信に失敗しました".to_string(),
                    );
                }
            }
        }
    };

    let _ = done_tx.send(outcome);
}

async fn cancel_oauth_attempt(ctx: &OAuthPollContext) {
    let url = format!(
        "{}/api/integration/{}/connect/oauth/{}",
        ctx.endpoint.base_url, ctx.integration_id, ctx.attempt_id
    );
    let _ = ctx
        .http
        .delete(&url)
        .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&ctx.endpoint.password))
        .timeout(ctx.request_timeout)
        .send()
        .await;
}

fn truncate_http_detail(s: &str) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(MAX_HTTP_ERROR_BODY_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
