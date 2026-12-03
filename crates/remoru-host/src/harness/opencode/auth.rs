//! OpenCode v2 サーバーのインテグレーション認証（OAuth / API キー）の純粋なパーサ・選択ロジック。

use remoru_protocol::chat::AiSigninBeginResponse;
use serde_json::Value;

use crate::harness::{
    DEFAULT_SIGNIN_EXPIRES_IN_SECS, HarnessError, extract_user_code, validate_provider_id,
};

/// `GET /api/integration` の 1 件を認証判断に必要な情報だけへ要約したもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationEntry {
    pub id: String,
    pub signed_in: bool,
    pub oauth_methods: Vec<String>,
    pub has_key_method: bool,
}

/// OAuth 開始対象の選択結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuthTarget {
    /// 対象がすでにサインイン済み。
    AlreadySignedIn,
    /// OAuth を開始すべきインテグレーションとメソッド ID。
    Selected {
        integration_id: String,
        method_id: String,
    },
}

/// `POST /api/integration/{id}/connect/oauth` の解析結果。
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthBeginInfo {
    pub attempt_id: String,
    pub response: AiSigninBeginResponse,
}

/// `GET /api/integration/{id}/connect/oauth/{attemptID}` のポーリング状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuthPollStatus {
    Pending,
    Complete,
    Expired,
    Failed,
}

/// `GET /api/integration` の応答 JSON から認証判断用のインテグレーション一覧を取り出す。
pub fn parse_integrations(body: &str) -> Result<Vec<IntegrationEntry>, HarnessError> {
    let val: Value = serde_json::from_str(body).map_err(|_| {
        HarnessError::Protocol("インテグレーション一覧の JSON 解析に失敗しました".to_string())
    })?;

    let integrations = val.get("data").and_then(Value::as_array).ok_or_else(|| {
        HarnessError::Protocol("インテグレーション一覧の data が配列ではありません".to_string())
    })?;

    let mut entries = Vec::with_capacity(integrations.len());
    for item in integrations {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let signed_in = item
            .get("connections")
            .and_then(Value::as_array)
            .is_some_and(|conns| {
                conns.iter().any(|conn| {
                    conn.get("status")
                        .and_then(|s| s.get("status"))
                        .and_then(Value::as_str)
                        != Some("needs_auth")
                })
            });

        let mut oauth_methods = Vec::new();
        let mut has_key_method = false;
        if let Some(methods) = item.get("methods").and_then(Value::as_array) {
            for method in methods {
                match method.get("type").and_then(Value::as_str) {
                    Some("oauth") => {
                        if let Some(mid) = method
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            oauth_methods.push(mid.to_string());
                        }
                    }
                    Some("key") => {
                        has_key_method = true;
                    }
                    _ => {}
                }
            }
        }

        entries.push(IntegrationEntry {
            id: id.to_string(),
            signed_in,
            oauth_methods,
            has_key_method,
        });
    }

    Ok(entries)
}

/// OAuth 接続を始めるインテグレーションとメソッドを選ぶ。
pub fn select_oauth_target(
    integrations: &[IntegrationEntry],
    requested_provider: Option<&str>,
) -> Result<OAuthTarget, HarnessError> {
    let requested = requested_provider.map(str::trim).filter(|s| !s.is_empty());

    if let Some(raw_provider) = requested {
        let provider = validate_provider_id(raw_provider)?;
        let entry = integrations
            .iter()
            .find(|e| e.id == provider)
            .ok_or_else(|| {
                HarnessError::InvalidParam(format!(
                    "OpenCode に指定されたインテグレーション（{provider}）が見つかりません"
                ))
            })?;
        if entry.signed_in {
            return Ok(OAuthTarget::AlreadySignedIn);
        }
        let method_id = pick_preferred_oauth_method(&entry.oauth_methods).ok_or_else(|| {
            HarnessError::InvalidParam(format!(
                "インテグレーション（{provider}）は OAuth サインインに対応していません"
            ))
        })?;
        return Ok(OAuthTarget::Selected {
            integration_id: entry.id.clone(),
            method_id,
        });
    }

    // provider 省略時は、OpenCode 全体で 1 つでもサインイン済みならそのまま返す
    if integrations.iter().any(|e| e.signed_in) {
        return Ok(OAuthTarget::AlreadySignedIn);
    }

    // 既定は OpenCode Console（`opencode`）を優先し、無ければデバイスコード対応 → 任意の OAuth の順で選ぶ
    if let Some(entry) = integrations
        .iter()
        .find(|e| e.id == "opencode" && !e.oauth_methods.is_empty())
        && let Some(method_id) = pick_preferred_oauth_method(&entry.oauth_methods)
    {
        return Ok(OAuthTarget::Selected {
            integration_id: entry.id.clone(),
            method_id,
        });
    }

    if let Some(entry) = integrations
        .iter()
        .find(|e| e.oauth_methods.iter().any(|m| is_headless_method(m)))
        && let Some(method_id) = pick_preferred_oauth_method(&entry.oauth_methods)
    {
        return Ok(OAuthTarget::Selected {
            integration_id: entry.id.clone(),
            method_id,
        });
    }

    if let Some(entry) = integrations.iter().find(|e| !e.oauth_methods.is_empty())
        && let Some(method_id) = pick_preferred_oauth_method(&entry.oauth_methods)
    {
        return Ok(OAuthTarget::Selected {
            integration_id: entry.id.clone(),
            method_id,
        });
    }

    Err(HarnessError::CommandFailed(
        "OpenCode で OAuth に対応したインテグレーションが見つかりません".to_string(),
    ))
}

