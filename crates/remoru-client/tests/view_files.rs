use remoru_client::{
    app::AppModel,
    config::{Config, Language},
    ui::{AppWindow, MainState, ThreadState},
    view,
};
use slint::{ComponentHandle, Model};

#[test]
fn file_view_reflects_open_file_and_conflict() {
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
    model.main.files.open = Some(remoru_client::files::OpenFile {
        session_id: "s".into(),
        path: "x.txt".into(),
        base_rev: "r".into(),
        base_content: "one\ntwo".into(),
    });
    view::files::sync(&window, &mut model);
    let state = window.global::<MainState>();
    assert_eq!(state.get_file_path(), "x.txt");
    assert_eq!(state.get_editor_rows().row_count(), 2);
    assert_eq!(state.get_file_stats(), "2 lines");
    model.main.files.set_draft("s", "x.txt", "one\nchanged");
    view::files::sync(&window, &mut model);
    assert_eq!(state.get_file_stats(), "+1 −1");
    assert!(state.get_editor_rows().row_data(1).unwrap().added);
    {
        let editor = &mut model.main.file_editor.as_mut().unwrap().2;
        editor
            .buffer
            .set_cursor(remoru_client::editor::Pos { line: 0, col: 1 }, false);
        editor
            .buffer
            .set_cursor(remoru_client::editor::Pos { line: 1, col: 2 }, true);
    }
    // 画面と同じ順：変換の開始で選択を消し（"o" + "anged" が 1 行になる）、確定はその行の置き換え
    remoru_client::wire::files::start_composition(&window, &mut model, 1);
    assert_eq!(
        model.main.file_editor.as_ref().unwrap().2.buffer.text(),
        "oanged"
    );
    remoru_client::wire::files::apply_line_edit(&window, &mut model, 0, "o日本anged", 7);
    assert_eq!(
        model.main.file_editor.as_ref().unwrap().2.buffer.text(),
        "o日本anged"
    );
    let large = "01234567890123456789012345678901234567890123456789\n".repeat(40_000);
    model.main.files.open.as_mut().unwrap().base_content = large;
    model.main.files.set_draft(
        "s",
        "x.txt",
        &model.main.files.open.as_ref().unwrap().base_content.clone(),
    );
    view::files::sync(&window, &mut model);
    let started = std::time::Instant::now();
    remoru_client::wire::files::apply_line_edit(&window, &mut model, 20_000, "changed", 7);
    view::files::sync(&window, &mut model);
    // 4 万行でも 1 キーが全行の作り直しにならないこと。debug ビルドと共有ランナーでも落ちない余裕を見る
    assert!(
        started.elapsed() < std::time::Duration::from_millis(100),
        "one key took {:?}",
        started.elapsed()
    );
    assert_eq!(
        state.get_editor_rows().row_data(20_000).unwrap().text,
        "changed"
    );
    model.main.files.conflict = Some(remoru_client::files::Conflict {
        session_id: "s".into(),
        path: "x.txt".into(),
        draft_content: "edit".into(),
        current_rev: "r2".into(),
        current_content: "latest".into(),
        busy: false,
        error: Some("error.fileConflict"),
    });
    view::files::sync(&window, &mut model);
    assert!(state.get_file_conflict());
    assert_eq!(
        state.get_conflict_error(),
        "Could not save the file: The file was changed elsewhere"
    );
    model.main.sidebar.selected = Some(remoru_client::sidebar::Selection {
        repo_id: "r".into(),
        session_id: "s".into(),
    });
    model.main.files.conflict_cancel();
    view::thread::sync(&window, &model);
    let rows = window.global::<ThreadState>().get_rows();
    assert!((0..rows.row_count()).any(|i| rows.row_data(i).unwrap().kind == "ConflictNote"));

    // Exercise the same callbacks as the editor, including a save sent through wire.
    model.main.files.open.as_mut().unwrap().base_content = "one\ntwo".into();
    model.main.files.set_draft("s", "x.txt", "one\ntwo");
    let remoru_client::app::AppModel { main, config, .. } = &mut model;
    let mut cx = remoru_client::main_model::Cx {
        tracker: &mut main.tracker,
        config,
        now_ms: 0,
        effects: vec![],
    };
    main.files.on_welcome(&mut cx);
    view::files::sync(&window, &mut model);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = remoru_client::wire::Ctx {
        model: std::sync::Arc::new(std::sync::Mutex::new(model)),
        cmd_tx: tx,
        config_path: None,
    };
    remoru_client::wire::files::bind(&window, &ctx);
    assert!(state.invoke_file_key(0, 0, 0, "a".into(), true, false, false, "".into()));
    state.invoke_file_cursor(1, 3, 3);
    assert!(
        ctx.model
            .lock()
            .unwrap()
            .main
            .file_editor
            .as_ref()
            .unwrap()
            .2
            .buffer
            .selection()
            .is_none()
    );
    assert!(state.invoke_file_key(
        0,
        3,
        3,
        slint::platform::Key::Return.into(),
        false,
        false,
        false,
        "".into()
    ));
    assert_eq!(state.get_editor_rows().row_count(), 3);
    assert!(state.invoke_file_key(
        1,
        0,
        0,
        slint::platform::Key::Backspace.into(),
        false,
        false,
        false,
        "".into()
    ));
    assert_eq!(state.get_editor_rows().row_count(), 2);
    assert!(state.invoke_file_key(
        0,
        3,
        3,
        slint::platform::Key::DownArrow.into(),
        false,
        true,
        false,
        "".into()
    ));
    // 2 行目の TextInput には Buffer と同じ選択（行頭〜カーソル）が映っている：cursor 3・anchor 0
    assert!(state.invoke_file_key(1, 3, 0, "c".into(), true, false, false, "".into()));
    assert_eq!(state.get_editor_clipboard(), "\ntwo");
    state.invoke_file_paste(1, 3, 0, "\nx\ny".into());
    assert_eq!(state.get_editor_rows().row_count(), 3);
    assert!(state.invoke_file_key(2, 1, 1, "s".into(), true, false, false, "".into()));
    assert!(
        matches!(rx.try_recv(), Ok(remoru_client::conn::ConnCommand::Send { kind, .. }) if kind == "file.save")
    );
}
