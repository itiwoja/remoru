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

#[test]
fn welcome_discards_live_buffers_for_finished_or_replaced_runs() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_chat_chunk(
            ChatChunk {
                session_id: "s".into(),
                run_id: "old".into(),
                part: Part::Text {
                    text: "stale".into(),
                },
            },
            cx,
        );
        t.on_active_runs(
            &[ActiveRun {
                session_id: "s".into(),
                run_id: "new".into(),
                kind: RunKind::Chat,
            }],
            cx,
        );
        t.on_chat_chunk(
            ChatChunk {
                session_id: "s".into(),
                run_id: "new".into(),
                part: Part::Text {
                    text: "fresh".into(),
                },
            },
            cx,
        );
        assert_eq!(
            t.live_chats["s"].parts,
            vec![Part::Text {
                text: "fresh".into()
            }]
        );
        t.on_active_runs(&[], cx);
        assert!(!t.live_chats.contains_key("s"));
    });
}

#[test]
fn failed_chat_done_is_visible_in_thread_rows() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.chat_runs.insert("s".into(), "r".into());
        let mut result = done(false);
        result.status = ChatStatus::Failed;
        result.error = Some(
            serde_json::from_value(
                serde_json::json!({"code":"AUTH_FAILED","message":"sign in required"}),
            )
            .unwrap(),
        );
        t.on_chat_done(result, cx);
        assert!(
            flatten(&t, "s")
                .iter()
                .any(|r| r.text.contains("sign in required"))
        );
    });
}

#[test]
fn shell_output_is_placed_at_its_history_command() {
    let mut shell: HistMessage = serde_json::from_value(serde_json::json!({"seq":1,"role":"user","kind":"shell","content":"ls","status":"complete","exitCode":0,"createdAt":""})).unwrap();
    shell.exit_code = Some(0);
    let mut run = ShellRun::default();
    run.command = "ls".into();
    run.history_seq = Some(1);
    run.append("listing\n");
    run.status = Some((ShellExitStatus::Exited, Some(0)));
    let mut t = Thread {
        history: vec![shell, message(2, "later")],
        ..Thread::default()
    };
    t.completed_shells.insert("s".into(), vec![run]);
    let rows = flatten(&t, "s");
    let output = rows.iter().position(|r| r.text == "listing").unwrap();
    let later = rows.iter().position(|r| r.text == "later").unwrap();
    assert!(output < later);
    assert_eq!(
        rows.iter().filter(|r| r.kind == RowKind::ShellHead).count(),
        1
    );
}

