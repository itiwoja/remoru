use remoru_client::view::thread::file_edit_fields;

#[test]
fn file_edit_counts_are_separate_from_paths_with_spaces() {
    assert_eq!(
        file_edit_fields("src/a file.rs  +12 −2"),
        Some(("src/a file.rs", "+12", "−2"))
    );
    assert_eq!(file_edit_fields("not a file edit"), None);
}

#[test]
fn command_cards_do_not_mislabel_other_tools() {
    use remoru_client::view::thread::is_command_tool;
    assert!(is_command_tool("bash  npm test"));
    assert!(is_command_tool("  $ npm test"));
    assert!(!is_command_tool("read  src/main.rs"));
}

#[test]
fn file_edit_totals_cover_each_contiguous_group() {
    use remoru_client::view::thread::file_edit_totals;
    let rows = [
        (true, "a  +12 −2"),
        (true, "b  +24 −0"),
        (false, "command"),
        (true, "c  +3 −1"),
    ];
    assert_eq!(
        file_edit_totals(&rows),
        vec![Some((36, 2)), None, None, Some((3, 1))]
    );
    assert_eq!(
        file_edit_totals(&[(true, "invalid"), (true, "x  +2 −3")]),
        vec![Some((2, 3)), None]
    );
}

#[test]
fn pending_history_load_displays_loading() {
    use remoru_client::{
        app::AppModel,
        config::{Config, Language},
        rpc::ReqKind,
        sidebar::Selection,
        ui::{AppWindow, ThreadState},
        view::thread,
    };
    use slint::{ComponentHandle, Model};
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .unwrap();
    let window = AppWindow::new().unwrap();
    let mut model = AppModel::new(Config::default(), Language::En);
    model.main.sidebar.selected = Some(Selection {
        repo_id: "repo".into(),
        session_id: "s".into(),
    });
    model.main.tracker.track(
        "id".into(),
        ReqKind::HistLoad {
            session_id: "s".into(),
            generation: model.main.sidebar.load_gen(),
        },
        0,
    );
    thread::sync(&window, &model);
    let row = window
        .global::<ThreadState>()
        .get_rows()
        .row_data(0)
        .unwrap();
    assert_eq!(row.text.as_str(), "Loading…");
    model.main.tick(&mut model.config, 31_000);
    thread::sync(&window, &model);
    let row = window
        .global::<ThreadState>()
        .get_rows()
        .row_data(0)
        .unwrap();
    assert_eq!(row.text.as_str(), "Could not load history");

    model.main.thread.history_error_session = None;
    model.main.thread.history_session = Some("s".into());
    model.main.thread.history = vec![serde_json::from_value(serde_json::json!({
        "seq":1,"role":"user","kind":"shell","content":"echo", "status":"complete", "createdAt":""
    })).unwrap()];
    thread::sync(&window, &model);
    let rows = window.global::<ThreadState>().get_rows();
    assert!((0..rows.row_count()).any(|i| {
        rows.row_data(i).is_some_and(|r| {
            r.kind == "ShellOutputLoad" && r.text == "Show saved output" && r.seq == "1"
        })
    }));
    model.main.thread.shell_output = Some(remoru_client::thread::ShellHistoryOutput {
        session_id: "s".into(),
        seq: 1,
        page_offset: 0,
        next_offset: Some(4),
        text: "test".into(),
        started: true,
        pending_id: None,
        error: false,
    });
    thread::sync(&window, &model);
    let rows = window.global::<ThreadState>().get_rows();
    assert!((0..rows.row_count()).any(|i| {
        rows.row_data(i).is_some_and(|r| {
            r.kind == "ShellOutputMore" && r.text == "Show more output" && r.seq == "1"
        })
    }));
    assert!((0..rows.row_count()).any(|i| {
        rows.row_data(i)
            .is_some_and(|r| r.kind == "ShellLine" && r.text == "test")
    }));
    let output = model.main.thread.shell_output.as_mut().unwrap();
    output.page_offset = 4;
    output.next_offset = None;
    thread::sync(&window, &model);
    let rows = window.global::<ThreadState>().get_rows();
    assert!((0..rows.row_count()).any(|i| {
        rows.row_data(i).is_some_and(|r| {
            r.kind == "ShellOutputPageNotice" && r.text == "Earlier pages are not shown."
        })
    }));
    assert!((0..rows.row_count()).any(|i| {
        rows.row_data(i).is_some_and(|r| {
            r.kind == "ShellOutputFirst"
                && r.text == "Show the first page of output"
                && r.seq == "1"
        })
    }));
}
