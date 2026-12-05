//! AI サインイン（SCR-007）の状態機械。
use crate::main_model::Cx;
use crate::rpc::ReqKind;
use remoru_protocol::chat::{
    AiSigninBegin, AiSigninBeginResponse, AiSigninStatusResponse, AiSigninToken, HarnessStatus,
};
use remoru_protocol::conn::ConnWelcome;
use remoru_protocol::{ErrorBody, HarnessKind};

#[derive(Debug, Clone, Default)]
pub struct Signin {
    pub statuses: Vec<HarnessStatus>,
    pub target: Option<(HarnessKind, Option<String>)>,
    pub auth_url: Option<String>,
    pub user_code: Option<String>,
    pub deadline_ms: Option<u64>,
    pub expired: bool,
    pub completed: bool,
    pub error: Option<ErrorBody>,
    pub now_ms: u64,
    pub selection_generation: i32,
    latest_request: Option<String>,
}

/// 外部ブラウザに渡せる認証 URL。
pub fn is_openable_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty()
        && !authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '@' || c == '\\')
}

impl Signin {
    pub fn select(&mut self, harness: HarnessKind, provider: Option<String>) {
        if self.target.as_ref() != Some(&(harness, provider.clone())) {
            self.target = Some((harness, provider));
            self.selection_generation = self.selection_generation.wrapping_add(1);
            self.latest_request = None;
            self.clear_flow();
        }
    }
    fn clear_flow(&mut self) {
        self.auth_url = None;
        self.user_code = None;
        self.deadline_ms = None;
        self.expired = false;
        self.completed = false;
        self.error = None;
    }
    pub fn accept_begin(&mut self, response: AiSigninBeginResponse, now_ms: u64) {
        self.clear_flow();
        if !is_openable_url(&response.auth_url) {
            return;
        }
        if response.expires_in == 0 {
            self.expired = true;
            return;
        }
        self.auth_url = Some(response.auth_url);
        self.user_code = response.user_code.filter(|s| !s.is_empty());
        self.deadline_ms = Some(now_ms.saturating_add(response.expires_in.saturating_mul(1000)));
    }
    pub fn expire(&mut self, now_ms: u64) {
        if self.deadline_ms.is_some_and(|deadline| now_ms >= deadline) {
            self.clear_flow();
            self.expired = true;
        }
    }
    pub fn apply_statuses(&mut self, response: AiSigninStatusResponse) {
        self.statuses = response.statuses;
        if self.target.as_ref().is_some_and(|(h, p)| {
            self.statuses
                .iter()
                .any(|s| s.harness == *h && s.provider == *p && s.signed_in)
        }) {
            self.latest_request = None;
            self.clear_flow();
            self.completed = true;
        }
    }
    pub fn token_request(
        &self,
        harness: HarnessKind,
        provider: Option<String>,
        token: &str,
    ) -> Option<AiSigninToken> {
        let token = token.trim();
        (!token.is_empty()).then(|| AiSigninToken {
            harness,
            provider,
            token: token.to_owned(),
        })
    }
    pub fn begin(&mut self, harness: HarnessKind, provider: Option<String>, cx: &mut Cx<'_>) {
        self.select(harness, provider.clone());
        self.clear_flow();
        self.latest_request = Some(cx.send(
            ReqKind::AiSigninBegin {
                harness,
                provider: provider.clone(),
            },
            "ai.signin.begin",
            &AiSigninBegin { harness, provider },
        ));
    }
    pub fn submit_token(
        &mut self,
        harness: HarnessKind,
        provider: Option<String>,
        token: &str,
        cx: &mut Cx<'_>,
    ) -> bool {
        let Some(req) = self.token_request(harness, provider.clone(), token) else {
            self.local_error("aiSignin.tokenEmpty");
            return false;
        };
        self.select(harness, provider.clone());
        self.clear_flow();
        self.latest_request = Some(cx.send(
            ReqKind::AiSigninToken { harness, provider },
            "ai.signin.token",
            &req,
        ));
        true
    }
    pub fn submit_token_for_generation(
        &mut self,
        generation: i32,
        token: &str,
        cx: &mut Cx<'_>,
    ) -> bool {
        if generation != self.selection_generation {
            return false;
        }
        let Some((harness, provider)) = self.target.clone() else {
            return false;
        };
        self.submit_token(harness, provider, token, cx)
    }
    pub fn local_error(&mut self, key: &str) {
        self.completed = false;
        self.error = Some(ErrorBody {
            code: remoru_protocol::ErrorCode::Internal,
            message: key.into(),
            details: None,
        });
    }
    pub fn request_status(&mut self, cx: &mut Cx<'_>) {
        cx.send(
            ReqKind::AiSigninStatus,
            "ai.signin.status",
            &serde_json::json!({}),
        );
    }
    pub fn on_welcome(&mut self, _welcome: &ConnWelcome, _cx: &mut Cx<'_>) {}
    pub fn tick(&mut self, cx: &mut Cx<'_>) {
        self.now_ms = cx.now_ms;
        self.expire(cx.now_ms);
    }
    pub fn on_begin_response(
        &mut self,
        id: &str,
        harness: HarnessKind,
        provider: Option<String>,
        result: Result<serde_json::Value, ErrorBody>,
        cx: &mut Cx<'_>,
    ) {
        if self.latest_request.as_deref() != Some(id) {
            return;
        }
        self.latest_request = None;
        match result {
            Ok(value) if value.get("statuses").is_some() => {
                if self.target.as_ref() == Some(&(harness, provider)) {
                    match serde_json::from_value(value) {
                        Ok(status) => self.on_status(Ok(status), cx),
                        Err(_) => {
                            self.error = Some(ErrorBody {
                                code: remoru_protocol::ErrorCode::Internal,
                                message: "invalid response data".into(),
                                details: None,
                            })
                        }
                    }
                }
            }
            Ok(value) => {
                let result = serde_json::from_value(value).map_err(|_| ErrorBody {
                    code: remoru_protocol::ErrorCode::Internal,
                    message: "invalid response data".into(),
                    details: None,
                });
                self.on_begin(harness, provider, result, cx);
            }
            Err(err) => self.on_begin(harness, provider, Err(err), cx),
        }
    }
    pub fn on_status(&mut self, res: Result<AiSigninStatusResponse, ErrorBody>, _cx: &mut Cx<'_>) {
        match res {
            Ok(ok) => self.apply_statuses(ok),
            Err(err) => self.error = Some(err),
        }
    }
    pub fn on_begin(
        &mut self,
        harness: HarnessKind,
        provider: Option<String>,
        res: Result<AiSigninBeginResponse, ErrorBody>,
        cx: &mut Cx<'_>,
    ) {
        if self.target.as_ref() != Some(&(harness, provider)) {
            return;
        }
        match res {
            Ok(ok) => self.accept_begin(ok, cx.now_ms),
            Err(err) => self.error = Some(err),
        }
    }
    pub fn on_token(
        &mut self,
        id: &str,
        harness: HarnessKind,
        provider: Option<String>,
        res: Result<AiSigninStatusResponse, ErrorBody>,
        cx: &mut Cx<'_>,
    ) {
        if self.latest_request.as_deref() == Some(id)
            && self.target.as_ref() == Some(&(harness, provider))
        {
            self.latest_request = None;
            self.on_status(res, cx);
            if self.error.is_none() && !self.completed {
                self.error = Some(ErrorBody {
                    code: remoru_protocol::ErrorCode::HarnessNotSignedIn,
                    message: String::new(),
                    details: None,
                });
            }
        }
    }
}

/// Preserve the draft when the selected sign-in target is unchanged.
pub fn token_for_target(previous: i32, current: i32, token: &str) -> String {
    if previous == current {
        token.to_owned()
    } else {
        String::new()
    }
}
