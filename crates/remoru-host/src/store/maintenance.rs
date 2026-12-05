//! docs/design/03_architecture.md「CLI」の保守用読み取り。
use super::{
    KV_TABLE,
    error::{Result, StoreError},
    keys,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use redb::{Database, ReadableDatabase, ReadableTable};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// admin.sock の応答 1 件（1 行の JSON）。dump は 1 行、export は 1 ファイル、verify は 1 問題ごと。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Frame {
    /// 末尾の改行を含む JSON Lines の 1 行
    Dump {
        line: String,
    },
    /// export のファイル 1 つの始まり。続く `FileData` を `FileEnd` まで連結したものが本文
    FileStart {
        path: String,
    },
    /// 本文の断片（`FILE_DATA_MAX` バイト以下）
    FileData {
        data: String,
    },
    FileEnd,
    Problem {
        message: String,
    },
    Error {
        message: String,
    },
    Done,
}

/// `FileData` 1 件の最大バイト数。
pub const FILE_DATA_MAX: usize = 64 * 1024;

/// フレームの受け手。`Err` を返すと処理を打ち切る。
pub type Sink<'a> = &'a mut dyn FnMut(Frame) -> Result<()>;

fn readable_key(key: &[u8]) -> String {
    if let Ok((s, n)) = keys::parse_msg_key(key) {
        return format!("msg/{s}/{n}");
    }
    if let Ok((s, n, p)) = keys::parse_part_key(key) {
        return format!("part/{s}/{n}/{p}");
    }
    if let Ok((s, n, p)) = keys::parse_shout_key(key) {
        return format!("shout/{s}/{n}/{p}");
    }
    if let Ok(n) = keys::parse_journal_key(key) {
        return format!("journal/{n}");
    }
    String::from_utf8_lossy(key).into_owned()
}

pub(super) fn dump(db: &Database, sink: Sink) -> Result<()> {
    let txn = db.begin_read()?;
    let table = txn.open_table(KV_TABLE)?;
    for row in table.iter()? {
        let (key, value) = row?;
        let key = key.value();
        let value = value.value();
        let mut record = json!({"key": readable_key(key), "raw_key": STANDARD.encode(key)});
        if !key.starts_with(keys::PREFIX_SHOUT)
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(value)
        {
            if serde_json::to_vec(&v)? != value {
                record["bytes"] = json!(STANDARD.encode(value));
            }
            record["value"] = v;
        } else {
            record["bytes"] = json!(STANDARD.encode(value));
        }
        let mut line = serde_json::to_string(&record)?;
        line.push('\n');
        sink(Frame::Dump { line })?;
    }
    Ok(())
}

/// 既知のキーの値が、読み出し側と同じ型で解釈できるか。
fn record_is_invalid(key: &[u8], value: &[u8]) -> bool {
    use super::model as m;
    fn bad<T: serde::de::DeserializeOwned>(v: &[u8]) -> bool {
        serde_json::from_slice::<T>(v).is_err()
    }
    if keys::parse_repo_key(key).is_ok() {
        bad::<m::RepoRecord>(value)
    } else if keys::parse_wt_key(key).is_ok() {
        bad::<m::WorktreeRecord>(value)
    } else if keys::parse_sess_key(key).is_ok() {
        bad::<m::SessionRecord>(value)
    } else if keys::parse_msg_key(key).is_ok() {
        bad::<m::MessageRecord>(value)
    } else if keys::parse_part_key(key).is_ok() {
        bad::<m::StoredPart>(value)
    } else if keys::parse_journal_key(key).is_ok() {
        bad::<m::JournalRecord>(value)
    } else if key == keys::KEY_JOURNAL_SEQ {
        bad::<u64>(value)
    } else if let Ok(name) = keys::parse_cfg_key(key) {
        match name.as_str() {
            m::CFG_REPOS_ROOT => bad::<Option<String>>(value),
            m::CFG_DEFAULT_HARNESS => bad::<remoru_protocol::HarnessKind>(value),
            m::CFG_INSTALL_DONE => bad::<bool>(value),
            _ => false,
        }
    } else {
        false
    }
}

/// 2 周目で参照先を確かめるための最小限の情報（値本体は持たない）。
enum Reference {
    Worktree {
        repo: String,
        session_id: Option<String>,
    },
    Session {
        repo: String,
    },
    /// 親のメッセージが要るもの（part・shout）か、セッションだけで足りるもの（msg）
    Child {
        sid: String,
        seq: u64,
        needs_msg: bool,
    },
}

