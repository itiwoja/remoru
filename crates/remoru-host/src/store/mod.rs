#![allow(dead_code)] // 呼び出し側（#4〜）ができたら外す
//! redb によるホストの保存層。
//!
//! 仕様は docs/design/04_data.md・03_architecture.md「動き方」・05_api.md「再接続と再同期」。
//! - 外部から利用する入口は非同期の [`handle::StoreHandle`]（[`handle::StoreHandle::open`]）のみ。
//!   書き込みを 1 つの専用ブロッキングタスクに集め、読み取りは `spawn_blocking` で並行実行する。
//! - 同期の `Store` はモジュール内部専用とし、単一ストアタスク制約を型・可視性で担保する。

pub mod error;
pub mod handle;
mod keys;
mod maintenance;
pub use maintenance::{Frame, Sink};
pub mod model;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::Path;

use redb::{Database, ReadableDatabase, ReadableTable, Table, TableDefinition};
use remoru_protocol::hist::HistStatus;
use remoru_protocol::repo::RepoStatus;
use remoru_protocol::{HarnessKind, Part};
use serde::Serialize;
use serde::de::DeserializeOwned;

use error::{Result, StoreError};
use model::{
    CFG_DEFAULT_HARNESS, CFG_INSTALL_DONE, CFG_REPOS_ROOT, CURRENT_SCHEMA_VERSION, HostConfig,
    JOURNAL_RETENTION_MS, JournalEntry, JournalRecord, JournalResync, MessagePage, MessageRecord,
    NewMessage, PartEntry, RepoEntry, RepoRecord, SHELL_CHUNK_SIZE, SHELL_MAX_CHUNKS, SessionEntry,
    SessionRecord, ShellChunkEntry, ShellOutputStats, StoredPart, WorktreeEntry, WorktreeRecord,
};

/// 単一の KV テーブル定義。
const KV_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("kv");

