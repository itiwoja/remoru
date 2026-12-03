//! Claude Code CLI（`claude -p --output-format stream-json ...`）のハーネス実装。
//!
//! 仕様：
//! - `docs/design/03_architecture.md`「技術」の Claude Code・ハーネス共通・ハーネスの中断
//! - `docs/design/01_requirements.md`「チャット（AI）」「AI サインイン」
//! - `docs/design/04_data.md`「パート」
//!
//! stream-json の 1 行 JSON → [`RunEvent`] への変換や `claude auth status --json` の解析は、
//! 子プロセスを起動せずに単体でテストできる純粋な関数・状態機械として切り出している。

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use remoru_protocol::{
    ErrorCode, HarnessKind, Part, ToolState,
    chat::{AiModel, HarnessStatus, Usage},
};
use serde_json::{Map, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{Mutex, mpsc},
};

use super::{
    AbortSignal, Harness, HarnessError, Run, RunDone, RunEvent, RunRequest, SigninBeginOutcome,
    abort_channel,
    io::{drain_stderr, truncate_chars},
    process::{ManagedChild, resolve_binary},
    read_json_object_or_empty, spawn_cli_signin_process, validate_token, write_json_file_0600,
};

/// Claude Code CLI の `--model` に渡せる代表的なエイリアス一覧。
///
/// CLI にモデル一覧を返すサブコマンドが無いため固定の一覧を返す。
const DEFAULT_MODELS: &[&str] = &["opus", "sonnet", "haiku"];

/// Claude Code CLI の `--effort` が受け付ける段階名（`claude --help` の定義順）。
const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// UI 初期選択用の既定 effort 段階。
const DEFAULT_EFFORT: &str = "medium";

/// `claude auth status --json` など単発コマンドのタイムアウト。
const DEFAULT_AUTH_TIMEOUT: Duration = Duration::from_secs(15);

/// 正常完了後に子プロセスの自然終了を待つ時間。
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// ツール summary に載せる文字列の上限文字数。
const MAX_TOOL_SUMMARY_CHARS: usize = 120;

/// イベントチャネルのバッファ長。
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// stream-json の 1 行（改行を除く）の上限バイト数（32 MiB）。
const MAX_STREAM_LINE_BYTES: usize = 32 * 1024 * 1024;

/// `claude auth status --json` の標準出力の上限バイト数（1 MiB）。
const MAX_AUTH_OUTPUT_BYTES: usize = 1024 * 1024;

/// Claude Code CLI を使った [`Harness`] 実装。
#[derive(Debug, Clone)]
pub struct ClaudeCodeHarness {
    command: PathBuf,
    auth_timeout: Duration,
    extra_args: Vec<String>,
    config_dir: Option<PathBuf>,
    settings_file_lock: Arc<Mutex<()>>,
}

impl Default for ClaudeCodeHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCodeHarness {
    /// 既定のコマンド名（`claude`）を PATH から探して使うインスタンスを作る。
    pub fn new() -> Self {
        Self::with_command("claude")
    }

    /// テストや独自配置向けにコマンド名・パスを指定してインスタンスを作る。
    pub fn with_command(command: impl Into<PathBuf>) -> Self {
        Self {
            command: command.into(),
            auth_timeout: DEFAULT_AUTH_TIMEOUT,
            extra_args: Vec::new(),
            config_dir: None,
            settings_file_lock: Arc::new(Mutex::new(())),
        }
    }

    /// 起動時の追加 CLI 引数を設定する（主にテスト用）。
    #[allow(dead_code)]
    pub fn with_extra_args(mut self, args: Vec<String>) -> Self {
        self.extra_args = args;
        self
    }

    /// `claude auth status --json` や認証 URL 取得のタイムアウトを設定する。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_auth_timeout(mut self, timeout: Duration) -> Self {
        self.auth_timeout = timeout;
        self
    }

    /// Claude Code の設定ディレクトリ（`CLAUDE_CONFIG_DIR`）を明示指定する（主にテスト用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_config_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config_dir = Some(dir.into());
        self
    }

    /// Claude Code の `settings.json` のパスを解決する（明示指定 → `CLAUDE_CONFIG_DIR` → `~/.claude/settings.json`）。
    fn resolve_settings_path(&self) -> Result<PathBuf, HarnessError> {
        if let Some(dir) = &self.config_dir {
            return Ok(dir.join("settings.json"));
        }
        if let Some(env_dir) = std::env::var_os("CLAUDE_CONFIG_DIR")
            && !env_dir.is_empty()
        {
            return Ok(PathBuf::from(env_dir).join("settings.json"));
        }
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                HarnessError::Io(std::io::Error::other(
                    "ホームディレクトリ（HOME）を特定できませんでした",
                ))
            })?;
        Ok(PathBuf::from(home).join(".claude/settings.json"))
    }

    /// `claude auth status --json` を実行して標準出力の本文と終了状態を取る。
    async fn query_auth_status_raw(&self) -> Result<(String, String), HarnessError> {
        let bin = resolve_binary(&self.command)?;

        let mut cmd = Command::new(&bin);
        cmd.args(["auth", "status", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &self.config_dir {
            cmd.env("CLAUDE_CONFIG_DIR", dir);
        }

        let mut child = ManagedChild::spawn_in_process_group(&mut cmd)?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| HarnessError::Protocol("標準出力の取得に失敗しました".to_string()))?;
        let stderr_task = tokio::spawn(drain_stderr(child.take_stderr()));

        let read_result = tokio::time::timeout(
            self.auth_timeout,
            read_bounded_utf8(stdout, MAX_AUTH_OUTPUT_BYTES),
        )
        .await;

        match &read_result {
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

        match read_result {
            Ok(Ok(body)) => Ok((body, stderr_tail)),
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
                "claude auth status の応答がタイムアウトしました".to_string(),
            )),
        }
    }
}

