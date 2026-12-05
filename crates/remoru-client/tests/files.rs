//! ファイル領域（SCR-011〜013）のモデル。`MainModel` の入口（`on_message` / 応答 / `on_welcome`）から通す。

use remoru_client::app::Effect;
use remoru_client::config::Config;
use remoru_client::conn::IdGen;
use remoru_client::files::{ConflictResolution, Mark, TreeStatus, sha256_hex};
use remoru_client::main_model::{Cx, MainModel};
use remoru_protocol::conn::ConnWelcome;
use remoru_protocol::{Envelope, ErrorBody, ErrorCode, PROTOCOL_VERSION};
use serde_json::{Value, json};

/// `main.files` を呼ぶときに、`tracker` と `config` だけを借りる。
macro_rules! cx {
    ($h:expr) => {
        Cx {
            tracker: &mut $h.main.tracker,
            config: &mut $h.config,
            now_ms: 0,
            effects: vec![],
        }
    };
}

struct Host {
    main: MainModel,
    config: Config,
}

#[derive(Debug, Clone)]
struct Sent {
    id: String,
    kind: String,
    data: Value,
}

fn sends(effects: Vec<Effect>) -> Vec<Sent> {
    effects
        .into_iter()
        .filter_map(|e| match e {
            Effect::Send { id, kind, data } => Some(Sent { id, kind, data }),
            _ => None,
        })
        .collect()
}

fn env(kind: &str, reference: Option<&str>, data: Value, error: Option<ErrorBody>) -> Envelope {
    Envelope {
        v: PROTOCOL_VERSION,
        id: "host".into(),
        kind: kind.into(),
        r#ref: reference.map(str::to_string),
        seq: None,
        data,
        error,
    }
}

fn err(code: ErrorCode, details: Option<Value>) -> ErrorBody {
    ErrorBody {
        code,
        message: "raw".into(),
        details: details.map(|d| serde_json::from_value(d).unwrap()),
    }
}

fn conflict_err(rev: &str, content: &str) -> ErrorBody {
    err(
        ErrorCode::FileConflict,
        Some(json!({ "currentRev": rev, "currentContent": content })),
    )
}

impl Host {
    fn new() -> Self {
        let mut main = MainModel::new(IdGen::default(), &Config::default());
        main.layout.files_open = true;
        Self {
            main,
            config: Config::default(),
        }
    }

    /// 画面の操作と同じく、サイドバーで選んでから `sync_files` を呼ぶ。
    fn select(&mut self, session: &str) -> Vec<Sent> {
        let mut cx = Cx {
            tracker: &mut self.main.tracker,
            config: &mut self.config,
            now_ms: 0,
            effects: vec![],
        };
        self.main.sidebar.select_worktree("r", session, &mut cx);
        let mut out = sends(cx.effects);
        out.extend(sends(self.main.sync_files(&mut self.config, 0)));
        out
    }

    fn welcome(&mut self) -> Vec<Sent> {
        let w = ConnWelcome {
            host_version: "0".into(),
            current_seq: 0,
            capabilities: vec![],
            active_runs: vec![],
        };
        sends(self.main.on_welcome(&w, &mut self.config, 0))
    }

    fn connected(session: &str) -> (Self, Vec<Sent>) {
        let mut h = Self::new();
        h.select(session);
        let out = h.welcome();
        (h, out)
    }

    fn reply(&mut self, req: &Sent, data: Value) -> Vec<Sent> {
        let e = env(&req.kind, Some(&req.id), data, None);
        sends(self.main.on_message(&e, &mut self.config, 1))
    }

    fn fail(&mut self, req: &Sent, error: ErrorBody) -> Vec<Sent> {
        let e = env(&req.kind, Some(&req.id), Value::Null, Some(error));
        sends(self.main.on_message(&e, &mut self.config, 1))
    }

    fn push(&mut self, kind: &str, data: Value) -> Vec<Sent> {
        let e = env(kind, None, data, None);
        sends(self.main.on_message(&e, &mut self.config, 1))
    }

