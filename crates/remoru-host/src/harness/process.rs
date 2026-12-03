//! ハーネス共通の子プロセス管理。
//!
//! プロセスグループ（`process_group(0)`）で子プロセスを起動し、中断時は
//! プロセスグループ全体に SIGTERM を送って 5 秒待ち、終わらなければ SIGKILL で確実に止める。
//! Pi だけでなく OpenCode（#13）・Claude Code（#14）でも共有して使う。

use std::{
    path::{Path, PathBuf},
    process::ExitStatus,
    time::Duration,
};

use nix::{
    errno::Errno,
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use super::HarnessError;

/// 設計書 03_architecture.md「ハーネスの中断」で決めた SIGTERM → SIGKILL の猶予時間。
pub const ABORT_GRACE_PERIOD: Duration = Duration::from_secs(5);

/// プロセスグループの終了確認を行うポーリング間隔。
const GROUP_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// SIGKILL 送信後にプロセスグループが空になるのを待つ最大時間。
const SIGKILL_REAP_WAIT: Duration = Duration::from_millis(500);

/// コマンド名（またはパス）から実行可能なバイナリの絶対パスを解決する。
///
/// 見つからない場合は [`HarnessError::CliNotFound`]（`HARNESS_UNAVAILABLE`）を返す。
pub fn resolve_binary(command: &Path) -> Result<PathBuf, HarnessError> {
    which::which(command).map_err(|_| HarnessError::CliNotFound {
        command: command.display().to_string(),
    })
}

/// 独立したプロセスグループで起動された子プロセス。
pub struct ManagedChild {
    child: Child,
    pgid: Pid,
    leader_status: Option<ExitStatus>,
    /// `Drop` 時にプロセスグループへ SIGKILL を送るか。
    kill_group_on_drop: bool,
}

impl ManagedChild {
    /// `cmd` を新しいプロセスグループのリーダーとして起動する。
    pub fn spawn_in_process_group(cmd: &mut Command) -> Result<Self, HarnessError> {
        cmd.process_group(0);
        // drop 時の即時 kill ではなく、呼び出し側がプロセスグループごと停止する
        cmd.kill_on_drop(false);
        let child = cmd.spawn().map_err(HarnessError::SpawnFailed)?;
        let raw_pid = child.id().ok_or_else(|| {
            HarnessError::SpawnFailed(std::io::Error::other(
                "起動した子プロセスの PID を取得できませんでした",
            ))
        })?;
        let pgid_i32 = i32::try_from(raw_pid).map_err(|_| {
            HarnessError::SpawnFailed(std::io::Error::other(format!(
                "子プロセスの PID（{raw_pid}）が範囲外です"
            )))
        })?;
        Ok(Self {
            child,
            pgid: Pid::from_raw(pgid_i32),
            leader_status: None,
            kill_group_on_drop: true,
        })
    }

    /// `Drop` 時の SIGKILL を無効にする。
    ///
    /// 呼び出し側が破棄時の停止（例：SIGTERM → 猶予 → SIGKILL を行う専用の回収スレッド）を
    /// 自前で引き受ける場合にだけ使う。
    pub fn disable_kill_on_drop(&mut self) {
        self.kill_group_on_drop = false;
    }

    /// この子プロセスのプロセスグループ ID を返す。
    pub fn pgid(&self) -> Pid {
        self.pgid
    }

    /// 子プロセスの標準入力を取り出す。
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// 子プロセスの標準出力を取り出す。
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// 子プロセスの標準エラー出力を取り出す。
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// 子プロセスの終了を待つ。
    pub async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        if let Some(status) = self.leader_status {
            return Ok(status);
        }
        let status = self.child.wait().await?;
        self.leader_status = Some(status);
        Ok(status)
    }

    /// 子プロセスがすでに終了しているか非同期を伴わずに確認する。
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        if let Some(status) = self.leader_status {
            return Ok(Some(status));
        }
        let status = self.child.try_wait()?;
        if let Some(status) = status {
            self.leader_status = Some(status);
        }
        Ok(status)
    }

    /// 既定の猶予時間（5 秒）でプロセスグループ全体を終了させる。
    pub async fn terminate(&mut self) -> std::io::Result<ExitStatus> {
        self.terminate_gracefully(ABORT_GRACE_PERIOD).await
    }

    /// プロセスグループ全体に SIGTERM を送り、`grace` 待っても終わらなければ SIGKILL を送る。
    ///
    /// リーダーが先に終了していても、同じプロセスグループに子孫が残っていれば
    /// 猶予後に SIGKILL を送ってグループ全体を確実に停止する。
    pub async fn terminate_gracefully(&mut self, grace: Duration) -> std::io::Result<ExitStatus> {
        let mut leader_status = self.try_wait()?;

        // リーダーが終了済みで、グループ内にも生存プロセスがいなければ即座に返す
        if let Some(status) = leader_status
            && !is_group_alive(self.pgid)
        {
            return Ok(status);
        }

        if let Err(err) = send_group_signal(self.pgid, Signal::SIGTERM) {
            tracing::warn!(pgid = self.pgid.as_raw(), error = %err, "SIGTERM の送信に失敗");
        }

        let deadline = tokio::time::Instant::now() + grace;

        // リーダーが未終了なら、猶予時間まで終了を待って回収する
        if leader_status.is_none()
            && let Ok(res) = tokio::time::timeout_at(deadline, self.wait()).await
        {
            leader_status = Some(res?);
        }

        // リーダーが回収済みの場合、残存する子孫プロセスが猶予時間内に全員終了するか確認する
        if let Some(status) = leader_status
            && wait_group_exit_until(self.pgid, deadline).await
        {
            return Ok(status);
        }

        tracing::debug!(
            pgid = self.pgid.as_raw(),
            "猶予時間を過ぎたため SIGKILL を送信"
        );
        if let Err(err) = send_group_signal(self.pgid, Signal::SIGKILL) {
            tracing::warn!(
                pgid = self.pgid.as_raw(),
                error = %err,
                "SIGKILL の送信に失敗"
            );
        }

        let status = match leader_status {
            Some(status) => status,
            None => self.wait().await?,
        };

        // SIGKILL 後にグループ全体が消滅するまで短時間だけ確認する
        let reap_deadline = tokio::time::Instant::now() + SIGKILL_REAP_WAIT;
        if !wait_group_exit_until(self.pgid, reap_deadline).await {
            let _ = send_group_signal(self.pgid, Signal::SIGKILL);
            let _ =
                wait_group_exit_until(self.pgid, tokio::time::Instant::now() + SIGKILL_REAP_WAIT)
                    .await;
        }

        Ok(status)
    }
}

