//! 実際の TextInput にキー・クリック・IME を送って、表示とモデルが一致することを確かめる。
use i_slint_backend_testing::ElementHandle;
use remoru_client::{
    app::AppModel,
    config::{Config, Language},
    files::OpenFile,
    ui::{AppWindow, MainState},
    view, wire,
};
use slint::{ComponentHandle, Model, platform::Key};
use std::sync::{Arc, Mutex};

struct Env {
    window: AppWindow,
    ctx: wire::Ctx,
    #[allow(dead_code)]
    rx: tokio::sync::mpsc::UnboundedReceiver<remoru_client::conn::ConnCommand>,
}

fn env(text: &str) -> Env {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .unwrap();
    let window = AppWindow::new().unwrap();
    window
        .window()
        .set_size(slint::PhysicalSize::new(1400, 900));
    window
        .global::<remoru_client::ui::Tr>()
        .set_s(remoru_client::strings::strings_for(Language::En));
    window.set_show_connect_screen(false);
    window.show().unwrap();
    let mut model = AppModel::new(Config::default(), Language::En);
    model.main.files.open = Some(OpenFile {
        session_id: "s".into(),
        path: "x.txt".into(),
        base_rev: "r".into(),
        base_content: text.into(),
    });
    view::files::sync(&window, &mut model);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = wire::Ctx {
        model: Arc::new(Mutex::new(model)),
        cmd_tx: tx,
        config_path: None,
    };
    wire::files::bind(&window, &ctx);
    let env = Env { window, ctx, rx };
    env.settle();
    env.focus(0);
    env
}

impl Env {
    fn settle(&self) {
        for _ in 0..3 {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
            slint::platform::update_timers_and_animations();
        }
    }
    fn inputs(&self) -> Vec<ElementHandle> {
        let count = self
            .window
            .global::<MainState>()
            .get_editor_rows()
            .row_count();
        (1..=count)
            .filter_map(|n| {
                ElementHandle::find_by_accessible_label(&self.window, &n.to_string()).next()
            })
            .collect()
    }
    fn focus(&self, line: usize) {
        self.click(line);
    }
    fn texts(&self) -> Vec<String> {
        self.inputs()
            .iter()
            .map(|e| e.accessible_value().unwrap_or_default().to_string())
            .collect()
    }
    fn typed(&self, s: &str) {
        for ch in s.chars() {
            let text: slint::SharedString = ch.into();
            self.window
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
            self.window
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
        }
        self.settle();
    }
    fn key(&self, key: Key) {
        let text: slint::SharedString = key.into();
        self.window
            .window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
        self.window
            .window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
        self.settle();
    }
    /// 修飾キーを押したまま `text`（1 文字または特殊キー）を押す。
    fn combo(&self, modifiers: &[Key], text: &str) {
        let press = |t: slint::SharedString| {
            self.window
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: t })
        };
        let release = |t: slint::SharedString| {
            self.window
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: t })
        };
        for m in modifiers {
            press((*m).into());
        }
        press(text.into());
        release(text.into());
        for m in modifiers.iter().rev() {
            release((*m).into());
        }
        self.settle();
    }
    fn click(&self, line: usize) {
        // 前のクリックとの間を空けて、ダブルクリック（単語選択）にしない。
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(2));
        self.inputs()[line].mock_single_click(slint::platform::PointerEventButton::Left);
        self.settle();
    }
    fn with_editor<T>(
        &self,
        f: impl FnOnce(&mut remoru_client::file_editor::FileEditor) -> T,
    ) -> T {
        let mut m = self.ctx.model.lock().unwrap();
        f(&mut m.main.file_editor.as_mut().unwrap().2)
    }
    fn model_text(&self) -> String {
        let m = self.ctx.model.lock().unwrap();
        m.main.file_editor.as_ref().unwrap().2.buffer.text()
    }
    fn rows(&self) -> Vec<String> {
        let rows = self.window.global::<MainState>().get_editor_rows();
        (0..rows.row_count())
            .map(|i| rows.row_data(i).unwrap().text.to_string())
            .collect()
    }
}

fn assert_consistent(e: &Env) {
    assert_eq!(e.texts(), e.rows(), "TextInput と行のモデルが違う");
    assert_eq!(e.rows().join("\n"), e.model_text().replace("\r\n", "\n"));
}

#[test]
fn enter_in_the_middle_of_a_line_keeps_inputs_and_model_equal() {
    let e = env("abc\ndef");
    e.typed("xy");
    e.key(Key::LeftArrow);
    e.key(Key::LeftArrow);
    e.key(Key::Return);
    assert_eq!(e.texts(), ["abc", "xy", "def"]);
    assert_consistent(&e);
    e.typed("Z");
    assert_eq!(e.texts(), ["abc", "Zxy", "def"]);
    assert_consistent(&e);
}

