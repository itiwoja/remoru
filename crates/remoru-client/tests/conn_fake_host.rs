//! 偽ホスト（`TcpListener` ＋ `tokio_tungstenite::accept_async`）を使った
//! 接続タスクの統合テスト（docs/design/05_api.md「接続」、03_architecture.md「配置 > exe」）。

use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use remoru_client::conn::task::{ConnOptions, spawn};
use remoru_client::conn::{ConnCommand, ConnEnvelope, ConnEvent, IdGen};
use remoru_client::state::{ConnPhase, ConnState};
use remoru_protocol::conn::{ClientOs, ConnHello, ConnResync, ConnWelcome};
use remoru_protocol::{Envelope, ErrorBody, ErrorCode, HarnessKind, PROTOCOL_VERSION};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

const TEST_TIMEOUT: Duration = Duration::from_secs(5);
/// テストで Connect に付ける世代（イベントの世代がこれと一致することを `recv_event` が比べる）
const GEN: u64 = 7;

fn short_options() -> ConnOptions {
    ConnOptions {
        client_os: ClientOs::Linux,
        client_version: "0.9.9-test".to_string(),
        idle_timeout: Duration::from_secs(5),
        backoff_initial: Duration::from_millis(40),
        backoff_max: Duration::from_millis(120),
        welcome_timeout: Duration::from_secs(2),
        resync_timeout: Duration::from_secs(2),
        write_timeout: Duration::from_secs(2),
    }
}

fn make_welcome(current_seq: u64) -> ConnWelcome {
    ConnWelcome {
        host_version: "0.1.0".to_string(),
        current_seq,
        capabilities: vec![HarnessKind::Pi],
        active_runs: vec![],
    }
}

fn make_welcome_env(ref_id: &str, welcome: &ConnWelcome) -> Envelope {
    Envelope {
        v: PROTOCOL_VERSION,
        id: "h-000001".to_string(),
        kind: "conn.welcome".to_string(),
        r#ref: Some(ref_id.to_string()),
        seq: None,
        data: serde_json::to_value(welcome).unwrap(),
        error: None,
    }
}

fn make_deny_env(ref_id: Option<&str>, code: ErrorCode) -> Envelope {
    Envelope {
        v: PROTOCOL_VERSION,
        id: "h-000002".to_string(),
        kind: "conn.deny".to_string(),
        r#ref: ref_id.map(str::to_string),
        seq: None,
        data: serde_json::json!({}),
        error: Some(ErrorBody {
            code,
            message: "denied".to_string(),
            details: None,
        }),
    }
}

fn make_resync_response(ref_id: &str, error: Option<ErrorCode>) -> Envelope {
    Envelope {
        v: PROTOCOL_VERSION,
        id: "h-000003".to_string(),
        kind: "conn.resync".to_string(),
        r#ref: Some(ref_id.to_string()),
        seq: None,
        data: serde_json::json!({}),
        error: error.map(|code| ErrorBody {
            code,
            message: "resync error".to_string(),
            details: None,
        }),
    }
}

async fn accept_ws(listener: &TcpListener) -> WebSocketStream<TcpStream> {
    let (stream, _) = listener.accept().await.unwrap();
    tokio_tungstenite::accept_async(stream).await.unwrap()
}

async fn recv_envelope(ws: &mut WebSocketStream<TcpStream>) -> Envelope {
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("想定外のフレームを受信: {other:?}"),
        }
    }
}

async fn send_envelope(ws: &mut WebSocketStream<TcpStream>, env: &Envelope) {
    let json = serde_json::to_string(env).unwrap();
    ws.send(Message::Text(json.into())).await.unwrap();
}

async fn recv_envelope_ev(rx: &mut mpsc::UnboundedReceiver<ConnEnvelope>) -> ConnEnvelope {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("イベント待機がタイムアウト")
        .expect("イベントチャネルが閉じた")
}

/// イベントを受け、世代が `generation` と一致することを確かめて中身を返す。
async fn recv_event_gen(
    rx: &mut mpsc::UnboundedReceiver<ConnEnvelope>,
    generation: u64,
) -> ConnEvent {
    let env = recv_envelope_ev(rx).await;
    assert_eq!(
        env.generation, generation,
        "イベントの世代が Connect と違う: {:?}",
        env.event
    );
    env.event
}

async fn recv_event(rx: &mut mpsc::UnboundedReceiver<ConnEnvelope>) -> ConnEvent {
    recv_event_gen(rx, GEN).await
}

/// 受信したイベントをそのまま `ConnState::apply` に通して返すヘルパー。
async fn recv_and_apply(
    rx: &mut mpsc::UnboundedReceiver<ConnEnvelope>,
    state: &mut ConnState,
) -> ConnEvent {
    let ev = recv_event(rx).await;
    state.apply(&ev);
    ev
}

/// 受信バッファを小さくしたローカルリスナー（読み取り停止時の書き込み詰まり再現用）。
fn bind_small_recv_buf_listener() -> TcpListener {
    let socket = TcpSocket::new_v4().unwrap();
    let _ = socket.set_recv_buffer_size(4096);
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    socket.listen(16).unwrap()
}

