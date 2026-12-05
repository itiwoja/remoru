//! ストア層の単体テスト。

use std::collections::HashSet;
use std::thread::ThreadId;

use redb::{Database, TableDefinition};
use remoru_protocol::hist::{HistKind, HistRole, HistStatus};
use remoru_protocol::repo::RepoStatus;
use remoru_protocol::{HarnessKind, Part, ToolState};
use tempfile::TempDir;

use super::Store;
use super::error::StoreError;
use super::handle::StoreHandle;
use super::keys;
use super::model::{
    CURRENT_SCHEMA_VERSION, DEFAULT_MESSAGE_PAGE_LIMIT, HostConfig, JOURNAL_RETENTION_MS,
    JournalRecord, JournalResync, MessageRecord, NewMessage, RepoRecord, SHELL_CHUNK_SIZE,
    SHELL_MAX_CHUNKS, SessionRecord, WorktreeRecord,
};

const KV_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("kv");

fn open_temp_store() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("remoru.redb")).unwrap();
    (dir, store)
}

fn sample_repo(name: &str) -> RepoRecord {
    RepoRecord {
        name: name.to_string(),
        remote_url: format!("git@example.com:user/{name}.git"),
        path: format!("/home/user/remoru/repos/{name}"),
        default_harness: HarnessKind::Pi,
        clone_state: RepoStatus::Ready,
        created_at: 1_700_000_000_000,
    }
}

fn chat_msg(role: HistRole, content: &str, status: HistStatus, created_at: u64) -> NewMessage {
    NewMessage {
        role,
        kind: HistKind::Chat,
        content: content.to_string(),
        harness: Some(HarnessKind::Pi),
        model: Some("gpt-5".to_string()),
        effort: Some("high".to_string()),
        status,
        exit_code: None,
        output_bytes: None,
        output_truncated: None,
        created_at,
    }
}

fn shell_msg(cmd: &str, status: HistStatus, created_at: u64) -> NewMessage {
    NewMessage {
        role: HistRole::User,
        kind: HistKind::Shell,
        content: cmd.to_string(),
        harness: None,
        model: None,
        effort: None,
        status,
        exit_code: None,
        output_bytes: Some(0),
        output_truncated: Some(false),
        created_at,
    }
}

// =============================================================================
// スキーマ版・キー・欠損フィールド既定値
// =============================================================================

#[test]
fn schema_version_initialized_and_mismatch_rejected() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("remoru.redb");

    // 初回オープンで 1 が書かれる
    {
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
        assert_eq!(store.current_journal_seq().unwrap(), 0);
    }

    // 再オープンも成功する
    {
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
    }

    // 異なるスキーマ版を書き込むとエラーになる
    {
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut table = txn.open_table(KV_TABLE).unwrap();
            table
                .insert(b"meta/schema_version".as_slice(), b"2".as_slice())
                .unwrap();
        }
        txn.commit().unwrap();
    }

    let err = Store::open(&path).unwrap_err();
    assert!(matches!(
        err,
        StoreError::UnsupportedSchemaVersion {
            found: 2,
            expected: 1
        }
    ));
}

#[test]
fn key_encoding_handles_slash_in_binary_seq_and_branch() {
    // 0x2f は ASCII の '/'。seq や part_no に 0x2f が含まれても正しく往復できること
    let tricky_seq = 0x0000_002f_2f2f_002f_u64;
    let tricky_no = 0x2f2f_2f2f_2f2f_2f2f_u64;

    let mk = keys::msg_key("01JAAA", tricky_seq).unwrap();
    assert_eq!(
        keys::parse_msg_key(&mk).unwrap(),
        ("01JAAA".to_string(), tricky_seq)
    );

    let pk = keys::part_key("01JAAA", tricky_seq, tricky_no).unwrap();
    assert_eq!(
        keys::parse_part_key(&pk).unwrap(),
        ("01JAAA".to_string(), tricky_seq, tricky_no)
    );

    let sk = keys::shout_key("01JAAA", tricky_seq, u64::MAX).unwrap();
    assert_eq!(
        keys::parse_shout_key(&sk).unwrap(),
        ("01JAAA".to_string(), tricky_seq, u64::MAX)
    );

    let jk = keys::journal_key(tricky_seq);
    assert_eq!(keys::parse_journal_key(&jk).unwrap(), tricky_seq);

    // ブランチ名に '/' が含まれてもそのまま保持される
    let wk = keys::wt_key("01JREPO", "feat/a/b").unwrap();
    assert_eq!(
        keys::parse_wt_key(&wk).unwrap(),
        ("01JREPO".to_string(), "feat/a/b".to_string())
    );

    // repo_id / session_id に '/' や空文字は拒否される
    assert!(matches!(
        keys::repo_key("a/b"),
        Err(StoreError::InvalidKey(_))
    ));
    assert!(matches!(keys::repo_key(""), Err(StoreError::InvalidKey(_))));
    assert!(matches!(
        keys::wt_key("r1", ""),
        Err(StoreError::InvalidKey(_))
    ));

    // prefix_end の境界確認
    assert_eq!(keys::prefix_end(b"wt/r1/"), Some(b"wt/r10".to_vec()));
    assert_eq!(keys::prefix_end(&[0x01, 0xff]), Some(vec![0x02]));
    assert_eq!(keys::prefix_end(&[0xff, 0xff]), None);
}

#[test]
fn missing_json_fields_fill_with_defaults() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("remoru.redb");
    {
        let _store = Store::open(&path).unwrap();
    }
    // 空 JSON `{}` を各レコードキーへ直接書き込む
    {
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut table = txn.open_table(KV_TABLE).unwrap();
            table
                .insert(keys::repo_key("r1").unwrap().as_slice(), b"{}".as_slice())
                .unwrap();
            table
                .insert(
                    keys::wt_key("r1", "main").unwrap().as_slice(),
                    b"{}".as_slice(),
                )
                .unwrap();
            table
                .insert(
                    keys::sess_key("r1", "s1").unwrap().as_slice(),
                    b"{}".as_slice(),
                )
                .unwrap();
            table
                .insert(keys::msg_key("s1", 1).unwrap().as_slice(), b"{}".as_slice())
                .unwrap();
            table
                .insert(keys::journal_key(1).as_slice(), b"{}".as_slice())
                .unwrap();
        }
        txn.commit().unwrap();
    }

    let store = Store::open(&path).unwrap();
    let repo = store.get_repo("r1").unwrap().unwrap();
    assert_eq!(repo.default_harness, HarnessKind::Pi);
    assert_eq!(repo.clone_state, RepoStatus::Cloning);

    let wt = store.get_worktree("r1", "main").unwrap().unwrap();
    assert_eq!(wt, WorktreeRecord::default());

    let sess = store.get_session("r1", "s1").unwrap().unwrap();
    assert_eq!(sess, SessionRecord::default());

    let msg = store.get_message("s1", 1).unwrap().unwrap();
    assert_eq!(msg, MessageRecord::default());

    let journal = store.list_journal().unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].record, JournalRecord::default());
}

// =============================================================================
// repo / wt / sess の読み書き・一覧・一意制約
// =============================================================================

#[test]
fn repo_worktree_session_crud_and_prefix_isolation() {
    let (_dir, store) = open_temp_store();

    // 一方がプレフィックスになる repo_id 同士（"r1" と "r10"）
    store.put_repo("r1", &sample_repo("alpha")).unwrap();
    store.put_repo("r10", &sample_repo("beta")).unwrap();

    assert_eq!(store.get_repo("r1").unwrap().unwrap().name, "alpha");
    assert_eq!(store.get_repo("missing").unwrap(), None);
    let repos = store.list_repos().unwrap();
    assert_eq!(repos.len(), 2);

    // ワークツリーとセッションを原子的に作成
    let (wt1, sess1) = store
        .create_worktree_with_session("r1", "feat", "s1", "/wt/r1/feat", 100)
        .unwrap();
    assert_eq!(wt1.session_id, "s1");
    assert_eq!(sess1.branch, "feat");

    // 同じ (repo_id, branch) は二重作成できない
    let dup = store.create_worktree_with_session("r1", "feat", "s999", "/wt/dup", 200);
    assert!(matches!(
        dup,
        Err(StoreError::WorktreeAlreadyExists {
            ref repo_id,
            ref branch,
            ref existing_session_id,
        }) if repo_id == "r1" && branch == "feat" && existing_session_id == "s1"
    ));

    // スラッシュを含むブランチ feat/x と別リポジトリ r10 のワークツリー
    store
        .create_worktree_with_session("r1", "feat/x", "s2", "/wt/r1/feat-x", 150)
        .unwrap();
    store
        .create_worktree_with_session("r10", "feat", "s3", "/wt/r10/feat", 200)
        .unwrap();

    // r1 の一覧に r10 が混ざらない
    let wts_r1 = store.list_worktrees("r1").unwrap();
    let branches_r1: Vec<&str> = wts_r1.iter().map(|w| w.branch.as_str()).collect();
    assert_eq!(branches_r1, vec!["feat", "feat/x"]);

    let sessions_r1 = store.list_sessions("r1").unwrap();
    let sids_r1: Vec<&str> = sessions_r1.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(sids_r1, vec!["s1", "s2"]);

    assert_eq!(store.list_all_sessions().unwrap().len(), 3);

    // harness_sessions の更新と find_session
    store
        .set_harness_session("r1", "s2", HarnessKind::ClaudeCode, "cc-conv-42")
        .unwrap();
    store
        .set_harness_session("r1", "s2", HarnessKind::Pi, "pi-conv-7")
        .unwrap();
    let found = store.find_session("s2").unwrap().unwrap();
    assert_eq!(found.repo_id, "r1");
    assert_eq!(
        found.record.harness_session_id(HarnessKind::ClaudeCode),
        Some("cc-conv-42")
    );
    assert_eq!(
        found.record.harness_session_id(HarnessKind::Pi),
        Some("pi-conv-7")
    );
    assert_eq!(found.record.harness_session_id(HarnessKind::Opencode), None);
}

// =============================================================================
// msg の seq 採番（last_seq と同一トランザクション）・ページング・part
// =============================================================================

#[test]
fn message_seq_numbering_and_pagination() {
    let (_dir, store) = open_temp_store();
    store.put_repo("r1", &sample_repo("app")).unwrap();
    store
        .create_worktree_with_session("r1", "main", "s1", "/wt/main", 100)
        .unwrap();

    // 存在しないセッションへの追加は NotFound
    assert!(matches!(
        store.append_message(
            "r1",
            "missing",
            chat_msg(HistRole::User, "hi", HistStatus::Complete, 1)
        ),
        Err(StoreError::NotFound(_))
    ));

    // 520 件追記して last_seq とページングを検証（04 の 500 件基準）
    for i in 1..=520_u64 {
        let m = store
            .append_message(
                "r1",
                "s1",
                chat_msg(
                    HistRole::User,
                    &format!("msg-{i}"),
                    HistStatus::Complete,
                    100 + i,
                ),
            )
            .unwrap();
        assert_eq!(m.seq, i);
    }

    let sess = store.get_session("r1", "s1").unwrap().unwrap();
    assert_eq!(sess.last_seq, 520);
    assert_eq!(sess.last_activity_at, 620);

    // 初期表示：後ろから 500 件（seq 21..=520）
    let page1 = store
        .list_messages_latest("s1", DEFAULT_MESSAGE_PAGE_LIMIT)
        .unwrap();
    assert_eq!(page1.messages.len(), 500);
    assert_eq!(page1.oldest_seq, Some(21));
    assert!(page1.has_more);
    assert_eq!(page1.messages.first().unwrap().seq, 21);
    assert_eq!(page1.messages.last().unwrap().seq, 520);

    // 遡り：oldest_seq (21) より前（seq 1..=20）
    let page2 = store.list_messages_before("s1", 21, 50).unwrap();
    assert_eq!(page2.messages.len(), 20);
    assert_eq!(page2.oldest_seq, Some(1));
    assert!(!page2.has_more);
    assert_eq!(page2.messages.first().unwrap().seq, 1);
    assert_eq!(page2.messages.last().unwrap().seq, 20);

    // さらに遡ると空
    let page3 = store.list_messages_before("s1", 1, 50).unwrap();
    assert!(page3.messages.is_empty());
    assert_eq!(page3.oldest_seq, None);
    assert!(!page3.has_more);

    // update_message
    let mut m1 = store.get_message("s1", 1).unwrap().unwrap();
    m1.status = HistStatus::Failed;
    store.update_message("s1", &m1).unwrap();
    assert_eq!(
        store.get_message("s1", 1).unwrap().unwrap().status,
        HistStatus::Failed
    );
}

