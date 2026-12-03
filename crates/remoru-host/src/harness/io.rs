//! ハーネス共通の入出力ヘルパー。
//!
//! Pi・Claude Code・OpenCode の実装で同じ処理を重複させないよう、
//! 1 行 JSON の読み取り・stderr の吸い出し・子プロセスの終了待ち・文字列の切り詰め・
//! unified diff の行数集計をここへまとめる。ハーネスごとの違いは引数で受け取る。

use std::{process::ExitStatus, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    process::ChildStderr,
};

use super::{
    HarnessError,
    process::{ManagedChild, is_group_alive},
};

/// エラー報告用に保持する stderr の上限バイト数。
pub const MAX_STDERR_CAPTURE_BYTES: usize = 8 * 1024;

/// `s` を先頭から `max_chars` 文字までに切り詰め、切り詰めた場合は末尾に `…` を付ける。
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// 標準 unified diff パッチから追加行数・削除行数を数える。
pub fn count_unified_diff_lines(patch: &str) -> (u64, u64) {
    let mut added = 0u64;
    let mut removed = 0u64;
    let mut in_hunk = false;

    for line in patch.lines() {
        if line.starts_with("@@") {
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        if line.starts_with('+') {
            added = added.saturating_add(1);
        } else if line.starts_with('-') {
            removed = removed.saturating_add(1);
        }
    }

    (added, removed)
}

/// LF (`0x0A`) のみを区切りとして 1 行読み込む（U+2028 / U+2029 では分割しない）。
///
/// 1 行（改行・行末の CR を除く）が `max_bytes` を超えた場合や UTF-8 でない場合は
/// [`HarnessError::Protocol`] を返す。`label` はエラー文言に入れる出力の呼び名
/// （例：`"RPC"`・`"stream-json"`）。
pub async fn read_json_line_with_limit<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    label: &str,
) -> Result<Option<String>, HarnessError> {
    let too_long = || {
        HarnessError::Protocol(format!(
            "{label} の 1 行が上限（{max_bytes} バイト）を超えました"
        ))
    };

    buf.clear();
    loop {
        let available = reader.fill_buf().await.map_err(HarnessError::Io)?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }

        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let line_chunk = &available[..nl_pos];
            let effective_len = if nl_pos == 0 && buf.last() == Some(&b'\r') {
                buf.len() - 1
            } else if line_chunk.last() == Some(&b'\r') {
                buf.len() + line_chunk.len() - 1
            } else {
                buf.len() + line_chunk.len()
            };
            if effective_len > max_bytes {
                reader.consume(nl_pos + 1);
                buf.clear();
                return Err(too_long());
            }
            buf.extend_from_slice(line_chunk);
            reader.consume(nl_pos + 1);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            break;
        }

        let new_len = buf.len().saturating_add(available.len());
        let allow_trailing_cr =
            new_len == max_bytes.saturating_add(1) && available.last() == Some(&b'\r');
        if new_len > max_bytes && !allow_trailing_cr {
            let len = available.len();
            reader.consume(len);
            buf.clear();
            return Err(too_long());
        }

        buf.extend_from_slice(available);
        let len = available.len();
        reader.consume(len);
    }

    if buf.len() > max_bytes {
        buf.clear();
        return Err(too_long());
    }

    let line = String::from_utf8(std::mem::take(buf)).map_err(|err| {
        HarnessError::Protocol(format!("{label} 出力が UTF-8 ではありません: {err}"))
    })?;
    Ok(Some(line))
}

/// 子プロセスの自然終了を `wait_timeout` まで待ち、リーダーが未終了または回収後も同じ
/// プロセスグループに生存プロセスが残っていれば `terminate()`（SIGTERM → 最大 5 秒 → SIGKILL）で停止する。
///
/// リーダーが待機時間内に自然終了した場合は、その [`ExitStatus`] を返す。
pub async fn shutdown_child(
    child: &mut ManagedChild,
    wait_timeout: Duration,
) -> Option<ExitStatus> {
    let exit_status = match tokio::time::timeout(wait_timeout, child.wait()).await {
        Ok(Ok(status)) => Some(status),
        Ok(Err(err)) => {
            tracing::debug!(
                pgid = child.pgid().as_raw(),
                error = %err,
                "子プロセスの終了待機に失敗"
            );
            None
        }
        Err(_) => None,
    };

    if exit_status.is_none() || is_group_alive(child.pgid()) {
        let _ = child.terminate().await;
    }

    exit_status
}

/// stderr のパイプ詰まりを防ぎつつ末尾の [`MAX_STDERR_CAPTURE_BYTES`] バイトだけ保持する。
pub async fn drain_stderr(stderr: Option<ChildStderr>) -> String {
    let Some(mut stderr) = stderr else {
        return String::new();
    };
    let mut captured = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                captured.extend_from_slice(&chunk[..n]);
                if captured.len() > MAX_STDERR_CAPTURE_BYTES {
                    let overflow = captured.len() - MAX_STDERR_CAPTURE_BYTES;
                    captured.drain(..overflow);
                }
            }
        }
    }
    String::from_utf8_lossy(&captured).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_chars_appends_ellipsis_only_when_truncated() {
        assert_eq!(truncate_chars("abc", 3), "abc");
        assert_eq!(truncate_chars("abcd", 3), "abc…");
        assert_eq!(truncate_chars("あいうえ", 2), "あい…");
    }

    #[tokio::test]
    async fn read_json_line_error_message_uses_label() {
        let mut buf = Vec::new();
        let mut reader = BufReader::new(&b"123456\n"[..]);
        let err = read_json_line_with_limit(&mut reader, &mut buf, 5, "RPC")
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("RPC の 1 行が上限（5 バイト）を超えました"),
            "{err}"
        );

        let mut reader = BufReader::new(&b"\xff\n"[..]);
        let err = read_json_line_with_limit(&mut reader, &mut buf, 5, "stream-json")
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("stream-json 出力が UTF-8 ではありません"),
            "{err}"
        );
    }
}