#[test]
fn typing_over_a_multi_line_selection_replaces_it() {
    let e = env("abc\ndef\nghi");
    e.combo(
        &[Key::Shift],
        &String::from(slint::SharedString::from(Key::DownArrow)),
    );
    e.combo(
        &[Key::Shift],
        &String::from(slint::SharedString::from(Key::DownArrow)),
    );
    assert!(e.with_editor(|ed| ed.buffer.selection().is_some()));
    e.typed("Q");
    assert_eq!(e.texts(), ["abcQ"]);
    assert_consistent(&e);
}

fn sp(key: Key) -> String {
    String::from(slint::SharedString::from(key))
}

#[test]
fn tab_keeps_a_multi_line_selection_and_shift_tab_works_on_it() {
    let e = env("a\nb\nc");
    e.key(Key::Home);
    e.combo(&[Key::Shift], &sp(Key::DownArrow));
    e.combo(&[Key::Shift], &sp(Key::End));
    let before = e.with_editor(|ed| ed.buffer.selection());
    assert!(before.is_some());
    e.key(Key::Tab);
    assert_ne!(e.model_text(), "a\nb\nc");
    assert!(
        e.with_editor(|ed| ed.buffer.selection().is_some()),
        "Tab で選択が消えた"
    );
    assert_consistent(&e);
    e.combo(&[Key::Shift], &sp(Key::Backtab));
    assert_eq!(e.model_text(), "a\nb\nc");
    assert!(e.with_editor(|ed| ed.buffer.selection().is_some()));
    assert_consistent(&e);
}

#[test]
fn click_after_select_all_clears_the_selection_even_at_the_same_position() {
    let e = env("abc\ndef");
    e.click(1);
    e.combo(&[Key::Control], "a");
    assert!(e.with_editor(|ed| ed.buffer.selection().is_some()));
    // Ctrl+A の後のカーソルは文書の末尾。同じ行（末尾）をクリックする。
    e.click(1);
    assert!(
        e.with_editor(|ed| ed.buffer.selection().is_none()),
        "同じ位置のクリックで選択が外れない"
    );
    e.typed("Z");
    assert_eq!(e.model_text(), "abc\ndefZ");
    assert_consistent(&e);
    // 別の行をクリックしても、続く文字はそこに入る。
    e.combo(&[Key::Control], "a");
    e.click(0);
    assert!(e.with_editor(|ed| ed.buffer.selection().is_none()));
    e.typed("Y");
    assert_eq!(e.model_text(), "abcY\ndefZ");
    assert_consistent(&e);
}

/// preedit（変換中の文字）は、公開の API からは起こせない。
/// `WindowEvent` には変換の更新がなく、`InternalKeyEvent`（`KeyEventType::UpdateComposition`）は
/// `i-slint-backend-testing` の `internal` 機能と `i-slint-core` への依存が要るため（Cargo.toml を変えない範囲では届かない）。
/// そこで、Slint の `changed preedit-text` が呼ぶ `file_ime_start` と、確定で呼ばれる `file_edited` を、
/// 画面の順（開始 → 確定）で、実際の TextInput がある画面に向けて呼ぶ。
#[test]
fn ime_start_clears_the_selection_and_commit_is_a_plain_line_replace() {
    let e = env("abc\ndef\nghi");
    e.combo(&[Key::Shift], &sp(Key::DownArrow));
    assert!(e.with_editor(|ed| ed.buffer.selection().is_some()));
    let state = e.window.global::<MainState>();
    state.invoke_file_ime_start(1);
    e.settle();
    assert!(e.with_editor(|ed| ed.buffer.selection().is_none()));
    assert_eq!(e.model_text(), "abc\nghi");
    assert_eq!(e.texts(), ["abc", "ghi"]);
    assert_consistent(&e);
    // 確定：行をそのまま取り込む。
    state.invoke_file_edited(0, "abcか".into(), 6);
    e.settle();
    assert_eq!(e.model_text(), "abcか\nghi");
    assert_eq!(e.rows(), ["abcか", "ghi"]);
    // 同じ行の中の選択（行の途中）でも、開始で選択を消す。
    e.with_editor(|ed| {
        ed.buffer
            .set_cursor(remoru_client::editor::Pos { line: 1, col: 0 }, false);
        ed.buffer
            .set_cursor(remoru_client::editor::Pos { line: 1, col: 2 }, true);
    });
    state.invoke_file_ime_start(1);
    e.settle();
    assert_eq!(e.model_text(), "abcか\ni");
    assert_eq!(e.texts(), ["abcか", "i"]);
}

fn label_of(key: &str) -> String {
    remoru_client::i18n::text(Language::En, key)
}