#[test]
fn composer_submission_includes_pending_rewind_sequence() {
    use remoru_client::{composer::Composer, config::ChatPref};
    with_cx(|cx| {
        cx.config.set_chat_pref(
            "s",
            ChatPref {
                harness: remoru_protocol::HarnessKind::Pi,
                model: "m".into(),
                effort: None,
            },
        );
        let mut t = Thread {
            history: vec![message(1, "original")],
            ..Thread::default()
        };
        assert_eq!(t.edit("s", 1).as_deref(), Some("original"));
        let mut composer = Composer::default();
        composer.set_draft("s", "edited");
        composer.submit("s", true, &t, cx);
        let data = cx
            .effects
            .iter()
            .find_map(|e| match e {
                remoru_client::app::Effect::Send { kind, data, .. } if kind == "chat.send" => {
                    Some(data)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(data["rewindFromSeq"], 1);
    });
}

#[test]
fn follow_only_when_rows_append_near_bottom() {
    use remoru_client::thread::rows::should_follow;
    assert!(should_follow(3, 4, 3, -92.0, 200.0, 100.0));
    assert!(!should_follow(3, 4, 3, -50.0, 200.0, 100.0));
    assert!(!should_follow(3, 4, 0, -100.0, 200.0, 100.0));
    assert!(should_follow(3, 3, 2, -100.0, 200.0, 100.0));
}

#[test]
fn edit_failed_send_restores_history_and_draft() {
    use remoru_client::{composer::Composer, config::ChatPref, models::Models};
    with_cx(|cx| {
        cx.config.set_chat_pref(
            "s",
            ChatPref {
                harness: remoru_protocol::HarnessKind::Pi,
                model: "m".into(),
                effort: None,
            },
        );
        let mut t = Thread {
            history: vec![message(1, "original"), message(2, "later")],
            ..Thread::default()
        };
        let mut composer = Composer::default();
        let edited = t.edit("s", 1).unwrap();
        composer.set_draft("s", &edited);
        composer.submit("s", true, &t, cx);
        assert!(flatten(&t, "s").iter().all(|r| r.text != "later"));
        let error =
            serde_json::from_value(serde_json::json!({"code":"INTERNAL","message":"failed"}))
                .unwrap();
        composer.on_chat_send("s", Err(error), &mut t, &mut Models::default(), cx);
        assert_eq!(composer.draft("s"), "original");
        assert!(flatten(&t, "s").iter().any(|r| r.text == "later"));
    });
}

fn shell_message(seq: u64, command: &str, status: &str) -> HistMessage {
    serde_json::from_value(serde_json::json!({"seq":seq,"role":"user","kind":"shell","content":command,"status":status,"exitCode":0,"createdAt":""})).unwrap()
}

#[test]
fn unknown_completed_shell_replay_with_multiple_history_entries_is_unmatched() {
    use remoru_protocol::chat::{ShellChunk, ShellExit};
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![
                shell_message(1, "old", "complete"),
                shell_message(2, "new", "complete"),
                message(3, "later"),
            ])),
            cx,
        );
        t.on_shell_chunk(
            ShellChunk {
                session_id: "s".into(),
                run_id: "unknown".into(),
                data: "output\n".into(),
            },
            cx,
        );
        t.on_shell_exit(
            ShellExit {
                session_id: "s".into(),
                run_id: "unknown".into(),
                status: ShellExitStatus::Exited,
                exit_code: Some(0),
                truncated: false,
            },
            cx,
        );
        let rows = flatten(&t, "s");
        let heads: Vec<_> = rows
            .iter()
            .filter(|r| r.kind == RowKind::ShellHead)
            .map(|r| r.text.as_str())
            .collect();
        assert_eq!(heads, ["old", "new", "実行結果"]);
        assert!(
            rows.iter().position(|r| r.text == "output").unwrap()
                > rows.iter().position(|r| r.text == "later").unwrap()
        );
        t.begin_rewind(3);
        assert!(!flatten(&t, "s").iter().any(|r| r.text == "output"));
        t.finish_rewind(true);
        assert!(t.completed_shells["s"].is_empty());
    });
}

#[test]
fn rewind_hides_and_removes_completed_shell_after_boundary() {
    use remoru_protocol::chat::{ShellChunk, ShellExit};
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![
                message(1, "edit"),
                shell_message(2, "ls", "complete"),
            ])),
            cx,
        );
        t.start_shell("s", "shell", "ls", 1);
        t.on_shell_chunk(
            ShellChunk {
                session_id: "s".into(),
                run_id: "shell".into(),
                data: "output\n".into(),
            },
            cx,
        );
        t.on_shell_exit(
            ShellExit {
                session_id: "s".into(),
                run_id: "shell".into(),
                status: ShellExitStatus::Exited,
                exit_code: Some(0),
                truncated: false,
            },
            cx,
        );
        assert!(flatten(&t, "s").iter().any(|r| r.text == "output"));
        t.edit("s", 1).unwrap();
        assert!(!flatten(&t, "s").iter().any(|r| r.text == "output"));
        t.finish_rewind_for("s", true);
        assert!(!flatten(&t, "s").iter().any(|r| r.text == "output"));
    });
}

