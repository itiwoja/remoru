//! redb のキー生成・解釈とプレフィックス範囲計算。
//!
//! 仕様は docs/design/04_data.md。
//! - キーは `/` 区切り。ブランチ名は最後の要素としてそのまま入れ、`/` で分けて読まない。
//! - 連番・パート番号・チャンク番号・ジャーナル連番は u64 ビッグエンディアン 8 バイト。

use super::error::{Result, StoreError};

pub(crate) const KEY_SCHEMA_VERSION: &[u8] = b"meta/schema_version";
pub(crate) const KEY_JOURNAL_SEQ: &[u8] = b"meta/journal_seq";

pub(crate) const PREFIX_REPO: &[u8] = b"repo/";
pub(crate) const PREFIX_WT: &[u8] = b"wt/";
pub(crate) const PREFIX_SESS: &[u8] = b"sess/";
pub(crate) const PREFIX_MSG: &[u8] = b"msg/";
pub(crate) const PREFIX_PART: &[u8] = b"part/";
pub(crate) const PREFIX_SHOUT: &[u8] = b"shout/";
pub(crate) const PREFIX_JOURNAL: &[u8] = b"journal/";
pub(crate) const PREFIX_CFG: &[u8] = b"cfg/";

/// `/` を含まない識別子（`repo_id`・`session_id`・`cfg` 名）を検証する。
pub(crate) fn validate_segment(label: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(StoreError::InvalidKey(format!("{label} が空です")));
    }
    if value.contains('/') {
        return Err(StoreError::InvalidKey(format!(
            "{label} に '/' を含めることはできません: {value}"
        )));
    }
    Ok(())
}

/// ブランチ名（`/` を含んでよいが空は不可）を検証する。
pub(crate) fn validate_branch(branch: &str) -> Result<()> {
    if branch.is_empty() {
        return Err(StoreError::InvalidKey("branch が空です".to_string()));
    }
    Ok(())
}

/// バイト列プレフィックスに対する排他的上限（`prefix <= k < end`）を計算する。
/// すべてのバイトが `0xff` の場合のみ `None`（上限なし）を返す。
pub(crate) fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < u8::MAX {
            end.push(last + 1);
            return Some(end);
        }
    }
    None
}

pub(crate) fn repo_key(repo_id: &str) -> Result<Vec<u8>> {
    validate_segment("repo_id", repo_id)?;
    let mut k = Vec::with_capacity(PREFIX_REPO.len() + repo_id.len());
    k.extend_from_slice(PREFIX_REPO);
    k.extend_from_slice(repo_id.as_bytes());
    Ok(k)
}

pub(crate) fn parse_repo_key(key: &[u8]) -> Result<String> {
    let rest = key
        .strip_prefix(PREFIX_REPO)
        .ok_or_else(|| StoreError::CorruptKey("repo/ プレフィックスがありません".to_string()))?;
    let repo_id = std::str::from_utf8(rest)
        .map_err(|_| StoreError::CorruptKey("repo_id が UTF-8 ではありません".to_string()))?;
    Ok(repo_id.to_string())
}

pub(crate) fn wt_prefix(repo_id: &str) -> Result<Vec<u8>> {
    validate_segment("repo_id", repo_id)?;
    let mut k = Vec::with_capacity(PREFIX_WT.len() + repo_id.len() + 1);
    k.extend_from_slice(PREFIX_WT);
    k.extend_from_slice(repo_id.as_bytes());
    k.push(b'/');
    Ok(k)
}

pub(crate) fn wt_key(repo_id: &str, branch: &str) -> Result<Vec<u8>> {
    validate_segment("repo_id", repo_id)?;
    validate_branch(branch)?;
    let mut k = Vec::with_capacity(PREFIX_WT.len() + repo_id.len() + 1 + branch.len());
    k.extend_from_slice(PREFIX_WT);
    k.extend_from_slice(repo_id.as_bytes());
    k.push(b'/');
    k.extend_from_slice(branch.as_bytes());
    Ok(k)
}

pub(crate) fn parse_wt_key(key: &[u8]) -> Result<(String, String)> {
    let rest = key
        .strip_prefix(PREFIX_WT)
        .ok_or_else(|| StoreError::CorruptKey("wt/ プレフィックスがありません".to_string()))?;
    let sep = rest
        .iter()
        .position(|&b| b == b'/')
        .ok_or_else(|| StoreError::CorruptKey("wt キーに区切りがありません".to_string()))?;
    let repo_id = std::str::from_utf8(&rest[..sep])
        .map_err(|_| StoreError::CorruptKey("wt の repo_id が UTF-8 ではありません".to_string()))?;
    let branch = std::str::from_utf8(&rest[sep + 1..])
        .map_err(|_| StoreError::CorruptKey("wt の branch が UTF-8 ではありません".to_string()))?;
    Ok((repo_id.to_string(), branch.to_string()))
}

