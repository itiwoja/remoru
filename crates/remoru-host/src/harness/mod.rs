//! AI コーディングの実行系（Pi / OpenCode / Claude Code）を共通に扱うハーネス層。
//! 仕様は docs/design/03_architecture.md「ハーネス共通」と 05_api.md の `ai.*`・`chat.*`。

pub mod claude_code;
pub mod io;
pub mod opencode;
pub mod pi;
pub mod process;
pub mod registry;

use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use async_trait::async_trait;
use remoru_protocol::{
    ErrorBody, ErrorCode, HarnessKind, Part,
    chat::{AiModel, AiSigninBeginResponse, ChatStatus, HarnessStatus, Usage},
};
use serde_json::{Map, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::{mpsc, oneshot, watch},
};

use self::process::ManagedChild;

/// サインイン URL の有効期限が出力から取れないときの既定秒数（10 分）。
pub const DEFAULT_SIGNIN_EXPIRES_IN_SECS: u64 = 600;

/// 認証 URL を検出したあと、同じ行・次の行のデバイスコード出力を少しだけ待つ時間。
const SIGNIN_CODE_FOLLOWUP_WAIT: Duration = Duration::from_millis(80);

/// 認証コマンド出力の URL 探索バッファの上限バイト数（64 KiB）。
const MAX_SIGNIN_CAPTURE_BYTES: usize = 64 * 1024;

/// 認証コマンドの終了診断用に末尾保持するバイト上限（4 KiB）。
const MAX_SIGNIN_TAIL_BYTES: usize = 4 * 1024;

/// PTY サインインプロセスへの認証コード書き込みのタイムアウト。
const SIGNIN_CODE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// 進行中の手動コード入力待ちサインイン（PTY）へ認証コードを送信するハンドル。
#[derive(Clone)]
pub struct SigninCodeSubmitter {
    writer: process::PtyWriter,
}

impl SigninCodeSubmitter {
    pub(crate) fn new(writer: process::PtyWriter) -> Self {
        Self { writer }
    }

    /// 認証コード（改行付き）を PTY へ書き込む。エラー文にコード文字列は含めない。
    pub async fn submit(&self, code: &str) -> Result<(), HarnessError> {
        let line = format!("{code}\n");
        match self
            .writer
            .write_all_timeout(line.as_bytes(), SIGNIN_CODE_WRITE_TIMEOUT)
            .await
        {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
                Err(HarnessError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "サインインプロセスへの認証コード送信がタイムアウトしました",
                )))
            }
            Err(_) => Err(HarnessError::Io(std::io::Error::other(
                "サインインプロセスへの認証コード送信に失敗しました",
            ))),
        }
    }
}

/// `Harness::signin_begin` の結果。
pub enum SigninBeginOutcome {
    /// すでにサインイン済みのためログインを開始しなかった。
    AlreadySignedIn,
    /// ログインを開始し、認証 URL 等と完了待ちハンドルを返した。
    Pending(PendingSignin),
    /// 開始途中に中断された。
    Cancelled,
}

/// バックグラウンドで進行中のログイン処理。
pub struct PendingSignin {
    /// クライアントへ即座に返す認証 URL・デバイスコード・有効期限。
    pub response: AiSigninBeginResponse,
    /// ブラウザ認証の完了・期限切れ・失敗・キャンセルを受け取るチャネル。
    pub completion: oneshot::Receiver<SigninWaitOutcome>,
    /// 手動認証コード（`code#state` やコールバック URL）を受け付ける場合の送信口。
    pub code_input: Option<SigninCodeSubmitter>,
}

/// バックグラウンドで待機していたログイン処理の最終結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigninWaitOutcome {
    /// ログインが正常に完了した。
    Completed,
    /// 認証 URL の有効期限が切れた（`INVALID_PARAM`）。
    Expired,
    /// ログイン処理が失敗した（トークンを含まない安全なメッセージ）。
    Failed(String),
    /// 新しいログイン開始や終了によってキャンセルされた。
    Cancelled,
}

/// AI コーディング実行系の共通トレイト。
///
/// `Box<dyn Harness>` や `Arc<dyn Harness>` として動的に扱える。
#[async_trait]
pub trait Harness: Send + Sync {
    /// このハーネスの種類。
    fn kind(&self) -> HarnessKind;

    /// 利用可能なモデルと effort 段階の一覧を返す。
    async fn models(&self) -> Result<Vec<AiModel>, HarnessError>;

    /// サインイン状態を返す（Pi はプロバイダごとに 1 件ずつ）。
    async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError>;

    /// ブラウザログインを開始して認証 URL 等を返す。
    ///
    /// すでにサインイン済みならログインを開始せず [`SigninBeginOutcome::AlreadySignedIn`] を返す。
    /// 開始途中または待機中に `abort` が通知された場合は、子プロセスや OAuth 試行を停止したうえで終了する。
    async fn signin_begin(
        &self,
        provider: Option<&str>,
        abort: AbortSignal,
    ) -> Result<SigninBeginOutcome, HarnessError>;

    /// API キーまたはトークンを各 CLI の保存先へ登録する。
    async fn signin_token(&self, provider: Option<&str>, token: &str) -> Result<(), HarnessError>;

    /// プロンプトの実行を開始し、イベントストリームと中断ハンドルを返す。
    async fn start(&self, req: RunRequest) -> Result<Run, HarnessError>;
}

/// ハーネスへの 1 回の実行依頼。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    /// 実行時の作業ディレクトリ（ワークツリーのパス）
    pub cwd: PathBuf,
    /// 使用するモデル ID（`models()` が返した `id`）
    pub model: String,
    /// effort の段階名（ハーネスが対応しない・省略時は `None`）
    pub effort: Option<String>,
    /// ユーザーの入力本文
    pub text: String,
    /// 続きから再開するときのハーネス固有の会話 ID（初回は `None`）
    pub session_id: Option<String>,
}