type Migration = fn(&mut Table<'_, &[u8], &[u8]>) -> Result<()>;

// docs/design/04_data.md「版の移行」。移行と版の更新は呼び出し元の同一トランザクションで行う。
fn apply_schema_migrations(
    table: &mut Table<'_, &[u8], &[u8]>,
    current: u32,
    migrations: &[(u32, Migration)],
) -> Result<()> {
    let found = table
        .get(keys::KEY_SCHEMA_VERSION)?
        .map(|raw| from_json_bytes::<u32>(raw.value()))
        .transpose()?;
    let Some(found) = found else {
        table.insert(
            keys::KEY_SCHEMA_VERSION,
            to_json_bytes(&current)?.as_slice(),
        )?;
        return Ok(());
    };
    if found > current {
        return Err(StoreError::UnsupportedSchemaVersion {
            found,
            expected: current,
        });
    }
    if current - found > 1 {
        return Err(StoreError::OldSchemaVersion);
    }
    if found < current {
        let migration = migrations
            .iter()
            .find(|(version, _)| *version == found)
            .ok_or(StoreError::OldSchemaVersion)?;
        (migration.1)(table)?;
        table.insert(
            keys::KEY_SCHEMA_VERSION,
            to_json_bytes(&current)?.as_slice(),
        )?;
    }
    Ok(())
}

/// モジュール内部専用の同期 redb ストア。
///
/// 書き込みタスクが複数作られないよう `Clone` を実装せず、外部へも公開しない。
/// 書き込みの直列化は [`handle::StoreHandle`] が担う。
struct Store {
    db: Database,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    /// DB ファイルを開く（無ければ 0600 で作成する）。
    ///
    /// - `meta/schema_version` が無ければ現在の版（1）を書き込む。
    /// - 異なる版なら [`StoreError::UnsupportedSchemaVersion`] を返す。
    /// - 起動時の修復として、`status: running` のメッセージを `interrupted` に直す。
    fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        create_private_file(path)?;
        let db = Database::create(path)?;
        let write_txn = db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            apply_schema_migrations(&mut table, CURRENT_SCHEMA_VERSION, &[])?;
            let _recovered = recover_running_messages_in_table(&mut table)?;
        }
        write_txn.commit()?;
        Ok(Self { db })
    }

    // -------------------------------------------------------------------------
    // meta / 起動時修復
    // -------------------------------------------------------------------------

    /// 現在の `meta/schema_version` を返す。
    fn schema_version(&self) -> Result<u32> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let raw = table
            .get(keys::KEY_SCHEMA_VERSION)?
            .ok_or_else(|| StoreError::NotFound("meta/schema_version".to_string()))?;
        from_json_bytes(raw.value())
    }

    /// `meta/journal_seq` を返す（未記録なら 0）。
    fn current_journal_seq(&self) -> Result<u64> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        read_journal_seq(&table)
    }

    /// `status: running` のまま残っているメッセージ（chat・shell とも）を `interrupted` に直す。
    /// 修復した件数を返す。
    fn recover_running_messages(&self) -> Result<usize> {
        let write_txn = self.db.begin_write()?;
        let count = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            recover_running_messages_in_table(&mut table)?
        };
        write_txn.commit()?;
        Ok(count)
    }

    // -------------------------------------------------------------------------
    // repo/{repo_id}
    // -------------------------------------------------------------------------

    /// リポジトリを保存する（上書き可）。
    fn put_repo(&self, repo_id: &str, record: &RepoRecord) -> Result<()> {
        let key = keys::repo_key(repo_id)?;
        let val = to_json_bytes(record)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            table.insert(key.as_slice(), val.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// 既存リポジトリの `default_harness` のみを 1 トランザクション内で更新する。
    ///
    /// `clone_state` など他フィールドは DB 内の最新値を保持する。
    /// 存在しないリポジトリは [`StoreError::NotFound`] を返す。
    fn update_repo_default_harness(
        &self,
        repo_id: &str,
        default_harness: HarnessKind,
    ) -> Result<RepoRecord> {
        let key = keys::repo_key(repo_id)?;
        let write_txn = self.db.begin_write()?;
        let updated = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut rec: RepoRecord = match table.get(key.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => return Err(StoreError::NotFound(format!("repo/{repo_id}"))),
            };
            rec.default_harness = default_harness;
            let val = to_json_bytes(&rec)?;
            table.insert(key.as_slice(), val.as_slice())?;
            rec
        };
        write_txn.commit()?;
        Ok(updated)
    }

    /// 既存リポジトリの `clone_state` のみを 1 トランザクション内で更新する。
    ///
    /// `default_harness` など他フィールドは DB 内の最新値を保持する。
    /// 存在しないリポジトリは [`StoreError::NotFound`] を返す。
    fn update_repo_clone_state(
        &self,
        repo_id: &str,
        clone_state: RepoStatus,
    ) -> Result<RepoRecord> {
        let key = keys::repo_key(repo_id)?;
        let write_txn = self.db.begin_write()?;
        let updated = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut rec: RepoRecord = match table.get(key.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => return Err(StoreError::NotFound(format!("repo/{repo_id}"))),
            };
            rec.clone_state = clone_state;
            let val = to_json_bytes(&rec)?;
            table.insert(key.as_slice(), val.as_slice())?;
            rec
        };
        write_txn.commit()?;
        Ok(updated)
    }

    /// clone 完了を 1 トランザクションで確定する。
    ///
    /// メインワークツリー `wt/{repo_id}/{branch}` とセッション `sess/{repo_id}/{session_id}` の作成と、
    /// `repo/{repo_id}` の `clone_state = Ready` への更新（`default_harness` 等は保持）を
    /// 同一トランザクションで行う。いずれかに失敗すれば全体がロールバックされる。
    fn complete_repo_clone(
        &self,
        repo_id: &str,
        branch: &str,
        session_id: &str,
        path: impl Into<String>,
        now_ms: u64,
    ) -> Result<(RepoRecord, WorktreeRecord, SessionRecord)> {
        let repo_k = keys::repo_key(repo_id)?;
        let wt_k = keys::wt_key(repo_id, branch)?;
        let sess_k = keys::sess_key(repo_id, session_id)?;
        let msg_prefix = keys::msg_prefix(session_id)?;

        let path = path.into();
        let wt_rec = WorktreeRecord {
            path: path.clone(),
            session_id: session_id.to_string(),
            created_at: now_ms,
        };
        let sess_rec = SessionRecord {
            branch: branch.to_string(),
            worktree_path: path,
            last_seq: 0,
            created_at: now_ms,
            last_activity_at: now_ms,
            harness_sessions: Default::default(),
            rewind_generation: 0,
        };
        let wt_val = to_json_bytes(&wt_rec)?;
        let sess_val = to_json_bytes(&sess_rec)?;

        let write_txn = self.db.begin_write()?;
        let updated_repo = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut repo_rec: RepoRecord = match table.get(repo_k.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => return Err(StoreError::NotFound(format!("repo/{repo_id}"))),
            };

            let existing_wt = table
                .get(wt_k.as_slice())?
                .map(|raw| from_json_bytes::<WorktreeRecord>(raw.value()))
                .transpose()?;
            if let Some(existing) = existing_wt {
                return Err(StoreError::WorktreeAlreadyExists {
                    repo_id: repo_id.to_string(),
                    branch: branch.to_string(),
                    existing_session_id: existing.session_id,
                });
            }

            if table.get(sess_k.as_slice())?.is_some()
                || first_key_in_prefix(&table, &msg_prefix)?.is_some()
            {
                return Err(StoreError::SessionAlreadyExists(session_id.to_string()));
            }

            repo_rec.clone_state = RepoStatus::Ready;
            let repo_val = to_json_bytes(&repo_rec)?;

            table.insert(wt_k.as_slice(), wt_val.as_slice())?;
            table.insert(sess_k.as_slice(), sess_val.as_slice())?;
            table.insert(repo_k.as_slice(), repo_val.as_slice())?;
            repo_rec
        };
        write_txn.commit()?;
        Ok((updated_repo, wt_rec, sess_rec))
    }

    /// リポジトリを 1 件取得する。
    fn get_repo(&self, repo_id: &str) -> Result<Option<RepoRecord>> {
        let key = keys::repo_key(repo_id)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        match table.get(key.as_slice())? {
            Some(v) => Ok(Some(from_json_bytes(v.value())?)),
            None => Ok(None),
        }
    }

    /// すべてのリポジトリを一覧取得する。
    fn list_repos(&self) -> Result<Vec<RepoEntry>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let rows = scan_prefix(&table, keys::PREFIX_REPO)?;
        let mut out = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            let Some((repo_id, record)) = decode_row(&k, &v, keys::parse_repo_key) else {
                continue;
            };
            out.push(RepoEntry { repo_id, record });
        }
        Ok(out)
    }

    /// リポジトリと配下のすべて（`wt`・`sess`・各セッションの `msg`・`part`・`shout`）を
    /// 1 トランザクションで物理削除する。リポジトリが存在していたら `true` を返す。
    fn delete_repo(&self, repo_id: &str) -> Result<bool> {
        let repo_k = keys::repo_key(repo_id)?;
        let wt_p = keys::wt_prefix(repo_id)?;
        let sess_p = keys::sess_prefix(repo_id)?;

        let write_txn = self.db.begin_write()?;
        let existed = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let existed = table.remove(repo_k.as_slice())?.is_some();

            let mut session_ids = BTreeSet::new();

            // wt/{repo_id}/* を集め、参照している session_id も拾う
            let wt_rows = scan_prefix(&table, &wt_p)?;
            for (_, v) in &wt_rows {
                if let Ok(wt) = from_json_bytes::<WorktreeRecord>(v)
                    && !wt.session_id.is_empty()
                {
                    session_ids.insert(wt.session_id);
                }
            }
            for (k, _) in wt_rows {
                table.remove(k.as_slice())?;
            }

            // sess/{repo_id}/* を集めて消す
            let sess_keys = scan_prefix_keys(&table, &sess_p)?;
            for k in &sess_keys {
                let (_, sid) = keys::parse_sess_key(k)?;
                session_ids.insert(sid);
            }
            for k in sess_keys {
                table.remove(k.as_slice())?;
            }

            // 各セッション配下の msg/*・part/*・shout/* を消す
            for sid in session_ids {
                delete_session_children(&mut table, &sid)?;
            }

            existed
        };
        write_txn.commit()?;
        Ok(existed)
    }

    // -------------------------------------------------------------------------
    // wt/{repo_id}/{branch}
    // -------------------------------------------------------------------------

    /// ワークツリーを新規作成する。同じ `(repo_id, branch)` が既にあれば
    /// [`StoreError::WorktreeAlreadyExists`] を返す。
    fn create_worktree(&self, repo_id: &str, branch: &str, record: &WorktreeRecord) -> Result<()> {
        let key = keys::wt_key(repo_id, branch)?;
        let val = to_json_bytes(record)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let existing = table
                .get(key.as_slice())?
                .map(|raw| from_json_bytes::<WorktreeRecord>(raw.value()))
                .transpose()?;
            if let Some(existing) = existing {
                return Err(StoreError::WorktreeAlreadyExists {
                    repo_id: repo_id.to_string(),
                    branch: branch.to_string(),
                    existing_session_id: existing.session_id,
                });
            }
            table.insert(key.as_slice(), val.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// ワークツリーと対応するセッションを 1 トランザクションで新規作成する。
    /// 同じ `(repo_id, branch)` が既にあれば [`StoreError::WorktreeAlreadyExists`] を、
    /// セッション ID が使用中なら [`StoreError::SessionAlreadyExists`] を返す。
    fn create_worktree_with_session(
        &self,
        repo_id: &str,
        branch: &str,
        session_id: &str,
        path: impl Into<String>,
        now_ms: u64,
    ) -> Result<(WorktreeRecord, SessionRecord)> {
        let wt_k = keys::wt_key(repo_id, branch)?;
        let sess_k = keys::sess_key(repo_id, session_id)?;
        let path = path.into();
        let wt_rec = WorktreeRecord {
            path: path.clone(),
            session_id: session_id.to_string(),
            created_at: now_ms,
        };
        let sess_rec = SessionRecord {
            branch: branch.to_string(),
            worktree_path: path,
            last_seq: 0,
            created_at: now_ms,
            last_activity_at: now_ms,
            harness_sessions: Default::default(),
            rewind_generation: 0,
        };
        let wt_val = to_json_bytes(&wt_rec)?;
        let sess_val = to_json_bytes(&sess_rec)?;

        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let existing = table
                .get(wt_k.as_slice())?
                .map(|raw| from_json_bytes::<WorktreeRecord>(raw.value()))
                .transpose()?;
            if let Some(existing) = existing {
                return Err(StoreError::WorktreeAlreadyExists {
                    repo_id: repo_id.to_string(),
                    branch: branch.to_string(),
                    existing_session_id: existing.session_id,
                });
            }
            // 使用中のセッション ID で作ると last_seq が 0 に戻り、履歴を上書きしてしまう
            let msg_prefix = keys::msg_prefix(session_id)?;
            if table.get(sess_k.as_slice())?.is_some()
                || first_key_in_prefix(&table, &msg_prefix)?.is_some()
            {
                return Err(StoreError::SessionAlreadyExists(session_id.to_string()));
            }
            table.insert(wt_k.as_slice(), wt_val.as_slice())?;
            table.insert(sess_k.as_slice(), sess_val.as_slice())?;
        }
        write_txn.commit()?;
        Ok((wt_rec, sess_rec))
    }

    /// ワークツリーを保存する（上書き可）。
    fn put_worktree(&self, repo_id: &str, branch: &str, record: &WorktreeRecord) -> Result<()> {
        let key = keys::wt_key(repo_id, branch)?;
        let val = to_json_bytes(record)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            table.insert(key.as_slice(), val.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// ワークツリーを 1 件取得する。
    fn get_worktree(&self, repo_id: &str, branch: &str) -> Result<Option<WorktreeRecord>> {
        let key = keys::wt_key(repo_id, branch)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        match table.get(key.as_slice())? {
            Some(v) => Ok(Some(from_json_bytes(v.value())?)),
            None => Ok(None),
        }
    }

    /// 指定リポジトリのワークツリーを一覧取得する。
    fn list_worktrees(&self, repo_id: &str) -> Result<Vec<WorktreeEntry>> {
        let prefix = keys::wt_prefix(repo_id)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let rows = scan_prefix(&table, &prefix)?;
        let mut out = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            let Some(((rid, branch), record)) =
                decode_row::<_, WorktreeRecord>(&k, &v, keys::parse_wt_key)
            else {
                continue;
            };
            out.push(WorktreeEntry {
                repo_id: rid,
                branch,
                record,
            });
        }
        Ok(out)
    }

    /// 指定ワークツリーと対応する `sess`・`msg/*`・`part/*`・`shout/*` を
    /// 1 トランザクションで物理削除する。
    ///
    /// 完全一致キー `wt/{repo_id}/{branch}` で削除するため、`feat` と `feat/x` のように
    /// 一方がプレフィックスになるブランチがあっても片方だけ安全に消せる。
    fn delete_worktree(&self, repo_id: &str, branch: &str) -> Result<bool> {
        let wt_k = keys::wt_key(repo_id, branch)?;
        let write_txn = self.db.begin_write()?;
        let existed = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let wt: Option<WorktreeRecord> = table
                .remove(wt_k.as_slice())?
                .map(|raw| from_json_bytes(raw.value()))
                .transpose()?;
            let Some(wt) = wt else {
                return Ok(false);
            };
            if !wt.session_id.is_empty() {
                let sess_k = keys::sess_key(repo_id, &wt.session_id)?;
                table.remove(sess_k.as_slice())?;
                delete_session_children(&mut table, &wt.session_id)?;
            }
            true
        };
        write_txn.commit()?;
        Ok(existed)
    }

    /// `session_id` からワークツリーとセッション、配下の `msg/*`・`part/*`・`shout/*` を
    /// 1 トランザクションで物理削除する（`tree.delete` 向け）。
    fn delete_worktree_by_session(&self, session_id: &str) -> Result<bool> {
        keys::validate_segment("session_id", session_id)?;
        let write_txn = self.db.begin_write()?;
        let existed = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let found = find_session_in_table(&table, session_id)?;
            let Some((sess_k, repo_id, sess)) = found else {
                return Ok(false);
            };
            if !sess.branch.is_empty() {
                let wt_k = keys::wt_key(&repo_id, &sess.branch)?;
                let should_remove_wt = match table.get(wt_k.as_slice())? {
                    Some(raw) => {
                        let wt: WorktreeRecord = from_json_bytes(raw.value())?;
                        wt.session_id == session_id
                    }
                    None => false,
                };
                if should_remove_wt {
                    table.remove(wt_k.as_slice())?;
                }
            }
            table.remove(sess_k.as_slice())?;
            delete_session_children(&mut table, session_id)?;
            true
        };
        write_txn.commit()?;
        Ok(existed)
    }

    // -------------------------------------------------------------------------
    // sess/{repo_id}/{session_id}
    // -------------------------------------------------------------------------

    /// セッションを保存する。
    ///
    /// 既存セッションを更新するときは、採番の巻き戻りを防ぐため DB 内の `last_seq` を保持し、
    /// 呼び出し側の値では上書きしない。新規作成時のみ渡された `last_seq` をそのまま使う。
    fn put_session(&self, repo_id: &str, session_id: &str, record: &SessionRecord) -> Result<()> {
        let key = keys::sess_key(repo_id, session_id)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut to_save = record.clone();
            if let Some(raw) = table.get(key.as_slice())? {
                let existing: SessionRecord = from_json_bytes(raw.value())?;
                to_save.last_seq = existing.last_seq;
                to_save.rewind_generation = existing.rewind_generation;
            }
            let val = to_json_bytes(&to_save)?;
            table.insert(key.as_slice(), val.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// セッションを `(repo_id, session_id)` で直接取得する。
    fn get_session(&self, repo_id: &str, session_id: &str) -> Result<Option<SessionRecord>> {
        let key = keys::sess_key(repo_id, session_id)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        match table.get(key.as_slice())? {
            Some(v) => Ok(Some(from_json_bytes(v.value())?)),
            None => Ok(None),
        }
    }

    /// `session_id` からセッションを検索する（`sess/` をレンジスキャンする）。
    fn find_session(&self, session_id: &str) -> Result<Option<SessionEntry>> {
        keys::validate_segment("session_id", session_id)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        match find_session_in_table(&table, session_id)? {
            Some((_, repo_id, record)) => Ok(Some(SessionEntry {
                repo_id,
                session_id: session_id.to_string(),
                record,
            })),
            None => Ok(None),
        }
    }

    /// 指定リポジトリのセッションを一覧取得する。
    fn list_sessions(&self, repo_id: &str) -> Result<Vec<SessionEntry>> {
        let prefix = keys::sess_prefix(repo_id)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let rows = scan_prefix(&table, &prefix)?;
        let mut out = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            let Some(((rid, sid), record)) =
                decode_row::<_, SessionRecord>(&k, &v, keys::parse_sess_key)
            else {
                continue;
            };
            out.push(SessionEntry {
                repo_id: rid,
                session_id: sid,
                record,
            });
        }
        Ok(out)
    }

    /// すべてのリポジトリのセッションを一覧取得する。
    fn list_all_sessions(&self) -> Result<Vec<SessionEntry>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let rows = scan_prefix(&table, keys::PREFIX_SESS)?;
        let mut out = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            let Some(((rid, sid), record)) =
                decode_row::<_, SessionRecord>(&k, &v, keys::parse_sess_key)
            else {
                continue;
            };
            out.push(SessionEntry {
                repo_id: rid,
                session_id: sid,
                record,
            });
        }
        Ok(out)
    }

    /// セッションの `harness_sessions` に指定ハーネスの会話 ID を設定する。
    fn set_harness_session(
        &self,
        repo_id: &str,
        session_id: &str,
        harness: HarnessKind,
        harness_session_id: impl Into<String>,
    ) -> Result<()> {
        let key = keys::sess_key(repo_id, session_id)?;
        let harness_session_id = harness_session_id.into();
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut sess: SessionRecord = match table.get(key.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => {
                    return Err(StoreError::NotFound(format!("sess/{repo_id}/{session_id}")));
                }
            };
            sess.set_harness_session_id(harness, harness_session_id);
            let bytes = to_json_bytes(&sess)?;
            table.insert(key.as_slice(), bytes.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// セッションの `rewind_generation` が `expected_generation` と一致するときだけ
    /// 指定ハーネスの会話 ID を保存する。
    ///
    /// 巻き戻しによって世代が進んでいた場合は何も書き換えず `Ok(false)` を返す。
    /// これにより、旧実行が後から `SessionId` を受け取っても `harness_sessions` が復活しない。
    fn set_harness_session_if_generation(
        &self,
        repo_id: &str,
        session_id: &str,
        harness: HarnessKind,
        harness_session_id: impl Into<String>,
        expected_generation: u64,
    ) -> Result<bool> {
        let key = keys::sess_key(repo_id, session_id)?;
        let harness_session_id = harness_session_id.into();
        let write_txn = self.db.begin_write()?;
        let updated = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut sess: SessionRecord = match table.get(key.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => {
                    return Err(StoreError::NotFound(format!("sess/{repo_id}/{session_id}")));
                }
            };
            if sess.rewind_generation != expected_generation {
                false
            } else {
                sess.set_harness_session_id(harness, harness_session_id);
                let bytes = to_json_bytes(&sess)?;
                table.insert(key.as_slice(), bytes.as_slice())?;
                true
            }
        };
        if updated {
            write_txn.commit()?;
        }
        Ok(updated)
    }

    // -------------------------------------------------------------------------
    // msg/{session_id}/{seq}
    // -------------------------------------------------------------------------

    /// メッセージを追加する。
    ///
    /// `sess/{repo_id}/{session_id}` の `last_seq` の更新・`last_activity_at` の更新と
    /// `msg/{session_id}/{seq}` の書き込みを 1 トランザクションで行う。
    fn append_message(
        &self,
        repo_id: &str,
        session_id: &str,
        msg: NewMessage,
    ) -> Result<MessageRecord> {
        let sess_k = keys::sess_key(repo_id, session_id)?;
        let write_txn = self.db.begin_write()?;
        let record = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut sess: SessionRecord = match table.get(sess_k.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => {
                    return Err(StoreError::NotFound(format!("sess/{repo_id}/{session_id}")));
                }
            };
            let next_seq = sess
                .last_seq
                .checked_add(1)
                .ok_or(StoreError::SeqOverflow)?;
            sess.last_seq = next_seq;
            sess.last_activity_at = sess.last_activity_at.max(msg.created_at);

            let record = msg.into_record(next_seq);
            let msg_k = keys::msg_key(session_id, next_seq)?;
            let sess_bytes = to_json_bytes(&sess)?;
            let msg_bytes = to_json_bytes(&record)?;

            table.insert(sess_k.as_slice(), sess_bytes.as_slice())?;
            table.insert(msg_k.as_slice(), msg_bytes.as_slice())?;
            record
        };
        write_txn.commit()?;
        Ok(record)
    }

    /// セッションの `from_seq` 以降のメッセージ（`msg`・`part`・`shout`）を物理削除し、
    /// `harness_sessions` を空にして世代番号を進めたうえで新しい user / assistant メッセージを追記する。
    ///
    /// - すべてを 1 トランザクションで行うため、途中で失敗しても履歴が欠損しない。
    /// - `sess.last_seq` は戻さず単調増加のまま進める（消した分は欠番になる）。
    /// - `sess.rewind_generation` を 1 増やし、戻り値に新しい `(user, assistant, rewind_generation)` を返す。
    /// - セッションまたは `msg/{session_id}/{from_seq}` が無ければ [`StoreError::NotFound`] を返す。
    fn rewind_and_append_chat_messages(
        &self,
        repo_id: &str,
        session_id: &str,
        from_seq: u64,
        user_msg: NewMessage,
        assistant_msg: NewMessage,
    ) -> Result<(MessageRecord, MessageRecord, u64)> {
        if from_seq == 0 {
            return Err(StoreError::InvalidKey(
                "from_seq は 1 以上を指定してください".to_string(),
            ));
        }
        let sess_k = keys::sess_key(repo_id, session_id)?;
        let target_msg_k = keys::msg_key(session_id, from_seq)?;
        let msg_p = keys::msg_prefix(session_id)?;
        let part_start = keys::part_msg_prefix(session_id, from_seq)?;
        let part_p = keys::part_session_prefix(session_id)?;
        let shout_start = keys::shout_msg_prefix(session_id, from_seq)?;
        let shout_p = keys::shout_session_prefix(session_id)?;

        let msg_end = keys::prefix_end(&msg_p);
        let part_end = keys::prefix_end(&part_p);
        let shout_end = keys::prefix_end(&shout_p);

        let write_txn = self.db.begin_write()?;
        let outcome = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut sess: SessionRecord = match table.get(sess_k.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => {
                    return Err(StoreError::NotFound(format!("sess/{repo_id}/{session_id}")));
                }
            };
            if table.get(target_msg_k.as_slice())?.is_none() {
                return Err(StoreError::NotFound(format!("msg/{session_id}/{from_seq}")));
            }

            // from_seq 以降の msg / part / shout を物理削除する
            delete_range(&mut table, &target_msg_k, msg_end.as_deref())?;
            delete_range(&mut table, &part_start, part_end.as_deref())?;
            delete_range(&mut table, &shout_start, shout_end.as_deref())?;

            // ハーネス会話 ID は全ハーネス分クリアして世代を進め、last_seq は戻さず単調増加のまま進める
            sess.harness_sessions.clear();
            sess.rewind_generation = sess
                .rewind_generation
                .checked_add(1)
                .ok_or(StoreError::SeqOverflow)?;
            let user_seq = sess
                .last_seq
                .checked_add(1)
                .ok_or(StoreError::SeqOverflow)?;
            let assistant_seq = user_seq.checked_add(1).ok_or(StoreError::SeqOverflow)?;
            sess.last_seq = assistant_seq;
            sess.last_activity_at = sess
                .last_activity_at
                .max(user_msg.created_at)
                .max(assistant_msg.created_at);

            let user_record = user_msg.into_record(user_seq);
            let assistant_record = assistant_msg.into_record(assistant_seq);
            let user_k = keys::msg_key(session_id, user_seq)?;
            let assistant_k = keys::msg_key(session_id, assistant_seq)?;
            let sess_bytes = to_json_bytes(&sess)?;
            let user_bytes = to_json_bytes(&user_record)?;
            let assistant_bytes = to_json_bytes(&assistant_record)?;

            table.insert(sess_k.as_slice(), sess_bytes.as_slice())?;
            table.insert(user_k.as_slice(), user_bytes.as_slice())?;
            table.insert(assistant_k.as_slice(), assistant_bytes.as_slice())?;
            (user_record, assistant_record, sess.rewind_generation)
        };
        write_txn.commit()?;
        Ok(outcome)
    }

    /// 既存メッセージを更新する。
    ///
    /// ストアが管理する `seq`・`output_bytes`・`output_truncated` は DB 内の値のまま保持し、
    /// それ以外のフィールドだけを書き換える。存在しないメッセージは [`StoreError::NotFound`]。
    fn update_message(&self, session_id: &str, record: &MessageRecord) -> Result<()> {
        let key = keys::msg_key(session_id, record.seq)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let existing: MessageRecord = match table.get(key.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => {
                    return Err(StoreError::NotFound(format!(
                        "msg/{session_id}/{}",
                        record.seq
                    )));
                }
            };
            let mut merged = record.clone();
            merged.seq = existing.seq;
            merged.output_bytes = existing.output_bytes;
            merged.output_truncated = existing.output_truncated;
            let val = to_json_bytes(&merged)?;
            table.insert(key.as_slice(), val.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// 既存メッセージの `status`（および指定時は `exit_code`）だけを更新し、更新後のレコードを返す。
    ///
    /// `output_bytes`・`output_truncated` を含む他のフィールドは DB 内の値をそのまま保持する。
    /// 存在しないメッセージは [`StoreError::NotFound`]。
    fn update_message_status(
        &self,
        session_id: &str,
        seq: u64,
        status: HistStatus,
        exit_code: Option<i64>,
    ) -> Result<MessageRecord> {
        let key = keys::msg_key(session_id, seq)?;
        let write_txn = self.db.begin_write()?;
        let updated = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut msg: MessageRecord = match table.get(key.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => {
                    return Err(StoreError::NotFound(format!("msg/{session_id}/{seq}")));
                }
            };
            msg.status = status;
            if let Some(code) = exit_code {
                msg.exit_code = Some(code);
            }
            let val = to_json_bytes(&msg)?;
            table.insert(key.as_slice(), val.as_slice())?;
            msg
        };
        write_txn.commit()?;
        Ok(updated)
    }

    /// メッセージを 1 件取得する。
    fn get_message(&self, session_id: &str, seq: u64) -> Result<Option<MessageRecord>> {
        let key = keys::msg_key(session_id, seq)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        match table.get(key.as_slice())? {
            Some(v) => Ok(Some(from_json_bytes(v.value())?)),
            None => Ok(None),
        }
    }

    /// セッションの最新メッセージを後ろから最大 `limit` 件取得する（`hist.load` 向け）。
    /// 返り値の `messages` は `seq` 昇順。
    fn list_messages_latest(&self, session_id: &str, limit: usize) -> Result<MessagePage> {
        let prefix = keys::msg_prefix(session_id)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;

        let mut collected = Vec::with_capacity(limit.saturating_add(1).min(1024));
        if let Some(end) = keys::prefix_end(&prefix) {
            for item in table
                .range(prefix.as_slice()..end.as_slice())?
                .rev()
                .take(limit.saturating_add(1))
            {
                let (_, v) = item?;
                collected.push(from_json_bytes::<MessageRecord>(v.value())?);
            }
        } else {
            for item in table
                .range(prefix.as_slice()..)?
                .rev()
                .take(limit.saturating_add(1))
            {
                let (_, v) = item?;
                collected.push(from_json_bytes::<MessageRecord>(v.value())?);
            }
        }

        Ok(finalize_rev_message_page(collected, limit))
    }

    /// `before_seq` より古いメッセージを後ろから最大 `limit` 件取得する（`hist.more` 向け）。
    /// 返り値の `messages` は `seq` 昇順。
    fn list_messages_before(
        &self,
        session_id: &str,
        before_seq: u64,
        limit: usize,
    ) -> Result<MessagePage> {
        keys::validate_segment("session_id", session_id)?;
        if before_seq == 0 {
            return Ok(MessagePage {
                messages: Vec::new(),
                oldest_seq: None,
                has_more: false,
            });
        }
        let start = keys::msg_key(session_id, 0)?;
        let end = keys::msg_key(session_id, before_seq)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;

        let mut collected = Vec::with_capacity(limit.saturating_add(1).min(1024));
        for item in table
            .range(start.as_slice()..end.as_slice())?
            .rev()
            .take(limit.saturating_add(1))
        {
            let (_, v) = item?;
            collected.push(from_json_bytes::<MessageRecord>(v.value())?);
        }

        Ok(finalize_rev_message_page(collected, limit))
    }

    // -------------------------------------------------------------------------
    // part/{session_id}/{seq}/{part_no}
    // -------------------------------------------------------------------------

    /// パートを番号指定で保存・上書きする（`tool` の `state` 更新など）。
    ///
    /// 同じ書き込みトランザクション内で親メッセージ `msg/{session_id}/{seq}` の存在を確認し、
    /// 無ければ [`StoreError::NotFound`] を返す。
    fn put_part(&self, session_id: &str, seq: u64, part_no: u64, part: &Part) -> Result<()> {
        let msg_k = keys::msg_key(session_id, seq)?;
        let key = keys::part_key(session_id, seq, part_no)?;
        let stored = StoredPart::from(part);
        let val = to_json_bytes(&stored)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            if table.get(msg_k.as_slice())?.is_none() {
                return Err(StoreError::NotFound(format!("msg/{session_id}/{seq}")));
            }
            table.insert(key.as_slice(), val.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// パートを末尾に追記し、割り当てた `part_no`（0 始まり）を返す。
    ///
    /// 同じ書き込みトランザクション内で親メッセージ `msg/{session_id}/{seq}` の存在を確認し、
    /// 無ければ [`StoreError::NotFound`] を返す。
    fn append_part(&self, session_id: &str, seq: u64, part: &Part) -> Result<u64> {
        let msg_k = keys::msg_key(session_id, seq)?;
        let prefix = keys::part_msg_prefix(session_id, seq)?;
        let stored = StoredPart::from(part);
        let val = to_json_bytes(&stored)?;
        let write_txn = self.db.begin_write()?;
        let part_no = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            if table.get(msg_k.as_slice())?.is_none() {
                return Err(StoreError::NotFound(format!("msg/{session_id}/{seq}")));
            }
            let last_no = last_key_in_prefix(&table, &prefix)?
                .map(|k| keys::parse_part_key(&k).map(|(_, _, no)| no))
                .transpose()?;
            let next_no = match last_no {
                Some(n) => n.checked_add(1).ok_or(StoreError::SeqOverflow)?,
                None => 0,
            };
            let key = keys::part_key(session_id, seq, next_no)?;
            table.insert(key.as_slice(), val.as_slice())?;
            next_no
        };
        write_txn.commit()?;
        Ok(part_no)
    }

    /// パートを 1 件取得する。
    fn get_part(&self, session_id: &str, seq: u64, part_no: u64) -> Result<Option<Part>> {
        let key = keys::part_key(session_id, seq, part_no)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        match table.get(key.as_slice())? {
            Some(v) => {
                let stored: StoredPart = from_json_bytes(v.value())?;
                Ok(Some(stored.into()))
            }
            None => Ok(None),
        }
    }

    /// 指定メッセージのパートを `part_no` 昇順で一覧取得する。
    fn list_parts(&self, session_id: &str, seq: u64) -> Result<Vec<PartEntry>> {
        let prefix = keys::part_msg_prefix(session_id, seq)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let rows = scan_prefix(&table, &prefix)?;
        let mut out = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            let (_, _, part_no) = keys::parse_part_key(&k)?;
            let stored: StoredPart = from_json_bytes(&v)?;
            out.push(PartEntry {
                part_no,
                part: stored.into(),
            });
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // shout/{session_id}/{seq}/{chunk_no}
    // -------------------------------------------------------------------------

    /// シェル出力を追記する。
    ///
    /// - 1 チャンク最大 64 KiB に詰めて保存し、160 チャンク（10 MiB）を超えたら古いチャンクから削除する。
    /// - 同じトランザクションで親メッセージ `msg/{session_id}/{seq}` の存在を確認し、
    ///   `output_bytes`（累計出力バイト数）と `output_truncated` を更新する。
    fn append_shell_output(
        &self,
        session_id: &str,
        seq: u64,
        data: &[u8],
    ) -> Result<ShellOutputStats> {
        let msg_k = keys::msg_key(session_id, seq)?;
        let prefix = keys::shout_msg_prefix(session_id, seq)?;

        let write_txn = self.db.begin_write()?;
        let stats = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut msg: MessageRecord = match table.get(msg_k.as_slice())? {
                Some(raw) => from_json_bytes(raw.value())?,
                None => {
                    return Err(StoreError::NotFound(format!("msg/{session_id}/{seq}")));
                }
            };

            let mut existing = scan_shout_meta(&table, &prefix)?;
            let mut offset = 0usize;

            if !data.is_empty() {
                // 末尾チャンクに空きがあれば 64 KiB まで追記して詰める
                if let Some((last_no, last_len)) = existing.last_mut()
                    && *last_len < SHELL_CHUNK_SIZE
                {
                    let space = SHELL_CHUNK_SIZE - *last_len;
                    let take = space.min(data.len());
                    let last_k = keys::shout_key(session_id, seq, *last_no)?;
                    let mut buf = match table.get(last_k.as_slice())? {
                        Some(raw) => {
                            let mut v = Vec::with_capacity(raw.value().len() + take);
                            v.extend_from_slice(raw.value());
                            v
                        }
                        None => Vec::with_capacity(take),
                    };
                    buf.extend_from_slice(&data[..take]);
                    table.insert(last_k.as_slice(), buf.as_slice())?;
                    *last_len = buf.len();
                    offset = take;
                }

                // 残りを 64 KiB ごとの新規チャンクとして追記する
                if offset < data.len() {
                    let mut next_no = match existing.last() {
                        Some((last_no, _)) => {
                            last_no.checked_add(1).ok_or(StoreError::SeqOverflow)?
                        }
                        None => 0,
                    };
                    let mut chunks = data[offset..].chunks(SHELL_CHUNK_SIZE).peekable();
                    while let Some(slice) = chunks.next() {
                        let k = keys::shout_key(session_id, seq, next_no)?;
                        table.insert(k.as_slice(), slice)?;
                        existing.push((next_no, slice.len()));
                        if chunks.peek().is_some() {
                            next_no = next_no.checked_add(1).ok_or(StoreError::SeqOverflow)?;
                        }
                    }
                }
            }

            // 160 チャンク（10 MiB）を超えた分を古いチャンクから削除する
            let evicted = existing.len().saturating_sub(SHELL_MAX_CHUNKS);
            if evicted > 0 {
                for &(chunk_no, _) in &existing[..evicted] {
                    let k = keys::shout_key(session_id, seq, chunk_no)?;
                    table.remove(k.as_slice())?;
                }
                existing.drain(..evicted);
            }

            let retained_bytes: u64 = existing.iter().map(|(_, len)| *len as u64).sum();
            let total_bytes = msg
                .output_bytes
                .unwrap_or(0)
                .saturating_add(data.len() as u64);
            let truncated = msg.output_truncated.unwrap_or(false) || evicted > 0;

            msg.output_bytes = Some(total_bytes);
            msg.output_truncated = Some(truncated);
            let msg_bytes = to_json_bytes(&msg)?;
            table.insert(msg_k.as_slice(), msg_bytes.as_slice())?;

            ShellOutputStats {
                total_bytes,
                retained_bytes,
                chunk_count: existing.len(),
                evicted_chunks: evicted,
                truncated,
            }
        };
        write_txn.commit()?;
        Ok(stats)
    }

    /// 指定メッセージのシェル出力チャンクを `chunk_no` 昇順で取得する。
    fn list_shell_chunks(&self, session_id: &str, seq: u64) -> Result<Vec<ShellChunkEntry>> {
        let prefix = keys::shout_msg_prefix(session_id, seq)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let rows = scan_prefix(&table, &prefix)?;
        let mut out = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            let (_, _, chunk_no) = keys::parse_shout_key(&k)?;
            out.push(ShellChunkEntry { chunk_no, data: v });
        }
        Ok(out)
    }

    /// 指定メッセージの残っているシェル出力をすべて連結して返す。
    fn read_shell_output(&self, session_id: &str, seq: u64) -> Result<Vec<u8>> {
        let chunks = self.list_shell_chunks(session_id, seq)?;
        let total: usize = chunks.iter().map(|c| c.data.len()).sum();
        let mut buf = Vec::with_capacity(total);
        for chunk in chunks {
            buf.extend_from_slice(&chunk.data);
        }
        Ok(buf)
    }

    /// 保存済みのシェル出力から指定したバイト範囲だけを読み、続きの有無を返す。
    /// `offset` の起点は、上限によって古いチャンクを削除した後の先頭。
    fn read_shell_output_page(
        &self,
        session_id: &str,
        seq: u64,
        mut offset: usize,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, bool)> {
        let prefix = keys::shout_msg_prefix(session_id, seq)?;
        // shout の prefix は常に ASCII の '/' で終わる。
        let end = keys::prefix_end(&prefix).expect("shout prefix ending in '/' has an end");
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let mut page = Vec::new();
        for row in table.range(prefix.as_slice()..end.as_slice())? {
            let (_, raw) = row?;
            let chunk = raw.value();
            if offset >= chunk.len() {
                offset -= chunk.len();
                continue;
            }
            let remaining = max_bytes - page.len();
            let available = &chunk[offset..];
            let take = remaining.min(available.len());
            page.extend_from_slice(&available[..take]);
            if take < available.len() {
                return Ok((page, true));
            }
            offset = 0;
        }
        Ok((page, false))
    }

    // -------------------------------------------------------------------------
    // journal/{seq} + meta/journal_seq
    // -------------------------------------------------------------------------

    /// ジャーナルにイベントを追記する。
    ///
    /// `meta/journal_seq` の更新と `journal/{seq}` の追加を 1 トランザクションで行う。
    fn append_journal(
        &self,
        event_type: impl Into<String>,
        data: serde_json::Value,
        now_ms: u64,
    ) -> Result<JournalEntry> {
        let record = JournalRecord {
            event_type: event_type.into(),
            data,
            created_at: now_ms,
        };
        let rec_bytes = to_json_bytes(&record)?;

        let write_txn = self.db.begin_write()?;
        let seq = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let current = read_journal_seq(&table)?;
            let next_seq = current.checked_add(1).ok_or(StoreError::SeqOverflow)?;
            let seq_bytes = to_json_bytes(&next_seq)?;
            let key = keys::journal_key(next_seq);

            table.insert(keys::KEY_JOURNAL_SEQ, seq_bytes.as_slice())?;
            table.insert(key.as_slice(), rec_bytes.as_slice())?;
            next_seq
        };
        write_txn.commit()?;
        Ok(JournalEntry { seq, record })
    }

    /// 現在残っているジャーナルを `seq` 昇順で一覧取得する。
    fn list_journal(&self) -> Result<Vec<JournalEntry>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let rows = scan_prefix(&table, keys::PREFIX_JOURNAL)?;
        let mut out = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            let seq = keys::parse_journal_key(&k)?;
            let record: JournalRecord = from_json_bytes(&v)?;
            out.push(JournalEntry { seq, record });
        }
        Ok(out)
    }

    /// `conn.resync` 用に `last_seq` より後のイベントを取得する。
    ///
    /// - `last_seq == current_seq` なら最新なので空の [`JournalResync::Events`] を返す。
    /// - `last_seq > current_seq`、または `last_seq + 1` から `current_seq` の間に
    ///   1 件でも欠番がある場合は [`JournalResync::SeqTooOld`] を返す。
    fn resync_journal(&self, last_seq: u64) -> Result<JournalResync> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let current_seq = read_journal_seq(&table)?;

        if last_seq == current_seq {
            return Ok(JournalResync::Events(Vec::new()));
        }

        let oldest_available_seq = first_key_in_prefix(&table, keys::PREFIX_JOURNAL)?
            .map(|k| keys::parse_journal_key(&k))
            .transpose()?;

        if last_seq > current_seq {
            return Ok(JournalResync::SeqTooOld {
                current_seq,
                oldest_available_seq,
            });
        }

        let Some(needed_seq) = last_seq.checked_add(1) else {
            return Ok(JournalResync::Events(Vec::new()));
        };

        let Some(oldest) = oldest_available_seq else {
            return Ok(JournalResync::SeqTooOld {
                current_seq,
                oldest_available_seq: None,
            });
        };

        if oldest > needed_seq {
            return Ok(JournalResync::SeqTooOld {
                current_seq,
                oldest_available_seq: Some(oldest),
            });
        }

        let start = keys::journal_key(needed_seq);
        let end = keys::prefix_end(keys::PREFIX_JOURNAL);
        let iter = if let Some(ref end) = end {
            table.range(start.as_slice()..end.as_slice())?
        } else {
            table.range(start.as_slice()..)?
        };

        let mut expected_seq = needed_seq;
        let mut events = Vec::new();
        for item in iter {
            let (k, v) = item?;
            let seq = keys::parse_journal_key(k.value())?;
            if seq != expected_seq {
                return Ok(JournalResync::SeqTooOld {
                    current_seq,
                    oldest_available_seq: Some(oldest),
                });
            }
            let record: JournalRecord = from_json_bytes(v.value())?;
            events.push(JournalEntry { seq, record });
            if seq == current_seq {
                break;
            }
            expected_seq = seq + 1;
        }

        if events.last().map(|e| e.seq) != Some(current_seq) {
            return Ok(JournalResync::SeqTooOld {
                current_seq,
                oldest_available_seq: Some(oldest),
            });
        }

        Ok(JournalResync::Events(events))
    }

    /// 作成から 7 日を過ぎたジャーナルを削除する。
    ///
    /// 途中に欠番を作らないため、古い `seq` から順に確認し、
    /// 期限内の最初のエントリに達した時点で停止して先頭から連続した範囲だけを削除する。
    /// `meta/journal_seq` は変更しないため、掃除で空になっても連番は戻らない。
    /// 削除した件数を返す。
    fn prune_journal(&self, now_ms: u64) -> Result<usize> {
        let write_txn = self.db.begin_write()?;
        let deleted = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            let mut expired_keys = Vec::new();
            {
                let end = keys::prefix_end(keys::PREFIX_JOURNAL);
                let iter = if let Some(ref end) = end {
                    table.range(keys::PREFIX_JOURNAL..end.as_slice())?
                } else {
                    table.range(keys::PREFIX_JOURNAL..)?
                };
                for item in iter {
                    let (k, v) = item?;
                    let rec: JournalRecord = from_json_bytes(v.value())?;
                    if now_ms.saturating_sub(rec.created_at) > JOURNAL_RETENTION_MS {
                        expired_keys.push(k.value().to_vec());
                    } else {
                        break;
                    }
                }
            }
            let count = expired_keys.len();
            for k in expired_keys {
                table.remove(k.as_slice())?;
            }
            count
        };
        write_txn.commit()?;
        Ok(deleted)
    }

    // -------------------------------------------------------------------------
    // cfg/{name}
    // -------------------------------------------------------------------------

    /// 任意の設定キーを JSON 値として取得する。
    fn get_config_value(&self, name: &str) -> Result<Option<serde_json::Value>> {
        let key = keys::cfg_key(name)?;
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        match table.get(key.as_slice())? {
            Some(v) => Ok(Some(from_json_bytes(v.value())?)),
            None => Ok(None),
        }
    }

    /// 任意の設定キーに JSON 値を保存する。
    fn put_config_value(&self, name: &str, value: &serde_json::Value) -> Result<()> {
        let key = keys::cfg_key(name)?;
        let bytes = to_json_bytes(value)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            table.insert(key.as_slice(), bytes.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// 指定の設定キーを削除する。存在していたら `true` を返す。
    fn delete_config_value(&self, name: &str) -> Result<bool> {
        let key = keys::cfg_key(name)?;
        let write_txn = self.db.begin_write()?;
        let existed = {
            let mut table = write_txn.open_table(KV_TABLE)?;
            table.remove(key.as_slice())?.is_some()
        };
        write_txn.commit()?;
        Ok(existed)
    }

    /// `cfg/*` から既知のホスト設定を読み込む。知らないキーは読み飛ばす。
    fn load_host_config(&self) -> Result<HostConfig> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(KV_TABLE)?;
        let rows = scan_prefix(&table, keys::PREFIX_CFG)?;
        let mut cfg = HostConfig::default();
        for (k, v) in rows {
            let name = keys::parse_cfg_key(&k)?;
            match name.as_str() {
                CFG_REPOS_ROOT => {
                    cfg.repos_root = from_json_bytes(&v)?;
                }
                CFG_DEFAULT_HARNESS => {
                    cfg.default_harness = from_json_bytes(&v)?;
                }
                CFG_INSTALL_DONE => {
                    cfg.install_done = from_json_bytes(&v)?;
                }
                _ => {
                    // 04_data.md: 知らないキーは読み飛ばす
                }
            }
        }
        Ok(cfg)
    }

    /// ホスト設定の既知キーを 1 トランザクションで保存する。
    fn save_host_config(&self, config: &HostConfig) -> Result<()> {
        let k_repos_root = keys::cfg_key(CFG_REPOS_ROOT)?;
        let k_default_harness = keys::cfg_key(CFG_DEFAULT_HARNESS)?;
        let k_install_done = keys::cfg_key(CFG_INSTALL_DONE)?;

        let v_default_harness = to_json_bytes(&config.default_harness)?;
        let v_install_done = to_json_bytes(&config.install_done)?;

        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(KV_TABLE)?;
            match &config.repos_root {
                Some(root) => {
                    let v = to_json_bytes(root)?;
                    table.insert(k_repos_root.as_slice(), v.as_slice())?;
                }
                None => {
                    table.remove(k_repos_root.as_slice())?;
                }
            }
            table.insert(k_default_harness.as_slice(), v_default_harness.as_slice())?;
            table.insert(k_install_done.as_slice(), v_install_done.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }
}

// =============================================================================
// 内部ヘルパー
// =============================================================================

fn to_json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(value)?)
}

