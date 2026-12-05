//! ブラウザで開いてよい URL の判定（https だけ）。

use remoru_client::links::is_safe_url;

#[test]
fn only_https_is_safe() {
    assert!(is_safe_url("https://example.com/auth?x=1"));
    assert!(is_safe_url("  HTTPS://Example.com/a  "));
    assert!(!is_safe_url("http://example.com"));
    assert!(!is_safe_url("javascript:alert(1)"));
    assert!(!is_safe_url("file:///etc/passwd"));
    assert!(!is_safe_url("ftp://example.com"));
    assert!(!is_safe_url("https://"));
    assert!(!is_safe_url("https:///path"));
    assert!(!is_safe_url("https://exa mple.com"));
    assert!(!is_safe_url("https://example.com/\n--flag"));
    assert!(!is_safe_url(""));
    assert!(!is_safe_url("example.com"));
}