/// 実行中にハーネスから届くイベント。
#[derive(Debug, Clone, PartialEq)]
pub enum RunEvent {
    /// ハーネス側の会話 ID が分かった（`sess` の `harness_sessions` に保存する）
    SessionId(String),
    /// 本文の差分・ツールの作業行・ファイル編集のパート
    Part(Part),
    /// 実行の終了。正常・異常・中断のいずれでも必ず最後に 1 回だけ送る
    Done(RunDone),
}

/// 実行終了時の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct RunDone {
    pub status: ChatStatus,
    /// 失敗時のエラー詳細（成功・中断時は `None`）
    pub error: Option<ErrorBody>,
    /// トークン使用量（取れなければ `None`）
    pub usage: Option<Usage>,
}

impl RunDone {
    /// 正常完了の結果を作る。
    pub fn completed(usage: Option<Usage>) -> Self {
        Self {
            status: ChatStatus::Completed,
            error: None,
            usage,
        }
    }

    /// 中断の結果を作る。
    pub fn aborted(usage: Option<Usage>) -> Self {
        Self {
            status: ChatStatus::Aborted,
            error: None,
            usage,
        }
    }

    /// 失敗の結果を作る。
    pub fn failed(code: ErrorCode, message: impl Into<String>, usage: Option<Usage>) -> Self {
        Self {
            status: ChatStatus::Failed,
            error: Some(ErrorBody {
                code,
                message: message.into(),
                details: None,
            }),
            usage,
        }
    }
}

/// 実行を中断するためのハンドル。複数回呼んでも安全（2 回目以降は何もしない）。
#[derive(Debug, Clone)]
pub struct AbortHandle {
    tx: watch::Sender<bool>,
}

impl AbortHandle {
    /// 実行の中断を要求する。
    pub fn abort(&self) {
        let _ = self.tx.send(true);
    }

    /// すでに中断が要求されているか返す。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_aborted(&self) -> bool {
        *self.tx.borrow()
    }
}

/// ハーネス実装側が中断要求を待ち受けるための受信側。
#[derive(Debug, Clone)]
pub struct AbortSignal {
    rx: watch::Receiver<bool>,
}

impl AbortSignal {
    /// すでに中断が要求されているか返す。
    pub fn is_aborted(&self) -> bool {
        *self.rx.borrow()
    }

    /// 中断が要求されるまで待機する。
    ///
    /// すべての [`AbortHandle`] が破棄された場合は戻らず待機し続ける（呼び出し側が
    /// ハンドルを落としただけで勝手に中断扱いにならないようにするため）。
    pub async fn cancelled(&mut self) {
        if *self.rx.borrow_and_update() {
            return;
        }
        while self.rx.changed().await.is_ok() {
            if *self.rx.borrow_and_update() {
                return;
            }
        }
        std::future::pending::<()>().await;
    }
}

/// 中断の送信側（[`AbortHandle`]）と受信側（[`AbortSignal`]）の組を作る。
pub fn abort_channel() -> (AbortHandle, AbortSignal) {
    let (tx, rx) = watch::channel(false);
    (AbortHandle { tx }, AbortSignal { rx })
}

/// 進行中の 1 回の実行。イベントの受信側と中断ハンドルを持つ。
pub struct Run {
    pub events: mpsc::Receiver<RunEvent>,
    pub abort: AbortHandle,
}

impl Run {
    /// イベント受信側と中断ハンドルから [`Run`] を組み立てる。
    pub fn new(events: mpsc::Receiver<RunEvent>, abort: AbortHandle) -> Self {
        Self { events, abort }
    }

    /// 実行を中断する。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn abort(&self) {
        self.abort.abort();
    }

    /// イベント受信側と中断ハンドルに分解する。
    pub fn into_parts(self) -> (mpsc::Receiver<RunEvent>, AbortHandle) {
        (self.events, self.abort)
    }
}

/// ハーネス操作で起きるエラー。
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    /// ハーネスの CLI が PATH または指定パスに見つからない
    #[error("ハーネスの CLI（{command}）が見つかりません")]
    CliNotFound { command: String },

    /// サインインしていないため実行できない
    #[cfg_attr(not(test), allow(dead_code))]
    #[error("ハーネスにサインインしていません: {0}")]
    NotSignedIn(String),

    /// 子プロセスの起動に失敗した
    #[error("ハーネスの起動に失敗しました: {0}")]
    SpawnFailed(#[source] std::io::Error),

    /// 子プロセスや通信の入出力に失敗した
    #[error("ハーネスとの入出力に失敗しました: {0}")]
    Io(#[source] std::io::Error),

    /// プロトコルに沿わない応答・イベントを受け取った
    #[error("ハーネスからの応答を解釈できませんでした: {0}")]
    Protocol(String),

    /// ハーネス側のコマンドや実行がエラーを返した
    #[error("ハーネスがエラーを返しました: {0}")]
    CommandFailed(String),

    /// パラメータが不正
    #[error("パラメータが不正です: {0}")]
    InvalidParam(String),

    /// サインイン URL の有効期限が切れた
    #[error("サインイン URL の有効期限が切れました: {0}")]
    SigninExpired(String),
}

impl HarnessError {
    /// プロトコルの [`ErrorCode`] に対応づける。
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::CliNotFound { .. }
            | Self::SpawnFailed(_)
            | Self::Io(_)
            | Self::Protocol(_)
            | Self::CommandFailed(_) => ErrorCode::HarnessUnavailable,
            Self::NotSignedIn(_) => ErrorCode::HarnessNotSignedIn,
            Self::InvalidParam(_) | Self::SigninExpired(_) => ErrorCode::InvalidParam,
        }
    }

    /// プロトコルの [`ErrorBody`] に変換する。
    pub fn to_error_body(&self) -> ErrorBody {
        ErrorBody {
            code: self.error_code(),
            message: self.to_string(),
            details: None,
        }
    }
}

/// トークン入力を検証し、前後空白を除いた文字列を返す（エラー文にトークンを含めない）。
pub(crate) fn validate_token(raw: &str) -> Result<&str, HarnessError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HarnessError::InvalidParam("トークンが空です".to_string()));
    }
    if trimmed.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
        return Err(HarnessError::InvalidParam(
            "トークンに制御文字を含めることはできません".to_string(),
        ));
    }
    Ok(trimmed)
}

