use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use nix::{sys::signal::Signal, unistd::Pid};
use remoru_protocol::{
    ErrorCode, HarnessKind, Part, ToolState,
    chat::{AiModel, ChatStatus, HarnessStatus, Usage},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Mutex, Notify, oneshot},
};

use super::*;
use crate::harness::process::{ManagedChild, is_group_alive, send_group_signal};

const FIXTURE_TEXT_ONLY: &str = include_str!("../../../tests/fixtures/opencode/text_only.sse");
const FIXTURE_TOOL_AND_EDIT: &str =
    include_str!("../../../tests/fixtures/opencode/tool_and_edit.sse");
const FIXTURE_PERMISSION_ASKED: &str =
    include_str!("../../../tests/fixtures/opencode/permission_asked.sse");
const FIXTURE_MODELS: &str = include_str!("../../../tests/fixtures/opencode/models.json");
const FIXTURE_INTEGRATIONS: &str =
    include_str!("../../../tests/fixtures/opencode/integrations.json");

fn replay_sse_fixture(
    session_id: &str,
    fixture: &str,
) -> (Vec<RunEvent>, Vec<PermissionPrompt>, Option<RunDone>) {
    let mut decoder = SseDecoder::new();
    let mut parser = OpenCodeEventParser::new(session_id);
    let mut events = Vec::new();
    let mut permissions = Vec::new();
    let mut done = None;

    let mut raw_events = decoder.feed(fixture.as_bytes()).unwrap();
    if let Some(tail) = decoder.finish().unwrap() {
        raw_events.push(tail);
    }

    for raw in raw_events {
        let parsed = parser.feed_event(&raw).unwrap();
        events.extend(parsed.events);
        if let Some(perm) = parsed.permission_request {
            permissions.push(perm);
        }
        if let Some(d) = parsed.done {
            assert!(done.is_none(), "終了イベントは 1 回だけであるべき");
            done = Some(d);
        }
    }

    (events, permissions, done)
}

#[test]
fn parse_text_only_sse_fixture() {
    let (events, permissions, done) =
        replay_sse_fixture("ses_dca5bd2d9ffeHlAnlbmtgehjJL", FIXTURE_TEXT_ONLY);

    assert_eq!(
        events,
        vec![RunEvent::Part(Part::Text {
            text: "こんにちは".to_string(),
        })]
    );
    assert!(permissions.is_empty());

    let done = done.expect("session.execution.succeeded で終了が返るはず");
    assert_eq!(done.status, ChatStatus::Completed);
    assert!(done.error.is_none());
    assert_eq!(
        done.usage,
        Some(Usage {
            input: 15530,
            output: 14,
        })
    );
}

#[test]
fn parse_tool_and_edit_sse_fixture() {
    let (events, permissions, done) =
        replay_sse_fixture("ses_dca5bc171ffeCFGlmHDzNXC0QC", FIXTURE_TOOL_AND_EDIT);

    assert_eq!(
        events,
        vec![
            RunEvent::Part(Part::Tool {
                tool_id: "call_5ea6208f6dda45aa9ef26cb8".to_string(),
                name: "write".to_string(),
                summary: "hello.txt".to_string(),
                state: ToolState::Running,
            }),
            RunEvent::Part(Part::Tool {
                tool_id: "call_5ea6208f6dda45aa9ef26cb8".to_string(),
                name: "write".to_string(),
                summary: "hello.txt".to_string(),
                state: ToolState::Done,
            }),
            RunEvent::Part(Part::Tool {
                tool_id: "call_5dc718229e414644b5b242d8".to_string(),
                name: "edit".to_string(),
                summary: "hello.txt".to_string(),
                state: ToolState::Running,
            }),
            RunEvent::Part(Part::Tool {
                tool_id: "call_5dc718229e414644b5b242d8".to_string(),
                name: "edit".to_string(),
                summary: "hello.txt".to_string(),
                state: ToolState::Done,
            }),
            RunEvent::Part(Part::FileEdit {
                path: "hello.txt".to_string(),
                added: 1,
                removed: 1,
            }),
            RunEvent::Part(Part::Text {
                text: "完了".to_string(),
            }),
        ]
    );
    assert!(permissions.is_empty());

    let done = done.expect("session.execution.succeeded で終了が返るはず");
    assert_eq!(done.status, ChatStatus::Completed);
    assert!(done.error.is_none());
    // 3 ステップ分（13514+71+62=13647, 48+41+10=99）が合算される
    assert_eq!(
        done.usage,
        Some(Usage {
            input: 13647,
            output: 99,
        })
    );
}

#[test]
fn parse_permission_asked_fixture_and_build_reply() {
    let (events, permissions, done) =
        replay_sse_fixture("ses_dca5b9cf8ffeRzvx0YHVE6MoIY", FIXTURE_PERMISSION_ASKED);

    assert_eq!(permissions.len(), 1);
    assert_eq!(
        permissions[0],
        PermissionPrompt {
            session_id: "ses_dca5b9cf8ffeRzvx0YHVE6MoIY".to_string(),
            request_id: "per_235a47582001mUllxr7P63Msue".to_string(),
            action: "edit".to_string(),
            resources: vec!["perm.txt".to_string()],
        }
    );

    let reply = build_permission_reply_request(&permissions[0]);
    assert_eq!(
        reply.path,
        "/api/session/ses_dca5b9cf8ffeRzvx0YHVE6MoIY/permission/per_235a47582001mUllxr7P63Msue/reply"
    );
    assert_eq!(reply.body, json!({ "decision": "once" }));

    // write の permission.asked に含まれていた metadata.files が tool.success 時に FileEdit として出る
    assert_eq!(
        events,
        vec![
            RunEvent::Part(Part::Tool {
                tool_id: "call_52fe2202d83747b0aaaea69a".to_string(),
                name: "write".to_string(),
                summary: "/workspace/project/perm.txt".to_string(),
                state: ToolState::Running,
            }),
            RunEvent::Part(Part::Tool {
                tool_id: "call_52fe2202d83747b0aaaea69a".to_string(),
                name: "write".to_string(),
                summary: "/workspace/project/perm.txt".to_string(),
                state: ToolState::Done,
            }),
            RunEvent::Part(Part::FileEdit {
                path: "perm.txt".to_string(),
                added: 1,
                removed: 0,
            }),
            RunEvent::Part(Part::Text {
                text: "完了".to_string(),
            }),
        ]
    );

    let done = done.expect("完了イベントが出るはず");
    assert_eq!(done.status, ChatStatus::Completed);
    // 2 ステップ分（14540+97=14637, 72+33=105）
    assert_eq!(
        done.usage,
        Some(Usage {
            input: 14637,
            output: 105,
        })
    );
}

#[test]
fn parser_ignores_events_from_other_sessions() {
    // tool_and_edit と text_only を混ぜ、text_only の会話 ID だけを受け取る
    let interleaved = format!("{FIXTURE_TOOL_AND_EDIT}\n{FIXTURE_TEXT_ONLY}");
    let (events, permissions, done) =
        replay_sse_fixture("ses_dca5bd2d9ffeHlAnlbmtgehjJL", &interleaved);

    assert_eq!(
        events,
        vec![RunEvent::Part(Part::Text {
            text: "こんにちは".to_string(),
        })]
    );
    assert!(permissions.is_empty());

    let done = done.expect("対象会話の完了イベントだけ拾うはず");
    assert_eq!(done.status, ChatStatus::Completed);
    assert_eq!(
        done.usage,
        Some(Usage {
            input: 15530,
            output: 14,
        })
    );
}

