//! 接続タスク本体。接続 → `conn.hello` → `conn.welcome` →（再接続なら）`conn.resync`、
//! 再接続の待ち時間、無通信の監視を受け持つ。

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use remoru_protocol::conn::{ClientOs, ConnHello, ConnResync, ConnWelcome};
use remoru_protocol::{Envelope, ErrorCode, PROTOCOL_VERSION};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::{ConnCommand, ConnEnvelope, ConnEvent, IdGen};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 切断時の Close フレーム送信に掛ける上限時間。
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

/// 接続タスクの設定。テストでは時間を縮める。
#[derive(Debug, Clone)]
pub struct ConnOptions {
    pub client_os: ClientOs,
    pub client_version: String,
    /// 最後に何かを受け取ってからこの時間受け取れなければ切断とみなす（既定 70 秒）
    pub idle_timeout: Duration,
    /// 再接続の最初の待ち時間（既定 1 秒。倍にしていく）
    pub backoff_initial: Duration,
    /// 再接続の待ち時間の上限（既定 10 秒）
    pub backoff_max: Duration,
    /// `conn.welcome` を待つ上限（既定 10 秒）
    pub welcome_timeout: Duration,
    /// `conn.resync` の応答を待つ上限（既定 30 秒）
    pub resync_timeout: Duration,
    /// 認証後の書き込み（送信・Pong フラッシュ）の上限（既定 10 秒）
    pub write_timeout: Duration,
}

impl Default for ConnOptions {
    fn default() -> Self {
        Self {
            client_os: if cfg!(windows) {
                ClientOs::Windows
            } else {
                ClientOs::Linux
            },
            client_version: env!("CARGO_PKG_VERSION").to_string(),
            idle_timeout: Duration::from_secs(70),
            backoff_initial: Duration::from_secs(1),
            backoff_max: Duration::from_secs(10),
            welcome_timeout: Duration::from_secs(10),
            resync_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(10),
        }
    }
}

/// 書き込みがどの段階で行われるか（期限の選び方が変わる）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum WriteStage {
    /// `conn.welcome` 前（hello 送信・Pong フラッシュ）。welcome の期限だけで切る（write_timeout は足さない）
    PreWelcome { welcome_deadline: Instant },
    /// `conn.welcome` 後（送信・Pong フラッシュ・resync）。write_timeout と idle・resync の残りの早い方
    PostWelcome {
        idle_deadline: Instant,
        resync_deadline: Option<Instant>,
    },
}

/// 書き込みの上限時刻を決める純粋関数（本番の hello 送信・送信・Pong フラッシュが全部これを通る）。
pub(crate) fn write_deadline(stage: WriteStage, now: Instant, write_timeout: Duration) -> Instant {
    match stage {
        WriteStage::PreWelcome { welcome_deadline } => welcome_deadline,
        WriteStage::PostWelcome {
            idle_deadline,
            resync_deadline,
        } => effective_write_deadline(
            now,
            write_timeout,
            &std::iter::once(idle_deadline)
                .chain(resync_deadline)
                .collect::<Vec<_>>(),
        ),
    }
}

/// 書き込みの上限時刻を決める。
/// `now + write_timeout` と有効な他の期限のうち最も早い方を返す。
pub(crate) fn effective_write_deadline(
    now: Instant,
    write_timeout: Duration,
    active_deadlines: &[Instant],
) -> Instant {
    active_deadlines
        .iter()
        .copied()
        .fold(now + write_timeout, Instant::min)
}

/// `attempt` 回目（0 始まり）の再接続の待ち時間。初期値から倍にして上限で止める。
pub fn backoff_delay(options: &ConnOptions, attempt: u32) -> Duration {
    let mut delay = options.backoff_initial.min(options.backoff_max);
    for _ in 0..attempt {
        if delay.is_zero() || delay >= options.backoff_max {
            break;
        }
        delay = delay.saturating_mul(2).min(options.backoff_max);
    }
    delay
}

/// 接続タスクを起動する。`commands` が閉じたら接続を閉じて終わる。
pub fn spawn(
    options: ConnOptions,
    ids: IdGen,
    commands: mpsc::UnboundedReceiver<ConnCommand>,
    events: mpsc::UnboundedSender<ConnEnvelope>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(options, ids, commands, events))
}