/// `ai.signin.token` で渡された値が API キーではなく OAuth の手動認証コード
/// （Anthropic の `code#state` や `code=` を含むコールバック URL 等）か判定する。
pub(crate) fn looks_like_oauth_code_input(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    if let Some((code, state)) = trimmed.split_once('#')
        && !code.is_empty()
        && !state.is_empty()
        && !state.contains('#')
    {
        return true;
    }
    if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && (trimmed.contains("?code=") || trimmed.contains("&code="))
    {
        return true;
    }
    trimmed.contains("code=") && trimmed.contains("state=")
}

/// プロバイダ / インテグレーション ID を検証する（CLI 引数・ファイルキー・URL パスに安全な形式）。
pub(crate) fn validate_provider_id(raw: &str) -> Result<&str, HarnessError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HarnessError::InvalidParam("provider が空です".to_string()));
    }
    if trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(HarnessError::InvalidParam(
            "provider の形式が不正です".to_string(),
        ));
    }
    Ok(trimmed)
}

/// ANSI エスケープシーケンス（CSI / OSC）を取り除く。
pub(crate) fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                // CSI: ESC [ ... <0x40..=0x7E>
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                // OSC: ESC ] ... (BEL | ESC \)
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            i += 1;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// CLI 出力から最初の `https://` または `http://` URL を取り出す。
pub(crate) fn extract_auth_url(text: &str) -> Option<String> {
    let clean = strip_ansi_escapes(text);
    for scheme in ["https://", "http://"] {
        let mut offset = 0;
        while let Some(rel) = clean[offset..].find(scheme) {
            let start = offset + rel;
            let rest = &clean[start..];
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
                .unwrap_or(rest.len());
            let candidate = rest[..end].trim_end_matches(['.', ',', ';', ')', ']']);
            let after_scheme = &candidate[scheme.len()..];
            if !after_scheme.is_empty() && !after_scheme.starts_with('/') {
                return Some(candidate.to_string());
            }
            offset = start + scheme.len();
        }
    }
    None
}

/// CLI 出力または URL クエリからデバイスコードを取り出す。
pub(crate) fn extract_user_code(text: &str) -> Option<String> {
    let clean = strip_ansi_escapes(text);
    let lower = clean.to_ascii_lowercase();

    const LABELS: &[&str] = &[
        "enter code:",
        "enter the code:",
        "user code:",
        "one-time code:",
        "verification code:",
        "device code:",
        "user_code:",
    ];

    for label in LABELS {
        if let Some(pos) = lower.find(label) {
            let after = &clean[pos + label.len()..];
            let token = after
                .trim_start_matches([' ', '\t'])
                .split_whitespace()
                .next()
                .map(|t| t.trim_matches(['.', ',', ';', ')', ']', '(', '[', '"', '\'']));
            if let Some(code) = token
                && is_plausible_device_code(code)
            {
                return Some(code.to_string());
            }
        }
    }

    // URL のクエリパラメータ `user_code=...`（`code=true` のような無関係なパラメータとは区別する）
    for marker in ["?user_code=", "&user_code="] {
        if let Some(pos) = clean.find(marker) {
            let after = &clean[pos + marker.len()..];
            let end = after
                .find(|c: char| c == '&' || c == '#' || c.is_whitespace())
                .unwrap_or(after.len());
            let code = &after[..end];
            if is_plausible_device_code(code) {
                return Some(code.to_string());
            }
        }
    }

    None
}

fn is_plausible_device_code(code: &str) -> bool {
    if code.len() < 4 || code.len() > 32 {
        return false;
    }
    let lower = code.to_ascii_lowercase();
    if matches!(lower.as_str(), "true" | "false" | "null" | "none") {
        return false;
    }
    code.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && code
            .bytes()
            .any(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// CLI 出力から有効期限（秒）を取り出す。見つからなければ `None`。
pub(crate) fn extract_expires_in_secs(text: &str) -> Option<u64> {
    let clean = strip_ansi_escapes(text);
    let lower = clean.to_ascii_lowercase();

    for marker in ["expires_in:", "expires_in=", "expiresin:", "expires in "] {
        if let Some(pos) = lower.find(marker) {
            let after = lower[pos + marker.len()..].trim_start();
            let digits_end = after
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after.len());
            if digits_end == 0 {
                continue;
            }
            let Ok(num) = after[..digits_end].parse::<u64>() else {
                continue;
            };
            let unit = after[digits_end..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches(|c: char| !c.is_ascii_alphabetic());
            let secs = match unit {
                "m" | "min" | "mins" | "minute" | "minutes" => num.saturating_mul(60),
                "h" | "hr" | "hrs" | "hour" | "hours" => num.saturating_mul(3600),
                _ => num,
            };
            return Some(secs);
        }
    }
    None
}

/// 出力テキストが URL / トークンの期限切れを示しているか判定する。
pub(crate) fn looks_like_expired_error(text: &str) -> bool {
    let clean = strip_ansi_escapes(text);
    let lower = clean.to_ascii_lowercase();
    lower.contains("expired") || clean.contains("期限切れ") || clean.contains("期限が切れ")
}

/// 既存の JSON オブジェクトファイルを読む。存在しない・空の場合は空の Map を返す。
pub(crate) fn read_json_object_or_empty(path: &Path) -> Result<Map<String, Value>, HarnessError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(err) => return Err(HarnessError::Io(err)),
    };
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|_| {
        HarnessError::Protocol(format!(
            "既存の認証ファイル（{}）の JSON 解析に失敗しました",
            path.display()
        ))
    })?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Err(HarnessError::Protocol(format!(
            "既存の認証ファイル（{}）が JSON オブジェクトではありません",
            path.display()
        ))),
    }
}

