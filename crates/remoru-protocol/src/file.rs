//! docs/design/05_api.md「ファイル・履歴」のファイル系メッセージの data。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// `file.list` の応答の `entries[]` の `kind`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum EntryKind {
    File,
    Dir,
}

/// `file.list` の応答の `entries[]` の1項目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileEntry {
    pub name: String,
    pub kind: EntryKind,
}

/// `file.list` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileList {
    pub session_id: String,
    pub path: String,
}

/// `file.list` の応答。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileListResponse {
    pub entries: Vec<FileEntry>,
}

/// `file.read` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileRead {
    pub session_id: String,
    pub path: String,
}

/// `file.read` の応答。`rev` は内容の SHA-256（16進）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileReadResponse {
    pub path: String,
    pub rev: String,
    pub content: String,
}

/// `file.save` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileSave {
    pub session_id: String,
    pub path: String,
    pub base_rev: String,
    pub content: String,
}

/// `file.changed` の `changes[]` の1項目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileChange {
    pub path: String,
    pub rev: String,
}

/// `file.changed` の data。ジャーナルに残る。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileChanged {
    pub session_id: String,
    pub changes: Vec<FileChange>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_list_response_roundtrip() {
        let v = serde_json::json!({
            "entries": [
                { "name": "src", "kind": "dir" },
                { "name": "main.rs", "kind": "file" }
            ]
        });
        let m: FileListResponse = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn file_read_response_roundtrip() {
        let v =
            serde_json::json!({ "path": "src/main.rs", "rev": "ab12", "content": "fn main() {}" });
        let m: FileReadResponse = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn file_save_roundtrip() {
        let v = serde_json::json!({
            "sessionId": "s-1",
            "path": "src/main.rs",
            "baseRev": "ab12",
            "content": "fn main() {}"
        });
        let m: FileSave = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn file_changed_roundtrip() {
        let v = serde_json::json!({
            "sessionId": "s-1",
            "changes": [
                { "path": "src/main.rs", "rev": "cd34" }
            ]
        });
        let m: FileChanged = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }
}