/// 1. hello の中身（token・clientOs・clientVersion・v）→ welcome で Welcome{reconnect:false}
#[tokio::test]
async fn hello_and_welcome_initial() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "secret-token-123".to_string(),
                generation: GEN,
            })
            .unwrap();

        let mut ws = accept_ws(&listener).await;
        let hello_env = recv_envelope(&mut ws).await;
        assert_eq!(hello_env.v, PROTOCOL_VERSION);
        assert!(hello_env.id.starts_with("c-"), "id={}", hello_env.id);
        assert_eq!(hello_env.kind, "conn.hello");

        let hello: ConnHello = serde_json::from_value(hello_env.data).unwrap();
        assert_eq!(hello.token, "secret-token-123");
        assert_eq!(hello.client_os, ClientOs::Linux);
        assert_eq!(hello.client_version, "0.9.9-test");

        let welcome = make_welcome(10);
        send_envelope(&mut ws, &make_welcome_env(&hello_env.id, &welcome)).await;

        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome {
                welcome,
                reconnect: false,
            }
        );

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn chunk_replay_dedup_and_host_change() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        use remoru_protocol::conn::{ActiveRun, RunKind};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: listener.local_addr().unwrap().to_string(),
                token: "tok".into(),
                generation: GEN,
            })
            .unwrap();
        let mut ws = accept_ws(&listener).await;
        let hello = recv_envelope(&mut ws).await;
        let mut welcome = make_welcome(10);
        welcome.active_runs = ["r", "other"]
            .into_iter()
            .map(|r| ActiveRun {
                run_id: r.into(),
                session_id: "s".into(),
                kind: RunKind::Chat,
            })
            .collect();
        send_envelope(&mut ws, &make_welcome_env(&hello.id, &welcome)).await;
        let _ = recv_event(&mut ev_rx).await;
        let _ = recv_event(&mut ev_rx).await;
        let chunk = |kind: &str, run: &str, index: Option<u64>| {
            let mut data = serde_json::json!({"runId": run});
            if let Some(index) = index {
                data["chunkIndex"] = index.into();
            }
            Envelope {
                v: PROTOCOL_VERSION,
                id: "h".into(),
                kind: kind.into(),
                r#ref: None,
                seq: None,
                data,
                error: None,
            }
        };
        let first = chunk("chat.chunk", "r", Some(0));
        let other = chunk("shell.chunk", "other", Some(0));
        for event in [&first, &other] {
            send_envelope(&mut ws, event).await;
            assert_eq!(
                recv_event(&mut ev_rx).await,
                ConnEvent::Message(event.clone())
            );
        }
        drop(ws);
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);
        let mut ws = accept_ws(&listener).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: true }
        );
        let hello = recv_envelope(&mut ws).await;
        send_envelope(&mut ws, &make_welcome_env(&hello.id, &welcome)).await;
        let _ = recv_event(&mut ev_rx).await;
        let resync = recv_envelope(&mut ws).await;
        let body: ConnResync = serde_json::from_value(resync.data.clone()).unwrap();
        assert_eq!(body.last_seq, 10);
        send_envelope(&mut ws, &make_resync_response(&resync.id, None)).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::ResyncDone { last_seq: 10 }
        );
        let next = chunk("chat.chunk", "r", Some(1));
        let legacy = chunk("shell.chunk", "other", None);
        for event in [&first, &other, &next, &legacy, &legacy] {
            send_envelope(&mut ws, event).await;
        }
        for event in [&next, &legacy, &legacy] {
            assert_eq!(
                recv_event(&mut ev_rx).await,
                ConnEvent::Message(event.clone())
            );
        }
        let done = Envelope {
            kind: "chat.done".into(),
            ..first.clone()
        };
        send_envelope(&mut ws, &done).await;
        send_envelope(&mut ws, &first).await;
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Message(done));
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Message(first.clone())
        );
        cmd_tx
            .send(ConnCommand::Connect {
                address: listener2.local_addr().unwrap().to_string(),
                token: "tok".into(),
                generation: GEN,
            })
            .unwrap();
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::TargetChanged);
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        let mut ws2 = accept_ws(&listener2).await;
        let hello = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello.id, &welcome)).await;
        let _ = recv_event(&mut ev_rx).await;
        send_envelope(&mut ws2, &other).await;
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Message(other));
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 2. AUTH_FAILED の deny → Denied、再接続しない（一定時間待っても次の接続が来ない）
#[tokio::test]
async fn auth_failed_denies_and_does_not_reconnect() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "wrong-token".to_string(),
                generation: GEN,
            })
            .unwrap();

        let mut ws = accept_ws(&listener).await;
        let hello_env = recv_envelope(&mut ws).await;
        send_envelope(
            &mut ws,
            &make_deny_env(Some(&hello_env.id), ErrorCode::AuthFailed),
        )
        .await;
        let _ = ws.close(None).await;

        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Denied(ErrorCode::AuthFailed)
        );

        // バックオフ（40ms）より十分長く待っても再接続してこない
        let next_conn = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(
            next_conn.is_err(),
            "AUTH_FAILED 後に再接続が発生してしまった"
        );

        // Closed などの余計なイベントも来ない
        let extra_ev = tokio::time::timeout(Duration::from_millis(50), ev_rx.recv()).await;
        assert!(extra_ev.is_err(), "想定外の追加イベント: {extra_ev:?}");

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 2b. PROTOCOL_VERSION_MISMATCH の deny でも再接続しない
#[tokio::test]
async fn protocol_version_mismatch_does_not_reconnect() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        let mut ws = accept_ws(&listener).await;
        let hello_env = recv_envelope(&mut ws).await;
        send_envelope(
            &mut ws,
            &make_deny_env(Some(&hello_env.id), ErrorCode::ProtocolVersionMismatch),
        )
        .await;
        let _ = ws.close(None).await;

        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Denied(ErrorCode::ProtocolVersionMismatch)
        );

        let next_conn = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(
            next_conn.is_err(),
            "PROTOCOL_VERSION_MISMATCH 後に再接続が発生してしまった"
        );

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 3. SUPERSEDED → Denied、再接続しない。ReconnectHere で再び hello が来る
#[tokio::test]
async fn superseded_waits_for_reconnect_here() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "my-token".to_string(),
                generation: GEN,
            })
            .unwrap();

        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        let welcome1 = make_welcome(5);
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &welcome1)).await;

        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome {
                welcome: welcome1,
                reconnect: false,
            }
        );

        // 別端末が接続したとして SUPERSEDED を送って切る
        send_envelope(&mut ws1, &make_deny_env(None, ErrorCode::Superseded)).await;
        let _ = ws1.close(None).await;

        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Denied(ErrorCode::Superseded)
        );

        // 自動では再接続しない
        let auto_reconnect =
            tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(
            auto_reconnect.is_err(),
            "SUPERSEDED 後に自動で再接続してしまった"
        );

        // ReconnectHere で同じ接続先・トークンへ再び接続し hello が届く
        cmd_tx.send(ConnCommand::ReconnectHere).unwrap();

        let mut ws2 = accept_ws(&listener).await;
        let hello2_env = recv_envelope(&mut ws2).await;
        assert_eq!(hello2_env.kind, "conn.hello");
        let hello2: ConnHello = serde_json::from_value(hello2_env.data).unwrap();
        assert_eq!(hello2.token, "my-token");

        let welcome2 = make_welcome(8);
        send_envelope(&mut ws2, &make_welcome_env(&hello2_env.id, &welcome2)).await;

        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome {
                welcome: welcome2,
                reconnect: true,
            }
        );

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 4. 接続後にホストが切る → Closed → 待ち時間後に再接続 → welcome →
/// `conn.resync{lastSeq}` が受け取った最大 seq で届く → 成功応答で ResyncDone
#[tokio::test]
async fn reconnect_resyncs_from_max_seq_and_emits_resync_done() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        // 1 回目の接続
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        let welcome1 = make_welcome(10);
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &welcome1)).await;

        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Welcome {
                welcome: welcome1,
                reconnect: false,
            }
        );

        // seq=12, seq=15, seq=11 の順でイベントを送り、最大値 15 が記憶されることを確かめる
        for seq in [12u64, 15, 11] {
            let ev = Envelope {
                v: PROTOCOL_VERSION,
                id: format!("h-{seq:06}"),
                kind: "repo.changed".to_string(),
                r#ref: None,
                seq: Some(seq),
                data: serde_json::json!({ "seq": seq }),
                error: None,
            };
            send_envelope(&mut ws1, &ev).await;
            assert_eq!(
                recv_and_apply(&mut ev_rx, &mut state).await,
                ConnEvent::Message(ev)
            );
        }
        assert_eq!(state.last_seq, 15);

        // ホストが切断
        drop(ws1);
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );
        assert_eq!(state.phase, ConnPhase::Disconnected);

        // 待ち時間後に再接続してくる
        let mut ws2 = accept_ws(&listener).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: true }
        );

        let hello2 = recv_envelope(&mut ws2).await;
        assert_eq!(hello2.kind, "conn.hello");

        let welcome2 = make_welcome(20);
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &welcome2)).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Welcome {
                welcome: welcome2,
                reconnect: true,
            }
        );
        assert!(state.reloading);

        // conn.resync が最大 seq = 15 で届く
        let resync_env = recv_envelope(&mut ws2).await;
        assert_eq!(resync_env.kind, "conn.resync");
        let resync: ConnResync = serde_json::from_value(resync_env.data).unwrap();
        assert_eq!(resync.last_seq, 15);

        // 再送イベントは Message で流れ、完了応答で ResyncDone{last_seq: 20} が出る
        let replayed = Envelope {
            v: PROTOCOL_VERSION,
            id: "h-000016".to_string(),
            kind: "conn.resync.event".to_string(),
            r#ref: None,
            seq: Some(16),
            data: serde_json::json!({}),
            error: None,
        };
        send_envelope(&mut ws2, &replayed).await;
        send_envelope(&mut ws2, &make_resync_response(&resync_env.id, None)).await;

        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Message(replayed)
        );
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::ResyncDone { last_seq: 20 }
        );
        assert_eq!(state.phase, ConnPhase::Connected);
        assert!(!state.reloading);
        assert_eq!(state.last_seq, 20);

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 5. resync に SEQ_TOO_OLD → SeqTooOld
#[tokio::test]
async fn resync_seq_too_old_emits_event() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        // 初回接続
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(3))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome

        // 切断 → 再接続
        drop(ws1);
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );

        let mut ws2 = accept_ws(&listener).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting { reconnect: true }
        let hello2 = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &make_welcome(999))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome { reconnect: true }

        let resync_env = recv_envelope(&mut ws2).await;
        assert_eq!(resync_env.kind, "conn.resync");
        let resync: ConnResync = serde_json::from_value(resync_env.data).unwrap();
        assert_eq!(resync.last_seq, 3);

        send_envelope(
            &mut ws2,
            &make_resync_response(&resync_env.id, Some(ErrorCode::SeqTooOld)),
        )
        .await;

        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::SeqTooOld { last_seq: 999 }
        );
        assert_eq!(state.phase, ConnPhase::Connected);
        assert!(!state.reloading);
        assert_eq!(state.last_seq, 999);

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 6. 偽ホストが Ping を送ると Pong が返り、無通信タイマーも更新される
#[tokio::test]
async fn ping_from_host_receives_pong() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.idle_timeout = Duration::from_millis(160);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        let mut ws = accept_ws(&listener).await;
        let hello = recv_envelope(&mut ws).await;
        send_envelope(&mut ws, &make_welcome_env(&hello.id, &make_welcome(1))).await;
        let _ = recv_event(&mut ev_rx).await; // Connecting
        let _ = recv_event(&mut ev_rx).await; // Welcome

        // idle_timeout (160ms) より長い合計時間 (約 240ms) にわたり 60ms ごとに Ping を送る
        for i in 0..4u8 {
            tokio::time::sleep(Duration::from_millis(60)).await;
            let payload = format!("remoru-ping-{i}").into_bytes();
            ws.send(Message::Ping(payload.clone().into()))
                .await
                .unwrap();

            let reply = tokio::time::timeout(Duration::from_secs(1), ws.next())
                .await
                .expect("Pong の受信がタイムアウト")
                .expect("ストリーム終了")
                .expect("WS エラー");

            match reply {
                Message::Pong(bytes) => assert_eq!(bytes.as_ref(), payload.as_slice()),
                other => panic!("Pong を期待したが {other:?} を受信"),
            }
        }

        // Ping を受け続けている間は切断イベントが出ない
        assert!(
            ev_rx.try_recv().is_err(),
            "Ping 受信中にもかかわらず切断等のイベントが発生した"
        );

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 7. 無通信タイムアウト（テストでは短い idle_timeout）なら切って再接続する
#[tokio::test]
async fn idle_timeout_disconnects_and_reconnects() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.idle_timeout = Duration::from_millis(120);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        // 1 回目の接続後、ホストが何も送らず沈黙する
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(1))).await;
        let _ = recv_event(&mut ev_rx).await; // Connecting
        let _ = recv_event(&mut ev_rx).await; // Welcome

        // idle_timeout 経過で切断 → 再接続が起きる
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: true }
        );

        let mut ws2 = accept_ws(&listener).await;
        let hello2 = recv_envelope(&mut ws2).await;
        assert_eq!(hello2.kind, "conn.hello");

        let welcome2 = make_welcome(1);
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &welcome2)).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome {
                welcome: welcome2,
                reconnect: true,
            }
        );

        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 8. Send は welcome 前には送られず、後には送られる
