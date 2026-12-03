//! OpenCode サーバー（`opencode serve`）の子プロセス管理と再利用。
//!
//! サーバーは最初の利用時に 1 つだけ起動して使い回し、異常終了していた場合は
//! 次の `start` / `models` / `signin_status` のタイミングで起動し直す。
//! 起動ごとに乱数パスワードを生成して `OPENCODE_SERVER_PASSWORD` で渡し、
//! stdout / stderr はパイプ詰まりを防ぐため末尾だけ保持して読み捨てる。

use std::{
    fmt,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use nix::{sys::signal::Signal, unistd::Pid};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{ChildStderr, ChildStdout, Command},
    sync::Mutex,
    task::JoinHandle,
};

use crate::harness::{
    HarnessError,
    process::{
        ABORT_GRACE_PERIOD, ManagedChild, is_group_alive, resolve_binary, send_group_signal,
    },
};

/// OpenCode サーバーの Basic 認証で使う固定ユーザー名。
pub const OPENCODE_BASIC_AUTH_USER: &str = "opencode";

/// OpenCode サーバー起動時の既定タイムアウト。
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

/// 起動完了（`GET /api/info`）を待つポーリング間隔。
const READY_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// 1 回のヘルスチェック応答を待つ上限時間。
const READY_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// エラー診断用に保持する stdout / stderr の末尾上限バイト数。
const MAX_OUTPUT_CAPTURE_BYTES: usize = 8 * 1024;

/// 早期終了時に stdout / stderr の読み切りを待つ短い猶予。
const DRAIN_FLUSH_WAIT: Duration = Duration::from_millis(100);

/// 起動ごとのランダムパスワードに使う乱数バイト長（32 バイト = 64 桁の hex）。
const PASSWORD_RANDOM_BYTES: usize = 32;

/// ポート競合や起動待ち失敗時に、新しい空きポートで起動し直す最大回数。
const MAX_PORT_BIND_RETRIES: usize = 3;

/// Tokio 外での同期回収時にプロセス終了を確認するポーリング間隔。
const BLOCKING_REAP_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Tokio 外での同期回収時に SIGKILL 後の終了・回収を待つ最大時間。
const BLOCKING_SIGKILL_REAP_WAIT: Duration = Duration::from_secs(1);

/// テストで空きポート選択を差し替えるためのフック型。
pub type PortPicker = Arc<dyn Fn() -> Result<u16, HarnessError> + Send + Sync>;

/// 接続先 URL と Basic 認証パスワード。
#[derive(Clone)]
pub struct ServerEndpoint {
    pub base_url: String,
    pub password: String,
}

impl fmt::Debug for ServerEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerEndpoint")
            .field("base_url", &self.base_url)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// 管理対象 `opencode serve` の起動設定。
#[derive(Clone)]
pub struct ServerConfig {
    pub command: PathBuf,
    pub extra_args: Vec<String>,
    pub startup_timeout: Duration,
    pub shutdown_grace: Duration,
    pub port_picker: Option<PortPicker>,
}

impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig")
            .field("command", &self.command)
            .field("extra_args", &self.extra_args)
            .field("startup_timeout", &self.startup_timeout)
            .field("shutdown_grace", &self.shutdown_grace)
            .finish()
    }
}

impl ServerConfig {
    pub fn new(command: PathBuf, startup_timeout: Duration) -> Self {
        Self {
            command,
            extra_args: Vec::new(),
            startup_timeout,
            shutdown_grace: ABORT_GRACE_PERIOD,
            port_picker: None,
        }
    }

    fn pick_port(&self) -> Result<u16, HarnessError> {
        match &self.port_picker {
            Some(picker) => picker(),
            None => pick_free_port(),
        }
    }
}

/// 停止が完了するまで [`ManagedChild`] を所有し続けるガード。
///
/// [`Self::disarm`] されないまま `Drop` された場合（`RunningServer` の `Drop`・
/// `shutdown()` や起動再試行の途中キャンセル・Tokio ランタイム終了など）、
/// Tokio に依存しない専用スレッドを起動してプロセスグループ全体へ
/// SIGTERM → 猶予 → SIGKILL を送る。
struct ChildGuard {
    child: ManagedChild,
    shutdown_grace: Duration,
    armed: bool,
}

