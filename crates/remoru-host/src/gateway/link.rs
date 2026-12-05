//! Web リンクの組み立て（docs/design/03_architecture.md「CLI」の `token --link`、「導入」の 6）。
//!
//! `token --link` と `install` が同じ作りのリンクを出すため、ここにまとめる。

/// `tailscale status --json` の出力から自分の DNS 名（`<マシン名>.<tailnet>.ts.net`）を取り、
/// `https://<DNS 名>` を返す。取れなければ `None`。
pub fn web_origin_from_status_json(bytes: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let name = value
        .get("Self")?
        .get("DNSName")?
        .as_str()?
        .trim_end_matches('.');
    if name.is_empty() {
        None
    } else {
        Some(format!("https://{name}"))
    }
}

/// tailscale を使わないときの Web の入口。
pub fn local_origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// トークン付きの Web リンク（`…/#t=<token>`）。
pub fn token_link(origin: &str, token: &str) -> String {
    format!("{origin}/#t={token}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_uses_dns_name_without_trailing_dot() {
        let json = br#"{"Self":{"DNSName":"box.tail1234.ts.net."}}"#;
        assert_eq!(
            web_origin_from_status_json(json).as_deref(),
            Some("https://box.tail1234.ts.net")
        );
    }

    #[test]
    fn origin_is_none_for_missing_or_empty_name_or_bad_json() {
        assert_eq!(web_origin_from_status_json(br#"{"Self":{}}"#), None);
        assert_eq!(
            web_origin_from_status_json(br#"{"Self":{"DNSName":"."}}"#),
            None
        );
        assert_eq!(web_origin_from_status_json(b"not json"), None);
    }

    #[test]
    fn links_are_built_from_origin_and_token() {
        assert_eq!(local_origin(4649), "http://127.0.0.1:4649");
        assert_eq!(
            token_link("https://a.ts.net", "tok"),
            "https://a.ts.net/#t=tok"
        );
    }
}
