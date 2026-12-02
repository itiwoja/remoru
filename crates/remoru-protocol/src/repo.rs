//! docs/design/05_api.md「リポジトリ・ワークツリー」のメッセージの data。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// リポジトリの状態（04 の `clone_state` と同じ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum RepoStatus {
    Cloning,
    Ready,
    Failed,
}

/// `repo.list` の応答に入るリポジトリ1件。`repo.changed` の `repos[]` も同じ形。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct RepoInfo {
    pub repo_id: String,
    pub name: String,
    pub default_branch: String,
    pub harness: crate::HarnessKind,
    pub status: RepoStatus,
}

/// `repo.list` の応答の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct RepoListResponse {
    pub repos: Vec<RepoInfo>,
}

/// `repo.add` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct RepoAdd {
    pub url: String,
    pub harness: crate::HarnessKind,
}

/// `repo.add` の応答の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct RepoAddResponse {
    pub repo_id: String,
    pub status: RepoStatus,
}

/// `repo.cloneProgress` の `phase`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum ClonePhase {
    Connecting,
    Receiving,
    Checkout,
    Done,
}

/// `repo.cloneProgress` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct RepoCloneProgress {
    pub repo_id: String,
    pub phase: ClonePhase,
    #[ts(type = "number")]
    pub received_bytes: u64,
    /// なければ null
    #[serde(default)]
    pub message: Option<String>,
}

/// `repo.changed` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct RepoChanged {
    pub repos: Vec<RepoInfo>,
}

/// `repo.setHarness` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct RepoSetHarness {
    pub repo_id: String,
    pub harness: crate::HarnessKind,
}

/// `repo.delete` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct RepoDelete {
    pub repo_id: String,
}

/// `tree.list` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct TreeList {
    pub repo_id: String,
}

/// `tree.list` の応答に入るワークツリー1件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct WorktreeInfo {
    pub branch: String,
    pub is_main: bool,
    /// メインワークツリー（セッションが無い）ときは null
    #[serde(default)]
    pub session_id: Option<String>,
}

/// `tree.list` の応答の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct TreeListResponse {
    pub worktrees: Vec<WorktreeInfo>,
}

/// `tree.create` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct TreeCreate {
    pub repo_id: String,
    pub branch: String,
    pub base_branch: String,
}

/// `tree.delete` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct TreeDelete {
    pub session_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_list_response_roundtrip() {
        let v = serde_json::json!({
            "repos": [
                { "repoId": "r-1", "name": "remoru", "defaultBranch": "main", "harness": "pi", "status": "ready" }
            ]
        });
        let m: RepoListResponse = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn repo_add_response_roundtrip() {
        let v = serde_json::json!({ "repoId": "r-2", "status": "cloning" });
        let m: RepoAddResponse = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn repo_clone_progress_roundtrip() {
        let v = serde_json::json!({ "repoId": "r-2", "phase": "receiving", "receivedBytes": 1024, "message": null });
        let m: RepoCloneProgress = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);

        let v = serde_json::json!({ "repoId": "r-2", "phase": "done", "receivedBytes": 4096, "message": "完了" });
        let m: RepoCloneProgress = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn tree_list_response_roundtrip() {
        let v = serde_json::json!({
            "worktrees": [
                { "branch": "main", "isMain": true, "sessionId": null },
                { "branch": "feat/x", "isMain": false, "sessionId": "s-1" }
            ]
        });
        let m: TreeListResponse = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn tree_create_roundtrip() {
        let v = serde_json::json!({ "repoId": "r-1", "branch": "feat/y", "baseBranch": "main" });
        let m: TreeCreate = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }
}
