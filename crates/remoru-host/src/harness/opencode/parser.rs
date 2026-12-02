//! OpenCode v2 API の応答・SSE ストリームを解釈する純粋なパーサ群。
//!
//! HTTP クライアントや子プロセスに依存せず、録音済みフィクスチャや単体テストだけで
//! イベント変換・モデル一覧・サインイン状態・権限応答の生成を検証できる。

use std::collections::{HashMap, HashSet};

use remoru_protocol::{
    ErrorCode, HarnessKind, Part, ToolState,
    chat::{AiModel, HarnessStatus, Usage},
};
use serde_json::{Value, json};

use crate::harness::{HarnessError, RunDone, RunEvent};

/// SSE の 1 行（改行を除く）の上限バイト数（16 MiB）。
pub const MAX_SSE_LINE_BYTES: usize = 16 * 1024 * 1024;

/// SSE の 1 イベント（複数 `data:` 行の結合後）の上限バイト数（32 MiB）。
pub const MAX_SSE_EVENT_BYTES: usize = 32 * 1024 * 1024;

/// ツール summary に載せる文字列の上限文字数。
const MAX_TOOL_SUMMARY_CHARS: usize = 120;

/// 権限確認の自動許可で OpenCode へ返す決定値。
///
/// `"always"` はプロジェクト・グローバルの保存済み権限を書き換えるため、
/// 呼び出しごとに副作用なく許可する `"once"` を使う。
pub const PERMISSION_APPROVE_DECISION: &str = "once";

/// OpenCode の `GET /api/event` から届く SSE バイト列をイベント単位（`data` 文字列）へ切り出すデコーダ。
#[derive(Debug)]
pub struct SseDecoder {
    max_line_bytes: usize,
    max_event_bytes: usize,
    line_buf: Vec<u8>,
    event_data: String,
    has_data_field: bool,
}

impl Default for SseDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SseDecoder {
    /// 既定の上限（1 行 16 MiB・1 イベント 32 MiB）でデコーダを作る。
    pub fn new() -> Self {
        Self::with_limits(MAX_SSE_LINE_BYTES, MAX_SSE_EVENT_BYTES)
    }

    /// 1 行・1 イベントのバイト上限を指定してデコーダを作る。
    pub fn with_limits(max_line_bytes: usize, max_event_bytes: usize) -> Self {
        Self {
            max_line_bytes,
            max_event_bytes,
            line_buf: Vec::new(),
            event_data: String::new(),
            has_data_field: false,
        }
    }

    /// 受信したバイトチャンクを投入し、確定した SSE イベントの `data` 文字列一覧を返す。
    pub fn feed(&mut self, mut chunk: &[u8]) -> Result<Vec<String>, HarnessError> {
        let mut dispatched = Vec::new();

        while !chunk.is_empty() {
            if let Some(nl_pos) = chunk.iter().position(|&b| b == b'\n') {
                let piece = &chunk[..nl_pos];
                let effective_len = if nl_pos == 0 && self.line_buf.last() == Some(&b'\r') {
                    self.line_buf.len() - 1
                } else if piece.last() == Some(&b'\r') {
                    self.line_buf.len().saturating_add(piece.len()) - 1
                } else {
                    self.line_buf.len().saturating_add(piece.len())
                };
                if effective_len > self.max_line_bytes {
                    self.line_buf.clear();
                    return Err(HarnessError::Protocol(format!(
                        "SSE の 1 行が上限（{} バイト）を超えました",
                        self.max_line_bytes
                    )));
                }
                self.line_buf.extend_from_slice(piece);
                if self.line_buf.last() == Some(&b'\r') {
                    self.line_buf.pop();
                }
                let raw_line = std::mem::take(&mut self.line_buf);
                let line = String::from_utf8(raw_line).map_err(|err| {
                    HarnessError::Protocol(format!("SSE 出力が UTF-8 ではありません: {err}"))
                })?;
                if let Some(event) = self.process_line(&line)? {
                    dispatched.push(event);
                }
                chunk = &chunk[nl_pos + 1..];
            } else {
                let new_len = self.line_buf.len().saturating_add(chunk.len());
                let allow_trailing_cr = new_len == self.max_line_bytes.saturating_add(1)
                    && chunk.last() == Some(&b'\r');
                if new_len > self.max_line_bytes && !allow_trailing_cr {
                    self.line_buf.clear();
                    return Err(HarnessError::Protocol(format!(
                        "SSE の 1 行が上限（{} バイト）を超えました",
                        self.max_line_bytes
                    )));
                }
                self.line_buf.extend_from_slice(chunk);
                break;
            }
        }

        Ok(dispatched)
    }

