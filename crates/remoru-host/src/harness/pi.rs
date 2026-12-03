//! Pi CLI（`pi --mode rpc`）のハーネス実装。
//!
//! 仕様：
//! - `docs/design/03_architecture.md`「技術」の Pi・ハーネスの中断
//! - Pi の RPC プロトコル（1 行 1 JSON、LF 区切り）：`get_available_models`・`get_state`・`prompt`
//!
//! RPC の 1 行 JSON → [`RunEvent`] / [`AiModel`] / [`HarnessStatus`] への変換は、
//! 子プロセスを起動せずに単体でテストできる純粋な関数・状態機械として切り出している。

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use remoru_protocol::{
    ErrorCode, HarnessKind, Part, ToolState,
    chat::{AiModel, HarnessStatus, Usage},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWriteExt, BufReader},
    process::Command,
    sync::{Mutex, mpsc},
};

use super::{
    AbortSignal, Harness, HarnessError, Run, RunDone, RunEvent, RunRequest, SigninBeginOutcome,
    abort_channel,
    io::{count_unified_diff_lines, drain_stderr, truncate_chars},
    process::{ManagedChild, resolve_binary},
    read_json_object_or_empty, spawn_pty_signin_process, validate_provider_id, validate_token,
    write_json_file_0600,
};

/// Pi が対応する thinking level の定義順（`@earendil-works/pi-ai` の `EXTENDED_THINKING_LEVELS` と一致）。
const THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Pi 本体の既定の thinking level（`DEFAULT_THINKING_LEVEL`）。
const DEFAULT_THINKING_LEVEL: &str = "medium";

/// サインイン状態の一覧に含める Pi の代表的なプロバイダ。
///
/// 実際に認証済みのプロバイダ（カスタム・拡張プロバイダを含む）は
/// `get_available_models` の結果から動的に合流させる。
const KNOWN_PROVIDERS: &[&str] = &[
    "anthropic",
    "deepseek",
    "github-copilot",
    "google",
    "mistral",
    "openai",
    "openai-codex",
    "opencode-go",
    "openrouter",
    "xai",
];

/// `get_available_models` など単発 RPC のタイムアウト。
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(15);

/// 正常完了後に stdin を閉じてから Pi の自然終了を待つ時間。
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// ツール summary に載せるコマンド文字列の上限文字数。
const MAX_TOOL_SUMMARY_CHARS: usize = 120;

/// イベントチャネルのバッファ長。
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// RPC の 1 行（改行を除く）の上限バイト数（32 MiB）。
const MAX_RPC_LINE_BYTES: usize = 32 * 1024 * 1024;

/// `get_available_models` RPC に付与する要求 ID。
const RPC_ID_MODELS: &str = "remoru-models";

/// `get_state` RPC に付与する要求 ID。
const RPC_ID_STATE: &str = "remoru-state";

/// `prompt` RPC に付与する要求 ID。
const RPC_ID_PROMPT: &str = "remoru-prompt";

/// Pi CLI を使った [`Harness`] 実装。
#[derive(Debug, Clone)]
pub struct PiHarness {
    command: PathBuf,
    rpc_timeout: Duration,
    extra_args: Vec<String>,
    auth_path: Option<PathBuf>,
    auth_file_lock: Arc<Mutex<()>>,
}

impl Default for PiHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl PiHarness {
    /// 既定のコマンド名（`pi`）を PATH から探して使うインスタンスを作る。
    pub fn new() -> Self {
        Self::with_command("pi")
    }

    /// テストや独自配置向けにコマンド名・パスを指定してインスタンスを作る。
    pub fn with_command(command: impl Into<PathBuf>) -> Self {
        Self {
            command: command.into(),
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            extra_args: Vec::new(),
            auth_path: None,
            auth_file_lock: Arc::new(Mutex::new(())),
        }
    }

    /// 起動時の追加 CLI 引数を設定する（主にテスト用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_extra_args(mut self, args: Vec<String>) -> Self {
        self.extra_args = args;
        self
    }

    /// 単発 RPC（`models` / `signin_status`）や認証 URL 取得のタイムアウトを設定する。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_rpc_timeout(mut self, timeout: Duration) -> Self {
        self.rpc_timeout = timeout;
        self
    }

    /// `auth.json` の保存先パスを明示指定する（主にテスト用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_auth_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.auth_path = Some(path.into());
        self
    }

    /// Pi の `auth.json` の保存先を解決する（`PI_CODING_AGENT_DIR` → `~/.pi/agent/auth.json`）。
    fn resolve_auth_path(&self) -> Result<PathBuf, HarnessError> {
        if let Some(path) = &self.auth_path {
            return Ok(path.clone());
        }
        if let Some(env_dir) = std::env::var_os("PI_CODING_AGENT_DIR")
            && !env_dir.is_empty()
        {
            let expanded = expand_tilde_path(&PathBuf::from(env_dir));
            return Ok(expanded.join("auth.json"));
        }
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                HarnessError::Io(std::io::Error::other(
                    "ホームディレクトリ（HOME）を特定できませんでした",
                ))
            })?;
        Ok(PathBuf::from(home).join(".pi/agent/auth.json"))
    }

    /// `pi --mode rpc --no-session` を 1 回だけ起動し、`get_available_models` の応答行を取る。
    async fn query_available_models_raw(&self) -> Result<String, HarnessError> {
        let bin = resolve_binary(&self.command)?;

        let mut cmd = Command::new(&bin);
        cmd.args(["--mode", "rpc", "--no-session"])
            .args(&self.extra_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = ManagedChild::spawn_in_process_group(&mut cmd)?;
        let mut stdin = child
            .take_stdin()
            .ok_or_else(|| HarnessError::Protocol("標準入力の取得に失敗しました".to_string()))?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| HarnessError::Protocol("標準出力の取得に失敗しました".to_string()))?;
        let stderr = child.take_stderr();
        let stderr_task = tokio::spawn(drain_stderr(stderr));

        let req_line = json!({
            "id": RPC_ID_MODELS,
            "type": "get_available_models",
        })
        .to_string();

        if let Err(err) = write_json_line(&mut stdin, &req_line).await {
            if err.kind() == std::io::ErrorKind::BrokenPipe {
                tracing::debug!(error = %err, "get_available_models の書き込み時に BrokenPipe");
            } else {
                drop(stdin);
                drop(stdout);
                let _ = child.terminate().await;
                stderr_task.abort();
                return Err(HarnessError::Io(err));
            }
        }

        // 応答を受け取る前に stdin を閉じると Pi がシャットダウンを始めるため開いたまま待つ
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        let response_result = tokio::time::timeout(self.rpc_timeout, async {
            loop {
                match read_json_line(&mut reader, &mut buf).await? {
                    None => {
                        return Err(HarnessError::Protocol(
                            "get_available_models の応答を受け取る前に Pi が終了しました"
                                .to_string(),
                        ));
                    }
                    Some(line) if line.trim().is_empty() => continue,
                    Some(line) => {
                        let val: Value = serde_json::from_str(&line).map_err(|err| {
                            HarnessError::Protocol(format!("RPC の JSON 解析に失敗しました: {err}"))
                        })?;
                        if val.get("type").and_then(Value::as_str) == Some("response") {
                            let cmd_name = val.get("command").and_then(Value::as_str);
                            let resp_id = val.get("id").and_then(Value::as_str);
                            let success = val.get("success").and_then(Value::as_bool);
                            let is_matching_models = cmd_name == Some("get_available_models")
                                && resp_id == Some(RPC_ID_MODELS);
                            let is_parse_error = cmd_name == Some("parse")
                                && success != Some(true)
                                && (resp_id.is_none() || resp_id == Some(RPC_ID_MODELS));
                            if is_matching_models || is_parse_error {
                                return Ok(line);
                            }
                        }
                    }
                }
            }
        })
        .await;

        // 正常応答時は stdin を閉じて orderly shutdown を促し、残存子孫があれば停止する。
        // 異常時はプロセスグループごと停止する。
        drop(stdin);
        drop(reader);
        match &response_result {
            Ok(Ok(_)) => {
                let _ = shutdown_child(&mut child).await;
            }
            Ok(Err(_)) | Err(_) => {
                let _ = child.terminate().await;
            }
        }
        let stderr_tail = tokio::time::timeout(SHUTDOWN_WAIT_TIMEOUT, stderr_task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();

        match response_result {
            Ok(Ok(line)) => Ok(line),
            Ok(Err(err)) => {
                if !stderr_tail.is_empty() {
                    Err(HarnessError::Protocol(format!(
                        "{err}（stderr: {stderr_tail}）"
                    )))
                } else {
                    Err(err)
                }
            }
            Err(_) => Err(HarnessError::Protocol(
                "get_available_models の応答がタイムアウトしました".to_string(),
            )),
        }
    }
}