impl ChildGuard {
    fn new(mut child: ManagedChild, shutdown_grace: Duration) -> Self {
        // 破棄時の停止はこのガードが SIGTERM → 猶予 → SIGKILL で行うため、
        // ManagedChild 自身の即時 SIGKILL は無効にする
        child.disable_kill_on_drop();
        Self {
            child,
            shutdown_grace,
            armed: true,
        }
    }

    fn pgid(&self) -> Pid {
        self.child.pgid()
    }

    fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.take_stdout()
    }

    fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.take_stderr()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        self.child.wait().await
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    async fn terminate(&mut self) -> std::io::Result<ExitStatus> {
        let res = self.child.terminate_gracefully(self.shutdown_grace).await;
        if res.is_ok() && !is_group_alive(self.child.pgid()) {
            self.disarm();
        }
        res
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let pgid = self.child.pgid();
        // リーダーが終了済みなら回収を試み、プロセスグループ全体が消えていれば何もしない
        let _ = self.child.try_wait();
        if !is_group_alive(pgid) {
            return;
        }
        let grace = self.shutdown_grace;
        let spawned = std::thread::Builder::new()
            .name("opencode-reaper".to_string())
            .spawn(move || terminate_process_group_blocking(pgid, grace));
        if let Err(err) = spawned {
            tracing::warn!(
                pgid = pgid.as_raw(),
                error = %err,
                "OpenCode サーバー回収スレッドの起動に失敗したため同期回収へフォールバックします"
            );
            terminate_process_group_blocking(pgid, grace);
        }
    }
}

struct RunningServer {
    endpoint: ServerEndpoint,
    child: Option<ChildGuard>,
    stdout_tail: Arc<StdMutex<Vec<u8>>>,
    stderr_tail: Arc<StdMutex<Vec<u8>>>,
    stdout_task: JoinHandle<()>,
    stderr_task: JoinHandle<()>,
    stopped: bool,
}

impl RunningServer {
    fn is_alive(&mut self) -> bool {
        if self.stopped {
            return false;
        }
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        matches!(child.try_wait(), Ok(None)) && is_group_alive(child.pgid())
    }

    fn output_tail(&self) -> String {
        let stderr = read_tail_string(&self.stderr_tail);
        let stdout = read_tail_string(&self.stdout_tail);
        match (stderr.is_empty(), stdout.is_empty()) {
            (false, true) => stderr,
            (true, false) => stdout,
            (false, false) => format!("{stderr} / {stdout}"),
            (true, true) => String::new(),
        }
    }

    async fn terminate(&mut self) {
        if self.stopped {
            return;
        }
        if let Some(child) = self.child.as_mut()
            && let Err(err) = child.terminate().await
        {
            tracing::warn!(
                pgid = child.pgid().as_raw(),
                error = %err,
                "OpenCode サーバーの停止に失敗しました"
            );
        }
        // 停止完了後に停止済みへ遷移させ、ガードを手放す。
        // 停止待機が途中でキャンセルされた場合はここへ到達しないため、
        // Drop 時に ChildGuard がプロセスグループを確実に停止する。
        self.child = None;
        self.stopped = true;
        self.stdout_task.abort();
        self.stderr_task.abort();
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stdout_task.abort();
        self.stderr_task.abort();
        // self.child（ChildGuard）の Drop が未停止のプロセスグループを回収する
    }
}

/// Tokio ランタイムに依存せず、プロセスグループ全体へ SIGTERM → 猶予 → SIGKILL を送って停止する。
pub(crate) fn terminate_process_group_blocking(pgid: Pid, grace: Duration) {
    if !is_group_alive(pgid) {
        return;
    }

    if let Err(err) = send_group_signal(pgid, Signal::SIGTERM) {
        tracing::warn!(pgid = pgid.as_raw(), error = %err, "SIGTERM の送信に失敗");
    }

    let deadline = std::time::Instant::now() + grace;
    loop {
        if !is_group_alive(pgid) {
            return;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep((deadline - now).min(BLOCKING_REAP_POLL_INTERVAL));
    }

    tracing::debug!(
        pgid = pgid.as_raw(),
        "猶予時間を過ぎたため回収スレッドから SIGKILL を送信"
    );
    if let Err(err) = send_group_signal(pgid, Signal::SIGKILL) {
        tracing::warn!(pgid = pgid.as_raw(), error = %err, "SIGKILL の送信に失敗");
    }

    let kill_deadline = std::time::Instant::now() + BLOCKING_SIGKILL_REAP_WAIT;
    loop {
        if !is_group_alive(pgid) {
            return;
        }
        let now = std::time::Instant::now();
        if now >= kill_deadline {
            let _ = send_group_signal(pgid, Signal::SIGKILL);
            break;
        }
        std::thread::sleep((kill_deadline - now).min(BLOCKING_REAP_POLL_INTERVAL));
    }
}

enum ServerBackend {
    Managed {
        config: ServerConfig,
        http: reqwest::Client,
        running: Mutex<Option<Box<RunningServer>>>,
    },
    Fixed(ServerEndpoint),
}

/// 共有 OpenCode サーバーのライフサイクルを管理する。
pub struct ServerManager {
    backend: ServerBackend,
}

impl fmt::Debug for ServerManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.backend {
            ServerBackend::Managed { config, .. } => f
                .debug_struct("ServerManager::Managed")
                .field("config", config)
                .finish(),
            ServerBackend::Fixed(ep) => f
                .debug_struct("ServerManager::Fixed")
                .field("endpoint", ep)
                .finish(),
        }
    }
}

