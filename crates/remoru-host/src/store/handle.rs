//! 非同期のストアハンドル（`StoreHandle`）。
//!
//! - 書き込みは `tokio::sync::mpsc` で 1 つの専用ブロッキングタスクに集め、`oneshot` で結果を返す。
//! - 読み取りは redb の読み取りトランザクションを使い、`spawn_blocking` で並行実行する。
//! - いずれの処理も tokio の非同期ワーカーを塞がない。

use std::path::PathBuf;
use std::sync::Arc;

use remoru_protocol::hist::HistStatus;
use remoru_protocol::repo::RepoStatus;
use remoru_protocol::{HarnessKind, Part};
use tokio::sync::{mpsc, oneshot};

use super::error::{Result, StoreError};
use super::model::{
    HostConfig, JournalEntry, JournalResync, MessagePage, MessageRecord, NewMessage, PartEntry,
    RepoEntry, RepoRecord, SessionEntry, SessionRecord, ShellChunkEntry, ShellOutputStats,
    WorktreeEntry, WorktreeRecord,
};
use super::{Frame, Store};

/// panic の payload から人が読める文字列を取り出す。
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "（不明な panic）".to_string()
    }
}

/// 書き込みキューのバッファサイズ。
const WRITE_CHANNEL_CAPACITY: usize = 256;

type WriteJob = Box<dyn FnOnce(&Store) + Send + 'static>;

/// 非同期コンテキストから利用するストアハンドル。
///
/// 安価に `Clone` でき、複数のタスクから共有できる。
/// すべてのクローンがドロップされると書き込みタスクは自動で終了する。
#[derive(Clone)]
pub struct StoreHandle {
    store: Arc<Store>,
    write_tx: mpsc::Sender<WriteJob>,
}

impl std::fmt::Debug for StoreHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreHandle").finish_non_exhaustive()
    }
}