#[test]
fn parser_handles_tool_failed_execution_failed_interrupted_and_usage_fallback() {
    let mut parser = OpenCodeEventParser::new("ses-err");

    parser
        .feed_event(
            r#"{"type":"session.tool.input.started","data":{"sessionID":"ses-err","id":"t1","name":"bash"}}"#,
        )
        .unwrap();
    let called = parser
        .feed_event(
            r#"{"type":"session.tool.called","data":{"sessionID":"ses-err","id":"t1","input":{"command":"false"}}}"#,
        )
        .unwrap();
    assert_eq!(
        called.events,
        vec![RunEvent::Part(Part::Tool {
            tool_id: "t1".to_string(),
            name: "bash".to_string(),
            summary: "false".to_string(),
            state: ToolState::Running,
        })]
    );

    let failed_tool = parser
        .feed_event(
            r#"{"type":"session.tool.failed","data":{"sessionID":"ses-err","id":"t1","error":{"type":"tool","message":"exit 1"}}}"#,
        )
        .unwrap();
    assert_eq!(
        failed_tool.events,
        vec![RunEvent::Part(Part::Tool {
            tool_id: "t1".to_string(),
            name: "bash".to_string(),
            summary: "false".to_string(),
            state: ToolState::Failed,
        })]
    );

    // step.ended が来ない場合でも session.usage.updated からフォールバックできる
    parser
        .feed_event(
            r#"{"type":"session.usage.updated","data":{"sessionID":"ses-err","tokens":{"input":120,"output":30,"reasoning":0,"cache":{"read":0,"write":0}}}}"#,
        )
        .unwrap();

    let failed = parser
        .feed_event(
            r#"{"type":"session.execution.failed","data":{"sessionID":"ses-err","error":{"type":"provider.error","message":"レート制限に達しました"}}}"#,
        )
        .unwrap();
    let done = failed.done.unwrap();
    assert_eq!(done.status, ChatStatus::Failed);
    assert_eq!(
        done.error.as_ref().map(|e| (e.code, e.message.as_str())),
        Some((ErrorCode::HarnessUnavailable, "レート制限に達しました"))
    );
    assert_eq!(
        done.usage,
        Some(Usage {
            input: 120,
            output: 30,
        })
    );

    // 中断イベントは Aborted
    let mut abort_parser = OpenCodeEventParser::new("ses-abort");
    let aborted = abort_parser
        .feed_event(
            r#"{"type":"session.execution.interrupted","data":{"sessionID":"ses-abort","reason":"user"}}"#,
        )
        .unwrap();
    assert_eq!(aborted.done.unwrap().status, ChatStatus::Aborted);
}

#[test]
fn parse_models_fixture_and_filter_non_chat_or_disabled() {
    let models = parse_models_response(FIXTURE_MODELS).unwrap();
    assert_eq!(models.len(), 5);

    assert_eq!(
        models[0],
        AiModel {
            id: "opencode-go/beam-contributor".to_string(),
            efforts: vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string(),
                "xhigh".to_string(),
                "max".to_string(),
            ],
            default_effort: None,
        }
    );
    assert_eq!(
        models[1],
        AiModel {
            id: "opencode/hy4-flash-free".to_string(),
            efforts: vec!["none".to_string(), "high".to_string()],
            default_effort: None,
        }
    );
    assert_eq!(
        models[2],
        AiModel {
            id: "opencode/mimo-v2.6-flash-free".to_string(),
            efforts: vec![],
            default_effort: None,
        }
    );

    let filtered_raw = json!({
        "location": { "directory": "/workspace/project" },
        "data": [
            { "id": "ok-model", "providerID": "openai", "type": "chat", "enabled": true, "variants": [{ "id": "high" }] },
            { "id": "off-model", "providerID": "openai", "type": "chat", "enabled": false, "variants": [] },
            { "id": "img-model", "providerID": "openai", "type": "image", "enabled": true, "variants": [] }
        ]
    })
    .to_string();
    let filtered = parse_models_response(&filtered_raw).unwrap();
    assert_eq!(
        filtered,
        vec![AiModel {
            id: "openai/ok-model".to_string(),
            efforts: vec!["high".to_string()],
            default_effort: None,
        }]
    );
}

#[test]
fn parse_signin_status_fixture_and_needs_auth() {
    let statuses = parse_signin_status_response(FIXTURE_INTEGRATIONS).unwrap();
    assert_eq!(
        statuses,
        vec![HarnessStatus {
            harness: HarnessKind::Opencode,
            provider: None,
            signed_in: true,
        }]
    );

    // 接続があっても needs_auth だけなら未サインイン扱い
    let only_needs_auth = json!({
        "location": { "directory": "/workspace/project" },
        "data": [
            {
                "id": "expired-provider",
                "name": "Expired",
                "methods": [],
                "connections": [
                    {
                        "type": "credential",
                        "id": "cred_1",
                        "label": "OAuth",
                        "method": "oauth",
                        "status": { "status": "needs_auth", "message": "期限切れ" }
                    }
                ]
            }
        ]
    })
    .to_string();
    assert_eq!(
        parse_signin_status_response(&only_needs_auth).unwrap(),
        vec![HarnessStatus {
            harness: HarnessKind::Opencode,
            provider: None,
            signed_in: false,
        }]
    );

    // 接続が空のインテグレーションだけ、あるいは data が空でも 1 件（signed_in: false）を返す
    let no_connections = json!({
        "location": { "directory": "/workspace/project" },
        "data": [
            { "id": "google", "name": "Google", "methods": [], "connections": [] }
        ]
    })
    .to_string();
    assert_eq!(
        parse_signin_status_response(&no_connections).unwrap(),
        vec![HarnessStatus {
            harness: HarnessKind::Opencode,
            provider: None,
            signed_in: false,
        }]
    );

    let empty_data = json!({
        "location": { "directory": "/workspace/project" },
        "data": []
    })
    .to_string();
    assert_eq!(
        parse_signin_status_response(&empty_data).unwrap(),
        vec![HarnessStatus {
            harness: HarnessKind::Opencode,
            provider: None,
            signed_in: false,
        }]
    );

    // needs_auth と接続済みが混在していれば 1 つでも有効な接続があるため signed_in: true
    let mixed = json!({
        "location": { "directory": "/workspace/project" },
        "data": [
            {
                "id": "expired-provider",
                "connections": [
                    { "type": "credential", "id": "c1", "status": { "status": "needs_auth" } }
                ]
            },
            {
                "id": "ok-provider",
                "connections": [
                    { "type": "credential", "id": "c2", "method": "key" }
                ]
            }
        ]
    })
    .to_string();
    assert_eq!(
        parse_signin_status_response(&mixed).unwrap(),
        vec![HarnessStatus {
            harness: HarnessKind::Opencode,
            provider: None,
            signed_in: true,
        }]
    );
}

#[test]
fn build_model_ref_formats_and_validates() {
    assert_eq!(build_model_ref("", None).unwrap(), None);
    assert_eq!(
        build_model_ref("opencode/mimo-v2.6-flash-free", None).unwrap(),
        Some(json!({
            "providerID": "opencode",
            "id": "mimo-v2.6-flash-free",
        }))
    );
    assert_eq!(
        build_model_ref("openrouter/anthropic/claude-3.5-sonnet", Some("high")).unwrap(),
        Some(json!({
            "providerID": "openrouter",
            "id": "anthropic/claude-3.5-sonnet",
            "variant": "high",
        }))
    );
    assert!(build_model_ref("no-slash-model", None).is_err());
    assert!(build_model_ref("/missing-provider", None).is_err());
    assert!(build_model_ref("missing-model/", None).is_err());
}

#[test]
fn sse_decoder_handles_splits_comments_multiline_and_limits() {
    let mut decoder = SseDecoder::with_limits(32, 64);

    // コメント行と CRLF のチャンク分割、複数 data 行の結合
    assert!(decoder.feed(b": heartbeat\r").unwrap().is_empty());
    assert!(decoder.feed(b"\ndata: line1\r\n").unwrap().is_empty());
    assert!(decoder.feed(b"data: line2\n").unwrap().is_empty());
    let events = decoder.feed(b"\n").unwrap();
    assert_eq!(events, vec!["line1\nline2".to_string()]);

    // 1 行上限超過
    let mut line_limited = SseDecoder::with_limits(8, 64);
    let err = line_limited.feed(b"data: 123456789\n").unwrap_err();
    assert!(matches!(err, HarnessError::Protocol(_)));

    // 1 イベント上限超過
    let mut event_limited = SseDecoder::with_limits(64, 10);
    event_limited.feed(b"data: 123456\n").unwrap();
    let err = event_limited.feed(b"data: 789012\n").unwrap_err();
    assert!(matches!(err, HarnessError::Protocol(_)));
}