fn from_json_bytes<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    Ok(serde_json::from_slice(bytes)?)
}

/// 一覧取得用に 1 行のキーと値を読む。壊れた行は warn を出して `None` を返し、
/// 1 件の破損で一覧全体が失敗しないようにする。
fn decode_row<K, T: DeserializeOwned>(
    key: &[u8],
    value: &[u8],
    parse_key: impl FnOnce(&[u8]) -> Result<K>,
) -> Option<(K, T)> {
    let parsed_key = match parse_key(key) {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!(key = %String::from_utf8_lossy(key), error = %e, "壊れたキーを読み飛ばします");
            return None;
        }
    };
    match from_json_bytes(value) {
        Ok(v) => Some((parsed_key, v)),
        Err(e) => {
            tracing::warn!(key = %String::from_utf8_lossy(key), error = %e, "読めないレコードを読み飛ばします");
            None
        }
    }
}

fn read_journal_seq(table: &impl ReadableTable<&'static [u8], &'static [u8]>) -> Result<u64> {
    match table.get(keys::KEY_JOURNAL_SEQ)? {
        Some(raw) => from_json_bytes(raw.value()),
        None => Ok(0),
    }
}

fn scan_prefix(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut out = Vec::new();
    if let Some(end) = keys::prefix_end(prefix) {
        for item in table.range(prefix..end.as_slice())? {
            let (k, v) = item?;
            out.push((k.value().to_vec(), v.value().to_vec()));
        }
    } else {
        for item in table.range(prefix..)? {
            let (k, v) = item?;
            out.push((k.value().to_vec(), v.value().to_vec()));
        }
    }
    Ok(out)
}