/// 親ディレクトリを作成（新規作成時は 0700）し、一時ファイル（0600）経由で JSON を原子的に書き込む。
pub(crate) fn write_json_file_0600(path: &Path, value: &Value) -> Result<(), HarnessError> {
    let parent = path.parent().ok_or_else(|| {
        HarnessError::Io(std::io::Error::other(
            "保存先の親ディレクトリを特定できませんでした",
        ))
    })?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(HarnessError::Io)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    let mut body = serde_json::to_vec_pretty(value).map_err(|_| {
        HarnessError::Protocol("認証ファイルのシリアライズに失敗しました".to_string())
    })?;
    body.push(b'\n');

    let mut rand_bytes = [0u8; 8];
    getrandom::fill(&mut rand_bytes).map_err(|err| {
        HarnessError::Io(std::io::Error::other(format!(
            "一時ファイル名の生成に失敗しました: {err}"
        )))
    })?;
    let suffix: String = rand_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("auth.json");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{suffix}"));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(&body)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(HarnessError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(HarnessError::Io(err));
    }

    Ok(())
}

/// ログイン CLI 子プロセスを起動し、認証 URL を読み取って完了待ちタスクを切り離す共通処理。
///
/// stdout / stderr を並列に読み取りながら URL を探す。URL 取得後も子プロセスがパイプ詰まり
/// しないよう出力を読み捨て続け、有効期限切れ・中断時にはプロセスグループごと確実に停止する。
pub(crate) async fn spawn_cli_signin_process(
    cmd: &mut Command,
    url_timeout: Duration,
    label: &'static str,
    mut abort: AbortSignal,
) -> Result<SigninBeginOutcome, HarnessError> {
    if abort.is_aborted() {
        return Ok(SigninBeginOutcome::Cancelled);
    }

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = ManagedChild::spawn_in_process_group(cmd)?;
    let stdin = child.take_stdin();
    let stdout = child.take_stdout();
    let stderr = child.take_stderr();

    let (chunk_tx, mut chunk_rx) = mpsc::channel::<Vec<u8>>(64);
    let stdout_tail_handle = tokio::spawn(relay_and_drain_stream(stdout, chunk_tx.clone()));
    let stderr_tail_handle = tokio::spawn(relay_and_drain_stream(stderr, chunk_tx));

    let mut captured = Vec::<u8>::new();
    let deadline = tokio::time::Instant::now() + url_timeout;
    let mut found_url_at: Option<tokio::time::Instant> = None;

    loop {
        if abort.is_aborted() {
            let _ = child.terminate().await;
            stdout_tail_handle.abort();
            stderr_tail_handle.abort();
            return Ok(SigninBeginOutcome::Cancelled);
        }
        let now = tokio::time::Instant::now();
        let next_deadline = match found_url_at {
            Some(at) => (at + SIGNIN_CODE_FOLLOWUP_WAIT).min(deadline),
            None => deadline,
        };
        if now >= next_deadline {
            break;
        }
        tokio::select! {
            biased;
            () = abort.cancelled() => {
                let _ = child.terminate().await;
                stdout_tail_handle.abort();
                stderr_tail_handle.abort();
                return Ok(SigninBeginOutcome::Cancelled);
            }
            () = tokio::time::sleep_until(next_deadline) => {
                break;
            }
            chunk = chunk_rx.recv() => {
                match chunk {
                    Some(chunk) => {
                        append_bounded(&mut captured, &chunk, MAX_SIGNIN_CAPTURE_BYTES);
                        let text = String::from_utf8_lossy(&captured);
                        if found_url_at.is_none()
                            && let Some(url) = extract_auth_url(&text)
                        {
                            // URL の直後に改行が届いているときだけ確定し、分割読み込みで URL が切れるのを防ぐ
                            if has_newline_after(&text, &url) {
                                if extract_user_code(&text).is_some() {
                                    break;
                                }
                                found_url_at = Some(tokio::time::Instant::now());
                            }
                        } else if found_url_at.is_some() && extract_user_code(&text).is_some() {
                            break;
                        }
                    }
                    None => break, // stdout / stderr ともに EOF
                }
            }
        }
    }

    // 初期 URL 取得後は受信側を閉じる（リレータスクは引き続き EOF まで読み捨てる）
    drop(chunk_rx);

    let text = String::from_utf8_lossy(&captured);
    let Some(auth_url) = extract_auth_url(&text) else {
        if abort.is_aborted() {
            let _ = child.terminate().await;
            stdout_tail_handle.abort();
            stderr_tail_handle.abort();
            return Ok(SigninBeginOutcome::Cancelled);
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.terminate().await;
            stdout_tail_handle.abort();
            stderr_tail_handle.abort();
            return Err(HarnessError::Protocol(format!(
                "{label} の認証 URL の取得がタイムアウトしました"
            )));
        }

        enum EofWaitStep {
            Aborted,
            TimedOut,
            Exited(std::io::Result<std::process::ExitStatus>),
        }
        let step = tokio::select! {
            biased;
            () = abort.cancelled() => EofWaitStep::Aborted,
            () = tokio::time::sleep_until(deadline) => EofWaitStep::TimedOut,
            res = child.wait() => EofWaitStep::Exited(res),
        };
        match step {
            EofWaitStep::Aborted => {
                let _ = child.terminate().await;
                stdout_tail_handle.abort();
                stderr_tail_handle.abort();
                return Ok(SigninBeginOutcome::Cancelled);
            }
            EofWaitStep::TimedOut => {
                let _ = child.terminate().await;
                stdout_tail_handle.abort();
                stderr_tail_handle.abort();
                return Err(HarnessError::Protocol(format!(
                    "{label} の認証 URL の取得がタイムアウトしました"
                )));
            }
            EofWaitStep::Exited(wait_res) => {
                let exit_status = wait_res.ok();
                let _ = child.terminate().await;
                stdout_tail_handle.abort();
                stderr_tail_handle.abort();
                if looks_like_expired_error(&text) {
                    return Err(HarnessError::SigninExpired(format!(
                        "{label} の認証セッションが期限切れです"
                    )));
                }
                // 外部 CLI の出力本文（stderr・認証 URL・秘密値等）はエラー文へ転載しない
                if let Some(status) = exit_status
                    && !status.success()
                {
                    return Err(HarnessError::CommandFailed(format!(
                        "{label} のログインコマンドが失敗しました（{status}）"
                    )));
                }
                return Err(HarnessError::Protocol(format!(
                    "{label} の出力から認証 URL を取得できませんでした"
                )));
            }
        }
    };

    let expires_in = match extract_expires_in_secs(&text) {
        Some(0) => {
            let _ = child.terminate().await;
            stdout_tail_handle.abort();
            stderr_tail_handle.abort();
            return Err(HarnessError::SigninExpired(format!(
                "{label} の認証 URL がすでに期限切れです"
            )));
        }
        Some(secs) => secs,
        None => DEFAULT_SIGNIN_EXPIRES_IN_SECS,
    };
    let user_code = extract_user_code(&text);

    if abort.is_aborted() {
        let _ = child.terminate().await;
        stdout_tail_handle.abort();
        stderr_tail_handle.abort();
        return Ok(SigninBeginOutcome::Cancelled);
    }

    let (done_tx, done_rx) = oneshot::channel();

    tokio::spawn(async move {
        let _keep_stdin = stdin;
        let expiry_sleep = tokio::time::sleep(Duration::from_secs(expires_in));
        tokio::pin!(expiry_sleep);

        let outcome = tokio::select! {
            biased;
            () = abort.cancelled() => {
                let _ = child.terminate().await;
                stdout_tail_handle.abort();
                stderr_tail_handle.abort();
                SigninWaitOutcome::Cancelled
            }
            () = &mut expiry_sleep => {
                let _ = child.terminate().await;
                stdout_tail_handle.abort();
                stderr_tail_handle.abort();
                SigninWaitOutcome::Expired
            }
            res = child.wait() => {
                match res {
                    Ok(status) if status.success() => SigninWaitOutcome::Completed,
                    Ok(status) => {
                        let tail = collect_stream_tails(stdout_tail_handle, stderr_tail_handle).await;
                        if looks_like_expired_error(&tail) {
                            SigninWaitOutcome::Expired
                        } else {
                            let msg = format!("{label} のサインインが失敗しました（{status}）");
                            SigninWaitOutcome::Failed(msg)
                        }
                    }
                    Err(_) => {
                        stdout_tail_handle.abort();
                        stderr_tail_handle.abort();
                        SigninWaitOutcome::Failed(format!(
                            "{label} のサインインプロセスの待機に失敗しました"
                        ))
                    }
                }
            }
        };
        let _ = done_tx.send(outcome);
    });

    Ok(SigninBeginOutcome::Pending(PendingSignin {
        response: AiSigninBeginResponse {
            auth_url,
            user_code,
            expires_in,
        },
        completion: done_rx,
        code_input: None,
    }))
}