#[tokio::test]
async fn missing_cli_returns_harness_unavailable() {
    let harness = OpenCodeHarness::with_command("remoru-nonexistent-opencode-binary-xyz");

    let err = harness.models().await.unwrap_err();
    assert!(matches!(err, HarnessError::CliNotFound { .. }));
    assert_eq!(err.error_code(), ErrorCode::HarnessUnavailable);

    let err = harness.signin_status().await.unwrap_err();
    assert!(matches!(err, HarnessError::CliNotFound { .. }));
    assert_eq!(err.error_code(), ErrorCode::HarnessUnavailable);

    let err = harness
        .start(RunRequest {
            cwd: PathBuf::from("/tmp"),
            model: "opencode/mimo-v2.6-flash-free".to_string(),
            effort: None,
            text: "こんにちは".to_string(),
            session_id: None,
        })
        .await
        .err()
        .unwrap();
    assert!(matches!(err, HarnessError::CliNotFound { .. }));
    assert_eq!(err.error_code(), ErrorCode::HarnessUnavailable);
}

/// インプロセスの最小 HTTP/1.1 モックサーバーで受け取ったリクエスト。
#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

async fn read_http_request(stream: &mut TcpStream) -> Option<RecordedHttpRequest> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let n = reader.read_line(&mut request_line).await.ok()?;
    if n == 0 {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.ok()?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body_bytes = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body_bytes).await.ok()?;
    }
    let body = String::from_utf8_lossy(&body_bytes).to_string();

    Some(RecordedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

async fn write_json_response(stream: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn write_empty_response(stream: &mut TcpStream, status: &str) {
    let resp = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

/// モック HTTP サーバーに対して `permission.asked` が届いた際、ホストが Basic 認証付きで
/// `POST /api/session/{sid}/permission/{reqId}/reply`（`{"decision":"once"}`）を自動送信し、
/// その後ツール完了とテキスト応答まで完走することを確認する。
#[tokio::test]
async fn mock_server_auto_approves_permission_request() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let password = "secret-test-password";
    // `opencode:secret-test-password` の Base64
    let expected_auth = "Basic b3BlbmNvZGU6c2VjcmV0LXRlc3QtcGFzc3dvcmQ=";

    let prompt_sent = Arc::new(Notify::new());
    let (perm_tx, perm_rx) = oneshot::channel::<RecordedHttpRequest>();
    let perm_tx = Arc::new(Mutex::new(Some(perm_tx)));
    let perm_rx = Arc::new(Mutex::new(Some(perm_rx)));
    let auth_failures = Arc::new(StdMutex::new(Vec::<String>::new()));

    let server_task = {
        let prompt_sent = Arc::clone(&prompt_sent);
        let perm_tx = Arc::clone(&perm_tx);
        let perm_rx = Arc::clone(&perm_rx);
        let auth_failures = Arc::clone(&auth_failures);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let prompt_sent = Arc::clone(&prompt_sent);
                let perm_tx = Arc::clone(&perm_tx);
                let perm_rx = Arc::clone(&perm_rx);
                let auth_failures = Arc::clone(&auth_failures);
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut stream).await else {
                        return;
                    };
                    if req.headers.get("authorization").map(String::as_str) != Some(expected_auth) {
                        auth_failures
                            .lock()
                            .unwrap()
                            .push(format!("{} {}", req.method, req.path));
                        write_json_response(
                            &mut stream,
                            "401 Unauthorized",
                            r#"{"message":"bad auth"}"#,
                        )
                        .await;
                        return;
                    }

                    match (req.method.as_str(), req.path.as_str()) {
                        ("POST", "/api/session") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"ses_perm_mock"}}"#,
                            )
                            .await;
                        }
                        ("POST", "/api/session/ses_perm_mock/prompt") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"msg_1","sessionID":"ses_perm_mock"}}"#,
                            )
                            .await;
                            prompt_sent.notify_waiters();
                        }
                        ("POST", "/api/session/ses_perm_mock/permission/per_mock_1/reply") => {
                            write_empty_response(&mut stream, "204 No Content").await;
                            if let Some(tx) = perm_tx.lock().await.take() {
                                let _ = tx.send(req);
                            }
                        }
                        ("GET", "/api/event") => {
                            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.flush().await;

                            prompt_sent.notified().await;

                            let pre_events = [
                                r#"{"type":"session.tool.input.started","data":{"sessionID":"ses_perm_mock","id":"call_1","name":"write"}}"#,
                                r#"{"type":"session.tool.called","data":{"sessionID":"ses_perm_mock","id":"call_1","input":{"path":"perm.txt"}}}"#,
                                r#"{"type":"permission.asked","data":{"id":"per_mock_1","sessionID":"ses_perm_mock","action":"edit","resources":["perm.txt"],"metadata":{"files":[{"file":"perm.txt","additions":1,"deletions":0}]},"source":{"type":"tool","id":"call_1"}}}"#,
                            ];
                            for ev in pre_events {
                                let frame = format!("data: {ev}\n\n");
                                let _ = stream.write_all(frame.as_bytes()).await;
                            }
                            let _ = stream.flush().await;

                            // ホストから権限許可の POST が届くのを待ってから後続イベントを送る
                            let rx = perm_rx.lock().await.take();
                            if let Some(rx) = rx {
                                let recorded = tokio::time::timeout(Duration::from_secs(5), rx)
                                    .await
                                    .expect("権限許可 POST が届くはず")
                                    .unwrap();
                                let body_val: Value = serde_json::from_str(&recorded.body).unwrap();
                                assert_eq!(body_val, json!({ "decision": "once" }));
                            }

                            let post_events = [
                                r#"{"type":"permission.replied","data":{"sessionID":"ses_perm_mock","requestID":"per_mock_1","reply":"once"}}"#,
                                r#"{"type":"session.tool.success","data":{"sessionID":"ses_perm_mock","id":"call_1","content":[{"type":"text","text":"ok"}],"metadata":{"truncated":false}}}"#,
                                r#"{"type":"session.text.delta","data":{"sessionID":"ses_perm_mock","assistantMessageID":"m1","ordinal":0,"delta":"許可後に完了"}}"#,
                                r#"{"type":"session.step.ended","data":{"sessionID":"ses_perm_mock","tokens":{"input":50,"output":10,"reasoning":0,"cache":{"read":0,"write":0}}}}"#,
                                r#"{"type":"session.execution.succeeded","data":{"sessionID":"ses_perm_mock"}}"#,
                            ];
                            for ev in post_events {
                                let frame = format!("data: {ev}\n\n");
                                let _ = stream.write_all(frame.as_bytes()).await;
                            }
                            let _ = stream.flush().await;
                        }
                        _ => {
                            write_json_response(
                                &mut stream,
                                "404 Not Found",
                                r#"{"message":"not found"}"#,
                            )
                            .await;
                        }
                    }
                });
            }
        })
    };

    let dir = tempfile::tempdir().unwrap();
    let harness = OpenCodeHarness::with_server_url(format!("http://{addr}"), password);
    let mut run = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/mimo-v2.6-flash-free".to_string(),
            effort: None,
            text: "perm.txt を作って".to_string(),
            session_id: None,
        })
        .await
        .unwrap();

    let mut received = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = run.events.recv().await {
            received.push(ev);
        }
    })
    .await
    .expect("権限許可後のストリームが完了するはず");

    server_task.abort();
    assert!(
        auth_failures.lock().unwrap().is_empty(),
        "全リクエストに正しい Basic 認証が付くはず"
    );
    assert_eq!(
        received,
        vec![
            RunEvent::SessionId("ses_perm_mock".to_string()),
            RunEvent::Part(Part::Tool {
                tool_id: "call_1".to_string(),
                name: "write".to_string(),
                summary: "perm.txt".to_string(),
                state: ToolState::Running,
            }),
            RunEvent::Part(Part::Tool {
                tool_id: "call_1".to_string(),
                name: "write".to_string(),
                summary: "perm.txt".to_string(),
                state: ToolState::Done,
            }),
            RunEvent::Part(Part::FileEdit {
                path: "perm.txt".to_string(),
                added: 1,
                removed: 0,
            }),
            RunEvent::Part(Part::Text {
                text: "許可後に完了".to_string(),
            }),
            RunEvent::Done(RunDone::completed(Some(Usage {
                input: 50,
                output: 10,
            }))),
        ]
    );
}