#[async_trait]
impl Harness for ClaudeCodeHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::ClaudeCode
    }

    async fn models(&self) -> Result<Vec<AiModel>, HarnessError> {
        // CLI が使えない環境では実行時と同じく HarnessUnavailable を返す
        let _bin = resolve_binary(&self.command)?;
        Ok(default_claude_models())
    }

    async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError> {
        let (stdout, stderr_tail) = self.query_auth_status_raw().await?;
        let signed_in = parse_auth_status_json(&stdout).map_err(|err| {
            if !stderr_tail.is_empty() {
                HarnessError::Protocol(format!("{err}（stderr: {stderr_tail}）"))
            } else {
                err
            }
        })?;

        Ok(vec![HarnessStatus {
            harness: HarnessKind::ClaudeCode,
            provider: None,
            signed_in,
        }])
    }

    async fn signin_begin(
        &self,
        _provider: Option<&str>,
        mut abort: AbortSignal,
    ) -> Result<SigninBeginOutcome, HarnessError> {
        if abort.is_aborted() {
            return Ok(SigninBeginOutcome::Cancelled);
        }

        let statuses = tokio::select! {
            biased;
            () = abort.cancelled() => return Ok(SigninBeginOutcome::Cancelled),
            res = self.signin_status() => res?,
        };
        if statuses.iter().any(|s| s.signed_in) {
            return Ok(SigninBeginOutcome::AlreadySignedIn);
        }

        if abort.is_aborted() {
            return Ok(SigninBeginOutcome::Cancelled);
        }

        let bin = resolve_binary(&self.command)?;
        let mut cmd = Command::new(&bin);
        cmd.args(["auth", "login"]).env("BROWSER", "/bin/true");
        if let Some(dir) = &self.config_dir {
            cmd.env("CLAUDE_CONFIG_DIR", dir);
        }

        spawn_cli_signin_process(&mut cmd, self.auth_timeout, "Claude Code", abort).await
    }

    async fn signin_token(&self, _provider: Option<&str>, token: &str) -> Result<(), HarnessError> {
        let token = validate_token(token)?.to_string();
        let _bin = resolve_binary(&self.command)?;
        let settings_path = self.resolve_settings_path()?;

        // `claude setup-token` 形式の OAuth トークンと Anthropic API キーを判別して
        // Claude Code が認識する `~/.claude/settings.json` の `env` へ登録する。
        let env_key = if token.starts_with("sk-ant-oat") {
            "CLAUDE_CODE_OAUTH_TOKEN"
        } else {
            "ANTHROPIC_API_KEY"
        };

        let _guard = self.settings_file_lock.lock().await;
        tokio::task::spawn_blocking(move || -> Result<(), HarnessError> {
            let mut root = read_json_object_or_empty(&settings_path)?;
            let env_obj = match root.get_mut("env") {
                Some(Value::Object(map)) => map,
                Some(_) => {
                    return Err(HarnessError::Protocol(
                        "settings.json の env フィールドが JSON オブジェクトではありません"
                            .to_string(),
                    ));
                }
                None => {
                    root.insert("env".to_string(), Value::Object(Map::new()));
                    match root.get_mut("env") {
                        Some(Value::Object(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };
            env_obj.insert(env_key.to_string(), Value::String(token));
            write_json_file_0600(&settings_path, &Value::Object(root))
        })
        .await
        .map_err(|err| {
            HarnessError::Io(std::io::Error::other(format!(
                "Claude Code の設定ファイル書き込みタスクが失敗しました: {err}"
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

        tokio::spawn(run_claude_loop(
            child,
            req.cwd,
            req.text,
            event_tx,
            abort_signal,
        ));

        Ok(Run::new(event_rx, abort_handle))
    }
}

/// Claude Code の固定モデル一覧と effort 段階を返す。
pub fn default_claude_models() -> Vec<AiModel> {
    let efforts: Vec<String> = EFFORT_LEVELS.iter().map(|s| (*s).to_string()).collect();
    DEFAULT_MODELS
        .iter()
        .map(|&id| AiModel {
            id: id.to_string(),
            efforts: efforts.clone(),
            default_effort: Some(DEFAULT_EFFORT.to_string()),
        })
        .collect()
}

/// `claude -p` に渡す CLI 引数を組み立てる。
///
/// プロンプト本文は引数解釈のずれ（`-` で始まる本文や長文）を避けるため、
/// 引数には入れず標準入力から渡す。
pub fn build_run_args(req: &RunRequest) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--include-partial-messages".to_string(),
        "--permission-mode".to_string(),
        "bypassPermissions".to_string(),
    ];

    if !req.model.is_empty() {
        args.push("--model".to_string());
        args.push(req.model.clone());
    }

    if let Some(effort) = req.effort.as_deref()
        && !effort.is_empty()
    {
        args.push("--effort".to_string());
        args.push(effort.to_string());
    }

    if let Some(session_id) = req.session_id.as_deref()
        && !session_id.is_empty()
    {
        args.push("--resume".to_string());
        args.push(session_id.to_string());
    }

    args
}

/// `claude auth status --json` の出力からサインイン済みかどうかを取り出す。
///
/// 未ログイン時は CLI が終了コード 1 で `{"loggedIn": false, ...}` を返すため、
/// 終了コードではなく JSON の `loggedIn` で判定する。
pub fn parse_auth_status_json(raw: &str) -> Result<bool, HarnessError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HarnessError::Protocol(
            "claude auth status の出力が空です".to_string(),
        ));
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|err| {
        HarnessError::Protocol(format!(
            "claude auth status の JSON 解析に失敗しました: {err}"
        ))
    })?;
    val.get("loggedIn").and_then(Value::as_bool).ok_or_else(|| {
        HarnessError::Protocol(
            "claude auth status の応答に loggedIn フィールドがありません".to_string(),
        )
    })
}

/// 1 行の stream-json を解析した結果。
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

/// Claude Code の `stream-json` stdout 行列を [`RunEvent`] に変換する純粋な状態機械。
#[derive(Debug)]
pub struct ClaudeEventParser {
    cwd: Option<PathBuf>,
    session_id_emitted: bool,
    tool_calls: HashMap<String, ToolCallMeta>,
    current_stream_message_id: Option<String>,
    current_stream_block_index: Option<usize>,
    assistant_messages: HashMap<String, AssistantMessageState>,
    anonymous_partial_blocks: HashSet<usize>,
    stream_input_tokens: u64,
    stream_output_tokens: u64,
    has_stream_usage: bool,
    final_usage: Option<Usage>,
    last_assistant_error: Option<String>,
}

impl Default for ClaudeEventParser {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Default)]
struct AssistantMessageState {
    partial_text_blocks: HashSet<usize>,
    next_block_index: usize,
}

#[derive(Debug, Clone)]
struct ToolCallMeta {
    name: String,
    summary: String,
    file_path: Option<String>,
}

impl ClaudeEventParser {
    /// 作業ディレクトリ未指定のパーサ状態を作る（`system/init` の `cwd` が届いたら自動で採用する）。
    pub fn new() -> Self {
        Self {
            cwd: None,
            session_id_emitted: false,
            tool_calls: HashMap::new(),
            current_stream_message_id: None,
            current_stream_block_index: None,
            assistant_messages: HashMap::new(),
            anonymous_partial_blocks: HashSet::new(),
            stream_input_tokens: 0,
            stream_output_tokens: 0,
            has_stream_usage: false,
            final_usage: None,
            last_assistant_error: None,
        }
    }

    /// 初期の作業ディレクトリを指定してパーサ状態を作る。
    pub fn with_cwd(cwd: impl Into<PathBuf>) -> Self {
        let mut parser = Self::new();
        parser.cwd = Some(cwd.into());
        parser
    }

    /// これまでに取得できたトークン使用量を返す（未取得なら `None`）。
    ///
    /// `result` レコードを受け取った後はその合算値を優先し、
    /// 中断などで `result` 前に止まった場合は `stream_event` からの集計値を返す。
    pub fn usage(&self) -> Option<Usage> {
        if let Some(usage) = &self.final_usage {
            return Some(usage.clone());
        }
        self.has_stream_usage.then_some(Usage {
            input: self.stream_input_tokens,
            output: self.stream_output_tokens,
        })
    }

    /// stream-json の stdout 1 行（改行なし）を受け取り、発生したイベントと終了判定を返す。
    pub fn feed_line(&mut self, line: &str) -> Result<ParsedLine, HarnessError> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(ParsedLine::empty());
        }

        let val: Value = serde_json::from_str(trimmed).map_err(|err| {
            HarnessError::Protocol(format!("stream-json の JSON 解析に失敗しました: {err}"))
        })?;

        let record_type = val.get("type").and_then(Value::as_str).ok_or_else(|| {
            HarnessError::Protocol("stream-json レコードに type がありません".to_string())
        })?;

        match record_type {
            "system" => Ok(self.handle_system(&val)),
            "stream_event" => Ok(self.handle_stream_event(&val)),
            "assistant" => Ok(self.handle_assistant(&val)),
            "user" => Ok(self.handle_user(&val)),
            "result" => Ok(self.handle_result(&val)),
            _ => Ok(ParsedLine::empty()),
        }
    }

    /// `result` を受け取る前に stdout が EOF になった場合の終了結果を作る。
    pub fn finish_on_eof(&self, exit_status: Option<ExitStatus>, stderr_tail: &str) -> RunDone {
        let base = match exit_status {
            Some(status) => {
                format!("Claude Code プロセスが応答完了前に終了しました（{status}）")
            }
            None => "Claude Code プロセスが応答完了前に終了しました".to_string(),
        };
        let message = if stderr_tail.is_empty() {
            base
        } else {
            format!("{base}: {stderr_tail}")
        };
        RunDone::failed(ErrorCode::HarnessUnavailable, message, self.usage())
    }

    fn handle_system(&mut self, val: &Value) -> ParsedLine {
        if val.get("subtype").and_then(Value::as_str) != Some("init") {
            return ParsedLine::empty();
        }

        if let Some(cwd) = val.get("cwd").and_then(Value::as_str)
            && !cwd.is_empty()
        {
            self.cwd = Some(PathBuf::from(cwd));
        }

        let mut out = ParsedLine::empty();
        if let Some(ev) = self.maybe_emit_session_id(val) {
            out.events.push(ev);
        }
        out
    }

    fn handle_stream_event(&mut self, val: &Value) -> ParsedLine {
        // サブエージェント内部のイベントは親の本文に混ぜない
        if has_parent_tool_use_id(val) {
            return ParsedLine::empty();
        }

        let Some(event) = val.get("event") else {
            return ParsedLine::empty();
        };
        let Some(event_type) = event.get("type").and_then(Value::as_str) else {
            return ParsedLine::empty();
        };

        // `message_start` を経由しない入力でも `api_message_id` があればメッセージ単位をそろえる
        if event_type != "message_stop"
            && let Some(api_msg_id) = val
                .get("api_message_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            && self.current_stream_message_id.as_deref() != Some(api_msg_id)
        {
            self.current_stream_message_id = Some(api_msg_id.to_string());
            self.current_stream_block_index = None;
        }

        match event_type {
            "message_start" => {
                let msg_id = event
                    .get("message")
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        val.get("api_message_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    });
                self.current_stream_message_id = msg_id.map(str::to_string);
                self.current_stream_block_index = None;
                self.anonymous_partial_blocks.clear();
                ParsedLine::empty()
            }
            "content_block_start" => {
                if let Some(index) = event.get("index").and_then(Value::as_u64) {
                    self.current_stream_block_index = Some(index as usize);
                }
                ParsedLine::empty()
            }
            "content_block_delta" => {
                let block_index = event
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|i| i as usize);
                if let Some(index) = block_index {
                    self.current_stream_block_index = Some(index);
                }
                let Some(delta) = event.get("delta") else {
                    return ParsedLine::empty();
                };
                if delta.get("type").and_then(Value::as_str) != Some("text_delta") {
                    return ParsedLine::empty();
                }
                let text = delta.get("text").and_then(Value::as_str).unwrap_or("");
                if text.is_empty() {
                    return ParsedLine::empty();
                }
                let idx = block_index.or(self.current_stream_block_index).unwrap_or(0);
                if let Some(msg_id) = &self.current_stream_message_id {
                    self.assistant_messages
                        .entry(msg_id.clone())
                        .or_default()
                        .partial_text_blocks
                        .insert(idx);
                } else {
                    self.anonymous_partial_blocks.insert(idx);
                }
                ParsedLine {
                    events: vec![RunEvent::Part(Part::Text {
                        text: text.to_string(),
                    })],
                    done: None,
                }
            }
            "message_delta" => {
                if let Some(usage) = event.get("usage").and_then(extract_usage) {
                    self.stream_input_tokens = self.stream_input_tokens.saturating_add(usage.input);
                    self.stream_output_tokens =
                        self.stream_output_tokens.saturating_add(usage.output);
                    self.has_stream_usage = true;
                }
                ParsedLine::empty()
            }
            "message_stop" => {
                self.current_stream_message_id = None;
                self.current_stream_block_index = None;
                self.anonymous_partial_blocks.clear();
                ParsedLine::empty()
            }
            _ => ParsedLine::empty(),
        }
    }

    fn handle_assistant(&mut self, val: &Value) -> ParsedLine {
        if has_parent_tool_use_id(val) {
            return ParsedLine::empty();
        }

        let is_error_message = val
            .get("is_api_error_message")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || val.get("error").is_some_and(|e| !e.is_null());

        let Some(message) = val.get("message") else {
            return ParsedLine::empty();
        };
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            return ParsedLine::empty();
        };

        if is_error_message {
            let err_text: String = content
                .iter()
                .filter_map(|b| {
                    (b.get("type").and_then(Value::as_str) == Some("text"))
                        .then(|| b.get("text").and_then(Value::as_str))
                        .flatten()
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !err_text.trim().is_empty() {
                self.last_assistant_error = Some(err_text.trim().to_string());
            } else if let Some(err_code) = val.get("error").and_then(Value::as_str)
                && !err_code.is_empty()
            {
                self.last_assistant_error = Some(err_code.to_string());
            }
            return ParsedLine::empty();
        }

        let message_id = message
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        // Claude Code 実機は同一 message.id のブロックごとに 1 要素の assistant を送るため、
        // これまでに受けたブロック数と現在ストリーム中の index からブロック位置をそろえる。
        let base_block_index = if let Some(msg_id) = message_id {
            let next_idx = self
                .assistant_messages
                .get(msg_id)
                .map_or(0, |state| state.next_block_index);
            if content.len() == 1
                && self.current_stream_message_id.as_deref() == Some(msg_id)
                && let Some(cur_idx) = self.current_stream_block_index
            {
                cur_idx.max(next_idx)
            } else {
                next_idx
            }
        } else {
            0
        };

        // `text` ブロックは partial の `text_delta` が 1 つも出なかったブロックだけここで補完する。
        // ツール使用（`tool_use` ブロック）は Running として出す。
        let mut events = Vec::new();
        for (local_idx, block) in content.iter().enumerate() {
            let block_idx = base_block_index.saturating_add(local_idx);
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let already_streamed = match message_id {
                        Some(msg_id) => {
                            self.assistant_messages
                                .get(msg_id)
                                .is_some_and(|state| state.partial_text_blocks.contains(&block_idx))
                                || self.anonymous_partial_blocks.remove(&block_idx)
                        }
                        None => self.anonymous_partial_blocks.remove(&block_idx),
                    };
                    if already_streamed {
                        continue;
                    }
                    let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                    if !text.is_empty() {
                        events.push(RunEvent::Part(Part::Text {
                            text: text.to_string(),
                        }));
                    }
                }
                Some("tool_use") => {
                    let tool_id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let input = block.get("input");

                    if !tool_id.is_empty() && self.tool_calls.contains_key(&tool_id) {
                        continue;
                    }

                    let file_path = extract_file_path_from_input(input);
                    let summary = summarize_tool_input(input, self.cwd.as_deref());

                    if !tool_id.is_empty() {
                        self.tool_calls.insert(
                            tool_id.clone(),
                            ToolCallMeta {
                                name: name.clone(),
                                summary: summary.clone(),
                                file_path,
                            },
                        );
                    }

                    events.push(RunEvent::Part(Part::Tool {
                        tool_id,
                        name,
                        summary,
                        state: ToolState::Running,
                    }));
                }
                _ => {}
            }
        }

        if let Some(msg_id) = message_id {
            let next_idx = base_block_index.saturating_add(content.len());
            self.assistant_messages
                .entry(msg_id.to_string())
                .or_default()
                .next_block_index = next_idx;
        }

        ParsedLine { events, done: None }
    }

    fn handle_user(&mut self, val: &Value) -> ParsedLine {
        if has_parent_tool_use_id(val) {
            return ParsedLine::empty();
        }

        let Some(content) = val
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        else {
            return ParsedLine::empty();
        };

        let tool_results: Vec<&Value> = content
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            .collect();
        if tool_results.is_empty() {
            return ParsedLine::empty();
        }

        let is_single_result = tool_results.len() == 1;
        let tool_use_result = val.get("tool_use_result");
        let mut events = Vec::new();

        for block in tool_results {
            let tool_id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let meta = self.tool_calls.remove(&tool_id);
            let name = meta.as_ref().map(|m| m.name.clone()).unwrap_or_default();
            let summary = meta.as_ref().map(|m| m.summary.clone()).unwrap_or_default();
            let state = if is_error {
                ToolState::Failed
            } else {
                ToolState::Done
            };

            events.push(RunEvent::Part(Part::Tool {
                tool_id,
                name,
                summary,
                state,
            }));

            if !is_error
                && let Some(file_edit) = extract_file_edit(
                    tool_use_result,
                    meta.as_ref(),
                    is_single_result,
                    self.cwd.as_deref(),
                )
            {
                events.push(RunEvent::Part(file_edit));
            }
        }

        ParsedLine { events, done: None }
    }

    fn handle_result(&mut self, val: &Value) -> ParsedLine {
        let mut events = Vec::new();
        if let Some(ev) = self.maybe_emit_session_id(val) {
            events.push(ev);
        }

        if let Some(usage) = val.get("usage").and_then(extract_usage) {
            self.final_usage = Some(usage);
        }

        let is_error = val
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let subtype = val.get("subtype").and_then(Value::as_str).unwrap_or("");
        let is_failure = is_error || (!subtype.is_empty() && subtype != "success");

        let done = if is_failure {
            let message = extract_result_error_message(val, self.last_assistant_error.as_deref());
            RunDone::failed(ErrorCode::HarnessUnavailable, message, self.usage())
        } else {
            RunDone::completed(self.usage())
        };

        ParsedLine {
            events,
            done: Some(done),
        }
    }

    fn maybe_emit_session_id(&mut self, val: &Value) -> Option<RunEvent> {
        if self.session_id_emitted {
            return None;
        }
        let sid = val.get("session_id").and_then(Value::as_str)?;
        if sid.is_empty() {
            return None;
        }
        self.session_id_emitted = true;
        Some(RunEvent::SessionId(sid.to_string()))
    }
}