fn scan_prefix_keys(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
) -> Result<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    if let Some(end) = keys::prefix_end(prefix) {
        for item in table.range(prefix..end.as_slice())? {
            let (k, _) = item?;
            out.push(k.value().to_vec());
        }
    } else {
        for item in table.range(prefix..)? {
            let (k, _) = item?;
            out.push(k.value().to_vec());
        }
    }
    Ok(out)
}

fn first_key_in_prefix(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
) -> Result<Option<Vec<u8>>> {
    let mut iter = if let Some(end) = keys::prefix_end(prefix) {
        table.range(prefix..end.as_slice())?
    } else {
        table.range(prefix..)?
    };
    match iter.next() {
        Some(item) => {
            let (k, _) = item?;
            Ok(Some(k.value().to_vec()))
        }
        None => Ok(None),
    }
}

fn last_key_in_prefix(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
) -> Result<Option<Vec<u8>>> {
    let mut iter = if let Some(end) = keys::prefix_end(prefix) {
        table.range(prefix..end.as_slice())?
    } else {
        table.range(prefix..)?
    };
    match iter.next_back() {
        Some(item) => {
            let (k, _) = item?;
            Ok(Some(k.value().to_vec()))
        }
        None => Ok(None),
    }
}

fn delete_prefix(table: &mut Table<'_, &[u8], &[u8]>, prefix: &[u8]) -> Result<()> {
    let ks = scan_prefix_keys(table, prefix)?;
    for k in ks {
        table.remove(k.as_slice())?;
    }
    Ok(())
}