/// `run.abort()` が `POST /api/session/{sid}/interrupt` を呼び、`Aborted` の終了イベントを
/// 1 回だけ出してサーバー自体は止めないこと、また会話継続時に `POST /api/session/{sid}/model`
/// が呼ばれることを確認する。
#[tokio::test]
async fn mock_server_abort_and_session_continuation() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let password = "pw";

    let (interrupt_tx, interrupt_rx) = oneshot::channel::<String>();
    let interrupt_tx = Arc::new(Mutex::new(Some(interrupt_tx)));
    let switched_model = Arc::new(StdMutex::new(Option::<Value>::None));
    let prompt_sent = Arc::new(Notify::new());

    let server_task = {
        let interrupt_tx = Arc::clone(&interrupt_tx);
        let switched_model = Arc::clone(&switched_model);
        let prompt_sent = Arc::clone(&prompt_sent);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let interrupt_tx = Arc::clone(&interrupt_tx);
                let switched_model = Arc::clone(&switched_model);
                let prompt_sent = Arc::clone(&prompt_sent);
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut stream).await else {
                        return;
                    };
                    match (req.method.as_str(), req.path.as_str()) {
                        ("POST", "/api/session/ses_existing/model") => {
                            let val: Value = serde_json::from_str(&req.body).unwrap();
                            *switched_model.lock().unwrap() = Some(val);
                            write_empty_response(&mut stream, "204 No Content").await;
                        }
                        ("POST", "/api/session/ses_existing/prompt") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"msg_2","sessionID":"ses_existing"}}"#,
                            )
                            .await;
                            prompt_sent.notify_waiters();
                        }
                        ("POST", "/api/session/ses_existing/interrupt") => {
                            write_json_response(&mut stream, "200 OK", r#"{"interrupted":true}"#)
                                .await;
                            if let Some(tx) = interrupt_tx.lock().await.take() {
                                let _ = tx.send(req.path);
                            }
                        }
                        ("GET", "/api/event") => {
                            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.flush().await;
                            prompt_sent.notified().await;
                            let started = "data: {\"type\":\"session.execution.started\",\"data\":{\"sessionID\":\"ses_existing\"}}\n\n";
                            let _ = stream.write_all(started.as_bytes()).await;
                            let _ = stream.flush().await;
                            // クライアントが中断するまで開き続ける
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        _ => {
                            write_json_response(
                                &mut stream,
                                "404 Not Found",
                                r#"{"message":"not found"}"#,
                            )
                            .await;
                        }
                    }
                });
            }
        })
    };

    let dir = tempfile::tempdir().unwrap();
    let harness = OpenCodeHarness::with_server_url(format!("http://{addr}"), password);
    let mut run = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode-go/beam-contributor".to_string(),
            effort: Some("high".to_string()),
            text: "長く待機するタスク".to_string(),
            session_id: Some("ses_existing".to_string()),
        })
        .await
        .unwrap();

    // まず SessionId が届き、モデル切替 API が呼ばれていることを確認
    let first = tokio::time::timeout(Duration::from_secs(3), run.events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, RunEvent::SessionId("ses_existing".to_string()));
    assert_eq!(
        *switched_model.lock().unwrap(),
        Some(json!({
            "model": {
                "providerID": "opencode-go",
                "id": "beam-contributor",
                "variant": "high",
            }
        }))
    );

    run.abort();

    let interrupt_path = tokio::time::timeout(Duration::from_secs(3), interrupt_rx)
        .await
        .expect("interrupt API が呼ばれるはず")
        .unwrap();
    assert_eq!(interrupt_path, "/api/session/ses_existing/interrupt");

    let mut done_events = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = run.events.recv().await {
            if let RunEvent::Done(done) = ev {
                done_events.push(done);
            }
        }
    })
    .await
    .expect("中断後にストリームが閉じるはず");

    server_task.abort();
    assert_eq!(done_events.len(), 1);
    assert_eq!(done_events[0].status, ChatStatus::Aborted);
    assert!(done_events[0].error.is_none());
}

/// テスト用の実行可能スクリプトを作成する（Linux の ETXTBSY 回避のため子プロセス経由）。
fn write_executable_script(path: &Path, body: &str) {
    use std::io::Write;
    let mut child = std::process::Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod +x \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "テスト用スクリプトの作成に失敗: {status}");
}