fn find_label(window: &AppWindow, label: &str) -> Option<ElementHandle> {
    ElementHandle::find_by_accessible_label(window, label).next()
}

fn next_send(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<remoru_client::conn::ConnCommand>,
) -> Option<String> {
    match rx.try_recv() {
        Ok(remoru_client::conn::ConnCommand::Send { kind, .. }) => Some(kind),
        _ => None,
    }
}

/// ツリーの行は、表示された要素を押して開く（Web の `.fnode` と同じ）。
#[test]
fn tree_rows_are_shown_and_clicking_one_opens_the_file() {
    use remoru_client::app::Effect;
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .unwrap();
    let window = AppWindow::new().unwrap();
    window
        .window()
        .set_size(slint::PhysicalSize::new(1400, 900));
    window
        .global::<remoru_client::ui::Tr>()
        .set_s(remoru_client::strings::strings_for(Language::En));
    window.set_show_connect_screen(false);
    window.show().unwrap();
    let mut model = AppModel::new(Config::default(), Language::En);
    model.main.layout.files_open = true;
    {
        let remoru_client::app::AppModel { main, config, .. } = &mut model;
        let mut cx = remoru_client::main_model::Cx {
            tracker: &mut main.tracker,
            config,
            now_ms: 0,
            effects: vec![],
        };
        main.sidebar.select_worktree("r", "s1", &mut cx);
    }
    let mut effects = model.main.sync_files(&mut model.config, 0);
    let welcome = remoru_protocol::conn::ConnWelcome {
        host_version: "0".into(),
        current_seq: 0,
        capabilities: vec![],
        active_runs: vec![],
    };
    effects.extend(model.main.on_welcome(&welcome, &mut model.config, 0));
    let list = effects
        .into_iter()
        .rev()
        .find_map(|e| match e {
            Effect::Send { id, kind, .. } if kind == "file.list" => Some(id),
            _ => None,
        })
        .unwrap();
    let reply = remoru_protocol::Envelope {
        v: remoru_protocol::PROTOCOL_VERSION,
        id: "host".into(),
        kind: "file.list".into(),
        r#ref: Some(list),
        seq: None,
        data: serde_json::json!({ "entries": [
            { "name": "src", "kind": "dir" },
            { "name": "a.txt", "kind": "file" },
        ]}),
        error: None,
    };
    model.main.on_message(&reply, &mut model.config, 1);
    view::files::sync(&window, &mut model);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = wire::Ctx {
        model: Arc::new(Mutex::new(model)),
        cmd_tx: tx,
        config_path: None,
    };
    wire::files::bind(&window, &ctx);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    slint::platform::update_timers_and_animations();
    assert!(find_label(&window, "src").is_some(), "フォルダの行が出ない");
    let file = find_label(&window, "a.txt").expect("ファイルの行が出ない");
    file.mock_single_click(slint::platform::PointerEventButton::Left);
    assert_eq!(next_send(&mut rx).as_deref(), Some("file.read"));
}

/// 衝突確認のモーダル：3 つのボタンとエラーが表示され、押すと対応する操作になる。
#[test]
fn conflict_modal_shows_buttons_and_error_inside() {
    let mut e = env("one\ntwo");
    {
        let mut m = e.ctx.model.lock().unwrap();
        m.main.files.conflict = Some(remoru_client::files::Conflict {
            session_id: "s".into(),
            path: "x.txt".into(),
            draft_content: "edit".into(),
            current_rev: "r2".into(),
            current_content: "latest".into(),
            busy: false,
            error: Some("error.fileConflict"),
        });
        view::files::sync(&e.window, &mut m);
    }
    e.settle();
    let error = format!(
        "{}: {}",
        label_of("files.saveFailed"),
        label_of("error.fileConflict")
    );
    assert!(
        find_label(&e.window, &error).is_some(),
        "モーダルの中にエラーが出ない"
    );
    for key in ["files.conflictTitle", "files.conflictDesc"] {
        assert!(find_label(&e.window, &label_of(key)).is_some(), "{key}");
    }
    assert!(find_label(&e.window, &label_of("files.conflictReload")).is_some());
    assert!(find_label(&e.window, &label_of("common.cancel")).is_some());
    find_label(&e.window, &label_of("files.conflictOverwrite"))
        .expect("上書きのボタン")
        .mock_single_click(slint::platform::PointerEventButton::Left);
    assert_eq!(next_send(&mut e.rx).as_deref(), Some("file.save"));
    assert!(e.window.global::<MainState>().get_conflict_busy());
    // キャンセルで閉じる（保存中は閉じない）。
    {
        let mut m = e.ctx.model.lock().unwrap();
        m.main.files.conflict.as_mut().unwrap().busy = false;
        view::files::sync(&e.window, &mut m);
    }
    e.settle();
    find_label(&e.window, &label_of("common.cancel"))
        .unwrap()
        .mock_single_click(slint::platform::PointerEventButton::Left);
    e.settle();
    assert!(e.ctx.model.lock().unwrap().main.files.conflict.is_none());
    assert!(find_label(&e.window, &label_of("files.conflictOverwrite")).is_none());
}

