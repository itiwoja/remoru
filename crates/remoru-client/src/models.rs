//! モデル選択（SCR-006）の状態。**U4 が埋める**（担当ファイルは `composer.rs` の冒頭を参照）。

use std::collections::{HashMap, HashSet};

use remoru_protocol::chat::{AiModel, AiModelsResponse};
use remoru_protocol::conn::ConnWelcome;
use remoru_protocol::{ErrorBody, HarnessKind};

use crate::main_model::Cx;

#[derive(Debug, Clone, Default)]
pub struct Models {
    /// ハーネス → モデル一覧（`ai.models`）
    pub by_harness: HashMap<String, Vec<AiModel>>,
    /// 「このハーネスはこれまでの会話を知りません」を出すセッション（メモリだけ）
    pub fresh: HashSet<String>,
}

impl Models {
    /// `conn.welcome`（使えるハーネスのモデルを取りに行く）。
    pub fn on_welcome(&mut self, _welcome: &ConnWelcome, _cx: &mut Cx<'_>) {}

    /// `ai.models` の応答。
    pub fn on_ai_models(
        &mut self,
        harness: HarnessKind,
        res: Result<AiModelsResponse, ErrorBody>,
        _cx: &mut Cx<'_>,
    ) {
        if let Ok(ok) = res {
            self.by_harness.insert(harness_key(harness), ok.models);
        }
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