    fn open(&mut self, path: &str) -> Vec<Sent> {
        let mut cx = cx!(self);
        self.main.files.open_file(path, &mut cx);
        sends(cx.effects)
    }
}

fn list_kinds(out: &[Sent]) -> Vec<(&str, &str)> {
    out.iter()
        .filter(|s| s.kind == "file.list")
        .map(|s| {
            (
                s.data["sessionId"].as_str().unwrap(),
                s.data["path"].as_str().unwrap(),
            )
        })
        .collect()
}

fn root_listing() -> Value {
    json!({ "entries": [
        { "name": "src", "kind": "dir" },
        { "name": "README.md", "kind": "file" },
        { "name": "a.txt", "kind": "file" },
        { "name": "docs", "kind": "dir" },
    ]})
}

fn read_ok(path: &str, rev: &str, content: &str) -> Value {
    json!({ "path": path, "rev": rev, "content": content })
}

/// ルートを読み終え、`a.txt` を開いた状態にする。
fn with_open_file(content: &str) -> Host {
    let (mut h, out) = Host::connected("s1");
    h.reply(&out[out.len() - 1], root_listing());
    let reads = h.open("a.txt");
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].kind, "file.read");
    h.reply(&reads[0], read_ok("a.txt", "rev1", content));
    assert_eq!(h.main.files.open_text(), Some(content));
    h
}

// ---------- ツリー ----------

#[test]
fn select_and_welcome_request_root_list_once() {
    let mut h = Host::new();
    // 未接続の間は要求しない
    assert!(list_kinds(&h.select("s1")).is_empty());
    assert_eq!(h.main.files.tree_status(), TreeStatus::Offline);
    let out = h.welcome();
    assert_eq!(list_kinds(&out), vec![("s1", "")]);
    assert_eq!(h.main.files.tree_status(), TreeStatus::Loading);
}

#[test]
fn tree_lists_dirs_first_and_expands_one_level_at_a_time() {
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), root_listing());
    let names: Vec<_> = h
        .main
        .files
        .tree_rows()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(names, vec!["docs", "src", "a.txt", "README.md"]);
    assert_eq!(h.main.files.tree_status(), TreeStatus::Ready);

    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    let out = sends(cx.effects);
    assert_eq!(list_kinds(&out), vec![("s1", "src")]);
    h.reply(
        &out[0],
        json!({ "entries": [{ "name": "lib.rs", "kind": "file" }] }),
    );
    let rows = h.main.files.tree_rows();
    let lib = rows.iter().find(|r| r.path == "src/lib.rs").unwrap();
    assert_eq!(lib.depth, 1);

    // 閉じてもう一度開くときは、読み済みなので要求しない
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    h.main.files.toggle_dir("src", &mut cx);
    assert!(sends(cx.effects).is_empty());
}

fn list_req(out: &[Sent]) -> &Sent {
    out.iter().find(|s| s.kind == "file.list").unwrap()
}

#[test]
fn empty_root_and_list_error_are_reported() {
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), json!({ "entries": [] }));
    assert_eq!(h.main.files.tree_status(), TreeStatus::Empty);

    let (mut h, out) = Host::connected("s1");
    h.fail(list_req(&out), err(ErrorCode::NotFound, None));
    assert_eq!(
        h.main.files.tree_status(),
        TreeStatus::Error("error.notFound")
    );
}

#[test]
fn reselecting_worktree_rereads_and_drops_stale_list() {
    let (mut h, out) = Host::connected("s1");
    let stale = list_req(&out).clone();
    let out2 = h.select("s2");
    assert_eq!(list_kinds(&out2), vec![("s2", "")]);
    // s1 の古い応答は捨てる
    h.reply(&stale, root_listing());
    assert_eq!(h.main.files.session(), Some("s2"));
    assert!(h.main.files.tree_rows().is_empty());
    assert_eq!(h.main.files.tree_status(), TreeStatus::Loading);
    h.reply(
        list_req(&out2),
        json!({ "entries": [{ "name": "x", "kind": "file" }] }),
    );
    assert_eq!(h.main.files.tree_rows().len(), 1);

    // s1 に戻ると読み直す。開いたフォルダも残っている
    let mut cx = cx!(h);
    h.main.files.set_session(Some("s1"), &mut cx);
    let back = sends(cx.effects);
    assert_eq!(list_kinds(&back), vec![("s1", "")]);
}