#[test]
fn dragging_in_a_row_selects_in_the_buffer() {
    let e = env("abcdef\nxyz");
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(2));
    let input = &e.inputs()[0];
    let pos = input.absolute_position();
    input.mock_drag(
        slint::LogicalPosition::new(pos.x + 1.0, pos.y + 5.0),
        slint::platform::PointerEventButton::Left,
    );
    e.settle();
    let selection = e.with_editor(|ed| ed.buffer.selection());
    assert!(selection.is_some(), "ドラッグの選択が Buffer に届かない");
    e.typed("Q");
    assert_eq!(e.model_text(), "Q\nxyz");
    assert_consistent(&e);
}

impl Env {
    /// 行 `line` の、表示上の列 `cols`（半角 1 文字 = 1.0）の位置を実際に押す。
    fn press_at(&self, line: usize, cols: f32, shift: bool) {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(2));
        let input = &self.inputs()[line];
        let pos = input.absolute_position();
        let width = self.window.global::<MainState>().get_editor_char_width();
        let at = slint::LogicalPosition::new(pos.x + cols * width, pos.y + 10.0);
        let w = self.window.window();
        if shift {
            w.dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: Key::Shift.into(),
            });
        }
        w.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: at });
        w.dispatch_event(slint::platform::WindowEvent::PointerPressed {
            position: at,
            button: slint::platform::PointerEventButton::Left,
        });
        w.dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: at,
            button: slint::platform::PointerEventButton::Left,
        });
        if shift {
            w.dispatch_event(slint::platform::WindowEvent::KeyReleased {
                text: Key::Shift.into(),
            });
        }
        self.settle();
    }
}

#[test]
fn clicking_the_empty_last_line_after_select_all_clears_the_selection() {
    let e = env("abc\n");
    e.combo(&[Key::Control], "a");
    assert!(e.with_editor(|ed| ed.buffer.selection().is_some()));
    e.press_at(1, 0.0, false);
    assert!(e.with_editor(|ed| ed.buffer.selection().is_none()));
    e.typed("Z");
    assert_eq!(e.model_text(), "abc\nZ");
    assert_consistent(&e);
}

#[test]
fn clicking_inside_a_line_during_a_selection_places_the_cursor_by_display_columns() {
    let e = env("abc\nあいうえ\nxyz");
    e.combo(&[Key::Control], "a");
    // 全角 2 文字ぶん（4 列）の位置。
    e.press_at(1, 4.2, false);
    assert!(e.with_editor(|ed| ed.buffer.selection().is_none()));
    assert_eq!(
        e.with_editor(|ed| ed.buffer.cursor()),
        remoru_client::editor::Pos { line: 1, col: 6 }
    );
    e.typed("Z");
    assert_eq!(e.model_text(), "abc\nあいZうえ\nxyz");
    assert_consistent(&e);
}

#[test]
fn shift_click_during_a_selection_extends_it() {
    let e = env("abc\ndef\nghi");
    e.press_at(0, 1.0, false);
    e.combo(&[Key::Shift], &sp(Key::DownArrow));
    e.press_at(2, 2.0, true);
    use remoru_client::editor::Pos;
    assert_eq!(
        e.with_editor(|ed| ed.buffer.selection()),
        Some((Pos { line: 0, col: 1 }, Pos { line: 2, col: 2 }))
    );
}

#[test]
fn dragging_across_rows_selects_several_lines() {
    let e = env("abc\ndef\nghi");
    // 選択の無い状態では TextInput がドラッグを受けるので、行の外には広がらない（Slint の TextInput の作り）。
    // 選択がある間は、行の上の TouchArea が受けて行をまたぐ。
    e.combo(&[Key::Shift], &sp(Key::DownArrow));
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(2));
    let a = e.inputs()[0].absolute_position();
    let b = e.inputs()[2].absolute_position();
    e.inputs()[0].mock_drag(
        slint::LogicalPosition::new(b.x + 5.0, b.y + 10.0),
        slint::platform::PointerEventButton::Left,
    );
    let _ = a;
    e.settle();
    let sel = e.with_editor(|ed| ed.buffer.selection());
    assert_eq!(e.with_editor(|ed| ed.buffer.cursor().line), 2);
    assert!(
        sel.is_some_and(|(s, t)| s.line != t.line),
        "行をまたぐ選択にならない: {sel:?}"
    );
}