#[test]
fn part_append_overwrite_and_isolation() {
    let (_dir, store) = open_temp_store();
    store.put_repo("r1", &sample_repo("app")).unwrap();
    store
        .create_worktree_with_session("r1", "main", "s1", "/wt/main", 10)
        .unwrap();
    // seq = 47 (0x2f = '/') と seq = 48 の親メッセージを作成しておく
    for i in 1..=48_u64 {
        let m = store
            .append_message(
                "r1",
                "s1",
                chat_msg(HistRole::Assistant, "", HistStatus::Running, 10 + i),
            )
            .unwrap();
        assert_eq!(m.seq, i);
    }

    // seq = 47 (0x2f = '/') と seq = 48 でパートが混ざらないことも確認
    let p0 = store
        .append_part(
            "s1",
            47,
            &Part::Text {
                text: "最初の本文".to_string(),
            },
        )
        .unwrap();
    let p1 = store
        .append_part(
            "s1",
            47,
            &Part::Tool {
                tool_id: "t-1".to_string(),
                name: "read".to_string(),
                summary: "Cargo.toml".to_string(),
                state: ToolState::Running,
            },
        )
        .unwrap();
    let p2 = store
        .append_part(
            "s1",
            47,
            &Part::FileEdit {
                path: "src/main.rs".to_string(),
                added: 10,
                removed: 2,
            },
        )
        .unwrap();
    assert_eq!((p0, p1, p2), (0, 1, 2));

    // tool の state 更新（同じ part_no を上書き）
    let done_tool = Part::Tool {
        tool_id: "t-1".to_string(),
        name: "read".to_string(),
        summary: "Cargo.toml を読んだ".to_string(),
        state: ToolState::Done,
    };
    store.put_part("s1", 47, p1, &done_tool).unwrap();

    // 別メッセージ seq = 48 のパート
    store
        .append_part(
            "s1",
            48,
            &Part::Text {
                text: "別のメッセージ".to_string(),
            },
        )
        .unwrap();

    let parts_47 = store.list_parts("s1", 47).unwrap();
    assert_eq!(parts_47.len(), 3);
    assert_eq!(parts_47[1].part_no, 1);
    assert_eq!(parts_47[1].part, done_tool);
    assert_eq!(store.get_part("s1", 47, 1).unwrap(), Some(done_tool));

    let parts_48 = store.list_parts("s1", 48).unwrap();
    assert_eq!(parts_48.len(), 1);
}

// =============================================================================
// 起動時の running → interrupted 修復
// =============================================================================

#[test]
fn startup_recovers_running_messages_to_interrupted() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("remoru.redb");

    {
        let store = Store::open(&path).unwrap();
        store.put_repo("r1", &sample_repo("app")).unwrap();
        store
            .create_worktree_with_session("r1", "main", "s1", "/wt/main", 10)
            .unwrap();

        let m_chat_run = store
            .append_message(
                "r1",
                "s1",
                chat_msg(HistRole::Assistant, "", HistStatus::Running, 20),
            )
            .unwrap();
        let m_shell_run = store
            .append_message("r1", "s1", shell_msg("sleep 100", HistStatus::Running, 30))
            .unwrap();
        let m_done = store
            .append_message(
                "r1",
                "s1",
                chat_msg(HistRole::User, "done", HistStatus::Complete, 40),
            )
            .unwrap();
        let m_failed = store
            .append_message("r1", "s1", shell_msg("false", HistStatus::Failed, 50))
            .unwrap();

        // 明示的な修復呼び出し
        assert_eq!(store.recover_running_messages().unwrap(), 2);
        assert_eq!(
            store
                .get_message("s1", m_chat_run.seq)
                .unwrap()
                .unwrap()
                .status,
            HistStatus::Interrupted
        );
        assert_eq!(
            store
                .get_message("s1", m_shell_run.seq)
                .unwrap()
                .unwrap()
                .status,
            HistStatus::Interrupted
        );
        assert_eq!(
            store.get_message("s1", m_done.seq).unwrap().unwrap().status,
            HistStatus::Complete
        );
        assert_eq!(
            store
                .get_message("s1", m_failed.seq)
                .unwrap()
                .unwrap()
                .status,
            HistStatus::Failed
        );

        // 再び running を残したままプロセス終了（Store をドロップ）を模擬
        store
            .append_message(
                "r1",
                "s1",
                chat_msg(HistRole::Assistant, "", HistStatus::Running, 60),
            )
            .unwrap();
        store
            .append_message("r1", "s1", shell_msg("tail -f", HistStatus::Running, 70))
            .unwrap();
    }

    // 再起動（Store::open）で自動的に interrupted へ直っていること
    let reopened = Store::open(&path).unwrap();
    assert_eq!(
        reopened.get_message("s1", 5).unwrap().unwrap().status,
        HistStatus::Interrupted
    );
    assert_eq!(
        reopened.get_message("s1", 6).unwrap().unwrap().status,
        HistStatus::Interrupted
    );
    // すでに修復済みなので追加呼び出しは 0 件
    assert_eq!(reopened.recover_running_messages().unwrap(), 0);
}

// =============================================================================
// ジャーナル 7 日掃除・meta/journal_seq 単調増加・resync
// =============================================================================

#[test]
fn journal_retention_monotonic_seq_and_resync() {
    let (_dir, store) = open_temp_store();
    let base: u64 = 1_700_000_000_000;
    let day_ms: u64 = 24 * 60 * 60 * 1000;

    let e1 = store
        .append_journal("repo.changed", serde_json::json!({"n": 1}), base)
        .unwrap();
    let e2 = store
        .append_journal("chat.done", serde_json::json!({"n": 2}), base + day_ms)
        .unwrap();
    let e3 = store
        .append_journal("shell.exit", serde_json::json!({"n": 3}), base + 6 * day_ms)
        .unwrap();
    assert_eq!((e1.seq, e2.seq, e3.seq), (1, 2, 3));
    assert_eq!(store.current_journal_seq().unwrap(), 3);

    // ちょうど 7 日（base + JOURNAL_RETENTION_MS）では e1 もまだ残る
    assert_eq!(store.prune_journal(base + JOURNAL_RETENTION_MS).unwrap(), 0);
    assert_eq!(store.list_journal().unwrap().len(), 3);

    // 7 日 + 1ms で e1 だけ削除される
    assert_eq!(
        store
            .prune_journal(base + JOURNAL_RETENTION_MS + 1)
            .unwrap(),
        1
    );
    let remaining = store.list_journal().unwrap();
    assert_eq!(
        remaining.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![2, 3]
    );
    assert_eq!(store.current_journal_seq().unwrap(), 3);

    // resync の各境界
    assert_eq!(
        store.resync_journal(3).unwrap(),
        JournalResync::Events(vec![])
    );
    assert_eq!(
        store.resync_journal(1).unwrap(),
        JournalResync::Events(vec![e2.clone(), e3.clone()])
    );
    assert_eq!(
        store.resync_journal(0).unwrap(),
        JournalResync::SeqTooOld {
            current_seq: 3,
            oldest_available_seq: Some(2),
        }
    );
    assert_eq!(
        store.resync_journal(99).unwrap(),
        JournalResync::SeqTooOld {
            current_seq: 3,
            oldest_available_seq: Some(2),
        }
    );

    // すべて 7 日超過にして全件掃除し空にする
    assert_eq!(
        store
            .prune_journal(base + 6 * day_ms + JOURNAL_RETENTION_MS + 1)
            .unwrap(),
        2
    );
    assert!(store.list_journal().unwrap().is_empty());

    // 空になっても meta/journal_seq は 3 のまま戻らない
    assert_eq!(store.current_journal_seq().unwrap(), 3);
    assert_eq!(
        store.resync_journal(3).unwrap(),
        JournalResync::Events(vec![])
    );
    assert_eq!(
        store.resync_journal(2).unwrap(),
        JournalResync::SeqTooOld {
            current_seq: 3,
            oldest_available_seq: None,
        }
    );

    // 掃除後に追記すると 4 から単調増加する
    let e4 = store
        .append_journal(
            "file.changed",
            serde_json::json!({"n": 4}),
            base + 20 * day_ms,
        )
        .unwrap();
    assert_eq!(e4.seq, 4);
    assert_eq!(store.current_journal_seq().unwrap(), 4);
}

// =============================================================================
// シェル出力 160 チャンク（10 MiB）上限削除・output_bytes の扱い
// =============================================================================