#[test]
fn open_dirs_are_per_session_and_reread_on_return() {
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), root_listing());
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    let _ = cx.effects;
    h.select("s2");
    let back = h.select("s1");
    let mut kinds = list_kinds(&back);
    kinds.sort();
    assert_eq!(kinds, vec![("s1", ""), ("s1", "src")]);
}

#[test]
fn closed_pane_does_not_load_until_opened() {
    let mut h = Host::new();
    h.main.layout.files_open = false;
    h.select("s1");
    assert!(list_kinds(&h.welcome()).is_empty());
    h.main.layout.files_open = true;
    let out = sends(h.main.sync_files(&mut h.config, 0));
    assert_eq!(list_kinds(&out), vec![("s1", "")]);
}

// ---------- 印 ----------

#[test]
fn marks_from_history_chat_chunk_draft_and_closed_folder_dot() {
    let mut h = Host::new();
    let sel = h.select("s1");
    let hist = sel.iter().find(|s| s.kind == "hist.load").unwrap().clone();
    let out = h.welcome();
    h.reply(list_req(&out), root_listing());
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    let sub = sends(cx.effects);
    h.reply(
        &sub[0],
        json!({ "entries": [{ "name": "lib.rs", "kind": "file" }] }),
    );

    // hist.load の file_edit（assistant の parts）
    let msg = json!({
        "seq": 1, "role": "assistant", "kind": "chat", "content": "x", "status": "complete",
        "createdAt": "2026-01-01T00:00:00Z",
        "parts": [{ "kind": "file_edit", "path": "a.txt", "added": 3, "removed": 1 }]
    });
    h.reply(
        &hist,
        json!({ "messages": [msg], "oldestSeq": 1, "hasMore": false }),
    );
    let rows = h.main.files.tree_rows();
    let a = rows.iter().find(|r| r.path == "a.txt").unwrap();
    assert_eq!(a.mark, Mark::Modified { stat: Some((3, 1)) });

    // chat.chunk の file_edit は閉じたフォルダの点になる
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx); // 閉じる
    let _ = cx.effects;
    assert!(
        !h.main
            .files
            .tree_rows()
            .iter()
            .find(|r| r.path == "src")
            .unwrap()
            .dot
    );
    h.push(
        "chat.chunk",
        json!({ "sessionId": "s1", "runId": "r1",
                "part": { "kind": "file_edit", "path": "src/lib.rs", "added": 2, "removed": 0 } }),
    );
    let rows = h.main.files.tree_rows();
    assert!(rows.iter().find(|r| r.path == "src").unwrap().dot);
    // 開けば点は消え、ファイルに M と増減
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    let _ = cx.effects;
    let rows = h.main.files.tree_rows();
    assert!(!rows.iter().find(|r| r.path == "src").unwrap().dot);
    assert_eq!(
        rows.iter().find(|r| r.path == "src/lib.rs").unwrap().mark,
        Mark::Modified { stat: Some((2, 0)) }
    );
}

#[test]
fn draft_marks_dirty_and_survives_switching_worktree_and_file() {
    let mut h = with_open_file("hello\n");
    h.main.files.set_draft("s1", "a.txt", "hello world\n");
    let rows = h.main.files.tree_rows();
    assert_eq!(
        rows.iter().find(|r| r.path == "a.txt").unwrap().mark,
        Mark::Dirty
    );
    assert_eq!(h.main.files.open_text(), Some("hello world\n"));

    // 別のワークツリーへ移っても、戻って開き直しても下書きは残る（読み直さない）
    h.select("s2");
    assert!(h.main.files.open.is_none());
    let out = h.select("s1");
    h.reply(list_req(&out), root_listing());
    assert!(h.open("a.txt").is_empty());
    assert_eq!(h.main.files.open_text(), Some("hello world\n"));
    assert_eq!(h.main.files.open.as_ref().unwrap().base_rev, "rev1");

    // 元の内容に戻せば下書きは消える
    h.main.files.set_draft("s1", "a.txt", "hello\n");
    assert!(!h.main.files.has_draft("s1", "a.txt"));
}

