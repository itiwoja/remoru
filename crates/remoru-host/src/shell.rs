//! シェルコマンド実行エンジン（`shell.exec` / `shell.chunk` / `shell.exit` / `shell.abort`）。
//!
//! 仕様は docs/design/05_api.md「AI・チャット・シェル」「再接続と再同期」、
//! docs/design/01_requirements.md「シェル」、docs/design/04_data.md「メッセージ」。

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use remoru_protocol::chat::{
    ShellAbort, ShellChunk, ShellExec, ShellExecResponse, ShellExit, ShellExitStatus, ShellOutput,
    ShellOutputResponse,
};
use remoru_protocol::conn::{ActiveRun, RunKind};
use remoru_protocol::hist::{HistKind, HistRole, HistStatus};
use remoru_protocol::{Envelope, ErrorCode, PROTOCOL_VERSION};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{oneshot, watch};

use crate::filesvc::RunWatchGuard;
use crate::id::new_ulid;
use crate::session::DispatchContext;
use crate::store::model::{NewMessage, SHELL_CHUNK_SIZE};

/// 1 回の pipe read で読む最大バイト数（64 KiB）。
const PIPE_READ_BUF_SIZE: usize = SHELL_CHUNK_SIZE;

/// ストアへまとめて書き出すバイト数のしきい値（256 KiB = 4 チャンク分）。
/// `StoreHandle::append_shell_output` が内部で 64 KiB 単位に分割し 160 チャンク上限を保つ。
const STORE_FLUSH_THRESHOLD: usize = SHELL_CHUNK_SIZE * 4;

/// 少量出力が続くコマンドでも履歴へ定期反映するためのフラッシュ間隔。
const STORE_FLUSH_INTERVAL: Duration = Duration::from_millis(100);

/// 中断時に SIGINT を送ってから、グループが残っていれば SIGKILL を送るまでの猶予。
/// `sh -c` 内で `&` 起動した子は SIGINT を無視するため、SIGINT だけでは止まらない。
const ABORT_KILL_GRACE: Duration = Duration::from_secs(3);

/// 本体プロセスを回収した後、パイプの残り出力を読み続ける上限時間。
/// `npm run dev &` のようにバックグラウンドの子孫がパイプを持ち続けても、
/// これを過ぎたら読み取りを打ち切って `shell.exit` を確定させる。
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// 実行中のシェル 1 件の管理情報。
struct ActiveShellEntry {
    session_id: String,
    abort_tx: Option<oneshot::Sender<()>>,
    /// 実行タスクが終わる（`shell.exit` を記録し終える）と送信側が drop され、`changed()` が Err を返す。
    done_rx: watch::Receiver<()>,
}

#[cfg(test)]
type BeforeRegisterHook = Arc<Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>>;

/// シェル実行を管理するランナー。
#[derive(Clone, Default)]
pub struct ShellRunner {
    active_runs: Arc<Mutex<HashMap<String, ActiveShellEntry>>>,
    #[cfg(test)]
    before_register_hook: BeforeRegisterHook,
}

impl ShellRunner {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn set_before_register_hook(
        &self,
        reached: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        let mut guard = self
            .before_register_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some((reached, release));
    }