// docs/design/04_data.md「キー」「メッセージ」の参照と出力を検査する。
// 値本体は保持せず、参照の情報とチャンク長だけを集める。
pub(super) fn verify(db: &Database, sink: Sink) -> Result<()> {
    let txn = db.begin_read()?;
    let table = txn.open_table(KV_TABLE)?;
    let mut problem = |message: String| sink(Frame::Problem { message });
    let mut refs: Vec<(Vec<u8>, Reference)> = Vec::new();
    let mut repos = BTreeSet::new();
    let mut sessions: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut messages = BTreeMap::new();
    let mut chunks: BTreeMap<(String, u64), Vec<(u64, usize)>> = BTreeMap::new();
    let mut schema = false;
    for row in table.iter()? {
        let (k, v) = row?;
        let (k, v) = (k.value(), v.value());
        if k == keys::KEY_SCHEMA_VERSION {
            schema = serde_json::from_slice::<u32>(v).is_ok();
        }
        let json_ok = serde_json::from_slice::<serde_json::Value>(v).is_ok();
        if k != keys::KEY_SCHEMA_VERSION && !k.starts_with(keys::PREFIX_SHOUT) && !json_ok {
            problem(format!("{}: JSON が不正です", readable_key(k)))?;
        }
        if json_ok && record_is_invalid(k, v) {
            let name = readable_key(k);
            let what = if k == keys::KEY_JOURNAL_SEQ || k.starts_with(keys::PREFIX_CFG) {
                "値の型が不正です"
            } else {
                "レコードが不正です"
            };
            problem(format!("{name}: {what}"))?;
        }
        if let Ok(id) = keys::parse_repo_key(k) {
            repos.insert(id);
        }
        if let Ok((repo, branch)) = keys::parse_wt_key(k) {
            let _ = branch;
            let session_id = serde_json::from_slice::<super::model::WorktreeRecord>(v)
                .ok()
                .map(|wt| wt.session_id);
            refs.push((k.to_vec(), Reference::Worktree { repo, session_id }));
        }
        if let Ok((repo, sid)) = keys::parse_sess_key(k) {
            refs.push((k.to_vec(), Reference::Session { repo: repo.clone() }));
            if let Ok(s) = serde_json::from_slice::<super::model::SessionRecord>(v) {
                sessions.insert(sid, (repo, s.last_seq));
            }
        }
        if let Ok((sid, seq)) = keys::parse_msg_key(k) {
            refs.push((
                k.to_vec(),
                Reference::Child {
                    sid: sid.clone(),
                    seq,
                    needs_msg: false,
                },
            ));
            if let Ok(m) = serde_json::from_slice::<super::model::MessageRecord>(v) {
                messages.insert((sid, seq), (m.output_bytes, m.output_truncated));
            }
        }
        if let Ok((sid, seq, _)) = keys::parse_part_key(k) {
            refs.push((
                k.to_vec(),
                Reference::Child {
                    sid,
                    seq,
                    needs_msg: true,
                },
            ));
        }
        if let Ok((sid, seq, no)) = keys::parse_shout_key(k) {
            chunks
                .entry((sid.clone(), seq))
                .or_default()
                .push((no, v.len()));
            refs.push((
                k.to_vec(),
                Reference::Child {
                    sid,
                    seq,
                    needs_msg: true,
                },
            ));
        }
    }
    if !schema {
        problem("meta/schema_version が無いか不正です".into())?;
    }
    for (k, reference) in &refs {
        let name = readable_key(k);
        match reference {
            Reference::Worktree { repo, session_id } => {
                let missing_session = session_id
                    .as_ref()
                    .is_some_and(|sid| !sessions.get(sid).is_some_and(|(r, _)| r == repo));
                if !repos.contains(repo) {
                    problem(format!(
                        "{name}: repo がありません{}",
                        if missing_session {
                            "、sess がありません"
                        } else {
                            ""
                        }
                    ))?;
                } else if missing_session {
                    problem(format!("{name}: sess がありません"))?;
                }
            }
            Reference::Session { repo } => {
                if !repos.contains(repo) {
                    problem(format!("{name}: repo がありません"))?;
                }
            }
            Reference::Child {
                sid,
                seq,
                needs_msg,
            } => {
                let has_msg = messages.contains_key(&(sid.clone(), *seq));
                match sessions.get(sid) {
                    None => {
                        problem(format!(
                            "{name}: sess がありません{}",
                            if *needs_msg && !has_msg {
                                "、msg がありません"
                            } else {
                                ""
                            }
                        ))?;
                    }
                    Some((_, last_seq)) => {
                        if !needs_msg && seq > last_seq {
                            problem(format!("{name}: last_seq を超えています"))?;
                        }
                        if *needs_msg && !has_msg {
                            problem(format!("{name}: msg がありません"))?;
                        }
                    }
                }
            }
        }
    }
    for ((sid, seq), (output_bytes, output_truncated)) in &messages {
        let cs = chunks.get(&(sid.clone(), *seq));
        if output_bytes.is_none() && cs.is_none() && output_truncated != &Some(true) {
            continue;
        }
        let total = output_bytes.unwrap_or(0);
        let cs = cs.cloned().unwrap_or_default();
        let size: u64 = cs.iter().map(|(_, len)| *len as u64).sum();
        let truncated = output_truncated.unwrap_or(false);
        let bad = (output_bytes.is_none() && !cs.is_empty())
            || cs.iter().any(|(_, len)| *len == 0)
            || cs.len() > super::model::SHELL_MAX_CHUNKS
            || cs
                .windows(2)
                .any(|w| w[1].0 != w[0].0 + 1 || w[0].1 != super::model::SHELL_CHUNK_SIZE)
            || cs
                .last()
                .is_some_and(|(_, len)| *len > super::model::SHELL_CHUNK_SIZE)
            || (!truncated && (size != total || cs.first().is_some_and(|(n, _)| *n != 0)))
            || (truncated
                && (cs.len() != super::model::SHELL_MAX_CHUNKS
                    || cs.first().is_none_or(|(n, _)| {
                        *n == 0
                            || n.checked_mul(super::model::SHELL_CHUNK_SIZE as u64)
                                .and_then(|offset| offset.checked_add(size))
                                != Some(total)
                    })));
        if bad {
            problem(format!("shout/{sid}/{seq}: 出力チャンクが不整合です"))?;
        }
    }
    Ok(())
}