// ---------- 開く ----------

#[test]
fn open_reads_file_and_shows_content() {
    let h = with_open_file("abc");
    let open = h.main.files.open.as_ref().unwrap();
    assert_eq!(
        (open.path.as_str(), open.base_rev.as_str()),
        ("a.txt", "rev1")
    );
    assert!(h.main.files.loading.is_none());
}

#[test]
fn open_rejects_too_large_binary_and_offline() {
    // INVALID_PARAM（2MB 超）
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), root_listing());
    let r = h.open("a.txt");
    h.fail(&r[0], err(ErrorCode::InvalidParam, None));
    assert!(h.main.files.open.is_none());
    assert_eq!(
        h.main.files.open_error.as_ref().unwrap().key,
        "files.cannotOpen"
    );

    // NUL を含む（バイナリ）
    let r = h.open("b.bin");
    h.reply(&r[0], read_ok("b.bin", "r", "ab\0cd"));
    assert_eq!(
        h.main.files.open_error.as_ref().unwrap().key,
        "files.cannotOpen"
    );

    // 応答が 2MB 超
    let r = h.open("big.txt");
    h.reply(
        &r[0],
        read_ok("big.txt", "r", &"x".repeat(2 * 1024 * 1024 + 1)),
    );
    assert_eq!(
        h.main.files.open_error.as_ref().unwrap().key,
        "files.cannotOpen"
    );

    // 切断中は files.offline
    h.main
        .on_connection_lost(remoru_client::rpc::LocalFailure::Closed, &mut h.config, 0);
    assert!(h.open("a.txt").is_empty());
    assert_eq!(
        h.main.files.open_error.as_ref().unwrap().key,
        "files.offline"
    );
}

#[test]
fn stale_read_after_reselecting_is_dropped() {
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), root_listing());
    let r = h.open("a.txt");
    h.select("s2");
    h.reply(&r[0], read_ok("a.txt", "rev1", "late"));
    assert!(h.main.files.open.is_none());
    assert!(h.main.files.loading.is_none());
}

// ---------- 保存・衝突 ----------

#[test]
fn save_sends_base_rev_and_clears_draft_with_new_rev() {
    let mut h = with_open_file("one");
    h.main.files.set_draft("s1", "a.txt", "two");
    let mut cx = cx!(h);
    assert!(h.main.files.save(&mut cx));
    let out = sends(cx.effects);
    assert_eq!(out[0].kind, "file.save");
    assert_eq!(out[0].data["baseRev"], "rev1");
    assert_eq!(out[0].data["content"], "two");
    h.reply(&out[0], Value::Null);
    assert!(!h.main.files.has_draft("s1", "a.txt"));
    let open = h.main.files.open.as_ref().unwrap();
    assert_eq!(open.base_rev, sha256_hex(b"two"));
    assert_eq!(open.base_content, "two");
    // 保存したパスには M が付く
    let rows = h.main.files.tree_rows();
    assert_eq!(
        rows.iter().find(|r| r.path == "a.txt").unwrap().mark,
        Mark::Modified { stat: None }
    );
}

#[test]
fn sha256_matches_known_vectors() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

fn start_conflict(h: &mut Host) {
    h.main.files.set_draft("s1", "a.txt", "mine");
    let mut cx = cx!(h);
    assert!(h.main.files.save(&mut cx));
    let out = sends(cx.effects);
    h.fail(&out[0], conflict_err("rev2", "theirs"));
}

#[test]
fn file_conflict_opens_confirmation() {
    let mut h = with_open_file("base");
    start_conflict(&mut h);
    let c = h.main.files.conflict.as_ref().unwrap();
    assert_eq!(
        (
            c.path.as_str(),
            c.current_rev.as_str(),
            c.draft_content.as_str()
        ),
        ("a.txt", "rev2", "mine")
    );
    assert!(h.main.files.save_error.is_none());
    // 確認中は保存できない
    let mut cx = cx!(h);
    assert!(!h.main.files.save(&mut cx));
}

