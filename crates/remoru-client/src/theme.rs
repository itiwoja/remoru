//! テーマと文字サイズ（ui/theme.slint の値の切り替え）。
//!
//! 仕様は docs/design/02_ui.md 冒頭と ui/mock/client.html（15〜60 行）。

use crate::config::{FontSize, ThemePref};

/// テーマ設定と OS のダークモード判定から、ダークテーマを使うかを決める。
/// `ThemePref::System` で OS から取得できない場合は `false`（ライト）。
pub fn resolve_dark(pref: ThemePref, os_dark: Option<bool>) -> bool {
    match pref {
        ThemePref::Light => false,
        ThemePref::Dark => true,
        ThemePref::System => os_dark.unwrap_or(false),
    }
}

/// 文字サイズ設定を px 値に変換する（13 / 14 / 15.5px）。
pub fn font_px(size: FontSize) -> f32 {
    match size {
        FontSize::Small => 13.0,
        FontSize::Normal => 14.0,
        FontSize::Large => 15.5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_dark_all_combinations() {
        assert!(!resolve_dark(ThemePref::Light, None));
        assert!(!resolve_dark(ThemePref::Light, Some(false)));
        assert!(!resolve_dark(ThemePref::Light, Some(true)));

        assert!(resolve_dark(ThemePref::Dark, None));
        assert!(resolve_dark(ThemePref::Dark, Some(false)));
        assert!(resolve_dark(ThemePref::Dark, Some(true)));

        assert!(resolve_dark(ThemePref::System, Some(true)));
        assert!(!resolve_dark(ThemePref::System, Some(false)));
        assert!(!resolve_dark(ThemePref::System, None));
    }

    #[test]
    fn font_px_three_levels() {
        assert_eq!(font_px(FontSize::Small), 13.0);
        assert_eq!(font_px(FontSize::Normal), 14.0);
        assert_eq!(font_px(FontSize::Large), 15.5);
    }
}