async fn wait_for_group_dead(pgid: Pid, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if !is_group_alive(pgid) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn wait_for_group_dead_blocking(pgid: Pid, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if !is_group_alive(pgid) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn write_sigterm_ignoring_server_script(script_path: &Path, pid_file: &Path) {
    let fake_cli = format!(
        r#"#!/usr/bin/env python3
import base64, os, signal, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

signal.signal(signal.SIGTERM, signal.SIG_IGN)

args = sys.argv[1:]
host = "127.0.0.1"
port = 0
i = 1
while i < len(args):
    if args[i] == "--hostname":
        host = args[i + 1]
        i += 2
    elif args[i] == "--port":
        port = int(args[i + 1])
        i += 2
    else:
        i += 1

password = os.environ.get("OPENCODE_SERVER_PASSWORD", "")
expected_auth = "Basic " + base64.b64encode(f"opencode:{{password}}".encode()).decode()

with open({pid_path:?}, "w", encoding="utf-8") as f:
    f.write(str(os.getpid()))

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, fmt, *args):
        pass
    def do_GET(self):
        if self.headers.get("Authorization") != expected_auth:
            self.send_response(401)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if self.path == "/api/info":
            body = b'{{"version":"2.2.5"}}'
        elif self.path == "/api/model":
            body = b'{{"data":[{{"id":"m1","providerID":"opencode","type":"chat","enabled":true,"variants":[]}}]}}'
        else:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

server = ThreadingHTTPServer((host, port), Handler)
server.serve_forever()
"#,
        pid_path = pid_file.display().to_string()
    );
    write_executable_script(script_path, &fake_cli);
}

fn has_python3() -> bool {
    which::which("python3").is_ok()
}

/// 偽 OpenCode CLI を使って、サーバーの初回起動・再利用・異常終了後の再起動・
/// 起動ごとのパスワード検証・`shutdown()` による停止を一貫して確認する。
#[tokio::test]
async fn managed_server_reuses_process_and_restarts_after_crash() {
    if !has_python3() {
        eprintln!("python3 が PATH に見つからないためテストをスキップします");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let launches_log = dir.path().join("launches.log");
    let script_path = dir.path().join("fake-opencode.py");

    let fake_cli = format!(
        r#"#!/usr/bin/env python3
import base64, json, os, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

args = sys.argv[1:]
assert args[0] == "serve", f"unexpected subcommand: {{args}}"
host = "127.0.0.1"
port = 0
i = 1
while i < len(args):
    if args[i] == "--hostname":
        host = args[i + 1]
        i += 2
    elif args[i] == "--port":
        port = int(args[i + 1])
        i += 2
    else:
        i += 1

password = os.environ.get("OPENCODE_SERVER_PASSWORD", "")
assert len(password) >= 32, "expected random OPENCODE_SERVER_PASSWORD"
assert "OPENCODE_PASSWORD" not in os.environ, "OPENCODE_PASSWORD should be removed"
expected_auth = "Basic " + base64.b64encode(f"opencode:{{password}}".encode()).decode()

with open({log_path:?}, "a", encoding="utf-8") as f:
    f.write(json.dumps({{"pid": os.getpid(), "pw": password}}) + "\n")

prompt_ready = threading.Event()
latest_sid = ["ses_fake_1"]

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, fmt, *args):
        pass
    def check_auth(self):
        if self.headers.get("Authorization") != expected_auth:
            body = b'{{"message":"unauthorized"}}'
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return False
        return True
    def send_json(self, code, obj):
        body = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if not self.check_auth():
            return
        if self.path == "/api/info":
            self.send_json(200, {{"version": "2.2.5", "pid": os.getpid(), "urls": [], "paths": {{"tmp": "/tmp"}}}})
        elif self.path == "/api/model":
            self.send_json(200, {{
                "location": {{"directory": "/workspace"}},
                "data": [{{"id": "fast-free", "modelID": "fast-free", "providerID": "opencode", "type": "chat", "enabled": True, "variants": [{{"id": "low"}}, {{"id": "high"}}]}}]
            }})
        elif self.path == "/api/integration":
            self.send_json(200, {{
                "location": {{"directory": "/workspace"}},
                "data": [{{"id": "opencode-go", "name": "OpenCode Go", "methods": [], "connections": [{{"type": "credential", "id": "c1", "label": "k", "method": "key"}}]}}]
            }})
        elif self.path == "/api/event":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.flush()
            prompt_ready.wait(timeout=10)
            prompt_ready.clear()
            sid = latest_sid[0]
            events = [
                {{"type": "session.text.delta", "data": {{"sessionID": sid, "assistantMessageID": "m1", "ordinal": 0, "delta": f"pid={{os.getpid()}}"}}}},
                {{"type": "session.step.ended", "data": {{"sessionID": sid, "tokens": {{"input": 10, "output": 5, "reasoning": 0, "cache": {{"read": 0, "write": 0}}}}}}}},
                {{"type": "session.execution.succeeded", "data": {{"sessionID": sid}}}},
            ]
            for ev in events:
                self.wfile.write(f"data: {{json.dumps(ev)}}\n\n".encode("utf-8"))
                self.wfile.flush()
        else:
            self.send_json(404, {{"message": "not found"}})
    def do_POST(self):
        if not self.check_auth():
            return
        length = int(self.headers.get("Content-Length", "0"))
        if length > 0:
            self.rfile.read(length)
        if self.path == "/api/session":
            latest_sid[0] = f"ses_{{os.getpid()}}"
            self.send_json(200, {{"data": {{"id": latest_sid[0]}}}})
        elif self.path.endswith("/prompt"):
            self.send_json(200, {{"data": {{"id": "msg_1", "sessionID": latest_sid[0]}}}})
            prompt_ready.set()
        elif self.path.endswith("/interrupt"):
            self.send_json(200, {{"interrupted": True}})
        else:
            self.send_json(404, {{"message": "not found"}})

server = ThreadingHTTPServer((host, port), Handler)
print(f"server listening on http://{{host}}:{{port}}", flush=True)
server.serve_forever()
"#,
        log_path = launches_log.display().to_string()
    );
    write_executable_script(&script_path, &fake_cli);

    let harness =
        OpenCodeHarness::with_command(&script_path).with_startup_timeout(Duration::from_secs(5));

    // 1 回目（models）でサーバーが起動される
    let models = harness.models().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "opencode/fast-free");
    assert_eq!(
        models[0].efforts,
        vec!["low".to_string(), "high".to_string()]
    );

    let statuses = harness.signin_status().await.unwrap();
    assert_eq!(
        statuses,
        vec![HarnessStatus {
            harness: HarnessKind::Opencode,
            provider: None,
            signed_in: true,
        }]
    );

    // 2 回目（start）では同じサーバープロセスを使い回す
    let mut run1 = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/fast-free".to_string(),
            effort: None,
            text: "1 回目".to_string(),
            session_id: None,
        })
        .await
        .unwrap();

    let mut text1 = String::new();
    let mut done1 = Vec::new();
    while let Some(ev) = run1.events.recv().await {
        match ev {
            RunEvent::Part(Part::Text { text }) => text1.push_str(&text),
            RunEvent::Done(done) => done1.push(done),
            _ => {}
        }
    }
    assert_eq!(done1.len(), 1);
    assert_eq!(done1[0].status, ChatStatus::Completed);

    let launches_before: Vec<Value> = std::fs::read_to_string(&launches_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        launches_before.len(),
        1,
        "models / signin_status / start で 1 つのサーバーを使い回すはず"
    );
    let pid1 = launches_before[0]["pid"].as_i64().unwrap() as i32;
    let pw1 = launches_before[0]["pw"].as_str().unwrap().to_string();
    assert_eq!(text1, format!("pid={pid1}"));

    // サーバーを SIGKILL で異常終了させる
    let pgid1 = Pid::from_raw(pid1);
    send_group_signal(pgid1, Signal::SIGKILL).unwrap();
    assert!(
        wait_for_group_dead(pgid1, Duration::from_secs(3)).await,
        "SIGKILL 後にサーバープロセスが終了するはず"
    );

    // 次の実行で自動的に新しいサーバーを起動し直す（パスワードも別乱数になる）
    let mut run2 = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/fast-free".to_string(),
            effort: None,
            text: "2 回目（再起動後）".to_string(),
            session_id: None,
        })
        .await
        .unwrap();

    let mut text2 = String::new();
    let mut done2 = Vec::new();
    while let Some(ev) = run2.events.recv().await {
        match ev {
            RunEvent::Part(Part::Text { text }) => text2.push_str(&text),
            RunEvent::Done(done) => done2.push(done),
            _ => {}
        }
    }
    assert_eq!(done2.len(), 1);
    assert_eq!(done2[0].status, ChatStatus::Completed);

    let launches_after: Vec<Value> = std::fs::read_to_string(&launches_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(launches_after.len(), 2, "異常終了後に再起動されるはず");
    let pid2 = launches_after[1]["pid"].as_i64().unwrap() as i32;
    let pw2 = launches_after[1]["pw"].as_str().unwrap().to_string();
    assert_ne!(pid1, pid2, "新しい PID で起動し直されるはず");
    assert_ne!(pw1, pw2, "起動ごとに異なる乱数パスワードが使われるはず");
    assert_eq!(text2, format!("pid={pid2}"));

    // shutdown() で管理中サーバーが確実に停止する
    harness.shutdown().await;
    assert!(
        wait_for_group_dead(Pid::from_raw(pid2), Duration::from_secs(3)).await,
        "shutdown() 後にサーバープロセスが終了するはず"
    );
}

/// 実行途中に SSE ストリームが切断された場合、対象セッションを中断してから
/// `Failed`（`HARNESS_UNAVAILABLE`）の終了イベントを 1 回だけ出すことを確認する。
#[tokio::test]
async fn sse_eof_mid_run_emits_single_failed_done() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let prompt_sent = Arc::new(Notify::new());
    let (interrupt_tx, interrupt_rx) = oneshot::channel::<String>();
    let interrupt_tx = Arc::new(Mutex::new(Some(interrupt_tx)));

    let server_task = {
        let prompt_sent = Arc::clone(&prompt_sent);
        let interrupt_tx = Arc::clone(&interrupt_tx);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let prompt_sent = Arc::clone(&prompt_sent);
                let interrupt_tx = Arc::clone(&interrupt_tx);
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut stream).await else {
                        return;
                    };
                    match (req.method.as_str(), req.path.as_str()) {
                        ("POST", "/api/session") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"ses_eof"}}"#,
                            )
                            .await;
                        }
                        ("POST", "/api/session/ses_eof/prompt") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"msg_1","sessionID":"ses_eof"}}"#,
                            )
                            .await;
                            prompt_sent.notify_waiters();
                        }
                        ("POST", "/api/session/ses_eof/interrupt") => {
                            write_json_response(&mut stream, "200 OK", r#"{"interrupted":true}"#)
                                .await;
                            if let Some(tx) = interrupt_tx.lock().await.take() {
                                let _ = tx.send(req.path);
                            }
                        }
                        ("GET", "/api/event") => {
                            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.flush().await;
                            prompt_sent.notified().await;
                            let partial = "data: {\"type\":\"session.text.delta\",\"data\":{\"sessionID\":\"ses_eof\",\"assistantMessageID\":\"m1\",\"ordinal\":0,\"delta\":\"途中\"}}\n\n";
                            let _ = stream.write_all(partial.as_bytes()).await;
                            let _ = stream.flush().await;
                            // 終了イベントを出さずにソケットを閉じる
                        }
                        _ => {
                            write_json_response(
                                &mut stream,
                                "404 Not Found",
                                r#"{"message":"not found"}"#,
                            )
                            .await;
                        }
                    }
                });
            }
        })
    };

    let dir = tempfile::tempdir().unwrap();
    let harness = OpenCodeHarness::with_server_url(format!("http://{addr}"), "pw");
    let mut run = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/mimo-v2.6-flash-free".to_string(),
            effort: None,
            text: "途中で落ちる".to_string(),
            session_id: None,
        })
        .await
        .unwrap();

    let mut texts = Vec::new();
    let mut done_events = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = run.events.recv().await {
            match ev {
                RunEvent::Part(Part::Text { text }) => texts.push(text),
                RunEvent::Done(done) => done_events.push(done),
                _ => {}
            }
        }
    })
    .await
    .expect("SSE 切断後に終了するはず");

    let interrupt_path = tokio::time::timeout(Duration::from_secs(3), interrupt_rx)
        .await
        .expect("SSE 切断時に interrupt API が呼ばれるはず")
        .unwrap();

    server_task.abort();
    assert_eq!(interrupt_path, "/api/session/ses_eof/interrupt");
    assert_eq!(texts, vec!["途中".to_string()]);
    assert_eq!(done_events.len(), 1);
    assert_eq!(done_events[0].status, ChatStatus::Failed);
    assert_eq!(
        done_events[0].error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
}