impl ServerManager {
    /// 子プロセスとして `opencode serve` を管理するマネージャを作る。
    pub fn new_managed(config: ServerConfig, http: reqwest::Client) -> Self {
        Self {
            backend: ServerBackend::Managed {
                config,
                http,
                running: Mutex::new(None),
            },
        }
    }

    /// 起動済みの接続先をそのまま使うマネージャを作る（主にテスト用）。
    pub fn new_fixed(endpoint: ServerEndpoint) -> Self {
        Self {
            backend: ServerBackend::Fixed(endpoint),
        }
    }

    /// サーバーが稼働していることを保証し、接続先を返す。
    ///
    /// 未起動または異常終了していれば新しく起動し直す。
    pub async fn ensure_ready(&self) -> Result<ServerEndpoint, HarnessError> {
        let ServerBackend::Managed {
            config,
            http,
            running,
        } = &self.backend
        else {
            return match &self.backend {
                ServerBackend::Fixed(ep) => Ok(ep.clone()),
                ServerBackend::Managed { .. } => unreachable!(),
            };
        };

        let mut guard = running.lock().await;
        if let Some(server) = guard.as_mut()
            && server.is_alive()
        {
            return Ok(server.endpoint.clone());
        }
        if let Some(mut dead_server) = guard.take() {
            tracing::warn!(
                base_url = %dead_server.endpoint.base_url,
                "OpenCode サーバーが異常終了していたため起動し直します"
            );
            dead_server.terminate().await;
        }

        let server = spawn_and_wait_ready(config, http).await?;
        let endpoint = server.endpoint.clone();
        *guard = Some(Box::new(server));
        Ok(endpoint)
    }

    /// 指定した接続先のサーバーがすでに死んでいればキャッシュを破棄して `true` を返す。
    pub async fn invalidate_if_dead(&self, failed_base_url: &str) -> bool {
        let ServerBackend::Managed { running, .. } = &self.backend else {
            return false;
        };

        let mut guard = running.lock().await;
        let should_invalidate = guard.as_mut().is_some_and(|server| {
            server.endpoint.base_url == failed_base_url && !server.is_alive()
        });
        if should_invalidate {
            if let Some(mut server) = guard.take() {
                server.terminate().await;
            }
            return true;
        }
        false
    }

    /// エラー詳細に添えるため、管理中サーバーの直近 stdout / stderr 末尾を返す。
    pub async fn output_tail_for(&self, base_url: &str) -> String {
        let ServerBackend::Managed { running, .. } = &self.backend else {
            return String::new();
        };

        let guard = running.lock().await;
        match guard.as_ref() {
            Some(server) if server.endpoint.base_url == base_url => server.output_tail(),
            _ => String::new(),
        }
    }

    /// 管理中の OpenCode サーバーをプロセスグループごと明示的に停止する。
    pub async fn shutdown(&self) {
        let ServerBackend::Managed { running, .. } = &self.backend else {
            return;
        };

        let mut guard = running.lock().await;
        if let Some(mut server) = guard.take() {
            server.terminate().await;
        }
    }
}

enum StartupAttemptError {
    Retryable(HarnessError),
    Fatal(HarnessError),
}