#[tokio::test]
async fn send_is_dropped_before_welcome_and_sent_after() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);

        // 未接続時の Send は捨てられる
        cmd_tx
            .send(ConnCommand::Send {
                id: "c-900001".to_string(),
                kind: "repo.list".to_string(),
                data: serde_json::json!({ "stage": "before_connect" }),
            })
            .unwrap();

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        let mut ws = accept_ws(&listener).await;
        let hello = recv_envelope(&mut ws).await;
        assert_eq!(hello.kind, "conn.hello");
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );

        // welcome 受信前の Send も捨てられる
        cmd_tx
            .send(ConnCommand::Send {
                id: "c-900001".to_string(),
                kind: "repo.list".to_string(),
                data: serde_json::json!({ "stage": "before_welcome" }),
            })
            .unwrap();

        // 少し待ってから welcome を送る（welcome 前の Send がタスク側で処理される余地を作る）
        tokio::time::sleep(Duration::from_millis(40)).await;
        let welcome = make_welcome(1);
        send_envelope(&mut ws, &make_welcome_env(&hello.id, &welcome)).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome {
                welcome,
                reconnect: false,
            }
        );

        // welcome 後の Send は届く
        cmd_tx
            .send(ConnCommand::Send {
                id: "c-900001".to_string(),
                kind: "repo.list".to_string(),
                data: serde_json::json!({ "stage": "after_welcome" }),
            })
            .unwrap();

        let sent = recv_envelope(&mut ws).await;
        assert_eq!(sent.v, PROTOCOL_VERSION);
        assert!(sent.id.starts_with("c-"));
        assert_eq!(sent.kind, "repo.list");
        assert_eq!(sent.data, serde_json::json!({ "stage": "after_welcome" }));

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 9. welcome タイムアウトで切断して再接続する
#[tokio::test]
async fn welcome_timeout_disconnects_and_reconnects() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.welcome_timeout = Duration::from_millis(120);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        // 1 回目は hello を受け取ったまま welcome を返さない
        let mut ws1 = accept_ws(&listener).await;
        let _hello1 = recv_envelope(&mut ws1).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );

        // welcome_timeout で切断して再接続
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: true }
        );

        let mut ws2 = accept_ws(&listener).await;
        let hello2 = recv_envelope(&mut ws2).await;
        let welcome = make_welcome(7);
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &welcome)).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome {
                welcome,
                reconnect: false,
            }
        );

        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 10. Connect で接続先を変えたら古い接続を閉じて新しい接続先へ初回扱いでつなぐ