fn delete_range(
    table: &mut Table<'_, &[u8], &[u8]>,
    start: &[u8],
    end: Option<&[u8]>,
) -> Result<()> {
    let mut ks = Vec::new();
    if let Some(end) = end {
        for item in table.range(start..end)? {
            let (k, _) = item?;
            ks.push(k.value().to_vec());
        }
    } else {
        for item in table.range(start..)? {
            let (k, _) = item?;
            ks.push(k.value().to_vec());
        }
    }
    for k in ks {
        table.remove(k.as_slice())?;
    }
    Ok(())
}

fn delete_session_children(table: &mut Table<'_, &[u8], &[u8]>, session_id: &str) -> Result<()> {
    let msg_p = keys::msg_prefix(session_id)?;
    let part_p = keys::part_session_prefix(session_id)?;
    let shout_p = keys::shout_session_prefix(session_id)?;
    delete_prefix(table, &msg_p)?;
    delete_prefix(table, &part_p)?;
    delete_prefix(table, &shout_p)?;
    Ok(())
}

fn find_session_in_table(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    session_id: &str,
) -> Result<Option<(Vec<u8>, String, SessionRecord)>> {
    let suffix_len = session_id.len();
    let end = keys::prefix_end(keys::PREFIX_SESS);
    let iter = if let Some(ref end) = end {
        table.range(keys::PREFIX_SESS..end.as_slice())?
    } else {
        table.range(keys::PREFIX_SESS..)?
    };
    for item in iter {
        let (k, v) = item?;
        let key_bytes = k.value();
        // sess/{repo_id}/{session_id} の末尾一致を先に確かめて不要なパースを避ける
        if key_bytes.len() > keys::PREFIX_SESS.len() + 1 + suffix_len
            && key_bytes.ends_with(session_id.as_bytes())
            && key_bytes[key_bytes.len() - suffix_len - 1] == b'/'
        {
            let (repo_id, sid) = keys::parse_sess_key(key_bytes)?;
            if sid == session_id {
                let rec: SessionRecord = from_json_bytes(v.value())?;
                return Ok(Some((key_bytes.to_vec(), repo_id, rec)));
            }
        }
    }
    Ok(None)
}

