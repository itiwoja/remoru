//! 利用可能な [`Harness`] 実装を [`HarnessKind`] ごとに保持するレジストリ。

use std::sync::Arc;

use remoru_protocol::HarnessKind;

use super::Harness;
use super::claude_code::ClaudeCodeHarness;
use super::opencode::OpenCodeHarness;
use super::pi::PiHarness;

/// `capabilities()` で返すハーネスの固定順（Pi → OpenCode → Claude Code）。
const HARNESS_ORDER: [HarnessKind; 3] = [
    HarnessKind::Pi,
    HarnessKind::Opencode,
    HarnessKind::ClaudeCode,
];

/// [`HarnessKind`] から [`Harness`] 実装を引くための差し替え可能なレジストリ。
///
/// `HarnessKind` は `Hash` / `Ord` を実装しないため、`Vec` で保持する（要素数は最大 3 件）。
#[derive(Clone, Default)]
pub struct HarnessRegistry {
    entries: Vec<(HarnessKind, Arc<dyn Harness>)>,
}

impl std::fmt::Debug for HarnessRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HarnessRegistry")
            .field("kinds", &self.kinds())
            .finish()
    }
}

impl HarnessRegistry {
    /// 与えられたハーネス一覧からレジストリを作る。
    ///
    /// 各要素の [`Harness::kind`] を見て登録し、同じ種別が複数ある場合は後勝ちで上書きする。
    pub fn from_harnesses(harnesses: Vec<Arc<dyn Harness>>) -> Self {
        let mut entries: Vec<(HarnessKind, Arc<dyn Harness>)> = Vec::new();
        for harness in harnesses {
            let kind = harness.kind();
            if let Some(slot) = entries.iter_mut().find(|(k, _)| *k == kind) {
                slot.1 = harness;
            } else {
                entries.push((kind, harness));
            }
        }
        Self { entries }
    }

    /// 既定の 3 ハーネス（Pi / OpenCode / Claude Code）を登録したレジストリを作る。
    pub fn default_registry() -> Self {
        Self::from_harnesses(vec![
            Arc::new(PiHarness::new()),
            Arc::new(OpenCodeHarness::new()),
            Arc::new(ClaudeCodeHarness::new()),
        ])
    }

    /// 指定種別のハーネスを返す。未登録なら `None`。
    pub fn get(&self, kind: HarnessKind) -> Option<Arc<dyn Harness>> {
        self.entries
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, h)| Arc::clone(h))
    }

    /// 登録済みのハーネス種別を安定した順（Pi → OpenCode → Claude Code）で返す。
    pub fn kinds(&self) -> Vec<HarnessKind> {
        HARNESS_ORDER
            .into_iter()
            .filter(|kind| self.entries.iter().any(|(k, _)| k == kind))
            .collect()
    }

    /// 登録済みのハーネス実装を安定した順（Pi → OpenCode → Claude Code）で返す。
    pub fn all(&self) -> Vec<Arc<dyn Harness>> {
        HARNESS_ORDER
            .into_iter()
            .filter_map(|kind| self.get(kind))
            .collect()
    }
}