/// 停止処理を経ずに破棄された場合（実行タスクの drop・abort、Tokio ランタイム終了など）に
/// AI プロセスが孤児として残らないよう、プロセスグループ全体へ SIGKILL を送る。
///
/// リーダーが回収済みで、同じプロセスグループに生存プロセスも残っていなければ何もしない
/// （`terminate()` や自然終了で停止済みの場合）。リーダーを回収していないうちは PID が
/// 再利用されないため、pgid 宛ての SIGKILL が無関係なプロセスを巻き込むことはない。
/// ブロックしないよう、ここでは待たずにシグナルを送るだけにする（ゾンビの回収は
/// Tokio の子プロセス回収機構に任せる）。
impl Drop for ManagedChild {
    fn drop(&mut self) {
        if !self.kill_group_on_drop {
            return;
        }
        let leader_exited = matches!(self.try_wait(), Ok(Some(_)));
        if leader_exited && !is_group_alive(self.pgid) {
            return;
        }
        if let Err(err) = send_group_signal(self.pgid, Signal::SIGKILL) {
            tracing::warn!(
                pgid = self.pgid.as_raw(),
                error = %err,
                "破棄時の SIGKILL 送信に失敗"
            );
        }
    }
}

/// 指定したプロセスグループ全体にシグナルを送る。
///
/// 対象がすでに終了している（`ESRCH`）場合は正常として `Ok(())` を返す。
pub fn send_group_signal(pgid: Pid, signal: Signal) -> std::io::Result<()> {
    match killpg(pgid, signal) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(err) => Err(std::io::Error::from_raw_os_error(err as i32)),
    }
}

