use remoru_client::thread::chat_run::ChatRun;
use remoru_client::thread::shell_run::ShellRun;
use remoru_protocol::part::Part;

#[test]
fn chunk_text_appends_to_last_text_part() {
    let mut run = ChatRun::default();
    run.push(Part::Text { text: "a".into() });
    run.push(Part::Text { text: "b".into() });
    assert_eq!(run.parts, vec![Part::Text { text: "ab".into() }]);
}

#[test]
fn shell_splits_lines_carrying_partial() {
    let mut run = ShellRun::default();
    run.append("a\nb");
    run.append("c\n");
    assert_eq!(
        run.lines.iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["a", "bc"]
    );
}

#[test]
fn shell_crlf_normalized() {
    let mut run = ShellRun::default();
    run.append("a\r");
    run.append("\nb\r\n");
    assert_eq!(
        run.lines.iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["a", "b"]
    );
}

#[test]
fn shell_tail_10mb_drops_head_lines_and_sets_truncated() {
    let mut run = ShellRun::default();
    run.append(&format!("{}\nlast\n", "x".repeat(10 * 1024 * 1024)));
    assert!(run.truncated);
    assert_eq!(run.lines.back().unwrap(), "last");
}

#[test]
fn chunk_tool_upserts_by_tool_id() {
    use remoru_protocol::part::ToolState;
    let mut run = ChatRun::default();
    let tool = |state| Part::Tool {
        tool_id: "t".into(),
        name: "read".into(),
        summary: String::new(),
        state,
    };
    run.push(tool(ToolState::Running));
    run.push(tool(ToolState::Done));
    assert_eq!(run.parts, vec![tool(ToolState::Done)]);
}

#[test]
fn chunk_file_edit_appends() {
    let mut run = ChatRun::default();
    let part = Part::FileEdit {
        path: "a".into(),
        added: 1,
        removed: 0,
    };
    run.push(part.clone());
    run.push(part.clone());
    assert_eq!(run.parts, vec![part.clone(), part]);
}

use remoru_client::{
    config::Config,
    conn::IdGen,
    main_model::Cx,
    rpc::RequestTracker,
    thread::{
        Thread,
        rows::{RowKind, flatten},
    },
};
use remoru_protocol::{
    chat::{ChatChunk, ChatDone, ChatStatus, ShellExitStatus},
    conn::{ActiveRun, RunKind},
    hist::{HistLoadResponse, HistMessage},
};

fn message(seq: u64, content: &str) -> HistMessage {
    serde_json::from_value(serde_json::json!({"seq":seq,"role":"user","kind":"chat","content":content,"status":"complete","createdAt":""})).unwrap()
}
fn loaded(messages: Vec<HistMessage>) -> HistLoadResponse {
    HistLoadResponse {
        messages,
        oldest_seq: None,
        has_more: false,
    }
}
fn with_cx(f: impl FnOnce(&mut Cx<'_>)) {
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    f(&mut cx);
}
fn done(truncated: bool) -> ChatDone {
    ChatDone {
        session_id: "s".into(),
        run_id: "r".into(),
        status: ChatStatus::Completed,
        error: None,
        usage: None,
        truncated,
    }
}
#[test]
fn hist_load_sorted_unique() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![
                message(2, "b"),
                message(1, "a"),
                message(2, "c"),
            ])),
            cx,
        );
        assert_eq!(
            t.history.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
    });
}
#[test]
fn hist_more_prepends_and_keeps_existing_on_dup() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_hist_load("s", true, Ok(loaded(vec![message(2, "old")])), cx);
        t.on_hist_more(
            "s",
            true,
            Ok(loaded(vec![message(2, "new"), message(1, "first")])),
            cx,
        );
        assert_eq!(
            t.history
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "old"]
        );
    });
}
#[test]
fn chunk_for_other_session_goes_to_parked_run() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_chat_chunk(
            ChatChunk {
                session_id: "other".into(),
                run_id: "r".into(),
                part: Part::Text { text: "hi".into() },
            },
            cx,
        );
        assert_eq!(t.live_chats["other"].parts.len(), 1);
    });
}
#[test]
fn chat_done_removes_live_and_requests_hist_load() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.chat_runs.insert("s".into(), "r".into());
        t.on_chat_done(done(false), cx);
        assert!(!t.chat_runs.contains_key("s"));
        assert!(
            cx.effects.iter().any(
                |e| matches!(e,remoru_client::app::Effect::Send{kind,..} if kind=="hist.load")
            )
        );
    });
}
#[test]
fn chat_done_truncated_sets_notice_and_reloads() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.chat_runs.insert("s".into(), "r".into());
        t.on_chat_done(done(true), cx);
        assert!(t.truncated_sessions.contains("s"));
        assert!(!cx.effects.is_empty());
    });
}
#[test]
fn replayed_done_for_unknown_run_ignored() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_chat_done(done(true), cx);
        assert!(cx.effects.is_empty());
        assert!(t.truncated_sessions.is_empty());
    });
}
#[test]
fn welcome_active_runs_restore_running_state() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_active_runs(
            &[ActiveRun {
                session_id: "s".into(),
                run_id: "r".into(),
                kind: RunKind::Chat,
            }],
            cx,
        );
        assert_eq!(t.chat_runs["s"], "r");
    });
}
#[test]
fn shell_exit_status_colors() {
    use remoru_client::thread::shell_run::{ExitStyle, exit_style};
    assert_eq!(exit_style(ShellExitStatus::Exited, Some(0)), ExitStyle::Ok);
    assert_eq!(exit_style(ShellExitStatus::Exited, Some(1)), ExitStyle::Err);
    assert_eq!(
        exit_style(ShellExitStatus::Aborted, None),
        ExitStyle::Aborted
    );
}
#[test]
fn completed_shell_card_kept_after_reload_when_not_in_history() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.completed_shells
            .entry("s".into())
            .or_default()
            .push(ShellRun::default());
        t.on_hist_load("s", true, Ok(loaded(vec![])), cx);
        assert_eq!(t.completed_shells["s"].len(), 1);
    });
}
#[test]
fn rows_flatten_order_and_kinds() {
    let t = Thread {
        history: vec![message(1, "a"), message(2, "b")],
        ..Thread::default()
    };
    let r = flatten(&t, "s");
    assert_eq!(
        r.iter().map(|r| r.kind).collect::<Vec<_>>(),
        vec![RowKind::User, RowKind::User]
    );
    assert_eq!(r[0].text, "a");
}
#[test]
fn empty_thread_row() {
    assert_eq!(flatten(&Thread::default(), "s")[0].kind, RowKind::Empty);
}
#[test]
fn rewind_hides_rows_from_seq_until_response() {
    let mut t = Thread {
        history: vec![message(1, "a"), message(2, "b")],
        ..Thread::default()
    };
    t.begin_rewind(2);
    assert_eq!(flatten(&t, "s").len(), 1);
    t.finish_rewind(false);
    assert_eq!(flatten(&t, "s").len(), 2);
}