#[test]
fn shell_output_packing_and_160_chunk_eviction() {
    let (_dir, store) = open_temp_store();
    store.put_repo("r1", &sample_repo("app")).unwrap();
    store
        .create_worktree_with_session("r1", "main", "s1", "/wt/main", 10)
        .unwrap();

    // 1) 小さな複数追記（非 UTF-8 バイト含む）が 1 チャンクに詰まること
    let m1 = store
        .append_message("r1", "s1", shell_msg("printf bin", HistStatus::Running, 20))
        .unwrap();
    let s1 = store.append_shell_output("s1", m1.seq, b"hello ").unwrap();
    assert_eq!(s1.chunk_count, 1);
    assert_eq!(s1.total_bytes, 6);
    assert_eq!(s1.retained_bytes, 6);
    assert!(!s1.truncated);

    let s2 = store
        .append_shell_output("s1", m1.seq, &[0xff, 0x00, b'!'])
        .unwrap();
    assert_eq!(s2.chunk_count, 1);
    assert_eq!(s2.total_bytes, 9);
    assert_eq!(s2.retained_bytes, 9);
    assert_eq!(
        store.read_shell_output("s1", m1.seq).unwrap(),
        vec![b'h', b'e', b'l', b'l', b'o', b' ', 0xff, 0x00, b'!']
    );

    // 2) 160 チャンク超過時の古いチャンク削除と output_bytes / output_truncated
    let m2 = store
        .append_message("r1", "s1", shell_msg("yes", HistStatus::Running, 30))
        .unwrap();

    // ちょうど 160 チャンク（10 MiB）までは削除されない
    for i in 0..SHELL_MAX_CHUNKS {
        let chunk = vec![i as u8; SHELL_CHUNK_SIZE];
        let stats = store.append_shell_output("s1", m2.seq, &chunk).unwrap();
        assert_eq!(stats.chunk_count, i + 1);
        assert_eq!(stats.evicted_chunks, 0);
        assert!(!stats.truncated);
    }
    let msg_at_160 = store.get_message("s1", m2.seq).unwrap().unwrap();
    assert_eq!(
        msg_at_160.output_bytes,
        Some((SHELL_MAX_CHUNKS * SHELL_CHUNK_SIZE) as u64)
    );
    assert_eq!(msg_at_160.output_truncated, Some(false));

    // さらに 5 チャンク（合計 165 チャンク）追記 → 古い 0..5 が消えて 5..=164 が残る
    for i in SHELL_MAX_CHUNKS..(SHELL_MAX_CHUNKS + 5) {
        let chunk = vec![i as u8; SHELL_CHUNK_SIZE];
        let stats = store.append_shell_output("s1", m2.seq, &chunk).unwrap();
        assert_eq!(stats.chunk_count, SHELL_MAX_CHUNKS);
        assert_eq!(stats.evicted_chunks, 1);
        assert!(stats.truncated);
        assert_eq!(
            stats.retained_bytes,
            (SHELL_MAX_CHUNKS * SHELL_CHUNK_SIZE) as u64
        );
    }

    let chunks = store.list_shell_chunks("s1", m2.seq).unwrap();
    assert_eq!(chunks.len(), SHELL_MAX_CHUNKS);
    assert_eq!(chunks.first().unwrap().chunk_no, 5);
    assert_eq!(chunks.first().unwrap().data[0], 5);
    assert_eq!(chunks.last().unwrap().chunk_no, 164);
    assert_eq!(chunks.last().unwrap().data[0], 164);

    // オフセットは削除後の先頭から数え、チャンクをまたいでも欠けない。
    assert_eq!(
        store
            .read_shell_output_page("s1", m2.seq, SHELL_CHUNK_SIZE - 1, 3)
            .unwrap(),
        (vec![5, 6, 6], true),
    );
    let retained = SHELL_MAX_CHUNKS * SHELL_CHUNK_SIZE;
    assert_eq!(
        store
            .read_shell_output_page("s1", m2.seq, retained - 2, 2)
            .unwrap(),
        (vec![164, 164], false),
    );
    assert_eq!(
        store
            .read_shell_output_page("s1", m2.seq, retained, 2)
            .unwrap(),
        (vec![], false),
    );

    let msg_at_165 = store.get_message("s1", m2.seq).unwrap().unwrap();
    assert_eq!(
        msg_at_165.output_bytes,
        Some(((SHELL_MAX_CHUNKS + 5) * SHELL_CHUNK_SIZE) as u64)
    );
    assert_eq!(msg_at_165.output_truncated, Some(true));

    // 末尾に 10 バイト追記すると新チャンク 165 が作られチャンク 5 が消える
    let tail1 = store
        .append_shell_output("s1", m2.seq, b"0123456789")
        .unwrap();
    assert_eq!(tail1.chunk_count, SHELL_MAX_CHUNKS);
    assert_eq!(tail1.evicted_chunks, 1);
    assert!(tail1.truncated);
    assert_eq!(
        tail1.retained_bytes,
        ((SHELL_MAX_CHUNKS - 1) * SHELL_CHUNK_SIZE + 10) as u64
    );
    assert_eq!(
        tail1.total_bytes,
        ((SHELL_MAX_CHUNKS + 5) * SHELL_CHUNK_SIZE + 10) as u64
    );

    // 末尾チャンクの空きに 5 バイト追記：チャンクは増えないが truncated は true のまま
    let tail2 = store.append_shell_output("s1", m2.seq, b"abcde").unwrap();
    assert_eq!(tail2.chunk_count, SHELL_MAX_CHUNKS);
    assert_eq!(tail2.evicted_chunks, 0);
    assert!(tail2.truncated);
    assert_eq!(
        tail2.total_bytes,
        ((SHELL_MAX_CHUNKS + 5) * SHELL_CHUNK_SIZE + 15) as u64
    );
    let msg_final = store.get_message("s1", m2.seq).unwrap().unwrap();
    assert_eq!(msg_final.output_bytes, Some(tail2.total_bytes));
    assert_eq!(msg_final.output_truncated, Some(true));
}

// =============================================================================
// リポジトリ・ワークツリー削除の一括削除（別リポジトリ・別ブランチを守ること）
// =============================================================================

fn seed_session_data(store: &Store, repo_id: &str, session_id: &str) {
    let m1 = store
        .append_message(
            repo_id,
            session_id,
            chat_msg(HistRole::Assistant, "", HistStatus::Complete, 100),
        )
        .unwrap();
    store
        .append_part(
            session_id,
            m1.seq,
            &Part::Text {
                text: format!("part-{session_id}"),
            },
        )
        .unwrap();
    let m2 = store
        .append_message(
            repo_id,
            session_id,
            shell_msg("echo ok", HistStatus::Complete, 110),
        )
        .unwrap();
    store
        .append_shell_output(session_id, m2.seq, format!("out-{session_id}").as_bytes())
        .unwrap();
}

#[test]
fn delete_worktree_cascades_without_touching_prefix_sibling_branch_or_other_repo() {
    let (_dir, store) = open_temp_store();
    store.put_repo("r1", &sample_repo("one")).unwrap();
    store.put_repo("r10", &sample_repo("ten")).unwrap();

    // 同じリポジトリに "feat" と "feat/x" を作る
    store
        .create_worktree_with_session("r1", "feat", "s-feat", "/wt/r1/feat", 10)
        .unwrap();
    store
        .create_worktree_with_session("r1", "feat/x", "s-feat-x", "/wt/r1/feat-x", 20)
        .unwrap();
    store
        .create_worktree_with_session("r10", "feat", "s-other", "/wt/r10/feat", 30)
        .unwrap();

    seed_session_data(&store, "r1", "s-feat");
    seed_session_data(&store, "r1", "s-feat-x");
    seed_session_data(&store, "r10", "s-other");

    // "feat" だけ削除する → "feat/x" や "r10" のデータは一切消えないこと
    assert!(store.delete_worktree("r1", "feat").unwrap());
    assert!(!store.delete_worktree("r1", "feat").unwrap());

    assert_eq!(store.get_worktree("r1", "feat").unwrap(), None);
    assert_eq!(store.get_session("r1", "s-feat").unwrap(), None);
    assert!(
        store
            .list_messages_latest("s-feat", 10)
            .unwrap()
            .messages
            .is_empty()
    );
    assert!(store.list_parts("s-feat", 1).unwrap().is_empty());
    assert!(store.list_shell_chunks("s-feat", 2).unwrap().is_empty());

    // 兄弟ブランチ "feat/x" は丸ごと残る
    assert!(store.get_worktree("r1", "feat/x").unwrap().is_some());
    assert!(store.get_session("r1", "s-feat-x").unwrap().is_some());
    assert_eq!(
        store
            .list_messages_latest("s-feat-x", 10)
            .unwrap()
            .messages
            .len(),
        2
    );
    assert_eq!(store.list_parts("s-feat-x", 1).unwrap().len(), 1);
    assert_eq!(
        store.read_shell_output("s-feat-x", 2).unwrap(),
        b"out-s-feat-x"
    );

    // session_id 指定削除（tree.delete 相当）で "feat/x" を消す
    assert!(store.delete_worktree_by_session("s-feat-x").unwrap());
    assert!(!store.delete_worktree_by_session("s-feat-x").unwrap());
    assert_eq!(store.get_worktree("r1", "feat/x").unwrap(), None);
    assert_eq!(store.get_session("r1", "s-feat-x").unwrap(), None);
    assert!(store.list_parts("s-feat-x", 1).unwrap().is_empty());
    assert!(store.list_shell_chunks("s-feat-x", 2).unwrap().is_empty());

    // 別リポジトリ r10 は無傷
    assert!(store.get_worktree("r10", "feat").unwrap().is_some());
    assert_eq!(
        store.read_shell_output("s-other", 2).unwrap(),
        b"out-s-other"
    );
}

#[test]
fn delete_repo_cascades_without_touching_other_repo_or_meta_cfg_journal() {
    let (_dir, store) = open_temp_store();
    store.put_repo("r1", &sample_repo("one")).unwrap();
    store.put_repo("r10", &sample_repo("ten")).unwrap();

    store
        .create_worktree_with_session("r1", "main", "s1", "/wt/r1/main", 10)
        .unwrap();
    store
        .create_worktree_with_session("r1", "feat/sub", "s2", "/wt/r1/sub", 20)
        .unwrap();
    store
        .create_worktree_with_session("r10", "main", "s10", "/wt/r10/main", 30)
        .unwrap();

    seed_session_data(&store, "r1", "s1");
    seed_session_data(&store, "r1", "s2");
    seed_session_data(&store, "r10", "s10");

    store
        .append_journal("repo.changed", serde_json::json!({}), 100)
        .unwrap();
    store
        .save_host_config(&HostConfig {
            repos_root: Some("/repos".to_string()),
            default_harness: HarnessKind::ClaudeCode,
            install_done: true,
        })
        .unwrap();

    assert!(store.delete_repo("r1").unwrap());
    assert!(!store.delete_repo("r1").unwrap());

    // r1 配下はすべて消えている
    assert_eq!(store.get_repo("r1").unwrap(), None);
    assert!(store.list_worktrees("r1").unwrap().is_empty());
    assert!(store.list_sessions("r1").unwrap().is_empty());
    for sid in ["s1", "s2"] {
        assert!(
            store
                .list_messages_latest(sid, 10)
                .unwrap()
                .messages
                .is_empty()
        );
        assert!(store.list_parts(sid, 1).unwrap().is_empty());
        assert!(store.list_shell_chunks(sid, 2).unwrap().is_empty());
    }

    // r10 配下と meta / journal / cfg は無傷
    assert!(store.get_repo("r10").unwrap().is_some());
    assert_eq!(store.list_worktrees("r10").unwrap().len(), 1);
    assert_eq!(store.list_sessions("r10").unwrap().len(), 1);
    assert_eq!(
        store
            .list_messages_latest("s10", 10)
            .unwrap()
            .messages
            .len(),
        2
    );
    assert_eq!(store.list_parts("s10", 1).unwrap().len(), 1);
    assert_eq!(store.read_shell_output("s10", 2).unwrap(), b"out-s10");

    assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
    assert_eq!(store.list_journal().unwrap().len(), 1);
    assert!(store.load_host_config().unwrap().install_done);
}

// =============================================================================
// cfg/{name}（知らないキーを読み飛ばす）
// =============================================================================

#[test]
fn config_roundtrip_and_unknown_keys_ignored() {
    let (_dir, store) = open_temp_store();

    // 初期状態は既定値
    let initial = store.load_host_config().unwrap();
    assert_eq!(
        initial,
        HostConfig {
            repos_root: None,
            default_harness: HarnessKind::Pi,
            install_done: false,
        }
    );

    let cfg = HostConfig {
        repos_root: Some("/home/user/remoru/repos".to_string()),
        default_harness: HarnessKind::Opencode,
        install_done: true,
    };
    store.save_host_config(&cfg).unwrap();

    // 未知の設定キーを入れても load_host_config は読み飛ばす
    store
        .put_config_value("future_setting", &serde_json::json!({"enabled": true}))
        .unwrap();
    assert_eq!(store.load_host_config().unwrap(), cfg);
    assert_eq!(
        store.get_config_value("future_setting").unwrap(),
        Some(serde_json::json!({"enabled": true}))
    );

    assert!(store.delete_config_value("future_setting").unwrap());
    assert_eq!(store.get_config_value("future_setting").unwrap(), None);
}