#[async_trait]
impl Harness for PiHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Pi
    }

    async fn models(&self) -> Result<Vec<AiModel>, HarnessError> {
        let line = self.query_available_models_raw().await?;
        parse_available_models_response(&line)
    }

    async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError> {
        let line = self.query_available_models_raw().await?;
        parse_signin_status_response(&line)
    }

    async fn signin_begin(
        &self,
        provider: Option<&str>,
        mut abort: AbortSignal,
    ) -> Result<SigninBeginOutcome, HarnessError> {
        let raw_provider = provider.ok_or_else(|| {
            HarnessError::InvalidParam("Pi のサインインには provider の指定が必要です".to_string())
        })?;
        let provider = validate_provider_id(raw_provider)?;

        if abort.is_aborted() {
            return Ok(SigninBeginOutcome::Cancelled);
        }

        let statuses = tokio::select! {
            biased;
            () = abort.cancelled() => return Ok(SigninBeginOutcome::Cancelled),
            res = self.signin_status() => res?,
        };
        if statuses
            .iter()
            .any(|s| s.provider.as_deref() == Some(provider) && s.signed_in)
        {
            return Ok(SigninBeginOutcome::AlreadySignedIn);
        }

        if abort.is_aborted() {
            return Ok(SigninBeginOutcome::Cancelled);
        }

        let bin = resolve_binary(&self.command)?;
        let mut cmd = Command::new(&bin);
        cmd.args(["auth", "login", provider, "--no-browser"]);

        spawn_pty_signin_process(&mut cmd, self.rpc_timeout, "Pi", abort).await
    }

    async fn signin_token(&self, provider: Option<&str>, token: &str) -> Result<(), HarnessError> {
        let raw_provider = provider.ok_or_else(|| {
            HarnessError::InvalidParam(
                "Pi のトークン登録には provider の指定が必要です".to_string(),
            )
        })?;
        let provider = validate_provider_id(raw_provider)?.to_string();
        let token = validate_token(token)?.to_string();
        let _bin = resolve_binary(&self.command)?;
        let auth_path = self.resolve_auth_path()?;

        let _guard = self.auth_file_lock.lock().await;
        tokio::task::spawn_blocking(move || -> Result<(), HarnessError> {
            let mut map = read_json_object_or_empty(&auth_path)?;
            map.insert(
                provider,
                json!({
                    "type": "api_key",
                    "key": token,
                }),
            );
            write_json_file_0600(&auth_path, &Value::Object(map))
        })
        .await
        .map_err(|err| {
            HarnessError::Io(std::io::Error::other(format!(
                "Pi の認証ファイル書き込みタスクが失敗しました: {err}"
            )))
        })??;

        Ok(())
    }

    async fn start(&self, req: RunRequest) -> Result<Run, HarnessError> {
        let bin = resolve_binary(&self.command)?;

        let mut cmd = Command::new(&bin);
        cmd.args(build_run_args(&req))
            .args(&self.extra_args)
            .current_dir(&req.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let child = ManagedChild::spawn_in_process_group(&mut cmd)?;
        let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let (abort_handle, abort_signal) = abort_channel();

        tokio::spawn(run_pi_loop(child, req.text, event_tx, abort_signal));

        Ok(Run::new(event_rx, abort_handle))
    }
}

fn expand_tilde_path(path: &std::path::Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if s == "~" {
            if let Some(home) = std::env::var_os("HOME") {
                return PathBuf::from(home);
            }
        } else if let Some(rest) = s.strip_prefix("~/")
            && let Some(home) = std::env::var_os("HOME")
        {
            return PathBuf::from(home).join(rest);
        }
    }
    path.to_path_buf()
}

/// `pi --mode rpc` に渡す CLI 引数を組み立てる。
pub fn build_run_args(req: &RunRequest) -> Vec<String> {
    let mut args = vec!["--mode".to_string(), "rpc".to_string()];

    if !req.model.is_empty() {
        args.push("--model".to_string());
        args.push(req.model.clone());
    }

    if let Some(effort) = req.effort.as_deref()
        && !effort.is_empty()
    {
        args.push("--thinking".to_string());
        args.push(effort.to_string());
    }

    if let Some(session_id) = req.session_id.as_deref()
        && !session_id.is_empty()
    {
        args.push("--session-id".to_string());
        args.push(session_id.to_string());
    }

    args
}

/// `get_available_models` の RPC 応答行を [`AiModel`] の一覧に変換する。
pub fn parse_available_models_response(line: &str) -> Result<Vec<AiModel>, HarnessError> {
    let models = extract_raw_models(line)?;
    let mut result = Vec::with_capacity(models.len());

    for model in models {
        // `type` が明示されていて `"chat"` 以外（classifier / image など）はチャット一覧から除外する
        if let Some(model_type) = model.get("type").and_then(Value::as_str)
            && model_type != "chat"
        {
            continue;
        }

        let Some(raw_id) = model.get("id").and_then(Value::as_str) else {
            continue;
        };
        let provider = model
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = if provider.is_empty() {
            raw_id.to_string()
        } else {
            format!("{provider}/{raw_id}")
        };

        let reasoning = model
            .get("reasoning")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let thinking_map = model.get("thinkingLevelMap").and_then(Value::as_object);
        let (efforts, default_effort) = resolve_thinking_efforts(reasoning, thinking_map);

        result.push(AiModel {
            id,
            efforts,
            default_effort,
        });
    }

    Ok(result)
}

/// `get_available_models` の RPC 応答行からプロバイダごとのサインイン状態を組み立てる。
pub fn parse_signin_status_response(line: &str) -> Result<Vec<HarnessStatus>, HarnessError> {
    let models = extract_raw_models(line)?;
    let mut signed_in_providers = BTreeSet::new();
    for model in models {
        if let Some(provider) = model.get("provider").and_then(Value::as_str)
            && !provider.is_empty()
        {
            signed_in_providers.insert(provider.to_string());
        }
    }

    let mut all_providers: BTreeSet<String> =
        KNOWN_PROVIDERS.iter().map(|s| (*s).to_string()).collect();
    all_providers.extend(signed_in_providers.iter().cloned());

    Ok(all_providers
        .into_iter()
        .map(|provider| {
            let signed_in = signed_in_providers.contains(&provider);
            HarnessStatus {
                harness: HarnessKind::Pi,
                provider: Some(provider),
                signed_in,
            }
        })
        .collect())
}

fn extract_raw_models(line: &str) -> Result<Vec<Value>, HarnessError> {
    let val: Value = serde_json::from_str(line)
        .map_err(|err| HarnessError::Protocol(format!("RPC の JSON 解析に失敗しました: {err}")))?;

    if val.get("type").and_then(Value::as_str) != Some("response") {
        return Err(HarnessError::Protocol(
            "get_available_models の応答ではありません".to_string(),
        ));
    }

    if val.get("success").and_then(Value::as_bool) != Some(true) {
        let msg = val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("モデル一覧の取得に失敗しました");
        return Err(HarnessError::CommandFailed(msg.to_string()));
    }

    if val.get("command").and_then(Value::as_str) != Some("get_available_models") {
        return Err(HarnessError::Protocol(
            "get_available_models 以外の応答を受け取りました".to_string(),
        ));
    }

    let models = val
        .get("data")
        .and_then(|d| d.get("models"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            HarnessError::Protocol(
                "get_available_models の data.models が配列ではありません".to_string(),
            )
        })?;

    Ok(models.clone())
}

/// Pi の `getSupportedThinkingLevels` / `clampThinkingLevel` と同じ規則で effort 一覧と既定値を決める。
fn resolve_thinking_efforts(
    reasoning: bool,
    thinking_map: Option<&serde_json::Map<String, Value>>,
) -> (Vec<String>, Option<String>) {
    if !reasoning {
        // 05_api.md: effort に対応しないモデルは空配列
        return (Vec::new(), None);
    }

    let mut efforts = Vec::new();
    for &level in THINKING_LEVELS {
        let mapped = thinking_map.and_then(|m| m.get(level));
        if matches!(mapped, Some(Value::Null)) {
            continue;
        }
        if (level == "xhigh" || level == "max") && mapped.is_none() {
            continue;
        }
        efforts.push(level.to_string());
    }

    let default_effort = clamp_default_effort(&efforts);
    (efforts, default_effort)
}

fn clamp_default_effort(efforts: &[String]) -> Option<String> {
    if efforts.is_empty() {
        return None;
    }
    if efforts.iter().any(|e| e == DEFAULT_THINKING_LEVEL) {
        return Some(DEFAULT_THINKING_LEVEL.to_string());
    }

    let target_idx = THINKING_LEVELS
        .iter()
        .position(|&l| l == DEFAULT_THINKING_LEVEL)
        .unwrap_or(0);

    for &candidate in &THINKING_LEVELS[target_idx..] {
        if efforts.iter().any(|e| e == candidate) {
            return Some(candidate.to_string());
        }
    }
    for &candidate in THINKING_LEVELS[..target_idx].iter().rev() {
        if efforts.iter().any(|e| e == candidate) {
            return Some(candidate.to_string());
        }
    }
    efforts.first().cloned()
}

/// 1 行の RPC JSON を解析した結果。
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedLine {
    /// この行から出た非終了イベント（`SessionId` / `Part`）
    pub events: Vec<RunEvent>,
    /// この行で実行が終了した場合の結果
    pub done: Option<RunDone>,
}

impl ParsedLine {
    fn empty() -> Self {
        Self {
            events: Vec::new(),
            done: None,
        }
    }
}

/// Pi RPC の stdout 行列を [`RunEvent`] に変換する純粋な状態機械。
#[derive(Debug)]
pub struct PiEventParser {
    pending_requests: HashMap<String, String>,
    session_id_emitted: bool,
    tool_calls: HashMap<String, ToolCallMeta>,
    total_input_tokens: u64,
    total_output_tokens: u64,
    has_usage: bool,
    last_assistant_error: Option<String>,
    last_assistant_aborted: bool,
}

