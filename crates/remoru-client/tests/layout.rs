use remoru_client::layout::{Pane, WidthKey, clamp_width, key_width, shortcut, width_key};

#[test]
fn widths_are_rounded_and_constrained_by_pane_and_window() {
    assert_eq!(clamp_width(Pane::Sidebar, 199.0, 1400.0, 0.0), 200);
    assert_eq!(clamp_width(Pane::Sidebar, 300.5, 1400.0, 0.0), 301);
    assert_eq!(clamp_width(Pane::Sidebar, 900.0, 1400.0, 0.0), 480);
    assert_eq!(clamp_width(Pane::Files, 1000.0, 1400.0, 0.0), 900);
    assert_eq!(clamp_width(Pane::Files, 600.0, 900.0, 264.0), 280);
}

#[test]
fn keys_follow_pane_direction_and_reset() {
    assert_eq!(key_width(Pane::Sidebar, 300, WidthKey::Right), 316);
    assert_eq!(key_width(Pane::Sidebar, 300, WidthKey::Left), 284);
    assert_eq!(key_width(Pane::Files, 400, WidthKey::Left), 416);
    assert_eq!(key_width(Pane::Files, 400, WidthKey::Right), 384);
    assert_eq!(key_width(Pane::Sidebar, 300, WidthKey::Reset), 264);
    assert_eq!(key_width(Pane::Files, 300, WidthKey::Reset), 400);
}

#[test]
fn shortcuts_require_only_control() {
    assert_eq!(shortcut("b", true, false, false), Some(Pane::Sidebar));
    assert_eq!(shortcut("E", true, false, false), Some(Pane::Files));
    assert_eq!(shortcut("b", false, false, false), None);
    assert_eq!(shortcut("b", true, true, false), None);
    assert_eq!(shortcut("e", true, false, true), None);
}

#[test]
fn handle_key_interpretation_ignores_other_keys() {
    assert_eq!(width_key("\u{f702}"), Some(WidthKey::Left));
    assert_eq!(width_key("\u{f703}"), Some(WidthKey::Right));
    assert_eq!(width_key("\n"), Some(WidthKey::Reset));
    assert_eq!(width_key("x"), None);
}