    /// ストリーム終端時に未処理の残余行・イベントを確定して返す。
    pub fn finish(&mut self) -> Result<Option<String>, HarnessError> {
        if !self.line_buf.is_empty() {
            if self.line_buf.last() == Some(&b'\r') {
                self.line_buf.pop();
            }
            if self.line_buf.len() > self.max_line_bytes {
                self.line_buf.clear();
                return Err(HarnessError::Protocol(format!(
                    "SSE の 1 行が上限（{} バイト）を超えました",
                    self.max_line_bytes
                )));
            }
            let raw_line = std::mem::take(&mut self.line_buf);
            let line = String::from_utf8(raw_line).map_err(|err| {
                HarnessError::Protocol(format!("SSE 出力が UTF-8 ではありません: {err}"))
            })?;
            if let Some(event) = self.process_line(&line)? {
                return Ok(Some(event));
            }
        }
        Ok(self.flush_event())
    }

    fn process_line(&mut self, line: &str) -> Result<Option<String>, HarnessError> {
        if line.is_empty() {
            return Ok(self.flush_event());
        }
        // `:` で始まる行はコメント（`: heartbeat` など）
        if line.starts_with(':') {
            return Ok(None);
        }

        let (field, raw_value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };

        if field == "data" {
            let extra = raw_value.len() + usize::from(self.has_data_field);
            if self.event_data.len().saturating_add(extra) > self.max_event_bytes {
                self.event_data.clear();
                self.has_data_field = false;
                return Err(HarnessError::Protocol(format!(
                    "SSE の 1 イベントが上限（{} バイト）を超えました",
                    self.max_event_bytes
                )));
            }
            if self.has_data_field {
                self.event_data.push('\n');
            }
            self.event_data.push_str(raw_value);
            self.has_data_field = true;
        }

        Ok(None)
    }

    fn flush_event(&mut self) -> Option<String> {
        if !self.has_data_field {
            return None;
        }
        self.has_data_field = false;
        Some(std::mem::take(&mut self.event_data))
    }
}

/// SSE の `permission.asked` イベントから取り出した権限確認要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPrompt {
    pub session_id: String,
    pub request_id: String,
    pub action: String,
    pub resources: Vec<String>,
}

/// 権限確認へ自動許可を返すための HTTP 要求内容。
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionReplyRequest {
    /// OpenCode サーバーへのパス（`/api/session/{sessionID}/permission/{requestID}/reply`）
    pub path: String,
    /// JSON リクエストボディ（`{"decision":"once"}`）
    pub body: Value,
}

/// [`PermissionPrompt`] から自動許可用の HTTP 要求内容を組み立てる。
pub fn build_permission_reply_request(prompt: &PermissionPrompt) -> PermissionReplyRequest {
    PermissionReplyRequest {
        path: format!(
            "/api/session/{}/permission/{}/reply",
            prompt.session_id, prompt.request_id
        ),
        body: json!({
            "decision": PERMISSION_APPROVE_DECISION,
        }),
    }
}

/// `provider/model` 形式のモデル ID と effort から OpenCode の `Model.Ref` JSON を組み立てる。
///
/// `model` が空文字なら `Ok(None)` を返し、OpenCode の既定モデルに委ねる。
pub fn build_model_ref(model: &str, effort: Option<&str>) -> Result<Option<Value>, HarnessError> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let Some((provider_id, model_id)) = trimmed.split_once('/') else {
        return Err(HarnessError::CommandFailed(format!(
            "モデル ID は `provider/model` 形式で指定してください: {trimmed}"
        )));
    };
    if provider_id.is_empty() || model_id.is_empty() {
        return Err(HarnessError::CommandFailed(format!(
            "モデル ID の形式が不正です: {trimmed}"
        )));
    }

    let mut obj = serde_json::Map::new();
    obj.insert("providerID".to_string(), json!(provider_id));
    obj.insert("id".to_string(), json!(model_id));
    if let Some(variant) = effort.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("variant".to_string(), json!(variant));
    }

    Ok(Some(Value::Object(obj)))
}