// =============================================================================
// StoreHandle：非同期・単一書き込みタスク集約・並列書き込みの seq 整合性
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn store_handle_serializes_concurrent_writes_without_seq_gaps_or_duplicates() {
    let dir = TempDir::new().unwrap();
    let handle = StoreHandle::open(dir.path().join("remoru.redb"))
        .await
        .unwrap();

    handle
        .put_repo("r1".to_string(), sample_repo("concurrent"))
        .await
        .unwrap();
    handle
        .create_worktree_with_session(
            "r1".to_string(),
            "main".to_string(),
            "s1".to_string(),
            "/wt/main".to_string(),
            100,
        )
        .await
        .unwrap();

    // 64 タスクから並列にメッセージとジャーナルを書き込む
    const N: usize = 64;
    let mut msg_tasks = Vec::with_capacity(N);
    let mut journal_tasks = Vec::with_capacity(N);

    for i in 0..N {
        let h = handle.clone();
        msg_tasks.push(tokio::spawn(async move {
            h.append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(
                    HistRole::User,
                    &format!("parallel-{i}"),
                    HistStatus::Complete,
                    1000 + i as u64,
                ),
            )
            .await
            .unwrap()
            .seq
        }));

        let h2 = handle.clone();
        journal_tasks.push(tokio::spawn(async move {
            h2.append_journal(
                "chat.done".to_string(),
                serde_json::json!({"i": i}),
                2000 + i as u64,
            )
            .await
            .unwrap()
            .seq
        }));
    }

    // 書き込みと並行して読み取りも行う
    let reader_handle = handle.clone();
    let read_task = tokio::spawn(async move {
        for _ in 0..16 {
            let _ = reader_handle
                .list_messages_latest("s1".to_string(), 50)
                .await
                .unwrap();
            let _ = reader_handle.current_journal_seq().await.unwrap();
        }
    });

    let mut msg_seqs = Vec::with_capacity(N);
    for t in msg_tasks {
        msg_seqs.push(t.await.unwrap());
    }
    let mut journal_seqs = Vec::with_capacity(N);
    for t in journal_tasks {
        journal_seqs.push(t.await.unwrap());
    }
    read_task.await.unwrap();

    msg_seqs.sort_unstable();
    journal_seqs.sort_unstable();
    let expected: Vec<u64> = (1..=N as u64).collect();
    assert_eq!(msg_seqs, expected, "メッセージ seq に重複・欠番がないこと");
    assert_eq!(
        journal_seqs, expected,
        "ジャーナル seq に重複・欠番がないこと"
    );

    let sess = handle
        .get_session("r1".to_string(), "s1".to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sess.last_seq, N as u64);
    assert_eq!(handle.current_journal_seq().await.unwrap(), N as u64);

    // すべての書き込みが 1 つの専用スレッド上で処理されることを検証する
    let mut thread_ids = HashSet::<ThreadId>::new();
    let mut probe_tasks = Vec::new();
    for _ in 0..20 {
        let h = handle.clone();
        probe_tasks.push(tokio::spawn(async move {
            h.writer_thread_id_for_test().await.unwrap()
        }));
    }
    for t in probe_tasks {
        thread_ids.insert(t.await.unwrap());
    }
    assert_eq!(
        thread_ids.len(),
        1,
        "すべての書き込みが単一のストアタスクで実行されること"
    );
}

// =============================================================================
// レビュー指摘の再現・回帰テスト（1〜6）
// =============================================================================

/// 指摘 1：`put_session` が既存セッションの `last_seq` を巻き戻さないこと（Store / StoreHandle 両方）
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_session_preserves_existing_last_seq() {
    // 同期 Store 経由での再現
    {
        let (_dir, store) = open_temp_store();
        store.put_repo("r1", &sample_repo("app")).unwrap();
        store
            .create_worktree_with_session("r1", "main", "s1", "/wt/main", 100)
            .unwrap();

        // last_seq = 0 のセッションを先に取得
        let mut stale_sess = store.get_session("r1", "s1").unwrap().unwrap();
        assert_eq!(stale_sess.last_seq, 0);

        // seq = 1 を追加
        let m1 = store
            .append_message(
                "r1",
                "s1",
                chat_msg(HistRole::User, "first", HistStatus::Complete, 110),
            )
            .unwrap();
        assert_eq!(m1.seq, 1);

        // 古いセッション（last_seq = 0）で他フィールドを更新しつつ put_session
        stale_sess.worktree_path = "/wt/main-moved".to_string();
        stale_sess.last_activity_at = 120;
        store.put_session("r1", "s1", &stale_sess).unwrap();

        // DB 内の last_seq は 1 のまま保持され、他フィールドは更新される
        let after = store.get_session("r1", "s1").unwrap().unwrap();
        assert_eq!(after.last_seq, 1);
        assert_eq!(after.worktree_path, "/wt/main-moved");
        assert_eq!(after.last_activity_at, 120);

        // 再度 append すると seq = 2 が振られ、seq = 1 が消えない
        let m2 = store
            .append_message(
                "r1",
                "s1",
                chat_msg(HistRole::User, "second", HistStatus::Complete, 130),
            )
            .unwrap();
        assert_eq!(m2.seq, 2);
        assert_eq!(
            store.get_message("s1", 1).unwrap().unwrap().content,
            "first"
        );
        assert_eq!(
            store.get_message("s1", 2).unwrap().unwrap().content,
            "second"
        );
    }

    // StoreHandle 経由での再現
    {
        let dir = TempDir::new().unwrap();
        let handle = StoreHandle::open(dir.path().join("remoru.redb"))
            .await
            .unwrap();
        handle
            .put_repo("r1".to_string(), sample_repo("app"))
            .await
            .unwrap();
        handle
            .create_worktree_with_session(
                "r1".to_string(),
                "main".to_string(),
                "s1".to_string(),
                "/wt/main".to_string(),
                100,
            )
            .await
            .unwrap();

        let mut stale = handle
            .get_session("r1".to_string(), "s1".to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stale.last_seq, 0);

        let m1 = handle
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(HistRole::User, "hello", HistStatus::Complete, 110),
            )
            .await
            .unwrap();
        assert_eq!(m1.seq, 1);

        stale.set_harness_session_id(HarnessKind::Pi, "pi-1");
        handle
            .put_session("r1".to_string(), "s1".to_string(), stale)
            .await
            .unwrap();

        let m2 = handle
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(HistRole::User, "world", HistStatus::Complete, 120),
            )
            .await
            .unwrap();
        assert_eq!(m2.seq, 2);
        assert_eq!(
            handle
                .get_message("s1".to_string(), 1)
                .await
                .unwrap()
                .unwrap()
                .content,
            "hello"
        );
    }
}

/// 指摘 2：`update_message` と `update_message_status` がシェル出力メタデータを巻き戻さないこと
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_message_preserves_shell_output_metadata_and_status_api() {
    let dir = TempDir::new().unwrap();
    let handle = StoreHandle::open(dir.path().join("remoru.redb"))
        .await
        .unwrap();
    handle
        .put_repo("r1".to_string(), sample_repo("app"))
        .await
        .unwrap();
    handle
        .create_worktree_with_session(
            "r1".to_string(),
            "main".to_string(),
            "s1".to_string(),
            "/wt/main".to_string(),
            10,
        )
        .await
        .unwrap();

    // シェルメッセージを作成し、追記前のスナップショットを保持する
    let initial = handle
        .append_message(
            "r1".to_string(),
            "s1".to_string(),
            shell_msg("yes", HistStatus::Running, 20),
        )
        .await
        .unwrap();
    assert_eq!(initial.output_bytes, Some(0));
    assert_eq!(initial.output_truncated, Some(false));

    // 160 チャンク超（162 チャンク）のシェル出力を追記する
    let chunk_count = SHELL_MAX_CHUNKS + 2;
    for i in 0..chunk_count {
        let data = vec![i as u8; SHELL_CHUNK_SIZE];
        handle
            .append_shell_output("s1".to_string(), initial.seq, data)
            .await
            .unwrap();
    }
    let expected_bytes = (chunk_count * SHELL_CHUNK_SIZE) as u64;

    // 追記前に取得していた古い MessageRecord の status / exit_code だけ変えて update_message
    let mut stale = initial.clone();
    stale.status = HistStatus::Complete;
    stale.exit_code = Some(0);
    handle
        .update_message("s1".to_string(), stale)
        .await
        .unwrap();

    // output_bytes・output_truncated は DB 内の値のまま保持されている
    let after_update = handle
        .get_message("s1".to_string(), initial.seq)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_update.status, HistStatus::Complete);
    assert_eq!(after_update.exit_code, Some(0));
    assert_eq!(after_update.output_bytes, Some(expected_bytes));
    assert_eq!(after_update.output_truncated, Some(true));

    // 専用 API update_message_status で status と exit_code だけを更新しても出力メタデータは保持される
    let updated = handle
        .update_message_status("s1".to_string(), initial.seq, HistStatus::Failed, Some(137))
        .await
        .unwrap();
    assert_eq!(updated.status, HistStatus::Failed);
    assert_eq!(updated.exit_code, Some(137));
    assert_eq!(updated.output_bytes, Some(expected_bytes));
    assert_eq!(updated.output_truncated, Some(true));

    // exit_code に None を渡すと既存 exit_code と出力メタデータを維持したまま status だけ更新される
    let updated2 = handle
        .update_message_status("s1".to_string(), initial.seq, HistStatus::Interrupted, None)
        .await
        .unwrap();
    assert_eq!(updated2.status, HistStatus::Interrupted);
    assert_eq!(updated2.exit_code, Some(137));
    assert_eq!(updated2.output_bytes, Some(expected_bytes));
    assert_eq!(updated2.output_truncated, Some(true));

    // 存在しないメッセージへの更新は NotFound
    let mut missing = initial;
    missing.seq = 999;
    assert!(matches!(
        handle.update_message("s1".to_string(), missing).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        handle
            .update_message_status("s1".to_string(), 999, HistStatus::Complete, None)
            .await,
        Err(StoreError::NotFound(_))
    ));
}

/// 指摘 3：`put_part`・`append_part`・`append_shell_output` が親メッセージ不在を NotFound で拒否し孤立データを作らないこと
#[test]
fn part_and_shell_output_reject_missing_or_deleted_parent_message() {
    let (_dir, store) = open_temp_store();
    store.put_repo("r1", &sample_repo("app")).unwrap();
    store
        .create_worktree_with_session("r1", "main", "s1", "/wt/main", 10)
        .unwrap();

    let text_part = Part::Text {
        text: "late chunk".to_string(),
    };

    // 親メッセージが無い状態での書き込みはすべて NotFound
    assert!(matches!(
        store.put_part("s1", 1, 0, &text_part),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.append_part("s1", 1, &text_part),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.append_shell_output("s1", 1, b"out"),
        Err(StoreError::NotFound(_))
    ));

    // メッセージを作ってからワークツリーを削除し、遅延書き込みを実行してもすべて NotFound
    let m1 = store
        .append_message(
            "r1",
            "s1",
            chat_msg(HistRole::Assistant, "", HistStatus::Running, 20),
        )
        .unwrap();
    let m2 = store
        .append_message("r1", "s1", shell_msg("echo hi", HistStatus::Running, 30))
        .unwrap();

    assert!(store.delete_worktree("r1", "main").unwrap());

    assert!(matches!(
        store.put_part("s1", m1.seq, 0, &text_part),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.append_part("s1", m1.seq, &text_part),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.append_shell_output("s1", m2.seq, b"late output"),
        Err(StoreError::NotFound(_))
    ));

    // 孤立パート・孤立チャンクが残っていないこと
    assert!(store.list_parts("s1", m1.seq).unwrap().is_empty());
    assert!(store.list_shell_chunks("s1", m2.seq).unwrap().is_empty());

    // リポジトリ削除後の遅延書き込みも同様に拒否されること
    store
        .create_worktree_with_session("r1", "feat", "s2", "/wt/feat", 40)
        .unwrap();
    let m3 = store
        .append_message(
            "r1",
            "s2",
            chat_msg(HistRole::Assistant, "", HistStatus::Running, 50),
        )
        .unwrap();
    assert!(store.delete_repo("r1").unwrap());

    assert!(matches!(
        store.put_part("s2", m3.seq, 0, &text_part),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.append_part("s2", m3.seq, &text_part),
        Err(StoreError::NotFound(_))
    ));
    assert!(store.list_parts("s2", m3.seq).unwrap().is_empty());
}