impl Default for PiEventParser {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
struct ToolCallMeta {
    summary: String,
    file_path: Option<String>,
}

impl PiEventParser {
    /// 既定の実行コマンド（`remoru-state` / `remoru-prompt`）を照合対象にしたパーサ状態を作る。
    pub fn new() -> Self {
        Self::with_requests([(RPC_ID_STATE, "get_state"), (RPC_ID_PROMPT, "prompt")])
    }

    /// 照合する `(id, command)` の一覧を指定してパーサ状態を作る。
    pub fn with_requests<I, K, V>(requests: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let pending_requests = requests
            .into_iter()
            .map(|(id, cmd)| (id.into(), cmd.into()))
            .collect();
        Self {
            pending_requests,
            session_id_emitted: false,
            tool_calls: HashMap::new(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            has_usage: false,
            last_assistant_error: None,
            last_assistant_aborted: false,
        }
    }

    /// 送信した RPC 要求の ID とコマンド名を照合テーブルに登録する。
    #[allow(dead_code)] // テストおよび将来の追加 RPC コマンド照合向け
    pub fn register_request(&mut self, id: impl Into<String>, command: impl Into<String>) {
        self.pending_requests.insert(id.into(), command.into());
    }

    /// これまでに集計されたトークン使用量を返す（未取得なら `None`）。
    pub fn usage(&self) -> Option<Usage> {
        self.has_usage.then_some(Usage {
            input: self.total_input_tokens,
            output: self.total_output_tokens,
        })
    }

    /// RPC の stdout 1 行（改行なし）を受け取り、発生したイベントと終了判定を返す。
    pub fn feed_line(&mut self, line: &str) -> Result<ParsedLine, HarnessError> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(ParsedLine::empty());
        }

        let val: Value = serde_json::from_str(trimmed).map_err(|err| {
            HarnessError::Protocol(format!("RPC の JSON 解析に失敗しました: {err}"))
        })?;

        let record_type = val.get("type").and_then(Value::as_str).ok_or_else(|| {
            HarnessError::Protocol("RPC レコードに type がありません".to_string())
        })?;

        match record_type {
            "response" => Ok(self.handle_response(&val)),
            "message_update" => Ok(self.handle_message_update(&val)),
            "tool_execution_start" => Ok(self.handle_tool_execution_start(&val)),
            "tool_execution_end" => Ok(self.handle_tool_execution_end(&val)),
            "message_end" => {
                self.handle_message_end(&val);
                Ok(ParsedLine::empty())
            }
            "auto_retry_end" => {
                self.handle_auto_retry_end(&val);
                Ok(ParsedLine::empty())
            }
            "agent_settled" => Ok(self.handle_agent_settled(&val)),
            _ => Ok(ParsedLine::empty()),
        }
    }

    /// `agent_settled` を受け取る前に stdout が EOF になった場合の終了結果を作る。
    pub fn finish_on_eof(&self, exit_status: Option<ExitStatus>, stderr_tail: &str) -> RunDone {
        let base = match exit_status {
            Some(status) => format!("Pi プロセスが応答完了前に終了しました（{status}）"),
            None => "Pi プロセスが応答完了前に終了しました".to_string(),
        };
        let message = if stderr_tail.is_empty() {
            base
        } else {
            format!("{base}: {stderr_tail}")
        };
        RunDone::failed(ErrorCode::HarnessUnavailable, message, self.usage())
    }

    fn handle_response(&mut self, val: &Value) -> ParsedLine {
        let command = val.get("command").and_then(Value::as_str).unwrap_or("");
        let success = val.get("success").and_then(Value::as_bool).unwrap_or(false);
        let resp_id = val.get("id").and_then(Value::as_str);

        // `parse` エラーはコマンド解釈に失敗しているため `id` が付かないことがある
        if command == "parse" && !success {
            let id_matches = match resp_id {
                None => true,
                Some(id) => self.pending_requests.remove(id).is_some(),
            };
            if !id_matches {
                return ParsedLine::empty();
            }
            let msg = val
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Pi がコマンドを解釈できませんでした");
            return ParsedLine {
                events: Vec::new(),
                done: Some(RunDone::failed(
                    ErrorCode::HarnessUnavailable,
                    msg,
                    self.usage(),
                )),
            };
        }

        let Some(id) = resp_id else {
            return ParsedLine::empty();
        };
        let matches_pending = self
            .pending_requests
            .get(id)
            .is_some_and(|expected_cmd| expected_cmd == command);
        if !matches_pending {
            return ParsedLine::empty();
        }
        self.pending_requests.remove(id);

        match command {
            "get_state" if success => {
                let mut out = ParsedLine::empty();
                if !self.session_id_emitted
                    && let Some(sid) = val
                        .get("data")
                        .and_then(|d| d.get("sessionId"))
                        .and_then(Value::as_str)
                    && !sid.is_empty()
                {
                    self.session_id_emitted = true;
                    out.events.push(RunEvent::SessionId(sid.to_string()));
                }
                out
            }
            "prompt" => {
                if !success {
                    let msg = val
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("プロンプトの受付に失敗しました");
                    return ParsedLine {
                        events: Vec::new(),
                        done: Some(RunDone::failed(
                            ErrorCode::HarnessUnavailable,
                            msg,
                            self.usage(),
                        )),
                    };
                }
                // `disposition == "handled"` のときは agent_settled が来ない（docs/rpc.md）
                let disposition = val
                    .get("data")
                    .and_then(|d| d.get("disposition"))
                    .and_then(Value::as_str);
                if disposition == Some("handled") {
                    return ParsedLine {
                        events: Vec::new(),
                        done: Some(RunDone::completed(self.usage())),
                    };
                }
                ParsedLine::empty()
            }
            _ => ParsedLine::empty(),
        }
    }

    fn handle_message_update(&mut self, val: &Value) -> ParsedLine {
        let Some(ame) = val.get("assistantMessageEvent") else {
            return ParsedLine::empty();
        };
        let Some(ev_type) = ame.get("type").and_then(Value::as_str) else {
            return ParsedLine::empty();
        };

        match ev_type {
            "text_delta" => {
                let delta = ame.get("delta").and_then(Value::as_str).unwrap_or("");
                if delta.is_empty() {
                    return ParsedLine::empty();
                }
                ParsedLine {
                    events: vec![RunEvent::Part(Part::Text {
                        text: delta.to_string(),
                    })],
                    done: None,
                }
            }
            "error" => {
                if let Some(msg) = ame
                    .get("error")
                    .and_then(|e| e.get("errorMessage"))
                    .and_then(Value::as_str)
                {
                    self.last_assistant_error = Some(msg.to_string());
                }
                ParsedLine::empty()
            }
            _ => ParsedLine::empty(),
        }
    }

    fn handle_tool_execution_start(&mut self, val: &Value) -> ParsedLine {
        let tool_id = val
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = val
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let args = val.get("args");

        let file_path = args
            .and_then(|a| a.get("path"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let summary = summarize_tool_args(args);

        if !tool_id.is_empty() {
            self.tool_calls.insert(
                tool_id.clone(),
                ToolCallMeta {
                    summary: summary.clone(),
                    file_path,
                },
            );
        }

        ParsedLine {
            events: vec![RunEvent::Part(Part::Tool {
                tool_id,
                name,
                summary,
                state: ToolState::Running,
            })],
            done: None,
        }
    }

    fn handle_tool_execution_end(&mut self, val: &Value) -> ParsedLine {
        let tool_id = val
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = val
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let is_error = val.get("isError").and_then(Value::as_bool).unwrap_or(false);

        let meta = self.tool_calls.remove(&tool_id);
        let summary = meta.as_ref().map(|m| m.summary.clone()).unwrap_or_default();
        let state = if is_error {
            ToolState::Failed
        } else {
            ToolState::Done
        };

        let mut events = vec![RunEvent::Part(Part::Tool {
            tool_id,
            name,
            summary,
            state,
        })];

        // `edit` ツール等の成功時は `result.details.patch`（unified diff）から増減行数を取れる。
        // `write` ツールは `details` を返さず上書き前の削除行数が不明なため、tool パートのみにする。
        if !is_error
            && let Some(patch) = val
                .get("result")
                .and_then(|r| r.get("details"))
                .and_then(|d| d.get("patch"))
                .and_then(Value::as_str)
        {
            let path = meta
                .and_then(|m| m.file_path)
                .or_else(|| extract_path_from_patch(patch));
            if let Some(path) = path {
                let (added, removed) = count_unified_diff_lines(patch);
                events.push(RunEvent::Part(Part::FileEdit {
                    path,
                    added,
                    removed,
                }));
            }
        }

        ParsedLine { events, done: None }
    }

    fn handle_message_end(&mut self, val: &Value) {
        let Some(message) = val.get("message") else {
            return;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            return;
        }

        if let Some(usage) = message.get("usage") {
            let input = usage.get("input").and_then(Value::as_u64);
            let output = usage.get("output").and_then(Value::as_u64);
            if let (Some(i), Some(o)) = (input, output) {
                self.total_input_tokens = self.total_input_tokens.saturating_add(i);
                self.total_output_tokens = self.total_output_tokens.saturating_add(o);
                self.has_usage = true;
            }
        }

        match message.get("stopReason").and_then(Value::as_str) {
            Some("error") => {
                let msg = message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .unwrap_or("モデルの応答でエラーが発生しました");
                self.last_assistant_error = Some(msg.to_string());
                self.last_assistant_aborted = false;
            }
            Some("aborted") => {
                self.last_assistant_aborted = true;
            }
            Some(_) => {
                self.last_assistant_error = None;
                self.last_assistant_aborted = false;
            }
            None => {}
        }
    }

    fn handle_auto_retry_end(&mut self, val: &Value) {
        let success = val.get("success").and_then(Value::as_bool).unwrap_or(true);
        if !success && let Some(final_err) = val.get("finalError").and_then(Value::as_str) {
            self.last_assistant_error = Some(final_err.to_string());
        }
    }

    fn handle_agent_settled(&mut self, val: &Value) -> ParsedLine {
        let aborted = val.get("aborted").and_then(Value::as_bool).unwrap_or(false);

        let done = if aborted || self.last_assistant_aborted {
            RunDone::aborted(self.usage())
        } else if let Some(msg) = self.last_assistant_error.take() {
            RunDone::failed(ErrorCode::HarnessUnavailable, msg, self.usage())
        } else {
            RunDone::completed(self.usage())
        };

        ParsedLine {
            events: Vec::new(),
            done: Some(done),
        }
    }
}

fn extract_path_from_patch(patch: &str) -> Option<String> {
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let trimmed = rest.trim();
            let normalized = trimmed.strip_prefix("b/").unwrap_or(trimmed);
            if !normalized.is_empty() && normalized != "/dev/null" {
                return Some(normalized.to_string());
            }
        }
    }
    None
}