#[tokio::test]
async fn connect_switches_host_and_resets_session() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = listener1.local_addr().unwrap().to_string();
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        // ホスト 1 へ接続
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr1,
                token: "tok-1".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws1 = accept_ws(&listener1).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(50))).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Welcome {
                welcome: make_welcome(50),
                reconnect: false,
            }
        );
        assert!(state.has_connected_once);
        assert_eq!(state.last_seq, 50);

        // ホスト 2 へ切替
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr2,
                token: "tok-2".to_string(),
                generation: GEN,
            })
            .unwrap();

        // ホスト 1 は閉じられる
        let closed_on_1 = tokio::time::timeout(Duration::from_secs(1), ws1.next()).await;
        assert!(
            matches!(
                closed_on_1,
                Ok(None | Some(Ok(Message::Close(_))) | Some(Err(_)))
            ),
            "ホスト 1 の接続が閉じられなかった: {closed_on_1:?}"
        );

        // 切替時は TargetChanged のあとに Connecting(reconnect: false) が出て、
        // ConnState は切断バナーではなく初回 Connecting になる
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::TargetChanged
        );
        assert_eq!(state, ConnState::default());
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(state.phase, ConnPhase::Connecting);
        assert!(!state.has_connected_once);
        assert!(state.shows_connect_screen());

        // ホスト 2 に初回接続としてつながる（reconnect: false）
        let mut ws2 = accept_ws(&listener2).await;
        let hello2_env = recv_envelope(&mut ws2).await;
        let hello2: ConnHello = serde_json::from_value(hello2_env.data).unwrap();
        assert_eq!(hello2.token, "tok-2");

        let welcome2 = make_welcome(1);
        send_envelope(&mut ws2, &make_welcome_env(&hello2_env.id, &welcome2)).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Welcome {
                welcome: welcome2,
                reconnect: false,
            }
        );
        assert_eq!(state.phase, ConnPhase::Connected);
        assert_eq!(state.last_seq, 1);

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 11. 指摘 1: conn.resync が INTERNAL で失敗したらカーソルを据え置き、Closed → 再接続で同じ起点から再送する
#[tokio::test]
async fn resync_internal_error_keeps_cursor_and_retries_from_same_seq() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();

        // 初回接続（currentSeq = 10）
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(10))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome
        assert_eq!(state.last_seq, 10);

        // 切断 → 再接続（welcome の currentSeq = 20）
        drop(ws1);
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );

        let mut ws2 = accept_ws(&listener).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting { reconnect: true }
        let hello2 = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &make_welcome(20))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome { reconnect: true }
        assert!(state.reloading);

        let resync1 = recv_envelope(&mut ws2).await;
        assert_eq!(resync1.kind, "conn.resync");
        let resync1_body: ConnResync = serde_json::from_value(resync1.data).unwrap();
        assert_eq!(resync1_body.last_seq, 10);

        // resync が INTERNAL で失敗 → カーソルは 10 のまま据え置き、Closed → 再接続
        send_envelope(
            &mut ws2,
            &make_resync_response(&resync1.id, Some(ErrorCode::Internal)),
        )
        .await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );
        assert_eq!(state.phase, ConnPhase::Disconnected);
        assert!(!state.reloading);
        assert_eq!(state.last_seq, 10);

        // 次の再接続でも同じ起点 lastSeq = 10 で conn.resync が送られる
        let mut ws3 = accept_ws(&listener).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: true }
        );
        let hello3 = recv_envelope(&mut ws3).await;
        send_envelope(&mut ws3, &make_welcome_env(&hello3.id, &make_welcome(20))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome { reconnect: true }

        let resync2 = recv_envelope(&mut ws3).await;
        assert_eq!(resync2.kind, "conn.resync");
        let resync2_body: ConnResync = serde_json::from_value(resync2.data).unwrap();
        assert_eq!(
            resync2_body.last_seq, 10,
            "失敗後にカーソルが進んでしまった"
        );

        send_envelope(&mut ws3, &make_resync_response(&resync2.id, None)).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::ResyncDone { last_seq: 20 }
        );
        assert_eq!(state.phase, ConnPhase::Connected);
        assert!(!state.reloading);
        assert_eq!(state.last_seq, 20);

        drop(ws2);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 12a. 指摘 2: welcome 前の INTERNAL deny は Closed 扱いでバックオフ再接続する