#[derive(Clone)]
struct Target {
    url: String,
    token: String,
}

// トークンをログやエラー文に出さないため Debug は手書きで伏せる。
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("url", &self.url)
            .field("token", &"***")
            .finish()
    }
}

enum NextAction {
    Idle,
    Connect { reconnect: bool },
    BackoffReconnect,
    Exit,
}

/// 書き込み 1 回の結果。
enum WriteOutcome {
    Ok,
    /// 失敗または期限切れ
    Failed,
    /// 書き込み待ちの間に Send 以外のコマンドが来た（`None` はコマンドチャネルが閉じた）
    Interrupted(Option<ConnCommand>),
}

/// 書き込みを期限付きで待つ。待っている間も Send 以外のコマンドで中断できる
/// （詰まった書き込みが Disconnect を足止めしない）。Send は順序を保って `pending` に積む。
async fn guarded_write<F>(
    commands: &mut mpsc::UnboundedReceiver<ConnCommand>,
    pending: &mut VecDeque<ConnCommand>,
    deadline: Instant,
    fut: F,
) -> WriteOutcome
where
    F: Future<Output = Result<(), WsError>>,
{
    tokio::pin!(fut);
    let sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            res = &mut fut => {
                return if res.is_ok() { WriteOutcome::Ok } else { WriteOutcome::Failed };
            }
            _ = &mut sleep => return WriteOutcome::Failed,
            cmd = commands.recv() => match cmd {
                None => return WriteOutcome::Interrupted(None),
                Some(c @ ConnCommand::Send { .. }) => pending.push_back(c),
                Some(other) => return WriteOutcome::Interrupted(Some(other)),
            },
        }
    }
}

/// 積んであるコマンドを先に返し、なければチャネルから受ける。
async fn next_command(
    commands: &mut mpsc::UnboundedReceiver<ConnCommand>,
    pending: &mut VecDeque<ConnCommand>,
) -> Option<ConnCommand> {
    if let Some(c) = pending.pop_front() {
        return Some(c);
    }
    commands.recv().await
}

struct ConnRunner {
    options: ConnOptions,
    commands: mpsc::UnboundedReceiver<ConnCommand>,
    pending: VecDeque<ConnCommand>,
    events: mpsc::UnboundedSender<ConnEnvelope>,
    /// 直近に受けた `Connect` の世代（イベントに付けて返す）
    generation: u64,
    target: Option<Target>,
    has_connected_once: bool,
    last_seq: u64,
    chunk_marks: HashMap<String, u64>,
    ids: IdGen,
    backoff_attempt: u32,
}

impl ConnRunner {
    fn new(
        options: ConnOptions,
        ids: IdGen,
        commands: mpsc::UnboundedReceiver<ConnCommand>,
        events: mpsc::UnboundedSender<ConnEnvelope>,
    ) -> Self {
        Self {
            options,
            commands,
            pending: VecDeque::new(),
            events,
            generation: 0,
            target: None,
            has_connected_once: false,
            last_seq: 0,
            chunk_marks: HashMap::new(),
            ids,
            backoff_attempt: 0,
        }
    }

    fn emit(&self, event: ConnEvent) -> bool {
        self.events
            .send(ConnEnvelope {
                generation: self.generation,
                event,
            })
            .is_ok()
    }

    /// `Shutdown`：ループを抜けて終わる（`run` が終わると ev_tx も drop される）。
    fn shutdown(&self) -> NextAction {
        NextAction::Exit
    }

    /// `Closed` を出して再接続待ちへ（イベントの受け手がいなければ終了）。
    fn closed_then_backoff(&self) -> NextAction {
        if self.emit(ConnEvent::Closed) {
            NextAction::BackoffReconnect
        } else {
            NextAction::Exit
        }
    }