/// PTY 経由でログイン CLI 子プロセスを起動し、認証 URL（および必要ならデバイスコード）を
/// 読み取って完了待ちタスクを切り離す共通処理。
///
/// `pi auth login <provider> --no-browser` のように TTY を必須とする CLI 向け。
/// 出力上限超過・タイムアウト・中断時にはプロセスグループごと確実に停止し、
/// 認証 URL や出力本文はエラー文へ転記しない。
pub(crate) async fn spawn_pty_signin_process(
    cmd: &mut Command,
    url_timeout: Duration,
    label: &'static str,
    mut abort: AbortSignal,
) -> Result<SigninBeginOutcome, HarnessError> {
    if abort.is_aborted() {
        return Ok(SigninBeginOutcome::Cancelled);
    }

    if std::env::var_os("TERM").is_none() {
        cmd.env("TERM", "xterm-256color");
    }

    let (mut child, pty_reader, pty_writer) = ManagedChild::spawn_in_pty_process_group(cmd)?;

    let (chunk_tx, mut chunk_rx) = mpsc::channel::<Vec<u8>>(64);
    let pty_tail_handle = pty_reader.spawn_drain(chunk_tx, MAX_SIGNIN_TAIL_BYTES);

    let mut captured = Vec::<u8>::new();
    let mut total_bytes: usize = 0;
    let deadline = tokio::time::Instant::now() + url_timeout;
    let mut found_url_at: Option<tokio::time::Instant> = None;
    let mut auto_answered_github_prompt = false;
    let mut output_limit_exceeded = false;

    loop {
        if abort.is_aborted() {
            drop(chunk_rx);
            let _ = child.terminate().await;
            pty_tail_handle.cancel();
            return Ok(SigninBeginOutcome::Cancelled);
        }
        let now = tokio::time::Instant::now();
        let next_deadline = match found_url_at {
            Some(at) => (at + SIGNIN_CODE_FOLLOWUP_WAIT).min(deadline),
            None => deadline,
        };
        if now >= next_deadline {
            break;
        }
        tokio::select! {
            biased;
            () = abort.cancelled() => {
                drop(chunk_rx);
                let _ = child.terminate().await;
                pty_tail_handle.cancel();
                return Ok(SigninBeginOutcome::Cancelled);
            }
            () = tokio::time::sleep_until(next_deadline) => {
                break;
            }
            chunk = chunk_rx.recv() => {
                match chunk {
                    Some(chunk) => {
                        total_bytes = total_bytes.saturating_add(chunk.len());
                        append_bounded(&mut captured, &chunk, MAX_SIGNIN_CAPTURE_BYTES);
                        let text = String::from_utf8_lossy(&captured);
                        if !auto_answered_github_prompt
                            && found_url_at.is_none()
                            && strip_ansi_escapes(&text).contains("(blank for github.com)")
                        {
                            // Pi の github-copilot ログインは既定ドメイン選択のため空行 1 回を要求する
                            auto_answered_github_prompt = true;
                            let _ = pty_writer
                                .write_all_timeout(b"\n", Duration::from_secs(1))
                                .await;
                        }
                        if found_url_at.is_none()
                            && let Some(url) = extract_auth_url(&text)
                        {
                            if has_newline_after(&text, &url) {
                                if extract_user_code(&text).is_some() {
                                    break;
                                }
                                found_url_at = Some(tokio::time::Instant::now());
                            }
                        } else if found_url_at.is_some() && extract_user_code(&text).is_some() {
                            break;
                        }
                        if total_bytes > MAX_SIGNIN_CAPTURE_BYTES {
                            if found_url_at.is_none() {
                                output_limit_exceeded = true;
                            }
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
    }

    drop(chunk_rx);

    if output_limit_exceeded {
        let _ = child.terminate().await;
        pty_tail_handle.cancel();
        return Err(HarnessError::Protocol(format!(
            "{label} の認証出力が上限（{MAX_SIGNIN_CAPTURE_BYTES} バイト）を超えました"
        )));
    }

    let text = String::from_utf8_lossy(&captured);
    let Some(auth_url) = extract_auth_url(&text) else {
        if abort.is_aborted() {
            let _ = child.terminate().await;
            pty_tail_handle.cancel();
            return Ok(SigninBeginOutcome::Cancelled);
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.terminate().await;
            pty_tail_handle.cancel();
            return Err(HarnessError::Protocol(format!(
                "{label} の認証 URL の取得がタイムアウトしました"
            )));
        }

        enum EofWaitStep {
            Aborted,
            TimedOut,
            Exited(std::io::Result<std::process::ExitStatus>),
        }
        let step = tokio::select! {
            biased;
            () = abort.cancelled() => EofWaitStep::Aborted,
            () = tokio::time::sleep_until(deadline) => EofWaitStep::TimedOut,
            res = child.wait() => EofWaitStep::Exited(res),
        };
        match step {
            EofWaitStep::Aborted => {
                let _ = child.terminate().await;
                pty_tail_handle.cancel();
                return Ok(SigninBeginOutcome::Cancelled);
            }
            EofWaitStep::TimedOut => {
                let _ = child.terminate().await;
                pty_tail_handle.cancel();
                return Err(HarnessError::Protocol(format!(
                    "{label} の認証 URL の取得がタイムアウトしました"
                )));
            }
            EofWaitStep::Exited(wait_res) => {
                let exit_status = wait_res.ok();
                let _ = child.terminate().await;
                pty_tail_handle.cancel();
                if looks_like_expired_error(&text) {
                    return Err(HarnessError::SigninExpired(format!(
                        "{label} の認証セッションが期限切れです"
                    )));
                }
                if let Some(status) = exit_status
                    && !status.success()
                {
                    return Err(HarnessError::CommandFailed(format!(
                        "{label} のログインコマンドが失敗しました（{status}）"
                    )));
                }
                return Err(HarnessError::Protocol(format!(
                    "{label} の出力から認証 URL を取得できませんでした"
                )));
            }
        }
    };

    let expires_in = match extract_expires_in_secs(&text) {
        Some(0) => {
            let _ = child.terminate().await;
            pty_tail_handle.cancel();
            return Err(HarnessError::SigninExpired(format!(
                "{label} の認証 URL がすでに期限切れです"
            )));
        }
        Some(secs) => secs,
        None => DEFAULT_SIGNIN_EXPIRES_IN_SECS,
    };
    let user_code = extract_user_code(&text);

    if abort.is_aborted() {
        let _ = child.terminate().await;
        pty_tail_handle.cancel();
        return Ok(SigninBeginOutcome::Cancelled);
    }

    let code_input = user_code
        .is_none()
        .then(|| SigninCodeSubmitter::new(pty_writer.clone()));
    let (done_tx, done_rx) = oneshot::channel();

    tokio::spawn(async move {
        let _keep_writer = pty_writer;
        let expiry_sleep = tokio::time::sleep(Duration::from_secs(expires_in));
        tokio::pin!(expiry_sleep);

        let outcome = tokio::select! {
            biased;
            () = abort.cancelled() => {
                let _ = child.terminate().await;
                pty_tail_handle.cancel();
                SigninWaitOutcome::Cancelled
            }
            () = &mut expiry_sleep => {
                let _ = child.terminate().await;
                pty_tail_handle.cancel();
                SigninWaitOutcome::Expired
            }
            res = child.wait() => {
                if process::is_group_alive(child.pgid()) {
                    let _ = child.terminate().await;
                }
                match res {
                    Ok(status) if status.success() => {
                        pty_tail_handle.cancel();
                        SigninWaitOutcome::Completed
                    }
                    Ok(status) => {
                        let tail = pty_tail_handle.finish_tail(Duration::from_millis(200)).await;
                        if looks_like_expired_error(&tail) {
                            SigninWaitOutcome::Expired
                        } else {
                            let msg = format!("{label} のサインインが失敗しました（{status}）");
                            SigninWaitOutcome::Failed(msg)
                        }
                    }
                    Err(_) => {
                        pty_tail_handle.cancel();
                        SigninWaitOutcome::Failed(format!(
                            "{label} のサインインプロセスの待機に失敗しました"
                        ))
                    }
                }
            }
        };
        let _ = done_tx.send(outcome);
    });

    Ok(SigninBeginOutcome::Pending(PendingSignin {
        response: AiSigninBeginResponse {
            auth_url,
            user_code,
            expires_in,
        },
        completion: done_rx,
        code_input,
    }))
}

async fn relay_and_drain_stream<R: AsyncRead + Unpin>(
    stream: Option<R>,
    tx: mpsc::Sender<Vec<u8>>,
) -> String {
    let Some(mut reader) = stream else {
        return String::new();
    };
    let mut tail = Vec::new();
    let mut buf = [0u8; 1024];
    let mut forwarding = true;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let slice = &buf[..n];
                tail.extend_from_slice(slice);
                if tail.len() > MAX_SIGNIN_TAIL_BYTES {
                    let overflow = tail.len() - MAX_SIGNIN_TAIL_BYTES;
                    tail.drain(..overflow);
                }
                if forwarding && tx.send(slice.to_vec()).await.is_err() {
                    forwarding = false;
                }
            }
        }
    }
    String::from_utf8_lossy(&tail).into_owned()
}

async fn collect_stream_tails(
    stdout_handle: tokio::task::JoinHandle<String>,
    stderr_handle: tokio::task::JoinHandle<String>,
) -> String {
    let wait = Duration::from_millis(200);
    let out = tokio::time::timeout(wait, stdout_handle)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let err = tokio::time::timeout(wait, stderr_handle)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    format!("{out}\n{err}")
}

fn append_bounded(dst: &mut Vec<u8>, src: &[u8], limit: usize) {
    let remaining = limit.saturating_sub(dst.len());
    if remaining == 0 {
        return;
    }
    let take = src.len().min(remaining);
    dst.extend_from_slice(&src[..take]);
}

fn has_newline_after(text: &str, needle: &str) -> bool {
    let clean = strip_ansi_escapes(text);
    if let Some(pos) = clean.find(needle) {
        let after = &clean[pos + needle.len()..];
        after.contains('\n') || after.contains('\r')
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_mapping() {
        let cli_err = HarnessError::CliNotFound {
            command: "pi".to_string(),
        };
        assert_eq!(cli_err.error_code(), ErrorCode::HarnessUnavailable);
        assert_eq!(cli_err.to_error_body().code, ErrorCode::HarnessUnavailable);

        let auth_err = HarnessError::NotSignedIn("未ログイン".to_string());
        assert_eq!(auth_err.error_code(), ErrorCode::HarnessNotSignedIn);

        let param_err = HarnessError::InvalidParam("不正".to_string());
        assert_eq!(param_err.error_code(), ErrorCode::InvalidParam);

        let expired_err = HarnessError::SigninExpired("期限切れ".to_string());
        assert_eq!(expired_err.error_code(), ErrorCode::InvalidParam);
    }

    #[test]
    fn extract_url_and_code_from_real_cli_outputs() {
        let pi_device = "Select OpenAI Codex login method: Device code login (headless)\n\
            Open https://auth.openai.com/codex/device and enter code: GE2S-FZJQY\n\
            Waiting for authentication...\n";
        assert_eq!(
            extract_auth_url(pi_device).as_deref(),
            Some("https://auth.openai.com/codex/device")
        );
        assert_eq!(extract_user_code(pi_device).as_deref(), Some("GE2S-FZJQY"));

        let pi_anthropic = "Select Anthropic login method: Copy code login (headless)\n\
            Open this URL to sign in:\n  https://claude.ai/oauth/authorize?code=true&client_id=abc\n\
            Paste the code Anthropic shows after you sign in: (code#state): ";
        assert_eq!(
            extract_auth_url(pi_anthropic).as_deref(),
            Some("https://claude.ai/oauth/authorize?code=true&client_id=abc")
        );
        assert_eq!(extract_user_code(pi_anthropic), None);

        let claude_out = "Opening browser to sign in…\n\
            If the browser didn't open, visit:\n\
            https://claude.ai/oauth/authorize?z-token123\n\
            Paste code here if prompted > ";
        assert_eq!(
            extract_auth_url(claude_out).as_deref(),
            Some("https://claude.ai/oauth/authorize?z-token123")
        );
        assert_eq!(extract_user_code(claude_out), None);

        let opencode_url =
            "https://opencode.ai/console/device?user_code=BLLF-SBBP&client_id=opencode-cli";
        assert_eq!(
            extract_user_code(opencode_url).as_deref(),
            Some("BLLF-SBBP")
        );
        assert_eq!(
            extract_user_code("Enter code: BLLF-SBBP").as_deref(),
            Some("BLLF-SBBP")
        );

        let ansi_colored =
            "\x1b[36mhttps://example.com/auth\x1b[0m and enter code: \x1b[1mABCD-1234\x1b[0m\n";
        assert_eq!(
            extract_auth_url(ansi_colored).as_deref(),
            Some("https://example.com/auth")
        );
        assert_eq!(
            extract_user_code(ansi_colored).as_deref(),
            Some("ABCD-1234")
        );
    }

    #[test]
    fn extract_expires_in_parses_units() {
        assert_eq!(
            extract_expires_in_secs("Link expires in 15 minutes."),
            Some(900)
        );
        assert_eq!(extract_expires_in_secs("expires in 300 seconds"), Some(300));
        assert_eq!(extract_expires_in_secs("expires_in: 0"), Some(0));
        assert_eq!(extract_expires_in_secs("no expiry info"), None);
    }

    #[test]
    fn validate_token_and_provider_reject_bad_inputs() {
        assert!(validate_token("").is_err());
        assert!(validate_token("   ").is_err());
        assert!(validate_token("line1\nline2").is_err());
        assert_eq!(validate_token("  tok-val  ").unwrap(), "tok-val");

        assert!(validate_provider_id("").is_err());
        assert!(validate_provider_id("--flag").is_err());
        assert!(validate_provider_id("../etc").is_err());
        assert!(validate_provider_id("a/b").is_err());
        assert_eq!(validate_provider_id("opencode-go").unwrap(), "opencode-go");
    }

    #[test]
    fn harness_trait_is_dyn_compatible() {
        fn _assert_dyn(_: Box<dyn Harness>, _: std::sync::Arc<dyn Harness>) {}
    }

    #[tokio::test]
    async fn abort_channel_is_idempotent() {
        let (handle, mut signal) = abort_channel();
        assert!(!handle.is_aborted());
        assert!(!signal.is_aborted());

        handle.abort();
        handle.abort();
        assert!(handle.is_aborted());
        assert!(signal.is_aborted());

        // すでに中断済みでも即座に戻る
        tokio::time::timeout(std::time::Duration::from_millis(50), signal.cancelled())
            .await
            .expect("中断済みシグナルは即座に完了するはず");
    }

    #[tokio::test]
    async fn spawn_cli_signin_process_does_not_leak_stderr_and_times_out_after_eof() {
        let canary = format!("direct-stderr-canary-{}", std::process::id());
        let (_handle, signal) = abort_channel();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!("echo 'secret: {canary}' >&2; exit 2")]);
        let err =
            match spawn_cli_signin_process(&mut cmd, Duration::from_secs(3), "TestCLI", signal)
                .await
            {
                Err(err) => err,
                Ok(_) => panic!("失敗コマンドは Err を返すべき"),
            };
        assert!(matches!(err, HarnessError::CommandFailed(_)));
        assert!(
            !err.to_string().contains(&canary),
            "HarnessError のメッセージに CLI の stderr が含まれてはいけません"
        );

        let (_handle2, signal2) = abort_channel();
        let mut eof_cmd = Command::new("sh");
        eof_cmd.args(["-c", "exec 1>&- 2>&-; sleep 30"]);
        let started = tokio::time::Instant::now();
        let err2 = match spawn_cli_signin_process(
            &mut eof_cmd,
            Duration::from_millis(200),
            "TestCLI",
            signal2,
        )
        .await
        {
            Err(err) => err,
            Ok(_) => panic!("EOF 後ハングはタイムアウト Err になるべき"),
        };
        assert!(matches!(err2, HarnessError::Protocol(_)));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn looks_like_oauth_code_input_distinguishes_codes_from_api_keys() {
        assert!(looks_like_oauth_code_input("abc123#state456"));
        assert!(looks_like_oauth_code_input(
            "https://platform.claude.com/oauth/code/callback?code=abc&state=xyz"
        ));
        assert!(looks_like_oauth_code_input(
            "http://localhost:53692/callback?code=abc&state=xyz"
        ));
        assert!(looks_like_oauth_code_input("code=abc&state=xyz"));

        assert!(!looks_like_oauth_code_input(""));
        assert!(!looks_like_oauth_code_input("sk-ant-api03-abcdef123456"));
        assert!(!looks_like_oauth_code_input("sk-proj-abcdef123456"));
        assert!(!looks_like_oauth_code_input("tok-codex-12345"));
        assert!(!looks_like_oauth_code_input("#only-state"));
        assert!(!looks_like_oauth_code_input("only-code#"));
        assert!(!looks_like_oauth_code_input("a#b#c"));
        assert!(!looks_like_oauth_code_input("code#state with space"));
        assert!(!looks_like_oauth_code_input("https://example.com/no-code"));
    }

    #[tokio::test]
    async fn spawn_pty_signin_process_captures_url_submits_code_and_enforces_limits() {
        // 1. TTY 必須＋code#state 受信で完了するケース
        let (_h1, s1) = abort_channel();
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "if [ ! -t 0 ] || [ ! -t 1 ]; then exit 1; fi; \
             echo 'Open https://claude.ai/oauth/authorize?code=true&state=s1'; \
             printf 'Paste (code#state): '; \
             IFS= read -r line || exit 1; \
             line=$(printf '%s' \"$line\" | tr -d '\\r'); \
             [ \"$line\" = 'c1#s1' ] && exit 0 || exit 2",
        ]);
        let pending =
            match spawn_pty_signin_process(&mut cmd, Duration::from_secs(3), "TestPTY", s1)
                .await
                .unwrap()
            {
                SigninBeginOutcome::Pending(p) => p,
                _ => panic!("Pending が返るべき"),
            };
        assert_eq!(
            pending.response.auth_url,
            "https://claude.ai/oauth/authorize?code=true&state=s1"
        );
        assert_eq!(pending.response.user_code, None);
        let submitter = pending.code_input.expect("手動コード送信口が返るべき");
        submitter.submit("c1#s1").await.unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(3), pending.completion)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(outcome, SigninWaitOutcome::Completed);

        // 2. 出力上限超過で即座に Protocol エラーになり機密を漏らさない
        let canary = format!("pty-flood-canary-{}", std::process::id());
        let (_h2, s2) = abort_channel();
        let mut flood_cmd = Command::new("sh");
        flood_cmd.args([
            "-c",
            &format!(
                "python3 -c 'import sys; sys.stdout.write(\"A\"*70000+\"\\n\"); sys.stdout.flush()'; \
                 echo 'https://example.test/{canary}'; sleep 30"
            ),
        ]);
        let started = tokio::time::Instant::now();
        let err =
            match spawn_pty_signin_process(&mut flood_cmd, Duration::from_secs(5), "TestPTY", s2)
                .await
            {
                Err(err) => err,
                Ok(_) => panic!("出力上限超過は Err になるべき"),
            };
        assert!(matches!(err, HarnessError::Protocol(_)));
        assert!(!err.to_string().contains(&canary));
        assert!(started.elapsed() < Duration::from_secs(3));

        // 3. github-copilot の既定ドメイン確認（blank for github.com）を自動で空行応答して URL/コード取得
        let (_h3, s3) = abort_channel();
        let mut gh_cmd = Command::new("sh");
        gh_cmd.args([
            "-c",
            "if [ ! -t 0 ] || [ ! -t 1 ]; then exit 1; fi; \
             printf 'GitHub Enterprise URL/domain (blank for github.com) (company.ghe.com): '; \
             IFS= read -r domain || exit 1; \
             echo 'Open https://github.com/login/device and enter code: GH12-3456'; \
             sleep 30",
        ]);
        let gh_pending =
            match spawn_pty_signin_process(&mut gh_cmd, Duration::from_secs(3), "TestPTY", s3)
                .await
                .unwrap()
            {
                SigninBeginOutcome::Pending(p) => p,
                _ => panic!("Pending が返るべき"),
            };
        assert_eq!(
            gh_pending.response.auth_url,
            "https://github.com/login/device"
        );
        assert_eq!(gh_pending.response.user_code.as_deref(), Some("GH12-3456"));
        assert!(
            gh_pending.code_input.is_none(),
            "デバイスコード方式では code_input は None であるべき"
        );
        _h3.abort();
        let gh_outcome = tokio::time::timeout(Duration::from_secs(3), gh_pending.completion)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(gh_outcome, SigninWaitOutcome::Cancelled);
    }
}