#[tokio::test]
async fn internal_deny_before_welcome_reconnects() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();

        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(
            &mut ws1,
            &make_deny_env(Some(&hello1.id), ErrorCode::Internal),
        )
        .await;
        let _ = ws1.close(None).await;

        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );
        assert_eq!(state.phase, ConnPhase::Connecting);

        // バックオフ後に再接続し、welcome で Connected になる
        let mut ws2 = accept_ws(&listener).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: true }
        );
        let hello2 = recv_envelope(&mut ws2).await;
        let welcome2 = make_welcome(5);
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &welcome2)).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Welcome {
                welcome: welcome2,
                reconnect: false,
            }
        );
        assert_eq!(state.phase, ConnPhase::Connected);
        assert_eq!(state.last_seq, 5);

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 12b. 指摘 2: welcome 後の INTERNAL deny も Closed 扱いで再接続＋resync する
#[tokio::test]
async fn internal_deny_after_welcome_reconnects_and_resyncs() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();

        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(10))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome

        // welcome 後に一時的な INTERNAL deny が届いても自動再接続する
        send_envelope(&mut ws1, &make_deny_env(None, ErrorCode::Internal)).await;
        let _ = ws1.close(None).await;

        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );
        assert_eq!(state.phase, ConnPhase::Disconnected);

        let mut ws2 = accept_ws(&listener).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: true }
        );
        let hello2 = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &make_welcome(12))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome { reconnect: true }

        let resync_env = recv_envelope(&mut ws2).await;
        assert_eq!(resync_env.kind, "conn.resync");
        let resync: ConnResync = serde_json::from_value(resync_env.data).unwrap();
        assert_eq!(resync.last_seq, 10);

        send_envelope(&mut ws2, &make_resync_response(&resync_env.id, None)).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::ResyncDone { last_seq: 12 }
        );
        assert_eq!(state.phase, ConnPhase::Connected);
        assert_eq!(state.last_seq, 12);

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 12c. 指摘 2: INVALID_PARAM の deny は再接続しない
#[tokio::test]
async fn invalid_param_deny_does_not_reconnect() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();

        let mut ws = accept_ws(&listener).await;
        let hello = recv_envelope(&mut ws).await;
        send_envelope(
            &mut ws,
            &make_deny_env(Some(&hello.id), ErrorCode::InvalidParam),
        )
        .await;
        let _ = ws.close(None).await;

        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Denied(ErrorCode::InvalidParam)
        );

        let next_conn = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(
            next_conn.is_err(),
            "INVALID_PARAM 後に再接続が発生してしまった"
        );

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 13. 指摘 4: Disconnect で接続中・接続試行中・backoff 中のどこからでも Stopped が出る
#[tokio::test]
async fn disconnect_emits_stopped_from_connected_connecting_and_backoff() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.backoff_initial = Duration::from_millis(400);
        options.backoff_max = Duration::from_millis(400);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        // Idle 中の Disconnect ではイベントを出さない
        cmd_tx.send(ConnCommand::Disconnect).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(60), ev_rx.recv())
                .await
                .is_err(),
            "Idle 中の Disconnect で余計なイベントが出た"
        );

        // (a) 接続中からの Disconnect → Stopped（has_connected_once と last_seq は維持）
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr.clone(),
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(10))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome
        assert!(state.can_send());

        cmd_tx.send(ConnCommand::Disconnect).unwrap();
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Stopped
        );
        assert_eq!(state.phase, ConnPhase::Unregistered);
        assert!(!state.reloading);
        assert_eq!(state.last_error, None);
        assert!(state.has_connected_once);
        assert_eq!(state.last_seq, 10);
        assert!(!state.can_send());

        // (b) 接続試行中（welcome 待機中）からの Disconnect → Stopped
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr.clone(),
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws2 = accept_ws(&listener).await;
        let _hello2 = recv_envelope(&mut ws2).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: false }
        );
        cmd_tx.send(ConnCommand::Disconnect).unwrap();
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Stopped
        );
        assert_eq!(state.phase, ConnPhase::Unregistered);
        drop(ws2);

        // (c) backoff 待機中からの Disconnect → Stopped（再接続しない）
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let ws3 = accept_ws(&listener).await;
        drop(ws3); // すぐ切断して backoff に入らせる
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );

        let started = Instant::now();
        cmd_tx.send(ConnCommand::Disconnect).unwrap();
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Stopped
        );
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "backoff 中の Disconnect が即時に処理されなかった"
        );
        assert_eq!(state.phase, ConnPhase::Unregistered);

        // backoff (400ms) を過ぎても自動再接続しない
        let unexpected = tokio::time::timeout(Duration::from_millis(500), listener.accept()).await;
        assert!(
            unexpected.is_err(),
            "Disconnect 後に再接続が発生してしまった"
        );

        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 14a. 指摘 5: Ping が来続けても resync 応答が来なければ resync_timeout で切断し、カーソル維持で再接続する
