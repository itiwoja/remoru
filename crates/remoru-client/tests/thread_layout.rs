use remoru_client::ui::{AppWindow, MainState, ThreadRowView, ThreadState};
use slint::{ComponentHandle, ModelRc, PhysicalSize, VecModel};
use std::rc::Rc;

#[test]
fn long_user_message_reserves_space_for_its_narrower_bubble() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .unwrap();
    let window = AppWindow::new().unwrap();
    window.set_show_connect_screen(false);
    let main = window.global::<MainState>();
    main.set_sidebar_open(false);
    main.set_files_open(false);
    let thread = window.global::<ThreadState>();
    let long = "long message with enough words to wrap ".repeat(14);
    let rows = ModelRc::from(Rc::new(VecModel::from(vec![
        ThreadRowView {
            kind: "User".into(),
            text: long.into(),
            seq: "1".into(),
            ..Default::default()
        },
        ThreadRowView {
            kind: "Assistant".into(),
            text: "following message".into(),
            ..Default::default()
        },
    ])));
    thread.set_rows(rows);
    window.window().set_size(PhysicalSize::new(480, 640));
    window.show().unwrap();
    let image = window.window().take_snapshot().unwrap();
    let mut bottom = 0;
    let mut next = usize::MAX;
    for y in 0..image.height() as usize {
        for x in 72..450 {
            let p = image.as_slice()[y * image.width() as usize + x];
            if x >= 410 && p.r > p.g.saturating_add(10) && p.g > p.b.saturating_add(5) {
                bottom = y;
            }
            if x < 120 && p.r < 100 && p.g < 100 && p.b < 100 {
                next = next.min(y);
            }
        }
    }
    assert!(
        bottom > 50 && next != usize::MAX && next > bottom,
        "bubble bottom={bottom}, next text={next}"
    );
}