fn has_parent_tool_use_id(val: &Value) -> bool {
    val.get("parent_tool_use_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

/// Anthropic API / Claude Code の `usage` オブジェクトから [`Usage`] を取り出す。
///
/// Claude API の `input_tokens` は非キャッシュ分のみを指すため、
/// `cache_creation_input_tokens` と `cache_read_input_tokens` を合算して総入力トークン数にする。
fn extract_usage(usage: &Value) -> Option<Usage> {
    let input_base = usage.get("input_tokens").and_then(Value::as_u64)?;
    let output = usage.get("output_tokens").and_then(Value::as_u64)?;
    let cache_creation = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    Some(Usage {
        input: input_base
            .saturating_add(cache_creation)
            .saturating_add(cache_read),
        output,
    })
}

fn extract_result_error_message(val: &Value, fallback_assistant_error: Option<&str>) -> String {
    if let Some(result) = val.get("result").and_then(Value::as_str)
        && !result.trim().is_empty()
    {
        return result.trim().to_string();
    }

    if let Some(errors) = val.get("errors").and_then(Value::as_array) {
        let joined: Vec<&str> = errors
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !joined.is_empty() {
            return joined.join("; ");
        }
    }

    if let Some(msg) = fallback_assistant_error
        && !msg.trim().is_empty()
    {
        return msg.trim().to_string();
    }

    if let Some(subtype) = val.get("subtype").and_then(Value::as_str)
        && !subtype.is_empty()
        && subtype != "success"
    {
        return format!("Claude Code の実行が失敗しました（{subtype}）");
    }

    "Claude Code の実行がエラーで終了しました".to_string()
}

/// `user` レコードの `tool_use_result` から [`Part::FileEdit`] を組み立てる。
///
/// 増減行数を確実に算出できる次のケースだけ `Part::FileEdit` を返す：
/// 1. `structuredPatch`（ハンク配列）が非空のとき（`Edit`・`MultiEdit`・既存ファイル上書きの `Write` 等）
/// 2. `type == "create"` かつ `originalFile` が `null` で `content` が文字列のとき（新規ファイル作成の `Write`）
fn extract_file_edit(
    tool_use_result: Option<&Value>,
    meta: Option<&ToolCallMeta>,
    is_single_result: bool,
    cwd: Option<&Path>,
) -> Option<Part> {
    let result_obj = tool_use_result.and_then(Value::as_object)?;

    let result_path = result_obj
        .get("filePath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    // 複数 tool_result が同一 user 行にある場合は、filePath が一致するツールにだけ紐づける
    if !is_single_result {
        let meta_path = meta.and_then(|m| m.file_path.as_deref());
        if result_path.is_none() || result_path != meta_path {
            return None;
        }
    }

    let raw_path = result_path.or_else(|| meta.and_then(|m| m.file_path.as_deref()))?;
    let path = normalize_display_path(raw_path, cwd);

    if let Some(hunks) = result_obj.get("structuredPatch").and_then(Value::as_array)
        && !hunks.is_empty()
    {
        let (added, removed) = count_structured_patch_lines(hunks);
        return Some(Part::FileEdit {
            path,
            added,
            removed,
        });
    }

    let is_create = result_obj.get("type").and_then(Value::as_str) == Some("create")
        && result_obj.get("originalFile").is_none_or(Value::is_null);
    if is_create && let Some(content) = result_obj.get("content").and_then(Value::as_str) {
        let added = count_text_lines(content);
        return Some(Part::FileEdit {
            path,
            added,
            removed: 0,
        });
    }

    None
}

/// Claude Code の `tool_use_result.structuredPatch`（ハンク配列）から追加・削除行数を数える。
pub fn count_structured_patch_lines(hunks: &[Value]) -> (u64, u64) {
    let mut added = 0u64;
    let mut removed = 0u64;

    for hunk in hunks {
        let Some(lines) = hunk.get("lines").and_then(Value::as_array) else {
            continue;
        };
        for line in lines.iter().filter_map(Value::as_str) {
            if line.starts_with('+') {
                added = added.saturating_add(1);
            } else if line.starts_with('-') {
                removed = removed.saturating_add(1);
            }
        }
    }

    (added, removed)
}

/// テキスト内容の行数を数える（空文字は 0 行、末尾改行ありの 1 行は 1 行）。
pub fn count_text_lines(content: &str) -> u64 {
    content.lines().count() as u64
}

fn extract_file_path_from_input(input: Option<&Value>) -> Option<String> {
    let obj = input.and_then(Value::as_object)?;
    for key in ["file_path", "path", "notebook_path"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str)
            && !val.is_empty()
        {
            return Some(val.to_string());
        }
    }
    None
}

fn summarize_tool_input(input: Option<&Value>, cwd: Option<&Path>) -> String {
    let Some(obj) = input.and_then(Value::as_object) else {
        return String::new();
    };
    for key in ["file_path", "path", "notebook_path"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str)
            && !val.trim().is_empty()
        {
            let normalized = normalize_display_path(val.trim(), cwd);
            return truncate_chars(&normalized, MAX_TOOL_SUMMARY_CHARS);
        }
    }
    for key in ["command", "pattern", "query", "url", "description"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str)
            && !val.trim().is_empty()
        {
            return truncate_chars(val.trim(), MAX_TOOL_SUMMARY_CHARS);
        }
    }
    String::new()
}