#[test]
fn conflict_overwrite_resaves_with_current_rev_and_records_note() {
    let mut h = with_open_file("base");
    start_conflict(&mut h);
    let mut cx = cx!(h);
    h.main.files.conflict_overwrite(&mut cx);
    let out = sends(cx.effects);
    assert_eq!(out[0].data["baseRev"], "rev2");
    assert_eq!(out[0].data["content"], "mine");
    assert!(h.main.files.conflict.as_ref().unwrap().busy);
    h.reply(&out[0], Value::Null);
    assert!(h.main.files.conflict.is_none());
    assert!(!h.main.files.has_draft("s1", "a.txt"));
    assert_eq!(h.main.files.open.as_ref().unwrap().base_content, "mine");
    let notes = h.main.files.conflict_notes("s1");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].path, "a.txt");
    assert_eq!(notes[0].resolution, ConflictResolution::Overwrite);
    assert_eq!(
        notes[0].resolution.message_key(),
        "files.conflictResultOverwrite"
    );
}

#[test]
fn conflict_overwrite_conflicting_again_updates_current_rev() {
    let mut h = with_open_file("base");
    start_conflict(&mut h);
    let mut cx = cx!(h);
    h.main.files.conflict_overwrite(&mut cx);
    let out = sends(cx.effects);
    h.fail(&out[0], conflict_err("rev3", "theirs2"));
    let c = h.main.files.conflict.as_ref().unwrap();
    assert!(!c.busy);
    assert_eq!(c.current_rev, "rev3");
    assert_eq!(c.error, Some("error.fileConflict"));
    assert!(h.main.files.conflict_notes("s1").is_empty());
}

#[test]
fn conflict_reload_discards_draft_and_shows_current_content() {
    let mut h = with_open_file("base");
    start_conflict(&mut h);
    h.main.files.conflict_reload();
    assert!(h.main.files.conflict.is_none());
    assert!(!h.main.files.has_draft("s1", "a.txt"));
    assert_eq!(h.main.files.open_text(), Some("theirs"));
    assert_eq!(h.main.files.open.as_ref().unwrap().base_rev, "rev2");
    assert_eq!(
        h.main.files.conflict_notes("s1")[0].resolution,
        ConflictResolution::Reload
    );
}

#[test]
fn conflict_cancel_keeps_draft_and_records_note() {
    let mut h = with_open_file("base");
    start_conflict(&mut h);
    h.main.files.conflict_cancel();
    assert!(h.main.files.conflict.is_none());
    assert_eq!(h.main.files.open_text(), Some("mine"));
    assert_eq!(h.main.files.open.as_ref().unwrap().base_rev, "rev1");
    assert_eq!(
        h.main.files.conflict_notes("s1")[0].resolution,
        ConflictResolution::Cancel
    );
    // 保存し直せばまた baseRev は元のまま
    let mut cx = cx!(h);
    assert!(h.main.files.save(&mut cx));
    assert_eq!(sends(cx.effects)[0].data["baseRev"], "rev1");
}

#[test]
fn other_save_error_shows_message_not_conflict() {
    let mut h = with_open_file("base");
    h.main.files.set_draft("s1", "a.txt", "mine");
    let mut cx = cx!(h);
    h.main.files.save(&mut cx);
    let out = sends(cx.effects);
    h.fail(&out[0], err(ErrorCode::Internal, None));
    assert!(h.main.files.conflict.is_none());
    assert_eq!(h.main.files.save_error, Some("error.internal"));
    assert!(h.main.files.has_draft("s1", "a.txt"));
}

// ---------- file.changed ----------

#[test]
fn file_changed_reloads_open_file_without_draft() {
    let mut h = with_open_file("old");
    let out = h.push(
        "file.changed",
        json!({ "sessionId": "s1", "changes": [{ "path": "a.txt", "rev": "rev9" }] }),
    );
    let read = out.iter().find(|s| s.kind == "file.read").unwrap();
    // 一覧の印にも反映される（ルートも読み直す）
    assert_eq!(list_kinds(&out), vec![]);
    h.reply(read, read_ok("a.txt", "rev9", "new"));
    assert_eq!(h.main.files.open_text(), Some("new"));
    assert_eq!(h.main.files.open.as_ref().unwrap().base_rev, "rev9");
}

