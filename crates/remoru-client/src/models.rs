//! モデル選択（SCR-006）の状態。**U4 が埋める**（担当ファイルは `composer.rs` の冒頭を参照）。

use std::collections::{HashMap, HashSet};

use remoru_protocol::chat::{AiModel, AiModelsResponse};
use remoru_protocol::conn::ConnWelcome;
use remoru_protocol::{ErrorBody, HarnessKind};

use crate::config::ChatPref;
use crate::main_model::Cx;
use crate::rpc::ReqKind;
use remoru_protocol::chat::{AiModels, HarnessStatus};

#[derive(Debug, Clone, Default)]
pub struct Models {
    /// ハーネス → モデル一覧（`ai.models`）
    pub by_harness: HashMap<String, Vec<AiModel>>,
    /// 「このハーネスはこれまでの会話を知りません」を出すセッション（メモリだけ）
    pub fresh: HashSet<String>,
}

impl Models {
    pub fn open_signin(
        pref: &ChatPref,
        signin: &mut crate::signin::Signin,
        connected: bool,
        cx: &mut Cx<'_>,
    ) {
        let provider = if pref.harness == HarnessKind::Pi {
            pref.model
                .split_once('/')
                .map(|(provider, _)| provider.to_owned())
        } else {
            None
        };
        signin.select(pref.harness, provider);
        if connected {
            signin.request_status(cx);
        }
    }

    pub fn select(session: &str, pref: ChatPref, cx: &mut Cx<'_>) {
        if cx.config.set_chat_pref(session, pref) {
            cx.save_config();
        }
    }
    pub fn needs_signin(statuses: &[HarnessStatus], harness: HarnessKind, model: &str) -> bool {
        let provider = if harness == HarnessKind::Pi {
            model.split_once('/').map(|(p, _)| p)
        } else {
            None
        };
        statuses
            .iter()
            .any(|s| s.harness == harness && s.provider.as_deref() == provider && !s.signed_in)
    }
    pub fn show_effort(model: &AiModel, shell_mode: bool) -> bool {
        !shell_mode && !model.efforts.is_empty()
    }

    pub fn model_ids(&self, harness: &str) -> Vec<&str> {
        self.by_harness
            .get(harness)
            .into_iter()
            .flatten()
            .map(|model| model.id.as_str())
            .collect()
    }
    /// `conn.welcome`（使えるハーネスのモデルを取りに行く）。
    pub fn on_welcome(&mut self, welcome: &ConnWelcome, cx: &mut Cx<'_>) {
        if !welcome.capabilities.is_empty() && !cx.tracker.is_pending(&ReqKind::AiSigninStatus) {
            cx.send(
                ReqKind::AiSigninStatus,
                "ai.signin.status",
                &serde_json::json!({}),
            );
        }
        for &harness in &welcome.capabilities {
            cx.send(
                ReqKind::AiModels { harness },
                "ai.models",
                &AiModels { harness },
            );
        }
    }

    /// `ai.models` の応答。
    pub fn on_ai_models(
        &mut self,
        harness: HarnessKind,
        res: Result<AiModelsResponse, ErrorBody>,
        _cx: &mut Cx<'_>,
    ) {
        self.by_harness.insert(
            harness_key(harness),
            res.map(|ok| ok.models).unwrap_or_default(),
        );
    }

    /// `chat.send` の応答の `harnessContextFresh`。
    pub fn set_context_fresh(&mut self, session_id: &str, fresh: bool) {
        if fresh {
            self.fresh.insert(session_id.to_string());
        } else {
            self.fresh.remove(session_id);
        }
    }
}

/// ハーネスのプロトコル上の名前（`pi` / `opencode` / `claude-code`）。
pub fn harness_key(harness: HarnessKind) -> String {
    match harness {
        HarnessKind::Pi => "pi",
        HarnessKind::Opencode => "opencode",
        HarnessKind::ClaudeCode => "claude-code",
    }
    .to_string()
}
