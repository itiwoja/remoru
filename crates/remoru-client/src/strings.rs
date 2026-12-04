//! build.rs が i18n/ja.json から作る Slint の Strings 構造体を、言語ごとに埋める。
//!
//! 方式は docs/design/03_architecture.md「配置 > exe」。

use crate::config::Language;

include!(concat!(env!("OUT_DIR"), "/strings_gen.rs"));

pub use crate::i18n_ident::key_to_slint_ident;

/// 言語ごとの `Strings` を組み立てる。値は `crate::i18n::text` から引く。
pub fn strings_for(lang: Language) -> crate::ui::Strings {
    build_strings(|key| crate::i18n::text(lang, key))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    fn load_ja_keys() -> BTreeSet<String> {
        let raw = include_str!("../../../i18n/ja.json");
        let map: BTreeMap<String, String> =
            serde_json::from_str(raw).expect("i18n/ja.json のパースに失敗");
        map.into_keys().collect()
    }

    #[test]
    fn all_keys_match_ja_json() {
        let expected = load_ja_keys();
        let actual: BTreeSet<String> = ALL_KEYS.iter().map(|k| (*k).to_string()).collect();
        assert_eq!(ALL_KEYS.len(), actual.len(), "ALL_KEYS に重複がある");
        assert_eq!(actual, expected, "ALL_KEYS が i18n/ja.json と一致しない");
    }

    #[test]
    fn key_to_slint_ident_examples() {
        assert_eq!(key_to_slint_ident("app.name").as_deref(), Ok("app-name"));
        assert_eq!(
            key_to_slint_ident("conn.title").as_deref(),
            Ok("conn-title")
        );
        assert_eq!(
            key_to_slint_ident("chat.emptySub").as_deref(),
            Ok("chat-empty-sub")
        );
        assert_eq!(
            key_to_slint_ident("aiSignin.authUrlLabel").as_deref(),
            Ok("ai-signin-auth-url-label")
        );
        assert_eq!(
            key_to_slint_ident("settings.openAiSignin").as_deref(),
            Ok("settings-open-ai-signin")
        );
    }

    #[test]
    fn key_idents_have_no_collisions_and_are_valid() {
        let ja_keys = load_ja_keys();
        assert_eq!(KEY_IDENTS.len(), ja_keys.len());

        let mut seen_idents = BTreeSet::new();
        for &(key, generated_ident) in KEY_IDENTS {
            assert!(ja_keys.contains(key), "未知のキー: {key}");
            let ident = key_to_slint_ident(key)
                .unwrap_or_else(|e| panic!("辞書キーの変換に失敗: {key}: {e}"));
            assert_eq!(
                ident, generated_ident,
                "build.rs の変換結果と一致しない: {key}"
            );
            assert!(!ident.is_empty(), "識別子が空: {key}");
            assert!(
                ident.starts_with(|c: char| c.is_ascii_lowercase()),
                "識別子の先頭は英小文字であること: {ident}"
            );
            assert!(
                !ident.ends_with('-') && !ident.contains("--"),
                "識別子に連続・末尾ハイフンがある: {ident}"
            );
            assert!(
                ident
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "Slint 識別子に使えない文字がある: {ident}"
            );
            assert!(
                seen_idents.insert(ident.clone()),
                "Slint 識別子が衝突した: {key} -> {ident}"
            );
        }
    }

    #[test]
    fn strings_for_uses_dictionary_per_language() {
        let ja = strings_for(Language::Ja);
        let en = strings_for(Language::En);
        assert_eq!(ja.conn_title.as_str(), "ホストに接続");
        assert_eq!(en.conn_title.as_str(), "Connect to host");
        // すべてのキーが辞書にある（キーそのものが返っていない）
        for key in ALL_KEYS {
            assert_ne!(
                crate::i18n::text(Language::En, key),
                *key,
                "en に無い: {key}"
            );
        }
    }

    #[test]
    fn build_strings_populates_fields() {
        let s = build_strings(|key| format!("v:{key}"));
        assert_eq!(s.app_name.as_str(), "v:app.name");
        assert_eq!(s.conn_title.as_str(), "v:conn.title");
        assert_eq!(s.chat_empty_sub.as_str(), "v:chat.emptySub");
        assert_eq!(
            s.ai_signin_auth_url_label.as_str(),
            "v:aiSignin.authUrlLabel"
        );
        assert_eq!(s.error_unknown.as_str(), "v:error.unknown");
    }
}