/// 指摘 4：`prune_journal` が途中欠番を作らず、`resync_journal` も途中・末尾の欠番を `SeqTooOld` で検知すること
#[test]
fn journal_prune_avoids_gaps_and_resync_detects_missing_seq() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("remoru.redb");
    let t: u64 = 1_700_000_000_000;

    // 1) 時刻が T, T-2ms, T の順で記録されたイベントを T + 7日 - 1ms で prune しても seq=2 だけ消えない
    let (e2, e3) = {
        let store = Store::open(&path).unwrap();
        let e1 = store
            .append_journal("repo.changed", serde_json::json!({"n": 1}), t)
            .unwrap();
        let e2 = store
            .append_journal("chat.done", serde_json::json!({"n": 2}), t - 2)
            .unwrap();
        let e3 = store
            .append_journal("shell.exit", serde_json::json!({"n": 3}), t)
            .unwrap();
        assert_eq!((e1.seq, e2.seq, e3.seq), (1, 2, 3));

        // seq=1 がまだ期限内（7日 - 1ms）なので先頭で停止し 0 件削除
        assert_eq!(
            store.prune_journal(t + JOURNAL_RETENTION_MS - 1).unwrap(),
            0
        );
        let remaining = store.list_journal().unwrap();
        assert_eq!(
            remaining.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(
            store.resync_journal(1).unwrap(),
            JournalResync::Events(vec![e2.clone(), e3.clone()])
        );
        (e2, e3)
    };

    // 2) 直接 DB から seq=2 を消して途中欠番を作り、resync_journal が SeqTooOld を返すことを検証
    {
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut table = txn.open_table(KV_TABLE).unwrap();
            table.remove(keys::journal_key(2).as_slice()).unwrap();
        }
        txn.commit().unwrap();
    }
    {
        let store = Store::open(&path).unwrap();
        // last_seq=1 は seq=2 が欠けているため SeqTooOld
        assert_eq!(
            store.resync_journal(1).unwrap(),
            JournalResync::SeqTooOld {
                current_seq: 3,
                oldest_available_seq: Some(1),
            }
        );
        // last_seq=0 も途中の seq=2 が欠けているため SeqTooOld
        assert_eq!(
            store.resync_journal(0).unwrap(),
            JournalResync::SeqTooOld {
                current_seq: 3,
                oldest_available_seq: Some(1),
            }
        );
        // last_seq=2 は必要なのが seq=3 だけで連続しているため成功
        assert_eq!(
            store.resync_journal(2).unwrap(),
            JournalResync::Events(vec![e3])
        );
        let _ = e2;
    }

    // 3) 末尾 seq=3 が欠けている場合も resync_journal が SeqTooOld を返すことを検証
    {
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut table = txn.open_table(KV_TABLE).unwrap();
            table.remove(keys::journal_key(3).as_slice()).unwrap();
        }
        txn.commit().unwrap();
    }
    {
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.resync_journal(0).unwrap(),
            JournalResync::SeqTooOld {
                current_seq: 3,
                oldest_available_seq: Some(1),
            }
        );
        assert_eq!(
            store.resync_journal(2).unwrap(),
            JournalResync::SeqTooOld {
                current_seq: 3,
                oldest_available_seq: Some(1),
            }
        );
    }
}

/// 指摘 5：パートの欠落フィールドが既定値で補完されて読み込めること
#[test]
fn part_missing_fields_fill_with_defaults() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("remoru.redb");
    {
        let _store = Store::open(&path).unwrap();
    }

    // 必須フィールドが欠けた旧形式・未知フィールド付き JSON を part キーへ直接書く
    {
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut table = txn.open_table(KV_TABLE).unwrap();
            table
                .insert(
                    keys::part_key("s1", 1, 0).unwrap().as_slice(),
                    br#"{"kind":"file_edit","path":"a","added":1}"#.as_slice(),
                )
                .unwrap();
            table
                .insert(
                    keys::part_key("s1", 1, 1).unwrap().as_slice(),
                    br#"{"kind":"tool","toolId":"t-1"}"#.as_slice(),
                )
                .unwrap();
            table
                .insert(
                    keys::part_key("s1", 1, 2).unwrap().as_slice(),
                    br#"{"kind":"text","unknownFutureField":123}"#.as_slice(),
                )
                .unwrap();
        }
        txn.commit().unwrap();
    }

    let store = Store::open(&path).unwrap();

    let p0 = store.get_part("s1", 1, 0).unwrap().unwrap();
    assert_eq!(
        p0,
        Part::FileEdit {
            path: "a".to_string(),
            added: 1,
            removed: 0,
        }
    );

    let p1 = store.get_part("s1", 1, 1).unwrap().unwrap();
    assert_eq!(
        p1,
        Part::Tool {
            tool_id: "t-1".to_string(),
            name: String::new(),
            summary: String::new(),
            state: ToolState::Done,
        }
    );

    let p2 = store.get_part("s1", 1, 2).unwrap().unwrap();
    assert_eq!(
        p2,
        Part::Text {
            text: String::new(),
        }
    );

    let all = store.list_parts("s1", 1).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].part, p0);
    assert_eq!(all[1].part, p1);
    assert_eq!(all[2].part, p2);
}

/// 指摘 6：同期 `Store` は `Clone` 不可であり、`StoreHandle` のクローン同士が単一書き込みタスクを共有すること
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_is_not_clone_and_handle_clones_share_single_writer() {
    struct CloneProbe<T>(std::marker::PhantomData<T>);
    trait NotCloneFallback {
        fn is_clone() -> bool {
            false
        }
    }
    impl<T> NotCloneFallback for CloneProbe<T> {}
    impl<T: Clone> CloneProbe<T> {
        fn is_clone() -> bool {
            true
        }
    }

    assert!(
        !CloneProbe::<Store>::is_clone(),
        "Store は Clone を実装してはならない"
    );
    assert!(
        CloneProbe::<StoreHandle>::is_clone(),
        "StoreHandle は Clone 可能であること"
    );

    let dir = TempDir::new().unwrap();
    let h1 = StoreHandle::open(dir.path().join("remoru.redb"))
        .await
        .unwrap();
    let h2 = h1.clone();

    let t1 = h1.writer_thread_id_for_test().await.unwrap();
    let t2 = h2.writer_thread_id_for_test().await.unwrap();
    assert_eq!(
        t1, t2,
        "クローンした StoreHandle は同一の書き込みタスクを共有すること"
    );
}

#[test]
fn create_worktree_rejects_session_id_in_use() {
    let (_dir, store) = open_temp_store();
    store.put_repo("r1", &sample_repo("one")).unwrap();
    store
        .create_worktree_with_session("r1", "a", "s1", "/wt/r1/a", 100)
        .unwrap();
    store
        .append_message(
            "r1",
            "s1",
            chat_msg(HistRole::User, "最初", HistStatus::Complete, 110),
        )
        .unwrap();

    // 同じセッション ID で別ブランチを作ると last_seq が戻るので拒否する
    let dup = store.create_worktree_with_session("r1", "b", "s1", "/wt/r1/b", 200);
    assert!(matches!(dup, Err(StoreError::SessionAlreadyExists(ref id)) if id == "s1"));
    assert!(store.get_worktree("r1", "b").unwrap().is_none());
    assert_eq!(store.get_session("r1", "s1").unwrap().unwrap().last_seq, 1);
}

// =============================================================================
// 壊れたレコードがあっても起動・一覧が止まらない
// =============================================================================

#[test]
fn corrupt_records_are_skipped_on_open_and_listing() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("remoru.redb");

    {
        let store = Store::open(&path).unwrap();
        store.put_repo("r1", &sample_repo("one")).unwrap();
        store.put_repo("r3", &sample_repo("three")).unwrap();
        store
            .create_worktree_with_session("r1", "main", "s1", "/wt/main", 10)
            .unwrap();
        store
            .append_message(
                "r1",
                "s1",
                chat_msg(HistRole::Assistant, "", HistStatus::Running, 20),
            )
            .unwrap();
    }

    // 壊れた JSON を msg・repo・wt・sess に直接書き込む
    {
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut table = txn.open_table(KV_TABLE).unwrap();
            for key in [
                keys::msg_key("s1", 99).unwrap(),
                keys::repo_key("r2").unwrap(),
                keys::wt_key("r1", "broken").unwrap(),
                keys::sess_key("r1", "s-broken").unwrap(),
            ] {
                table
                    .insert(key.as_slice(), b"{not json".as_slice())
                    .unwrap();
            }
        }
        txn.commit().unwrap();
    }

    // 起動できて、読める running は interrupted に直っている
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.get_message("s1", 1).unwrap().unwrap().status,
        HistStatus::Interrupted
    );

    // 一覧は壊れた 1 件だけを飛ばす
    let repos: Vec<String> = store
        .list_repos()
        .unwrap()
        .into_iter()
        .map(|e| e.repo_id)
        .collect();
    assert_eq!(repos, vec!["r1".to_string(), "r3".to_string()]);
    let wts: Vec<String> = store
        .list_worktrees("r1")
        .unwrap()
        .into_iter()
        .map(|e| e.branch)
        .collect();
    assert_eq!(wts, vec!["main".to_string()]);
    let sess: Vec<String> = store
        .list_sessions("r1")
        .unwrap()
        .into_iter()
        .map(|e| e.session_id)
        .collect();
    assert_eq!(sess, vec!["s1".to_string()]);
    assert_eq!(store.list_all_sessions().unwrap().len(), 1);
}

// =============================================================================
// 書き込み job の panic で書き込みタスクが止まらない
// =============================================================================

#[tokio::test]
async fn writer_survives_panicking_job_and_reports_error() {
    let dir = TempDir::new().unwrap();
    let handle = StoreHandle::open(dir.path().join("remoru.redb"))
        .await
        .unwrap();

    let before = handle.writer_thread_id_for_test().await.unwrap();
    let res: Result<(), StoreError> = handle
        .write_for_test(|_| -> Result<(), StoreError> { panic!("boom") })
        .await;
    assert!(
        matches!(res, Err(StoreError::Panicked(ref m)) if m.contains("boom")),
        "panic は Panicked として返ること: {res:?}"
    );

    // 以後の書き込みも同じ書き込みタスクで通る
    handle
        .put_repo("r1".to_string(), sample_repo("one"))
        .await
        .unwrap();
    assert!(handle.get_repo("r1".to_string()).await.unwrap().is_some());
    let after = handle.writer_thread_id_for_test().await.unwrap();
    assert_eq!(before, after);
}

// =============================================================================
// 巻き戻し（rewind）
// =============================================================================