    fn accept_chunk(&mut self, env: &Envelope) -> bool {
        let Some(run_id) = env.data.get("runId").and_then(|v| v.as_str()) else {
            return true;
        };
        match env.kind.as_str() {
            "chat.done" | "shell.exit" => {
                self.chunk_marks.remove(run_id);
            }
            "chat.chunk" | "shell.chunk" => {
                if let Some(index) = env
                    .data
                    .get("chunkIndex")
                    .and_then(|v| v.as_u64())
                    .filter(|index| *index <= 9_007_199_254_740_991)
                {
                    if self
                        .chunk_marks
                        .get(run_id)
                        .is_some_and(|mark| index <= *mark)
                    {
                        return false;
                    }
                    self.chunk_marks.insert(run_id.to_owned(), index);
                }
            }
            _ => {}
        }
        true
    }

    fn build_envelope(&mut self, kind: String, data: serde_json::Value) -> Envelope {
        let id = self.ids.next();
        Self::envelope_with_id(id, kind, data)
    }

    fn envelope_with_id(id: String, kind: String, data: serde_json::Value) -> Envelope {
        Envelope {
            v: PROTOCOL_VERSION,
            id,
            kind,
            r#ref: None,
            seq: None,
            data,
            error: None,
        }
    }

    fn apply_connect(&mut self, address: String, token: String, generation: u64) -> NextAction {
        self.generation = generation;
        let url = match super::url::ws_url(&address) {
            Ok(url) => url,
            Err(err) => {
                tracing::warn!(error = %err, "接続先アドレスの形式が不正なため接続を中止しました");
                self.backoff_attempt = 0;
                if !self.emit(ConnEvent::Denied(ErrorCode::InvalidParam)) {
                    return NextAction::Exit;
                }
                return NextAction::Idle;
            }
        };
        let host_changed = self.target.as_ref().is_some_and(|prev| prev.url != url);
        if host_changed {
            self.has_connected_once = false;
            self.last_seq = 0;
            self.chunk_marks.clear();
            // 直後の Connecting より前に出す（画面側が接続状態を初期化する）
            if !self.emit(ConnEvent::TargetChanged) {
                return NextAction::Exit;
            }
        }
        self.target = Some(Target { url, token });
        self.backoff_attempt = 0;
        NextAction::Connect { reconnect: false }
    }

    fn apply_reconnect_here(&mut self) -> NextAction {
        if self.target.is_none() {
            tracing::debug!("接続先が未設定のため ReconnectHere を無視しました");
            return NextAction::Idle;
        }
        self.backoff_attempt = 0;
        NextAction::Connect { reconnect: false }
    }

    /// 明示的な Disconnect：`Stopped` を出して待機へ。
    fn stop(&mut self) -> NextAction {
        self.backoff_attempt = 0;
        if self.emit(ConnEvent::Stopped) {
            NextAction::Idle
        } else {
            NextAction::Exit
        }
    }

    /// 書き込み待ちを中断したコマンドを処理する（接続は閉じる）。
    async fn handle_interrupt(
        &mut self,
        ws: &mut WsStream,
        cmd: Option<ConnCommand>,
    ) -> NextAction {
        close_ws(ws).await;
        match cmd {
            None => NextAction::Exit,
            Some(ConnCommand::Connect {
                address,
                token,
                generation,
            }) => self.apply_connect(address, token, generation),
            Some(ConnCommand::Shutdown) => self.shutdown(),
            Some(ConnCommand::ReconnectHere) => self.apply_reconnect_here(),
            Some(ConnCommand::Disconnect) => self.stop(),
            // Send は `guarded_write` が積むのでここには来ない
            Some(ConnCommand::Send { .. }) => NextAction::BackoffReconnect,
        }
    }

    /// 書き込み結果を処理する。続行できるなら `None`。
    async fn finish_write(
        &mut self,
        ws: &mut WsStream,
        outcome: WriteOutcome,
        what: &str,
    ) -> Option<NextAction> {
        match outcome {
            WriteOutcome::Ok => None,
            WriteOutcome::Failed => {
                tracing::warn!(what, "書き込みに失敗または期限切れのため切断します");
                close_ws(ws).await;
                Some(self.closed_then_backoff())
            }
            WriteOutcome::Interrupted(cmd) => Some(self.handle_interrupt(ws, cmd).await),
        }
    }