impl StoreHandle {
    /// DB ファイルを非同期（`spawn_blocking`）で開き、単一の書き込みタスクを起動する。
    ///
    /// tokio ランタイム内から呼び出すこと。
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let store = tokio::task::spawn_blocking(move || Store::open(path))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))??;
        Ok(Self::from_store(store))
    }

    /// 開いた [`Store`] の所有権を受け取り、単一の書き込みタスクを `spawn_blocking` で起動する。
    ///
    /// 書き込みタスクが複数作られるのを防ぐため、`store` モジュール外へは公開しない。
    pub(super) fn from_store(store: Store) -> Self {
        let store = Arc::new(store);
        let (write_tx, mut write_rx) = mpsc::channel::<WriteJob>(WRITE_CHANNEL_CAPACITY);
        let writer_store = Arc::clone(&store);
        tokio::task::spawn_blocking(move || {
            while let Some(job) = write_rx.blocking_recv() {
                // job が panic しても書き込みスレッドは止めない。
                // 待ち側には reply_tx のドロップ（= Panicked）として伝わる。
                // 未コミットの redb トランザクションは巻き戻しの過程で破棄される。
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    job(&writer_store);
                }));
                if res.is_err() {
                    tracing::error!(
                        "ストアの書き込み処理が panic しました（書き込みタスクは継続します）"
                    );
                }
            }
        });
        Self { store, write_tx }
    }

    /// 書き込みタスクへ処理を送り、結果を待つ。
    async fn write<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> Result<T> + Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        let job: WriteJob = Box::new(move |store: &Store| {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(store)))
                .unwrap_or_else(|payload| Err(StoreError::Panicked(panic_message(&*payload))));
            let _ = reply_tx.send(res);
        });
        self.write_tx
            .send(job)
            .await
            .map_err(|_| StoreError::Closed)?;
        reply_rx.await.map_err(|_| StoreError::Closed)?
    }

    #[cfg(test)]
    pub(super) async fn write_for_test<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> Result<T> + Send + 'static,
    {
        self.write(f).await
    }

    /// 読み取りを `spawn_blocking` で並行実行する。
    async fn read<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> Result<T> + Send + 'static,
    {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || f(&store))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    // -------------------------------------------------------------------------
    // meta / 起動時修復
    // -------------------------------------------------------------------------

    pub async fn schema_version(&self) -> Result<u32> {
        self.read(|s| s.schema_version()).await
    }

    pub async fn current_journal_seq(&self) -> Result<u64> {
        self.read(|s| s.current_journal_seq()).await
    }

    pub async fn recover_running_messages(&self) -> Result<usize> {
        self.write(|s| s.recover_running_messages()).await
    }

    // -------------------------------------------------------------------------
    // repo/{repo_id}
    // -------------------------------------------------------------------------

    pub async fn put_repo(&self, repo_id: String, record: RepoRecord) -> Result<()> {
        self.write(move |s| s.put_repo(&repo_id, &record)).await
    }

    pub async fn update_repo_default_harness(
        &self,
        repo_id: String,
        default_harness: HarnessKind,
    ) -> Result<RepoRecord> {
        self.write(move |s| s.update_repo_default_harness(&repo_id, default_harness))
            .await
    }

    pub async fn update_repo_clone_state(
        &self,
        repo_id: String,
        clone_state: RepoStatus,
    ) -> Result<RepoRecord> {
        self.write(move |s| s.update_repo_clone_state(&repo_id, clone_state))
            .await
    }

    pub async fn complete_repo_clone(
        &self,
        repo_id: String,
        branch: String,
        session_id: String,
        path: String,
        now_ms: u64,
    ) -> Result<(RepoRecord, WorktreeRecord, SessionRecord)> {
        self.write(move |s| s.complete_repo_clone(&repo_id, &branch, &session_id, path, now_ms))
            .await
    }

    pub async fn get_repo(&self, repo_id: String) -> Result<Option<RepoRecord>> {
        self.read(move |s| s.get_repo(&repo_id)).await
    }

    pub async fn list_repos(&self) -> Result<Vec<RepoEntry>> {
        self.read(|s| s.list_repos()).await
    }

    pub async fn delete_repo(&self, repo_id: String) -> Result<bool> {
        self.write(move |s| s.delete_repo(&repo_id)).await
    }

    // -------------------------------------------------------------------------
    // wt/{repo_id}/{branch}
    // -------------------------------------------------------------------------

    pub async fn create_worktree(
        &self,
        repo_id: String,
        branch: String,
        record: WorktreeRecord,
    ) -> Result<()> {
        self.write(move |s| s.create_worktree(&repo_id, &branch, &record))
            .await
    }

    pub async fn create_worktree_with_session(
        &self,
        repo_id: String,
        branch: String,
        session_id: String,
        path: String,
        now_ms: u64,
    ) -> Result<(WorktreeRecord, SessionRecord)> {
        self.write(move |s| {
            s.create_worktree_with_session(&repo_id, &branch, &session_id, path, now_ms)
        })
        .await
    }

    pub async fn put_worktree(
        &self,
        repo_id: String,
        branch: String,
        record: WorktreeRecord,
    ) -> Result<()> {
        self.write(move |s| s.put_worktree(&repo_id, &branch, &record))
            .await
    }

    pub async fn get_worktree(
        &self,
        repo_id: String,
        branch: String,
    ) -> Result<Option<WorktreeRecord>> {
        self.read(move |s| s.get_worktree(&repo_id, &branch)).await
    }

    pub async fn list_worktrees(&self, repo_id: String) -> Result<Vec<WorktreeEntry>> {
        self.read(move |s| s.list_worktrees(&repo_id)).await
    }

    pub async fn delete_worktree(&self, repo_id: String, branch: String) -> Result<bool> {
        self.write(move |s| s.delete_worktree(&repo_id, &branch))
            .await
    }

    pub async fn delete_worktree_by_session(&self, session_id: String) -> Result<bool> {
        self.write(move |s| s.delete_worktree_by_session(&session_id))
            .await
    }

    // -------------------------------------------------------------------------
    // sess/{repo_id}/{session_id}
    // -------------------------------------------------------------------------

    pub async fn put_session(
        &self,
        repo_id: String,
        session_id: String,
        record: SessionRecord,
    ) -> Result<()> {
        self.write(move |s| s.put_session(&repo_id, &session_id, &record))
            .await
    }

    pub async fn get_session(
        &self,
        repo_id: String,
        session_id: String,
    ) -> Result<Option<SessionRecord>> {
        self.read(move |s| s.get_session(&repo_id, &session_id))
            .await
    }

    pub async fn find_session(&self, session_id: String) -> Result<Option<SessionEntry>> {
        self.read(move |s| s.find_session(&session_id)).await
    }

    pub async fn list_sessions(&self, repo_id: String) -> Result<Vec<SessionEntry>> {
        self.read(move |s| s.list_sessions(&repo_id)).await
    }

    pub async fn list_all_sessions(&self) -> Result<Vec<SessionEntry>> {
        self.read(|s| s.list_all_sessions()).await
    }

    pub async fn set_harness_session(
        &self,
        repo_id: String,
        session_id: String,
        harness: HarnessKind,
        harness_session_id: String,
    ) -> Result<()> {
        self.write(move |s| {
            s.set_harness_session(&repo_id, &session_id, harness, harness_session_id)
        })
        .await
    }

    pub async fn set_harness_session_if_generation(
        &self,
        repo_id: String,
        session_id: String,
        harness: HarnessKind,
        harness_session_id: String,
        expected_generation: u64,
    ) -> Result<bool> {
        self.write(move |s| {
            s.set_harness_session_if_generation(
                &repo_id,
                &session_id,
                harness,
                harness_session_id,
                expected_generation,
            )
        })
        .await
    }

    // -------------------------------------------------------------------------
    // msg/{session_id}/{seq}
    // -------------------------------------------------------------------------

    pub async fn append_message(
        &self,
        repo_id: String,
        session_id: String,
        msg: NewMessage,
    ) -> Result<MessageRecord> {
        self.write(move |s| s.append_message(&repo_id, &session_id, msg))
            .await
    }

    pub async fn rewind_and_append_chat_messages(
        &self,
        repo_id: String,
        session_id: String,
        from_seq: u64,
        user_msg: NewMessage,
        assistant_msg: NewMessage,
    ) -> Result<(MessageRecord, MessageRecord, u64)> {
        self.write(move |s| {
            s.rewind_and_append_chat_messages(
                &repo_id,
                &session_id,
                from_seq,
                user_msg,
                assistant_msg,
            )
        })
        .await
    }

    pub async fn update_message(&self, session_id: String, record: MessageRecord) -> Result<()> {
        self.write(move |s| s.update_message(&session_id, &record))
            .await
    }

    pub async fn update_message_status(
        &self,
        session_id: String,
        seq: u64,
        status: HistStatus,
        exit_code: Option<i64>,
    ) -> Result<MessageRecord> {
        self.write(move |s| s.update_message_status(&session_id, seq, status, exit_code))
            .await
    }

    pub async fn get_message(&self, session_id: String, seq: u64) -> Result<Option<MessageRecord>> {
        self.read(move |s| s.get_message(&session_id, seq)).await
    }

    pub async fn list_messages_latest(
        &self,
        session_id: String,
        limit: usize,
    ) -> Result<MessagePage> {
        self.read(move |s| s.list_messages_latest(&session_id, limit))
            .await
    }

    pub async fn list_messages_before(
        &self,
        session_id: String,
        before_seq: u64,
        limit: usize,
    ) -> Result<MessagePage> {
        self.read(move |s| s.list_messages_before(&session_id, before_seq, limit))
            .await
    }

    // -------------------------------------------------------------------------
    // part/{session_id}/{seq}/{part_no}
    // -------------------------------------------------------------------------

    pub async fn put_part(
        &self,
        session_id: String,
        seq: u64,
        part_no: u64,
        part: Part,
    ) -> Result<()> {
        self.write(move |s| s.put_part(&session_id, seq, part_no, &part))
            .await
    }

    pub async fn append_part(&self, session_id: String, seq: u64, part: Part) -> Result<u64> {
        self.write(move |s| s.append_part(&session_id, seq, &part))
            .await
    }

    pub async fn get_part(
        &self,
        session_id: String,
        seq: u64,
        part_no: u64,
    ) -> Result<Option<Part>> {
        self.read(move |s| s.get_part(&session_id, seq, part_no))
            .await
    }

    pub async fn list_parts(&self, session_id: String, seq: u64) -> Result<Vec<PartEntry>> {
        self.read(move |s| s.list_parts(&session_id, seq)).await
    }

    // -------------------------------------------------------------------------
    // shout/{session_id}/{seq}/{chunk_no}
    // -------------------------------------------------------------------------

    pub async fn append_shell_output(
        &self,
        session_id: String,
        seq: u64,
        data: Vec<u8>,
    ) -> Result<ShellOutputStats> {
        self.write(move |s| s.append_shell_output(&session_id, seq, &data))
            .await
    }

    pub async fn list_shell_chunks(
        &self,
        session_id: String,
        seq: u64,
    ) -> Result<Vec<ShellChunkEntry>> {
        self.read(move |s| s.list_shell_chunks(&session_id, seq))
            .await
    }

    pub async fn read_shell_output(&self, session_id: String, seq: u64) -> Result<Vec<u8>> {
        self.read(move |s| s.read_shell_output(&session_id, seq))
            .await
    }

    pub async fn read_shell_output_page(
        &self,
        session_id: String,
        seq: u64,
        offset: usize,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, bool)> {
        self.read(move |s| s.read_shell_output_page(&session_id, seq, offset, max_bytes))
            .await
    }

    // -------------------------------------------------------------------------
    // journal/{seq} + meta/journal_seq
    // -------------------------------------------------------------------------

    pub async fn append_journal(
        &self,
        event_type: String,
        data: serde_json::Value,
        now_ms: u64,
    ) -> Result<JournalEntry> {
        self.write(move |s| s.append_journal(event_type, data, now_ms))
            .await
    }

    pub async fn list_journal(&self) -> Result<Vec<JournalEntry>> {
        self.read(|s| s.list_journal()).await
    }

    pub async fn resync_journal(&self, last_seq: u64) -> Result<JournalResync> {
        self.read(move |s| s.resync_journal(last_seq)).await
    }

    pub async fn prune_journal(&self, now_ms: u64) -> Result<usize> {
        self.write(move |s| s.prune_journal(now_ms)).await
    }

    // -------------------------------------------------------------------------
    // cfg/{name}
    // -------------------------------------------------------------------------

    pub async fn get_config_value(&self, name: String) -> Result<Option<serde_json::Value>> {
        self.read(move |s| s.get_config_value(&name)).await
    }

    pub async fn put_config_value(&self, name: String, value: serde_json::Value) -> Result<()> {
        self.write(move |s| s.put_config_value(&name, &value)).await
    }

    pub async fn delete_config_value(&self, name: String) -> Result<bool> {
        self.write(move |s| s.delete_config_value(&name)).await
    }

    pub async fn load_host_config(&self) -> Result<HostConfig> {
        self.read(|s| s.load_host_config()).await
    }

    pub async fn save_host_config(&self, config: HostConfig) -> Result<()> {
        self.write(move |s| s.save_host_config(&config)).await
    }

    #[cfg(test)]
    pub(super) async fn writer_thread_id_for_test(&self) -> Result<std::thread::ThreadId> {
        self.write(|_| Ok(std::thread::current().id())).await
    }
}

/// 保守コマンドの応答チャンネルの深さ。受け手が遅いと読み取り側がここで止まる。
const MAINTENANCE_CHANNEL_DEPTH: usize = 4;

impl StoreHandle {
    /// 保守コマンド（dump・verify・export）を 1 つの読み取りトランザクションで実行し、
    /// 結果をフレームで逐次返す。最後は `Done` か `Error`。受け手が捨てられたら読み取りも止まる。
    pub fn maintenance_stream(&self, command: String) -> tokio::sync::mpsc::Receiver<Frame> {
        let (tx, rx) = tokio::sync::mpsc::channel(MAINTENANCE_CHANNEL_DEPTH);
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let result = super::maintenance::run(&store.db, &command, &mut |frame| {
                tx.blocking_send(frame)
                    .map_err(|_| StoreError::Output("受け手が閉じました".into()))
            });
            if let Err(e) = result {
                let _ = tx.blocking_send(Frame::Error {
                    message: e.to_string(),
                });
            }
        });
        rx
    }
}