    /// 現在動いているシェル実行の一覧（`conn.welcome.activeRuns` 向け）。
    #[allow(dead_code)]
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
                kind: RunKind::Shell,
            })
            .collect()
    }

    /// `session_ids` のセッションで動いているシェルをすべて中断し、終わりを待つ。
    ///
    /// 中断は `shell.abort` と同じ（SIGINT → `ABORT_KILL_GRACE` 後に SIGKILL）。
    /// 待つのは実行タスクが `active_runs` から外れ、`shell.exit` を記録し終えるまで。
    /// すべて終わったら `true`、`timeout` を過ぎたら warn を出して `false` を返す。
    pub async fn abort_sessions_and_wait(&self, session_ids: &[String], timeout: Duration) -> bool {
        let waits: Vec<(String, watch::Receiver<()>)> = {
            let mut guard = self
                .active_runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .iter_mut()
                .filter(|(_, entry)| session_ids.contains(&entry.session_id))
                .map(|(run_id, entry)| {
                    if let Some(tx) = entry.abort_tx.take() {
                        let _ = tx.send(());
                    }
                    (run_id.clone(), entry.done_rx.clone())
                })
                .collect()
        };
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
                "シェルの中断が期限内に終わりませんでした"
            );
            return false;
        }
        true
    }

    /// 完了済みの同一セッション内シェル出力を、固定長のバイトページで返す。
    pub async fn handle_output(&self, ctx: &DispatchContext, req: Envelope) {
        let payload: ShellOutput = match serde_json::from_value(req.data.clone()) {
            Ok(value) => value,
            Err(err) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    format!("shell.output: {err}"),
                    None,
                )
                .await;
                return;
            }
        };
        let offset = match usize::try_from(payload.offset) {
            Ok(offset) => offset,
            Err(_) => {
                ctx.reply_error(&req, ErrorCode::InvalidParam, "offset が大きすぎます", None)
                    .await;
                return;
            }
        };
        // msg は session_id と seq の組で引く。他セッションの同じ seq や chat は対象外。
        let message = match ctx
            .store()
            .get_message(payload.session_id.clone(), payload.seq)
            .await
        {
            Ok(Some(message)) if message.kind == HistKind::Shell => message,
            Ok(_) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::NotFound,
                    "シェル履歴が見つかりません",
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
        // 実行中は先頭の破棄が発生するため offset が安定しない。
        if message.status == HistStatus::Running {
            ctx.reply_error(
                &req,
                ErrorCode::InvalidParam,
                "実行中の出力は読み取れません",
                None,
            )
            .await;
            return;
        }
        // JSON のエスケープは最大 6 倍。256 KiB なら 16 MiB を大幅に下回る。
        const PAGE_BYTES: usize = 256 * 1024;
        let (mut bytes, mut has_more) = match ctx
            .store()
            .read_shell_output_page(payload.session_id, payload.seq, offset, PAGE_BYTES)
            .await
        {
            Ok(page) => page,
            Err(err) => {
                ctx.reply_error(&req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };
        // 不正バイトは lossy とするが、ページ末尾で分断された UTF-8 は次ページに回す。
        if has_more {
            let mut pos = 0;
            while pos < bytes.len() {
                match std::str::from_utf8(&bytes[pos..]) {
                    Ok(_) => break,
                    Err(err) => {
                        pos += err.valid_up_to();
                        match err.error_len() {
                            Some(len) => pos += len,
                            None => {
                                bytes.truncate(pos);
                                break;
                            }
                        }
                    }
                }
            }
        }
        if bytes.is_empty() {
            has_more = false;
        }
        let response = ShellOutputResponse {
            data: String::from_utf8_lossy(&bytes).into_owned(),
            next_offset: has_more.then_some(payload.offset + bytes.len() as u64),
        };
        ctx.reply_ok(
            &req,
            serde_json::to_value(response).expect("shell output serializes"),
        )
        .await;
    }

    /// `shell.exec` を処理し、ワークツリーを cwd として子プロセスを起動する。
    pub async fn handle_exec(&self, ctx: &DispatchContext, req: Envelope) {
        let payload: ShellExec = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    format!("shell.exec のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        if payload.command.trim().is_empty() {
            ctx.reply_error(
                &req,
                ErrorCode::InvalidParam,
                "実行するコマンドが空です",
                None,
            )
            .await;
            return;
        }

        // セッション単位のゲートを取り、巻き戻し中なら受信ループを止めず即拒否する。
        // 取得できたガードは active_runs 登録と実行タスクの spawn まで保持し、
        // 巻き戻しの中断対象から漏れるのを防ぐ。
        let Some(_start_guard) = ctx.try_enter_session_start(&payload.session_id) else {
            ctx.reply_error(
                &req,
                ErrorCode::Internal,
                "このセッションは巻き戻し中のためシェルを実行できません",
                None,
            )
            .await;
            return;
        };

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

        let file_watch = ctx
            .begin_file_watch(&session.session_id, &worktree_path)
            .await;

        let mut cmd = build_shell_command(&payload.command, &worktree_path);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::Internal,
                    format!("シェルの起動に失敗しました: {err}"),
                    None,
                )
                .await;
                return;
            }
        };
        let saved_pgid = SavedPgid::from_child(&child);

        let msg_record = match ctx
            .store()
            .append_message(
                session.repo_id.clone(),
                session.session_id.clone(),
                NewMessage {
                    role: HistRole::User,
                    kind: HistKind::Shell,
                    content: payload.command.clone(),
                    harness: None,
                    model: None,
                    effort: None,
                    status: HistStatus::Running,
                    exit_code: None,
                    output_bytes: Some(0),
                    output_truncated: Some(false),
                    created_at: now_epoch_ms(),
                },
            )
            .await
        {
            Ok(rec) => rec,
            Err(err) => {
                // 子孫まで止めるためプロセスグループごと SIGKILL する
                signal_pgid(saved_pgid, PgSignal::Kill);
                let _ = child.start_kill();
                let _ = child.wait().await;
                ctx.reply_error(&req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        let run_id = new_ulid();
        let (abort_tx, abort_rx) = oneshot::channel();
        let (done_tx, done_rx) = watch::channel(());
        #[cfg(test)]
        {
            let hook = {
                let mut guard = self
                    .before_register_hook
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.take()
            };
            if let Some((reached, release)) = hook {
                reached.notify_one();
                release.notified().await;
            }
        }
        {
            let mut guard = self
                .active_runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(
                run_id.clone(),
                ActiveShellEntry {
                    session_id: session.session_id.clone(),
                    abort_tx: Some(abort_tx),
                    done_rx,
                },
            );
        }
        ctx.gateway().notify_status_changed();

        let resp = serde_json::to_value(ShellExecResponse {
            run_id: run_id.clone(),
        })
        .unwrap_or(serde_json::Value::Null);
        ctx.reply_ok(&req, resp).await;

        let task_ctx = ctx.clone();
        let active_runs = Arc::clone(&self.active_runs);
        tokio::spawn(async move {
            // shell.exit の記録まで終えたら drop して待ち手に知らせる
            let _done = done_tx;
            run_shell_task(
                task_ctx,
                active_runs,
                session.session_id,
                run_id,
                msg_record.seq,
                child,
                saved_pgid,
                abort_rx,
                file_watch,
            )
            .await;
        });
    }

    /// `shell.abort` を処理し、対象プロセスグループへ SIGINT を送る
    /// （猶予 `ABORT_KILL_GRACE` 後もグループが残っていれば SIGKILL）。
    ///
    /// 終わっている・知らない `runId` でも成功を返す（docs/design/05_api.md）。
    pub async fn handle_abort(&self, ctx: &DispatchContext, req: Envelope) {
        let payload: ShellAbort = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    &req,
                    ErrorCode::InvalidParam,
                    format!("shell.abort のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        let tx = {
            let mut guard = self
                .active_runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_mut(&payload.run_id)
                .and_then(|entry| entry.abort_tx.take())
        };
        if let Some(tx) = tx {
            let _ = tx.send(());
        }

        ctx.reply_empty(&req).await;
    }
}

/// `shell.exit.truncated` はストア側の切り捨てとゲートウェイ側 chunk 貯めの切り捨ての OR。
pub(crate) fn combine_truncated(store_truncated: bool, gateway_truncated: bool) -> bool {
    store_truncated || gateway_truncated
}

fn build_shell_command(command: &str, cwd: &std::path::Path) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

/// `spawn` 直後に確保したプロセスグループ ID（Unix のみ有効）。
#[derive(Clone, Copy, Debug)]
struct SavedPgid {
    #[cfg(unix)]
    pgid: Option<nix::unistd::Pid>,
}

impl SavedPgid {
    fn from_child(child: &tokio::process::Child) -> Self {
        #[cfg(unix)]
        {
            let pgid = child
                .id()
                .and_then(|pid| i32::try_from(pid).ok())
                .filter(|&raw| raw > 0)
                .map(nix::unistd::Pid::from_raw);
            Self { pgid }
        }
        #[cfg(not(unix))]
        {
            let _ = child;
            Self {}
        }
    }
}

/// プロセスグループへ送るシグナル。
#[derive(Clone, Copy, Debug)]
enum PgSignal {
    Interrupt,
    Kill,
}

/// 保持したプロセスグループへシグナルを送る。
///
/// 本体を回収した後は PGID が再利用されうるため、送る前に `kill(-pgid, 0)` で
/// グループの生存を確かめ、居なければ何もしない。
fn signal_pgid(saved_pgid: SavedPgid, sig: PgSignal) {
    #[cfg(unix)]
    if let Some(pgid) = saved_pgid.pgid
        && pgid.as_raw() > 0
        && pgid != nix::unistd::getpgrp()
    {
        use nix::sys::signal::{Signal, killpg};
        if killpg(pgid, None).is_err() {
            return;
        }
        let signal = match sig {
            PgSignal::Interrupt => Signal::SIGINT,
            PgSignal::Kill => Signal::SIGKILL,
        };
        match killpg(pgid, signal) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
            Err(err) => {
                tracing::debug!(
                    pgid = pgid.as_raw(),
                    signal = ?signal,
                    error = %err,
                    "プロセスグループへのシグナル送信に失敗しました"
                );
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (saved_pgid, sig);
}

/// チャンク境界で途切れた UTF-8 マルチバイト文字を壊さずに文字列化するデコーダ。
#[derive(Default)]
struct Utf8StreamDecoder {
    pending: Vec<u8>,
}

impl Utf8StreamDecoder {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&self.pending[..valid_up_to]) {
                            out.push_str(valid);
                        }
                        self.pending.drain(..valid_up_to);
                    }
                    if let Some(invalid_len) = err.error_len() {
                        out.push('\u{FFFD}');
                        let drop_len = invalid_len.min(self.pending.len());
                        self.pending.drain(..drop_len);
                    } else {
                        // 末尾に不完全なマルチバイト文字が残っているので次のチャンクを待つ
                        break;
                    }
                }
            }
        }
        out
    }

    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let s = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        s
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_shell_task(
    ctx: DispatchContext,
    active_runs: Arc<Mutex<HashMap<String, ActiveShellEntry>>>,
    session_id: String,
    run_id: String,
    msg_seq: u64,
    mut child: tokio::process::Child,
    saved_pgid: SavedPgid,
    abort_rx: oneshot::Receiver<()>,
    file_watch: Option<RunWatchGuard>,
) {
    // shell.exit を記録した後、関数を抜けるときに chunk の貯めを捨てる（途中で抜けても残さない）
    let _chunks = ctx.gateway().run_guard(&run_id);
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut out_buf = vec![0u8; PIPE_READ_BUF_SIZE];
    let mut err_buf = vec![0u8; PIPE_READ_BUF_SIZE];
    let mut out_dec = Utf8StreamDecoder::default();
    let mut err_dec = Utf8StreamDecoder::default();

    let mut pending_store: Vec<u8> = Vec::new();
    let mut store_truncated = false;
    let mut aborted = false;
    let mut abort_rx_opt = Some(abort_rx);
    let mut exit_status: Option<std::io::Result<ExitStatus>> = None;
    // 本体を回収した時刻（パイプ読み取りの打ち切り期限の起点）
    let mut reaped_at: Option<tokio::time::Instant> = None;
    // 中断後、SIGKILL へ切り替える期限（送ったら None に戻す）
    let mut kill_deadline: Option<tokio::time::Instant> = None;

    // パイプ読み取りと child.wait() を並行させ、本体が先に終了して子孫がパイプを保持しても
    // 本体がゾンビのまま残らないよう直ちに回収する。
    // spawn 直後に確保した saved_pgid を使うことで、回収後も子孫プロセスグループへシグナルを送れる。
    // 回収後のパイプ読み取りは PIPE_DRAIN_TIMEOUT で打ち切る（中断中は SIGKILL 送信後まで延ばす）。
    while stdout.is_some() || stderr.is_some() || exit_status.is_none() {
        let has_pending = !pending_store.is_empty();
        let drain_deadline = reaped_at.map(|t| {
            let base = t + PIPE_DRAIN_TIMEOUT;
            match kill_deadline {
                Some(k) => base.max(k + PIPE_DRAIN_TIMEOUT),
                None => base,
            }
        });
        tokio::select! {
            biased;
            res = async {
                abort_rx_opt.as_mut().expect("abort_rx_opt is Some").await
            }, if abort_rx_opt.is_some() => {
                abort_rx_opt = None;
                if res.is_ok() {
                    aborted = true;
                    signal_pgid(saved_pgid, PgSignal::Interrupt);
                    kill_deadline = Some(tokio::time::Instant::now() + ABORT_KILL_GRACE);
                }
            }
            status = child.wait(), if exit_status.is_none() => {
                exit_status = Some(status);
                reaped_at = Some(tokio::time::Instant::now());
            }
            _ = tokio::time::sleep_until(kill_deadline.unwrap_or_else(tokio::time::Instant::now)),
                if kill_deadline.is_some() => {
                kill_deadline = None;
                // SIGINT を無視する子孫が残っていればグループごと SIGKILL する
                signal_pgid(saved_pgid, PgSignal::Kill);
            }
            _ = tokio::time::sleep_until(drain_deadline.unwrap_or_else(tokio::time::Instant::now)),
                if drain_deadline.is_some() => {
                // バックグラウンドの子孫がパイプを持ち続けても exit を確定させる
                for dec in [&mut out_dec, &mut err_dec] {
                    let tail = dec.finish();
                    if !tail.is_empty() {
                        send_shell_chunk(&ctx, &session_id, &run_id, tail).await;
                    }
                }
                stdout = None;
                stderr = None;
            }
            res = async {
                stdout.as_mut().expect("stdout is Some").read(&mut out_buf).await
            }, if stdout.is_some() => {
                match res {
                    Ok(0) | Err(_) => {
                        let tail = out_dec.finish();
                        if !tail.is_empty() {
                            send_shell_chunk(&ctx, &session_id, &run_id, tail).await;
                        }
                        stdout = None;
                    }
                    Ok(n) => {
                        pending_store.extend_from_slice(&out_buf[..n]);
                        let text = out_dec.push(&out_buf[..n]);
                        if !text.is_empty() {
                            send_shell_chunk(&ctx, &session_id, &run_id, text).await;
                        }
                        if pending_store.len() >= STORE_FLUSH_THRESHOLD {
                            flush_store_output(
                                &ctx,
                                &session_id,
                                msg_seq,
                                &mut pending_store,
                                &mut store_truncated,
                            )
                            .await;
                        }
                    }
                }
            }
            res = async {
                stderr.as_mut().expect("stderr is Some").read(&mut err_buf).await
            }, if stderr.is_some() => {
                match res {
                    Ok(0) | Err(_) => {
                        let tail = err_dec.finish();
                        if !tail.is_empty() {
                            send_shell_chunk(&ctx, &session_id, &run_id, tail).await;
                        }
                        stderr = None;
                    }
                    Ok(n) => {
                        pending_store.extend_from_slice(&err_buf[..n]);
                        let text = err_dec.push(&err_buf[..n]);
                        if !text.is_empty() {
                            send_shell_chunk(&ctx, &session_id, &run_id, text).await;
                        }
                        if pending_store.len() >= STORE_FLUSH_THRESHOLD {
                            flush_store_output(
                                &ctx,
                                &session_id,
                                msg_seq,
                                &mut pending_store,
                                &mut store_truncated,
                            )
                            .await;
                        }
                    }
                }
            }
            _ = tokio::time::sleep(STORE_FLUSH_INTERVAL), if has_pending => {
                flush_store_output(
                    &ctx,
                    &session_id,
                    msg_seq,
                    &mut pending_store,
                    &mut store_truncated,
                )
                .await;
            }
        }
    }

    let exit_status = exit_status.expect("child.wait() completes before loop exits");

    // 中断後、SIGKILL の期限前にループを抜けた（パイプを持たない子孫が SIGINT を無視して
    // 残っているかもしれない）場合は、exit の確定を待たせず別タスクで期限後に SIGKILL する。
    if let Some(deadline) = kill_deadline {
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            signal_pgid(saved_pgid, PgSignal::Kill);
        });
    }

    // 残っている出力をすべて shout/ へ反映する
    flush_store_output(
        &ctx,
        &session_id,
        msg_seq,
        &mut pending_store,
        &mut store_truncated,
    )
    .await;

    let (shell_status, exit_code, hist_status) = if aborted {
        (ShellExitStatus::Aborted, None, HistStatus::Interrupted)
    } else {
        let code = exit_status.ok().and_then(extract_exit_code);
        (ShellExitStatus::Exited, code, HistStatus::Complete)
    };

    if let Err(err) = ctx
        .store()
        .update_message_status(session_id.clone(), msg_seq, hist_status, exit_code)
        .await
    {
        tracing::warn!(
            session_id = %session_id,
            seq = msg_seq,
            error = %err,
            "シェルメッセージの状態更新に失敗しました"
        );
    }

    let gateway_truncated = ctx.gateway().run_chunks_truncated(&run_id);
    let truncated = combine_truncated(store_truncated, gateway_truncated);

    let exit_payload = ShellExit {
        session_id: session_id.clone(),
        run_id: run_id.clone(),
        status: shell_status,
        exit_code,
        truncated,
    };
    let exit_data = serde_json::to_value(&exit_payload).unwrap_or(serde_json::Value::Null);
    if let Err(err) = ctx.journal_event("shell.exit", exit_data).await {
        tracing::warn!(
            session_id = %session_id,
            run_id = %run_id,
            error = %err,
            "shell.exit のジャーナル記録に失敗しました"
        );
    }

    // 状態更新と shell.exit 記録まで終えてからアクティブ一覧から外す（終了記録中に中断対象から漏らさない）
    {
        let mut guard = active_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&run_id);
    }
    ctx.gateway().notify_status_changed();

    if let Some(watch) = file_watch {
        watch.finish_and_emit(&ctx).await;
    }
}