    async fn write_envelope(
        &mut self,
        ws: &mut WsStream,
        env: &Envelope,
        deadline: Instant,
    ) -> WriteOutcome {
        let json = match serde_json::to_string(env) {
            Ok(json) => json,
            Err(err) => {
                tracing::error!(error = %err, kind = %env.kind, "エンベロープの JSON 化に失敗しました");
                return WriteOutcome::Failed;
            }
        };
        guarded_write(
            &mut self.commands,
            &mut self.pending,
            deadline,
            ws.send(Message::Text(json.into())),
        )
        .await
    }

    async fn write_flush(&mut self, ws: &mut WsStream, deadline: Instant) -> WriteOutcome {
        guarded_write(&mut self.commands, &mut self.pending, deadline, ws.flush()).await
    }

    /// welcome 後の書き込みの期限（write_timeout と idle・resync の残りの早い方）。
    fn post_welcome_deadline(&self, idle: Instant, resync: Option<Instant>) -> Instant {
        write_deadline(
            WriteStage::PostWelcome {
                idle_deadline: idle,
                resync_deadline: resync,
            },
            Instant::now(),
            self.options.write_timeout,
        )
    }

    async fn run(mut self) {
        let mut action = NextAction::Idle;
        loop {
            action = match action {
                NextAction::Idle => self.wait_idle().await,
                NextAction::BackoffReconnect => self.wait_backoff().await,
                NextAction::Connect { reconnect } => self.connect_and_serve(reconnect).await,
                NextAction::Exit => break,
            };
        }
    }

    async fn wait_idle(&mut self) -> NextAction {
        loop {
            match self.commands.recv().await {
                None => return NextAction::Exit,
                Some(ConnCommand::Connect {
                    address,
                    token,
                    generation,
                }) => {
                    return self.apply_connect(address, token, generation);
                }
                Some(ConnCommand::Shutdown) => return self.shutdown(),
                Some(ConnCommand::ReconnectHere) => return self.apply_reconnect_here(),
                Some(ConnCommand::Disconnect) => {
                    // 既に停止中なので何も出さない
                    self.backoff_attempt = 0;
                }
                Some(ConnCommand::Send { kind, .. }) => {
                    tracing::debug!(kind = %kind, "未接続のため送信を破棄しました");
                }
            }
        }
    }

    async fn wait_backoff(&mut self) -> NextAction {
        let delay = backoff_delay(&self.options, self.backoff_attempt);
        self.backoff_attempt = self.backoff_attempt.saturating_add(1);
        tracing::debug!(delay_ms = delay.as_millis(), "再接続を待機します");

        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);

