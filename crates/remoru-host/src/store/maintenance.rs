//! docs/design/03_architecture.md「CLI」の保守用読み取り。
use super::{KV_TABLE, error::Result, keys};
use base64::{Engine, engine::general_purpose::STANDARD};
use redb::{Database, ReadableDatabase, ReadableTable};
use serde_json::json;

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

pub(super) fn dump(db: &Database) -> Result<String> {
    let txn = db.begin_read()?;
    let table = txn.open_table(KV_TABLE)?;
    let mut output = String::new();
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
        output.push_str(&serde_json::to_string(&record)?);
        output.push('\n');
    }
    Ok(output)
}

// docs/design/04_data.md「キー」「メッセージ」の参照と出力を検査する。
pub(super) fn verify(db: &Database) -> Result<Vec<String>> {
    use std::collections::{BTreeMap, BTreeSet};
    let txn = db.begin_read()?;
    let table = txn.open_table(KV_TABLE)?;
    let mut rows = Vec::new();
    let mut problems = Vec::new();
    let mut repos = BTreeSet::new();
    let mut sessions = BTreeMap::new();
    let mut messages = BTreeMap::new();
    let mut chunks: BTreeMap<(String, u64), Vec<(u64, usize)>> = BTreeMap::new();
    let mut schema = false;
    for row in table.iter()? {
        let (k, v) = row?;
        let (k, v) = (k.value().to_vec(), v.value().to_vec());
        if k == keys::KEY_SCHEMA_VERSION {
            schema = serde_json::from_slice::<u32>(&v).is_ok();
        }
        if k != keys::KEY_SCHEMA_VERSION
            && !k.starts_with(keys::PREFIX_SHOUT)
            && serde_json::from_slice::<serde_json::Value>(&v).is_err()
        {
            problems.push(format!("{}: JSON が不正です", readable_key(&k)));
        }
        if let Ok(id) = keys::parse_repo_key(&k) {
            repos.insert(id);
        }
        if let Ok((repo, sid)) = keys::parse_sess_key(&k)
            && let Ok(s) = serde_json::from_slice::<super::model::SessionRecord>(&v)
        {
            sessions.insert(sid, (repo, s));
        }
        if let Ok((sid, seq)) = keys::parse_msg_key(&k)
            && let Ok(m) = serde_json::from_slice::<super::model::MessageRecord>(&v)
        {
            messages.insert((sid, seq), m);
        }
        if let Ok((sid, seq, no)) = keys::parse_shout_key(&k) {
            chunks.entry((sid, seq)).or_default().push((no, v.len()));
        }
        rows.push((k, v));
    }
    if !schema {
        problems.push("meta/schema_version が無いか不正です".into());
    }
    for (k, v) in &rows {
        let name = readable_key(k);
        if let Ok((repo, _)) = keys::parse_wt_key(k) {
            if !repos.contains(&repo) {
                let missing_session = serde_json::from_slice::<super::model::WorktreeRecord>(v)
                    .is_ok_and(|wt| {
                        !sessions
                            .get(&wt.session_id)
                            .is_some_and(|(r, _)| r == &repo)
                    });
                problems.push(format!(
                    "{name}: repo がありません{}",
                    if missing_session {
                        "、sess がありません"
                    } else {
                        ""
                    }
                ));
            }
            if repos.contains(&repo)
                && let Ok(wt) = serde_json::from_slice::<super::model::WorktreeRecord>(v)
                && !sessions
                    .get(&wt.session_id)
                    .is_some_and(|(r, _)| r == &repo)
            {
                problems.push(format!("{name}: sess がありません"));
            }
        }
        if let Ok((repo, _)) = keys::parse_sess_key(k)
            && !repos.contains(&repo)
        {
            problems.push(format!("{name}: repo がありません"));
        }
        let child = keys::parse_msg_key(k)
            .map(|(s, n)| (s, n, false))
            .or_else(|_| keys::parse_part_key(k).map(|(s, n, _)| (s, n, true)))
            .or_else(|_| keys::parse_shout_key(k).map(|(s, n, _)| (s, n, true)));
        if let Ok((sid, seq, needs_msg)) = child {
            match sessions.get(&sid) {
                None => {
                    let missing_msg = needs_msg && !messages.contains_key(&(sid.clone(), seq));
                    problems.push(format!(
                        "{name}: sess がありません{}",
                        if missing_msg {
                            "、msg がありません"
                        } else {
                            ""
                        }
                    ));
                }
                Some((_, sess)) if !needs_msg && seq > sess.last_seq => {
                    problems.push(format!("{name}: last_seq を超えています"))
                }
                _ => {}
            }
            if needs_msg && sessions.contains_key(&sid) && !messages.contains_key(&(sid, seq)) {
                problems.push(format!("{name}: msg がありません"));
            }
        }
    }
    for ((sid, seq), msg) in &messages {
        if let Some(total) = msg.output_bytes {
            let cs = chunks
                .get(&(sid.clone(), *seq))
                .cloned()
                .unwrap_or_default();
            let size: u64 = cs.iter().map(|(_, len)| *len as u64).sum();
            let truncated = msg.output_truncated.unwrap_or(false);
            let bad = cs.len() > super::model::SHELL_MAX_CHUNKS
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
                problems.push(format!("shout/{sid}/{seq}: 出力チャンクが不整合です"));
            }
        }
    }
    Ok(problems)
}