#[test]
fn restored_shell_chunks_remain_unmatched_even_with_one_candidate() {
    use remoru_protocol::chat::{ShellChunk, ShellExit};
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_active_runs(
            &[ActiveRun {
                session_id: "s".into(),
                run_id: "shell".into(),
                kind: RunKind::Shell,
            }],
            cx,
        );
        t.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![
                shell_message(1, "ls", "running"),
                message(2, "later"),
            ])),
            cx,
        );
        t.on_shell_chunk(
            ShellChunk {
                session_id: "s".into(),
                run_id: "shell".into(),
                data: "output\n".into(),
            },
            cx,
        );
        t.on_shell_exit(
            ShellExit {
                session_id: "s".into(),
                run_id: "shell".into(),
                status: ShellExitStatus::Exited,
                exit_code: Some(0),
                truncated: false,
            },
            cx,
        );
        t.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![
                shell_message(1, "ls", "complete"),
                message(2, "later"),
            ])),
            cx,
        );
        let rows = flatten(&t, "s");
        assert_eq!(
            rows.iter().filter(|r| r.kind == RowKind::ShellHead).count(),
            2
        );
        assert!(
            rows.iter().position(|r| r.text == "output").unwrap()
                > rows.iter().position(|r| r.text == "later").unwrap()
        );
        assert!(rows.iter().any(|r| r.text == "実行結果"));
    });
}

#[test]
fn welcome_then_replayed_failed_done_preserves_error() {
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
        t.on_active_runs(&[], cx);
        let mut result = done(false);
        result.status = ChatStatus::Failed;
        result.error = Some(
            serde_json::from_value(
                serde_json::json!({"code":"AUTH_FAILED","message":"sign in required"}),
            )
            .unwrap(),
        );
        t.on_chat_done(result, cx);
        assert!(
            flatten(&t, "s")
                .iter()
                .any(|r| r.text == "sign in required")
        );
    });
}

#[test]
fn finished_shell_replay_remains_unmatched_after_welcome() {
    use remoru_protocol::chat::{ShellChunk, ShellExit};
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_hist_load("s", true, Ok(loaded(vec![message(1, "before")])), cx);
        t.start_shell("s", "shell", "pwd", 1);
        t.on_shell_chunk(
            ShellChunk {
                session_id: "s".into(),
                run_id: "shell".into(),
                data: "first\n".into(),
            },
            cx,
        );
        t.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![
                message(1, "before"),
                shell_message(2, "pwd", "running"),
            ])),
            cx,
        );
        t.on_active_runs(&[], cx);
        t.on_shell_chunk(
            ShellChunk {
                session_id: "s".into(),
                run_id: "shell".into(),
                data: "second\n".into(),
            },
            cx,
        );
        t.on_shell_exit(
            ShellExit {
                session_id: "s".into(),
                run_id: "shell".into(),
                status: ShellExitStatus::Exited,
                exit_code: Some(0),
                truncated: false,
            },
            cx,
        );
        t.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![
                message(1, "before"),
                shell_message(2, "pwd", "complete"),
                message(3, "after"),
            ])),
            cx,
        );
        let rows = flatten(&t, "s");
        assert_eq!(
            rows.iter().filter(|r| r.kind == RowKind::ShellHead).count(),
            2
        );
        let texts: Vec<_> = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "before",
                "pwd",
                "",
                "after",
                "実行結果",
                "first",
                "second",
                "0"
            ]
        );
    });
}

#[test]
fn follow_single_growing_row_but_not_prepended_history() {
    use remoru_client::thread::rows::should_follow;
    assert!(should_follow(1, 1, 0, -100.0, 200.0, 100.0));
    assert!(should_follow(2, 2, 0, -100.0, 200.0, 100.0));
    assert!(!should_follow(1, 1, 0, -50.0, 200.0, 100.0));
    assert!(!should_follow(1, 2, 0, -100.0, 200.0, 100.0));
}

#[test]
fn rewind_success_prunes_shells_after_switching_session() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![
                message(1, "edit"),
                shell_message(2, "pwd", "complete"),
            ])),
            cx,
        );
        let mut run = ShellRun::default();
        run.command = "pwd".into();
        run.history_seq = Some(2);
        run.append("output\n");
        t.completed_shells.insert("s".into(), vec![run]);
        t.edit("s", 1).unwrap();
        t.on_hist_load("other", true, Ok(loaded(vec![message(1, "other")])), cx);
        t.finish_rewind_for("s", true);
        assert!(t.completed_shells["s"].is_empty());
        assert_eq!(t.history[0].content, "other");
    });
}