        loop {
            tokio::select! {
                _ = &mut sleep => {
                    return NextAction::Connect { reconnect: true };
                }
                cmd = self.commands.recv() => {
                    match cmd {
                        None => return NextAction::Exit,
                        Some(ConnCommand::Connect { address, token, generation }) => {
                            return self.apply_connect(address, token, generation);
                        }
                        Some(ConnCommand::Shutdown) => return self.shutdown(),
                        Some(ConnCommand::ReconnectHere) => return self.apply_reconnect_here(),
                        Some(ConnCommand::Disconnect) => return self.stop(),
                        Some(ConnCommand::Send { kind, .. }) => {
                            tracing::debug!(kind = %kind, "再接続待機中のため送信を破棄しました");
                        }
                    }
                }
            }
        }
    }

    async fn connect_and_serve(&mut self, reconnect: bool) -> NextAction {
        let Some(target) = self.target.clone() else {
            return NextAction::Idle;
        };
        self.pending.clear();

        if !self.emit(ConnEvent::Connecting { reconnect }) {
            return NextAction::Exit;
        }

        // 1. WebSocket ハンドシェイク（welcome_timeout を上限にし、コマンドも即時に受ける）
        let handshake = tokio::time::timeout(
            self.options.welcome_timeout,
            tokio_tungstenite::connect_async(&target.url),
        );
        tokio::pin!(handshake);

        let mut ws = loop {
            tokio::select! {
                res = &mut handshake => {
                    match res {
                        Ok(Ok((ws, _))) => break ws,
                        Ok(Err(err)) => {
                            tracing::warn!(error = %err, "WebSocket 接続に失敗しました");
                            return self.closed_then_backoff();
                        }
                        Err(_) => {
                            tracing::warn!("WebSocket ハンドシェイクがタイムアウトしました");
                            return self.closed_then_backoff();
                        }
                    }
                }
                cmd = self.commands.recv() => {
                    match cmd {
                        None => return NextAction::Exit,
                        Some(ConnCommand::Connect { address, token, generation }) => {
                            return self.apply_connect(address, token, generation);
                        }
                        Some(ConnCommand::Shutdown) => return self.shutdown(),
                        Some(ConnCommand::ReconnectHere) => return self.apply_reconnect_here(),
                        Some(ConnCommand::Disconnect) => return self.stop(),
                        Some(ConnCommand::Send { kind, .. }) => {
                            tracing::debug!(kind = %kind, "接続試行中のため送信を破棄しました");
                        }
                    }
                }
            }
        };

        // welcome の期限（hello 送信・Pong フラッシュもこの期限までの残り時間で切る）
        let welcome_deadline = Instant::now() + self.options.welcome_timeout;

        // 2. conn.hello を送信（トークンはログに出さない）
        let hello = ConnHello {
            token: target.token,
            client_version: self.options.client_version.clone(),
            client_os: self.options.client_os,
            user_agent: None,
        };
        let Ok(hello_data) = serde_json::to_value(&hello) else {
            tracing::error!("conn.hello のシリアライズに失敗しました");
            close_ws(&mut ws).await;
            return self.closed_then_backoff();
        };
        let hello_env = self.build_envelope("conn.hello".to_string(), hello_data);
        let hello_id = hello_env.id.clone();
        let hello_deadline = write_deadline(
            WriteStage::PreWelcome { welcome_deadline },
            Instant::now(),
            self.options.write_timeout,
        );
        let outcome = self
            .write_envelope(&mut ws, &hello_env, hello_deadline)
            .await;
        if let Some(next) = self.finish_write(&mut ws, outcome, "conn.hello").await {
            return next;
        }

        // 3. conn.welcome 待機 → 認証後の通常送受信ループ
        self.serve_connection(&mut ws, welcome_deadline, hello_id)
            .await
    }

    async fn serve_connection(
        &mut self,
        ws: &mut WsStream,
        welcome_deadline: Instant,
        hello_id: String,
    ) -> NextAction {
        let mut welcomed = false;
        let mut welcome_current_seq: u64 = 0;
        // 応答待ちの conn.resync（id, 期限）
        let mut pending_resync: Option<(String, Instant)> = None;
        // resync 応答待ちの間に届いた seq の最大（応答が成功したときだけカーソルに反映する）
        let mut pending_max_seq: u64 = 0;
        let mut idle_deadline = Instant::now() + self.options.idle_timeout;

        loop {
            let resync_deadline = pending_resync.as_ref().map(|(_, d)| *d);

            tokio::select! {
                cmd = next_command(&mut self.commands, &mut self.pending) => {
                    match cmd {
                        None => {
                            close_ws(ws).await;
                            return NextAction::Exit;
                        }
                        Some(ConnCommand::Connect { address, token, generation }) => {
                            close_ws(ws).await;
                            return self.apply_connect(address, token, generation);
                        }
                        Some(ConnCommand::Shutdown) => {
                            close_ws(ws).await;
                            return self.shutdown();
                        }
                        Some(ConnCommand::ReconnectHere) => {
                            close_ws(ws).await;
                            return self.apply_reconnect_here();
                        }
                        Some(ConnCommand::Disconnect) => {
                            close_ws(ws).await;
                            return self.stop();
                        }
                        Some(ConnCommand::Send { id, kind, data }) => {
                            if !welcomed {
                                tracing::debug!(kind = %kind, "conn.welcome 受信前のため送信を破棄しました");
                                continue;
                            }
                            let env = Self::envelope_with_id(id, kind, data);
                            let deadline = self.post_welcome_deadline(idle_deadline, resync_deadline);
                            let outcome = self.write_envelope(ws, &env, deadline).await;
                            if let Some(next) = self.finish_write(ws, outcome, "send").await {
                                return next;
                            }
                        }
                    }
                }

                _ = tokio::time::sleep_until(welcome_deadline), if !welcomed => {
                    tracing::warn!("conn.welcome の待機がタイムアウトしたため切断します");
                    close_ws(ws).await;
                    return self.closed_then_backoff();
                }

                _ = tokio::time::sleep_until(idle_deadline), if welcomed => {
                    tracing::warn!("ホストからの無通信が上限を超えたため切断します");
                    close_ws(ws).await;
                    return self.closed_then_backoff();
                }

                _ = tokio::time::sleep_until(resync_deadline.unwrap_or(idle_deadline)),
                    if resync_deadline.is_some() => {
                    // カーソルは据え置いて閉じる（次の resync は同じ起点から送る）
                    tracing::warn!("conn.resync の応答がタイムアウトしたため切断します");
                    close_ws(ws).await;
                    return self.closed_then_backoff();
                }

                incoming = ws.next() => {
                    let msg = match incoming {
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                            return self.closed_then_backoff();
                        }
                        Some(Ok(msg)) => msg,
                    };

                    if welcomed {
                        idle_deadline = Instant::now() + self.options.idle_timeout;
                    }

                    match msg {
                        Message::Ping(_) => {
                            // tungstenite が自動生成した Pong を即座に押し出す
                            let deadline = if welcomed {
                                self.post_welcome_deadline(idle_deadline, resync_deadline)
                            } else {
                                write_deadline(
                                    WriteStage::PreWelcome { welcome_deadline },
                                    Instant::now(),
                                    self.options.write_timeout,
                                )
                            };
                            let outcome = self.write_flush(ws, deadline).await;
                            if let Some(next) = self.finish_write(ws, outcome, "pong").await {
                                return next;
                            }
                        }
                        Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
                        Message::Close(_) => {
                            return self.closed_then_backoff();
                        }
                        Message::Text(text) => {
                            let Ok(env) = serde_json::from_str::<Envelope>(text.as_str()) else {
                                tracing::debug!("不正な JSON を受信したため破棄しました");
                                continue;
                            };

                            if env.kind == "conn.deny" {
                                let code = env
                                    .error
                                    .as_ref()
                                    .map(|e| e.code)
                                    .unwrap_or(ErrorCode::Internal);
                                tracing::warn!(?code, "ホストから conn.deny を受信しました");
                                close_ws(ws).await;
                                // Web 版 isAuthOrFatalDeny に合わせ、再接続しても直らない拒否だけ止める
                                let fatal = matches!(
                                    code,
                                    ErrorCode::AuthFailed
                                        | ErrorCode::ProtocolVersionMismatch
                                        | ErrorCode::InvalidParam
                                        | ErrorCode::Superseded
                                );
                                if !fatal {
                                    return self.closed_then_backoff();
                                }
                                if !self.emit(ConnEvent::Denied(code)) {
                                    return NextAction::Exit;
                                }
                                return NextAction::Idle;
                            }

                            if env.kind == "conn.welcome" && !welcomed {
                                if env.v != PROTOCOL_VERSION {
                                    tracing::warn!(
                                        host_v = env.v,
                                        client_v = PROTOCOL_VERSION,
                                        "conn.welcome のプロトコル版が違うため切断します"
                                    );
                                    close_ws(ws).await;
                                    if !self.emit(ConnEvent::Denied(ErrorCode::ProtocolVersionMismatch)) {
                                        return NextAction::Exit;
                                    }
                                    return NextAction::Idle;
                                }
                                if env.r#ref.as_deref() != Some(hello_id.as_str()) {
                                    tracing::warn!("conn.welcome の ref が hello と一致しないため切断します");
                                    close_ws(ws).await;
                                    return self.closed_then_backoff();
                                }
                                if env.error.is_some() {
                                    tracing::warn!("conn.welcome に error が付いているため切断します");
                                    close_ws(ws).await;
                                    return self.closed_then_backoff();
                                }
                                let Ok(welcome) = serde_json::from_value::<ConnWelcome>(env.data)
                                else {
                                    tracing::warn!("conn.welcome の data が不正なため切断します");
                                    close_ws(ws).await;
                                    return self.closed_then_backoff();
                                };

                                self.chunk_marks.retain(|run_id, _| {
                                    welcome.active_runs.iter().any(|run| &run.run_id == run_id)
                                });
                                let is_reconnect = self.has_connected_once;
                                self.backoff_attempt = 0;
                                welcomed = true;
                                welcome_current_seq = welcome.current_seq;
                                idle_deadline = Instant::now() + self.options.idle_timeout;

                                if !is_reconnect {
                                    self.has_connected_once = true;
                                    self.last_seq = self.last_seq.max(welcome.current_seq);
                                    if !self.emit(ConnEvent::Welcome {
                                        welcome,
                                        reconnect: false,
                                    }) {
                                        close_ws(ws).await;
                                        return NextAction::Exit;
                                    }
                                } else {
                                    let resync_from = self.last_seq;
                                    if !self.emit(ConnEvent::Welcome {
                                        welcome,
                                        reconnect: true,
                                    }) {
                                        close_ws(ws).await;
                                        return NextAction::Exit;
                                    }

                                    let resync_data =
                                        match serde_json::to_value(ConnResync { last_seq: resync_from }) {
                                            Ok(v) => v,
                                            Err(_) => {
                                                close_ws(ws).await;
                                                return self.closed_then_backoff();
                                            }
                                        };
                                    let resync_env =
                                        self.build_envelope("conn.resync".to_string(), resync_data);
                                    let resync_id = resync_env.id.clone();
                                    let sent_deadline = Instant::now() + self.options.resync_timeout;
                                    let deadline =
                                        self.post_welcome_deadline(idle_deadline, Some(sent_deadline));
                                    let outcome = self.write_envelope(ws, &resync_env, deadline).await;
                                    if let Some(next) =
                                        self.finish_write(ws, outcome, "conn.resync").await
                                    {
                                        return next;
                                    }
                                    pending_resync = Some((
                                        resync_id,
                                        Instant::now() + self.options.resync_timeout,
                                    ));
                                }
                                continue;
                            }

                            if env.kind == "conn.resync"
                                && pending_resync
                                    .as_ref()
                                    .is_some_and(|(id, _)| env.r#ref.as_deref() == Some(id.as_str()))
                            {
                                let confirmed = match env.error.as_ref() {
                                    None => true,
                                    Some(err) => err.code == ErrorCode::SeqTooOld,
                                };
                                if !confirmed {
                                    // 成功・SEQ_TOO_OLD 以外ではカーソルを据え置いて再接続する
                                    tracing::warn!(
                                        code = ?env.error.as_ref().map(|e| e.code),
                                        "conn.resync がエラーで返ったため切断します"
                                    );
                                    close_ws(ws).await;
                                    return self.closed_then_backoff();
                                }
                                pending_resync = None;
                                self.last_seq = self
                                    .last_seq
                                    .max(pending_max_seq)
                                    .max(welcome_current_seq);
                                pending_max_seq = 0;
                                let last_seq = self.last_seq;
                                let event = if env.error.is_none() {
                                    ConnEvent::ResyncDone { last_seq }
                                } else {
                                    ConnEvent::SeqTooOld { last_seq }
                                };
                                if !self.emit(event) {
                                    close_ws(ws).await;
                                    return NextAction::Exit;
                                }
                                continue;
                            }

                            if !welcomed {
                                tracing::debug!(
                                    kind = %env.kind,
                                    "conn.welcome より前のメッセージを破棄しました"
                                );
                                continue;
                            }

                            // 受理したメッセージだけカーソルに反映する（再同期中は応答まで確定しない）
                            if let Some(seq) = env.seq {
                                if pending_resync.is_some() {
                                    pending_max_seq = pending_max_seq.max(seq);
                                } else {
                                    self.last_seq = self.last_seq.max(seq);
                                }
                            }

                            if !self.accept_chunk(&env) {
                                continue;
                            }
                            if !self.emit(ConnEvent::Message(env)) {
                                close_ws(ws).await;
                                return NextAction::Exit;
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn close_ws(ws: &mut WsStream) {
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, ws.close(None)).await;
}

async fn run(
    options: ConnOptions,
    ids: IdGen,
    commands: mpsc::UnboundedReceiver<ConnCommand>,
    events: mpsc::UnboundedSender<ConnEnvelope>,
) {
    ConnRunner::new(options, ids, commands, events).run().await;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::Instant;

    use super::{ConnOptions, Target, WriteStage, backoff_delay, write_deadline};

    #[test]
    fn backoff_delay_doubles_and_caps_at_10s() {
        let options = ConnOptions::default();
        let expected_secs = [1, 2, 4, 8, 10, 10, 10];
        for (attempt, secs) in expected_secs.into_iter().enumerate() {
            assert_eq!(
                backoff_delay(&options, attempt as u32),
                Duration::from_secs(secs),
                "attempt={attempt}"
            );
        }
        // 極端に大きい attempt でもオーバーフローせず上限で止まる
        assert_eq!(backoff_delay(&options, 100), Duration::from_secs(10));
        assert_eq!(backoff_delay(&options, u32::MAX), Duration::from_secs(10));
    }

    #[test]
    fn target_debug_redacts_token() {
        let target = Target {
            url: "ws://dev-01:4649/remoru".to_string(),
            token: "secret-target-token-999".to_string(),
        };
        let rendered = format!("{target:?}");
        assert!(
            !rendered.contains("secret-target-token-999"),
            "トークンが Debug 出力に含まれてしまった: {rendered}"
        );
        assert!(rendered.contains("***"), "伏せ字が無い: {rendered}");
        assert!(
            rendered.contains("ws://dev-01:4649/remoru"),
            "URL が出力に含まれない: {rendered}"
        );
    }

    fn post(idle: Instant, resync: Option<Instant>) -> WriteStage {
        WriteStage::PostWelcome {
            idle_deadline: idle,
            resync_deadline: resync,
        }
    }

    #[test]
    fn write_deadline_post_welcome_picks_earliest_active_deadline() {
        let now = Instant::now();
        let write_timeout = Duration::from_secs(10);
        let far_idle = now + Duration::from_secs(70);
        let far_resync = now + Duration::from_secs(30);
        assert_eq!(
            write_deadline(post(far_idle, Some(far_resync)), now, write_timeout),
            now + write_timeout
        );
        let near_idle = now + Duration::from_secs(4);
        assert_eq!(
            write_deadline(post(near_idle, Some(far_resync)), now, write_timeout),
            near_idle
        );
        let near_resync = now + Duration::from_secs(2);
        assert_eq!(
            write_deadline(post(near_idle, Some(near_resync)), now, write_timeout),
            near_resync
        );
        assert_eq!(
            write_deadline(post(far_idle, None), now, write_timeout),
            now + write_timeout
        );
    }

    /// 指摘 6: welcome 前は write_timeout を足さず、welcome 期限だけで切る（期限を過ぎたら残り 0）
    #[test]
    fn write_deadline_pre_welcome_ignores_write_timeout_and_expires_at_welcome_deadline() {
        let now = Instant::now();
        let write_timeout = Duration::from_secs(10);
        let welcome_deadline = now + Duration::from_millis(300);
        let stage = WriteStage::PreWelcome { welcome_deadline };
        // write_timeout (10s) より welcome 期限が先なのでこちらになる
        assert_eq!(write_deadline(stage, now, write_timeout), welcome_deadline);
        // welcome 期限を過ぎた後も、期限は welcome 期限のまま（残り時間 0）
        let later = welcome_deadline + Duration::from_secs(1);
        let deadline = write_deadline(stage, later, write_timeout);
        assert_eq!(deadline, welcome_deadline);
        assert_eq!(deadline.saturating_duration_since(later), Duration::ZERO);
        // write_timeout の長短に関わらず期限は welcome 期限そのもの
        assert_eq!(
            write_deadline(stage, now, Duration::from_millis(50)),
            welcome_deadline
        );
        assert_eq!(
            write_deadline(stage, now, Duration::from_secs(3600)),
            welcome_deadline
        );
    }
}