/// 権限許可 API が 500 を返しても SSE 接続が維持されるケースで、
/// 確認待ちで固まらず対象セッションを中断して `Done(Failed)` を 1 回だけ出すことを確認する。
#[tokio::test]
async fn permission_reply_http_error_interrupts_and_emits_single_failed_done() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let prompt_sent = Arc::new(Notify::new());
    let (interrupt_tx, interrupt_rx) = oneshot::channel::<String>();
    let interrupt_tx = Arc::new(Mutex::new(Some(interrupt_tx)));

    let server_task = {
        let prompt_sent = Arc::clone(&prompt_sent);
        let interrupt_tx = Arc::clone(&interrupt_tx);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let prompt_sent = Arc::clone(&prompt_sent);
                let interrupt_tx = Arc::clone(&interrupt_tx);
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut stream).await else {
                        return;
                    };
                    match (req.method.as_str(), req.path.as_str()) {
                        ("POST", "/api/session") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"ses_perm_500"}}"#,
                            )
                            .await;
                        }
                        ("POST", "/api/session/ses_perm_500/prompt") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"msg_1","sessionID":"ses_perm_500"}}"#,
                            )
                            .await;
                            prompt_sent.notify_waiters();
                        }
                        ("POST", "/api/session/ses_perm_500/permission/per_500/reply") => {
                            write_json_response(
                                &mut stream,
                                "500 Internal Server Error",
                                r#"{"message":"permission store error"}"#,
                            )
                            .await;
                        }
                        ("POST", "/api/session/ses_perm_500/interrupt") => {
                            write_json_response(&mut stream, "200 OK", r#"{"interrupted":true}"#)
                                .await;
                            if let Some(tx) = interrupt_tx.lock().await.take() {
                                let _ = tx.send(req.path);
                            }
                        }
                        ("GET", "/api/event") => {
                            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.flush().await;
                            prompt_sent.notified().await;
                            let ask = concat!(
                                "data: {\"type\":\"permission.asked\",\"data\":",
                                "{\"id\":\"per_500\",\"sessionID\":\"ses_perm_500\",",
                                "\"action\":\"edit\",\"resources\":[\"a.txt\"]}}\n\n"
                            );
                            let _ = stream.write_all(ask.as_bytes()).await;
                            let _ = stream.flush().await;
                            // SSE 接続自体は維持し続ける
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        _ => {
                            write_json_response(
                                &mut stream,
                                "404 Not Found",
                                r#"{"message":"not found"}"#,
                            )
                            .await;
                        }
                    }
                });
            }
        })
    };

    let dir = tempfile::tempdir().unwrap();
    let harness = OpenCodeHarness::with_server_url(format!("http://{addr}"), "pw");
    let mut run = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/mimo-v2.6-flash-free".to_string(),
            effort: None,
            text: "a.txt を編集して".to_string(),
            session_id: None,
        })
        .await
        .unwrap();

    let mut done_events = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = run.events.recv().await {
            if let RunEvent::Done(done) = ev {
                done_events.push(done);
            }
        }
    })
    .await
    .expect("権限許可失敗時に終了イベントが出てストリームが閉じるはず");

    let interrupt_path = tokio::time::timeout(Duration::from_secs(3), interrupt_rx)
        .await
        .expect("権限許可失敗時に interrupt API が呼ばれるはず")
        .unwrap();

    server_task.abort();
    assert_eq!(interrupt_path, "/api/session/ses_perm_500/interrupt");
    assert_eq!(done_events.len(), 1);
    assert_eq!(done_events[0].status, ChatStatus::Failed);
    assert_eq!(
        done_events[0].error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
}

/// SSE の JSON 解析失敗時に対象セッションを中断し、interrupt 自体が失敗しても
/// `Done(Failed)` を 1 回だけ送ることを確認する。
#[tokio::test]
async fn sse_json_parse_error_interrupts_and_emits_single_failed_done() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let prompt_sent = Arc::new(Notify::new());
    let (interrupt_tx, interrupt_rx) = oneshot::channel::<String>();
    let interrupt_tx = Arc::new(Mutex::new(Some(interrupt_tx)));

    let server_task = {
        let prompt_sent = Arc::clone(&prompt_sent);
        let interrupt_tx = Arc::clone(&interrupt_tx);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let prompt_sent = Arc::clone(&prompt_sent);
                let interrupt_tx = Arc::clone(&interrupt_tx);
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut stream).await else {
                        return;
                    };
                    match (req.method.as_str(), req.path.as_str()) {
                        ("POST", "/api/session") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"ses_bad_json"}}"#,
                            )
                            .await;
                        }
                        ("POST", "/api/session/ses_bad_json/prompt") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"msg_1","sessionID":"ses_bad_json"}}"#,
                            )
                            .await;
                            prompt_sent.notify_waiters();
                        }
                        ("POST", "/api/session/ses_bad_json/interrupt") => {
                            // interrupt 自体が 500 を返しても Done(Failed) が 1 回出ることも併せて確認
                            write_json_response(
                                &mut stream,
                                "500 Internal Server Error",
                                r#"{"message":"interrupt failed"}"#,
                            )
                            .await;
                            if let Some(tx) = interrupt_tx.lock().await.take() {
                                let _ = tx.send(req.path);
                            }
                        }
                        ("GET", "/api/event") => {
                            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.flush().await;
                            prompt_sent.notified().await;
                            let broken = "data: {not-valid-json\n\n";
                            let _ = stream.write_all(broken.as_bytes()).await;
                            let _ = stream.flush().await;
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        _ => {
                            write_json_response(
                                &mut stream,
                                "404 Not Found",
                                r#"{"message":"not found"}"#,
                            )
                            .await;
                        }
                    }
                });
            }
        })
    };

    let dir = tempfile::tempdir().unwrap();
    let harness = OpenCodeHarness::with_server_url(format!("http://{addr}"), "pw");
    let mut run = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/mimo-v2.6-flash-free".to_string(),
            effort: None,
            text: "壊れた JSON".to_string(),
            session_id: None,
        })
        .await
        .unwrap();

    let mut done_events = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = run.events.recv().await {
            if let RunEvent::Done(done) = ev {
                done_events.push(done);
            }
        }
    })
    .await
    .expect("JSON 解析失敗後に終了するはず");

    let interrupt_path = tokio::time::timeout(Duration::from_secs(3), interrupt_rx)
        .await
        .expect("JSON 解析失敗時に interrupt API が呼ばれるはず")
        .unwrap();

    server_task.abort();
    assert_eq!(interrupt_path, "/api/session/ses_bad_json/interrupt");
    assert_eq!(done_events.len(), 1);
    assert_eq!(done_events[0].status, ChatStatus::Failed);
    assert_eq!(
        done_events[0].error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
}