fn output_model() -> remoru_client::main_model::MainModel {
    let mut model = remoru_client::main_model::MainModel::new(IdGen::default(), &Config::default());
    model.sidebar.selected = Some(remoru_client::sidebar::Selection {
        repo_id: "repo".into(),
        session_id: "s".into(),
    });
    model.thread.history_session = Some("s".into());
    model.thread.history = vec![
        shell_message(1, "echo", "complete"),
        shell_message(2, "other", "complete"),
        message(3, "chat"),
    ];
    model
}

fn request_output(
    model: &mut remoru_client::main_model::MainModel,
    config: &mut Config,
    seq: u64,
    now: u64,
) -> Vec<remoru_client::app::Effect> {
    let generation = model.sidebar.load_gen();
    let mut cx = Cx {
        tracker: &mut model.tracker,
        config,
        now_ms: now,
        effects: vec![],
    };
    model
        .thread
        .request_shell_output("s", seq, generation, &mut cx);
    cx.effects
}

fn output_id(effects: &[remoru_client::app::Effect], expected_offset: u64) -> String {
    match &effects[0] {
        remoru_client::app::Effect::Send { id, kind, data } => {
            assert_eq!(kind, "shell.output");
            assert_eq!(data["sessionId"], "s");
            assert_eq!(data["offset"], expected_offset);
            id.clone()
        }
        _ => panic!("expected send"),
    }
}

fn reply_output(
    model: &mut remoru_client::main_model::MainModel,
    config: &mut Config,
    id: &str,
    data: &str,
    next: Option<u64>,
) {
    let env: remoru_protocol::Envelope = serde_json::from_value(serde_json::json!({
        "v":1, "id":"host", "type":"shell.output", "ref":id, "seq":null,
        "data":{"data":data,"nextOffset":next}, "error":null
    }))
    .unwrap();
    model.on_message(&env, config, 1);
}

#[test]
fn saved_shell_output_pages_match_request_and_replace_previous_page() {
    let mut config = Config::default();
    let mut model = output_model();
    assert!(request_output(&mut model, &mut config, 3, 0).is_empty());
    let first = output_id(&request_output(&mut model, &mut config, 1, 0), 0);
    assert!(request_output(&mut model, &mut config, 1, 0).is_empty());
    assert!(
        flatten(&model.thread, "s")
            .iter()
            .any(|row| row.kind == RowKind::ShellOutputLoading)
    );
    reply_output(&mut model, &mut config, &first, "日本😀", Some(10));
    assert_eq!(model.thread.shell_output.as_ref().unwrap().text, "日本😀");
    assert!(
        flatten(&model.thread, "s")
            .iter()
            .any(|row| row.kind == RowKind::ShellOutputMore)
    );
    let next = output_id(&request_output(&mut model, &mut config, 1, 2), 10);
    reply_output(&mut model, &mut config, &next, "next page", None);
    let state = model.thread.shell_output.as_ref().unwrap();
    assert_eq!(state.text, "next page");
    assert_eq!(state.page_offset, 10);
    let rows = flatten(&model.thread, "s");
    assert!(
        rows.iter()
            .any(|row| row.kind == RowKind::ShellOutputPageNotice)
    );
    assert!(
        rows.iter()
            .any(|row| row.kind == RowKind::ShellOutputFirst && row.seq == Some(1))
    );
    assert!(!rows.iter().any(|row| row.text == "日本😀"));
    output_id(&request_output(&mut model, &mut config, 1, 3), 0);
}