/// 指定したプロセスグループに生存中（ゾンビ以外）のプロセスが残っているか確認する。
///
/// `/proc/<pid>/stat` を参照し、同じプロセスグループに属する状態 `Z`（ゾンビ）以外の
/// プロセスが 1 つでもあれば `true` を返す。`/proc` を読めない環境では
/// `killpg(pgid, None)` の結果にフォールバックする。
pub fn is_group_alive(pgid: Pid) -> bool {
    if pgid.as_raw() <= 0 || matches!(killpg(pgid, None), Err(Errno::ESRCH)) {
        return false;
    }
    match is_group_alive_in_proc(pgid, Path::new("/proc")) {
        Some(alive) => alive,
        None => !matches!(killpg(pgid, None), Err(Errno::ESRCH)),
    }
}

/// 指定した `/proc` ルートを走査し、`pgid` に属する非ゾンビのプロセスがあるか判定する。
///
/// `/proc` 自体が読めない、あるいは 1 件も `/proc/<pid>/stat` を解釈できなかった場合は
/// `None` を返し、呼び出し側のフォールバック判定に委ねる。
fn is_group_alive_in_proc(pgid: Pid, proc_dir: &Path) -> Option<bool> {
    let entries = std::fs::read_dir(proc_dir).ok()?;
    let target_pgid = pgid.as_raw();
    let mut parsed_any = false;

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let stat_path = entry.path().join("stat");
        let Ok(content) = std::fs::read_to_string(stat_path) else {
            // 走査中に終了したプロセスや読み取れないエントリは無視する
            continue;
        };
        let Some((state, pgrp)) = parse_proc_stat(&content) else {
            continue;
        };
        parsed_any = true;
        if pgrp == target_pgid && !matches!(state, 'Z' | 'X' | 'x') {
            return Some(true);
        }
    }

    parsed_any.then_some(false)
}

/// `/proc/<pid>/stat` の 1 行から `(state, pgrp)` を取り出す。
///
/// 2 番目のフィールド `comm` は括弧内に空白や `)` を含みうるため、
/// 末尾の `)` より後ろから `state`・`ppid`・`pgrp` を順に読む。
fn parse_proc_stat(content: &str) -> Option<(char, i32)> {
    let close_paren = content.rfind(')')?;
    let rest = content.get(close_paren + 1..)?;
    let mut fields = rest.split_ascii_whitespace();
    let state_str = fields.next()?;
    let mut state_chars = state_str.chars();
    let state = state_chars.next()?;
    if state_chars.next().is_some() {
        return None;
    }
    let _ppid: i32 = fields.next()?.parse().ok()?;
    let pgrp: i32 = fields.next()?.parse().ok()?;
    Some((state, pgrp))
}