#[test]
fn rewind_deletes_messages_parts_shouts_and_clears_harness_sessions() {
    let (_dir, store) = open_temp_store();
    store.put_repo("r1", &sample_repo("app")).unwrap();
    store
        .create_worktree_with_session("r1", "main", "s1", "/tmp/app", 100)
        .unwrap();
    store
        .create_worktree_with_session("r1", "other", "s2", "/tmp/app-other", 100)
        .unwrap();

    // 複数ハーネスの会話 ID を記録
    store
        .set_harness_session("r1", "s1", HarnessKind::Pi, "pi-conv-1")
        .unwrap();
    store
        .set_harness_session("r1", "s1", HarnessKind::ClaudeCode, "cc-conv-1")
        .unwrap();
    store
        .set_harness_session("r1", "s2", HarnessKind::Pi, "pi-other")
        .unwrap();

    // s1 に seq 1..=6 を作る（チャット＋パート＋シェル出力）
    let m1 = store
        .append_message(
            "r1",
            "s1",
            chat_msg(HistRole::User, "first", HistStatus::Complete, 101),
        )
        .unwrap();
    let m2 = store
        .append_message(
            "r1",
            "s1",
            chat_msg(HistRole::Assistant, "", HistStatus::Complete, 102),
        )
        .unwrap();
    store
        .append_part(
            "s1",
            m2.seq,
            &Part::Text {
                text: "reply-1".to_string(),
            },
        )
        .unwrap();
    let m3 = store
        .append_message(
            "r1",
            "s1",
            shell_msg("echo keep", HistStatus::Complete, 103),
        )
        .unwrap();
    store
        .append_shell_output("s1", m3.seq, b"keep-output\n")
        .unwrap();

    let m4 = store
        .append_message(
            "r1",
            "s1",
            chat_msg(HistRole::User, "second", HistStatus::Complete, 104),
        )
        .unwrap();
    let m5 = store
        .append_message(
            "r1",
            "s1",
            chat_msg(HistRole::Assistant, "", HistStatus::Complete, 105),
        )
        .unwrap();
    store
        .append_part(
            "s1",
            m5.seq,
            &Part::Text {
                text: "reply-2".to_string(),
            },
        )
        .unwrap();
    let m6 = store
        .append_message(
            "r1",
            "s1",
            shell_msg("echo drop", HistStatus::Complete, 106),
        )
        .unwrap();
    store
        .append_shell_output("s1", m6.seq, b"drop-output\n")
        .unwrap();

    // 別セッション s2 にもメッセージを作る（巻き戻しの影響を受けないこと）
    let s2_m1 = store
        .append_message(
            "r1",
            "s2",
            chat_msg(HistRole::User, "other-1", HistStatus::Complete, 107),
        )
        .unwrap();

    assert_eq!(
        (m1.seq, m2.seq, m3.seq, m4.seq, m5.seq, m6.seq),
        (1, 2, 3, 4, 5, 6)
    );

    // seq=4 から巻き戻し＋新メッセージ追記を 1 トランザクションで実行
    let (new_user, new_asst, new_gen) = store
        .rewind_and_append_chat_messages(
            "r1",
            "s1",
            4,
            chat_msg(HistRole::User, "second-edited", HistStatus::Complete, 200),
            chat_msg(HistRole::Assistant, "", HistStatus::Running, 201),
        )
        .unwrap();

    // last_seq は戻らず 7, 8 が振られる（4, 5, 6 は欠番）、世代も 1 に進む
    assert_eq!(new_user.seq, 7);
    assert_eq!(new_asst.seq, 8);
    assert_eq!(new_gen, 1);
    let sess = store.get_session("r1", "s1").unwrap().unwrap();
    assert_eq!(sess.last_seq, 8);
    assert_eq!(sess.rewind_generation, 1);
    assert!(
        sess.harness_sessions.is_empty(),
        "巻き戻し後は harness_sessions がすべてクリアされるべき"
    );

    // 旧世代 (0) からの SessionId 保存は拒否され、harness_sessions が復活しない
    let stale_written = store
        .set_harness_session_if_generation("r1", "s1", HarnessKind::Pi, "pi-stale", 0)
        .unwrap();
    assert!(
        !stale_written,
        "旧世代からの set_harness_session_if_generation は無視されるべき"
    );
    let sess_after_stale = store.get_session("r1", "s1").unwrap().unwrap();
    assert!(
        sess_after_stale.harness_sessions.is_empty(),
        "旧世代の書き込みで harness_sessions が復活してはならない"
    );

    // 新世代 (1) からの SessionId 保存は受け付けられる
    let fresh_written = store
        .set_harness_session_if_generation("r1", "s1", HarnessKind::Pi, "pi-fresh", new_gen)
        .unwrap();
    assert!(fresh_written);
    let sess_after_fresh = store.get_session("r1", "s1").unwrap().unwrap();
    assert_eq!(
        sess_after_fresh.harness_session_id(HarnessKind::Pi),
        Some("pi-fresh")
    );

    // 1..=3 の msg/part/shout は残る
    assert!(store.get_message("s1", 1).unwrap().is_some());
    assert!(store.get_message("s1", 2).unwrap().is_some());
    assert_eq!(store.list_parts("s1", 2).unwrap().len(), 1);
    assert!(store.get_message("s1", 3).unwrap().is_some());
    assert_eq!(store.read_shell_output("s1", 3).unwrap(), b"keep-output\n");

    // 4..=6 の msg/part/shout は物理削除されている
    for deleted_seq in [4, 5, 6] {
        assert!(store.get_message("s1", deleted_seq).unwrap().is_none());
        assert!(store.list_parts("s1", deleted_seq).unwrap().is_empty());
        assert!(
            store
                .list_shell_chunks("s1", deleted_seq)
                .unwrap()
                .is_empty()
        );
    }

    // 欠番があっても list_messages_latest / list_messages_before が正しく動く
    let latest = store.list_messages_latest("s1", 10).unwrap();
    let seqs: Vec<u64> = latest.messages.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3, 7, 8]);
    assert_eq!(latest.oldest_seq, Some(1));
    assert!(!latest.has_more);

    let before_7 = store.list_messages_before("s1", 7, 2).unwrap();
    let before_seqs: Vec<u64> = before_7.messages.iter().map(|m| m.seq).collect();
    assert_eq!(before_seqs, vec![2, 3]);
    assert_eq!(before_7.oldest_seq, Some(2));
    assert!(before_7.has_more);

    // 別セッション s2 は影響を受けない
    assert!(store.get_message("s2", s2_m1.seq).unwrap().is_some());
    let s2_sess = store.get_session("r1", "s2").unwrap().unwrap();
    assert_eq!(
        s2_sess.harness_session_id(HarnessKind::Pi),
        Some("pi-other")
    );

    // 存在しない seq は NotFound
    let err = store
        .rewind_and_append_chat_messages(
            "r1",
            "s1",
            99,
            chat_msg(HistRole::User, "x", HistStatus::Complete, 300),
            chat_msg(HistRole::Assistant, "", HistStatus::Running, 301),
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::NotFound(_)));
}

#[test]
fn schema_migration_runs_in_transaction_and_checks_versions() {
    use super::{KV_TABLE, apply_schema_migrations};
    use redb::ReadableTable;
    let dir = tempfile::TempDir::new().unwrap();
    let db = redb::Database::create(dir.path().join("migration.redb")).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut table = tx.open_table(KV_TABLE).unwrap();
        table
            .insert(b"meta/schema_version".as_slice(), b"0".as_slice())
            .unwrap();
        fn migrate(table: &mut redb::Table<'_, &[u8], &[u8]>) -> super::error::Result<()> {
            table.insert(b"cfg/migrated".as_slice(), b"true".as_slice())?;
            Ok(())
        }
        apply_schema_migrations(&mut table, 1, &[(0, migrate)]).unwrap();
        assert_eq!(
            table
                .get(b"meta/schema_version".as_slice())
                .unwrap()
                .unwrap()
                .value(),
            b"1"
        );
        assert!(table.get(b"cfg/migrated".as_slice()).unwrap().is_some());
        assert!(apply_schema_migrations(&mut table, 1, &[]).is_ok());
        assert!(
            apply_schema_migrations(&mut table, 3, &[])
                .unwrap_err()
                .to_string()
                .contains("dump")
        );
        assert!(
            apply_schema_migrations(&mut table, 0, &[])
                .unwrap_err()
                .to_string()
                .contains("新しい remoru")
        );
    }
    tx.commit().unwrap();
}

#[test]
fn dump_includes_raw_keys_and_corrupt_values() {
    use base64::Engine;
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("dump.redb")).unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut table = tx.open_table(super::KV_TABLE).unwrap();
        table
            .insert(b"cfg/broken".as_slice(), b"not json".as_slice())
            .unwrap();
    }
    tx.commit().unwrap();
    let lines = m_dump(&store.db).unwrap();
    let rows: Vec<serde_json::Value> = lines
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    let row = rows.iter().find(|r| r["key"] == "cfg/broken").unwrap();
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(row["raw_key"].as_str().unwrap())
            .unwrap(),
        b"cfg/broken"
    );
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(row["bytes"].as_str().unwrap())
            .unwrap(),
        b"not json"
    );
}

#[test]
fn maintenance_verify_detects_dangling_and_corrupt_records() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("verify.redb")).unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut table = tx.open_table(super::KV_TABLE).unwrap();
        table
            .insert(b"cfg/bad".as_slice(), b"{".as_slice())
            .unwrap();
        table
            .insert(b"cfg/also_bad".as_slice(), b"{".as_slice())
            .unwrap();
        table
            .insert(
                b"wt/missing/main".as_slice(),
                br#"{"session_id":"gone"}"#.as_slice(),
            )
            .unwrap();
        table
            .insert(
                super::keys::msg_key("gone", 1).unwrap().as_slice(),
                b"{}".as_slice(),
            )
            .unwrap();
        table
            .insert(
                super::keys::part_key("gone", 2, 0).unwrap().as_slice(),
                b"{}".as_slice(),
            )
            .unwrap();
        table
            .insert(
                super::keys::shout_key("gone", 2, 0).unwrap().as_slice(),
                b"output".as_slice(),
            )
            .unwrap();
    }
    tx.commit().unwrap();
    let problems = m_verify(&store.db).unwrap();
    assert!(problems.len() >= 6, "{problems:?}");
}