/// SSE の 1 行サイズ上限超過時にも対象セッションを中断してから `Done(Failed)` を 1 回だけ送ることを確認する。
#[tokio::test]
async fn sse_size_limit_exceeded_interrupts_and_emits_single_failed_done() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let prompt_sent = Arc::new(Notify::new());
    let (interrupt_tx, interrupt_rx) = oneshot::channel::<String>();
    let interrupt_tx = Arc::new(Mutex::new(Some(interrupt_tx)));

    let server_task = {
        let prompt_sent = Arc::clone(&prompt_sent);
        let interrupt_tx = Arc::clone(&interrupt_tx);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let prompt_sent = Arc::clone(&prompt_sent);
                let interrupt_tx = Arc::clone(&interrupt_tx);
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut stream).await else {
                        return;
                    };
                    match (req.method.as_str(), req.path.as_str()) {
                        ("POST", "/api/session") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"ses_oversize"}}"#,
                            )
                            .await;
                        }
                        ("POST", "/api/session/ses_oversize/prompt") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"msg_1","sessionID":"ses_oversize"}}"#,
                            )
                            .await;
                            prompt_sent.notify_waiters();
                        }
                        ("POST", "/api/session/ses_oversize/interrupt") => {
                            write_json_response(&mut stream, "200 OK", r#"{"interrupted":true}"#)
                                .await;
                            if let Some(tx) = interrupt_tx.lock().await.take() {
                                let _ = tx.send(req.path);
                            }
                        }
                        ("GET", "/api/event") => {
                            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.flush().await;
                            prompt_sent.notified().await;
                            let oversized = format!("data: {}\n\n", "x".repeat(128));
                            let _ = stream.write_all(oversized.as_bytes()).await;
                            let _ = stream.flush().await;
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        _ => {
                            write_json_response(
                                &mut stream,
                                "404 Not Found",
                                r#"{"message":"not found"}"#,
                            )
                            .await;
                        }
                    }
                });
            }
        })
    };

    let dir = tempfile::tempdir().unwrap();
    let harness =
        OpenCodeHarness::with_server_url(format!("http://{addr}"), "pw").with_sse_limits(32, 64);
    let mut run = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/mimo-v2.6-flash-free".to_string(),
            effort: None,
            text: "上限超過".to_string(),
            session_id: None,
        })
        .await
        .unwrap();

    let mut done_events = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = run.events.recv().await {
            if let RunEvent::Done(done) = ev {
                done_events.push(done);
            }
        }
    })
    .await
    .expect("サイズ超過後に終了するはず");

    let interrupt_path = tokio::time::timeout(Duration::from_secs(3), interrupt_rx)
        .await
        .expect("サイズ超過時に interrupt API が呼ばれるはず")
        .unwrap();

    server_task.abort();
    assert_eq!(interrupt_path, "/api/session/ses_oversize/interrupt");
    assert_eq!(done_events.len(), 1);
    assert_eq!(done_events[0].status, ChatStatus::Failed);
    assert_eq!(
        done_events[0].error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
}

/// プロンプト API が処理を開始した後に応答ヘッダーがリクエストタイムアウト以上遅延しても、
/// `start()` で監視タスクと中断ハンドルが作られており、タイムアウト時に対象セッションを中断して
/// `Done(Failed)` を 1 回だけ送ることを確認する。
#[tokio::test]
async fn prompt_response_timeout_interrupts_and_emits_single_failed_done() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let prompt_received = Arc::new(Notify::new());
    let (interrupt_tx, interrupt_rx) = oneshot::channel::<String>();
    let interrupt_tx = Arc::new(Mutex::new(Some(interrupt_tx)));

    let server_task = {
        let prompt_received = Arc::clone(&prompt_received);
        let interrupt_tx = Arc::clone(&interrupt_tx);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let prompt_received = Arc::clone(&prompt_received);
                let interrupt_tx = Arc::clone(&interrupt_tx);
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut stream).await else {
                        return;
                    };
                    match (req.method.as_str(), req.path.as_str()) {
                        ("POST", "/api/session") => {
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"ses_prompt_timeout"}}"#,
                            )
                            .await;
                        }
                        ("POST", "/api/session/ses_prompt_timeout/prompt") => {
                            // サーバー側では処理を開始したものの、応答ヘッダーをタイムアウト以上遅延させる
                            prompt_received.notify_waiters();
                            tokio::time::sleep(Duration::from_secs(5)).await;
                            write_json_response(
                                &mut stream,
                                "200 OK",
                                r#"{"data":{"id":"msg_1","sessionID":"ses_prompt_timeout"}}"#,
                            )
                            .await;
                        }
                        ("POST", "/api/session/ses_prompt_timeout/interrupt") => {
                            write_json_response(&mut stream, "200 OK", r#"{"interrupted":true}"#)
                                .await;
                            if let Some(tx) = interrupt_tx.lock().await.take() {
                                let _ = tx.send(req.path);
                            }
                        }
                        ("GET", "/api/event") => {
                            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.flush().await;
                            prompt_received.notified().await;
                            let delta = "data: {\"type\":\"session.text.delta\",\"data\":{\"sessionID\":\"ses_prompt_timeout\",\"assistantMessageID\":\"m1\",\"ordinal\":0,\"delta\":\"開始済み\"}}\n\n";
                            let _ = stream.write_all(delta.as_bytes()).await;
                            let _ = stream.flush().await;
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        _ => {
                            write_json_response(
                                &mut stream,
                                "404 Not Found",
                                r#"{"message":"not found"}"#,
                            )
                            .await;
                        }
                    }
                });
            }
        })
    };

    let dir = tempfile::tempdir().unwrap();
    let harness = OpenCodeHarness::with_server_url(format!("http://{addr}"), "pw")
        .with_request_timeout(Duration::from_millis(250));
    let mut run = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/mimo-v2.6-flash-free".to_string(),
            effort: None,
            text: "応答ヘッダーが遅れる".to_string(),
            session_id: None,
        })
        .await
        .expect("プロンプト送信前から監視タスクを開始するため start() は成功するはず");

    let mut texts = Vec::new();
    let mut done_events = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = run.events.recv().await {
            match ev {
                RunEvent::Part(Part::Text { text }) => texts.push(text),
                RunEvent::Done(done) => done_events.push(done),
                _ => {}
            }
        }
    })
    .await
    .expect("プロンプトのタイムアウト後に終了イベントが出て閉じるはず");

    let interrupt_path = tokio::time::timeout(Duration::from_secs(3), interrupt_rx)
        .await
        .expect("プロンプトのタイムアウト時に interrupt API が呼ばれるはず")
        .unwrap();

    server_task.abort();
    assert_eq!(interrupt_path, "/api/session/ses_prompt_timeout/interrupt");
    assert_eq!(texts, vec!["開始済み".to_string()]);
    assert_eq!(done_events.len(), 1);
    assert_eq!(done_events[0].status, ChatStatus::Failed);
    assert_eq!(
        done_events[0].error.as_ref().map(|e| e.code),
        Some(ErrorCode::HarnessUnavailable)
    );
}

