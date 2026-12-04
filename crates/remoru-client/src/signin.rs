//! AI サインイン（SCR-007）の状態機械。**U5 が埋める**。
//! 担当ファイル：このファイル・`view/signin.rs`・`wire/signin.rs`・`ui/ai-signin.slint`。

use remoru_protocol::chat::{AiSigninBeginResponse, AiSigninStatusResponse, HarnessStatus};
use remoru_protocol::conn::ConnWelcome;
use remoru_protocol::{ErrorBody, HarnessKind};

use crate::main_model::Cx;

#[derive(Debug, Clone, Default)]
pub struct Signin {
    /// ハーネス（Pi はプロバイダ）ごとのサインイン状態
    pub statuses: Vec<HarnessStatus>,
}

impl Signin {
    pub fn on_welcome(&mut self, _welcome: &ConnWelcome, _cx: &mut Cx<'_>) {}

    /// 1 秒ごと（認証 URL の期限切れを見る）。
    pub fn tick(&mut self, _cx: &mut Cx<'_>) {}

    /// `ai.signin.status`（配信・再取得・`ai.signin.token` の応答と同じ形）。
    pub fn on_status(&mut self, res: Result<AiSigninStatusResponse, ErrorBody>, _cx: &mut Cx<'_>) {
        if let Ok(ok) = res {
            self.statuses = ok.statuses;
        }
    }

    /// `ai.signin.begin` の応答（URL・userCode・期限）。
    pub fn on_begin(
        &mut self,
        _harness: HarnessKind,
        _provider: Option<String>,
        _res: Result<AiSigninBeginResponse, ErrorBody>,
        _cx: &mut Cx<'_>,
    ) {
    }

    /// `ai.signin.token` の応答。
    pub fn on_token(
        &mut self,
        _harness: HarnessKind,
        _provider: Option<String>,
        res: Result<AiSigninStatusResponse, ErrorBody>,
        cx: &mut Cx<'_>,
    ) {
        self.on_status(res, cx);
    }
}
