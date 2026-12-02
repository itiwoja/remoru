//! AI の応答のパート。`chat.chunk` の `part` と `hist.load` の `messages[].parts[]` で
//! 同じ形を使う。仕様は docs/design/04_data.md「パート」。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// tool パートの状態。`state` が変わったら同じ `toolId` のパートを上書きする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum ToolState {
    Running,
    Done,
    Failed,
}

/// AI の応答のパート。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum Part {
    /// 本文の追加分
    Text { text: String },
    /// 作業の行。同じ `toolId` は上書き
    Tool {
        tool_id: String,
        name: String,
        summary: String,
        state: ToolState,
    },
    /// 編集したファイルのカード
    FileEdit {
        path: String,
        #[ts(type = "number")]
        added: u64,
        #[ts(type = "number")]
        removed: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_part_roundtrip() {
        let v = serde_json::json!({ "kind": "text", "text": "続き" });
        let p: Part = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&p).unwrap(), v);
    }

    #[test]
    fn tool_part_roundtrip() {
        let v = serde_json::json!({
            "kind": "tool",
            "toolId": "t-1",
            "name": "read",
            "summary": "src/main.rs を読んだ",
            "state": "done"
        });
        let p: Part = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&p).unwrap(), v);
    }

    #[test]
    fn file_edit_part_roundtrip() {
        let v = serde_json::json!({
            "kind": "file_edit",
            "path": "src/main.rs",
            "added": 3,
            "removed": 1
        });
        let p: Part = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&p).unwrap(), v);
    }
}