/// SIGTERM を無視する偽サーバーを起動し、`shutdown()` を呼ばずにハーネスを `Drop` したとき、
/// 回収スレッドが猶予後に SIGKILL で確実にプロセスグループを停止することを確認する。
#[tokio::test]
async fn drop_kills_sigterm_ignoring_managed_server() {
    if !has_python3() {
        eprintln!("python3 が PATH に見つからないためテストをスキップします");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("server.pid");
    let script_path = dir.path().join("sigterm-ignore-opencode.py");
    write_sigterm_ignoring_server_script(&script_path, &pid_file);

    let harness = OpenCodeHarness::with_command(&script_path)
        .with_startup_timeout(Duration::from_secs(5))
        .with_shutdown_grace(Duration::from_millis(250));

    let models = harness.models().await.unwrap();
    assert_eq!(models.len(), 1);

    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let pgid = Pid::from_raw(pid);
    assert!(is_group_alive(pgid), "Drop 前はサーバーが稼働しているはず");

    // shutdown() を呼ばずにハーネスを破棄する
    drop(harness);

    assert!(
        wait_for_group_dead(pgid, Duration::from_secs(20)).await,
        "SIGTERM を無視するサーバーも Drop 後の猶予経過で SIGKILL されて停止するはず"
    );
}

/// SIGTERM を無視する偽サーバーに対して `shutdown()` を短い timeout で打ち切っても、
/// キャンセル時にガードが回収スレッドを起こしてプロセスグループを停止することを確認する。
#[tokio::test]
async fn cancelled_shutdown_still_kills_sigterm_ignoring_server() {
    if !has_python3() {
        eprintln!("python3 が PATH に見つからないためテストをスキップします");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("server.pid");
    let script_path = dir.path().join("sigterm-ignore-cancel-opencode.py");
    write_sigterm_ignoring_server_script(&script_path, &pid_file);

    let harness = OpenCodeHarness::with_command(&script_path)
        .with_startup_timeout(Duration::from_secs(5))
        .with_shutdown_grace(Duration::from_secs(1));

    let models = harness.models().await.unwrap();
    assert_eq!(models.len(), 1);

    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let pgid = Pid::from_raw(pid);
    assert!(
        is_group_alive(pgid),
        "shutdown 開始前はサーバーが稼働しているはず"
    );

    // 猶予時間（1 秒）より短い timeout で shutdown() を途中で打ち切る
    let cancelled = tokio::time::timeout(Duration::from_millis(100), harness.shutdown()).await;
    assert!(
        cancelled.is_err(),
        "SIGTERM 無視サーバーに対する shutdown() は猶予時間前の timeout で打ち切られるはず"
    );

    // harness を破棄する前でも、キャンセルされた shutdown() のガードが回収スレッドで停止させる
    assert!(
        wait_for_group_dead(pgid, Duration::from_secs(20)).await,
        "shutdown() が途中でキャンセルされても回収スレッドが SIGKILL でサーバーを停止するはず"
    );
    drop(harness);
}

/// 自前の Tokio Runtime の `block_on` 内で SIGTERM を無視するサーバーを起動し、
/// `block_on` 末尾でハーネスを破棄した直後に Runtime ごと破棄しても、
/// Tokio に依存しない回収スレッドがプロセスグループを停止することを確認する。
#[test]
fn runtime_drop_after_harness_drop_still_kills_sigterm_ignoring_server() {
    if !has_python3() {
        eprintln!("python3 が PATH に見つからないためテストをスキップします");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("server.pid");
    let script_path = dir.path().join("sigterm-ignore-runtime-drop-opencode.py");
    write_sigterm_ignoring_server_script(&script_path, &pid_file);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let pgid = rt.block_on(async {
        let harness = OpenCodeHarness::with_command(&script_path)
            .with_startup_timeout(Duration::from_secs(5))
            .with_shutdown_grace(Duration::from_millis(500));

        let models = harness.models().await.unwrap();
        assert_eq!(models.len(), 1);

        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let pgid = Pid::from_raw(pid);
        assert!(is_group_alive(pgid), "Drop 前はサーバーが稼働しているはず");

        // block_on の末尾で shutdown() を呼ばずにハーネスを破棄する
        drop(harness);
        pgid
    });

    // 直後にランタイムごと破棄する
    drop(rt);

    assert!(
        wait_for_group_dead_blocking(pgid, Duration::from_secs(20)),
        "ハーネス破棄直後に Tokio ランタイムを破棄しても回収スレッドが SIGKILL でサーバーを停止するはず"
    );
}

/// Tokio ランタイム外での同期回収（SIGTERM → 猶予 → SIGKILL）が
/// SIGTERM を無視するプロセスグループを確実に停止することを確認する。
#[tokio::test]
async fn blocking_reaper_kills_sigterm_ignoring_child() {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.args(["-c", r#"trap "" TERM; sleep 60"#]);
    let mut child = ManagedChild::spawn_in_process_group(&mut cmd).unwrap();
    let pgid = child.pgid();

    // trap '' TERM が有効になるまで少し待つ
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(is_group_alive(pgid));

    // Tokio ランタイムのない素のスレッドで同期回収を呼ぶ
    std::thread::spawn(move || {
        server::terminate_process_group_blocking(pgid, Duration::from_millis(250));
    })
    .join()
    .unwrap();

    assert!(
        !is_group_alive(pgid),
        "同期回収後も SIGTERM 無視プロセスが確実に終了しているはず"
    );
    let _ = child.wait().await;
}

/// 空きポート取得後に別プロセスが同じポートを奪った場合、別の空きポートで
/// 再試行して起動に成功すること、および上限回数を超えたら失敗を返すことを確認する。
#[tokio::test]
async fn port_conflict_retries_on_new_free_port_and_respects_limit() {
    if !has_python3() {
        eprintln!("python3 が PATH に見つからないためテストをスキップします");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("bind-check-opencode.py");
    let fake_cli = r#"#!/usr/bin/env python3
import base64, os, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

class StrictHTTPServer(ThreadingHTTPServer):
    allow_reuse_address = False

args = sys.argv[1:]
host = "127.0.0.1"
port = 0
i = 1
while i < len(args):
    if args[i] == "--hostname":
        host = args[i + 1]
        i += 2
    elif args[i] == "--port":
        port = int(args[i + 1])
        i += 2
    else:
        i += 1

password = os.environ.get("OPENCODE_SERVER_PASSWORD", "")
expected_auth = "Basic " + base64.b64encode(f"opencode:{password}".encode()).decode()

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, fmt, *args):
        pass
    def do_GET(self):
        if self.headers.get("Authorization") != expected_auth:
            self.send_response(401)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if self.path == "/api/info":
            body = b'{"version":"2.2.5"}'
        elif self.path == "/api/model":
            body = b'{"data":[{"id":"retry-ok","providerID":"opencode","type":"chat","enabled":true,"variants":[]}]}'
        else:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

server = StrictHTTPServer((host, port), Handler)
server.serve_forever()
"#;
    write_executable_script(&script_path, fake_cli);

    // 競合させるポートを実際に bind して保持しておく
    let occupied = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let occupied_port = occupied.local_addr().unwrap().port();

    // 最初の 2 回は競合ポートを返し、3 回目で空きポートを返すと起動に成功する
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_clone = Arc::clone(&attempts);
    let harness = OpenCodeHarness::with_command(&script_path)
        .with_startup_timeout(Duration::from_secs(5))
        .with_port_picker(move || {
            let n = attempts_clone.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                Ok(occupied_port)
            } else {
                server::pick_free_port()
            }
        });

    let models = harness.models().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "opencode/retry-ok");
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        3,
        "2 回のポート競合後に 3 回目の空きポートで起動に成功するはず"
    );
    harness.shutdown().await;

    // すべて競合ポートを返し続けると、初回 + 最大 3 回の再試行（計 4 回）で諦めてエラーを返す
    let exhausted_attempts = Arc::new(AtomicUsize::new(0));
    let exhausted_clone = Arc::clone(&exhausted_attempts);
    let failing_harness = OpenCodeHarness::with_command(&script_path)
        .with_startup_timeout(Duration::from_secs(5))
        .with_port_picker(move || {
            exhausted_clone.fetch_add(1, Ordering::SeqCst);
            Ok(occupied_port)
        });

    let err = failing_harness.models().await.unwrap_err();
    assert!(matches!(err, HarnessError::CommandFailed(_)));
    assert_eq!(
        exhausted_attempts.load(Ordering::SeqCst),
        4,
        "初回 1 回 + 再試行 3 回 = 計 4 回で打ち切るはず"
    );
    drop(occupied);
}

/// 実機の OpenCode CLI を使ってモデル一覧・サインイン状態・1 往復の実行を確認する統合テスト。
/// 外部 API を消費するため既定では `#[ignore]` とし、手動で `-- --ignored` を付けて確認する。
#[tokio::test]
#[ignore = "実機の OpenCode CLI と外部モデル API を呼ぶため手動実行のみ"]
async fn live_opencode_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let harness = OpenCodeHarness::new();

    let models = harness.models().await.unwrap();
    assert!(!models.is_empty(), "モデル一覧が空ではないはず");

    let statuses = harness.signin_status().await.unwrap();
    assert_eq!(
        statuses.len(),
        1,
        "OpenCode のサインイン状態は 1 件であるはず"
    );
    assert_eq!(statuses[0].harness, HarnessKind::Opencode);
    assert_eq!(statuses[0].provider, None);

    let mut run = harness
        .start(RunRequest {
            cwd: dir.path().to_path_buf(),
            model: "opencode/mimo-v2.6-flash-free".to_string(),
            effort: None,
            text: "こんにちはとだけ返して。ツールは使わないで。".to_string(),
            session_id: None,
        })
        .await
        .unwrap();

    let mut session_id = None;
    let mut text = String::new();
    let mut done_events = Vec::new();

    while let Some(ev) = run.events.recv().await {
        match ev {
            RunEvent::SessionId(sid) => session_id = Some(sid),
            RunEvent::Part(Part::Text { text: chunk }) => text.push_str(&chunk),
            RunEvent::Part(_) => {}
            RunEvent::Done(done) => done_events.push(done),
        }
    }

    harness.shutdown().await;

    assert!(session_id.is_some(), "会話 ID が取れるはず");
    assert!(!text.trim().is_empty(), "本文が返るはず");
    assert_eq!(done_events.len(), 1);
    assert_eq!(done_events[0].status, ChatStatus::Completed);
    assert!(done_events[0].usage.is_some(), "Usage が取れるはず");
}
