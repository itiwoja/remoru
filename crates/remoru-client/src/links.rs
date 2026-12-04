//! ブラウザで開く URL の判定（Web の `isSafeAuthUrl` と同じ趣旨。exe は https だけ許す）。

/// ブラウザで開いてよい URL か。`https://` で始まり、ホスト部があり、空白・制御文字を含まないものだけ。
pub fn is_safe_url(raw: &str) -> bool {
    let url = raw.trim();
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some(scheme_end) = url.find("://") else {
        return false;
    };
    if !url[..scheme_end].eq_ignore_ascii_case("https") {
        return false;
    }
    let rest = &url[scheme_end + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty() && !authority.starts_with('@')
}

/// 既定のブラウザで開く。https 以外は開かない。成功したら true。
pub fn open_in_browser(raw: &str) -> bool {
    if !is_safe_url(raw) {
        tracing::warn!("https 以外の URL は開きません");
        return false;
    }
    match webbrowser::open(raw.trim()) {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(error = %err, "ブラウザを開けませんでした");
            false
        }
    }
}