#[test]
fn maintenance_export_sanitizes_and_includes_content() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("export.redb")).unwrap();
    store
        .put_repo(
            "repo",
            &super::model::RepoRecord {
                name: "repo/name".into(),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .put_session(
            "repo",
            "session",
            &super::model::SessionRecord {
                branch: "feature/a".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let files = m_export(&store.db).unwrap();
    assert_eq!(files.len(), 1);
    assert!(files[0].0.contains("repo_name"));
    assert!(files[0].0.contains("feature_a"));
    assert!(files[0].1.contains("feature/a"));
}

#[test]
fn admin_handler_returns_dump() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("admin.redb")).unwrap();
    assert!(m_dump(&store.db).unwrap().contains("meta/schema_version"));
}

#[test]
fn maintenance_export_parts_shell_and_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("export-content.redb")).unwrap();
    store
        .put_repo(
            "r",
            &super::model::RepoRecord {
                name: "repo".into(),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .put_session(
            "r",
            "s",
            &super::model::SessionRecord {
                branch: "a/b".into(),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .put_session(
            "r",
            "t",
            &super::model::SessionRecord {
                branch: "a_b".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        for (k, v) in [
            (
                super::keys::msg_key("s", 1).unwrap(),
                br#"{"role":"assistant","kind":"chat","status":"complete","model":"model"}"#
                    .to_vec(),
            ),
            (
                super::keys::part_key("s", 1, 0).unwrap(),
                br#"{"kind":"text","text":"hello"}"#.to_vec(),
            ),
            (
                super::keys::part_key("s", 1, 1).unwrap(),
                br#"{"kind":"tool","name":"search","summary":"found"}"#.to_vec(),
            ),
            (
                super::keys::part_key("s", 1, 2).unwrap(),
                br#"{"kind":"file_edit","path":"a.rs","added":3,"removed":2}"#.to_vec(),
            ),
            (
                super::keys::msg_key("s", 2).unwrap(),
                br#"{"kind":"shell","content":"ls","output_truncated":true}"#.to_vec(),
            ),
            (
                super::keys::shout_key("s", 2, 0).unwrap(),
                b"shell output".to_vec(),
            ),
        ] {
            t.insert(k.as_slice(), v.as_slice()).unwrap();
        }
    }
    tx.commit().unwrap();
    let files = m_export(&store.db).unwrap();
    assert_eq!(files.len(), 2);
    assert_ne!(files[0].0, files[1].0);
    let text = files
        .iter()
        .find(|(_, v)| v.contains("hello"))
        .unwrap()
        .1
        .as_str();
    for expected in [
        "hello",
        "search: found",
        "a.rs +3 -2",
        "ls",
        "shell output",
        "古い出力は消えています",
        "model",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
}

#[test]
fn maintenance_verify_clean_and_chunk_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("verify-chunks.redb")).unwrap();
    assert!(m_verify(&store.db).unwrap().is_empty());
    store.put_repo("r", &Default::default()).unwrap();
    store
        .put_session(
            "r",
            "s",
            &super::model::SessionRecord {
                last_seq: 1,
                ..Default::default()
            },
        )
        .unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        t.insert(
            super::keys::msg_key("s", 1).unwrap().as_slice(),
            br#"{"output_bytes":4,"output_truncated":false}"#.as_slice(),
        )
        .unwrap();
        t.insert(
            super::keys::shout_key("s", 1, 0).unwrap().as_slice(),
            b"test".as_slice(),
        )
        .unwrap();
    }
    tx.commit().unwrap();
    assert!(m_verify(&store.db).unwrap().is_empty());
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        t.insert(
            super::keys::shout_key("s", 1, 2).unwrap().as_slice(),
            b"x".as_slice(),
        )
        .unwrap();
    }
    tx.commit().unwrap();
    assert!(
        m_verify(&store.db)
            .unwrap()
            .iter()
            .any(|s| s.contains("出力チャンク"))
    );
}

// docs/design/04_data.md「キー」「メッセージ」の各不整合を独立して検査する。
fn verify_case(change: impl FnOnce(&mut redb::Table<&[u8], &[u8]>), expected: &str) {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("case.redb")).unwrap();
    store.put_repo("r", &Default::default()).unwrap();
    store
        .put_session(
            "r",
            "s",
            &super::model::SessionRecord {
                last_seq: 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(m_verify(&store.db).unwrap().is_empty());
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        change(&mut t);
    }
    tx.commit().unwrap();
    let problems = m_verify(&store.db).unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains(expected), "{problems:?}");
}
macro_rules! verify_test {
    ($name:ident, $expected:literal, |$t:ident| $body:block) => {
        #[test]
        fn $name() {
            verify_case(|$t| $body, $expected);
        }
    };
}
verify_test!(verify_bad_json, "JSON", |t| {
    t.insert(b"cfg/bad".as_slice(), b"{".as_slice()).unwrap();
});
verify_test!(verify_wt_missing_repo, "repo", |t| {
    t.insert(b"wt/missing/main".as_slice(), b"{}".as_slice())
        .unwrap();
});
verify_test!(verify_sess_missing_repo, "repo", |t| {
    t.insert(b"sess/missing/x".as_slice(), b"{}".as_slice())
        .unwrap();
});
verify_test!(verify_wt_missing_session, "sess", |t| {
    t.insert(
        b"wt/r/main".as_slice(),
        br#"{"session_id":"missing"}"#.as_slice(),
    )
    .unwrap();
});
verify_test!(verify_msg_missing_session, "sess", |t| {
    t.insert(
        super::keys::msg_key("missing", 1).unwrap().as_slice(),
        b"{}".as_slice(),
    )
    .unwrap();
});
verify_test!(verify_part_missing_session, "sess", |t| {
    t.insert(
        super::keys::part_key("missing", 1, 0).unwrap().as_slice(),
        br#"{"kind":"text","text":""}"#.as_slice(),
    )
    .unwrap();
});
verify_test!(verify_shout_missing_session, "sess", |t| {
    t.insert(
        super::keys::shout_key("missing", 1, 0).unwrap().as_slice(),
        b"x".as_slice(),
    )
    .unwrap();
});
verify_test!(verify_part_missing_msg, "msg", |t| {
    t.insert(
        super::keys::part_key("s", 1, 0).unwrap().as_slice(),
        br#"{"kind":"text","text":""}"#.as_slice(),
    )
    .unwrap();
});
verify_test!(verify_shout_missing_msg, "msg", |t| {
    t.insert(
        super::keys::shout_key("s", 1, 0).unwrap().as_slice(),
        b"x".as_slice(),
    )
    .unwrap();
});
verify_test!(verify_seq_above_last, "last_seq", |t| {
    t.insert(
        super::keys::msg_key("s", 2).unwrap().as_slice(),
        b"{}".as_slice(),
    )
    .unwrap();
});
verify_test!(verify_schema_missing, "schema_version", |t| {
    t.remove(super::keys::KEY_SCHEMA_VERSION).unwrap();
});
verify_test!(verify_schema_invalid, "schema_version", |t| {
    t.insert(super::keys::KEY_SCHEMA_VERSION, b"null".as_slice())
        .unwrap();
});

fn verify_chunks_case(chunks: &[(u64, usize)], total: usize, truncated: bool) {
    verify_case(
        |t| {
            let msg = format!("{{\"output_bytes\":{total},\"output_truncated\":{truncated}}}");
            t.insert(
                super::keys::msg_key("s", 1).unwrap().as_slice(),
                msg.as_bytes(),
            )
            .unwrap();
            for &(n, len) in chunks {
                t.insert(
                    super::keys::shout_key("s", 1, n).unwrap().as_slice(),
                    vec![b'x'; len].as_slice(),
                )
                .unwrap();
            }
        },
        "出力チャンク",
    );
}
#[test]
fn verify_chunk_gap() {
    verify_chunks_case(&[(0, 65536), (2, 1)], 65537, false);
}
#[test]
fn verify_chunk_short_middle() {
    verify_chunks_case(&[(0, 1), (1, 1)], 2, false);
}
#[test]
fn verify_too_many_chunks() {
    verify_chunks_case(
        &(0..161).map(|n| (n, 65536)).collect::<Vec<_>>(),
        161 * 65536,
        false,
    );
}
#[test]
fn verify_truncated_mismatch() {
    verify_chunks_case(&[(0, 1)], 1, true);
}

#[test]
fn dump_round_trips_all_raw_keys_and_values() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use redb::{ReadableDatabase, ReadableTable};
    let dir = tempfile::tempdir().unwrap();
    let source = super::Store::open(dir.path().join("source.redb")).unwrap();
    let tx = source.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        let entries = [
            (
                super::keys::msg_key("s", 1).unwrap(),
                br#"{ "content": "hi" }"#.to_vec(),
            ),
            (
                super::keys::part_key("s", 1, 0).unwrap(),
                br#"{"text":"hi"}"#.to_vec(),
            ),
            (super::keys::shout_key("s", 1, 0).unwrap(), vec![0, 255, 10]),
            (super::keys::journal_key(5), b"42".to_vec()),
            (b"cfg/test".to_vec(), b"true".to_vec()),
            (b"cfg/broken".to_vec(), b"{bad".to_vec()),
            (b"meta/journal_seq".to_vec(), b"5".to_vec()),
        ];
        for (k, v) in entries {
            t.insert(k.as_slice(), v.as_slice()).unwrap();
        }
    }
    tx.commit().unwrap();
    let dump = m_dump(&source.db).unwrap();
    let target = super::Store::open(dir.path().join("target.redb")).unwrap();
    let tx = target.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        for line in dump.lines() {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let key = STANDARD.decode(row["raw_key"].as_str().unwrap()).unwrap();
            let value = if let Some(bytes) = row.get("bytes") {
                STANDARD.decode(bytes.as_str().unwrap()).unwrap()
            } else {
                serde_json::to_vec(&row["value"]).unwrap()
            };
            t.insert(key.as_slice(), value.as_slice()).unwrap();
        }
    }
    tx.commit().unwrap();
    let read = |db: &redb::Database| {
        let tx = db.begin_read().unwrap();
        let t = tx.open_table(super::KV_TABLE).unwrap();
        t.iter()
            .unwrap()
            .map(|r| {
                let (k, v) = r.unwrap();
                (k.value().to_vec(), v.value().to_vec())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(read(&source.db), read(&target.db));
}

verify_test!(verify_schema_bad_json, "schema_version", |t| {
    t.insert(super::keys::KEY_SCHEMA_VERSION, b"{".as_slice())
        .unwrap();
});

#[test]
fn maintenance_verify_missing_output_bytes_with_chunks() {
    verify_case(
        |t| {
            t.insert(
                super::keys::msg_key("s", 1).unwrap().as_slice(),
                br#"{"kind":"shell"}"#.as_slice(),
            )
            .unwrap();
            t.insert(
                super::keys::shout_key("s", 1, 0).unwrap().as_slice(),
                b"x".as_slice(),
            )
            .unwrap();
            t.insert(
                super::keys::shout_key("s", 1, 2).unwrap().as_slice(),
                b"x".as_slice(),
            )
            .unwrap();
        },
        "出力チャンク",
    );
}

#[test]
fn maintenance_verify_typed_worktree() {
    verify_case(
        |t| {
            t.insert(b"wt/r/main".as_slice(), br#"{"session_id":123}"#.as_slice())
                .unwrap();
        },
        "レコード",
    );
}

#[test]
fn maintenance_verify_typed_repo() {
    verify_case(
        |t| {
            t.insert(b"repo/invalid".as_slice(), b"null".as_slice())
                .unwrap();
        },
        "レコード",
    );
}

#[test]
fn maintenance_export_split_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("utf8.redb")).unwrap();
    store.put_repo("r", &Default::default()).unwrap();
    store.put_session("r", "s", &Default::default()).unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        t.insert(
            super::keys::msg_key("s", 1).unwrap().as_slice(),
            br#"{"kind":"shell"}"#.as_slice(),
        )
        .unwrap();
        let mut first = vec![b'a'; 65535];
        first.push(0xe3);
        t.insert(
            super::keys::shout_key("s", 1, 0).unwrap().as_slice(),
            first.as_slice(),
        )
        .unwrap();
        t.insert(
            super::keys::shout_key("s", 1, 1).unwrap().as_slice(),
            [0x81, 0x82].as_slice(),
        )
        .unwrap();
    }
    tx.commit().unwrap();
    let files = m_export(&store.db).unwrap();
    assert!(files[0].1.contains('あ'));
}

#[test]
fn maintenance_verify_typed_journal() {
    verify_case(
        |t| {
            t.insert(
                super::keys::journal_key(1).as_slice(),
                br#"{"created_at":"x"}"#.as_slice(),
            )
            .unwrap();
        },
        "レコード",
    );
}