/// `deadline` までにプロセスグループの全プロセスが消滅したら `true` を返す。
async fn wait_group_exit_until(pgid: Pid, deadline: tokio::time::Instant) -> bool {
    loop {
        if !is_group_alive(pgid) {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        let sleep_for = (deadline - now).min(GROUP_POLL_INTERVAL);
        tokio::time::sleep(sleep_for).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_missing_binary_returns_cli_not_found() {
        let err = resolve_binary(Path::new("remoru-nonexistent-cli-binary-xyz")).unwrap_err();
        assert!(matches!(err, HarnessError::CliNotFound { .. }));
        assert_eq!(
            err.error_code(),
            remoru_protocol::ErrorCode::HarnessUnavailable
        );
    }

    #[tokio::test]
    async fn terminate_stops_normal_child_quickly() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60"]);
        let mut child = ManagedChild::spawn_in_process_group(&mut cmd).unwrap();

        let started = tokio::time::Instant::now();
        let status = child.terminate().await.unwrap();
        assert!(!status.success());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "SIGTERM で速やかに止まるはず（経過: {:?}）",
            started.elapsed()
        );
        assert!(
            !is_group_alive(child.pgid()),
            "プロセスグループが消滅しているはず"
        );
    }

    /// リーダーが SIGTERM で先に終了しても、SIGTERM を無視する孫が同じプロセスグループに
    /// 残っていれば猶予後の SIGKILL でグループ全体が停止することを確認する。
    #[tokio::test]
    async fn terminate_kills_sigterm_ignoring_grandchild_when_leader_exits() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", r#"sh -c 'trap "" TERM; sleep 60' & sleep 60"#]);
        let mut child = ManagedChild::spawn_in_process_group(&mut cmd).unwrap();
        let pgid = child.pgid();

        // 孫シェルが trap '' TERM を仕込むまで少し待つ
        tokio::time::sleep(Duration::from_millis(200)).await;

        let grace = Duration::from_millis(300);
        let started = tokio::time::Instant::now();
        let _status = child.terminate_gracefully(grace).await.unwrap();
        let elapsed = started.elapsed();

        assert!(
            !is_group_alive(pgid),
            "SIGKILL 後にプロセスグループ（pgid={pgid}）の全プロセスが終了しているはず"
        );
        assert!(
            elapsed >= Duration::from_millis(250) && elapsed < Duration::from_secs(3),
            "猶予時間後に SIGKILL で停止するはず（経過: {elapsed:?}）"
        );
    }

    /// リーダーがすでに終了していた場合でも、同じプロセスグループに残存する子孫へ
    /// SIGTERM → 猶予 → SIGKILL が適用されてグループが全滅することを確認する。
    #[tokio::test]
    async fn terminate_kills_surviving_descendants_when_leader_already_exited() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", r#"sh -c 'trap "" TERM; sleep 60' & exit 0"#]);
        let mut child = ManagedChild::spawn_in_process_group(&mut cmd).unwrap();
        let pgid = child.pgid();

        // リーダーが終了して孫だけが残る状態になるまで待つ
        let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let leader_exited = loop {
            if child.try_wait().unwrap().is_some() {
                break true;
            }
            if tokio::time::Instant::now() >= wait_deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(leader_exited, "リーダーは先に終了するはず");
        // 孫シェルが trap '' TERM を仕込むまで少し待つ
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(is_group_alive(pgid), "孫プロセスが生存しているはず");

        let grace = Duration::from_millis(300);
        let started = tokio::time::Instant::now();
        let status = child.terminate_gracefully(grace).await.unwrap();
        let elapsed = started.elapsed();

        assert!(status.success(), "リーダー自身の終了コード（0）が返るはず");
        assert!(
            !is_group_alive(pgid),
            "リーダー終了後の残存子孫も SIGKILL で全滅するはず"
        );
        assert!(
            elapsed >= Duration::from_millis(250) && elapsed < Duration::from_secs(3),
            "猶予時間後に SIGKILL で停止するはず（経過: {elapsed:?}）"
        );
    }

    /// 停止処理を経ずに `ManagedChild` を破棄すると、SIGTERM を無視する子孫を含む
    /// プロセスグループ全体が SIGKILL で止まることを確認する。
    #[tokio::test]
    async fn drop_kills_process_group() {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            r#"sh -c 'trap "" TERM; sleep 60' & trap "" TERM; sleep 60"#,
        ]);
        let child = ManagedChild::spawn_in_process_group(&mut cmd).unwrap();
        let pgid = child.pgid();

        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(is_group_alive(pgid), "drop 前は生存しているはず");

        drop(child);

        let stopped =
            wait_group_exit_until(pgid, tokio::time::Instant::now() + Duration::from_secs(2)).await;
        assert!(
            stopped,
            "drop 後にプロセスグループ（pgid={pgid}）が停止しているはず"
        );
    }

    /// `tokio::spawn` した実行タスクを中断（abort）して `ManagedChild` が drop された場合も
    /// プロセスグループが止まることを確認する。
    #[tokio::test]
    async fn aborting_owner_task_kills_process_group() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60"]);
        let mut child = ManagedChild::spawn_in_process_group(&mut cmd).unwrap();
        let pgid = child.pgid();

        let task = tokio::spawn(async move {
            let _ = child.wait().await;
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(is_group_alive(pgid));

        task.abort();
        let _ = task.await;

        let stopped =
            wait_group_exit_until(pgid, tokio::time::Instant::now() + Duration::from_secs(2)).await;
        assert!(stopped, "タスク中断後にプロセスグループが停止しているはず");
    }

    /// 自然終了して回収済みの `ManagedChild` を破棄しても何も起きないことを確認する。
    #[tokio::test]
    async fn drop_after_reap_is_noop() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 0"]);
        let mut child = ManagedChild::spawn_in_process_group(&mut cmd).unwrap();
        let status = child.wait().await.unwrap();
        assert!(status.success());
        drop(child);
    }

    #[test]
    fn parse_proc_stat_handles_spaces_and_parens_in_comm() {
        let normal = "12345 (sleep) S 12344 12344 12344 0 -1 4194304";
        assert_eq!(parse_proc_stat(normal), Some(('S', 12344)));

        let zombie_with_parens = "99 (my (weird) proc) Z 1 4321 1 0 -1 4194304";
        assert_eq!(parse_proc_stat(zombie_with_parens), Some(('Z', 4321)));

        assert_eq!(parse_proc_stat("broken line without parens"), None);
        assert_eq!(parse_proc_stat("10 (ok) ZZ 1 10"), None);
    }

    #[test]
    fn is_group_alive_in_proc_distinguishes_zombies_from_running() {
        let dir = tempfile::tempdir().unwrap();
        let pgid = Pid::from_raw(5000);

        // 空の /proc ディレクトリでは解釈不能として None（フォールバック）になる
        assert_eq!(is_group_alive_in_proc(pgid, dir.path()), None);
        assert_eq!(
            is_group_alive_in_proc(pgid, &dir.path().join("nonexistent")),
            None
        );

        // 対象グループにゾンビ（Z）だけが残っている場合は生きていない（false）
        let zombie_dir = dir.path().join("5001");
        std::fs::create_dir_all(&zombie_dir).unwrap();
        std::fs::write(
            zombie_dir.join("stat"),
            "5001 (sleep) Z 1 5000 5000 0 -1 0\n",
        )
        .unwrap();
        // 別グループの生存プロセスがあっても対象グループは生きていない
        let other_dir = dir.path().join("6000");
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(
            other_dir.join("stat"),
            "6000 (other) S 1 6000 6000 0 -1 0\n",
        )
        .unwrap();
        assert_eq!(is_group_alive_in_proc(pgid, dir.path()), Some(false));

        // 対象グループに生存プロセス（S）が 1 つでもあれば生きている（true）
        let alive_dir = dir.path().join("5002");
        std::fs::create_dir_all(&alive_dir).unwrap();
        std::fs::write(
            alive_dir.join("stat"),
            "5002 (child (bg)) S 1 5000 5000 0 -1 0\n",
        )
        .unwrap();
        assert_eq!(is_group_alive_in_proc(pgid, dir.path()), Some(true));
    }

    /// 未回収のゾンビだけが残っているプロセスグループを `is_group_alive` が
    /// 生存していないと判定することを確認する。
    #[tokio::test]
    async fn is_group_alive_treats_unreaped_zombie_as_not_alive() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 0"]);
        let mut child = ManagedChild::spawn_in_process_group(&mut cmd).unwrap();
        let pgid = child.pgid();
        let stat_path = PathBuf::from(format!("/proc/{}/stat", pgid.as_raw()));

        // 子プロセスが終了して未回収ゾンビ（状態 Z）になるまで待つ
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let became_zombie = loop {
            if let Ok(content) = std::fs::read_to_string(&stat_path)
                && matches!(parse_proc_stat(&content), Some(('Z', _)))
            {
                break true;
            }
            if tokio::time::Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(became_zombie, "未回収の子プロセスがゾンビ（Z）になるはず");

        // カーネル上はゾンビが残っているため killpg(..., None) は成功するが、
        // is_group_alive はゾンビのみを非生存として扱う
        assert!(
            killpg(pgid, None).is_ok(),
            "未回収ゾンビに対して killpg(pgid, 0) は成功するはず"
        );
        assert!(
            !is_group_alive(pgid),
            "ゾンビだけが残っているプロセスグループは生きていないと判定するはず"
        );

        let status = child.wait().await.unwrap();
        assert!(status.success());
    }
}