fn recover_running_messages_in_table(table: &mut Table<'_, &[u8], &[u8]>) -> Result<usize> {
    // msg/ 全体をコピーせず、イテレータで running の行だけ集める。
    // 読めないレコードは warn を出して飛ばし、起動を止めない。
    let mut updates = Vec::new();
    {
        let end = keys::prefix_end(keys::PREFIX_MSG);
        let iter = if let Some(ref end) = end {
            table.range(keys::PREFIX_MSG..end.as_slice())?
        } else {
            table.range(keys::PREFIX_MSG..)?
        };
        for item in iter {
            let (k, v) = item?;
            let mut msg: MessageRecord = match from_json_bytes(v.value()) {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!(
                        key = %String::from_utf8_lossy(k.value()),
                        error = %e,
                        "起動時修復で読めないメッセージを読み飛ばします"
                    );
                    continue;
                }
            };
            if msg.status == HistStatus::Running {
                msg.status = HistStatus::Interrupted;
                updates.push((k.value().to_vec(), to_json_bytes(&msg)?));
            }
        }
    }
    let count = updates.len();
    for (k, v) in updates {
        table.insert(k.as_slice(), v.as_slice())?;
    }
    Ok(count)
}

fn scan_shout_meta(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
) -> Result<Vec<(u64, usize)>> {
    let mut out = Vec::new();
    if let Some(end) = keys::prefix_end(prefix) {
        for item in table.range(prefix..end.as_slice())? {
            let (k, v) = item?;
            let (_, _, chunk_no) = keys::parse_shout_key(k.value())?;
            out.push((chunk_no, v.value().len()));
        }
    } else {
        for item in table.range(prefix..)? {
            let (k, v) = item?;
            let (_, _, chunk_no) = keys::parse_shout_key(k.value())?;
            out.push((chunk_no, v.value().len()));
        }
    }
    Ok(out)
}

fn finalize_rev_message_page(mut rev_messages: Vec<MessageRecord>, limit: usize) -> MessagePage {
    let has_more = rev_messages.len() > limit;
    if has_more {
        rev_messages.truncate(limit);
    }
    rev_messages.reverse();
    let oldest_seq = rev_messages.first().map(|m| m.seq);
    MessagePage {
        messages: rev_messages,
        oldest_seq,
        has_more,
    }
}

/// ホストが動いていないとき、DB を直接開いてフレームを逐次 `sink` に流す。
pub fn maintenance_direct(path: &Path, command: &str, sink: Sink) -> Result<()> {
    let db = Database::open(path)?;
    maintenance::run(&db, command, sink)
}

/// DB ファイルが無ければ 0600 の空ファイルとして先に作る（docs/design/03_architecture.md「配置 > ホスト」）。
/// redb は空のファイルを新しい DB として初期化する。既にあるファイルの権限は変えない。
fn create_private_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(StoreError::CreateFile(err)),
    }
}