#[test]
fn file_changed_with_draft_does_nothing_and_conflicts_on_save() {
    let mut h = with_open_file("old");
    h.main.files.set_draft("s1", "a.txt", "mine");
    let out = h.push(
        "file.changed",
        json!({ "sessionId": "s1", "changes": [{ "path": "a.txt", "rev": "rev9" }] }),
    );
    assert!(out.is_empty());
    assert_eq!(h.main.files.open_text(), Some("mine"));
    // 保存すれば衝突になる
    let mut cx = cx!(h);
    h.main.files.save(&mut cx);
    let save = sends(cx.effects);
    h.fail(&save[0], conflict_err("rev9", "new"));
    assert!(h.main.files.conflict.is_some());
}

#[test]
fn file_changed_marks_tree_and_refreshes_listing() {
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), root_listing());
    let out = h.push(
        "file.changed",
        json!({ "sessionId": "s1", "changes": [{ "path": "a.txt", "rev": "r" }] }),
    );
    assert_eq!(list_kinds(&out), vec![("s1", "")]);
    let rows = h.main.files.tree_rows();
    assert_eq!(
        rows.iter().find(|r| r.path == "a.txt").unwrap().mark,
        Mark::Modified { stat: None }
    );
    // 別のセッションの変更は、そのセッションの印だけに付く（要求しない）
    let out = h.push(
        "file.changed",
        json!({ "sessionId": "s9", "changes": [{ "path": "a.txt", "rev": "r" }] }),
    );
    assert!(out.is_empty());
}

// ---------- 再接続 ----------

#[test]
fn welcome_rereads_dirs_and_open_file_but_keeps_draft() {
    let mut h = with_open_file("old");
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    let pending = sends(cx.effects);
    h.reply(&pending[0], json!({ "entries": [] }));
    let out = h.welcome();
    let mut kinds = list_kinds(&out);
    kinds.sort();
    assert_eq!(kinds, vec![("s1", ""), ("s1", "src")]);
    let read = out.iter().find(|s| s.kind == "file.read").unwrap();
    h.reply(read, read_ok("a.txt", "rev5", "server"));
    assert_eq!(h.main.files.open_text(), Some("server"));

    // 下書きがあれば開いているファイルは読み直さない
    h.main.files.set_draft("s1", "a.txt", "mine");
    let out = h.welcome();
    assert!(out.iter().all(|s| s.kind != "file.read"));
    assert_eq!(h.main.files.open_text(), Some("mine"));
}

#[test]
fn disconnect_shows_offline_until_listed() {
    let mut h = Host::new();
    h.select("s1");
    let out = h.welcome();
    h.main
        .on_connection_lost(remoru_client::rpc::LocalFailure::Closed, &mut h.config, 0);
    // 読めなかった応答（切断で失敗）でも、一覧が無ければ offline
    let _ = out;
    assert_eq!(
        h.main.files.tree_status(),
        TreeStatus::Error("files.offline")
    );
}

// ---------- レビュー指摘 ----------

#[test]
fn reverting_edit_during_save_keeps_reverted_text_as_new_draft() {
    let mut h = with_open_file("A");
    h.main.files.set_draft("s1", "a.txt", "B");
    let mut cx = cx!(h);
    assert!(h.main.files.save(&mut cx));
    let out = sends(cx.effects);
    // 保存の応答前に元の内容へ戻す
    h.main.files.set_draft("s1", "a.txt", "A");
    h.reply(&out[0], Value::Null);
    assert_eq!(h.main.files.open_text(), Some("A"));
    assert!(h.main.files.has_draft("s1", "a.txt"));
    let open = h.main.files.open.as_ref().unwrap();
    assert_eq!(open.base_content, "B");
    assert_eq!(open.base_rev, sha256_hex(b"B"));
}