/// API キー登録先のインテグレーション ID を選ぶ。
pub fn select_key_integration(
    integrations: &[IntegrationEntry],
    requested_provider: Option<&str>,
) -> Result<String, HarnessError> {
    let requested = requested_provider.map(str::trim).filter(|s| !s.is_empty());

    if let Some(raw_provider) = requested {
        let provider = validate_provider_id(raw_provider)?;
        let entry = integrations
            .iter()
            .find(|e| e.id == provider)
            .ok_or_else(|| {
                HarnessError::InvalidParam(format!(
                    "OpenCode に指定されたインテグレーション（{provider}）が見つかりません"
                ))
            })?;
        if !entry.has_key_method {
            return Err(HarnessError::InvalidParam(format!(
                "インテグレーション（{provider}）は API キー登録に対応していません"
            )));
        }
        return Ok(entry.id.clone());
    }

    // 設計書 01_requirements.md: 例は OpenCode Go の API キー。無ければ opencode → 最初の key 対応
    for preferred in ["opencode-go", "opencode"] {
        if let Some(entry) = integrations
            .iter()
            .find(|e| e.id == preferred && e.has_key_method)
        {
            return Ok(entry.id.clone());
        }
    }

    integrations
        .iter()
        .find(|e| e.has_key_method)
        .map(|e| e.id.clone())
        .ok_or_else(|| {
            HarnessError::InvalidParam(
                "OpenCode で API キー登録に対応したインテグレーションが見つかりません".to_string(),
            )
        })
}

/// `POST /api/integration/{id}/connect/oauth` の応答 JSON を解析する。
pub fn parse_oauth_begin_response(body: &str) -> Result<OAuthBeginInfo, HarnessError> {
    let val: Value = serde_json::from_str(body).map_err(|_| {
        HarnessError::Protocol("OAuth 開始応答の JSON 解析に失敗しました".to_string())
    })?;
    let data = val.get("data").ok_or_else(|| {
        HarnessError::Protocol("OAuth 開始応答に data フィールドがありません".to_string())
    })?;

    let attempt_id = data
        .get("attemptID")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            HarnessError::Protocol("OAuth 開始応答に data.attemptID がありません".to_string())
        })?
        .to_string();

    let auth_url = data
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        .ok_or_else(|| {
            HarnessError::Protocol("OAuth 開始応答に有効な認証 URL がありません".to_string())
        })?
        .to_string();

    let instructions = data
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let user_code = extract_user_code(instructions).or_else(|| extract_user_code(&auth_url));

    let expires_in = parse_oauth_expires_in(data.get("time"))?;

    Ok(OAuthBeginInfo {
        attempt_id,
        response: AiSigninBeginResponse {
            auth_url,
            user_code,
            expires_in,
        },
    })
}

/// `GET /api/integration/{id}/connect/oauth/{attemptID}` の応答 JSON を解析する。
pub fn parse_oauth_status_response(body: &str) -> Result<OAuthPollStatus, HarnessError> {
    let val: Value = serde_json::from_str(body).map_err(|_| {
        HarnessError::Protocol("OAuth 状態応答の JSON 解析に失敗しました".to_string())
    })?;
    let data = val.get("data").ok_or_else(|| {
        HarnessError::Protocol("OAuth 状態応答に data フィールドがありません".to_string())
    })?;
    let status = data.get("status").and_then(Value::as_str).ok_or_else(|| {
        HarnessError::Protocol("OAuth 状態応答に data.status がありません".to_string())
    })?;

    match status {
        "pending" => Ok(OAuthPollStatus::Pending),
        "complete" => Ok(OAuthPollStatus::Complete),
        "expired" => Ok(OAuthPollStatus::Expired),
        // 外部の失敗本文（data.message 等）には秘密値や認証 URL が含まれうるため転記しない
        "failed" => Ok(OAuthPollStatus::Failed),
        _ => Err(HarnessError::Protocol(
            "未知の OAuth 状態を受け取りました".to_string(),
        )),
    }
}

fn pick_preferred_oauth_method(methods: &[String]) -> Option<String> {
    methods
        .iter()
        .find(|m| is_headless_method(m))
        .or_else(|| methods.first())
        .cloned()
}