#[tokio::test]
async fn resync_timeout_despite_pings_keeps_cursor_and_reconnects() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.idle_timeout = Duration::from_millis(300);
        options.resync_timeout = Duration::from_millis(180);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        // 初回接続（seq=10）→ 切断
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(10))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome
        drop(ws1);
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );

        // 再接続（welcome seq=25）→ conn.resync を受け取るが応答を返さず Ping だけ送り続ける
        let mut ws2 = accept_ws(&listener).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let hello2 = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &make_welcome(25))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome
        assert!(state.reloading);

        let resync1 = recv_envelope(&mut ws2).await;
        assert_eq!(resync1.kind, "conn.resync");

        let ping_task = tokio::spawn(async move {
            for i in 0..10u8 {
                tokio::time::sleep(Duration::from_millis(40)).await;
                if ws2.send(Message::Ping(vec![i].into())).await.is_err() {
                    break;
                }
            }
            ws2
        });

        // Ping が来続けても resync_timeout で Closed になる
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );
        assert_eq!(state.phase, ConnPhase::Disconnected);
        assert!(!state.reloading);
        assert_eq!(state.last_seq, 10);

        // 再接続時の resync は同じ起点 10 で送られる
        let mut ws3 = accept_ws(&listener).await;
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Connecting { reconnect: true }
        );
        let hello3 = recv_envelope(&mut ws3).await;
        send_envelope(&mut ws3, &make_welcome_env(&hello3.id, &make_welcome(25))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome

        let resync2 = recv_envelope(&mut ws3).await;
        assert_eq!(resync2.kind, "conn.resync");
        let resync2_body: ConnResync = serde_json::from_value(resync2.data).unwrap();
        assert_eq!(resync2_body.last_seq, 10);

        let _ = ping_task.await;
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 14b. 指摘 5: 違う ref の conn.resync 応答では完了せず、resync_timeout で再接続する
#[tokio::test]
async fn resync_mismatched_ref_does_not_complete_and_times_out() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.idle_timeout = Duration::from_secs(5);
        options.resync_timeout = Duration::from_millis(160);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);
        let mut state = ConnState::default();

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(10))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome
        drop(ws1);
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );

        let mut ws2 = accept_ws(&listener).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let hello2 = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &make_welcome(25))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome

        let _resync1 = recv_envelope(&mut ws2).await;
        // 異なる ref の conn.resync 応答を送る
        let wrong_ref = make_resync_response("c-999999", None);
        send_envelope(&mut ws2, &wrong_ref).await;

        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Message(wrong_ref)
        );
        // reloading のままであり、resync_timeout で Closed になる
        assert!(state.reloading);
        assert_eq!(
            recv_and_apply(&mut ev_rx, &mut state).await,
            ConnEvent::Closed
        );
        assert!(!state.reloading);
        assert_eq!(state.last_seq, 10);

        let mut ws3 = accept_ws(&listener).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Connecting
        let hello3 = recv_envelope(&mut ws3).await;
        send_envelope(&mut ws3, &make_welcome_env(&hello3.id, &make_welcome(25))).await;
        let _ = recv_and_apply(&mut ev_rx, &mut state).await; // Welcome

        let resync2 = recv_envelope(&mut ws3).await;
        let resync2_body: ConnResync = serde_json::from_value(resync2.data).unwrap();
        assert_eq!(resync2_body.last_seq, 10);

        drop(ws2);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 15a. 指摘 6: ホストが読み取りを止めて送信が詰まると idle_timeout ではなく write_timeout で切れる
#[tokio::test]
async fn write_timeout_cuts_stalled_send_before_idle_timeout() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = bind_small_recv_buf_listener();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.idle_timeout = Duration::from_secs(10);
        options.write_timeout = Duration::from_millis(160);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(1))).await;
        let _ = recv_event(&mut ev_rx).await; // Connecting
        let _ = recv_event(&mut ev_rx).await; // Welcome

        // ホストは ws1 からの読み取りを止めたまま、大きな送信を連打して送信バッファを埋める
        let started = Instant::now();
        let big_payload = "x".repeat(64 * 1024);
        for _ in 0..128 {
            cmd_tx
                .send(ConnCommand::Send {
                    id: "c-900001".to_string(),
                    kind: "chat.send".to_string(),
                    data: serde_json::json!({ "body": big_payload }),
                })
                .unwrap();
        }

        // write_timeout（160ms）で Closed になる（idle_timeout 10s まで待たない）
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "write_timeout で切れずに遅延した: {:?}",
            started.elapsed()
        );

        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 15b. 指摘 6: 書き込み詰まり中でも Disconnect で即座に中断して Stopped を出す
#[tokio::test]
async fn stalled_write_is_interrupted_by_disconnect() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = bind_small_recv_buf_listener();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.idle_timeout = Duration::from_secs(10);
        options.write_timeout = Duration::from_secs(10);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(1))).await;
        let _ = recv_event(&mut ev_rx).await; // Connecting
        let _ = recv_event(&mut ev_rx).await; // Welcome

        // 送信バッファを埋めて書き込みでブロックさせる
        let big_payload = "y".repeat(64 * 1024);
        for _ in 0..128 {
            cmd_tx
                .send(ConnCommand::Send {
                    id: "c-900001".to_string(),
                    kind: "chat.send".to_string(),
                    data: serde_json::json!({ "body": big_payload }),
                })
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(80)).await;

        let started = Instant::now();
        cmd_tx.send(ConnCommand::Disconnect).unwrap();
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Stopped);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "書き込み詰まり中の Disconnect が write_timeout に引きずられた: {:?}",
            started.elapsed()
        );

        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 15c. 指摘 6: welcome 前の Pong flush は welcome_timeout の残り時間で切られ、期限を大きく超えない
#[tokio::test]
async fn pre_welcome_pong_flush_respects_remaining_welcome_timeout() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = bind_small_recv_buf_listener();
        let addr = listener.local_addr().unwrap().to_string();

        let mut options = short_options();
        options.welcome_timeout = Duration::from_millis(220);
        options.write_timeout = Duration::from_secs(5);
        options.idle_timeout = Duration::from_secs(5);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                generation: GEN,
                token: "tok".to_string(),
            })
            .unwrap();

        let mut ws1 = accept_ws(&listener).await;
        let _hello1 = recv_envelope(&mut ws1).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );

        // welcome_timeout の半分を過ぎてから Ping を送り、welcome は返さず読み取りも止める
        let started = Instant::now();
        tokio::time::sleep(Duration::from_millis(110)).await;
        ws1.send(Message::Ping(vec![1, 2, 3].into())).await.unwrap();

        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);
        assert!(
            started.elapsed() < Duration::from_millis(600),
            "welcome 前の期限が welcome_timeout を大きく超過した: {:?}",
            started.elapsed()
        );

        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// Shutdown を送ると（cmd_tx が生きていても）タスクが数秒以内に終わり、イベントの受信側が閉じる。