#[test]
fn stale_auto_reload_after_save_does_not_roll_back() {
    let mut h = with_open_file("A");
    let out = h.push(
        "file.changed",
        json!({ "sessionId": "s1", "changes": [{ "path": "a.txt", "rev": "rev9" }] }),
    );
    let reload = out.iter().find(|s| s.kind == "file.read").unwrap().clone();
    h.main.files.set_draft("s1", "a.txt", "B");
    let mut cx = cx!(h);
    assert!(h.main.files.save(&mut cx));
    let save = sends(cx.effects);
    h.reply(&save[0], Value::Null);
    assert!(!h.main.files.has_draft("s1", "a.txt"));
    // 保存より前に出した読み直しの応答が遅れて届く
    h.reply(&reload, read_ok("a.txt", "rev9", "A"));
    assert_eq!(h.main.files.open_text(), Some("B"));
    assert_eq!(
        h.main.files.open.as_ref().unwrap().base_rev,
        sha256_hex(b"B")
    );
}

#[test]
fn file_changed_while_list_pending_refetches_after_old_response() {
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), root_listing());
    let again = h.welcome();
    let pending = list_req(&again).clone();
    // 一覧の取得中に変更通知（要求は重複で省かれる）
    assert!(
        h.push(
            "file.changed",
            json!({ "sessionId": "s1", "changes": [{ "path": "new.txt", "rev": "r" }] }),
        )
        .is_empty()
    );
    // 旧い一覧が届いたら、取り直す
    let next = h.reply(&pending, root_listing());
    assert_eq!(list_kinds(&next), vec![("s1", "")]);
    h.reply(
        list_req(&next),
        json!({ "entries": [{ "name": "new.txt", "kind": "file" }] }),
    );
    assert!(h.main.files.tree_rows().iter().any(|r| r.path == "new.txt"));
}

#[test]
fn reselecting_same_worktree_closes_file_and_rereads() {
    let mut h = with_open_file("A");
    let out = h.select("s1");
    assert!(h.main.files.open.is_none());
    assert_eq!(list_kinds(&out), vec![("s1", "")]);
}

#[test]
fn resync_invalidates_closed_folder_cache() {
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), root_listing());
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    let sub = sends(cx.effects);
    h.reply(&sub[0], json!({ "entries": [] }));
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx); // 閉じる
    let _ = cx.effects;
    let _ = h.main.on_resync(&mut h.config, 0);
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    assert_eq!(list_kinds(&sends(cx.effects)), vec![("s1", "src")]);
}

#[test]
fn overwrite_success_after_switching_session_still_records_note() {
    let mut h = with_open_file("base");
    start_conflict(&mut h);
    let mut cx = cx!(h);
    h.main.files.conflict_overwrite(&mut cx);
    let out = sends(cx.effects);
    h.select("s2");
    h.reply(&out[0], Value::Null);
    let notes = h.main.files.conflict_notes("s1");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].resolution, ConflictResolution::Overwrite);
}

#[test]
fn file_changed_during_first_root_list_refetches_after_old_response() {
    let (mut h, out) = Host::connected("s1");
    let pending = list_req(&out).clone();
    // キャッシュが無いルートの初回取得中に、変更通知が先に届く
    assert!(
        h.push(
            "file.changed",
            json!({ "sessionId": "s1", "changes": [{ "path": "new.txt", "rev": "r" }] }),
        )
        .is_empty()
    );
    let next = h.reply(&pending, root_listing());
    assert_eq!(list_kinds(&next), vec![("s1", "")]);
}

#[test]
fn file_changed_during_first_folder_list_refetches_after_old_response() {
    let (mut h, out) = Host::connected("s1");
    h.reply(list_req(&out), root_listing());
    let mut cx = cx!(h);
    h.main.files.toggle_dir("src", &mut cx);
    let sub = sends(cx.effects);
    h.push(
        "file.changed",
        json!({ "sessionId": "s1", "changes": [{ "path": "src/new.rs", "rev": "r" }] }),
    );
    let next = h.reply(&sub[0], json!({ "entries": [] }));
    assert_eq!(list_kinds(&next), vec![("s1", "src")]);
}