/// ファイル名（拡張子 `.md` と衝突回避の `-数字` を足す前）の最大バイト数。
const EXPORT_STEM_MAX: usize = 255 - ".md".len() - 12;
/// ディレクトリ名の最大バイト数。
const EXPORT_DIR_MAX: usize = 255;

/// 上限を超える名前は、UTF-8 の境界で切り詰め、元の名前の短いハッシュ（8 桁）を付ける。
fn shorten(name: String, original: &str, max: usize) -> String {
    use sha2::{Digest, Sha256};
    if name.len() <= max {
        return name;
    }
    let digest = Sha256::digest(original.as_bytes());
    let hash: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    let mut cut = max - hash.len() - 1;
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}-{hash}", &name[..cut])
}

fn safe_segment(s: &str, max: usize) -> String {
    let x: String = s
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if x.is_empty() || x == "." || x == ".." {
        "_".into()
    } else {
        shorten(x, s, max)
    }
}

/// `prefix` で始まるキーを昇順に読む。
fn prefix_range<'t>(
    table: &'t redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
) -> Result<redb::Range<'t, &'static [u8], &'static [u8]>> {
    #[cfg(test)]
    SCANS.with(|c| c.set(c.get() + 1));
    Ok(match keys::prefix_end(prefix) {
        Some(end) => table.range(prefix..end.as_slice())?,
        None => table.range(prefix..)?,
    })
}

#[cfg(test)]
thread_local! {
    /// export が開いた範囲走査の回数（メッセージごとに全件を走査しないことの確認用）。
    pub(super) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 本文を `FILE_DATA_MAX` バイト以下の断片に区切って送る。UTF-8 の未完の末尾は次の入力へ持ち越す。
struct FileWriter<'a> {
    sink: &'a mut dyn FnMut(Frame) -> Result<()>,
    buf: String,
    carry: Vec<u8>,
}