#[test]
fn maintenance_verify_typed_journal_seq() {
    verify_case(
        |t| {
            t.insert(b"meta/journal_seq".as_slice(), br#""one""#.as_slice())
                .unwrap();
        },
        "journal_seq",
    );
}

#[test]
fn maintenance_verify_typed_cfg() {
    verify_case(
        |t| {
            t.insert(b"cfg/install_done".as_slice(), br#""yes""#.as_slice())
                .unwrap();
        },
        "cfg/install_done",
    );
    verify_case(
        |t| {
            t.insert(b"cfg/repos_root".as_slice(), b"5".as_slice())
                .unwrap();
        },
        "cfg/repos_root",
    );
    verify_case(
        |t| {
            t.insert(b"cfg/default_harness".as_slice(), br#""nope""#.as_slice())
                .unwrap();
        },
        "cfg/default_harness",
    );
}

#[test]
fn maintenance_verify_accepts_valid_journal_cfg_and_unknown_cfg() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("ok.redb")).unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        t.insert(
            b"journal/1".as_slice(),
            br#"{"event_type":"x","created_at":1}"#.as_slice(),
        )
        .unwrap();
        t.insert(b"meta/journal_seq".as_slice(), b"1".as_slice())
            .unwrap();
        t.insert(b"cfg/repos_root".as_slice(), br#""/r""#.as_slice())
            .unwrap();
        t.insert(b"cfg/repos_root_x".as_slice(), b"[1]".as_slice())
            .unwrap();
        t.insert(b"cfg/install_done".as_slice(), b"true".as_slice())
            .unwrap();
        t.insert(b"cfg/default_harness".as_slice(), br#""pi""#.as_slice())
            .unwrap();
    }
    tx.commit().unwrap();
    assert_eq!(m_verify(&store.db).unwrap(), Vec::<String>::new());
}

#[test]
fn maintenance_export_is_not_quadratic() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("q.redb")).unwrap();
    store.put_repo("r", &Default::default()).unwrap();
    store.put_session("r", "s", &Default::default()).unwrap();
    let n = 4000u64;
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        for seq in 1..=n {
            t.insert(
                super::keys::msg_key("s", seq).unwrap().as_slice(),
                br#"{"kind":"shell"}"#.as_slice(),
            )
            .unwrap();
            t.insert(
                super::keys::shout_key("s", seq, 0).unwrap().as_slice(),
                b"x".as_slice(),
            )
            .unwrap();
        }
    }
    tx.commit().unwrap();
    let start = std::time::Instant::now();
    let files = m_export(&store.db).unwrap();
    let elapsed = start.elapsed();
    eprintln!("export elapsed {elapsed:?}");
    assert_eq!(files.len(), 1);
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "{elapsed:?}"
    );
}

fn m_frames(db: &redb::Database, cmd: &str) -> super::error::Result<Vec<super::Frame>> {
    super::maintenance::collect(db, cmd)
}

fn m_dump(db: &redb::Database) -> super::error::Result<String> {
    Ok(m_frames(db, "dump")?
        .into_iter()
        .filter_map(|f| match f {
            super::Frame::Dump { line } => Some(line),
            _ => None,
        })
        .collect())
}

fn m_verify(db: &redb::Database) -> super::error::Result<Vec<String>> {
    Ok(m_frames(db, "verify")?
        .into_iter()
        .filter_map(|f| match f {
            super::Frame::Problem { message } => Some(message),
            _ => None,
        })
        .collect())
}

fn m_export(db: &redb::Database) -> super::error::Result<Vec<(String, String)>> {
    let mut files = Vec::new();
    for f in m_frames(db, "export")? {
        match f {
            super::Frame::FileStart { path } => files.push((path, String::new())),
            super::Frame::FileData { data } => files.last_mut().unwrap().1.push_str(&data),
            _ => {}
        }
    }
    Ok(files)
}

#[test]
fn maintenance_frames_end_with_done_and_unknown_command_errors() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("f.redb")).unwrap();
    for cmd in ["dump", "verify", "export"] {
        assert_eq!(
            m_frames(&store.db, cmd).unwrap().last(),
            Some(&super::Frame::Done)
        );
    }
    assert!(m_frames(&store.db, "nope").is_err());
}

#[test]
fn dump_sends_one_frame_per_record_before_finishing() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("d.redb")).unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        for i in 0..50u64 {
            t.insert(
                super::keys::shout_key("s", 1, i).unwrap().as_slice(),
                b"x".as_slice(),
            )
            .unwrap();
        }
    }
    tx.commit().unwrap();
    // 1 件目を受けた時点で、残りはまだ生成されていない（sink が 1 件ごとに呼ばれる）。
    let mut seen = 0;
    let err = super::maintenance::run(&store.db, "dump", &mut |f| {
        if let super::Frame::Dump { line } = f {
            assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
            seen += 1;
            if seen == 1 {
                return Err(super::error::StoreError::Output("stop".into()));
            }
        }
        Ok(())
    });
    assert!(err.is_err());
    assert_eq!(seen, 1, "1 件目の後で生成が止まる");
}

#[test]
fn export_sends_one_file_per_frame_and_scans_by_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("e.redb")).unwrap();
    store.put_repo("r", &Default::default()).unwrap();
    for s in ["a", "b", "c"] {
        store
            .put_session(
                "r",
                s,
                &super::model::SessionRecord {
                    branch: s.into(),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let mut files = 0;
    let _ = super::maintenance::run(&store.db, "export", &mut |f| {
        if matches!(f, super::Frame::FileEnd) {
            files += 1;
            if files == 1 {
                return Err(super::error::StoreError::Output("stop".into()));
            }
        }
        Ok(())
    });
    assert_eq!(files, 1, "1 ファイル目の後で止まる");
}

#[test]
fn export_range_scans_stay_linear_in_messages() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("l.redb")).unwrap();
    store.put_repo("r", &Default::default()).unwrap();
    store.put_session("r", "s", &Default::default()).unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        for seq in 1..=100u64 {
            t.insert(
                super::keys::msg_key("s", seq).unwrap().as_slice(),
                br#"{"kind":"shell"}"#.as_slice(),
            )
            .unwrap();
        }
    }
    tx.commit().unwrap();
    super::maintenance::SCANS.with(|c| c.set(0));
    m_export(&store.db).unwrap();
    let scans = super::maintenance::SCANS.with(|c| c.get());
    // sess 1 + msg 1 + (part + shout) × 100 メッセージ
    assert_eq!(scans, 1 + 1 + 2 * 100);
}

#[test]
fn maintenance_verify_truncated_without_bytes_or_chunks() {
    verify_case(
        |t| {
            t.insert(
                super::keys::msg_key("s", 1).unwrap().as_slice(),
                br#"{"kind":"shell","output_truncated":true}"#.as_slice(),
            )
            .unwrap();
        },
        "出力チャンク",
    );
}

#[test]
fn export_frames_stay_small_for_a_huge_thread() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("h.redb")).unwrap();
    store.put_repo("r", &Default::default()).unwrap();
    store.put_session("r", "s", &Default::default()).unwrap();
    let chunk = super::model::SHELL_CHUNK_SIZE;
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        for seq in 1..=3u64 {
            t.insert(
                super::keys::msg_key("s", seq).unwrap().as_slice(),
                br#"{"kind":"shell"}"#.as_slice(),
            )
            .unwrap();
            for no in 0..super::model::SHELL_MAX_CHUNKS as u64 {
                // 3 バイト文字を敷き詰め、チャンクの切れ目で文字が割れるようにする
                let mut body = "あ".repeat(chunk / 3).into_bytes();
                body.extend_from_slice(&"あ".as_bytes()[..chunk - body.len()]);
                t.insert(
                    super::keys::shout_key("s", seq, no).unwrap().as_slice(),
                    body.as_slice(),
                )
                .unwrap();
            }
        }
    }
    tx.commit().unwrap();
    let mut max = 0;
    let mut frames = 0;
    let mut total = 0;
    let mut text = String::new();
    super::maintenance::run(&store.db, "export", &mut |f| {
        frames += 1;
        if let super::Frame::FileData { data } = f {
            max = max.max(data.len());
            total += data.len();
            if text.len() < 1000 {
                text.push_str(&data);
            }
        }
        Ok(())
    })
    .unwrap();
    assert!(max <= super::maintenance::FILE_DATA_MAX, "{max}");
    assert!(frames > 100);
    assert!(total > 3 * 160 * chunk * 9 / 10);
    assert!(!text.contains('\u{fffd}'), "切れ目で文字が壊れた");
}

#[test]
fn export_utf8_carry_does_not_cross_messages() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("x.redb")).unwrap();
    store.put_repo("r", &Default::default()).unwrap();
    store.put_session("r", "s", &Default::default()).unwrap();
    let tx = store.db.begin_write().unwrap();
    {
        let mut t = tx.open_table(super::KV_TABLE).unwrap();
        for (seq, bytes) in [(1u64, [0xe3u8, 0x81].as_slice()), (2, [0x82u8].as_slice())] {
            t.insert(
                super::keys::msg_key("s", seq).unwrap().as_slice(),
                br#"{"kind":"shell"}"#.as_slice(),
            )
            .unwrap();
            t.insert(
                super::keys::shout_key("s", seq, 0).unwrap().as_slice(),
                bytes,
            )
            .unwrap();
        }
    }
    tx.commit().unwrap();
    let files = m_export(&store.db).unwrap();
    assert!(
        !files[0].1.contains('あ'),
        "別メッセージのバイトがつながった"
    );
    assert!(files[0].1.contains('\u{fffd}'));
}

#[test]
fn verify_empty_trailing_chunk() {
    verify_chunks_case(&[(0, 65536), (1, 0)], 65536, false);
}

#[test]
fn verify_empty_chunk_with_zero_output() {
    verify_chunks_case(&[(0, 0)], 0, false);
}

fn export_paths_for(repo_name: &str, branches: &[String]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let store = super::Store::open(dir.path().join("n.redb")).unwrap();
    store
        .put_repo(
            "r",
            &super::model::RepoRecord {
                name: repo_name.into(),
                ..Default::default()
            },
        )
        .unwrap();
    for (i, b) in branches.iter().enumerate() {
        store
            .put_session(
                "r",
                &format!("s{i}"),
                &super::model::SessionRecord {
                    branch: b.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    m_export(&store.db)
        .unwrap()
        .into_iter()
        .map(|f| f.0)
        .collect()
}

fn assert_names_fit(paths: &[String]) {
    for p in paths {
        for seg in p.split('/') {
            assert!(
                !seg.is_empty() && seg.len() <= 255,
                "{} bytes: {seg}",
                seg.len()
            );
        }
        // 保存時の一時名や衝突回避の接尾辞（-数字）を足しても収まる余裕がある
        assert!(p.rsplit('/').next().unwrap().len() <= 255 - 12 + 3);
    }
}

#[test]
fn export_long_hierarchical_branch_name_fits_file_name_limit() {
    let b = format!("{}/{}", "a".repeat(130), "b".repeat(130));
    let paths = export_paths_for("repo", &[b]);
    assert_names_fit(&paths);
}

#[test]
fn export_long_repo_name_fits_directory_limit() {
    let paths = export_paths_for(&"r".repeat(400), &["main".into()]);
    assert_names_fit(&paths);
}

#[test]
fn export_truncated_names_that_collide_stay_distinct() {
    let base = "x".repeat(300);
    let paths = export_paths_for("repo", &[format!("{base}1"), format!("{base}2")]);
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    assert_names_fit(&paths);
}

#[test]
fn export_truncation_respects_multibyte_boundaries() {
    for n in [84, 85, 86, 100] {
        let b = "あ".repeat(n);
        let paths = export_paths_for(&"い".repeat(n), &[b]);
        assert_names_fit(&paths);
    }
    // 4 バイト文字でも境界で切れる
    assert_names_fit(&export_paths_for("repo", &["😀".repeat(100)]));
}

#[test]
fn export_short_names_are_unchanged() {
    assert_eq!(
        export_paths_for("repo", &["feature/a".into()]),
        vec!["repo/feature_a.md"]
    );
}

/// 新しく作る DB ファイルは 0600（docs/design/03_architecture.md「配置 > ホスト」）。
#[test]
fn new_db_file_is_created_with_mode_0600() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("remoru.redb");
    let _store = Store::open(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}
