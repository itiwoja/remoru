//! WebSocket 接続時の Origin ヘッダ検査。
//!
//! 仕様は docs/design/05_api.md「共通」：
//! - `Origin` ヘッダが無ければ受け付ける（exe クライアント）
//! - `Origin` ヘッダがあれば、Origin のホスト名とポートが `Host` ヘッダと一致するときだけ受け付ける
//! - ポートが省略されている場合は Origin のスキームに対応する既定ポート（http/ws=80, https/wss=443）で正規化して比べる
//! - スキーム自体は比べない（`tailscale serve` 経由では Origin が `https://`、ホストへは http で届くため）
//! - 一致しない・不正な形式の場合は HTTP 403 で拒否する

use std::str::FromStr;

use axum::http::header::{HOST, ORIGIN};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, Uri};

/// Origin 検査の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginCheck {
    /// 許可（Origin 無し、またはホスト名・ポートが Host と一致）
    Allowed,
    /// 拒否（HTTP 403 を返す）
    Forbidden,
}

/// リクエストヘッダの `Origin` と `Host` を照合する。
pub fn check_origin(headers: &HeaderMap) -> OriginCheck {
    let mut origins = headers.get_all(ORIGIN).iter();
    let Some(origin_header) = origins.next() else {
        return OriginCheck::Allowed;
    };
    // Origin ヘッダが重複している場合は不正とみなす
    if origins.next().is_some() {
        return OriginCheck::Forbidden;
    }

    let Ok(origin_str) = origin_header.to_str() else {
        return OriginCheck::Forbidden;
    };
    let Some((default_port, origin_auth, origin_port)) = parse_origin(origin_str) else {
        return OriginCheck::Forbidden;
    };

    let mut hosts = headers.get_all(HOST).iter();
    let Some(host_header) = hosts.next() else {
        return OriginCheck::Forbidden;
    };
    if hosts.next().is_some() {
        return OriginCheck::Forbidden;
    }

    let Ok(host_str) = host_header.to_str() else {
        return OriginCheck::Forbidden;
    };
    let Some((host_auth, host_port)) = parse_host_authority(host_str, default_port) else {
        return OriginCheck::Forbidden;
    };

    if origin_auth.host().eq_ignore_ascii_case(host_auth.host()) && origin_port == host_port {
        OriginCheck::Allowed
    } else {
        OriginCheck::Forbidden
    }
}

/// Origin のスキームに対応する既定ポートを返す。
fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("ws") {
        Some(80)
    } else if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("wss") {
        Some(443)
    } else {
        None
    }
}

/// `Origin` 値から（スキームの既定ポート, authority, 正規化済みポート）を取り出す。
///
/// スキームは既定ポートの決定にだけ使い、スキーム同士の比較はしない。
/// パス・クエリ・userinfo を含む値や `"null"`、未知のスキーム、不正な明示ポートは拒否する。
fn parse_origin(raw: &str) -> Option<(u16, Authority, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed.ends_with('/')
        || trimmed.contains(['?', '#'])
    {
        return None;
    }
    let uri = Uri::from_str(trimmed).ok()?;
    let default_port = default_port_for_scheme(uri.scheme_str()?)?;
    // http::Uri は authority 付きの http/https URL で空パスを "/" として扱う
    if let Some(pq) = uri.path_and_query()
        && pq.as_str() != "/"
    {
        return None;
    }
    let auth = uri.authority()?.clone();
    if auth.as_str().contains('@') || auth.host().is_empty() {
        return None;
    }
    let port = resolve_authority_port(&auth, default_port)?;
    Some((default_port, auth, port))
}

/// `Host` ヘッダ値から authority（ホスト名＋任意ポート）と正規化済みポートを取り出す。
fn parse_host_authority(raw: &str, default_port: u16) -> Option<(Authority, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('@') {
        return None;
    }
    let auth = Authority::from_str(trimmed).ok()?;
    if auth.host().is_empty() {
        return None;
    }
    let port = resolve_authority_port(&auth, default_port)?;
    Some((auth, port))
}

/// `Authority` のポートを解決する。
///
/// ポートが省略されている場合だけ `default_port` を返す。
/// `:` が明示されているのに空・非数値・`u16` 範囲外であれば `None` を返す。
fn resolve_authority_port(auth: &Authority, default_port: u16) -> Option<u16> {
    let raw = auth.as_str();
    if let Some(after_bracket) = raw.strip_prefix('[') {
        let (_, rest) = after_bracket.split_once(']')?;
        if rest.is_empty() {
            return Some(default_port);
        }
        let port_str = rest.strip_prefix(':')?;
        return parse_explicit_port(port_str);
    }

    if raw.contains(['[', ']']) {
        return None;
    }

    match raw.split_once(':') {
        None => Some(default_port),
        Some((_, port_str)) => parse_explicit_port(port_str),
    }
}

/// 明示されたポート文字列（`:` より後ろ）を厳密に `u16` として解釈する。
fn parse_explicit_port(port_str: &str) -> Option<u16> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port_str.parse::<u16>().ok()
}
