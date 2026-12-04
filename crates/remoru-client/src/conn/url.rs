//! アドレスから WebSocket の URL を作る（docs/design/03_architecture.md「配置 > exe」）。

use std::net::Ipv6Addr;

/// 既定のポート。
pub const DEFAULT_PORT: u16 = 4649;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error("アドレスが空です")]
    Empty,
    #[error("アドレスの形式が正しくありません")]
    Invalid,
}

/// `host`・`host:port`・`[v6]:port` から `ws://host:port/remoru` を作る。
/// ポートを省いたら 4649。スキームやパスが付いていたら Invalid。
pub fn ws_url(address: &str) -> Result<String, AddressError> {
    let trimmed = address.trim();
    if trimmed.is_empty() {
        return Err(AddressError::Empty);
    }

    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((v6_str, after_bracket)) = rest.split_once(']') else {
            return Err(AddressError::Invalid);
        };
        if v6_str.parse::<Ipv6Addr>().is_err() {
            return Err(AddressError::Invalid);
        }
        let port = match after_bracket {
            "" => DEFAULT_PORT,
            suffix => {
                let Some(port_str) = suffix.strip_prefix(':') else {
                    return Err(AddressError::Invalid);
                };
                parse_port(port_str)?
            }
        };
        return Ok(format!("ws://[{v6_str}]:{port}/remoru"));
    }

    let (host, port) = match trimmed.split_once(':') {
        None => (trimmed, DEFAULT_PORT),
        Some((host, port_str)) => (host, parse_port(port_str)?),
    };

    if !is_valid_host(host) {
        return Err(AddressError::Invalid);
    }

    Ok(format!("ws://{host}:{port}/remoru"))
}

fn parse_port(port_str: &str) -> Result<u16, AddressError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AddressError::Invalid);
    }
    let port: u16 = port_str.parse().map_err(|_| AddressError::Invalid)?;
    if port == 0 {
        return Err(AddressError::Invalid);
    }
    Ok(port)
}

fn is_valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && !host.contains("..")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_url_valid_addresses() {
        assert_eq!(ws_url("host"), Ok("ws://host:4649/remoru".to_string()));
        assert_eq!(ws_url("host:1234"), Ok("ws://host:1234/remoru".to_string()));
        assert_eq!(
            ws_url("100.81.57.32"),
            Ok("ws://100.81.57.32:4649/remoru".to_string())
        );
        assert_eq!(
            ws_url("100.81.57.32:8080"),
            Ok("ws://100.81.57.32:8080/remoru".to_string())
        );
        assert_eq!(
            ws_url("dev-server-01.tail1234.ts.net"),
            Ok("ws://dev-server-01.tail1234.ts.net:4649/remoru".to_string())
        );
        assert_eq!(
            ws_url("[::1]:4649"),
            Ok("ws://[::1]:4649/remoru".to_string())
        );
        assert_eq!(ws_url("[::1]"), Ok("ws://[::1]:4649/remoru".to_string()));
        assert_eq!(
            ws_url("[2001:db8::1]:9000"),
            Ok("ws://[2001:db8::1]:9000/remoru".to_string())
        );
    }

    #[test]
    fn ws_url_trims_surrounding_whitespace() {
        assert_eq!(ws_url("  host  "), Ok("ws://host:4649/remoru".to_string()));
        assert_eq!(
            ws_url("\t host:1234 \n"),
            Ok("ws://host:1234/remoru".to_string())
        );
        assert_eq!(
            ws_url("  [::1]:4649  "),
            Ok("ws://[::1]:4649/remoru".to_string())
        );
    }

    #[test]
    fn ws_url_empty_returns_empty_error() {
        assert_eq!(ws_url(""), Err(AddressError::Empty));
        assert_eq!(ws_url("   "), Err(AddressError::Empty));
        assert_eq!(ws_url("\t\n"), Err(AddressError::Empty));
    }

    #[test]
    fn ws_url_invalid_addresses() {
        let invalid = [
            "::1",
            "ws://x",
            "wss://x",
            "http://x",
            "https://x",
            "x/path",
            "x:abc",
            "x:0",
            "x:70000",
            "x:+4649",
            "x:",
            ":4649",
            "x y",
            "x?a=1",
            "x#frag",
            "user@host",
            "[::1]:0",
            "[::1]:abc",
            "[::1]extra",
            "[not-ipv6]:4649",
            "[]",
        ];
        for input in invalid {
            assert_eq!(
                ws_url(input),
                Err(AddressError::Invalid),
                "expected Invalid for {input:?}"
            );
        }
    }
}