fn summarize_tool_args(args: Option<&Value>) -> String {
    let Some(obj) = args.and_then(Value::as_object) else {
        return String::new();
    };
    for key in ["path", "command", "pattern", "query", "url"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            return truncate_chars(val.trim(), MAX_TOOL_SUMMARY_CHARS);
        }
    }
    String::new()
}

/// 実行タスク本体。どんな終わり方でも必ず最後に `RunEvent::Done` を 1 回だけ送る。
async fn run_pi_loop(
    mut child: ManagedChild,
    prompt_text: String,
    event_tx: mpsc::Sender<RunEvent>,
    mut abort_signal: AbortSignal,
) {
    let done = drive_pi_process(&mut child, &prompt_text, &event_tx, &mut abort_signal).await;
    let _ = event_tx.send(RunEvent::Done(done)).await;
}

async fn drive_pi_process(
    child: &mut ManagedChild,
    prompt_text: &str,
    event_tx: &mpsc::Sender<RunEvent>,
    abort_signal: &mut AbortSignal,
) -> RunDone {
    let mut parser =
        PiEventParser::with_requests([(RPC_ID_STATE, "get_state"), (RPC_ID_PROMPT, "prompt")]);

    let Some(stdin) = child.take_stdin() else {
        let _ = child.terminate().await;
        return RunDone::failed(
            ErrorCode::HarnessUnavailable,
            "Pi の標準入力を取得できませんでした",
            None,
        );
    };
    let Some(stdout) = child.take_stdout() else {
        drop(stdin);
        let _ = child.terminate().await;
        return RunDone::failed(
            ErrorCode::HarnessUnavailable,
            "Pi の標準出力を取得できませんでした",
            None,
        );
    };
    let stderr_task = tokio::spawn(drain_stderr(child.take_stderr()));

    // すでに中断済み、または受信側が消えていればコマンドを送らず即停止する
    if abort_signal.is_aborted() || event_tx.is_closed() {
        drop(stdin);
        drop(stdout);
        let _ = child.terminate().await;
        stderr_task.abort();
        return RunDone::aborted(None);
    }

    let get_state_cmd = json!({
        "id": RPC_ID_STATE,
        "type": "get_state",
    })
    .to_string();
    let prompt_cmd = json!({
        "id": RPC_ID_PROMPT,
        "type": "prompt",
        "message": prompt_text,
    })
    .to_string();

    // 双方向パイプの詰まりによるデッドロックを防ぐため、stdin への書き込みを stdout 読み取りと並行して行う。
    // Pi は stdin が閉じるとシャットダウンを始めるため、書き込み完了後も JoinHandle 内に stdin を保持する。
    let stdin_task = tokio::spawn(write_initial_commands(stdin, get_state_cmd, prompt_cmd));

    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();

    loop {
        let line_result = tokio::select! {
            biased;
            () = abort_signal.cancelled() => {
                drop(reader);
                close_stdin(stdin_task).await;
                let _ = child.terminate().await;
                stderr_task.abort();
                return RunDone::aborted(parser.usage());
            }
            () = event_tx.closed() => {
                drop(reader);
                close_stdin(stdin_task).await;
                let _ = child.terminate().await;
                stderr_task.abort();
                return RunDone::aborted(parser.usage());
            }
            res = read_json_line(&mut reader, &mut buf) => res,
        };

        match line_result {
            Ok(Some(line)) => match parser.feed_line(&line) {
                Ok(parsed) => {
                    for ev in parsed.events {
                        let send_aborted = tokio::select! {
                            biased;
                            () = abort_signal.cancelled() => true,
                            res = event_tx.send(ev) => res.is_err(),
                        };
                        if send_aborted {
                            drop(reader);
                            close_stdin(stdin_task).await;
                            let _ = child.terminate().await;
                            stderr_task.abort();
                            return RunDone::aborted(parser.usage());
                        }
                    }
                    if let Some(done) = parsed.done {
                        drop(reader);
                        close_stdin(stdin_task).await;
                        let _ = shutdown_child(child).await;
                        stderr_task.abort();
                        return done;
                    }
                }
                Err(err) => {
                    drop(reader);
                    close_stdin(stdin_task).await;
                    let _ = child.terminate().await;
                    stderr_task.abort();
                    return RunDone::failed(err.error_code(), err.to_string(), parser.usage());
                }
            },
            Ok(None) => {
                drop(reader);
                close_stdin(stdin_task).await;
                let exit_status = shutdown_child(child).await;
                let stderr_tail = tokio::time::timeout(SHUTDOWN_WAIT_TIMEOUT, stderr_task)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                return parser.finish_on_eof(exit_status, &stderr_tail);
            }
            Err(err) => {
                drop(reader);
                close_stdin(stdin_task).await;
                let _ = child.terminate().await;
                stderr_task.abort();
                return RunDone::failed(err.error_code(), err.to_string(), parser.usage());
            }
        }
    }
}

/// 初期コマンド（`get_state`・`prompt`）を stdin へ書き込み、完了後も stdin を開いたまま返す。
async fn write_initial_commands(
    mut stdin: tokio::process::ChildStdin,
    get_state_cmd: String,
    prompt_cmd: String,
) -> tokio::process::ChildStdin {
    if let Err(err) = write_json_line(&mut stdin, &get_state_cmd).await {
        // BrokenPipe などは子プロセスが早期終了した可能性があるため、stdout 読み取り側へ任せる
        tracing::debug!(error = %err, "Pi の標準入力への書き込みでエラー");
        return stdin;
    }
    if let Err(err) = write_json_line(&mut stdin, &prompt_cmd).await {
        tracing::debug!(error = %err, "Pi の標準入力への書き込みでエラー");
    }
    stdin
}

/// stdin 書き込みタスクを停止し、保持している `ChildStdin` を確実に閉じる。
async fn close_stdin(stdin_task: tokio::task::JoinHandle<tokio::process::ChildStdin>) {
    stdin_task.abort();
    let _ = stdin_task.await;
}

async fn write_json_line(
    stdin: &mut tokio::process::ChildStdin,
    line: &str,
) -> std::io::Result<()> {
    stdin.write_all(line.as_bytes()).await?;
    stdin.write_all(b"\n").await?;
    stdin.flush().await
}

/// LF (`0x0A`) のみを区切りとして 1 行読み込む（U+2028 / U+2029 では分割しない）。
///
/// 1 行が [`MAX_RPC_LINE_BYTES`] を超えた場合は [`HarnessError::Protocol`] を返す。
async fn read_json_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
) -> Result<Option<String>, HarnessError> {
    read_json_line_with_limit(reader, buf, MAX_RPC_LINE_BYTES).await
}

/// [`read_json_line`] の上限を指定できる版（エラー文言は Pi の RPC 向け）。
async fn read_json_line_with_limit<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<Option<String>, HarnessError> {
    super::io::read_json_line_with_limit(reader, buf, max_bytes, "RPC").await
}