/// 空きポートを確保して `opencode serve` を起動し、`/api/info` が 200 を返すまで待つ。
///
/// ポート競合や起動待ち失敗が起きた場合は、新しい空きポートで最大 [`MAX_PORT_BIND_RETRIES`] 回まで
/// 起動し直す。
async fn spawn_and_wait_ready(
    config: &ServerConfig,
    http: &reqwest::Client,
) -> Result<RunningServer, HarnessError> {
    let bin = resolve_binary(&config.command)?;

    for retry in 0..=MAX_PORT_BIND_RETRIES {
        match spawn_and_wait_ready_once(&bin, config, http).await {
            Ok(server) => return Ok(server),
            Err(StartupAttemptError::Fatal(err)) => return Err(err),
            Err(StartupAttemptError::Retryable(err)) => {
                if retry < MAX_PORT_BIND_RETRIES {
                    tracing::warn!(
                        retry = retry + 1,
                        max_retries = MAX_PORT_BIND_RETRIES,
                        error = %err,
                        "OpenCode サーバーのポート競合または起動待ち失敗のため別ポートで再試行します"
                    );
                    continue;
                }
                return Err(err);
            }
        }
    }

    unreachable!("ループは必ず Ok または Err で終了する")
}

async fn spawn_and_wait_ready_once(
    bin: &Path,
    config: &ServerConfig,
    http: &reqwest::Client,
) -> Result<RunningServer, StartupAttemptError> {
    let port = config.pick_port().map_err(StartupAttemptError::Fatal)?;
    let password = generate_random_password().map_err(StartupAttemptError::Fatal)?;
    let base_url = format!("http://127.0.0.1:{port}");

    let mut cmd = Command::new(bin);
    cmd.args(["serve", "--hostname", "127.0.0.1", "--port"])
        .arg(port.to_string())
        .args(&config.extra_args)
        .env("OPENCODE_SERVER_PASSWORD", &password)
        .env_remove("OPENCODE_PASSWORD")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let child =
        ManagedChild::spawn_in_process_group(&mut cmd).map_err(StartupAttemptError::Fatal)?;
    let mut child = ChildGuard::new(child, config.shutdown_grace);

    let stdout_tail = Arc::new(StdMutex::new(Vec::new()));
    let stderr_tail = Arc::new(StdMutex::new(Vec::new()));
    let stdout_task = tokio::spawn(drain_stream_tail(
        child.take_stdout(),
        Arc::clone(&stdout_tail),
    ));
    let stderr_task = tokio::spawn(drain_stream_tail(
        child.take_stderr(),
        Arc::clone(&stderr_tail),
    ));

    let mut server = RunningServer {
        endpoint: ServerEndpoint {
            base_url: base_url.clone(),
            password: password.clone(),
        },
        child: Some(child),
        stdout_tail,
        stderr_tail,
        stdout_task,
        stderr_task,
        stopped: false,
    };

    let info_url = format!("{base_url}/api/info");
    let deadline = tokio::time::Instant::now() + config.startup_timeout;

    loop {
        if let Some(status) = server
            .child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
        {
            return Err(handle_early_exit(&mut server, status).await);
        }

        let now = tokio::time::Instant::now();
        if now >= deadline {
            let tail = server.output_tail();
            server.terminate().await;
            let msg = if tail.is_empty() {
                "OpenCode サーバーの起動がタイムアウトしました".to_string()
            } else {
                format!("OpenCode サーバーの起動がタイムアウトしました: {tail}")
            };
            return Err(StartupAttemptError::Retryable(HarnessError::CommandFailed(
                msg,
            )));
        }

        let probe_timeout = (deadline - now).min(READY_PROBE_TIMEOUT);
        enum ProbeOutcome {
            Exited(std::io::Result<ExitStatus>),
            Response(Result<reqwest::Response, reqwest::Error>),
        }

        let outcome = {
            let probe_fut = http
                .get(&info_url)
                .basic_auth(OPENCODE_BASIC_AUTH_USER, Some(&password))
                .timeout(probe_timeout)
                .send();
            match server.child.as_mut() {
                Some(child) => tokio::select! {
                    biased;
                    status = child.wait() => ProbeOutcome::Exited(status),
                    res = probe_fut => ProbeOutcome::Response(res),
                },
                None => ProbeOutcome::Response(probe_fut.await),
            }
        };

        match outcome {
            ProbeOutcome::Exited(Ok(status)) => {
                return Err(handle_early_exit(&mut server, status).await);
            }
            ProbeOutcome::Exited(Err(err)) => {
                server.terminate().await;
                return Err(StartupAttemptError::Fatal(HarnessError::Io(err)));
            }
            ProbeOutcome::Response(Ok(resp)) if resp.status().is_success() => {
                return Ok(server);
            }
            ProbeOutcome::Response(Ok(resp))
                if resp.status() == reqwest::StatusCode::UNAUTHORIZED =>
            {
                // 別プロセスが競合ポートで 401 を返した場合、少し待つと自分の子が
                // bind 失敗で終了する。子が生きていれば本物の認証エラーとして扱う。
                tokio::time::sleep(DRAIN_FLUSH_WAIT).await;
                if let Some(status) = server
                    .child
                    .as_mut()
                    .and_then(|c| c.try_wait().ok().flatten())
                {
                    return Err(handle_early_exit(&mut server, status).await);
                }
                server.terminate().await;
                return Err(StartupAttemptError::Fatal(HarnessError::Protocol(
                    "OpenCode サーバーの Basic 認証が拒否されました（401 Unauthorized）"
                        .to_string(),
                )));
            }
            ProbeOutcome::Response(Ok(_) | Err(_)) => {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    continue;
                }
                let sleep_for = remaining.min(READY_POLL_INTERVAL);
                if let Some(child) = server.child.as_mut() {
                    tokio::select! {
                        biased;
                        status = child.wait() => {
                            match status {
                                Ok(status) => {
                                    return Err(handle_early_exit(&mut server, status).await);
                                }
                                Err(err) => {
                                    server.terminate().await;
                                    return Err(StartupAttemptError::Fatal(HarnessError::Io(err)));
                                }
                            }
                        }
                        () = tokio::time::sleep(sleep_for) => {}
                    }
                } else {
                    tokio::time::sleep(sleep_for).await;
                }
            }
        }
    }
}

