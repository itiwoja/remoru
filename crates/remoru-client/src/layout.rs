//! SCR-001 のペイン幅とキー操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Sidebar,
    Files,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidthKey {
    Left,
    Right,
    Reset,
}

pub fn clamp_width(pane: Pane, width: f32, window: f32, other: f32) -> u32 {
    let (min, max) = match pane {
        Pane::Sidebar => (200.0_f32, 480.0_f32),
        Pane::Files => (280.0_f32, 900.0_f32),
    };
    let max = min.max(max.min(window - other - 360.0));
    let width = if width.is_finite() { width } else { min };
    width.clamp(min, max).round() as u32
}

pub fn key_width(pane: Pane, current: u32, key: WidthKey) -> u32 {
    match (pane, key) {
        (Pane::Sidebar, WidthKey::Reset) => 264,
        (Pane::Files, WidthKey::Reset) => 400,
        (Pane::Sidebar, WidthKey::Right) | (Pane::Files, WidthKey::Left) => {
            current.saturating_add(16)
        }
        _ => current.saturating_sub(16),
    }
}

pub fn shortcut(key: &str, control: bool, shift: bool, alt: bool) -> Option<Pane> {
    if !control || shift || alt {
        return None;
    }
    if key.eq_ignore_ascii_case("b") {
        Some(Pane::Sidebar)
    } else if key.eq_ignore_ascii_case("e") {
        Some(Pane::Files)
    } else {
        None
    }
}

/// Slint のキー文字をペイン操作に変換する。
pub fn width_key(key: &str) -> Option<WidthKey> {
    match key {
        "\u{f702}" => Some(WidthKey::Left),
        "\u{f703}" => Some(WidthKey::Right),
        "\n" => Some(WidthKey::Reset),
        _ => None,
    }
}