async fn send_shell_chunk(ctx: &DispatchContext, session_id: &str, run_id: &str, data: String) {
    let payload = ShellChunk {
        session_id: session_id.to_string(),
        run_id: run_id.to_string(),
        data,
    };
    let env = Envelope {
        v: PROTOCOL_VERSION,
        id: ctx.gateway().next_id(),
        kind: "shell.chunk".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::to_value(payload).unwrap_or(serde_json::Value::Null),
        error: None,
    };
    let _ = ctx.gateway().send_chunk(run_id, env).await;
}

async fn flush_store_output(
    ctx: &DispatchContext,
    session_id: &str,
    msg_seq: u64,
    pending_store: &mut Vec<u8>,
    store_truncated: &mut bool,
) {
    if pending_store.is_empty() {
        return;
    }
    let data = std::mem::take(pending_store);
    match ctx
        .store()
        .append_shell_output(session_id.to_string(), msg_seq, data)
        .await
    {
        Ok(stats) => {
            *store_truncated |= stats.truncated;
        }
        Err(err) => {
            tracing::warn!(
                session_id = %session_id,
                seq = msg_seq,
                error = %err,
                "シェル出力のストア保存に失敗しました"
            );
        }
    }
}

fn extract_exit_code(status: ExitStatus) -> Option<i64> {
    if let Some(code) = status.code() {
        return Some(i64::from(code));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(|sig| 128 + i64::from(sig))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use remoru_protocol::chat::{
        ShellAbort, ShellChunk, ShellExec, ShellExecResponse, ShellExit, ShellExitStatus,
    };
    use remoru_protocol::conn::{ClientOs, ConnHello};
    use remoru_protocol::hist::{HistKind, HistRole, HistStatus};
    use remoru_protocol::repo::RepoStatus;
    use remoru_protocol::{Envelope, HarnessKind, PROTOCOL_VERSION};
    use tempfile::TempDir;
    use tokio::net::TcpListener;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    use crate::gateway::config::{GatewayConfig, WS_PATH};
    use crate::gateway::token::load_or_create_token;
    use crate::gateway::web::TestAssets;
    use crate::gateway::{GatewayState, router};
    use crate::id::new_ulid;
    use crate::session::build_dispatcher;
    use crate::store::handle::StoreHandle;
    use crate::store::model::{RepoRecord, SHELL_CHUNK_SIZE, SHELL_MAX_CHUNKS};

    use super::combine_truncated;

    type WsClient = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    struct ShellTestHarness {
        _root: TempDir,
        worktree_dir: std::path::PathBuf,
        session_id: String,
        store: StoreHandle,
        gateway: GatewayState,
        ws: WsClient,
        req_seq: AtomicU64,
        server_handle: tokio::task::JoinHandle<()>,
        dispatcher_handle: tokio::task::JoinHandle<()>,
    }

    impl ShellTestHarness {
        async fn start() -> Self {
            let root = TempDir::new().unwrap();
            let data_dir = root.path().join("data");
            let worktree_dir = root.path().join("wt-main");
            fs::create_dir_all(&data_dir).unwrap();
            fs::create_dir_all(&worktree_dir).unwrap();

            let db_path = data_dir.join("remoru.redb");
            let store = StoreHandle::open(&db_path).await.unwrap();
            let token = load_or_create_token(&data_dir).unwrap();
            let (gateway, inbound_rx) = GatewayState::with_default_info(
                store.clone(),
                token.clone(),
                GatewayConfig::default(),
            );

            // リポジトリとワークツリー・セッションを登録
            let repo_id = new_ulid();
            let session_id = new_ulid();
            store
                .put_repo(
                    repo_id.clone(),
                    RepoRecord {
                        name: "demo".to_string(),
                        remote_url: "https://example.com/demo.git".to_string(),
                        path: worktree_dir.to_string_lossy().to_string(),
                        default_harness: HarnessKind::Pi,
                        clone_state: RepoStatus::Ready,
                        created_at: 1,
                    },
                )
                .await
                .unwrap();
            store
                .create_worktree_with_session(
                    repo_id,
                    "main".to_string(),
                    session_id.clone(),
                    worktree_dir.to_string_lossy().to_string(),
                    1,
                )
                .await
                .unwrap();

            let dispatcher = build_dispatcher(store.clone(), gateway.sender());
            let dispatcher_handle = tokio::spawn(dispatcher.run(inbound_rx));

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = router(gateway.clone(), Arc::new(TestAssets));
            let server_handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });

            let url = format!("ws://{addr}{WS_PATH}");
            let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
            let hello = Envelope {
                v: PROTOCOL_VERSION,
                id: "c-000001".to_string(),
                kind: "conn.hello".to_string(),
                r#ref: None,
                seq: None,
                data: serde_json::to_value(ConnHello {
                    token: token.as_str().to_string(),
                    client_version: "0.1.0".to_string(),
                    client_os: ClientOs::Linux,
                    user_agent: None,
                })
                .unwrap(),
                error: None,
            };
            ws.send(ClientMessage::Text(
                serde_json::to_string(&hello).unwrap().into(),
            ))
            .await
            .unwrap();

            // conn.welcome を待つ
            loop {
                let env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
                if env.kind == "conn.welcome" {
                    break;
                }
            }

            Self {
                _root: root,
                worktree_dir,
                session_id,
                store,
                gateway,
                ws,
                req_seq: AtomicU64::new(10),
                server_handle,
                dispatcher_handle,
            }
        }

        async fn send_req(&mut self, kind: &str, data: serde_json::Value) -> String {
            let n = self.req_seq.fetch_add(1, Ordering::Relaxed);
            let id = format!("c-{n:06}");
            let env = Envelope {
                v: PROTOCOL_VERSION,
                id: id.clone(),
                kind: kind.to_string(),
                r#ref: None,
                seq: None,
                data,
                error: None,
            };
            self.ws
                .send(ClientMessage::Text(
                    serde_json::to_string(&env).unwrap().into(),
                ))
                .await
                .unwrap();
            id
        }

        async fn recv_matching(
            &mut self,
            wait: Duration,
            mut pred: impl FnMut(&Envelope) -> bool,
        ) -> Envelope {
            let deadline = tokio::time::Instant::now() + wait;
            loop {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                assert!(
                    !rem.is_zero(),
                    "期待するメッセージの受信がタイムアウトしました"
                );
                let env = recv_envelope(&mut self.ws, rem).await;
                if pred(&env) {
                    return env;
                }
            }
        }
    }

    impl Drop for ShellTestHarness {
        fn drop(&mut self) {
            self.server_handle.abort();
            self.dispatcher_handle.abort();
        }
    }

    async fn recv_envelope(ws: &mut WsClient, wait: Duration) -> Envelope {
        let frame = timeout(wait, ws.next())
            .await
            .expect("WebSocket 受信がタイムアウトしました")
            .expect("WebSocket ストリームが閉じました")
            .expect("WebSocket 受信エラー");
        match frame {
            ClientMessage::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("想定外のフレーム: {other:?}"),
        }
    }

    fn canonical_str(p: &Path) -> String {
        fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .to_string()
    }

    #[tokio::test]
    async fn shell_output_pages_are_bounded_and_validate_history() {
        use crate::store::model::NewMessage;
        use remoru_protocol::ErrorCode;

        let mut h = ShellTestHarness::start().await;
        let session = h
            .store
            .find_session(h.session_id.clone())
            .await
            .unwrap()
            .unwrap();
        let make_message = |kind, status| NewMessage {
            role: HistRole::User,
            kind,
            content: "cmd".into(),
            harness: None,
            model: None,
            effort: None,
            status,
            exit_code: None,
            output_bytes: None,
            output_truncated: None,
            created_at: 1,
        };
        let shell = h
            .store
            .append_message(
                session.repo_id.clone(),
                h.session_id.clone(),
                make_message(HistKind::Shell, HistStatus::Complete),
            )
            .await
            .unwrap();
        let chat = h
            .store
            .append_message(
                session.repo_id.clone(),
                h.session_id.clone(),
                make_message(HistKind::Chat, HistStatus::Complete),
            )
            .await
            .unwrap();
        let running = h
            .store
            .append_message(
                session.repo_id.clone(),
                h.session_id.clone(),
                make_message(HistKind::Shell, HistStatus::Running),
            )
            .await
            .unwrap();
        // 別セッションで同じ seq が chat なら、元のシェル出力を読めない。
        let other = new_ulid();
        h.store
            .create_worktree_with_session(
                session.repo_id.clone(),
                "other".into(),
                other.clone(),
                h.worktree_dir.to_string_lossy().to_string(),
                1,
            )
            .await
            .unwrap();
        let other_chat = h
            .store
            .append_message(
                session.repo_id.clone(),
                other.clone(),
                make_message(HistKind::Chat, HistStatus::Complete),
            )
            .await
            .unwrap();
        assert_eq!(other_chat.seq, shell.seq);
        // NUL は JSON エスケープが 6 倍、絵文字はページ境界で分割される。
        let mut bytes = vec![0; 256 * 1024 - 2];
        bytes.extend_from_slice("😀".as_bytes());
        bytes.extend_from_slice(&[0xff, b'!', 0xe3, 0x81]);
        h.store
            .append_shell_output(h.session_id.clone(), shell.seq, bytes.clone())
            .await
            .unwrap();
        let mut offset = 0;
        let mut output = String::new();
        loop {
            let id = h
                .send_req(
                    "shell.output",
                    serde_json::json!({
                        "sessionId": h.session_id, "seq": shell.seq, "offset": offset
                    }),
                )
                .await;
            let reply = h
                .recv_matching(Duration::from_secs(5), |e| e.r#ref.as_deref() == Some(&id))
                .await;
            assert!(reply.error.is_none(), "{:?}", reply.error);
            assert!(serde_json::to_vec(&reply).unwrap().len() < 16 * 1024 * 1024);
            output.push_str(reply.data["data"].as_str().unwrap());
            match reply.data["nextOffset"].as_u64() {
                Some(next) => {
                    assert!(next > offset);
                    offset = next;
                }
                None => break,
            }
        }
        assert_eq!(output, String::from_utf8_lossy(&bytes));
        assert_eq!(offset, (256 * 1024 - 2) as u64);

        for (sid, seq, expected) in [
            ("missing-session".to_owned(), shell.seq, ErrorCode::NotFound),
            (other, shell.seq, ErrorCode::NotFound),
            (h.session_id.clone(), chat.seq, ErrorCode::NotFound),
            (h.session_id.clone(), 9999, ErrorCode::NotFound),
            (h.session_id.clone(), running.seq, ErrorCode::InvalidParam),
        ] {
            let id = h
                .send_req(
                    "shell.output",
                    serde_json::json!({"sessionId": sid, "seq": seq, "offset": 0}),
                )
                .await;
            let reply = h
                .recv_matching(Duration::from_secs(5), |e| e.r#ref.as_deref() == Some(&id))
                .await;
            assert_eq!(reply.error.unwrap().code, expected);
        }
        let id = h
            .send_req(
                "shell.output",
                serde_json::json!({"sessionId": h.session_id, "seq": shell.seq, "offset": 9999999}),
            )
            .await;
        let reply = h
            .recv_matching(Duration::from_secs(5), |e| e.r#ref.as_deref() == Some(&id))
            .await;
        assert_eq!(
            reply.data,
            serde_json::json!({"data": "", "nextOffset": null})
        );
    }

    #[tokio::test]
    async fn shell_exec_runs_in_worktree_cwd_and_streams_stdout_and_stderr() {
        let mut h = ShellTestHarness::start().await;
        let cmd = "pwd; echo 'hello-out'; echo 'hello-err' >&2; echo '日本語テスト'";
        let req_id = h
            .send_req(
                "shell.exec",
                serde_json::to_value(ShellExec {
                    session_id: h.session_id.clone(),
                    command: cmd.to_string(),
                })
                .unwrap(),
            )
            .await;

        let reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(
            reply.error.is_none(),
            "shell.exec が失敗: {:?}",
            reply.error
        );
        let exec_res: ShellExecResponse = serde_json::from_value(reply.data).unwrap();
        assert_eq!(exec_res.run_id.len(), 26, "runId は ULID であるべき");

        let mut combined = String::new();
        let exit_env = loop {
            let env = recv_envelope(&mut h.ws, Duration::from_secs(5)).await;
            match env.kind.as_str() {
                "shell.chunk" => {
                    let chunk: ShellChunk = serde_json::from_value(env.data).unwrap();
                    assert_eq!(chunk.session_id, h.session_id);
                    assert_eq!(chunk.run_id, exec_res.run_id);
                    combined.push_str(&chunk.data);
                }
                "shell.exit" => break env,
                _ => {}
            }
        };

        assert!(
            exit_env.seq.is_some(),
            "shell.exit は ★ イベントとして seq が付くべき"
        );
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.session_id, h.session_id);
        assert_eq!(exit.run_id, exec_res.run_id);
        assert_eq!(exit.status, ShellExitStatus::Exited);
        assert_eq!(exit.exit_code, Some(0));
        assert!(!exit.truncated);

        let expected_cwd = canonical_str(&h.worktree_dir);
        assert!(
            combined.contains(&expected_cwd),
            "cwd が worktree_path と一致しない: got={combined:?}, expected={expected_cwd:?}"
        );
        assert!(combined.contains("hello-out"));
        assert!(combined.contains("hello-err"));
        assert!(combined.contains("日本語テスト"));

        // ジャーナルに shell.exit が残っていること
        let journal = h.store.list_journal().await.unwrap();
        let entry = journal
            .iter()
            .find(|j| j.seq == exit_env.seq.unwrap())
            .expect("shell.exit がジャーナルに存在しない");
        assert_eq!(entry.record.event_type, "shell.exit");

        // メッセージ本文にコマンドだけ入り、出力は shout/ に保存されていること
        let page = h
            .store
            .list_messages_latest(h.session_id.clone(), 10)
            .await
            .unwrap();
        assert_eq!(page.messages.len(), 1);
        let msg = &page.messages[0];
        assert_eq!(msg.role, HistRole::User);
        assert_eq!(msg.kind, HistKind::Shell);
        assert_eq!(msg.content, cmd);
        assert!(
            !msg.content.contains(&expected_cwd),
            "メッセージ本文にコマンドの実行結果（pwd の出力）が入ってはいけない"
        );
        assert_eq!(msg.status, HistStatus::Complete);
        assert_eq!(msg.exit_code, Some(0));
        assert!(msg.output_bytes.unwrap_or(0) > 0);
        assert_eq!(msg.output_truncated, Some(false));

        let stored_out = h
            .store
            .read_shell_output(h.session_id.clone(), msg.seq)
            .await
            .unwrap();
        let stored_text = String::from_utf8_lossy(&stored_out);
        assert!(stored_text.contains("hello-out"));
        assert!(stored_text.contains("hello-err"));
        let req_id = h
            .send_req(
                "shell.output",
                serde_json::json!({
                    "sessionId": h.session_id, "seq": msg.seq, "offset": 0
                }),
            )
            .await;
        let reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(&req_id)
            })
            .await;
        assert!(reply.error.is_none());
        assert_eq!(reply.data["data"].as_str().unwrap(), stored_text);
        assert!(reply.data["nextOffset"].is_null());
    }

    #[tokio::test]
    async fn shell_exec_records_nonzero_exit_code() {
        let mut h = ShellTestHarness::start().await;
        let req_id = h
            .send_req(
                "shell.exec",
                serde_json::to_value(ShellExec {
                    session_id: h.session_id.clone(),
                    command: "echo fail; exit 42".to_string(),
                })
                .unwrap(),
            )
            .await;

        let reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(reply.error.is_none());
        let exec_res: ShellExecResponse = serde_json::from_value(reply.data).unwrap();

        let exit_env = h
            .recv_matching(Duration::from_secs(5), |e| e.kind == "shell.exit")
            .await;
        assert!(exit_env.seq.is_some());
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.run_id, exec_res.run_id);
        assert_eq!(exit.status, ShellExitStatus::Exited);
        assert_eq!(exit.exit_code, Some(42));

        let page = h
            .store
            .list_messages_latest(h.session_id.clone(), 10)
            .await
            .unwrap();
        assert_eq!(page.messages[0].exit_code, Some(42));
        assert_eq!(page.messages[0].status, HistStatus::Complete);
    }

    #[tokio::test]
    async fn shell_abort_sends_sigint_to_process_group_and_handles_finished_or_unknown_run_id() {
        let mut h = ShellTestHarness::start().await;
        let req_id = h
            .send_req(
                "shell.exec",
                serde_json::to_value(ShellExec {
                    session_id: h.session_id.clone(),
                    command: "echo started-before-abort; sleep 30".to_string(),
                })
                .unwrap(),
            )
            .await;

        let reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(reply.error.is_none());
        let exec_res: ShellExecResponse = serde_json::from_value(reply.data).unwrap();

        // 最初のチャンクが届くのを待つ（子プロセスが起動して sleep に入るまで）
        let first_chunk = h
            .recv_matching(Duration::from_secs(5), |e| e.kind == "shell.chunk")
            .await;
        let chunk_data: ShellChunk = serde_json::from_value(first_chunk.data).unwrap();
        assert!(chunk_data.data.contains("started-before-abort"));

        // shell.abort を送る
        let abort_req_id = h
            .send_req(
                "shell.abort",
                serde_json::to_value(ShellAbort {
                    run_id: exec_res.run_id.clone(),
                })
                .unwrap(),
            )
            .await;
        let abort_reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(abort_req_id.as_str())
            })
            .await;
        assert!(abort_reply.error.is_none());

        // プロセスグループが SIGINT で終了し shell.exit (status: aborted) が届くこと
        let exit_env = h
            .recv_matching(Duration::from_secs(5), |e| e.kind == "shell.exit")
            .await;
        assert!(exit_env.seq.is_some());
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.run_id, exec_res.run_id);
        assert_eq!(exit.status, ShellExitStatus::Aborted);
        assert_eq!(exit.exit_code, None);

        // 途中までの出力が履歴に残り、status が interrupted であること
        let page = h
            .store
            .list_messages_latest(h.session_id.clone(), 10)
            .await
            .unwrap();
        let msg = &page.messages[0];
        assert_eq!(msg.status, HistStatus::Interrupted);
        assert_eq!(msg.exit_code, None);
        let stored = h
            .store
            .read_shell_output(h.session_id.clone(), msg.seq)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&stored).contains("started-before-abort"));

        // 終わった runId に対する shell.abort も成功を返すこと
        let abort_again_id = h
            .send_req(
                "shell.abort",
                serde_json::to_value(ShellAbort {
                    run_id: exec_res.run_id.clone(),
                })
                .unwrap(),
            )
            .await;
        let abort_again_reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(abort_again_id.as_str())
            })
            .await;
        assert!(abort_again_reply.error.is_none());

        // 知らない runId に対する shell.abort も成功を返すこと
        let abort_unknown_id = h
            .send_req(
                "shell.abort",
                serde_json::to_value(ShellAbort {
                    run_id: "01UNKNOWNRUNID000000000000".to_string(),
                })
                .unwrap(),
            )
            .await;
        let abort_unknown_reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(abort_unknown_id.as_str())
            })
            .await;
        assert!(abort_unknown_reply.error.is_none());
    }

    #[tokio::test]
    async fn shell_output_over_10mb_truncates_old_chunks_and_preserves_output_bytes() {
        let mut h = ShellTestHarness::start().await;
        // 冒頭に HEAD_MARKER、本体に約 10.5 MiB、末尾に TAIL_MARKER を出す
        let cmd = "printf 'HEAD_MARKER\\n'; dd if=/dev/zero bs=65536 count=168 2>/dev/null | tr '\\0' 'A'; printf '\\nTAIL_MARKER\\n'";
        let expected_total: u64 = 12 + (168 * 65536) + 13;

        let req_id = h
            .send_req(
                "shell.exec",
                serde_json::to_value(ShellExec {
                    session_id: h.session_id.clone(),
                    command: cmd.to_string(),
                })
                .unwrap(),
            )
            .await;

        let reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(reply.error.is_none());

        let exit_env = h
            .recv_matching(Duration::from_secs(30), |e| e.kind == "shell.exit")
            .await;
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.status, ShellExitStatus::Exited);
        assert_eq!(exit.exit_code, Some(0));
        assert!(exit.truncated, "10MB 超過時は shell.exit.truncated が true");

        let page = h
            .store
            .list_messages_latest(h.session_id.clone(), 10)
            .await
            .unwrap();
        let msg = &page.messages[0];
        assert_eq!(msg.content, cmd, "メッセージ本文に出力は入れない");
        assert_eq!(msg.output_truncated, Some(true));
        assert_eq!(
            msg.output_bytes,
            Some(expected_total),
            "累計 output_bytes は古いチャンク削除後も減らない"
        );

        let chunks = h
            .store
            .list_shell_chunks(h.session_id.clone(), msg.seq)
            .await
            .unwrap();
        assert_eq!(chunks.len(), SHELL_MAX_CHUNKS);
        assert!(
            chunks.first().unwrap().chunk_no > 0,
            "古いチャンクが消されていること"
        );
        for chunk in &chunks {
            assert!(chunk.data.len() <= SHELL_CHUNK_SIZE);
        }

        let retained = h
            .store
            .read_shell_output(h.session_id.clone(), msg.seq)
            .await
            .unwrap();
        let retained_str = String::from_utf8_lossy(&retained);
        assert!(
            !retained_str.contains("HEAD_MARKER"),
            "冒頭チャンクが削除されていること"
        );
        assert!(
            retained_str.contains("TAIL_MARKER"),
            "末尾チャンクが残っていること"
        );
    }

    #[tokio::test]
    async fn shell_exit_truncated_combines_store_and_gateway_or() {
        assert!(!combine_truncated(false, false));
        assert!(combine_truncated(true, false));
        assert!(combine_truncated(false, true));
        assert!(combine_truncated(true, true));

        // 結合確認: raw バイトは 10 MiB 未満（store.truncated == false）でも
        // gateway の chunk 貯め（JSON 文字列長ベース）が 10 MiB を超えると
        // shell.exit.truncated == true になること。
        // ダブルクォートは JSON で `\"` に倍増するため、約 6 MiB の `"` を出力すれば
        // store は ~6 MiB (< 10 MiB, truncated=false)、gateway は ~12 MiB (> 10 MiB, truncated=true) になる。
        let mut h = ShellTestHarness::start().await;
        let cmd = "dd if=/dev/zero bs=65536 count=96 2>/dev/null | tr '\\0' '\"'";
        let req_id = h
            .send_req(
                "shell.exec",
                serde_json::to_value(ShellExec {
                    session_id: h.session_id.clone(),
                    command: cmd.to_string(),
                })
                .unwrap(),
            )
            .await;

        let reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(reply.error.is_none());

        let exit_env = h
            .recv_matching(Duration::from_secs(30), |e| e.kind == "shell.exit")
            .await;
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.status, ShellExitStatus::Exited);
        assert_eq!(exit.exit_code, Some(0));

        let page = h
            .store
            .list_messages_latest(h.session_id.clone(), 10)
            .await
            .unwrap();
        let msg = &page.messages[0];
        assert_eq!(
            msg.output_truncated,
            Some(false),
            "6 MiB の raw 出力では store 側は切り捨てられない"
        );
        assert!(
            exit.truncated,
            "gateway 側の chunk 貯めが切り捨てられたら shell.exit.truncated は true（OR）"
        );
        // 終了後は gateway の chunk 貯めが片付いていること
        assert!(!h.gateway.run_chunks_truncated(&exit.run_id));
    }

    #[tokio::test]
    async fn shell_continues_running_after_client_disconnects() {
        let mut h = ShellTestHarness::start().await;
        let req_id = h
            .send_req(
                "shell.exec",
                serde_json::to_value(ShellExec {
                    session_id: h.session_id.clone(),
                    command: "sleep 0.2; echo after-disconnect".to_string(),
                })
                .unwrap(),
            )
            .await;

        let reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(reply.error.is_none());
        let exec_res: ShellExecResponse = serde_json::from_value(reply.data).unwrap();

        // 実行途中でクライアント切断
        let _ = h.ws.close(None).await;

        // 終了してジャーナルとストアに記録されるのを待つ
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let journal = h.store.list_journal().await.unwrap();
            if journal.iter().any(|e| {
                e.record.event_type == "shell.exit"
                    && e.record.data.get("runId").and_then(|v| v.as_str())
                        == Some(exec_res.run_id.as_str())
            }) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "切断後のシェル実行完了がジャーナルに記録されませんでした"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let page = h
            .store
            .list_messages_latest(h.session_id.clone(), 10)
            .await
            .unwrap();
        let msg = &page.messages[0];
        assert_eq!(msg.status, HistStatus::Complete);
        assert_eq!(msg.exit_code, Some(0));
        let stored = h
            .store
            .read_shell_output(h.session_id.clone(), msg.seq)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&stored).contains("after-disconnect"));
    }

    #[cfg(unix)]
    struct KillPidOnDrop(Option<i32>);

    #[cfg(unix)]
    impl Drop for KillPidOnDrop {
        fn drop(&mut self) {
            if let Some(pid) = self.0.take()
                && pid > 0
            {
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_reaps_exited_main_process_before_pipe_eof_and_aborts_descendant_via_saved_pgid()
    {
        let mut h = ShellTestHarness::start().await;
        let parent_pid_file = h.worktree_dir.join("parent.pid");
        let helper_pid_file = h.worktree_dir.join("helper.pid");

        // 無関係な別プロセスグループの子プロセスを用意し、巻き添えで終了しないことも確かめる
        let mut bystander_cmd = tokio::process::Command::new("sleep");
        bystander_cmd.arg("60").process_group(0).kill_on_drop(true);
        let mut bystander = bystander_cmd.spawn().unwrap();
        let bystander_pid = i32::try_from(bystander.id().expect("bystander pid")).unwrap();
        let _bystander_guard = KillPidOnDrop(Some(bystander_pid));

        // 本体の sh が子孫（stdout/stderr パイプを保持し SIGINT を既定動作へ戻した sleep）を残して即終了する
        let cmd = format!(
            concat!(
                "printf '%s\\n' \"$$\" > \"{parent}.tmp\" && mv \"{parent}.tmp\" \"{parent}\"; ",
                "env --default-signal=INT sleep 60 & ",
                "helper_pid=$!; ",
                "printf '%s\\n' \"$helper_pid\" > \"{helper}.tmp\" && mv \"{helper}.tmp\" \"{helper}\"; ",
                "echo parent-exiting; ",
                "exit 0"
            ),
            parent = parent_pid_file.display(),
            helper = helper_pid_file.display(),
        );

        let req_id = h
            .send_req(
                "shell.exec",
                serde_json::to_value(ShellExec {
                    session_id: h.session_id.clone(),
                    command: cmd,
                })
                .unwrap(),
            )
            .await;

        let reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(req_id.as_str())
            })
            .await;
        assert!(reply.error.is_none());
        let exec_res: ShellExecResponse = serde_json::from_value(reply.data).unwrap();

        // 本体出力が届くのを待つ
        let chunk_env = h
            .recv_matching(Duration::from_secs(5), |e| e.kind == "shell.chunk")
            .await;
        let chunk: ShellChunk = serde_json::from_value(chunk_env.data).unwrap();
        assert!(chunk.data.contains("parent-exiting"));

        // PID ファイルの書き込み完了を待つ
        let pid_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !parent_pid_file.exists() || !helper_pid_file.exists() {
            assert!(
                tokio::time::Instant::now() < pid_deadline,
                "parent.pid / helper.pid が作成されませんでした"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let parent_pid: i32 = fs::read_to_string(&parent_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let helper_pid: i32 = fs::read_to_string(&helper_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut helper_guard = KillPidOnDrop(Some(helper_pid));

        // 子孫がパイプを保持したままでも、終了した本体プロセスはゾンビのまま残らず直ちに回収されること
        let mut parent_reaped = false;
        for _ in 0..100 {
            match nix::sys::signal::kill(nix::unistd::Pid::from_raw(parent_pid), None) {
                Err(nix::errno::Errno::ESRCH) => {
                    parent_reaped = true;
                    break;
                }
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        assert!(
            parent_reaped,
            "子孫がパイプを保持する間に終了した本体プロセス (pid={parent_pid}) がゾンビのまま回収されていません"
        );

        // この時点で子孫はまだ生存していること
        assert!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(helper_pid), None).is_ok(),
            "子孫プロセス (pid={helper_pid}) が abort 前にまだ生存していること"
        );

        // 本体回収後でも保持した PGID に対して shell.abort で子孫を中断できること
        let abort_req_id = h
            .send_req(
                "shell.abort",
                serde_json::to_value(ShellAbort {
                    run_id: exec_res.run_id.clone(),
                })
                .unwrap(),
            )
            .await;
        let abort_reply = h
            .recv_matching(Duration::from_secs(5), |e| {
                e.r#ref.as_deref() == Some(abort_req_id.as_str())
            })
            .await;
        assert!(abort_reply.error.is_none());

        let exit_env = h
            .recv_matching(Duration::from_secs(5), |e| e.kind == "shell.exit")
            .await;
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.run_id, exec_res.run_id);
        assert_eq!(exit.status, ShellExitStatus::Aborted);
        assert_eq!(exit.exit_code, None);

        // 子孫プロセスも終了していること
        let mut helper_gone = false;
        for _ in 0..50 {
            match nix::sys::signal::kill(nix::unistd::Pid::from_raw(helper_pid), None) {
                Err(nix::errno::Errno::ESRCH) => {
                    helper_gone = true;
                    break;
                }
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        assert!(
            helper_gone,
            "本体回収後の shell.abort で子孫プロセス (pid={helper_pid}) が終了していません"
        );
        helper_guard.0 = None;

        // 無関係な別プロセスは巻き添えにしていないこと
        assert!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(bystander_pid), None).is_ok(),
            "無関係な別プロセス (pid={bystander_pid}) を誤って終了させていないこと"
        );
        let _ = bystander.kill().await;
    }

    impl ShellTestHarness {
        /// `shell.exec` を送り、成功応答の runId を返す。
        async fn exec_ok(&mut self, command: &str) -> String {
            let req_id = self
                .send_req(
                    "shell.exec",
                    serde_json::to_value(ShellExec {
                        session_id: self.session_id.clone(),
                        command: command.to_string(),
                    })
                    .unwrap(),
                )
                .await;
            let reply = self
                .recv_matching(Duration::from_secs(5), |e| {
                    e.r#ref.as_deref() == Some(req_id.as_str())
                })
                .await;
            assert!(
                reply.error.is_none(),
                "shell.exec が失敗: {:?}",
                reply.error
            );
            let res: ShellExecResponse = serde_json::from_value(reply.data).unwrap();
            res.run_id
        }

        async fn abort_ok(&mut self, run_id: &str) {
            let req_id = self
                .send_req(
                    "shell.abort",
                    serde_json::to_value(ShellAbort {
                        run_id: run_id.to_string(),
                    })
                    .unwrap(),
                )
                .await;
            let reply = self
                .recv_matching(Duration::from_secs(5), |e| {
                    e.r#ref.as_deref() == Some(req_id.as_str())
                })
                .await;
            assert!(reply.error.is_none());
        }
    }

    #[cfg(unix)]
    async fn wait_pid_file(path: &Path) -> i32 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !path.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} が作成されませんでした",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        fs::read_to_string(path).unwrap().trim().parse().unwrap()
    }

    #[cfg(unix)]
    async fn wait_pid_gone(pid: i32, wait: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Err(nix::errno::Errno::ESRCH) =
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
            {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_abort_escalates_to_sigkill_when_sigint_is_ignored() {
        let mut h = ShellTestHarness::start().await;
        let run_id = h
            .exec_ok("trap '' INT; echo started-ignoring-int; sleep 30")
            .await;
        h.recv_matching(Duration::from_secs(5), |e| e.kind == "shell.chunk")
            .await;

        let started = tokio::time::Instant::now();
        h.abort_ok(&run_id).await;
        let exit_env = h
            .recv_matching(Duration::from_secs(8), |e| e.kind == "shell.exit")
            .await;
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.run_id, run_id);
        assert_eq!(exit.status, ShellExitStatus::Aborted);
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "SIGINT を無視するコマンドも猶予後の SIGKILL で数秒内に終わること"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_abort_kills_background_child_that_ignores_sigint() {
        let mut h = ShellTestHarness::start().await;
        let bg_pid_file = h.worktree_dir.join("bg.pid");
        // 非対話 sh で `&` 起動した子は SIGINT を無視する
        let cmd = format!(
            "sleep 30 & printf '%s\\n' \"$!\" > \"{p}.tmp\" && mv \"{p}.tmp\" \"{p}\"; echo bg-started; wait",
            p = bg_pid_file.display(),
        );
        let run_id = h.exec_ok(&cmd).await;
        let bg_pid = wait_pid_file(&bg_pid_file).await;
        let mut bg_guard = KillPidOnDrop(Some(bg_pid));
        h.recv_matching(Duration::from_secs(5), |e| e.kind == "shell.chunk")
            .await;

        h.abort_ok(&run_id).await;
        let exit_env = h
            .recv_matching(Duration::from_secs(8), |e| e.kind == "shell.exit")
            .await;
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.run_id, run_id);
        assert_eq!(exit.status, ShellExitStatus::Aborted);

        assert!(
            wait_pid_gone(bg_pid, Duration::from_secs(5)).await,
            "バックグラウンドの子 (pid={bg_pid}) が中断で止まっていません"
        );
        bg_guard.0 = None;

        let page = h
            .store
            .list_messages_latest(h.session_id.clone(), 10)
            .await
            .unwrap();
        assert_eq!(page.messages[0].status, HistStatus::Interrupted);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_exit_is_emitted_even_if_background_child_holds_pipes() {
        let mut h = ShellTestHarness::start().await;
        let bg_pid_file = h.worktree_dir.join("bg.pid");
        // `npm run dev &` 相当：本体はすぐ終わるが、子が stdout/stderr を持ち続ける
        let cmd = format!(
            "sleep 30 & printf '%s\\n' \"$!\" > \"{p}.tmp\" && mv \"{p}.tmp\" \"{p}\"; echo main-done",
            p = bg_pid_file.display(),
        );
        let run_id = h.exec_ok(&cmd).await;
        let bg_pid = wait_pid_file(&bg_pid_file).await;
        let _bg_guard = KillPidOnDrop(Some(bg_pid));

        let exit_env = h
            .recv_matching(Duration::from_secs(8), |e| e.kind == "shell.exit")
            .await;
        let exit: ShellExit = serde_json::from_value(exit_env.data).unwrap();
        assert_eq!(exit.run_id, run_id);
        assert_eq!(exit.status, ShellExitStatus::Exited);
        assert_eq!(exit.exit_code, Some(0));
        // shell.exit はアクティブ一覧から外した後に出るので、届いた時点で running は残っていない

        let page = h
            .store
            .list_messages_latest(h.session_id.clone(), 10)
            .await
            .unwrap();
        let msg = &page.messages[0];
        assert_eq!(msg.status, HistStatus::Complete);
        let stored = h
            .store
            .read_shell_output(h.session_id.clone(), msg.seq)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&stored).contains("main-done"));
    }
}