pub(crate) fn sess_prefix(repo_id: &str) -> Result<Vec<u8>> {
    validate_segment("repo_id", repo_id)?;
    let mut k = Vec::with_capacity(PREFIX_SESS.len() + repo_id.len() + 1);
    k.extend_from_slice(PREFIX_SESS);
    k.extend_from_slice(repo_id.as_bytes());
    k.push(b'/');
    Ok(k)
}

pub(crate) fn sess_key(repo_id: &str, session_id: &str) -> Result<Vec<u8>> {
    validate_segment("repo_id", repo_id)?;
    validate_segment("session_id", session_id)?;
    let mut k = Vec::with_capacity(PREFIX_SESS.len() + repo_id.len() + 1 + session_id.len());
    k.extend_from_slice(PREFIX_SESS);
    k.extend_from_slice(repo_id.as_bytes());
    k.push(b'/');
    k.extend_from_slice(session_id.as_bytes());
    Ok(k)
}

pub(crate) fn parse_sess_key(key: &[u8]) -> Result<(String, String)> {
    let rest = key
        .strip_prefix(PREFIX_SESS)
        .ok_or_else(|| StoreError::CorruptKey("sess/ プレフィックスがありません".to_string()))?;
    let sep = rest
        .iter()
        .position(|&b| b == b'/')
        .ok_or_else(|| StoreError::CorruptKey("sess キーに区切りがありません".to_string()))?;
    let repo_id = std::str::from_utf8(&rest[..sep]).map_err(|_| {
        StoreError::CorruptKey("sess の repo_id が UTF-8 ではありません".to_string())
    })?;
    let session_id = std::str::from_utf8(&rest[sep + 1..]).map_err(|_| {
        StoreError::CorruptKey("sess の session_id が UTF-8 ではありません".to_string())
    })?;
    Ok((repo_id.to_string(), session_id.to_string()))
}

pub(crate) fn msg_prefix(session_id: &str) -> Result<Vec<u8>> {
    validate_segment("session_id", session_id)?;
    let mut k = Vec::with_capacity(PREFIX_MSG.len() + session_id.len() + 1);
    k.extend_from_slice(PREFIX_MSG);
    k.extend_from_slice(session_id.as_bytes());
    k.push(b'/');
    Ok(k)
}

pub(crate) fn msg_key(session_id: &str, seq: u64) -> Result<Vec<u8>> {
    validate_segment("session_id", session_id)?;
    let mut k = Vec::with_capacity(PREFIX_MSG.len() + session_id.len() + 1 + 8);
    k.extend_from_slice(PREFIX_MSG);
    k.extend_from_slice(session_id.as_bytes());
    k.push(b'/');
    k.extend_from_slice(&seq.to_be_bytes());
    Ok(k)
}

pub(crate) fn parse_msg_key(key: &[u8]) -> Result<(String, u64)> {
    let rest = key
        .strip_prefix(PREFIX_MSG)
        .ok_or_else(|| StoreError::CorruptKey("msg/ プレフィックスがありません".to_string()))?;
    if rest.len() < 10 {
        return Err(StoreError::CorruptKey("msg キーが短すぎます".to_string()));
    }
    let split = rest.len() - 8;
    if rest[split - 1] != b'/' {
        return Err(StoreError::CorruptKey(
            "msg キーの seq 区切りがありません".to_string(),
        ));
    }
    let session_id = std::str::from_utf8(&rest[..split - 1]).map_err(|_| {
        StoreError::CorruptKey("msg の session_id が UTF-8 ではありません".to_string())
    })?;
    let seq_bytes: [u8; 8] = rest[split..]
        .try_into()
        .map_err(|_| StoreError::CorruptKey("msg の seq 長が不正です".to_string()))?;
    Ok((session_id.to_string(), u64::from_be_bytes(seq_bytes)))
}

pub(crate) fn part_session_prefix(session_id: &str) -> Result<Vec<u8>> {
    validate_segment("session_id", session_id)?;
    let mut k = Vec::with_capacity(PREFIX_PART.len() + session_id.len() + 1);
    k.extend_from_slice(PREFIX_PART);
    k.extend_from_slice(session_id.as_bytes());
    k.push(b'/');
    Ok(k)
}

pub(crate) fn part_msg_prefix(session_id: &str, seq: u64) -> Result<Vec<u8>> {
    validate_segment("session_id", session_id)?;
    let mut k = Vec::with_capacity(PREFIX_PART.len() + session_id.len() + 1 + 8 + 1);
    k.extend_from_slice(PREFIX_PART);
    k.extend_from_slice(session_id.as_bytes());
    k.push(b'/');
    k.extend_from_slice(&seq.to_be_bytes());
    k.push(b'/');
    Ok(k)
}

pub(crate) fn part_key(session_id: &str, seq: u64, part_no: u64) -> Result<Vec<u8>> {
    let mut k = part_msg_prefix(session_id, seq)?;
    k.extend_from_slice(&part_no.to_be_bytes());
    Ok(k)
}