fn is_headless_method(method_id: &str) -> bool {
    let lower = method_id.to_ascii_lowercase();
    lower.contains("device") || lower.contains("headless")
}

fn parse_oauth_expires_in(time: Option<&Value>) -> Result<u64, HarnessError> {
    let Some(time) = time else {
        return Ok(DEFAULT_SIGNIN_EXPIRES_IN_SECS);
    };
    let created = time.get("created").and_then(Value::as_f64);
    let expires = time.get("expires").and_then(Value::as_f64);
    match (created, expires) {
        (Some(c), Some(e)) if c.is_finite() && e.is_finite() => {
            if e <= c {
                return Err(HarnessError::SigninExpired(
                    "OpenCode の認証 URL はすでに有効期限が切れています".to_string(),
                ));
            }
            let diff_ms = (e - c) as u64;
            Ok((diff_ms / 1000).max(1))
        }
        (_, Some(e)) if e.is_finite() && e <= 0.0 => Err(HarnessError::SigninExpired(
            "OpenCode の認証 URL はすでに有効期限が切れています".to_string(),
        )),
        _ => Ok(DEFAULT_SIGNIN_EXPIRES_IN_SECS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_INTEGRATIONS: &str =
        include_str!("../../../tests/fixtures/opencode/integrations.json");

    #[test]
    fn parse_and_select_from_fixture_integrations() {
        let entries = parse_integrations(FIXTURE_INTEGRATIONS).unwrap();
        // fixture には接続済みインテグレーションがあるため provider 省略時は AlreadySignedIn
        assert_eq!(
            select_oauth_target(&entries, None).unwrap(),
            OAuthTarget::AlreadySignedIn
        );
        // 未接続の opencode を明示指定すると device メソッドが選ばれる
        assert_eq!(
            select_oauth_target(&entries, Some("opencode")).unwrap(),
            OAuthTarget::Selected {
                integration_id: "opencode".to_string(),
                method_id: "device".to_string(),
            }
        );
        // 既定の key 登録先は opencode-go
        assert_eq!(
            select_key_integration(&entries, None).unwrap(),
            "opencode-go"
        );
        // 存在しない provider は InvalidParam
        let err = select_key_integration(&entries, Some("nonexistent")).unwrap_err();
        assert_eq!(err.error_code(), remoru_protocol::ErrorCode::InvalidParam);
    }

    #[test]
    fn parse_oauth_begin_extracts_url_code_and_expiry() {
        let raw = r#"{
            "location": {"directory": "/workspace"},
            "data": {
                "attemptID": "con_01",
                "url": "https://opencode.ai/console/device?user_code=BLLF-SBBP&client_id=opencode-cli",
                "instructions": "Enter code: BLLF-SBBP",
                "mode": "auto",
                "time": {"created": 1796274325297, "expires": 1796274925297}
            }
        }"#;
        let info = parse_oauth_begin_response(raw).unwrap();
        assert_eq!(info.attempt_id, "con_01");
        assert_eq!(
            info.response.auth_url,
            "https://opencode.ai/console/device?user_code=BLLF-SBBP&client_id=opencode-cli"
        );
        assert_eq!(info.response.user_code.as_deref(), Some("BLLF-SBBP"));
        assert_eq!(info.response.expires_in, 600);
    }

    #[test]
    fn parse_oauth_begin_rejects_expired_time() {
        let raw = r#"{
            "data": {
                "attemptID": "con_01",
                "url": "https://opencode.ai/console/device",
                "instructions": "Enter code: ABCD-1234",
                "mode": "auto",
                "time": {"created": 1796274925297, "expires": 1796274325297}
            }
        }"#;
        let err = parse_oauth_begin_response(raw).unwrap_err();
        assert!(matches!(err, HarnessError::SigninExpired(_)));
        assert_eq!(err.error_code(), remoru_protocol::ErrorCode::InvalidParam);
    }

    #[test]
    fn parse_oauth_status_handles_all_variants() {
        assert_eq!(
            parse_oauth_status_response(
                r#"{"data":{"status":"pending","time":{"created":1,"expires":2}}}"#
            )
            .unwrap(),
            OAuthPollStatus::Pending
        );
        assert_eq!(
            parse_oauth_status_response(
                r#"{"data":{"status":"complete","time":{"created":1,"expires":2}}}"#
            )
            .unwrap(),
            OAuthPollStatus::Complete
        );
        assert_eq!(
            parse_oauth_status_response(
                r#"{"data":{"status":"expired","time":{"created":1,"expires":2}}}"#
            )
            .unwrap(),
            OAuthPollStatus::Expired
        );
        assert_eq!(
            parse_oauth_status_response(r#"{"data":{"status":"failed","message":"secret-msg","time":{"created":1,"expires":2}}}"#).unwrap(),
            OAuthPollStatus::Failed
        );
    }
}