impl FileWriter<'_> {
    fn flush(&mut self) -> Result<()> {
        if !self.buf.is_empty() {
            let data = std::mem::take(&mut self.buf);
            (self.sink)(Frame::FileData { data })?;
        }
        Ok(())
    }

    fn push_str(&mut self, mut text: &str) -> Result<()> {
        while !text.is_empty() {
            let room = FILE_DATA_MAX - self.buf.len();
            let mut cut = text.len().min(room);
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            if cut == 0 {
                self.flush()?;
                continue;
            }
            self.buf.push_str(&text[..cut]);
            text = &text[cut..];
            if self.buf.len() >= FILE_DATA_MAX - 3 {
                self.flush()?;
            }
        }
        Ok(())
    }

    fn push_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let mut input = std::mem::take(&mut self.carry);
        input.extend_from_slice(bytes);
        let mut rest: &[u8] = &input;
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    self.push_str(valid)?;
                    rest = &[];
                }
                Err(e) => {
                    let (valid, tail) = rest.split_at(e.valid_up_to());
                    self.push_str(std::str::from_utf8(valid).unwrap_or_default())?;
                    match e.error_len() {
                        Some(n) => {
                            self.push_str("\u{fffd}")?;
                            rest = &tail[n..];
                        }
                        None => {
                            self.carry = tail.to_vec();
                            rest = &[];
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// 持ち越した未完のバイトを置換文字にして出す。
    fn end_bytes(&mut self) -> Result<()> {
        let carry = std::mem::take(&mut self.carry);
        if !carry.is_empty() {
            self.push_str(&String::from_utf8_lossy(&carry))?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        let carry = std::mem::take(&mut self.carry);
        if !carry.is_empty() {
            self.push_str(&String::from_utf8_lossy(&carry))?;
        }
        self.flush()?;
        (self.sink)(Frame::FileEnd)
    }
}

/// 1 セッション = 1 ファイルを、開始・断片・終了のフレームで送る。
/// session・message のプレフィックス範囲だけを読み、本文は断片ごとに流す（1 スレッド分をためない）。
pub(super) fn export(db: &Database, sink: Sink) -> Result<()> {
    let txn = db.begin_read()?;
    let table = txn.open_table(KV_TABLE)?;
    let mut used = BTreeSet::new();
    for row in prefix_range(&table, keys::PREFIX_SESS)? {
        let (k, v) = row?;
        let Ok((rid, sid)) = keys::parse_sess_key(k.value()) else {
            continue;
        };
        let Ok(sess) = serde_json::from_slice::<super::model::SessionRecord>(v.value()) else {
            continue;
        };
        let Ok(msg_prefix) = keys::msg_prefix(&sid) else {
            continue;
        };
        let repo = keys::repo_key(&rid)
            .ok()
            .and_then(|rk| table.get(rk.as_slice()).ok().flatten())
            .and_then(|v| serde_json::from_slice::<super::model::RepoRecord>(v.value()).ok())
            .unwrap_or_default();
        let base = format!(
            "{}/{}",
            safe_segment(&repo.name, EXPORT_DIR_MAX),
            safe_segment(&sess.branch, EXPORT_STEM_MAX)
        );
        let mut path = format!("{base}.md");
        let mut i = 1;
        while !used.insert(path.clone()) {
            path = format!("{base}-{i}.md");
            i += 1;
        }
        sink(Frame::FileStart { path })?;
        let mut out = FileWriter {
            sink: &mut *sink,
            buf: String::new(),
            carry: Vec::new(),
        };
        out.push_str(&format!(
            "# {} / {}\n\n作成日時: {} (UTC epoch ms)\n",
            repo.name, sess.branch, sess.created_at
        ))?;
        for mrow in prefix_range(&table, &msg_prefix)? {
            let (mk, mv) = mrow?;
            let Ok((_, seq)) = keys::parse_msg_key(mk.value()) else {
                continue;
            };
            let Ok(msg) = serde_json::from_slice::<super::model::MessageRecord>(mv.value()) else {
                continue;
            };
            out.push_str(&format!(
                "\n## {:?} / {:?} / {:?} / {:?}\n\n{}\n",
                msg.role, msg.harness, msg.model, msg.status, msg.content
            ))?;
            if let Ok(pp) = keys::part_msg_prefix(&sid, seq) {
                for prow in prefix_range(&table, &pp)? {
                    let (_, pv) = prow?;
                    let Ok(part) = serde_json::from_slice::<super::model::StoredPart>(pv.value())
                    else {
                        continue;
                    };
                    match part {
                        super::model::StoredPart::Text { text: body } => {
                            out.push_str(&format!("\n{body}\n"))?
                        }
                        super::model::StoredPart::Tool { name, summary, .. } => {
                            out.push_str(&format!("\n{name}: {summary}\n"))?
                        }
                        super::model::StoredPart::FileEdit {
                            path,
                            added,
                            removed,
                        } => out.push_str(&format!("\n{path} +{added} -{removed}\n"))?,
                    }
                }
            }
            // シェル出力はチャンクごとに流す。チャンクの切れ目で割れた UTF-8 は持ち越す。
            if let Ok(sp) = keys::shout_msg_prefix(&sid, seq) {
                for srow in prefix_range(&table, &sp)? {
                    let (_, sv) = srow?;
                    out.push_bytes(sv.value())?;
                }
            }
            // 持ち越しはメッセージの中だけ。別のメッセージのバイトとはつなげない。
            out.end_bytes()?;
            if msg.output_truncated == Some(true) {
                out.push_str("\n古い出力は消えています\n")?;
            }
        }
        out.finish()?;
    }
    Ok(())
}

/// コマンドを実行し、結果をフレームで `sink` に送る。成功なら最後に `Done`、失敗なら `Error` を送る。
pub(super) fn run(db: &Database, command: &str, sink: Sink) -> Result<()> {
    let result = match command {
        "dump" => dump(db, sink),
        "verify" => verify(db, sink),
        "export" => export(db, sink),
        _ => Err(StoreError::UnknownCommand(command.to_string())),
    };
    result?;
    sink(Frame::Done)
}

#[cfg(test)]
pub(super) fn collect(db: &Database, command: &str) -> Result<Vec<Frame>> {
    let mut frames = Vec::new();
    run(db, command, &mut |f| {
        frames.push(f);
        Ok(())
    })?;
    Ok(frames)
}