pub(super) fn export(db: &Database) -> Result<Vec<(String, String)>> {
    let txn = db.begin_read()?;
    let table = txn.open_table(KV_TABLE)?;
    let mut rows = Vec::new();
    for row in table.iter()? {
        let (k, v) = row?;
        rows.push((k.value().to_vec(), v.value().to_vec()));
    }
    let mut files = Vec::new();
    let mut used = std::collections::BTreeSet::new();
    for (k, v) in &rows {
        let Ok((rid, sid)) = keys::parse_sess_key(k) else {
            continue;
        };
        let Ok(sess) = serde_json::from_slice::<super::model::SessionRecord>(v) else {
            continue;
        };
        let repo = rows
            .iter()
            .find_map(|(k, v)| {
                (keys::parse_repo_key(k).ok().as_deref() == Some(&rid))
                    .then(|| serde_json::from_slice::<super::model::RepoRecord>(v).ok())
                    .flatten()
            })
            .unwrap_or_default();
        let safe = |s: &str| -> String {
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
                x
            }
        };
        let base = format!("{}/{}", safe(&repo.name), safe(&sess.branch));
        let mut path = format!("{base}.md");
        let mut i = 1;
        while !used.insert(path.clone()) {
            path = format!("{base}-{i}.md");
            i += 1;
        }
        let mut text = format!(
            "# {} / {}\n\n作成日時: {} (UTC epoch ms)\n",
            repo.name, sess.branch, sess.created_at
        );
        for (mk, mv) in &rows {
            let Ok((msid, seq)) = keys::parse_msg_key(mk) else {
                continue;
            };
            if msid != sid {
                continue;
            }
            let Ok(msg) = serde_json::from_slice::<super::model::MessageRecord>(mv) else {
                continue;
            };
            text.push_str(&format!(
                "\n## {:?} / {:?} / {:?} / {:?}\n\n{}\n",
                msg.role, msg.harness, msg.model, msg.status, msg.content
            ));
            for (pk, pv) in &rows {
                if keys::parse_part_key(pk).is_ok_and(|(s, n, _)| s == sid && n == seq)
                    && let Ok(part) = serde_json::from_slice::<super::model::StoredPart>(pv)
                {
                    match part {
                        super::model::StoredPart::Text { text: body } => {
                            text.push_str(&format!("\n{body}\n"))
                        }
                        super::model::StoredPart::Tool { name, summary, .. } => {
                            text.push_str(&format!("\n{name}: {summary}\n"))
                        }
                        super::model::StoredPart::FileEdit {
                            path,
                            added,
                            removed,
                        } => text.push_str(&format!("\n{path} +{added} -{removed}\n")),
                    }
                }
                if keys::parse_shout_key(pk).is_ok_and(|(s, n, _)| s == sid && n == seq) {
                    text.push_str(&String::from_utf8_lossy(pv));
                }
            }
            if msg.output_truncated == Some(true) {
                text.push_str("\n古い出力は消えています\n");
            }
        }
        files.push((path, text));
    }
    Ok(files)
}

pub(super) fn handle(db: &Database, command: &str) -> Result<serde_json::Value> {
    match command {
        "dump" => Ok(json!({"dump": dump(db)?})),
        "verify" => Ok(json!({"problems": verify(db)?})),
        "export" => Ok(json!({"files": export(db)?})),
        _ => Ok(json!({"error": "不明なコマンドです"})),
    }
}