pub(crate) fn parse_part_key(key: &[u8]) -> Result<(String, u64, u64)> {
    parse_triple_u64_key(key, PREFIX_PART, "part")
}

pub(crate) fn shout_session_prefix(session_id: &str) -> Result<Vec<u8>> {
    validate_segment("session_id", session_id)?;
    let mut k = Vec::with_capacity(PREFIX_SHOUT.len() + session_id.len() + 1);
    k.extend_from_slice(PREFIX_SHOUT);
    k.extend_from_slice(session_id.as_bytes());
    k.push(b'/');
    Ok(k)
}

pub(crate) fn shout_msg_prefix(session_id: &str, seq: u64) -> Result<Vec<u8>> {
    validate_segment("session_id", session_id)?;
    let mut k = Vec::with_capacity(PREFIX_SHOUT.len() + session_id.len() + 1 + 8 + 1);
    k.extend_from_slice(PREFIX_SHOUT);
    k.extend_from_slice(session_id.as_bytes());
    k.push(b'/');
    k.extend_from_slice(&seq.to_be_bytes());
    k.push(b'/');
    Ok(k)
}

pub(crate) fn shout_key(session_id: &str, seq: u64, chunk_no: u64) -> Result<Vec<u8>> {
    let mut k = shout_msg_prefix(session_id, seq)?;
    k.extend_from_slice(&chunk_no.to_be_bytes());
    Ok(k)
}

pub(crate) fn parse_shout_key(key: &[u8]) -> Result<(String, u64, u64)> {
    parse_triple_u64_key(key, PREFIX_SHOUT, "shout")
}

/// `{prefix}{session_id}/{seq:8B}/{no:8B}` 形式のキーを末尾から固定長で解釈する。
/// `seq` や `no` のバイト列に `0x2f`（`/`）が含まれていても正しく分解できる。
fn parse_triple_u64_key(key: &[u8], prefix: &[u8], label: &str) -> Result<(String, u64, u64)> {
    let rest = key
        .strip_prefix(prefix)
        .ok_or_else(|| StoreError::CorruptKey(format!("{label}/ プレフィックスがありません")))?;
    // 最小長: session_id(1) + '/'(1) + seq(8) + '/'(1) + no(8) = 19
    if rest.len() < 19 {
        return Err(StoreError::CorruptKey(format!("{label} キーが短すぎます")));
    }
    let no_start = rest.len() - 8;
    let seq_start = no_start - 9;
    if rest[no_start - 1] != b'/' || rest[seq_start - 1] != b'/' {
        return Err(StoreError::CorruptKey(format!(
            "{label} キーの区切り位置が不正です"
        )));
    }
    let session_id = std::str::from_utf8(&rest[..seq_start - 1]).map_err(|_| {
        StoreError::CorruptKey(format!("{label} の session_id が UTF-8 ではありません"))
    })?;
    let seq_bytes: [u8; 8] = rest[seq_start..seq_start + 8]
        .try_into()
        .map_err(|_| StoreError::CorruptKey(format!("{label} の seq 長が不正です")))?;
    let no_bytes: [u8; 8] = rest[no_start..]
        .try_into()
        .map_err(|_| StoreError::CorruptKey(format!("{label} の番号長が不正です")))?;
    Ok((
        session_id.to_string(),
        u64::from_be_bytes(seq_bytes),
        u64::from_be_bytes(no_bytes),
    ))
}

pub(crate) fn journal_key(seq: u64) -> Vec<u8> {
    let mut k = Vec::with_capacity(PREFIX_JOURNAL.len() + 8);
    k.extend_from_slice(PREFIX_JOURNAL);
    k.extend_from_slice(&seq.to_be_bytes());
    k
}

pub(crate) fn parse_journal_key(key: &[u8]) -> Result<u64> {
    let rest = key
        .strip_prefix(PREFIX_JOURNAL)
        .ok_or_else(|| StoreError::CorruptKey("journal/ プレフィックスがありません".to_string()))?;
    let seq_bytes: [u8; 8] = rest
        .try_into()
        .map_err(|_| StoreError::CorruptKey("journal の seq 長が不正です".to_string()))?;
    Ok(u64::from_be_bytes(seq_bytes))
}

pub(crate) fn cfg_key(name: &str) -> Result<Vec<u8>> {
    validate_segment("cfg_name", name)?;
    let mut k = Vec::with_capacity(PREFIX_CFG.len() + name.len());
    k.extend_from_slice(PREFIX_CFG);
    k.extend_from_slice(name.as_bytes());
    Ok(k)
}

pub(crate) fn parse_cfg_key(key: &[u8]) -> Result<String> {
    let rest = key
        .strip_prefix(PREFIX_CFG)
        .ok_or_else(|| StoreError::CorruptKey("cfg/ プレフィックスがありません".to_string()))?;
    let name = std::str::from_utf8(rest)
        .map_err(|_| StoreError::CorruptKey("cfg キー名が UTF-8 ではありません".to_string()))?;
    Ok(name.to_string())
}
