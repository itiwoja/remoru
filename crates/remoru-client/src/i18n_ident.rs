//! 辞書キーから Slint 識別子への変換。
//!
//! `build.rs` と `src/strings.rs` で変換規則を共有するため、外部クレートに依存しない純粋関数として切り出している
//! （docs/design/03_architecture.md「配置 > exe」）。

/// 辞書のキー（`conn.title`・`chat.emptySub` など）を Slint の識別子（`conn-title`・`chat-empty-sub`）へ変換する。
///
/// 使える文字は ASCII 英数字と区切り文字（`.`・`_`・`-`）のみ。
/// 不正な文字を含む場合や、先頭が ASCII 英小文字でないキーは `Err` を返す。
pub fn key_to_slint_ident(key: &str) -> Result<String, String> {
    let mut out = String::with_capacity(key.len() + 4);
    for ch in key.chars() {
        match ch {
            '.' | '_' | '-' => {
                if !out.is_empty() && !out.ends_with('-') {
                    out.push('-');
                }
            }
            'A'..='Z' => {
                if !out.is_empty() && !out.ends_with('-') {
                    out.push('-');
                }
                out.push(ch.to_ascii_lowercase());
            }
            'a'..='z' | '0'..='9' => out.push(ch),
            other => {
                return Err(format!(
                    "辞書キー {key:?} に変換できない文字 {other:?} があります"
                ));
            }
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if !key.starts_with(|c: char| c.is_ascii_lowercase())
        || !out.starts_with(|c: char| c.is_ascii_lowercase())
    {
        return Err(format!(
            "辞書キー {key:?} の先頭は英小文字である必要があります（変換結果: {out:?}）"
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_keys_convert_to_kebab_case() {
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
        assert_eq!(key_to_slint_ident("a_b-c.d2").as_deref(), Ok("a-b-c-d2"));
    }

    #[test]
    fn invalid_keys_return_err() {
        let cases = [
            "",
            "...",
            "---",
            "___",
            "0.title",
            "123abc",
            "App.name",
            ".app",
            "-app",
            "_app",
            "app name",
            "app/name",
            "app$name",
            "あ.い",
            "app.名前",
        ];
        for key in cases {
            assert!(
                key_to_slint_ident(key).is_err(),
                "不正なキー {key:?} が Ok になった"
            );
        }
    }
}