async fn assert_shutdown_ends_task(
    cmd_tx: &mpsc::UnboundedSender<ConnCommand>,
    handle: tokio::task::JoinHandle<()>,
    ev_rx: &mut mpsc::UnboundedReceiver<ConnEnvelope>,
) {
    cmd_tx.send(ConnCommand::Shutdown).unwrap();
    tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("Shutdown 後にタスクが終わらなかった")
        .unwrap();
    // 残っているイベントを読み切ると None（ev_tx が drop 済み）になる
    loop {
        match tokio::time::timeout(Duration::from_secs(1), ev_rx.recv()).await {
            Ok(None) => break,
            Ok(Some(_)) => continue,
            Err(_) => panic!("Shutdown 後もイベントチャネルが閉じない"),
        }
    }
}

/// 16a. 指摘 1: 未接続（Idle）で Shutdown
#[tokio::test]
async fn shutdown_from_idle_ends_task() {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
    assert_shutdown_ends_task(&cmd_tx, handle, &mut ev_rx).await;
}

/// 16b. 指摘 1: 接続済みで Shutdown（ホストへ close が届く）
#[tokio::test]
async fn shutdown_from_connected_closes_ws_and_ends_task() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws = accept_ws(&listener).await;
        let hello = recv_envelope(&mut ws).await;
        send_envelope(&mut ws, &make_welcome_env(&hello.id, &make_welcome(1))).await;
        let _ = recv_event(&mut ev_rx).await;
        let _ = recv_event(&mut ev_rx).await;

        assert_shutdown_ends_task(&cmd_tx, handle, &mut ev_rx).await;
        let closed = tokio::time::timeout(Duration::from_secs(1), ws.next()).await;
        assert!(
            matches!(closed, Ok(Some(Ok(Message::Close(_))))),
            "Shutdown でホストへ close が届かなかった: {closed:?}"
        );
    })
    .await
    .unwrap();
}

/// 16c. 指摘 1: backoff 中に Shutdown
#[tokio::test]
async fn shutdown_during_backoff_ends_task() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let mut options = short_options();
        options.backoff_initial = Duration::from_secs(30);
        options.backoff_max = Duration::from_secs(30);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        drop(accept_ws(&listener).await);
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);
        assert_shutdown_ends_task(&cmd_tx, handle, &mut ev_rx).await;
    })
    .await
    .unwrap();
}

/// 16d. 指摘 1: 書き込みが詰まっている最中に Shutdown
#[tokio::test]
async fn shutdown_during_stalled_write_ends_task() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = bind_small_recv_buf_listener();
        let addr = listener.local_addr().unwrap().to_string();
        let mut options = short_options();
        options.idle_timeout = Duration::from_secs(10);
        options.write_timeout = Duration::from_secs(10);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws = accept_ws(&listener).await;
        let hello = recv_envelope(&mut ws).await;
        send_envelope(&mut ws, &make_welcome_env(&hello.id, &make_welcome(1))).await;
        let _ = recv_event(&mut ev_rx).await;
        let _ = recv_event(&mut ev_rx).await;
        let big = "z".repeat(64 * 1024);
        for _ in 0..128 {
            cmd_tx
                .send(ConnCommand::Send {
                    id: "c-900001".to_string(),
                    kind: "chat.send".to_string(),
                    data: serde_json::json!({ "body": big }),
                })
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_shutdown_ends_task(&cmd_tx, handle, &mut ev_rx).await;
        drop(ws);
    })
    .await
    .unwrap();
}

/// 17a. 指摘 5: welcome の ref が hello の id と違えば採用せず、閉じて再接続する
#[tokio::test]
async fn welcome_with_wrong_ref_is_rejected_and_reconnects() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws1 = accept_ws(&listener).await;
        let _hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env("c-999999", &make_welcome(5))).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);

        // 再接続して正しい welcome なら採用（まだ一度も成功していないので reconnect:false）
        let mut ws2 = accept_ws(&listener).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: true }
        );
        let hello2 = recv_envelope(&mut ws2).await;
        let welcome = make_welcome(6);
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &welcome)).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome {
                welcome,
                reconnect: false
            }
        );
        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 17b. 指摘 5: welcome の v がクライアントと違えば Denied(ProtocolVersionMismatch) で止まる
#[tokio::test]
async fn welcome_with_wrong_version_is_denied_without_reconnect() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws = accept_ws(&listener).await;
        let hello = recv_envelope(&mut ws).await;
        let mut env = make_welcome_env(&hello.id, &make_welcome(5));
        env.v = PROTOCOL_VERSION + 1;
        send_envelope(&mut ws, &env).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Denied(ErrorCode::ProtocolVersionMismatch)
        );
        let next = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await;
        assert!(next.is_err(), "v 違いの後に再接続してしまった");
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 17c. 指摘 5: welcome 前に届いた seq 付きメッセージはカーソルに反映しない
#[tokio::test]
async fn seq_before_welcome_does_not_move_cursor() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        let stray = Envelope {
            v: PROTOCOL_VERSION,
            id: "h-000099".to_string(),
            kind: "repo.changed".to_string(),
            r#ref: None,
            seq: Some(99),
            data: serde_json::json!({}),
            error: None,
        };
        send_envelope(&mut ws1, &stray).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(5))).await;
        let _ = recv_event(&mut ev_rx).await; // Connecting
        assert!(matches!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome { .. }
        ));

        drop(ws1);
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);
        let mut ws2 = accept_ws(&listener).await;
        let _ = recv_event(&mut ev_rx).await; // Connecting
        let hello2 = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &make_welcome(8))).await;
        let _ = recv_event(&mut ev_rx).await; // Welcome
        let resync_env = recv_envelope(&mut ws2).await;
        let resync: ConnResync = serde_json::from_value(resync_env.data).unwrap();
        assert_eq!(resync.last_seq, 5, "welcome 前の seq がカーソルに入った");
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 18. 指摘 3: 世代は直近の Connect の値で、再接続・ReconnectHere でも変わらず、新しい Connect で切り替わる
#[tokio::test]
async fn events_carry_latest_connect_generation() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr.clone(),
                token: "tok".to_string(),
                generation: 3,
            })
            .unwrap();
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(1))).await;
        assert_eq!(
            recv_event_gen(&mut ev_rx, 3).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert!(matches!(
            recv_event_gen(&mut ev_rx, 3).await,
            ConnEvent::Welcome { .. }
        ));

        // 自動再接続は同じ世代
        drop(ws1);
        assert_eq!(recv_event_gen(&mut ev_rx, 3).await, ConnEvent::Closed);
        let mut ws2 = accept_ws(&listener).await;
        assert_eq!(
            recv_event_gen(&mut ev_rx, 3).await,
            ConnEvent::Connecting { reconnect: true }
        );
        let hello2 = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &make_welcome(1))).await;
        assert!(matches!(
            recv_event_gen(&mut ev_rx, 3).await,
            ConnEvent::Welcome { .. }
        ));

        // 新しい Connect で世代が切り替わる
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: 4,
            })
            .unwrap();
        assert_eq!(
            recv_event_gen(&mut ev_rx, 4).await,
            ConnEvent::Connecting { reconnect: false }
        );
        drop(ws2);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 19. 指摘: error 付きの conn.welcome は採用せず、閉じて再接続する