/// 子プロセスの自然終了を [`SHUTDOWN_WAIT_TIMEOUT`] まで待ち、必要ならプロセスグループを停止する。
async fn shutdown_child(child: &mut ManagedChild) -> Option<ExitStatus> {
    super::io::shutdown_child(child, SHUTDOWN_WAIT_TIMEOUT).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::process::is_group_alive;
    use remoru_protocol::chat::ChatStatus;

    const FIXTURE_TEXT_ONLY: &str = include_str!("../../tests/fixtures/pi/text_only.jsonl");
    const FIXTURE_TOOL_AND_EDIT: &str = include_str!("../../tests/fixtures/pi/tool_and_edit.jsonl");
    const FIXTURE_AVAILABLE_MODELS: &str =
        include_str!("../../tests/fixtures/pi/available_models.json");

    fn replay_fixture(fixture: &str) -> (Vec<RunEvent>, Option<RunDone>) {
        let mut parser = PiEventParser::new();
        let mut events = Vec::new();
        let mut done = None;

        for line in fixture.lines() {
            let parsed = parser.feed_line(line).unwrap();
            events.extend(parsed.events);
            if let Some(d) = parsed.done {
                assert!(done.is_none(), "終了イベントは 1 回だけであるべき");
                done = Some(d);
            }
        }
        (events, done)
    }

    #[test]
    fn parse_text_only_fixture() {
        let (events, done) = replay_fixture(FIXTURE_TEXT_ONLY);

        assert_eq!(
            events,
            vec![
                RunEvent::SessionId("01a23578-d129-72b2-b841-c4ef17f9b0be".to_string()),
                RunEvent::Part(Part::Text {
                    text: "こんにちは".to_string(),
                }),
            ]
        );

        let done = done.expect("agent_settled で終了が返るはず");
        assert_eq!(done.status, ChatStatus::Completed);
        assert!(done.error.is_none());
        assert_eq!(
            done.usage,
            Some(Usage {
                input: 1448,
                output: 1,
            })
        );
    }

    #[test]
    fn parse_tool_and_edit_fixture() {
        let (events, done) = replay_fixture(FIXTURE_TOOL_AND_EDIT);

        assert_eq!(
            events,
            vec![
                RunEvent::SessionId("01a23578-d76f-772d-92e5-f4c9c39c9b2e".to_string()),
                RunEvent::Part(Part::Tool {
                    tool_id: "call_7028258128255708286".to_string(),
                    name: "write".to_string(),
                    summary: "README.md".to_string(),
                    state: ToolState::Running,
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "call_7028258128255708286".to_string(),
                    name: "write".to_string(),
                    summary: "README.md".to_string(),
                    state: ToolState::Done,
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "call_4845915894679111788".to_string(),
                    name: "edit".to_string(),
                    summary: "README.md".to_string(),
                    state: ToolState::Running,
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "call_4845915894679111788".to_string(),
                    name: "edit".to_string(),
                    summary: "README.md".to_string(),
                    state: ToolState::Done,
                }),
                RunEvent::Part(Part::FileEdit {
                    path: "README.md".to_string(),
                    added: 1,
                    removed: 1,
                }),
                RunEvent::Part(Part::Text {
                    text: "完了".to_string(),
                }),
            ]
        );

        let done = done.expect("agent_settled で終了が返るはず");
        assert_eq!(done.status, ChatStatus::Completed);
        assert!(done.error.is_none());
        // 3 ターン分（1479+1519+1578=4576, 23+35+1=59）が合算される
        assert_eq!(
            done.usage,
            Some(Usage {
                input: 4576,
                output: 59,
            })
        );
    }

    #[test]
    fn parse_available_models_fixture_with_thinking_levels() {
        let models = parse_available_models_response(FIXTURE_AVAILABLE_MODELS).unwrap();
        assert_eq!(models.len(), 5);

        // thinkingLevelMap なし・reasoning: true → off〜high の 5 段階
        assert_eq!(
            models[0],
            AiModel {
                id: "google/gemini-2.5-flash".to_string(),
                efforts: vec![
                    "off".to_string(),
                    "minimal".to_string(),
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                ],
                default_effort: Some("medium".to_string()),
            }
        );

        // off/xhigh/max が null → minimal〜high
        assert_eq!(
            models[1],
            AiModel {
                id: "google/gemini-3-flash-preview".to_string(),
                efforts: vec![
                    "minimal".to_string(),
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                ],
                default_effort: Some("medium".to_string()),
            }
        );

        // off/minimal/xhigh/max が null → low〜high
        assert_eq!(
            models[2],
            AiModel {
                id: "google/gemini-3.1-pro-preview".to_string(),
                efforts: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
                default_effort: Some("medium".to_string()),
            }
        );

        // xhigh/max あり（off〜high は省略で有効）→ off〜max の 7 段階
        assert_eq!(
            models[3],
            AiModel {
                id: "openai-codex/gpt-5.6-luna".to_string(),
                efforts: vec![
                    "off".to_string(),
                    "minimal".to_string(),
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                    "xhigh".to_string(),
                    "max".to_string(),
                ],
                default_effort: Some("medium".to_string()),
            }
        );

        // max のみ有効 → default_effort も max にクランプ
        assert_eq!(
            models[4],
            AiModel {
                id: "opencode-go/kimi-k3".to_string(),
                efforts: vec!["max".to_string()],
                default_effort: Some("max".to_string()),
            }
        );
    }

    #[test]
    fn parse_models_handles_non_reasoning_and_non_chat_types() {
        let raw = json!({
            "id": "req-1",
            "type": "response",
            "command": "get_available_models",
            "success": true,
            "data": {
                "models": [
                    { "id": "fast-model", "provider": "openai", "reasoning": false, "type": "chat" },
                    { "id": "img-gen", "provider": "google", "reasoning": false, "type": "image" }
                ]
            }
        })
        .to_string();

        let models = parse_available_models_response(&raw).unwrap();
        assert_eq!(
            models,
            vec![AiModel {
                id: "openai/fast-model".to_string(),
                efforts: vec![],
                default_effort: None,
            }]
        );
    }

    #[test]
    fn parse_signin_status_marks_available_providers() {
        let statuses = parse_signin_status_response(FIXTURE_AVAILABLE_MODELS).unwrap();

        let google = statuses
            .iter()
            .find(|s| s.provider.as_deref() == Some("google"))
            .unwrap();
        assert_eq!(google.harness, HarnessKind::Pi);
        assert!(google.signed_in);

        let opencode_go = statuses
            .iter()
            .find(|s| s.provider.as_deref() == Some("opencode-go"))
            .unwrap();
        assert!(opencode_go.signed_in);

        let anthropic = statuses
            .iter()
            .find(|s| s.provider.as_deref() == Some("anthropic"))
            .unwrap();
        assert!(!anthropic.signed_in);
    }

    #[test]
    fn build_run_args_includes_optional_flags() {
        let req = RunRequest {
            cwd: PathBuf::from("/tmp/work"),
            model: "google/gemini-3.5-flash-lite".to_string(),
            effort: Some("high".to_string()),
            text: "こんにちは".to_string(),
            session_id: Some("sess-123".to_string()),
        };
        assert_eq!(
            build_run_args(&req),
            vec![
                "--mode",
                "rpc",
                "--model",
                "google/gemini-3.5-flash-lite",
                "--thinking",
                "high",
                "--session-id",
                "sess-123",
            ]
        );
    }

    #[test]
    fn parse_error_and_aborted_completions() {
        let mut parser = PiEventParser::new();
        parser
            .feed_line(
                r#"{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"認証に失敗しました","usage":{"input":10,"output":0}}}"#,
            )
            .unwrap();
        let settled = parser
            .feed_line(r#"{"type":"agent_settled","aborted":false}"#)
            .unwrap();
        let done = settled.done.unwrap();
        assert_eq!(done.status, ChatStatus::Failed);
        assert_eq!(
            done.error.as_ref().map(|e| (e.code, e.message.as_str())),
            Some((ErrorCode::HarnessUnavailable, "認証に失敗しました"))
        );

        let mut aborted_parser = PiEventParser::new();
        let settled = aborted_parser
            .feed_line(r#"{"type":"agent_settled","aborted":true}"#)
            .unwrap();
        assert_eq!(settled.done.unwrap().status, ChatStatus::Aborted);
    }

    #[test]
    fn count_unified_diff_lines_ignores_headers_and_handles_plus_minus_content() {
        let patch = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,4 @@\n line1\n---old-dashes\n+++new-pluses\n+added\n line3\n";
        assert_eq!(count_unified_diff_lines(patch), (2, 1));
    }

    #[tokio::test]
    async fn missing_cli_returns_harness_unavailable() {
        let harness = PiHarness::with_command("remoru-nonexistent-pi-binary-xyz");

        let err = harness.models().await.unwrap_err();
        assert!(matches!(err, HarnessError::CliNotFound { .. }));
        assert_eq!(err.error_code(), ErrorCode::HarnessUnavailable);

        let err = harness.signin_status().await.unwrap_err();
        assert!(matches!(err, HarnessError::CliNotFound { .. }));
        assert_eq!(err.error_code(), ErrorCode::HarnessUnavailable);

        let req = RunRequest {
            cwd: PathBuf::from("/tmp"),
            model: "google/gemini-3.5-flash-lite".to_string(),
            effort: None,
            text: "こんにちは".to_string(),
            session_id: None,
        };
        let err = harness.start(req).await.err().unwrap();
        assert!(matches!(err, HarnessError::CliNotFound { .. }));
        assert_eq!(err.error_code(), ErrorCode::HarnessUnavailable);
    }

    /// テスト用の実行可能スクリプトを作成する。
    ///
    /// テストプロセス自身が書き込み FD を開くと並列テストの `fork()` と競合して
    /// Linux で `ETXTBSY` が起きうるため、子プロセス経由で書き出して確実に閉じてから返す。
    fn write_executable_script(path: &std::path::Path, body: &str) {
        use std::io::Write;
        let mut child = std::process::Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod +x \"$1\"", "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "テスト用スクリプトの作成に失敗: {status}");
    }

    /// SIGTERM を無視する子プロセスを中断したとき、5 秒後に SIGKILL で止まり
    /// 終了イベントが `Aborted` で 1 回だけ出ることを確認する。
    #[tokio::test]
    async fn abort_sigterm_ignoring_child_kills_after_grace_period() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("fake-pi-ignore-term.sh");
        write_executable_script(&script_path, "#!/bin/sh\ntrap '' TERM\nsleep 60\n");

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "待機して".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        // 子プロセスが trap '' TERM を設定するまで少し待つ
        tokio::time::sleep(Duration::from_millis(200)).await;

        let started = tokio::time::Instant::now();
        run.abort();

        let mut done_events = Vec::new();
        while let Some(ev) = run.events.recv().await {
            if let RunEvent::Done(done) = ev {
                done_events.push(done);
            }
        }
        let elapsed = started.elapsed();

        assert_eq!(done_events.len(), 1, "終了イベントは必ず 1 回だけ");
        assert_eq!(done_events[0].status, ChatStatus::Aborted);
        assert!(done_events[0].error.is_none());
        assert!(
            elapsed >= Duration::from_secs(4) && elapsed < Duration::from_secs(8),
            "SIGTERM 無視のときは約 5 秒後に SIGKILL で止まるはず（経過: {elapsed:?}）"
        );
    }

    #[tokio::test]
    async fn fake_cli_streams_fixture_events_and_single_done() {
        let dir = tempfile::tempdir().unwrap();
        let fixture_path = dir.path().join("tool_and_edit.jsonl");
        std::fs::write(&fixture_path, FIXTURE_TOOL_AND_EDIT).unwrap();

        let script_path = dir.path().join("fake-pi-replay.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\ncat '{}'\n# stdin が閉じるまで待つ\ncat >/dev/null\n",
                fixture_path.display()
            ),
        );

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "google/gemini-3.5-flash-lite".to_string(),
                effort: Some("minimal".to_string()),
                text: "README を編集して".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let mut received = Vec::new();
        while let Some(ev) = run.events.recv().await {
            received.push(ev);
        }

        let done_count = received
            .iter()
            .filter(|ev| matches!(ev, RunEvent::Done(_)))
            .count();
        assert_eq!(done_count, 1);
        assert!(matches!(
            received.first(),
            Some(RunEvent::SessionId(sid)) if sid == "01a23578-d76f-772d-92e5-f4c9c39c9b2e"
        ));
        assert!(matches!(
            received.last(),
            Some(RunEvent::Done(done)) if done.status == ChatStatus::Completed
        ));
    }

    #[tokio::test]
    async fn malformed_stdout_emits_single_failed_done_event() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("fake-pi-bad-json.sh");
        write_executable_script(&script_path, "#!/bin/sh\necho 'not-json'\n");

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "テスト".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let mut done_events = Vec::new();
        while let Some(ev) = run.events.recv().await {
            if let RunEvent::Done(done) = ev {
                done_events.push(done);
            }
        }

        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, ChatStatus::Failed);
        assert_eq!(
            done_events[0].error.as_ref().map(|e| e.code),
            Some(ErrorCode::HarnessUnavailable)
        );
    }

    #[tokio::test]
    async fn unexpected_exit_emits_single_failed_done_event() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("fake-pi-crash.sh");
        write_executable_script(&script_path, "#!/bin/sh\necho 'boom' >&2\nexit 1\n");

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "テスト".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let mut done_events = Vec::new();
        while let Some(ev) = run.events.recv().await {
            if let RunEvent::Done(done) = ev {
                done_events.push(done);
            }
        }

        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, ChatStatus::Failed);
        let err = done_events[0].error.as_ref().unwrap();
        assert_eq!(err.code, ErrorCode::HarnessUnavailable);
        assert!(
            err.message.contains("boom"),
            "stderr が含まれるはず: {}",
            err.message
        );
    }

    async fn wait_for_pid_file(path: &std::path::Path, timeout: Duration) -> nix::unistd::Pid {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Ok(content) = std::fs::read_to_string(path)
                && let Ok(raw) = content.trim().parse::<i32>()
            {
                return nix::unistd::Pid::from_raw(raw);
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "PID ファイル（{}）の作成がタイムアウトしました",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn wait_for_group_dead(pgid: nix::unistd::Pid, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !super::super::process::is_group_alive(pgid) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// チャネルが満杯（256 件滞留）でイベント送信待ちの状態でも `abort()` で即座に中断でき、
    /// 子プロセス停止と `Aborted` の終了イベントが得られることを確認する。
    #[tokio::test]
    async fn abort_works_even_when_event_channel_is_full() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let script_path = dir.path().join("fake-pi-flood.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 echo $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\n\
                 i=0\n\
                 while [ \"$i\" -lt 270 ]; do\n\
                   printf '%s\\n' '{{\"type\":\"message_update\",\"assistantMessageEvent\":{{\"type\":\"text_delta\",\"delta\":\"a\"}}}}'\n\
                   i=$((i + 1))\n\
                 done\n\
                 sleep 60\n",
                pid = pid_file.display()
            ),
        );

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "大量出力".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let pgid = wait_for_pid_file(&pid_file, Duration::from_secs(3)).await;
        // 受信側を読まずに 256 件のバッファが詰まって送信待ちになるまで少し待つ
        tokio::time::sleep(Duration::from_millis(200)).await;

        run.abort();

        // 受信側を読み出す前でも、中断処理により子プロセスグループが停止するはず
        assert!(
            wait_for_group_dead(pgid, Duration::from_secs(3)).await,
            "チャネル満杯中でも abort() でプロセスグループが停止するはず"
        );

        let mut text_count = 0usize;
        let mut done_events = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = run.events.recv().await {
                match ev {
                    RunEvent::Part(Part::Text { .. }) => text_count += 1,
                    RunEvent::Done(done) => done_events.push(done),
                    _ => {}
                }
            }
        })
        .await
        .expect("中断後にイベントストリームが閉じるはず");

        assert!(
            text_count >= EVENT_CHANNEL_CAPACITY,
            "滞留していたイベントが受け取れるはず（件数: {text_count}）"
        );
        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, ChatStatus::Aborted);
    }

    /// 無出力のまま待機する子プロセスでも、`Run` を drop すると受信側消失を検知して
    /// プロセスグループごと停止することを確認する。
    #[tokio::test]
    async fn dropping_run_stops_silent_child_process() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("silent.pid");
        let script_path = dir.path().join("fake-pi-silent.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 IFS= read -r _\n\
                 IFS= read -r _\n\
                 echo $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\n\
                 sleep 60\n",
                pid = pid_file.display()
            ),
        );

        let harness = PiHarness::with_command(&script_path);
        let run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "無出力待機".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let pgid = wait_for_pid_file(&pid_file, Duration::from_secs(3)).await;
        drop(run);

        assert!(
            wait_for_group_dead(pgid, Duration::from_secs(3)).await,
            "Run の drop で無出力の子プロセスグループも停止するはず"
        );
    }

    /// 大きなプロンプトを書き込むと同時に、子プロセスが stdin を読む前にパイプ容量を超える
    /// stdout を出力してもデッドロックしないことを確認する。
    #[tokio::test]
    async fn large_prompt_and_large_stdout_do_not_deadlock() {
        let dir = tempfile::tempdir().unwrap();
        let big_stdout_path = dir.path().join("big_stdout.jsonl");

        // 16 KiB × 16 行 = 256 KiB（Linux のパイプ容量 64 KiB を大幅に超える）
        let chunk = "x".repeat(16 * 1024);
        let line = json!({
            "type": "message_update",
            "assistantMessageEvent": {
                "type": "text_delta",
                "delta": chunk,
            }
        })
        .to_string();
        let mut stdout_body = String::new();
        for _ in 0..16 {
            stdout_body.push_str(&line);
            stdout_body.push('\n');
        }
        std::fs::write(&big_stdout_path, &stdout_body).unwrap();

        let script_path = dir.path().join("fake-pi-duplex.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 cat '{out}'\n\
                 IFS= read -r _\n\
                 IFS= read -r _\n\
                 printf '%s\\n' '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n",
                out = big_stdout_path.display()
            ),
        );

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "p".repeat(256 * 1024),
                session_id: None,
            })
            .await
            .unwrap();

        let mut total_text_bytes = 0usize;
        let mut done_events = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(ev) = run.events.recv().await {
                match ev {
                    RunEvent::Part(Part::Text { text }) => total_text_bytes += text.len(),
                    RunEvent::Done(done) => done_events.push(done),
                    _ => {}
                }
            }
        })
        .await
        .expect("双方向の大容量入出力でデッドロックしないはず");

        assert_eq!(total_text_bytes, 16 * 16 * 1024);
        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, ChatStatus::Completed);
    }

    #[tokio::test]
    async fn read_json_line_enforces_byte_limit() {
        let mut buf = Vec::new();

        // 上限ちょうど（LF / CRLF）は通る
        let mut reader = BufReader::new(&b"12345\n12345\r\n"[..]);
        assert_eq!(
            read_json_line_with_limit(&mut reader, &mut buf, 5)
                .await
                .unwrap(),
            Some("12345".to_string())
        );
        assert_eq!(
            read_json_line_with_limit(&mut reader, &mut buf, 5)
                .await
                .unwrap(),
            Some("12345".to_string())
        );
        assert_eq!(
            read_json_line_with_limit(&mut reader, &mut buf, 5)
                .await
                .unwrap(),
            None
        );

        // 上限超過（改行あり・改行なし）はいずれも Protocol エラー
        let mut reader = BufReader::new(&b"123456\n"[..]);
        let err = read_json_line_with_limit(&mut reader, &mut buf, 5)
            .await
            .unwrap_err();
        assert!(matches!(err, HarnessError::Protocol(_)));

        let mut reader = BufReader::new(&b"123456"[..]);
        let err = read_json_line_with_limit(&mut reader, &mut buf, 5)
            .await
            .unwrap_err();
        assert!(matches!(err, HarnessError::Protocol(_)));
    }

    /// 改行なしで 32 MiB を超える出力を続ける偽 CLI に対して、`start` がプロトコルエラーで
    /// 失敗しプロセスグループを停止することを確認する。
    #[tokio::test]
    async fn oversized_stdout_line_fails_start_and_stops_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("oversize-start.pid");
        let script_path = dir.path().join("fake-pi-oversize-start.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 echo $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\n\
                 dd if=/dev/zero bs=1048576 count=33 2>/dev/null\n\
                 sleep 60\n",
                pid = pid_file.display()
            ),
        );

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "上限超過".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let pgid = wait_for_pid_file(&pid_file, Duration::from_secs(3)).await;

        let mut done_events = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(ev) = run.events.recv().await {
                if let RunEvent::Done(done) = ev {
                    done_events.push(done);
                }
            }
        })
        .await
        .expect("上限超過時は速やかにエラー終了するはず");

        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, ChatStatus::Failed);
        let err = done_events[0].error.as_ref().unwrap();
        assert_eq!(err.code, ErrorCode::HarnessUnavailable);
        assert!(
            err.message.contains("上限"),
            "行サイズ上限エラーが含まれるはず: {}",
            err.message
        );
        assert!(
            wait_for_group_dead(pgid, Duration::from_secs(3)).await,
            "上限超過後にプロセスグループが停止しているはず"
        );
    }

    /// 改行なしで 32 MiB を超える出力を続ける偽 CLI に対して、`models` もプロトコルエラーで
    /// 失敗しプロセスグループを停止することを確認する。
    #[tokio::test]
    async fn oversized_stdout_line_fails_models_and_stops_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("oversize-models.pid");
        let script_path = dir.path().join("fake-pi-oversize-models.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 echo $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\n\
                 dd if=/dev/zero bs=1048576 count=33 2>/dev/null\n\
                 sleep 60\n",
                pid = pid_file.display()
            ),
        );

        let harness = PiHarness::with_command(&script_path);
        let err = tokio::time::timeout(Duration::from_secs(5), harness.models())
            .await
            .expect("上限超過時はタイムアウト前にエラーになるはず")
            .unwrap_err();
        assert!(
            matches!(err, HarnessError::Protocol(_)),
            "Protocol エラーになるはず: {err:?}"
        );
        assert!(
            err.to_string().contains("上限"),
            "行サイズ上限エラーが含まれるはず: {err}"
        );

        let pgid = wait_for_pid_file(&pid_file, Duration::from_secs(1)).await;
        assert!(
            wait_for_group_dead(pgid, Duration::from_secs(3)).await,
            "上限超過後にプロセスグループが停止しているはず"
        );
    }

    #[test]
    fn parser_ignores_responses_with_mismatched_id_or_command() {
        let mut parser = PiEventParser::new();

        // 無関係な id の get_state / prompt は無視される
        let r1 = parser
            .feed_line(
                r#"{"id":"unrelated","type":"response","command":"get_state","success":true,"data":{"sessionId":"wrong-sid"}}"#,
            )
            .unwrap();
        assert!(r1.events.is_empty());
        assert!(r1.done.is_none());

        let r2 = parser
            .feed_line(
                r#"{"id":"unrelated","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}"#,
            )
            .unwrap();
        assert!(r2.events.is_empty());
        assert!(r2.done.is_none());

        // id は一致しても command が異なる応答は無視される
        let r3 = parser
            .feed_line(
                r#"{"id":"remoru-state","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}"#,
            )
            .unwrap();
        assert!(r3.events.is_empty());
        assert!(r3.done.is_none());

        // id が欠落した応答も無視される
        let r4 = parser
            .feed_line(
                r#"{"type":"response","command":"get_state","success":true,"data":{"sessionId":"no-id-sid"}}"#,
            )
            .unwrap();
        assert!(r4.events.is_empty());

        // 一致する id + command の応答だけが採用される
        let r5 = parser
            .feed_line(
                r#"{"id":"remoru-state","type":"response","command":"get_state","success":true,"data":{"sessionId":"right-sid"}}"#,
            )
            .unwrap();
        assert_eq!(
            r5.events,
            vec![RunEvent::SessionId("right-sid".to_string())]
        );

        let r6 = parser
            .feed_line(
                r#"{"id":"remoru-prompt","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}"#,
            )
            .unwrap();
        assert_eq!(r6.done.unwrap().status, ChatStatus::Completed);
    }

    #[tokio::test]
    async fn models_ignores_unrelated_response_id_and_accepts_matching_id() {
        let dir = tempfile::tempdir().unwrap();

        // 無関係な id の後に正規 id の応答が来る場合は正規応答だけを採用する
        let script_both = dir.path().join("fake-pi-models-id.sh");
        write_executable_script(
            &script_both,
            "#!/bin/sh\n\
             IFS= read -r _\n\
             printf '%s\\n' '{\"id\":\"unrelated\",\"type\":\"response\",\"command\":\"get_available_models\",\"success\":true,\"data\":{\"models\":[{\"id\":\"wrong\",\"provider\":\"openai\",\"reasoning\":false,\"type\":\"chat\"}]}}'\n\
             printf '%s\\n' '{\"id\":\"remoru-models\",\"type\":\"response\",\"command\":\"get_available_models\",\"success\":true,\"data\":{\"models\":[{\"id\":\"right\",\"provider\":\"google\",\"reasoning\":false,\"type\":\"chat\"}]}}'\n",
        );
        let models = PiHarness::with_command(&script_both)
            .models()
            .await
            .unwrap();
        assert_eq!(
            models,
            vec![AiModel {
                id: "google/right".to_string(),
                efforts: vec![],
                default_effort: None,
            }]
        );

        // 無関係な id の応答しか返さない場合は受理せずエラーにする
        let script_only_unrelated = dir.path().join("fake-pi-models-unrelated.sh");
        write_executable_script(
            &script_only_unrelated,
            "#!/bin/sh\n\
             IFS= read -r _\n\
             printf '%s\\n' '{\"id\":\"unrelated\",\"type\":\"response\",\"command\":\"get_available_models\",\"success\":true,\"data\":{\"models\":[{\"id\":\"wrong\",\"provider\":\"openai\",\"reasoning\":false,\"type\":\"chat\"}]}}'\n",
        );
        let err = PiHarness::with_command(&script_only_unrelated)
            .models()
            .await
            .unwrap_err();
        assert!(matches!(err, HarnessError::Protocol(_)));
    }

    #[tokio::test]
    async fn start_ignores_unrelated_response_ids() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("fake-pi-start-id.sh");
        write_executable_script(
            &script_path,
            "#!/bin/sh\n\
             IFS= read -r _\n\
             IFS= read -r _\n\
             printf '%s\\n' '{\"id\":\"unrelated\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{\"sessionId\":\"wrong-sid\"}}'\n\
             printf '%s\\n' '{\"id\":\"unrelated\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true,\"data\":{\"disposition\":\"handled\"}}'\n\
             printf '%s\\n' '{\"id\":\"remoru-state\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{\"sessionId\":\"right-sid\"}}'\n\
             printf '%s\\n' '{\"id\":\"remoru-prompt\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true,\"data\":{\"disposition\":\"started\"}}'\n\
             printf '%s\\n' '{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"ok\"}}'\n\
             printf '%s\\n' '{\"type\":\"agent_settled\",\"aborted\":false}'\n",
        );

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "ID 照合テスト".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let mut received = Vec::new();
        while let Some(ev) = run.events.recv().await {
            received.push(ev);
        }

        assert_eq!(
            received,
            vec![
                RunEvent::SessionId("right-sid".to_string()),
                RunEvent::Part(Part::Text {
                    text: "ok".to_string(),
                }),
                RunEvent::Done(RunDone::completed(None)),
            ]
        );
    }

    /// モデル一覧取得で偽 CLI が同じプロセスグループに `sleep 60` を残したまま正常終了しても、
    /// 残存プロセスグループが停止されることを確認する。
    #[tokio::test]
    async fn models_stops_background_descendant_on_normal_exit() {
        let dir = tempfile::tempdir().unwrap();
        let pgid_file = dir.path().join("models-bg.pgid");
        let bg_pid_file = dir.path().join("models-bg.child.pid");
        let script_path = dir.path().join("fake-pi-models-bg.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 IFS= read -r _\n\
                 sh -c 'echo $$ > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; exec sleep 60' sh '{bg}' </dev/null >/dev/null 2>&1 &\n\
                 while [ ! -f '{bg}' ]; do sleep 0.01; done\n\
                 echo $$ > '{pgid}.tmp' && mv '{pgid}.tmp' '{pgid}'\n\
                 printf '%s\\n' '{{\"id\":\"remoru-models\",\"type\":\"response\",\"command\":\"get_available_models\",\"success\":true,\"data\":{{\"models\":[{{\"id\":\"fast\",\"provider\":\"google\",\"reasoning\":false,\"type\":\"chat\"}}]}}}}'\n\
                 exit 0\n",
                bg = bg_pid_file.display(),
                pgid = pgid_file.display(),
            ),
        );

        let models = tokio::time::timeout(
            Duration::from_secs(5),
            PiHarness::with_command(&script_path).models(),
        )
        .await
        .expect("models() がタイムアウトせずに完了するはず")
        .unwrap();

        assert_eq!(
            models,
            vec![AiModel {
                id: "google/fast".to_string(),
                efforts: vec![],
                default_effort: None,
            }]
        );

        let pgid = wait_for_pid_file(&pgid_file, Duration::from_secs(1)).await;
        let still_alive = is_group_alive(pgid);
        if still_alive {
            let _ =
                super::super::process::send_group_signal(pgid, nix::sys::signal::Signal::SIGKILL);
        }
        assert!(
            !still_alive,
            "models() 正常終了後にバックグラウンド子孫（pgid={pgid}）が停止しているはず"
        );
    }

    /// `start` で偽 CLI が同じプロセスグループに `sleep 60` を残したまま正常終了しても、
    /// 残存プロセスグループが停止されることを確認する。
    #[tokio::test]
    async fn start_stops_background_descendant_on_normal_exit() {
        let dir = tempfile::tempdir().unwrap();
        let pgid_file = dir.path().join("start-bg.pgid");
        let bg_pid_file = dir.path().join("start-bg.child.pid");
        let script_path = dir.path().join("fake-pi-start-bg.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 IFS= read -r _\n\
                 IFS= read -r _\n\
                 sh -c 'echo $$ > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; exec sleep 60' sh '{bg}' </dev/null >/dev/null 2>&1 &\n\
                 while [ ! -f '{bg}' ]; do sleep 0.01; done\n\
                 echo $$ > '{pgid}.tmp' && mv '{pgid}.tmp' '{pgid}'\n\
                 printf '%s\\n' '{{\"id\":\"remoru-state\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{{\"sessionId\":\"sid-bg\"}}}}'\n\
                 printf '%s\\n' '{{\"id\":\"remoru-prompt\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true,\"data\":{{\"disposition\":\"started\"}}}}'\n\
                 printf '%s\\n' '{{\"type\":\"message_update\",\"assistantMessageEvent\":{{\"type\":\"text_delta\",\"delta\":\"完了\"}}}}'\n\
                 printf '%s\\n' '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n\
                 exit 0\n",
                bg = bg_pid_file.display(),
                pgid = pgid_file.display(),
            ),
        );

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "バックグラウンド起動テスト".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(ev) = run.events.recv().await {
                received.push(ev);
            }
        })
        .await
        .expect("start() がタイムアウトせずに完了するはず");

        assert_eq!(
            received,
            vec![
                RunEvent::SessionId("sid-bg".to_string()),
                RunEvent::Part(Part::Text {
                    text: "完了".to_string(),
                }),
                RunEvent::Done(RunDone::completed(None)),
            ]
        );

        let pgid = wait_for_pid_file(&pgid_file, Duration::from_secs(1)).await;
        let still_alive = is_group_alive(pgid);
        if still_alive {
            let _ =
                super::super::process::send_group_signal(pgid, nix::sys::signal::Signal::SIGKILL);
        }
        assert!(
            !still_alive,
            "start() 正常終了後にバックグラウンド子孫（pgid={pgid}）が停止しているはず"
        );
    }

    /// `start` の EOF 経路（リーダーが `agent_settled` を出さず終了）でも、
    /// stdout をリダイレクトして残ったバックグラウンドの `sleep 60` が停止されることを確認する。
    #[tokio::test]
    async fn start_stops_background_descendant_on_eof() {
        let dir = tempfile::tempdir().unwrap();
        let pgid_file = dir.path().join("eof-bg.pgid");
        let bg_pid_file = dir.path().join("eof-bg.child.pid");
        let script_path = dir.path().join("fake-pi-eof-bg.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 IFS= read -r _\n\
                 IFS= read -r _\n\
                 sh -c 'echo $$ > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; exec sleep 60' sh '{bg}' </dev/null >/dev/null 2>&1 &\n\
                 while [ ! -f '{bg}' ]; do sleep 0.01; done\n\
                 echo $$ > '{pgid}.tmp' && mv '{pgid}.tmp' '{pgid}'\n\
                 exit 1\n",
                bg = bg_pid_file.display(),
                pgid = pgid_file.display(),
            ),
        );

        let harness = PiHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "dummy/model".to_string(),
                effort: None,
                text: "EOF バックグラウンド起動テスト".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let mut done_events = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(ev) = run.events.recv().await {
                if let RunEvent::Done(done) = ev {
                    done_events.push(done);
                }
            }
        })
        .await
        .expect("EOF 時に速やかにエラー終了するはず");

        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, ChatStatus::Failed);
        assert_eq!(
            done_events[0].error.as_ref().map(|e| e.code),
            Some(ErrorCode::HarnessUnavailable)
        );

        let pgid = wait_for_pid_file(&pgid_file, Duration::from_secs(1)).await;
        let still_alive = is_group_alive(pgid);
        if still_alive {
            let _ =
                super::super::process::send_group_signal(pgid, nix::sys::signal::Signal::SIGKILL);
        }
        assert!(
            !still_alive,
            "EOF 終了後にバックグラウンド子孫（pgid={pgid}）が停止しているはず"
        );
    }

    /// 実機の Pi CLI を使ってモデル一覧・サインイン状態・1 往復の実行を確認する統合テスト。
    /// 外部 API を消費するため既定では `#[ignore]` とし、手動で `-- --ignored` を付けて確認する。
    #[tokio::test]
    #[ignore = "実機の Pi CLI と外部モデル API を呼ぶため手動実行のみ"]
    async fn live_pi_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("sessions");
        std::fs::create_dir_all(&session_dir).unwrap();

        let harness = PiHarness::new().with_extra_args(vec![
            "--no-extensions".to_string(),
            "--no-skills".to_string(),
            "--no-context-files".to_string(),
            "--no-mcp".to_string(),
            "--session-dir".to_string(),
            session_dir.display().to_string(),
        ]);

        let models = harness.models().await.unwrap();
        assert!(!models.is_empty(), "モデル一覧が空ではないはず");

        let statuses = harness.signin_status().await.unwrap();
        assert!(
            statuses.iter().any(|s| s.signed_in),
            "少なくとも 1 プロバイダがサインイン済みのはず"
        );

        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "google/gemini-3.5-flash-lite".to_string(),
                effort: Some("minimal".to_string()),
                text: "こんにちはとだけ返して".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let mut session_id = None;
        let mut text = String::new();
        let mut done_events = Vec::new();

        while let Some(ev) = run.events.recv().await {
            match ev {
                RunEvent::SessionId(sid) => session_id = Some(sid),
                RunEvent::Part(Part::Text { text: chunk }) => text.push_str(&chunk),
                RunEvent::Part(_) => {}
                RunEvent::Done(done) => done_events.push(done),
            }
        }

        assert!(session_id.is_some(), "会話 ID が取れるはず");
        assert!(!text.trim().is_empty(), "本文が返るはず");
        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, ChatStatus::Completed);
        assert!(done_events[0].usage.is_some(), "Usage が取れるはず");
    }

    /// 実機の Pi CLI に対して PTY 経由で `pi auth login anthropic --no-browser` を起動し、
    /// 認証 URL の取得と中断による終了を確認する手動テスト（既存の auth.json は触らない）。
    #[tokio::test]
    #[ignore = "実機の Pi CLI を起動するため手動実行のみ"]
    async fn live_pi_pty_signin_begin_and_abort() {
        let dir = tempfile::tempdir().unwrap();
        let bin = resolve_binary(std::path::Path::new("pi")).unwrap();
        let mut cmd = Command::new(&bin);
        cmd.args(["auth", "login", "anthropic", "--no-browser"])
            .env("PI_CODING_AGENT_DIR", dir.path());

        let (abort_handle, abort_signal) = abort_channel();
        let pending =
            match spawn_pty_signin_process(&mut cmd, Duration::from_secs(15), "Pi", abort_signal)
                .await
                .unwrap()
            {
                SigninBeginOutcome::Pending(p) => p,
                _ => panic!("実機 pi から PendingSignin が返るはず"),
            };

        assert!(
            pending
                .response
                .auth_url
                .starts_with("https://claude.ai/oauth/authorize?"),
            "Anthropic OAuth URL が取れるはず"
        );
        assert_eq!(pending.response.user_code, None);
        assert!(pending.code_input.is_some());

        abort_handle.abort();
        let outcome = tokio::time::timeout(Duration::from_secs(10), pending.completion)
            .await
            .expect("中断後に完了するはず")
            .unwrap();
        assert_eq!(outcome, crate::harness::SigninWaitOutcome::Cancelled);
    }
}