async fn handle_early_exit(server: &mut RunningServer, status: ExitStatus) -> StartupAttemptError {
    tokio::time::sleep(DRAIN_FLUSH_WAIT).await;
    let tail = server.output_tail();
    server.terminate().await;
    let msg = if tail.is_empty() {
        format!("OpenCode サーバーが起動前に終了しました（{status}）")
    } else {
        format!("OpenCode サーバーが起動前に終了しました（{status}）: {tail}")
    };
    let err = HarnessError::CommandFailed(msg);
    if is_port_conflict_output(&tail) {
        StartupAttemptError::Retryable(err)
    } else {
        StartupAttemptError::Fatal(err)
    }
}

fn is_port_conflict_output(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("eaddrinuse")
        || lower.contains("addrinuse")
        || lower.contains("address already in use")
        || (lower.contains("port") && lower.contains("in use"))
        || output.contains("アドレスは既に使用されています")
        || output.contains("既に使用中")
}

pub(crate) fn pick_free_port() -> Result<u16, HarnessError> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(HarnessError::Io)?;
    let port = listener.local_addr().map_err(HarnessError::Io)?.port();
    Ok(port)
}

/// 起動ごとの認証パスワードを CSPRNG から 64 桁の 16 進文字列で生成する。
pub fn generate_random_password() -> Result<String, HarnessError> {
    let mut bytes = [0u8; PASSWORD_RANDOM_BYTES];
    getrandom::fill(&mut bytes).map_err(|err| {
        HarnessError::Io(std::io::Error::other(format!(
            "乱数パスワードの生成に失敗しました: {err}"
        )))
    })?;
    let mut hex = String::with_capacity(PASSWORD_RANDOM_BYTES * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// stdout / stderr のパイプ詰まりを防ぎつつ末尾の数 KiB だけ保持する。
async fn drain_stream_tail<R: AsyncRead + Unpin>(stream: Option<R>, buf: Arc<StdMutex<Vec<u8>>>) {
    let Some(mut reader) = stream else {
        return;
    };
    let mut chunk = [0u8; 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Ok(mut guard) = buf.lock() {
                    guard.extend_from_slice(&chunk[..n]);
                    if guard.len() > MAX_OUTPUT_CAPTURE_BYTES {
                        let overflow = guard.len() - MAX_OUTPUT_CAPTURE_BYTES;
                        guard.drain(..overflow);
                    }
                }
            }
        }
    }
}

fn read_tail_string(buf: &Arc<StdMutex<Vec<u8>>>) -> String {
    let Ok(guard) = buf.lock() else {
        return String::new();
    };
    String::from_utf8_lossy(&guard).trim().to_string()
}
