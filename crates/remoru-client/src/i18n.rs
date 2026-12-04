//! 文言辞書（i18n/ja.json・en.json を `include_str!` で埋め込む）。
//!
//! `.slint` からは build.rs が作る `Strings` 構造体のフィールドとして参照する（crate::strings）。
//! ここは Rust 側から文言を引くときと、言語を決めるときに使う。

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::config::Language;

const JA_JSON: &str = include_str!("../../../i18n/ja.json");
const EN_JSON: &str = include_str!("../../../i18n/en.json");

static JA_DICT: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    // 埋め込んだ JSON は scripts/check-i18n.mjs で検証済みのためパース失敗は起こり得ない。
    serde_json::from_str(JA_JSON).expect("i18n/ja.json のパースに失敗")
});

static EN_DICT: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    // 埋め込んだ JSON は scripts/check-i18n.mjs で検証済みのためパース失敗は起こり得ない。
    serde_json::from_str(EN_JSON).expect("i18n/en.json のパースに失敗")
});

fn dict(lang: Language) -> &'static HashMap<String, String> {
    match lang {
        Language::Ja => &JA_DICT,
        Language::En => &EN_DICT,
    }
}

/// OS のロケール（`ja`・`ja-JP` など）から言語を決める。ja で始まれば Ja、ほかは En。
pub fn language_from_locale(locale: Option<&str>) -> Language {
    let is_ja = locale
        .map(str::trim)
        .and_then(|s| s.split(['-', '_', '.', '@']).next())
        .is_some_and(|tag| tag.eq_ignore_ascii_case("ja"));
    if is_ja { Language::Ja } else { Language::En }
}

/// 設定に言語があればそれ、無ければ OS のロケールから決める。
pub fn resolve_language(configured: Option<Language>) -> Language {
    configured.unwrap_or_else(|| language_from_locale(sys_locale::get_locale().as_deref()))
}

/// キーの文言。無いキーはキーそのものを返す。
pub fn text(lang: Language, key: &str) -> String {
    dict(lang)
        .get(key)
        .cloned()
        .unwrap_or_else(|| key.to_string())
}

/// `{name}` を差し込む。
pub fn format(lang: Language, key: &str, args: &[(&str, &str)]) -> String {
    let template = text(lang, key);
    substitute(&template, args)
}

fn substitute(template: &str, args: &[(&str, &str)]) -> String {
    if args.is_empty() || !template.contains('{') {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let placeholder = &after_open[..close];
        if let Some(nested_open) = placeholder.find('{') {
            out.push('{');
            out.push_str(&placeholder[..nested_open]);
            rest = &after_open[nested_open..];
            continue;
        }
        if let Some((_, value)) = args.iter().find(|(name, _)| *name == placeholder) {
            out.push_str(value);
        } else {
            out.push('{');
            out.push_str(placeholder);
            out.push('}');
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_from_locale_cases() {
        assert_eq!(language_from_locale(Some("ja")), Language::Ja);
        assert_eq!(language_from_locale(Some("ja-JP")), Language::Ja);
        assert_eq!(language_from_locale(Some("ja_JP.UTF-8")), Language::Ja);
        assert_eq!(language_from_locale(Some("JA-JP")), Language::Ja);
        assert_eq!(language_from_locale(Some("en-US")), Language::En);
        assert_eq!(language_from_locale(None), Language::En);
        assert_eq!(language_from_locale(Some("")), Language::En);
        assert_eq!(language_from_locale(Some("fr-FR")), Language::En);
    }

    #[test]
    fn text_returns_localized_value_or_key() {
        assert_eq!(text(Language::Ja, "conn.title"), "ホストに接続");
        assert_eq!(text(Language::En, "conn.title"), "Connect to host");
        assert_eq!(
            text(Language::Ja, "no.such.key.example"),
            "no.such.key.example"
        );
        assert_eq!(
            text(Language::En, "no.such.key.example"),
            "no.such.key.example"
        );
    }

    #[test]
    fn format_substitutes_placeholders() {
        assert_eq!(
            format(
                Language::Ja,
                "chat.emptySub",
                &[("host", "dev-01"), ("path", "/work")]
            ),
            "dev-01 の /work で作業します"
        );
        assert_eq!(
            format(
                Language::En,
                "chat.emptySub",
                &[("host", "dev-01"), ("path", "/work")]
            ),
            "Working in /work on dev-01"
        );
        assert_eq!(
            format(Language::Ja, "shell.exit", &[("code", "127")]),
            "終了コード 127"
        );
        assert_eq!(
            format(Language::En, "files.lines", &[("n", "42")]),
            "42 lines"
        );

        // 差し込んだ値の中に別のプレースホルダがあっても二重展開されない
        assert_eq!(
            format(
                Language::Ja,
                "chat.emptySub",
                &[("host", "{path}"), ("path", "/work")]
            ),
            "{path} の /work で作業します"
        );

        // 渡されなかったプレースホルダはそのまま残る
        assert_eq!(format(Language::Ja, "shell.exit", &[]), "終了コード {code}");

        // 存在しないキーはキーをそのまま返す
        assert_eq!(
            format(Language::Ja, "unknown.key", &[("x", "1")]),
            "unknown.key"
        );
    }
}