#[test]
fn shell_output_rejects_stale_selection_and_reloaded_or_rewound_history() {
    let mut config = Config::default();
    let mut model = output_model();
    let old = output_id(&request_output(&mut model, &mut config, 1, 0), 0);
    let new = output_id(&request_output(&mut model, &mut config, 2, 0), 0);
    assert_eq!(
        model.thread.shell_output.as_ref().unwrap().seq,
        2,
        "別カードを開くと前カードの出力は閉じる"
    );
    reply_output(&mut model, &mut config, &old, "old", None);
    assert_eq!(model.thread.shell_output.as_ref().unwrap().seq, 2);
    assert!(model.thread.shell_output.as_ref().unwrap().text.is_empty());
    model.sidebar.bump_load_gen();
    reply_output(&mut model, &mut config, &new, "stale generation", None);
    assert!(model.thread.shell_output.is_none());

    let old = output_id(&request_output(&mut model, &mut config, 1, 0), 0);
    with_cx(|cx| {
        model.thread.on_hist_load(
            "s",
            true,
            Ok(loaded(vec![shell_message(1, "replacement", "complete")])),
            cx,
        )
    });
    reply_output(&mut model, &mut config, &old, "stale reload", None);
    assert!(model.thread.shell_output.is_none());
    let old = output_id(&request_output(&mut model, &mut config, 1, 0), 0);
    model.thread.begin_rewind(1);
    reply_output(&mut model, &mut config, &old, "stale rewind", None);
    assert!(model.thread.shell_output.is_none());
    assert!(request_output(&mut model, &mut config, 1, 0).is_empty());
    model.thread.finish_rewind(true);
    assert!(request_output(&mut model, &mut config, 1, 0).is_empty());

    let mut model = output_model();
    let old = output_id(&request_output(&mut model, &mut config, 1, 0), 0);
    {
        let mut cx = Cx {
            tracker: &mut model.tracker,
            config: &mut config,
            now_ms: 1,
            effects: vec![],
        };
        model
            .sidebar
            .select_and_clear("repo", "other-session", &mut model.thread, &mut cx);
    }
    reply_output(&mut model, &mut config, &old, "wrong session", None);
    assert_eq!(
        model.thread.history_session.as_deref(),
        Some("other-session")
    );
    assert!(model.thread.shell_output.is_none());
}

#[test]
fn shell_output_disconnect_timeout_and_bad_page_allow_retry() {
    let mut config = Config::default();
    let mut model = output_model();
    let first = output_id(&request_output(&mut model, &mut config, 1, 0), 0);
    model.on_connection_lost(remoru_client::rpc::LocalFailure::Closed, &mut config, 1);
    let state = model.thread.shell_output.as_ref().unwrap();
    assert!(state.error && state.pending_id.is_none());
    reply_output(&mut model, &mut config, &first, "late", None);
    let retry = output_id(&request_output(&mut model, &mut config, 1, 5), 0);
    reply_output(&mut model, &mut config, &retry, "invalid", Some(0));
    assert!(model.thread.shell_output.as_ref().unwrap().error);
    output_id(&request_output(&mut model, &mut config, 1, 10), 0);
    model.tick(&mut config, 30_011);
    let state = model.thread.shell_output.as_ref().unwrap();
    assert!(state.error && state.pending_id.is_none());
    let rows = flatten(&model.thread, "s");
    assert!(rows.iter().any(|row| row.kind == RowKind::ShellOutputError));
    assert!(rows.iter().any(|row| row.kind == RowKind::ShellOutputLoad));
}

#[test]
fn shell_output_projection_bounds_rows_and_preserves_text() {
    let mut config = Config::default();
    let mut model = output_model();
    let id = output_id(&request_output(&mut model, &mut config, 1, 0), 0);
    let data = format!(
        "{}{}{}",
        "\n".repeat(128 * 1024),
        "😀".repeat(32_000),
        "\nend"
    );
    reply_output(&mut model, &mut config, &id, &data, None);
    let rows = flatten(&model.thread, "s");
    let output: Vec<_> = rows
        .iter()
        .filter(|r| r.kind == RowKind::ShellLine)
        .collect();
    assert!(output.len() < 1100);
    assert!(
        output
            .iter()
            .all(|r| r.text.len() <= 4096 && r.text.matches('\n').count() <= 256)
    );
    assert_eq!(
        output.iter().map(|r| r.text.as_str()).collect::<String>(),
        data
    );
}

#[test]
fn failed_history_load_clears_old_history() {
    with_cx(|cx| {
        let mut t = Thread::default();
        t.on_hist_load("s", true, Ok(loaded(vec![message(1, "old")])), cx);
        t.on_hist_load(
            "s",
            true,
            Err(remoru_protocol::ErrorBody {
                code: remoru_protocol::ErrorCode::Internal,
                message: "failed".into(),
                details: None,
            }),
            cx,
        );
        assert!(t.history.is_empty());
        assert!(!t.has_more);
    });
}