/// ワークツリー配下の絶対パスなら相対パスに直し、そうでなければそのまま返す。
fn normalize_display_path(raw: &str, cwd: Option<&Path>) -> String {
    if let Some(base) = cwd
        && let Ok(rel) = Path::new(raw).strip_prefix(base)
        && !rel.as_os_str().is_empty()
    {
        return rel.to_string_lossy().into_owned();
    }
    raw.to_string()
}

/// 実行タスク本体。どんな終わり方でも必ず最後に `RunEvent::Done` を 1 回だけ送る。
async fn run_claude_loop(
    mut child: ManagedChild,
    cwd: PathBuf,
    prompt_text: String,
    event_tx: mpsc::Sender<RunEvent>,
    mut abort_signal: AbortSignal,
) {
    let done =
        drive_claude_process(&mut child, cwd, prompt_text, &event_tx, &mut abort_signal).await;
    let _ = event_tx.send(RunEvent::Done(done)).await;
}

async fn drive_claude_process(
    child: &mut ManagedChild,
    cwd: PathBuf,
    prompt_text: String,
    event_tx: &mpsc::Sender<RunEvent>,
    abort_signal: &mut AbortSignal,
) -> RunDone {
    let mut parser = ClaudeEventParser::with_cwd(cwd);

    let Some(stdin) = child.take_stdin() else {
        let _ = child.terminate().await;
        return RunDone::failed(
            ErrorCode::HarnessUnavailable,
            "Claude Code の標準入力を取得できませんでした",
            None,
        );
    };
    let Some(stdout) = child.take_stdout() else {
        drop(stdin);
        let _ = child.terminate().await;
        return RunDone::failed(
            ErrorCode::HarnessUnavailable,
            "Claude Code の標準出力を取得できませんでした",
            None,
        );
    };
    let stderr_task = tokio::spawn(drain_stderr(child.take_stderr()));

    // すでに中断済み、または受信側が消えていれば書き込まず即停止する
    if abort_signal.is_aborted() || event_tx.is_closed() {
        drop(stdin);
        drop(stdout);
        let _ = child.terminate().await;
        stderr_task.abort();
        return RunDone::aborted(None);
    }

    // 双方向パイプの詰まりによるデッドロックを防ぐため、stdin 書き込みは stdout 読み取りと並行して行う。
    // `claude -p` は stdin が EOF になるまでプロンプトを読むため、書き込み完了後に必ず閉じる。
    let stdin_task = tokio::spawn(write_prompt_and_close(stdin, prompt_text));

    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();

    loop {
        let line_result = tokio::select! {
            biased;
            () = abort_signal.cancelled() => {
                drop(reader);
                stop_stdin_task(stdin_task).await;
                let _ = child.terminate().await;
                stderr_task.abort();
                return RunDone::aborted(parser.usage());
            }
            () = event_tx.closed() => {
                drop(reader);
                stop_stdin_task(stdin_task).await;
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
                            stop_stdin_task(stdin_task).await;
                            let _ = child.terminate().await;
                            stderr_task.abort();
                            return RunDone::aborted(parser.usage());
                        }
                    }
                    if let Some(done) = parsed.done {
                        drop(reader);
                        stop_stdin_task(stdin_task).await;
                        let _ = shutdown_child(child).await;
                        stderr_task.abort();
                        return done;
                    }
                }
                Err(err) => {
                    drop(reader);
                    stop_stdin_task(stdin_task).await;
                    let _ = child.terminate().await;
                    stderr_task.abort();
                    return RunDone::failed(err.error_code(), err.to_string(), parser.usage());
                }
            },
            Ok(None) => {
                drop(reader);
                stop_stdin_task(stdin_task).await;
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
                stop_stdin_task(stdin_task).await;
                let _ = child.terminate().await;
                stderr_task.abort();
                return RunDone::failed(err.error_code(), err.to_string(), parser.usage());
            }
        }
    }
}

/// プロンプト本文を標準入力へすべて書き込み、EOF を伝えるため `stdin` を閉じる。
async fn write_prompt_and_close(mut stdin: tokio::process::ChildStdin, prompt_text: String) {
    if let Err(err) = stdin.write_all(prompt_text.as_bytes()).await {
        // BrokenPipe などは子プロセスが早期終了した可能性があるため、stdout 読み取り側へ任せる
        tracing::debug!(error = %err, "Claude Code の標準入力への書き込みでエラー");
        return;
    }
    if let Err(err) = stdin.shutdown().await {
        tracing::debug!(error = %err, "Claude Code の標準入力のクローズでエラー");
    }
}

/// stdin 書き込みタスクを停止し、保持している `ChildStdin` を確実に解放する。
async fn stop_stdin_task(stdin_task: tokio::task::JoinHandle<()>) {
    stdin_task.abort();
    let _ = stdin_task.await;
}

/// 上限バイト数付きで UTF-8 の出力を最後まで読む（`claude auth status --json` 用）。
async fn read_bounded_utf8<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> Result<String, HarnessError> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = reader.read(&mut chunk).await.map_err(HarnessError::Io)?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > max_bytes {
            return Err(HarnessError::Protocol(format!(
                "コマンド出力が上限（{max_bytes} バイト）を超えました"
            )));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(out).map_err(|err| {
        HarnessError::Protocol(format!("コマンド出力が UTF-8 ではありません: {err}"))
    })
}

/// LF (`0x0A`) のみを区切りとして 1 行読み込む（U+2028 / U+2029 では分割しない）。
///
/// 1 行が [`MAX_STREAM_LINE_BYTES`] を超えた場合は [`HarnessError::Protocol`] を返す。
async fn read_json_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
) -> Result<Option<String>, HarnessError> {
    read_json_line_with_limit(reader, buf, MAX_STREAM_LINE_BYTES).await
}