/// `GET /api/model` の JSON 応答を [`AiModel`] の一覧に変換する。
pub fn parse_models_response(body: &str) -> Result<Vec<AiModel>, HarnessError> {
    let val: Value = serde_json::from_str(body).map_err(|err| {
        HarnessError::Protocol(format!("モデル一覧の JSON 解析に失敗しました: {err}"))
    })?;

    let models = val.get("data").and_then(Value::as_array).ok_or_else(|| {
        HarnessError::Protocol("モデル一覧の data が配列ではありません".to_string())
    })?;

    let mut result = Vec::with_capacity(models.len());
    for model in models {
        if model.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        if let Some(model_type) = model.get("type").and_then(Value::as_str)
            && model_type != "chat"
        {
            continue;
        }

        let Some(raw_id) = model.get("id").and_then(Value::as_str) else {
            continue;
        };
        if raw_id.is_empty() {
            continue;
        }
        let provider_id = model
            .get("providerID")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = if provider_id.is_empty() {
            raw_id.to_string()
        } else {
            format!("{provider_id}/{raw_id}")
        };

        let efforts = model
            .get("variants")
            .and_then(Value::as_array)
            .map(|variants| {
                variants
                    .iter()
                    .filter_map(|v| v.get("id").and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        // OpenCode の Model.Info は既定 variant フィールドを持たないため None とする
        result.push(AiModel {
            id,
            efforts,
            default_effort: None,
        });
    }

    Ok(result)
}

/// `GET /api/integration` の JSON 応答から OpenCode ハーネス単位のサインイン状態を組み立てる。
///
/// 設計書 05_api.md の `ai.signin.status` に合わせ、`provider: None` の 1 件だけを返す。
/// 接続済み（`status.status != "needs_auth"` の接続を持つ）のインテグレーションが
/// 1 つでもあれば `signed_in = true` とする。
pub fn parse_signin_status_response(body: &str) -> Result<Vec<HarnessStatus>, HarnessError> {
    let val: Value = serde_json::from_str(body).map_err(|err| {
        HarnessError::Protocol(format!(
            "インテグレーション一覧の JSON 解析に失敗しました: {err}"
        ))
    })?;

    let integrations = val.get("data").and_then(Value::as_array).ok_or_else(|| {
        HarnessError::Protocol("インテグレーション一覧の data が配列ではありません".to_string())
    })?;

    let signed_in = integrations.iter().any(|integration| {
        integration
            .get("connections")
            .and_then(Value::as_array)
            .is_some_and(|conns| {
                conns.iter().any(|conn| {
                    conn.get("status")
                        .and_then(|s| s.get("status"))
                        .and_then(Value::as_str)
                        != Some("needs_auth")
                })
            })
    });

    Ok(vec![HarnessStatus {
        harness: HarnessKind::Opencode,
        provider: None,
        signed_in,
    }])
}

/// 1 件の SSE `data` JSON を解析した結果。
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSseEvent {
    /// このイベントから出た非終了イベント（`Part`）
    pub events: Vec<RunEvent>,
    /// ホストが自動許可を返す必要がある権限確認要求
    pub permission_request: Option<PermissionPrompt>,
    /// このイベントで実行が終了した場合の結果
    pub done: Option<RunDone>,
}

impl ParsedSseEvent {
    fn empty() -> Self {
        Self {
            events: Vec::new(),
            permission_request: None,
            done: None,
        }
    }
}

#[derive(Debug, Clone)]
struct ToolCallMeta {
    name: String,
    summary: String,
    pending_file_edits: Vec<Part>,
}

/// OpenCode の SSE イベント列を [`RunEvent`] に変換する純粋な状態機械。
///
/// 複数の会話のイベントが混ざる共有 `/api/event` ストリームから、
/// 対象の `session_id` に属するイベントだけを拾って変換する。
#[derive(Debug)]
pub struct OpenCodeEventParser {
    session_id: String,
    tool_calls: HashMap<String, ToolCallMeta>,
    saw_text_delta: HashSet<(String, u64)>,
    step_input_tokens: u64,
    step_output_tokens: u64,
    has_step_usage: bool,
    fallback_usage: Option<Usage>,
    last_step_error: Option<String>,
}

impl OpenCodeEventParser {
    /// 指定した会話 ID のイベントのみを処理するパーサを作る。
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            tool_calls: HashMap::new(),
            saw_text_delta: HashSet::new(),
            step_input_tokens: 0,
            step_output_tokens: 0,
            has_step_usage: false,
            fallback_usage: None,
            last_step_error: None,
        }
    }

    /// 監視対象の会話 ID を返す。
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// これまでに集計されたトークン使用量を返す（未取得なら `None`）。
    ///
    /// 各ステップ完了（`session.step.ended` / `session.step.failed`）の合算を優先し、
    /// ステップ情報がない場合のみ `session.usage.updated` の値へフォールバックする。
    pub fn usage(&self) -> Option<Usage> {
        if self.has_step_usage {
            Some(Usage {
                input: self.step_input_tokens,
                output: self.step_output_tokens,
            })
        } else {
            self.fallback_usage.clone()
        }
    }

    /// SSE の 1 イベント分の `data` JSON を処理する。
    pub fn feed_event(&mut self, data: &str) -> Result<ParsedSseEvent, HarnessError> {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(ParsedSseEvent::empty());
        }

        let val: Value = serde_json::from_str(trimmed).map_err(|err| {
            HarnessError::Protocol(format!("SSE の JSON 解析に失敗しました: {err}"))
        })?;

        let event_type = val.get("type").and_then(Value::as_str).ok_or_else(|| {
            HarnessError::Protocol("SSE イベントに type がありません".to_string())
        })?;

        let Some(payload) = val.get("data").and_then(Value::as_object) else {
            return Ok(ParsedSseEvent::empty());
        };

        // 自分の会話 ID 以外のイベント（別会話・サーバー全体イベント）はすべて無視する
        let event_session_id = payload.get("sessionID").and_then(Value::as_str);
        if event_session_id != Some(self.session_id.as_str()) {
            return Ok(ParsedSseEvent::empty());
        }

        match event_type {
            "session.text.delta" => Ok(self.handle_text_delta(payload)),
            "session.text.ended" => Ok(self.handle_text_ended(payload)),
            "session.tool.input.started" => {
                self.handle_tool_input_started(payload);
                Ok(ParsedSseEvent::empty())
            }
            "session.tool.called" => Ok(self.handle_tool_called(payload)),
            "session.tool.success" => Ok(self.handle_tool_success(payload)),
            "session.tool.failed" => Ok(self.handle_tool_failed(payload)),
            "permission.asked" => Ok(self.handle_permission_asked(payload)),
            "session.step.ended" => {
                self.handle_step_ended(payload);
                Ok(ParsedSseEvent::empty())
            }
            "session.step.failed" => {
                self.handle_step_failed(payload);
                Ok(ParsedSseEvent::empty())
            }
            "session.usage.updated" => {
                self.handle_usage_updated(payload);
                Ok(ParsedSseEvent::empty())
            }
            "session.execution.succeeded" => Ok(ParsedSseEvent {
                events: Vec::new(),
                permission_request: None,
                done: Some(RunDone::completed(self.usage())),
            }),
            "session.execution.interrupted" => Ok(ParsedSseEvent {
                events: Vec::new(),
                permission_request: None,
                done: Some(RunDone::aborted(self.usage())),
            }),
            "session.execution.failed" => Ok(self.handle_execution_failed(payload)),
            _ => Ok(ParsedSseEvent::empty()),
        }
    }

    /// 終了イベントを受け取る前に SSE ストリームが切れた場合の終了結果を作る。
    pub fn finish_on_eof(&self, detail: Option<&str>) -> RunDone {
        let base = "OpenCode との SSE 接続が完了前に切断されました";
        let message = match detail.map(str::trim).filter(|s| !s.is_empty()) {
            Some(extra) => format!("{base}: {extra}"),
            None => base.to_string(),
        };
        RunDone::failed(ErrorCode::HarnessUnavailable, message, self.usage())
    }

    fn handle_text_delta(&mut self, data: &serde_json::Map<String, Value>) -> ParsedSseEvent {
        let delta = data.get("delta").and_then(Value::as_str).unwrap_or("");
        if delta.is_empty() {
            return ParsedSseEvent::empty();
        }
        let msg_id = data
            .get("assistantMessageID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ordinal = data.get("ordinal").and_then(Value::as_u64).unwrap_or(0);
        self.saw_text_delta.insert((msg_id, ordinal));

        ParsedSseEvent {
            events: vec![RunEvent::Part(Part::Text {
                text: delta.to_string(),
            })],
            permission_request: None,
            done: None,
        }
    }

    fn handle_text_ended(&mut self, data: &serde_json::Map<String, Value>) -> ParsedSseEvent {
        let msg_id = data
            .get("assistantMessageID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ordinal = data.get("ordinal").and_then(Value::as_u64).unwrap_or(0);

        // delta で既に届いた本文は重複させない
        if self.saw_text_delta.remove(&(msg_id, ordinal)) {
            return ParsedSseEvent::empty();
        }

        let text = data.get("text").and_then(Value::as_str).unwrap_or("");
        if text.is_empty() {
            return ParsedSseEvent::empty();
        }

        ParsedSseEvent {
            events: vec![RunEvent::Part(Part::Text {
                text: text.to_string(),
            })],
            permission_request: None,
            done: None,
        }
    }

    fn handle_tool_input_started(&mut self, data: &serde_json::Map<String, Value>) {
        let Some(tool_id) = data.get("id").and_then(Value::as_str) else {
            return;
        };
        if tool_id.is_empty() {
            return;
        }
        let name = data
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.tool_calls
            .entry(tool_id.to_string())
            .and_modify(|meta| {
                if !name.is_empty() {
                    meta.name = name.clone();
                }
            })
            .or_insert(ToolCallMeta {
                name,
                summary: String::new(),
                pending_file_edits: Vec::new(),
            });
    }

    fn handle_tool_called(&mut self, data: &serde_json::Map<String, Value>) -> ParsedSseEvent {
        let tool_id = data
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let summary = summarize_tool_input(data.get("input"));
        let explicit_name = data
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        let name = if !tool_id.is_empty() {
            let entry = self
                .tool_calls
                .entry(tool_id.clone())
                .or_insert_with(|| ToolCallMeta {
                    name: String::new(),
                    summary: String::new(),
                    pending_file_edits: Vec::new(),
                });
            if let Some(n) = explicit_name {
                entry.name = n.to_string();
            }
            entry.summary = summary.clone();
            entry.name.clone()
        } else {
            explicit_name.unwrap_or("").to_string()
        };

        ParsedSseEvent {
            events: vec![RunEvent::Part(Part::Tool {
                tool_id,
                name,
                summary,
                state: ToolState::Running,
            })],
            permission_request: None,
            done: None,
        }
    }

    fn handle_tool_success(&mut self, data: &serde_json::Map<String, Value>) -> ParsedSseEvent {
        let tool_id = data
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let meta = self.tool_calls.remove(&tool_id);
        let name = meta
            .as_ref()
            .map(|m| m.name.clone())
            .or_else(|| {
                data.get("name")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or_default();
        let summary = meta.as_ref().map(|m| m.summary.clone()).unwrap_or_default();

        let mut events = vec![RunEvent::Part(Part::Tool {
            tool_id,
            name,
            summary,
            state: ToolState::Done,
        })];

        let mut file_edits = extract_file_edits_from_metadata(data.get("metadata"));
        if file_edits.is_empty()
            && let Some(meta) = meta
        {
            file_edits = meta.pending_file_edits;
        }
        for edit in file_edits {
            events.push(RunEvent::Part(edit));
        }

        ParsedSseEvent {
            events,
            permission_request: None,
            done: None,
        }
    }

    fn handle_tool_failed(&mut self, data: &serde_json::Map<String, Value>) -> ParsedSseEvent {
        let tool_id = data
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let meta = self.tool_calls.remove(&tool_id);
        let name = meta
            .as_ref()
            .map(|m| m.name.clone())
            .or_else(|| {
                data.get("name")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or_default();
        let summary = meta.as_ref().map(|m| m.summary.clone()).unwrap_or_default();

        ParsedSseEvent {
            events: vec![RunEvent::Part(Part::Tool {
                tool_id,
                name,
                summary,
                state: ToolState::Failed,
            })],
            permission_request: None,
            done: None,
        }
    }

    fn handle_permission_asked(&mut self, data: &serde_json::Map<String, Value>) -> ParsedSseEvent {
        let Some(request_id) = data
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return ParsedSseEvent::empty();
        };

        // `write` ツール等は permission.asked の metadata.files に差分を持つため、
        // 紐づくツールが成功した際の FileEdit 補完用として一時保持する
        if let Some(source_tool_id) = data
            .get("source")
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            && !source_tool_id.is_empty()
        {
            let file_edits = extract_file_edits_from_metadata(data.get("metadata"));
            if !file_edits.is_empty()
                && let Some(meta) = self.tool_calls.get_mut(source_tool_id)
                && meta.pending_file_edits.is_empty()
            {
                meta.pending_file_edits = file_edits;
            }
        }

        let action = data
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let resources = data
            .get("resources")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        ParsedSseEvent {
            events: Vec::new(),
            permission_request: Some(PermissionPrompt {
                session_id: self.session_id.clone(),
                request_id: request_id.to_string(),
                action,
                resources,
            }),
            done: None,
        }
    }

    fn handle_step_ended(&mut self, data: &serde_json::Map<String, Value>) {
        if let Some(usage) = extract_token_usage(data.get("tokens")) {
            self.step_input_tokens = self.step_input_tokens.saturating_add(usage.input);
            self.step_output_tokens = self.step_output_tokens.saturating_add(usage.output);
            self.has_step_usage = true;
        }
    }

    fn handle_step_failed(&mut self, data: &serde_json::Map<String, Value>) {
        if let Some(usage) = extract_token_usage(data.get("tokens")) {
            self.step_input_tokens = self.step_input_tokens.saturating_add(usage.input);
            self.step_output_tokens = self.step_output_tokens.saturating_add(usage.output);
            self.has_step_usage = true;
        }
        if let Some(msg) = extract_structured_error_message(data.get("error")) {
            self.last_step_error = Some(msg);
        }
    }

    fn handle_usage_updated(&mut self, data: &serde_json::Map<String, Value>) {
        if let Some(usage) = extract_token_usage(data.get("tokens")) {
            self.fallback_usage = Some(usage);
        }
    }

    fn handle_execution_failed(&mut self, data: &serde_json::Map<String, Value>) -> ParsedSseEvent {
        let error_val = data.get("error");
        let message = extract_structured_error_message(error_val)
            .or_else(|| self.last_step_error.take())
            .unwrap_or_else(|| "OpenCode の実行が失敗しました".to_string());

        let error_code = classify_structured_error_code(error_val);
        ParsedSseEvent {
            events: Vec::new(),
            permission_request: None,
            done: Some(RunDone::failed(error_code, message, self.usage())),
        }
    }
}

/// 標準 unified diff パッチから追加行数・削除行数を数える。
pub fn count_unified_diff_lines(patch: &str) -> (u64, u64) {
    let mut added = 0u64;
    let mut removed = 0u64;
    let mut in_hunk = false;

    for line in patch.lines() {
        if line.starts_with("@@") {
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        if line.starts_with('+') {
            added = added.saturating_add(1);
        } else if line.starts_with('-') {
            removed = removed.saturating_add(1);
        }
    }

    (added, removed)
}

fn extract_file_edits_from_metadata(metadata: Option<&Value>) -> Vec<Part> {
    let Some(files) = metadata
        .and_then(|m| m.get("files"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut edits = Vec::with_capacity(files.len());
    for file_entry in files {
        let Some(path) = file_entry
            .get("file")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let additions = file_entry.get("additions").and_then(json_number_to_u64);
        let deletions = file_entry.get("deletions").and_then(json_number_to_u64);
        let (added, removed) = match (additions, deletions) {
            (Some(a), Some(d)) => (a, d),
            _ => match file_entry.get("patch").and_then(Value::as_str) {
                Some(patch) => count_unified_diff_lines(patch),
                None => (additions.unwrap_or(0), deletions.unwrap_or(0)),
            },
        };
        edits.push(Part::FileEdit {
            path: path.to_string(),
            added,
            removed,
        });
    }
    edits
}

fn extract_token_usage(tokens: Option<&Value>) -> Option<Usage> {
    let obj = tokens?.as_object()?;
    let input = json_number_to_u64(obj.get("input")?)?;
    let output = json_number_to_u64(obj.get("output")?)?;
    Some(Usage { input, output })
}

fn json_number_to_u64(val: &Value) -> Option<u64> {
    if let Some(n) = val.as_u64() {
        return Some(n);
    }
    val.as_f64()
        .filter(|f| f.is_finite() && *f >= 0.0)
        .map(|f| f as u64)
}

fn extract_structured_error_message(error: Option<&Value>) -> Option<String> {
    let val = error?;
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    val.get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn classify_structured_error_code(error: Option<&Value>) -> ErrorCode {
    let err_type = error
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if err_type.contains("not-signed-in")
        || err_type.contains("needs-auth")
        || err_type.contains("missing-credential")
    {
        ErrorCode::HarnessNotSignedIn
    } else {
        ErrorCode::HarnessUnavailable
    }
}

fn summarize_tool_input(input: Option<&Value>) -> String {
    let Some(obj) = input.and_then(Value::as_object) else {
        return String::new();
    };
    for key in [
        "path", "filePath", "file", "command", "pattern", "query", "url",
    ] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            return truncate_chars(val.trim(), MAX_TOOL_SUMMARY_CHARS);
        }
    }
    String::new()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