#[tokio::test]
async fn welcome_with_error_is_rejected_and_reconnects() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        let mut bad = make_welcome_env(&hello1.id, &make_welcome(5));
        bad.error = Some(ErrorBody {
            code: ErrorCode::Internal,
            message: "oops".to_string(),
            details: None,
        });
        send_envelope(&mut ws1, &bad).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        // Welcome は出ず、Closed になる
        assert_eq!(recv_event(&mut ev_rx).await, ConnEvent::Closed);

        let mut ws2 = accept_ws(&listener).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: true }
        );
        let hello2 = recv_envelope(&mut ws2).await;
        let welcome = make_welcome(6);
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &welcome)).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Welcome {
                welcome,
                reconnect: false
            }
        );
        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 20. handshake 中（接続先が accept しない）・welcome 待ち中の Shutdown でも終わる
#[tokio::test]
async fn shutdown_during_handshake_and_welcome_wait_ends_task() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        // (a) TCP は繋がるが WebSocket ハンドシェイクに応答しない
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let mut options = short_options();
        options.welcome_timeout = Duration::from_secs(30);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options.clone(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr.clone(),
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let (_silent, _) = listener.accept().await.unwrap();
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_shutdown_ends_task(&cmd_tx, handle, &mut ev_rx).await;

        // (b) hello を受けたまま welcome を返さない
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(options, IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws = accept_ws(&listener).await;
        let _hello = recv_envelope(&mut ws).await;
        assert_eq!(
            recv_event(&mut ev_rx).await,
            ConnEvent::Connecting { reconnect: false }
        );
        assert_shutdown_ends_task(&cmd_tx, handle, &mut ev_rx).await;
        drop(ws);
    })
    .await
    .unwrap();
}

/// 21. ReconnectHere の後も世代は変わらない
#[tokio::test]
async fn reconnect_here_keeps_generation() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), IdGen::new(), cmd_rx, ev_tx);
        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: 5,
            })
            .unwrap();
        let mut ws1 = accept_ws(&listener).await;
        let hello1 = recv_envelope(&mut ws1).await;
        send_envelope(&mut ws1, &make_welcome_env(&hello1.id, &make_welcome(1))).await;
        let _ = recv_event_gen(&mut ev_rx, 5).await;
        let _ = recv_event_gen(&mut ev_rx, 5).await;
        send_envelope(&mut ws1, &make_deny_env(None, ErrorCode::Superseded)).await;
        assert_eq!(
            recv_event_gen(&mut ev_rx, 5).await,
            ConnEvent::Denied(ErrorCode::Superseded)
        );

        cmd_tx.send(ConnCommand::ReconnectHere).unwrap();
        let mut ws2 = accept_ws(&listener).await;
        assert_eq!(
            recv_event_gen(&mut ev_rx, 5).await,
            ConnEvent::Connecting { reconnect: false }
        );
        let hello2 = recv_envelope(&mut ws2).await;
        send_envelope(&mut ws2, &make_welcome_env(&hello2.id, &make_welcome(2))).await;
        assert!(matches!(
            recv_event_gen(&mut ev_rx, 5).await,
            ConnEvent::Welcome { .. }
        ));
        drop(ws1);
        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}

/// 利用者側が振った id がそのままホストに届き、応答の ref がイベントで返る
#[tokio::test]
async fn send_uses_given_id() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let ids = IdGen::new();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = spawn(short_options(), ids.clone(), cmd_rx, ev_tx);

        cmd_tx
            .send(ConnCommand::Connect {
                address: addr,
                token: "tok".to_string(),
                generation: GEN,
            })
            .unwrap();
        let mut ws = accept_ws(&listener).await;
        let hello = recv_envelope(&mut ws).await;
        send_envelope(&mut ws, &make_welcome_env(&hello.id, &make_welcome(1))).await;
        let _ = recv_event(&mut ev_rx).await; // Connecting
        let _ = recv_event(&mut ev_rx).await; // Welcome

        let my_id = ids.next();
        cmd_tx
            .send(ConnCommand::Send {
                id: my_id.clone(),
                kind: "repo.list".to_string(),
                data: serde_json::json!({}),
            })
            .unwrap();
        let sent = recv_envelope(&mut ws).await;
        assert_eq!(sent.id, my_id);
        assert_ne!(sent.id, hello.id, "hello と同じ採番器から別の id になる");

        let mut reply = make_resync_response(&my_id, None);
        reply.kind = "repo.list".to_string();
        send_envelope(&mut ws, &reply).await;
        match recv_event(&mut ev_rx).await {
            ConnEvent::Message(env) => assert_eq!(env.r#ref.as_deref(), Some(my_id.as_str())),
            other => panic!("Message のはず: {other:?}"),
        }

        drop(cmd_tx);
        handle.await.unwrap();
    })
    .await
    .unwrap();
}