/// [`read_json_line`] の上限を指定できる版（エラー文言は stream-json 向け）。
async fn read_json_line_with_limit<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<Option<String>, HarnessError> {
    super::io::read_json_line_with_limit(reader, buf, max_bytes, "stream-json").await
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
    use serde_json::json;

    const FIXTURE_TEXT_ONLY: &str =
        include_str!("../../tests/fixtures/claude_code/text_only.jsonl");
    const FIXTURE_TOOL_AND_EDIT: &str =
        include_str!("../../tests/fixtures/claude_code/tool_and_edit.jsonl");
    const FIXTURE_RESUME: &str = include_str!("../../tests/fixtures/claude_code/resume.jsonl");
    const FIXTURE_ERROR_MODEL: &str =
        include_str!("../../tests/fixtures/claude_code/error_model.jsonl");

    /// 偽 CLI テストのタイムアウト上限（高負荷時・SIGKILL の 5 秒猶予を含めても落ちない余裕）。
    const FAKE_CLI_TIMEOUT: Duration = Duration::from_secs(25);

    fn replay_fixture(fixture: &str) -> (Vec<RunEvent>, Option<RunDone>) {
        let mut parser = ClaudeEventParser::new();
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
    fn parse_text_only_fixture_without_duplicate_text() {
        let (events, done) = replay_fixture(FIXTURE_TEXT_ONLY);

        assert_eq!(
            events,
            vec![
                RunEvent::SessionId("7850dbbe-2c41-4733-833c-3050340e073c".to_string()),
                RunEvent::Part(Part::Text {
                    text: "こんにちは".to_string(),
                }),
            ]
        );

        let done = done.expect("result で終了が返るはず");
        assert_eq!(done.status, ChatStatus::Completed);
        assert!(done.error.is_none());
        // input_tokens(2) + cache_creation(4356) + cache_read(1559) = 5917, output_tokens = 7
        assert_eq!(
            done.usage,
            Some(Usage {
                input: 5917,
                output: 7,
            })
        );
    }

    #[test]
    fn parse_resume_fixture_streams_text_deltas_and_ignores_thinking() {
        let (events, done) = replay_fixture(FIXTURE_RESUME);

        assert_eq!(
            events,
            vec![
                RunEvent::SessionId("7850dbbe-2c41-4733-833c-3050340e073c".to_string()),
                RunEvent::Part(Part::Text {
                    text: "こ".to_string(),
                }),
                RunEvent::Part(Part::Text {
                    text: "んにちは".to_string(),
                }),
            ]
        );

        let done = done.expect("result で終了が返るはず");
        assert_eq!(done.status, ChatStatus::Completed);
        assert!(done.error.is_none());
        // 2 + 18842 + 9444 = 28288, output = 66
        assert_eq!(
            done.usage,
            Some(Usage {
                input: 28288,
                output: 66,
            })
        );
    }

    #[test]
    fn parse_tool_and_edit_fixture_emits_tools_and_file_edits() {
        let (events, done) = replay_fixture(FIXTURE_TOOL_AND_EDIT);

        assert_eq!(
            events,
            vec![
                RunEvent::SessionId("d739158b-c676-4d69-95be-97cb76ca14d6".to_string()),
                RunEvent::Part(Part::Tool {
                    tool_id: "toolu_01VW2jepDuCMHHTVReqdDXii".to_string(),
                    name: "Write".to_string(),
                    summary: "README.md".to_string(),
                    state: ToolState::Running,
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "toolu_01VW2jepDuCMHHTVReqdDXii".to_string(),
                    name: "Write".to_string(),
                    summary: "README.md".to_string(),
                    state: ToolState::Done,
                }),
                RunEvent::Part(Part::FileEdit {
                    path: "README.md".to_string(),
                    added: 1,
                    removed: 0,
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "toolu_01JGMbvY2U7TsK6LrAeCc4JX".to_string(),
                    name: "Edit".to_string(),
                    summary: "README.md".to_string(),
                    state: ToolState::Running,
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "toolu_01JGMbvY2U7TsK6LrAeCc4JX".to_string(),
                    name: "Edit".to_string(),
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

        let done = done.expect("result で終了が返るはず");
        assert_eq!(done.status, ChatStatus::Completed);
        assert!(done.error.is_none());
        // 6 + 23295 + 70386 = 93687, output = 396
        assert_eq!(
            done.usage,
            Some(Usage {
                input: 93687,
                output: 396,
            })
        );
    }

    #[test]
    fn parse_error_model_fixture_fails_without_emitting_error_as_text() {
        let (events, done) = replay_fixture(FIXTURE_ERROR_MODEL);

        assert_eq!(
            events,
            vec![RunEvent::SessionId(
                "5c90bbcf-e099-405b-a253-9aa1901e01de".to_string()
            )]
        );

        let done = done.expect("result で失敗が返るはず");
        assert_eq!(done.status, ChatStatus::Failed);
        let err = done.error.as_ref().expect("エラー詳細が入るはず");
        assert_eq!(err.code, ErrorCode::HarnessUnavailable);
        assert!(
            err.message.contains("nonexistent-model-xyz"),
            "エラー文言が含まれるはず: {}",
            err.message
        );
    }

    #[test]
    fn parse_failed_tool_result_and_unpatchable_edits() {
        let mut parser = ClaudeEventParser::with_cwd("/tmp/work");

        // 1. 失敗したツールは Failed になり FileEdit を出さない
        let r1 = parser
            .feed_line(
                &json!({
                    "type": "assistant",
                    "message": {
                        "content": [{
                            "type": "tool_use",
                            "id": "toolu_fail",
                            "name": "Edit",
                            "input": { "file_path": "/tmp/work/src/lib.rs" }
                        }]
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(
            r1.events,
            vec![RunEvent::Part(Part::Tool {
                tool_id: "toolu_fail".to_string(),
                name: "Edit".to_string(),
                summary: "src/lib.rs".to_string(),
                state: ToolState::Running,
            })]
        );

        let r2 = parser
            .feed_line(
                &json!({
                    "type": "user",
                    "message": {
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "toolu_fail",
                            "is_error": true,
                            "content": "old_string not found"
                        }]
                    },
                    "tool_use_result": {
                        "filePath": "/tmp/work/src/lib.rs",
                        "structuredPatch": [{ "lines": ["-a", "+b"] }]
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(
            r2.events,
            vec![RunEvent::Part(Part::Tool {
                tool_id: "toolu_fail".to_string(),
                name: "Edit".to_string(),
                summary: "src/lib.rs".to_string(),
                state: ToolState::Failed,
            })]
        );

        // 2. structuredPatch が空で originalFile が非 null の上書きは増減行数が不明なため Tool のみ
        parser
            .feed_line(
                &json!({
                    "type": "assistant",
                    "message": {
                        "content": [{
                            "type": "tool_use",
                            "id": "toolu_overwrite",
                            "name": "Write",
                            "input": { "file_path": "/tmp/work/a.txt", "content": "new\n" }
                        }]
                    }
                })
                .to_string(),
            )
            .unwrap();
        let r3 = parser
            .feed_line(
                &json!({
                    "type": "user",
                    "message": {
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "toolu_overwrite",
                            "content": "ok"
                        }]
                    },
                    "tool_use_result": {
                        "type": "update",
                        "filePath": "/tmp/work/a.txt",
                        "content": "new\n",
                        "originalFile": "old\n",
                        "structuredPatch": []
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(
            r3.events,
            vec![RunEvent::Part(Part::Tool {
                tool_id: "toolu_overwrite".to_string(),
                name: "Write".to_string(),
                summary: "a.txt".to_string(),
                state: ToolState::Done,
            })]
        );

        // 3. MultiEdit の複数ハンクは全ハンク分を合算する
        parser
            .feed_line(
                &json!({
                    "type": "assistant",
                    "message": {
                        "content": [{
                            "type": "tool_use",
                            "id": "toolu_multi",
                            "name": "MultiEdit",
                            "input": { "file_path": "/tmp/work/src/main.rs" }
                        }]
                    }
                })
                .to_string(),
            )
            .unwrap();
        let r4 = parser
            .feed_line(
                &json!({
                    "type": "user",
                    "message": {
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "toolu_multi",
                            "content": "ok"
                        }]
                    },
                    "tool_use_result": {
                        "filePath": "/tmp/work/src/main.rs",
                        "structuredPatch": [
                            { "lines": [" ctx", "-old1", "+new1", "+new2"] },
                            { "lines": ["-old2", "-old3", "+new3"] }
                        ]
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(
            r4.events,
            vec![
                RunEvent::Part(Part::Tool {
                    tool_id: "toolu_multi".to_string(),
                    name: "MultiEdit".to_string(),
                    summary: "src/main.rs".to_string(),
                    state: ToolState::Done,
                }),
                RunEvent::Part(Part::FileEdit {
                    path: "src/main.rs".to_string(),
                    added: 3,
                    removed: 3,
                }),
            ]
        );
    }

    #[test]
    fn parse_result_emits_session_id_fallback_and_errors_array() {
        let mut parser = ClaudeEventParser::new();

        // parent_tool_use_id 付きのサブエージェント出力は無視される
        let sub = parser
            .feed_line(
                &json!({
                    "type": "stream_event",
                    "parent_tool_use_id": "toolu_parent",
                    "event": {
                        "type": "content_block_delta",
                        "delta": { "type": "text_delta", "text": "subagent" }
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert!(sub.events.is_empty());

        // system/init 無しで result だけ来た場合でも session_id と errors が取れる
        let res = parser
            .feed_line(
                &json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "session_id": "sid-only-in-result",
                    "errors": ["権限エラー", "詳細"]
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(
            res.events,
            vec![RunEvent::SessionId("sid-only-in-result".to_string())]
        );
        let done = res.done.unwrap();
        assert_eq!(done.status, ChatStatus::Failed);
        assert_eq!(
            done.error.as_ref().map(|e| (e.code, e.message.as_str())),
            Some((ErrorCode::HarnessUnavailable, "権限エラー; 詳細"))
        );
    }

    #[test]
    fn parse_assistant_text_fallback_when_no_partial_received() {
        let mut parser = ClaudeEventParser::new();

        // サブエージェント（parent_tool_use_id 付き）の assistant 本文は partial なしでも除外する
        let sub = parser
            .feed_line(
                &json!({
                    "type": "assistant",
                    "parent_tool_use_id": "toolu_parent",
                    "message": {
                        "id": "m_sub",
                        "content": [{ "type": "text", "text": "サブエージェント本文" }]
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert!(sub.events.is_empty());

        // partial が一度も届かない assistant の本文は補完して出す（空文字は出さない）
        let r1 = parser
            .feed_line(
                &json!({
                    "type": "assistant",
                    "message": {
                        "id": "m1",
                        "content": [
                            { "type": "text", "text": "回答" },
                            { "type": "text", "text": "" }
                        ]
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(
            r1.events,
            vec![RunEvent::Part(Part::Text {
                text: "回答".to_string(),
            })]
        );

        let r2 = parser
            .feed_line(
                &json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false
                })
                .to_string(),
            )
            .unwrap();
        let done = r2.done.expect("result で完了するはず");
        assert_eq!(done.status, ChatStatus::Completed);
        assert!(done.error.is_none());
    }

    #[test]
    fn parse_assistant_text_deduplicates_partial_and_fills_missing_blocks() {
        let mut parser = ClaudeEventParser::new();

        // ブロック 0 は partial あり、ブロック 1 は partial なし
        parser
            .feed_line(
                &json!({
                    "type": "stream_event",
                    "parent_tool_use_id": null,
                    "event": {
                        "type": "message_start",
                        "message": { "id": "m1" }
                    }
                })
                .to_string(),
            )
            .unwrap();
        parser
            .feed_line(
                &json!({
                    "type": "stream_event",
                    "parent_tool_use_id": null,
                    "event": {
                        "type": "content_block_start",
                        "index": 0,
                        "content_block": { "type": "text", "text": "" }
                    }
                })
                .to_string(),
            )
            .unwrap();

        let mut events = Vec::new();
        for chunk in ["前半1", "前半2"] {
            let parsed = parser
                .feed_line(
                    &json!({
                        "type": "stream_event",
                        "parent_tool_use_id": null,
                        "event": {
                            "type": "content_block_delta",
                            "index": 0,
                            "delta": { "type": "text_delta", "text": chunk }
                        }
                    })
                    .to_string(),
                )
                .unwrap();
            events.extend(parsed.events);
        }
        parser
            .feed_line(
                &json!({
                    "type": "stream_event",
                    "parent_tool_use_id": null,
                    "event": { "type": "content_block_stop", "index": 0 }
                })
                .to_string(),
            )
            .unwrap();

        // assistant ではブロック 0 は重複送出せず、partial がなかったブロック 1 だけ補完する
        let assistant_parsed = parser
            .feed_line(
                &json!({
                    "type": "assistant",
                    "parent_tool_use_id": null,
                    "message": {
                        "id": "m1",
                        "content": [
                            { "type": "text", "text": "前半1前半2" },
                            { "type": "text", "text": "後半" }
                        ]
                    }
                })
                .to_string(),
            )
            .unwrap();
        events.extend(assistant_parsed.events);
        parser
            .feed_line(
                &json!({
                    "type": "stream_event",
                    "parent_tool_use_id": null,
                    "event": { "type": "message_stop" }
                })
                .to_string(),
            )
            .unwrap();

        // 空の text_delta しか届かなかった場合は partial 未送出扱いで assistant から補完される
        parser
            .feed_line(
                &json!({
                    "type": "stream_event",
                    "parent_tool_use_id": null,
                    "event": {
                        "type": "message_start",
                        "message": { "id": "m2" }
                    }
                })
                .to_string(),
            )
            .unwrap();
        let empty_delta = parser
            .feed_line(
                &json!({
                    "type": "stream_event",
                    "parent_tool_use_id": null,
                    "event": {
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": { "type": "text_delta", "text": "" }
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert!(empty_delta.events.is_empty());
        let fallback_after_empty = parser
            .feed_line(
                &json!({
                    "type": "assistant",
                    "parent_tool_use_id": null,
                    "message": {
                        "id": "m2",
                        "content": [{ "type": "text", "text": "空デルタ後の補完" }]
                    }
                })
                .to_string(),
            )
            .unwrap();
        events.extend(fallback_after_empty.events);

        assert_eq!(
            events,
            vec![
                RunEvent::Part(Part::Text {
                    text: "前半1".to_string(),
                }),
                RunEvent::Part(Part::Text {
                    text: "前半2".to_string(),
                }),
                RunEvent::Part(Part::Text {
                    text: "後半".to_string(),
                }),
                RunEvent::Part(Part::Text {
                    text: "空デルタ後の補完".to_string(),
                }),
            ]
        );
    }

    #[test]
    fn parse_multi_turn_tracks_partial_per_message_and_block() {
        let mut parser = ClaudeEventParser::with_cwd("/tmp/work");
        let lines = [
            // ターン 1（m1）: partial あり + tool_use
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": { "type": "message_start", "message": { "id": "m1" } }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": { "type": "text", "text": "" }
                }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": "確認します" }
                }
            }),
            json!({
                "type": "assistant",
                "parent_tool_use_id": null,
                "message": {
                    "id": "m1",
                    "content": [{ "type": "text", "text": "確認します" }]
                }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": { "type": "content_block_stop", "index": 0 }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_start",
                    "index": 1,
                    "content_block": { "type": "tool_use", "id": "tool_1", "name": "Read" }
                }
            }),
            json!({
                "type": "assistant",
                "parent_tool_use_id": null,
                "message": {
                    "id": "m1",
                    "content": [{
                        "type": "tool_use",
                        "id": "tool_1",
                        "name": "Read",
                        "input": { "file_path": "/tmp/work/a.rs" }
                    }]
                }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": { "type": "content_block_stop", "index": 1 }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": { "type": "message_stop" }
            }),
            json!({
                "type": "user",
                "parent_tool_use_id": null,
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "tool_1",
                        "content": "ok"
                    }]
                }
            }),
            // ターン 2（m2）: partial なし（assistant から本文を補完 + tool_use）
            json!({
                "type": "assistant",
                "parent_tool_use_id": null,
                "message": {
                    "id": "m2",
                    "content": [
                        { "type": "text", "text": "続けて確認します" },
                        {
                            "type": "tool_use",
                            "id": "tool_2",
                            "name": "Read",
                            "input": { "file_path": "/tmp/work/b.rs" }
                        }
                    ]
                }
            }),
            json!({
                "type": "user",
                "parent_tool_use_id": null,
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "tool_2",
                        "content": "ok"
                    }]
                }
            }),
            // ターン 3（m3）: partial あり（二重に出さない）
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": { "type": "message_start", "message": { "id": "m3" } }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": "最終" }
                }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": "回答" }
                }
            }),
            json!({
                "type": "assistant",
                "parent_tool_use_id": null,
                "message": {
                    "id": "m3",
                    "content": [{ "type": "text", "text": "最終回答" }]
                }
            }),
            json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": { "type": "message_stop" }
            }),
            json!({
                "type": "result",
                "subtype": "success",
                "is_error": false
            }),
        ];

        let mut events = Vec::new();
        let mut done = None;
        for line in lines {
            let parsed = parser.feed_line(&line.to_string()).unwrap();
            events.extend(parsed.events);
            if let Some(d) = parsed.done {
                done = Some(d);
            }
        }

        assert_eq!(
            events,
            vec![
                RunEvent::Part(Part::Text {
                    text: "確認します".to_string(),
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "tool_1".to_string(),
                    name: "Read".to_string(),
                    summary: "a.rs".to_string(),
                    state: ToolState::Running,
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "tool_1".to_string(),
                    name: "Read".to_string(),
                    summary: "a.rs".to_string(),
                    state: ToolState::Done,
                }),
                RunEvent::Part(Part::Text {
                    text: "続けて確認します".to_string(),
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "tool_2".to_string(),
                    name: "Read".to_string(),
                    summary: "b.rs".to_string(),
                    state: ToolState::Running,
                }),
                RunEvent::Part(Part::Tool {
                    tool_id: "tool_2".to_string(),
                    name: "Read".to_string(),
                    summary: "b.rs".to_string(),
                    state: ToolState::Done,
                }),
                RunEvent::Part(Part::Text {
                    text: "最終".to_string(),
                }),
                RunEvent::Part(Part::Text {
                    text: "回答".to_string(),
                }),
            ]
        );
        assert_eq!(done.unwrap().status, ChatStatus::Completed);
    }

    #[test]
    fn build_run_args_initial_and_resume() {
        let initial = RunRequest {
            cwd: PathBuf::from("/tmp/work"),
            model: "sonnet".to_string(),
            effort: None,
            text: "- プロンプト本文は引数に入れない".to_string(),
            session_id: None,
        };
        assert_eq!(
            build_run_args(&initial),
            vec![
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--permission-mode",
                "bypassPermissions",
                "--model",
                "sonnet",
            ]
        );

        let resumed = RunRequest {
            cwd: PathBuf::from("/tmp/work"),
            model: "opus".to_string(),
            effort: Some("high".to_string()),
            text: "続きをお願い".to_string(),
            session_id: Some("7850dbbe-2c41-4733-833c-3050340e073c".to_string()),
        };
        assert_eq!(
            build_run_args(&resumed),
            vec![
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--permission-mode",
                "bypassPermissions",
                "--model",
                "opus",
                "--effort",
                "high",
                "--resume",
                "7850dbbe-2c41-4733-833c-3050340e073c",
            ]
        );
    }

    #[test]
    fn parse_auth_status_json_handles_logged_in_and_logged_out() {
        assert!(parse_auth_status_json(r#"{"loggedIn":true,"authMethod":"claude.ai"}"#).unwrap());
        assert!(!parse_auth_status_json(r#"{"loggedIn":false,"authMethod":"none"}"#).unwrap());
        assert!(parse_auth_status_json("").is_err());
        assert!(parse_auth_status_json("{}").is_err());
        assert!(parse_auth_status_json("not-json").is_err());
    }

    #[test]
    fn default_models_include_aliases_and_efforts() {
        let models = default_claude_models();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["opus", "sonnet", "haiku"]);
        for m in &models {
            assert_eq!(m.efforts, vec!["low", "medium", "high", "xhigh", "max"]);
            assert_eq!(m.default_effort.as_deref(), Some("medium"));
        }
    }

    #[tokio::test]
    async fn missing_cli_returns_harness_unavailable() {
        let harness = ClaudeCodeHarness::with_command("remoru-nonexistent-claude-binary-xyz");

        let err = harness.models().await.unwrap_err();
        assert!(matches!(err, HarnessError::CliNotFound { .. }));
        assert_eq!(err.error_code(), ErrorCode::HarnessUnavailable);

        let err = harness.signin_status().await.unwrap_err();
        assert!(matches!(err, HarnessError::CliNotFound { .. }));
        assert_eq!(err.error_code(), ErrorCode::HarnessUnavailable);

        let req = RunRequest {
            cwd: PathBuf::from("/tmp"),
            model: "haiku".to_string(),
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
    fn write_executable_script(path: &Path, body: &str) {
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

    #[tokio::test]
    async fn fake_cli_signin_status_handles_logged_in_and_logged_out_exit_code() {
        let dir = tempfile::tempdir().unwrap();

        let signed_in_script = dir.path().join("fake-claude-auth-ok.sh");
        write_executable_script(
            &signed_in_script,
            "#!/bin/sh\nprintf '%s\\n' '{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}'\nexit 0\n",
        );
        let statuses = ClaudeCodeHarness::with_command(&signed_in_script)
            .signin_status()
            .await
            .unwrap();
        assert_eq!(
            statuses,
            vec![HarnessStatus {
                harness: HarnessKind::ClaudeCode,
                provider: None,
                signed_in: true,
            }]
        );

        // 実機同様、未ログイン時は exit 1 で {"loggedIn":false} を返す
        let signed_out_script = dir.path().join("fake-claude-auth-none.sh");
        write_executable_script(
            &signed_out_script,
            "#!/bin/sh\nprintf '%s\\n' '{\"loggedIn\":false,\"authMethod\":\"none\"}'\nexit 1\n",
        );
        let statuses = ClaudeCodeHarness::with_command(&signed_out_script)
            .signin_status()
            .await
            .unwrap();
        assert_eq!(
            statuses,
            vec![HarnessStatus {
                harness: HarnessKind::ClaudeCode,
                provider: None,
                signed_in: false,
            }]
        );
    }

    #[tokio::test]
    async fn fake_cli_passes_prompt_via_stdin_and_streams_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let fixture_path = dir.path().join("tool_and_edit.jsonl");
        std::fs::write(&fixture_path, FIXTURE_TOOL_AND_EDIT).unwrap();
        let stdin_capture = dir.path().join("captured_stdin.txt");
        let args_capture = dir.path().join("captured_args.txt");

        let script_path = dir.path().join("fake-claude-replay.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$@\" > '{args}'\n\
                 cat > '{stdin}'\n\
                 cat '{fixture}'\n",
                args = args_capture.display(),
                stdin = stdin_capture.display(),
                fixture = fixture_path.display(),
            ),
        );

        let prompt = "--flag-like-leading-dash\n2行目のプロンプト";
        let harness = ClaudeCodeHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: Some("low".to_string()),
                text: prompt.to_string(),
                session_id: Some("prev-session-id".to_string()),
            })
            .await
            .unwrap();

        let mut received = Vec::new();
        while let Some(ev) = run.events.recv().await {
            received.push(ev);
        }

        assert_eq!(std::fs::read_to_string(&stdin_capture).unwrap(), prompt);
        let captured_args = std::fs::read_to_string(&args_capture).unwrap();
        assert!(captured_args.contains("--resume\nprev-session-id\n"));
        assert!(!captured_args.contains("--flag-like-leading-dash"));

        let done_count = received
            .iter()
            .filter(|ev| matches!(ev, RunEvent::Done(_)))
            .count();
        assert_eq!(done_count, 1);
        assert!(matches!(
            received.first(),
            Some(RunEvent::SessionId(sid)) if sid == "d739158b-c676-4d69-95be-97cb76ca14d6"
        ));
        assert!(matches!(
            received.last(),
            Some(RunEvent::Done(done)) if done.status == ChatStatus::Completed
        ));
    }

    /// SIGTERM を無視する子プロセスを中断したとき、5 秒後に SIGKILL で止まり
    /// 終了イベントが `Aborted` で 1 回だけ出ることを確認する。
    #[tokio::test]
    async fn abort_sigterm_ignoring_child_kills_after_grace_period() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("ignore-term.pid");
        let script_path = dir.path().join("fake-claude-ignore-term.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 trap '' TERM\n\
                 echo $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\n\
                 sleep 60\n",
                pid = pid_file.display()
            ),
        );

        let harness = ClaudeCodeHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: None,
                text: "待機して".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        // 子プロセスが trap '' TERM を設定し終えるまで待つ
        let _pgid = wait_for_pid_file(&pid_file, FAKE_CLI_TIMEOUT).await;

        let started = tokio::time::Instant::now();
        run.abort();

        let mut done_events = Vec::new();
        tokio::time::timeout(FAKE_CLI_TIMEOUT, async {
            while let Some(ev) = run.events.recv().await {
                if let RunEvent::Done(done) = ev {
                    done_events.push(done);
                }
            }
        })
        .await
        .expect("SIGTERM 無視のときは SIGKILL の猶予後に終了するはず");
        let elapsed = started.elapsed();

        assert_eq!(done_events.len(), 1, "終了イベントは必ず 1 回だけ");
        assert_eq!(done_events[0].status, ChatStatus::Aborted);
        assert!(done_events[0].error.is_none());
        assert!(
            elapsed >= Duration::from_secs(4) && elapsed < FAKE_CLI_TIMEOUT,
            "SIGTERM 無視のときは約 5 秒後に SIGKILL で止まるはず（経過: {elapsed:?}）"
        );
    }

    #[tokio::test]
    async fn malformed_stdout_emits_single_failed_done_event() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("fake-claude-bad-json.sh");
        write_executable_script(&script_path, "#!/bin/sh\necho 'not-json'\n");

        let harness = ClaudeCodeHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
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
        let script_path = dir.path().join("fake-claude-crash.sh");
        write_executable_script(&script_path, "#!/bin/sh\necho 'boom' >&2\nexit 1\n");

        let harness = ClaudeCodeHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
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

    async fn wait_for_pid_file(path: &Path, timeout: Duration) -> nix::unistd::Pid {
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
            if !is_group_alive(pgid) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn abort_works_even_when_event_channel_is_full() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let script_path = dir.path().join("fake-claude-flood.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 echo $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\n\
                 i=0\n\
                 while [ \"$i\" -lt 270 ]; do\n\
                   printf '%s\\n' '{{\"type\":\"stream_event\",\"event\":{{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"a\"}}}},\"parent_tool_use_id\":null}}'\n\
                   i=$((i + 1))\n\
                 done\n\
                 sleep 60\n",
                pid = pid_file.display()
            ),
        );

        let harness = ClaudeCodeHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: None,
                text: "大量出力".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let pgid = wait_for_pid_file(&pid_file, FAKE_CLI_TIMEOUT).await;
        // 固定の待ちではなく、チャネルが実際に満杯になってから中断する
        tokio::time::timeout(FAKE_CLI_TIMEOUT, async {
            while run.events.len() < EVENT_CHANNEL_CAPACITY {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("イベントチャネルが満杯になるはず");

        run.abort();

        assert!(
            wait_for_group_dead(pgid, FAKE_CLI_TIMEOUT).await,
            "チャネル満杯中でも abort() でプロセスグループが停止するはず"
        );

        let mut text_count = 0usize;
        let mut done_events = Vec::new();
        tokio::time::timeout(FAKE_CLI_TIMEOUT, async {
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

    #[tokio::test]
    async fn dropping_run_stops_silent_child_process() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("silent.pid");
        let script_path = dir.path().join("fake-claude-silent.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 cat >/dev/null\n\
                 echo $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\n\
                 sleep 60\n",
                pid = pid_file.display()
            ),
        );

        let harness = ClaudeCodeHarness::with_command(&script_path);
        let run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: None,
                text: "無出力待機".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let pgid = wait_for_pid_file(&pid_file, FAKE_CLI_TIMEOUT).await;
        drop(run);

        assert!(
            wait_for_group_dead(pgid, FAKE_CLI_TIMEOUT).await,
            "Run の drop で無出力の子プロセスグループも停止するはず"
        );
    }

    #[tokio::test]
    async fn large_prompt_and_large_stdout_do_not_deadlock() {
        let dir = tempfile::tempdir().unwrap();
        let big_stdout_path = dir.path().join("big_stdout.jsonl");

        // 16 KiB × 16 行 = 256 KiB（Linux のパイプ容量 64 KiB を大幅に超える）
        let chunk = "x".repeat(16 * 1024);
        let line = json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": {
                    "type": "text_delta",
                    "text": chunk,
                }
            }
        })
        .to_string();
        let mut stdout_body = String::new();
        for _ in 0..16 {
            stdout_body.push_str(&line);
            stdout_body.push('\n');
        }
        std::fs::write(&big_stdout_path, &stdout_body).unwrap();

        let script_path = dir.path().join("fake-claude-duplex.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 cat '{out}'\n\
                 cat >/dev/null\n\
                 printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"sid-duplex\"}}'\n",
                out = big_stdout_path.display()
            ),
        );

        let harness = ClaudeCodeHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: None,
                text: "p".repeat(256 * 1024),
                session_id: None,
            })
            .await
            .unwrap();

        let mut total_text_bytes = 0usize;
        let mut done_events = Vec::new();
        tokio::time::timeout(FAKE_CLI_TIMEOUT, async {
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

    #[tokio::test]
    async fn fake_cli_signin_status_fails_on_invalid_or_oversized_output() {
        let dir = tempfile::tempdir().unwrap();

        let err_script = dir.path().join("fake-claude-auth-err.sh");
        write_executable_script(&err_script, "#!/bin/sh\necho 'auth boom' >&2\nexit 2\n");
        let err = ClaudeCodeHarness::with_command(&err_script)
            .signin_status()
            .await
            .unwrap_err();
        assert!(matches!(err, HarnessError::Protocol(_)));
        assert!(err.to_string().contains("auth boom"));

        let oversize_script = dir.path().join("fake-claude-auth-big.sh");
        write_executable_script(
            &oversize_script,
            "#!/bin/sh\ndd if=/dev/zero bs=1048576 count=2 2>/dev/null\n",
        );
        let err = ClaudeCodeHarness::with_command(&oversize_script)
            .signin_status()
            .await
            .unwrap_err();
        assert!(matches!(err, HarnessError::Protocol(_)));
        assert!(err.to_string().contains("上限"));
    }

    #[tokio::test]
    async fn oversized_stdout_line_fails_start_and_stops_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("oversize-start.pid");
        let script_path = dir.path().join("fake-claude-oversize.sh");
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

        let harness = ClaudeCodeHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: None,
                text: "上限超過".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let pgid = wait_for_pid_file(&pid_file, FAKE_CLI_TIMEOUT).await;

        let mut done_events = Vec::new();
        tokio::time::timeout(FAKE_CLI_TIMEOUT, async {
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
            wait_for_group_dead(pgid, FAKE_CLI_TIMEOUT).await,
            "上限超過後にプロセスグループが停止しているはず"
        );
    }

    #[tokio::test]
    async fn start_stops_background_descendant_on_normal_exit() {
        let dir = tempfile::tempdir().unwrap();
        let pgid_file = dir.path().join("start-bg.pgid");
        let bg_pid_file = dir.path().join("start-bg.child.pid");
        let script_path = dir.path().join("fake-claude-start-bg.sh");
        write_executable_script(
            &script_path,
            &format!(
                "#!/bin/sh\n\
                 cat >/dev/null\n\
                 sh -c 'echo $$ > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; exec sleep 60' sh '{bg}' </dev/null >/dev/null 2>&1 &\n\
                 while [ ! -f '{bg}' ]; do sleep 0.01; done\n\
                 echo $$ > '{pgid}.tmp' && mv '{pgid}.tmp' '{pgid}'\n\
                 printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sid-bg\"}}'\n\
                 printf '%s\\n' '{{\"type\":\"stream_event\",\"parent_tool_use_id\":null,\"event\":{{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"完了\"}}}}}}'\n\
                 printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"sid-bg\"}}'\n\
                 exit 0\n",
                bg = bg_pid_file.display(),
                pgid = pgid_file.display(),
            ),
        );

        let harness = ClaudeCodeHarness::with_command(&script_path);
        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: None,
                text: "バックグラウンド起動テスト".to_string(),
                session_id: None,
            })
            .await
            .unwrap();

        let mut received = Vec::new();
        tokio::time::timeout(FAKE_CLI_TIMEOUT, async {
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

        let pgid = wait_for_pid_file(&pgid_file, FAKE_CLI_TIMEOUT).await;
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

    /// 実機の Claude Code CLI を使ってモデル一覧・サインイン状態・1 往復の実行を確認する統合テスト。
    /// 外部 API を消費するため既定では `#[ignore]` とし、手動で `-- --ignored` を付けて確認する。
    #[tokio::test]
    #[ignore = "実機の Claude Code CLI と外部モデル API を呼ぶため手動実行のみ"]
    async fn live_claude_code_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let harness = ClaudeCodeHarness::new();

        let models = harness.models().await.unwrap();
        assert!(!models.is_empty(), "モデル一覧が空ではないはず");

        let statuses = harness.signin_status().await.unwrap();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].harness, HarnessKind::ClaudeCode);
        assert!(statuses[0].provider.is_none());
        assert!(statuses[0].signed_in, "サインイン済みのはず");

        let mut run = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: Some("low".to_string()),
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

        let sid = session_id.expect("会話 ID が取れるはず");
        assert!(!text.trim().is_empty(), "本文が返るはず");
        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, ChatStatus::Completed);
        assert!(done_events[0].usage.is_some(), "Usage が取れるはず");

        // 続きを --resume で 1 往復確認する
        let mut resumed = harness
            .start(RunRequest {
                cwd: dir.path().to_path_buf(),
                model: "haiku".to_string(),
                effort: Some("low".to_string()),
                text: "直前の返事をそのまま繰り返して".to_string(),
                session_id: Some(sid.clone()),
            })
            .await
            .unwrap();

        let mut resumed_sid = None;
        let mut resumed_text = String::new();
        let mut resumed_done = Vec::new();

        while let Some(ev) = resumed.events.recv().await {
            match ev {
                RunEvent::SessionId(s) => resumed_sid = Some(s),
                RunEvent::Part(Part::Text { text: chunk }) => resumed_text.push_str(&chunk),
                RunEvent::Part(_) => {}
                RunEvent::Done(done) => resumed_done.push(done),
            }
        }

        assert_eq!(resumed_sid.as_deref(), Some(sid.as_str()));
        assert!(!resumed_text.trim().is_empty(), "再開後の本文が返るはず");
        assert_eq!(resumed_done.len(), 1);
        assert_eq!(resumed_done[0].status, ChatStatus::Completed);
        assert!(
            resumed_done[0].usage.is_some(),
            "再開後の Usage が取れるはず"
        );
    }
}
