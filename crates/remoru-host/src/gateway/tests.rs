use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, HeaderValue};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::{SinkExt, StreamExt};
use remoru_protocol::conn::{
    ActiveRun, ClientOs, ConnHello, ConnResync, ConnWelcome, HostStatus, RunKind,
};
use remoru_protocol::{Envelope, ErrorCode, HarnessKind, PROTOCOL_VERSION};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as ClientMessage};

use crate::store::handle::StoreHandle;

use super::config::{DEFAULT_PORT, GatewayConfig, WS_PATH, parse_port_env, resolve_data_dir};
use super::error::GatewayError;
use super::origin::{OriginCheck, check_origin};
use super::token::{
    PairingToken, TokenFileSource, load_or_create_token, load_token, replace_token, revoke_token,
    token_path,
};
#[cfg(unix)]
use super::token::{
    current_uid, load_or_create_token_for_uid, load_token_for_uid, open_and_verify_dir_for_uid,
    verify_and_read_token_file_for_uid, verify_and_read_token_file_in_dir,
};
use super::web::TestAssets;
use super::*;

struct TestHostInfo {
    capabilities: Mutex<Vec<HarnessKind>>,
    active_runs: Mutex<Vec<ActiveRun>>,
}

impl TestHostInfo {
    fn new(capabilities: Vec<HarnessKind>, active_runs: Vec<ActiveRun>) -> Self {
        Self {
            capabilities: Mutex::new(capabilities),
            active_runs: Mutex::new(active_runs),
        }
    }

    fn set_active_runs(&self, runs: Vec<ActiveRun>) {
        *self.active_runs.lock().unwrap() = runs;
    }
}

#[async_trait]
impl HostInfoProvider for TestHostInfo {
    async fn capabilities(&self) -> Vec<HarnessKind> {
        self.capabilities.lock().unwrap().clone()
    }

    async fn active_runs(&self) -> Vec<ActiveRun> {
        self.active_runs.lock().unwrap().clone()
    }
}

struct TestServer {
    addr: SocketAddr,
    token: PairingToken,
    state: GatewayState,
    inbound_rx: mpsc::Receiver<Envelope>,
    store: StoreHandle,
    _dir: TempDir,
    handle: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(config: GatewayConfig, info: Arc<dyn HostInfoProvider>) -> Self {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("remoru.redb");
        let store = StoreHandle::open(&db_path).await.unwrap();
        let token = load_or_create_token(dir.path()).unwrap();
        let (state, inbound_rx) = GatewayState::new(store.clone(), token.clone(), config, info);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = router(state.clone(), Arc::new(TestAssets));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        Self {
            addr,
            token,
            state,
            inbound_rx,
            store,
            _dir: dir,
            handle,
        }
    }

    fn ws_url(&self) -> String {
        format!("ws://{}{}", self.addr, WS_PATH)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

type WsClient =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_ws(url: &str, origin: Option<&str>) -> std::result::Result<WsClient, WsError> {
    let mut req = url.into_client_request().unwrap();
    if let Some(origin) = origin {
        req.headers_mut()
            .insert("Origin", HeaderValue::from_str(origin).unwrap());
    }
    let (stream, _resp) = tokio_tungstenite::connect_async(req).await?;
    Ok(stream)
}

fn hello_envelope(id: &str, version: u32, token: &str) -> Envelope {
    let data = serde_json::to_value(ConnHello {
        token: token.to_string(),
        client_version: "0.1.0".to_string(),
        client_os: ClientOs::Linux,
        user_agent: None,
    })
    .unwrap();
    Envelope {
        v: version,
        id: id.to_string(),
        kind: "conn.hello".to_string(),
        r#ref: None,
        seq: None,
        data,
        error: None,
    }
}

async fn send_client_envelope(ws: &mut WsClient, env: &Envelope) {
    let json = serde_json::to_string(env).unwrap();
    ws.send(ClientMessage::Text(json.into())).await.unwrap();
}

async fn recv_client_envelope(ws: &mut WsClient) -> Envelope {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match ws.next().await {
                Some(Ok(ClientMessage::Text(text))) => {
                    return serde_json::from_str::<Envelope>(text.as_str()).unwrap();
                }
                Some(Ok(ClientMessage::Ping(_) | ClientMessage::Pong(_))) => continue,
                other => panic!("テキストエンベロープを期待したが別イベントを受信: {other:?}"),
            }
        }
    })
    .await
    .expect("エンベロープ受信がタイムアウトしました")
}

async fn assert_ws_closed(ws: &mut WsClient) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match ws.next().await {
                None | Some(Ok(ClientMessage::Close(_))) | Some(Err(_)) => return,
                Some(Ok(ClientMessage::Ping(_) | ClientMessage::Pong(_))) => continue,
                Some(Ok(other)) => panic!("切断を期待したがフレームを受信: {other:?}"),
            }
        }
    })
    .await
    .expect("切断待ちがタイムアウトしました");
}

// -------------------------------------------------------------------------
// トークン・設定・Origin の単体テスト
// -------------------------------------------------------------------------

#[test]
fn token_file_created_with_0600_and_reused_on_second_call() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("remoru-data");

    let first = load_or_create_token(&data_dir).unwrap();
    let path = token_path(&data_dir);
    assert!(path.exists());

    // 32 バイト乱数の BASE64URL（パディングなし = 43 文字）
    assert_eq!(first.as_str().len(), 43);
    let decoded = URL_SAFE_NO_PAD.decode(first.as_str()).unwrap();
    assert_eq!(decoded.len(), 32);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "token ファイルの権限は 0600 のはず");
        let dir_mode = std::fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "データディレクトリの権限は 0700 のはず");
    }

    // 2 回目は同じ値を読む
    let second = load_or_create_token(&data_dir).unwrap();
    assert!(first.verify(second.as_str()));
    assert_eq!(first.as_str(), second.as_str());

    // load_token でも同じ値を読む
    let loaded = load_token(&data_dir).unwrap();
    assert_eq!(first.as_str(), loaded.as_str());
}

#[test]
fn token_verify_and_redacted_debug() {
    let token = PairingToken::generate().unwrap();
    assert!(token.verify(token.as_str()));
    assert!(!token.verify("wrong-token"));
    assert!(!token.verify(""));

    let mut altered = token.as_str().to_string();
    let last = altered.pop().unwrap();
    altered.push(if last == 'a' { 'b' } else { 'a' });
    assert!(!token.verify(&altered));

    let debug_str = format!("{token:?}");
    assert!(!debug_str.contains(token.as_str()));
    assert!(debug_str.contains("redacted"));
}

#[test]
fn replace_token_swaps_value_atomically() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("remoru-data");

    let first = load_or_create_token(&data_dir).unwrap();
    let second = PairingToken::generate().unwrap();
    replace_token(&data_dir, &second).unwrap();

    let loaded = load_token(&data_dir).unwrap();
    assert!(loaded.verify(second.as_str()));
    assert!(!loaded.verify(first.as_str()));

    // 置き換え後も権限は 0600 のまま
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(token_path(&data_dir))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn revoke_token_empties_file_and_recovers_with_reissue() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("remoru-data");
    let initial = load_or_create_token(&data_dir).unwrap();

    revoke_token(&data_dir).unwrap();

    // ファイルは空（0 バイト）
    assert_eq!(std::fs::read(token_path(&data_dir)).unwrap().len(), 0);
    // 読み込みは InvalidTokenFile エラー（serve の起動も同じ理由で止まる）
    assert!(matches!(
        load_token(&data_dir),
        Err(GatewayError::InvalidTokenFile { .. })
    ));
    // load_or_create は失効済みを勝手に再生しない
    assert!(matches!(
        load_or_create_token(&data_dir),
        Err(GatewayError::InvalidTokenFile { .. })
    ));

    // --reissue で復帰し、旧トークンはもう通らない
    let reissued = PairingToken::generate().unwrap();
    replace_token(&data_dir, &reissued).unwrap();
    let loaded = load_token(&data_dir).unwrap();
    assert!(loaded.verify(reissued.as_str()));
    assert!(!loaded.verify(initial.as_str()));
}

#[test]
fn token_file_source_rereads_file_on_each_verify() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("remoru-data");
    let first = load_or_create_token(&data_dir).unwrap();

    let source = TokenFileSource::new(&data_dir);
    assert!(source.verify(first.as_str()));
    assert!(!source.verify("wrong-token"));

    // 再発行すると、同じ source が次の照合から新しい値を使う
    let second = PairingToken::generate().unwrap();
    replace_token(&data_dir, &second).unwrap();
    assert!(!source.verify(first.as_str()));
    assert!(source.verify(second.as_str()));

    // 失効すると正しい候補でも全拒否、再発行で復帰する
    revoke_token(&data_dir).unwrap();
    assert!(!source.verify(second.as_str()));
    let third = PairingToken::generate().unwrap();
    replace_token(&data_dir, &third).unwrap();
    assert!(source.verify(third.as_str()));
}

#[test]
fn config_env_helpers() {
    assert_eq!(parse_port_env(None).unwrap(), DEFAULT_PORT);
    assert_eq!(parse_port_env(Some("")).unwrap(), DEFAULT_PORT);
    assert_eq!(parse_port_env(Some("5555")).unwrap(), 5555);
    assert!(parse_port_env(Some("not-a-port")).is_err());

    let custom = resolve_data_dir(
        Some(PathBuf::from("/var/lib/remoru")),
        Some(PathBuf::from("/home/alice")),
    )
    .unwrap();
    assert_eq!(custom, PathBuf::from("/var/lib/remoru"));

    let default = resolve_data_dir(None, Some(PathBuf::from("/home/alice"))).unwrap();
    assert_eq!(default, PathBuf::from("/home/alice/.local/share/remoru"));

    assert!(resolve_data_dir(None, None).is_err());
}

#[test]
fn origin_check_rules() {
    let make_headers = |origin: Option<&str>, host: Option<&str>| {
        let mut map = HeaderMap::new();
        if let Some(o) = origin {
            map.insert(ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        if let Some(h) = host {
            map.insert(HOST, HeaderValue::from_str(h).unwrap());
        }
        map
    };

    // Origin 無し（exe）は受け付ける
    assert_eq!(
        check_origin(&make_headers(None, Some("127.0.0.1:4649"))),
        OriginCheck::Allowed
    );
    // 同一ホスト・ポート
    assert_eq!(
        check_origin(&make_headers(
            Some("http://127.0.0.1:4649"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Allowed
    );
    // スキーム違い（tailscale serve 経由）は通る
    assert_eq!(
        check_origin(&make_headers(
            Some("https://dev.tailnet.ts.net"),
            Some("dev.tailnet.ts.net")
        )),
        OriginCheck::Allowed
    );
    assert_eq!(
        check_origin(&make_headers(
            Some("https://127.0.0.1:4649"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Allowed
    );
    // ホスト名の大文字小文字は区別しない
    assert_eq!(
        check_origin(&make_headers(
            Some("https://DEV.Tailnet.TS.NET"),
            Some("dev.tailnet.ts.net")
        )),
        OriginCheck::Allowed
    );
    // IPv6 リテラル
    assert_eq!(
        check_origin(&make_headers(
            Some("https://[::1]:4649"),
            Some("[::1]:4649")
        )),
        OriginCheck::Allowed
    );

    // ホスト違い・ポート違い・不正形式は 403
    assert_eq!(
        check_origin(&make_headers(
            Some("https://evil.example:4649"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers(
            Some("http://127.0.0.1:9999"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers(
            Some("http://127.0.0.1"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers(Some("null"), Some("127.0.0.1:4649"))),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers(
            Some("http://127.0.0.1:4649/path"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers(
            Some("http://127.0.0.1:4649/"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers(
            Some("http://127.0.0.1:4649?q=1"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers(
            Some("http://user@127.0.0.1:4649"),
            Some("127.0.0.1:4649")
        )),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers(Some("http://127.0.0.1:4649"), None)),
        OriginCheck::Forbidden
    );
}

// -------------------------------------------------------------------------
// WebSocket 統合テスト（127.0.0.1:0 + tokio-tungstenite）
// -------------------------------------------------------------------------

#[tokio::test]
async fn ws_rejects_wrong_token_with_auth_failed() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();

    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION, "wrong-token"),
    )
    .await;

    let deny = recv_client_envelope(&mut ws).await;
    assert_eq!(deny.kind, "conn.deny");
    assert_eq!(deny.r#ref.as_deref(), Some("c-000001"));
    assert_eq!(deny.error.as_ref().unwrap().code, ErrorCode::AuthFailed);
    assert_eq!(deny.data, serde_json::Value::Null);

    assert_ws_closed(&mut ws).await;
    assert_eq!(srv.state.connected_clients(), 0);
}

#[tokio::test]
async fn ws_token_file_source_picks_up_reissue_and_revoke_immediately() {
    // serve 本番と同じく TokenFileSource で認証させ、稼働中の再発行・失効が即座に効くことを確かめる
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().to_path_buf();
    let db_path = dir.path().join("remoru.redb");
    let store = StoreHandle::open(&db_path).await.unwrap();
    let first = load_or_create_token(&data_dir).unwrap();

    let (state, _inbound_rx) = GatewayState::with_token_source(
        store,
        std::sync::Arc::new(TokenFileSource::new(&data_dir)),
        GatewayConfig::default(),
        Arc::new(DefaultHostInfo),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = router(state.clone(), Arc::new(TestAssets));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let url = format!("ws://{addr}{WS_PATH}");

    // 最初のトークンで入れる
    let mut ws = connect_ws(&url, None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-1", PROTOCOL_VERSION, first.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "conn.welcome");
    drop(ws);

    // 再発行 → 旧トークンは拒否、新トークンは通る
    let second = PairingToken::generate().unwrap();
    replace_token(&data_dir, &second).unwrap();

    let mut old_ws = connect_ws(&url, None).await.unwrap();
    send_client_envelope(
        &mut old_ws,
        &hello_envelope("c-2", PROTOCOL_VERSION, first.as_str()),
    )
    .await;
    let deny = recv_client_envelope(&mut old_ws).await;
    assert_eq!(deny.kind, "conn.deny");
    assert_eq!(deny.error.as_ref().unwrap().code, ErrorCode::AuthFailed);
    assert_ws_closed(&mut old_ws).await;

    let mut new_ws = connect_ws(&url, None).await.unwrap();
    send_client_envelope(
        &mut new_ws,
        &hello_envelope("c-3", PROTOCOL_VERSION, second.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut new_ws).await.kind, "conn.welcome");
    drop(new_ws);

    // 失効 → 正しいトークンでも全拒否
    revoke_token(&data_dir).unwrap();
    let mut denied = connect_ws(&url, None).await.unwrap();
    send_client_envelope(
        &mut denied,
        &hello_envelope("c-4", PROTOCOL_VERSION, second.as_str()),
    )
    .await;
    let deny = recv_client_envelope(&mut denied).await;
    assert_eq!(deny.kind, "conn.deny");
    assert_eq!(deny.error.as_ref().unwrap().code, ErrorCode::AuthFailed);
    assert_ws_closed(&mut denied).await;

    server.abort();
}

#[tokio::test]
async fn ws_rejects_wrong_protocol_version() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();

    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION + 1, srv.token.as_str()),
    )
    .await;

    let deny = recv_client_envelope(&mut ws).await;
    assert_eq!(deny.kind, "conn.deny");
    assert_eq!(deny.r#ref.as_deref(), Some("c-000001"));
    assert_eq!(
        deny.error.as_ref().unwrap().code,
        ErrorCode::ProtocolVersionMismatch
    );

    assert_ws_closed(&mut ws).await;
    assert_eq!(srv.state.connected_clients(), 0);
}

#[tokio::test]
async fn ws_rejects_mismatched_origin_with_403() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;

    // ホスト名違い
    let err = connect_ws(&srv.ws_url(), Some("http://evil.example:4649"))
        .await
        .unwrap_err();
    match err {
        WsError::Http(resp) => assert_eq!(resp.status(), 403),
        other => panic!("HTTP 403 を期待したが別エラー: {other:?}"),
    }

    // ポート違い
    let wrong_port = format!("http://127.0.0.1:{}", srv.addr.port().wrapping_add(1));
    let err = connect_ws(&srv.ws_url(), Some(&wrong_port))
        .await
        .unwrap_err();
    match err {
        WsError::Http(resp) => assert_eq!(resp.status(), 403),
        other => panic!("HTTP 403 を期待したが別エラー: {other:?}"),
    }
}

#[tokio::test]
async fn ws_allows_origin_with_different_scheme() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    // ws:// に対して Origin が https://（同じホスト・ポート）なら許可される
    let https_origin = format!("https://{}", srv.addr);
    let mut ws = connect_ws(&srv.ws_url(), Some(&https_origin))
        .await
        .unwrap();

    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;

    let welcome = recv_client_envelope(&mut ws).await;
    assert_eq!(welcome.kind, "conn.welcome");
    assert_eq!(welcome.r#ref.as_deref(), Some("c-000001"));
}

#[tokio::test]
async fn ws_disconnects_when_hello_times_out() {
    let config = GatewayConfig {
        hello_timeout: Duration::from_millis(80),
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();

    // conn.hello 以外のメッセージは捨てられ、タイムアウトで切断される
    send_client_envelope(
        &mut ws,
        &Envelope {
            v: PROTOCOL_VERSION,
            id: "c-000001".to_string(),
            kind: "repo.list".to_string(),
            r#ref: None,
            seq: None,
            data: serde_json::json!({}),
            error: None,
        },
    )
    .await;

    assert_ws_closed(&mut ws).await;
    assert_eq!(srv.state.connected_clients(), 0);
}

#[tokio::test]
async fn ws_discards_messages_before_hello_and_forwards_after() {
    let mut srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();

    // conn.hello より前のメッセージは捨てられる
    send_client_envelope(
        &mut ws,
        &Envelope {
            v: PROTOCOL_VERSION,
            id: "c-000001".to_string(),
            kind: "repo.list".to_string(),
            r#ref: None,
            seq: None,
            data: serde_json::json!({}),
            error: None,
        },
    )
    .await;

    // 続けて正しい conn.hello を送る
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000002", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;

    let welcome = recv_client_envelope(&mut ws).await;
    assert_eq!(welcome.kind, "conn.welcome");
    let status = recv_client_envelope(&mut ws).await;
    assert_eq!(status.kind, "host.status");

    // 認証後のメッセージはそのまま session 側チャネルに届く
    let chat_msg = Envelope {
        v: PROTOCOL_VERSION,
        id: "c-000003".to_string(),
        kind: "chat.send".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::json!({ "text": "hello" }),
        error: None,
    };
    send_client_envelope(&mut ws, &chat_msg).await;

    let received = tokio::time::timeout(Duration::from_secs(2), srv.inbound_rx.recv())
        .await
        .expect("inbound 受信がタイムアウトしました")
        .expect("inbound チャネルが閉じています");
    assert_eq!(received, chat_msg);
}

#[tokio::test]
async fn ws_welcome_and_host_status_contents() {
    let info = Arc::new(TestHostInfo::new(
        vec![HarnessKind::Pi, HarnessKind::ClaudeCode],
        vec![ActiveRun {
            run_id: "r-1".to_string(),
            session_id: "s-1".to_string(),
            kind: RunKind::Chat,
        }],
    ));
    let config = GatewayConfig {
        status_interval: Duration::from_millis(120),
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, info.clone()).await;

    // ジャーナルを 3 件進めて currentSeq == 3 を確認する
    for i in 1..=3u64 {
        srv.store
            .append_journal("repo.changed".to_string(), serde_json::json!({}), i * 1000)
            .await
            .unwrap();
    }

    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000010", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;

    // 1) conn.welcome
    let welcome_env = recv_client_envelope(&mut ws).await;
    assert_eq!(welcome_env.v, PROTOCOL_VERSION);
    assert_eq!(welcome_env.kind, "conn.welcome");
    assert_eq!(welcome_env.r#ref.as_deref(), Some("c-000010"));
    assert!(welcome_env.id.starts_with("h-"));
    assert!(welcome_env.error.is_none());

    let welcome: ConnWelcome = serde_json::from_value(welcome_env.data).unwrap();
    assert_eq!(welcome.host_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(welcome.current_seq, 3);
    assert_eq!(
        welcome.capabilities,
        vec![HarnessKind::Pi, HarnessKind::ClaudeCode]
    );
    assert_eq!(
        welcome.active_runs,
        vec![ActiveRun {
            run_id: "r-1".to_string(),
            session_id: "s-1".to_string(),
            kind: RunKind::Chat,
        }]
    );

    // 2) 接続直後の host.status
    let status_env = recv_client_envelope(&mut ws).await;
    assert_eq!(status_env.kind, "host.status");
    assert!(status_env.r#ref.is_none());
    let status: HostStatus = serde_json::from_value(status_env.data).unwrap();
    assert_eq!(status.active_runs, 1);
    assert_eq!(status.clients, 1);
    assert!(status.uptime_sec < 60);

    // 3) 変化時の host.status
    info.set_active_runs(vec![
        ActiveRun {
            run_id: "r-1".to_string(),
            session_id: "s-1".to_string(),
            kind: RunKind::Chat,
        },
        ActiveRun {
            run_id: "r-2".to_string(),
            session_id: "s-1".to_string(),
            kind: RunKind::Shell,
        },
    ]);
    srv.state.notify_status_changed();

    let updated_env = recv_client_envelope(&mut ws).await;
    assert_eq!(updated_env.kind, "host.status");
    let updated: HostStatus = serde_json::from_value(updated_env.data).unwrap();
    assert_eq!(updated.active_runs, 2);
    assert_eq!(updated.clients, 1);

    // 4) 定期送信の host.status（status_interval 経過後）
    let periodic_env = recv_client_envelope(&mut ws).await;
    assert_eq!(periodic_env.kind, "host.status");
    let periodic: HostStatus = serde_json::from_value(periodic_env.data).unwrap();
    assert_eq!(periodic.active_runs, 2);
    assert_eq!(periodic.clients, 1);
}

#[tokio::test]
async fn ws_second_client_supersedes_first() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;

    // 1 台目が認証
    let mut ws1 = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws1,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws1).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut ws1).await.kind, "host.status");
    assert_eq!(srv.state.connected_clients(), 1);

    // 不正トークンの接続では 1 台目は追い出されない
    let mut bad_ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut bad_ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION, "bad-token"),
    )
    .await;
    let bad_deny = recv_client_envelope(&mut bad_ws).await;
    assert_eq!(bad_deny.error.as_ref().unwrap().code, ErrorCode::AuthFailed);
    assert_ws_closed(&mut bad_ws).await;

    // 1 台目はまだ生きている
    let probe = Envelope {
        v: PROTOCOL_VERSION,
        id: srv.state.next_id(),
        kind: "repo.changed".to_string(),
        r#ref: None,
        seq: Some(1),
        data: serde_json::json!({ "repos": [] }),
        error: None,
    };
    assert!(srv.state.send(probe.clone()).await);
    assert_eq!(recv_client_envelope(&mut ws1).await, probe);

    // 2 台目が正しいトークンで接続 → 1 台目に SUPERSEDED を送って切る
    let mut ws2 = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws2,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws2).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut ws2).await.kind, "host.status");

    let superseded = recv_client_envelope(&mut ws1).await;
    assert_eq!(superseded.kind, "conn.deny");
    assert!(superseded.r#ref.is_none());
    assert_eq!(
        superseded.error.as_ref().unwrap().code,
        ErrorCode::Superseded
    );
    assert_ws_closed(&mut ws1).await;

    // 以降の送信は 2 台目へ届く
    let msg2 = Envelope {
        v: PROTOCOL_VERSION,
        id: srv.state.next_id(),
        kind: "chat.chunk".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::json!({ "ok": true }),
        error: None,
    };
    assert!(srv.state.send(msg2.clone()).await);
    assert_eq!(recv_client_envelope(&mut ws2).await, msg2);
    assert_eq!(srv.state.connected_clients(), 1);
}

#[tokio::test]
async fn ws_disconnects_after_consecutive_missed_pongs() {
    let config = GatewayConfig {
        ping_interval: Duration::from_millis(40),
        max_missed_pongs: 2,
        status_interval: Duration::from_secs(60),
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, Arc::new(DefaultHostInfo)).await;

    // 1) pong を返すクライアント（next を回し続ける）は ping 間隔を何回超えても切れない
    let mut healthy = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut healthy,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(
        recv_client_envelope(&mut healthy).await.kind,
        "conn.welcome"
    );
    assert_eq!(recv_client_envelope(&mut healthy).await.kind, "host.status");

    let keepalive_until = tokio::time::Instant::now() + Duration::from_millis(220);
    while tokio::time::Instant::now() < keepalive_until {
        let remaining = keepalive_until.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, healthy.next()).await {
            Ok(Some(Ok(ClientMessage::Ping(_)))) => {
                // tokio-tungstenite が自動応答する Pong を確実に送り出す
                healthy.flush().await.unwrap();
            }
            Ok(Some(Ok(ClientMessage::Pong(_)))) => {}
            Ok(other) => panic!("keepalive 中に想定外のイベント: {other:?}"),
            Err(_) => break,
        }
    }
    assert_eq!(srv.state.connected_clients(), 1);
    healthy.close(None).await.unwrap();
    // サーバー側の切断完了を少し待つ
    tokio::time::timeout(Duration::from_secs(1), async {
        while srv.state.connected_clients() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // 2) pong を返さないクライアント（ストリームを読まずに放置）は 2 回連続無応答で切断される
    let _silent = connect_ws(&srv.ws_url(), None).await.unwrap();
    let mut silent = _silent;
    send_client_envelope(
        &mut silent,
        &hello_envelope("c-000002", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut silent).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut silent).await.kind, "host.status");
    assert_eq!(srv.state.connected_clients(), 1);

    // ここから silent を一切 poll しない（pong が返らない）
    tokio::time::timeout(Duration::from_secs(2), async {
        while srv.state.connected_clients() != 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("pong なしでサーバーが接続を切断しませんでした");
}

#[tokio::test]
async fn outbound_drops_messages_when_no_client_connected() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let sender = srv.state.sender();
    let env = Envelope {
        v: PROTOCOL_VERSION,
        id: sender.next_id(),
        kind: "chat.chunk".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::json!({}),
        error: None,
    };
    assert!(!sender.send(env.clone()).await);
    assert!(!sender.try_send(env));
}

// -------------------------------------------------------------------------
// レビュー指摘の再発防止テスト（指摘 1〜5）
// -------------------------------------------------------------------------

#[test]
fn origin_check_default_port_normalization() {
    let make_headers = |origin: &str, host: &str| {
        let mut map = HeaderMap::new();
        map.insert(ORIGIN, HeaderValue::from_str(origin).unwrap());
        map.insert(HOST, HeaderValue::from_str(host).unwrap());
        map
    };

    // tailscale serve の形（Origin: https://x.ts.net, Host: x.ts.net）
    assert_eq!(
        check_origin(&make_headers("https://x.ts.net", "x.ts.net")),
        OriginCheck::Allowed
    );
    // 既定ポートの明示と省略を同一視する（http=80, https=443, ws=80, wss=443）
    assert_eq!(
        check_origin(&make_headers("http://a", "a:80")),
        OriginCheck::Allowed
    );
    assert_eq!(
        check_origin(&make_headers("http://a:80", "a")),
        OriginCheck::Allowed
    );
    assert_eq!(
        check_origin(&make_headers("https://example.com:443", "example.com")),
        OriginCheck::Allowed
    );
    assert_eq!(
        check_origin(&make_headers("https://example.com", "example.com:443")),
        OriginCheck::Allowed
    );
    assert_eq!(
        check_origin(&make_headers("ws://a", "a:80")),
        OriginCheck::Allowed
    );
    assert_eq!(
        check_origin(&make_headers("wss://a:443", "a")),
        OriginCheck::Allowed
    );
    assert_eq!(
        check_origin(&make_headers("http://[::1]", "[::1]:80")),
        OriginCheck::Allowed
    );
    // 明示ポート一致
    assert_eq!(
        check_origin(&make_headers("http://a:4649", "a:4649")),
        OriginCheck::Allowed
    );

    // ポート不一致・スキーム既定ポートと異なる組み合わせ・未知スキームは 403
    assert_eq!(
        check_origin(&make_headers("http://a:1", "a:4649")),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers("https://a:80", "a")),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers("http://a:443", "a")),
        OriginCheck::Forbidden
    );
    assert_eq!(
        check_origin(&make_headers("ftp://a:4649", "a:4649")),
        OriginCheck::Forbidden
    );
}

#[cfg(unix)]
#[test]
fn token_load_fixes_insecure_permissions_on_dir_and_file() {
    use std::os::unix::fs::PermissionsExt;

    // 1) 0755 ディレクトリ + 0644 トークンを load_or_create_token で読むと 0700 / 0600 に補正される
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("loose-data-1");
    std::fs::create_dir(&data_dir).unwrap();
    let path = token_path(&data_dir);
    std::fs::write(&path, "existing-secret-token\n").unwrap();
    std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let loaded = load_or_create_token(&data_dir).unwrap();
    assert_eq!(loaded.as_str(), "existing-secret-token");
    assert_eq!(
        std::fs::metadata(&data_dir).unwrap().permissions().mode() & 0o7777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o600
    );

    // 2) load_token でも同様に 0755 / 0644 を 0700 / 0600 に補正してから読む
    std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let loaded2 = load_token(&data_dir).unwrap();
    assert_eq!(loaded2.as_str(), "existing-secret-token");
    assert_eq!(
        std::fs::metadata(&data_dir).unwrap().permissions().mode() & 0o7777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o600
    );

    // 3) 既存の 0755 空ディレクトリに対して新規作成する場合も 0700 に補正される
    let empty_dir = tmp.path().join("loose-empty");
    std::fs::create_dir(&empty_dir).unwrap();
    std::fs::set_permissions(&empty_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    let created = load_or_create_token(&empty_dir).unwrap();
    assert_eq!(created.as_str().len(), 43);
    assert_eq!(
        std::fs::metadata(&empty_dir).unwrap().permissions().mode() & 0o7777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(token_path(&empty_dir))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o600
    );
}

#[cfg(unix)]
#[test]
fn token_load_rejects_foreign_owner_and_symlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("owner-check");
    std::fs::create_dir(&data_dir).unwrap();
    let path = token_path(&data_dir);
    std::fs::write(&path, "secret-token\n").unwrap();
    std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let my_uid = current_uid();
    let other_uid = my_uid.wrapping_add(1);

    // ディレクトリ所有者が一致しない場合は権限を変えずに拒否する
    let err = load_token_for_uid(&data_dir, other_uid).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidOwner { .. }));
    assert_eq!(
        std::fs::metadata(&data_dir).unwrap().permissions().mode() & 0o7777,
        0o755
    );

    let err = load_or_create_token_for_uid(&data_dir, other_uid).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidOwner { .. }));

    // トークンファイル所有者が一致しない場合も権限を変えずに拒否する
    let err = verify_and_read_token_file_for_uid(&path, other_uid).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidOwner { .. }));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o644
    );

    // 非 root 実行時は実際の別ユーザー所有ディレクトリ（/etc）でも公開 API が拒否する
    if my_uid != 0 && std::path::Path::new("/etc").is_dir() {
        let err = load_token(std::path::Path::new("/etc")).unwrap_err();
        assert!(matches!(err, GatewayError::InvalidOwner { .. }));
    }

    // シンボリックリンクのトークンファイルは拒否する
    let sym_dir = tmp.path().join("symlink-dir");
    std::fs::create_dir(&sym_dir).unwrap();
    std::fs::set_permissions(&sym_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let target = tmp.path().join("real-token");
    std::fs::write(&target, "secret\n").unwrap();
    symlink(&target, token_path(&sym_dir)).unwrap();
    let err = load_token(&sym_dir).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidPathKind { .. }));
}

/// 1 回目の `capabilities()` 呼び出しだけを待機させるテスト用 `HostInfoProvider`。
struct DelayedCapabilitiesHostInfo {
    calls: AtomicUsize,
    first_entered: Arc<Notify>,
    release_first: Arc<Notify>,
}

#[async_trait]
impl HostInfoProvider for DelayedCapabilitiesHostInfo {
    async fn capabilities(&self) -> Vec<HarnessKind> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            self.first_entered.notify_one();
            self.release_first.notified().await;
        }
        vec![HarnessKind::Pi]
    }

    async fn active_runs(&self) -> Vec<ActiveRun> {
        Vec::new()
    }
}

#[tokio::test]
async fn ws_auth_order_preserved_when_capabilities_delayed() {
    let first_entered = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());
    let info = Arc::new(DelayedCapabilitiesHostInfo {
        calls: AtomicUsize::new(0),
        first_entered: Arc::clone(&first_entered),
        release_first: Arc::clone(&release_first),
    });

    let srv = TestServer::start(GatewayConfig::default(), info).await;

    // A が認証に成功し、capabilities() 内で待機する
    let mut ws_a = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws_a,
        &hello_envelope("c-a", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), first_entered.notified())
        .await
        .expect("A が capabilities() に到達しませんでした");

    // 後から接続した B が認証に成功し、即座に welcome と host.status を受け取る
    let mut ws_b = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws_b,
        &hello_envelope("c-b", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    let welcome_b = recv_client_envelope(&mut ws_b).await;
    assert_eq!(welcome_b.kind, "conn.welcome");
    assert_eq!(welcome_b.r#ref.as_deref(), Some("c-b"));
    assert_eq!(recv_client_envelope(&mut ws_b).await.kind, "host.status");

    // A の待機を解除しても A が B を追い出すことはなく、A 側が SUPERSEDED で切断される
    release_first.notify_one();
    let deny_a = recv_client_envelope(&mut ws_a).await;
    assert_eq!(deny_a.kind, "conn.deny");
    assert_eq!(deny_a.error.as_ref().unwrap().code, ErrorCode::Superseded);
    assert_ws_closed(&mut ws_a).await;

    // B はそのまま生き残り、ホストからの送信を受け取れる
    assert_eq!(srv.state.connected_clients(), 1);
    let probe = Envelope {
        v: PROTOCOL_VERSION,
        id: srv.state.next_id(),
        kind: "chat.chunk".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::json!({ "to": "b" }),
        error: None,
    };
    assert!(srv.state.send(probe.clone()).await);
    assert_eq!(recv_client_envelope(&mut ws_b).await, probe);
}

/// 受信を止めたクライアントの TCP バッファと outbound キューを満杯にし、
/// サーバー側が WebSocket 送信待ちに入った状態を作る。
///
/// 送信待ちで詰まったことを検知できたら `true`、送信中に切断されたら `false` を返す。
async fn fill_outbound_until_blocked(state: &GatewayState) -> bool {
    let payload = "x".repeat(64 * 1024);
    for i in 0..4096usize {
        let env = Envelope {
            v: PROTOCOL_VERSION,
            id: state.next_id(),
            kind: "chat.chunk".to_string(),
            r#ref: None,
            seq: None,
            data: serde_json::json!({ "i": i, "payload": payload }),
            error: None,
        };
        match tokio::time::timeout(Duration::from_millis(40), state.send(env)).await {
            Ok(true) => continue,
            Ok(false) => return false,
            Err(_) => return true,
        }
    }
    panic!("TCP バッファと送信キューを満杯にできませんでした");
}

#[tokio::test]
async fn ws_stalled_receiver_disconnects_on_send_timeout() {
    let config = GatewayConfig {
        send_timeout: Duration::from_millis(200),
        outbound_capacity: 2,
        ping_interval: Duration::from_secs(60),
        status_interval: Duration::from_secs(60),
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, Arc::new(DefaultHostInfo)).await;

    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "host.status");
    assert_eq!(srv.state.connected_clients(), 1);

    // ここから ws を一切読まずに送信を続けてソケット送信を詰まらせる
    let blocked = fill_outbound_until_blocked(&srv.state).await;
    assert!(blocked, "送信待ちに入る前に予期せず切断されました");

    // send_timeout 経過後にサーバー側が自動で切断し、スロットが空く
    tokio::time::timeout(Duration::from_secs(3), async {
        while srv.state.connected_clients() != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("送信詰まりクライアントが send_timeout で切断されませんでした");
}

#[tokio::test]
async fn ws_stalled_receiver_interrupted_by_superseded() {
    // 1) send_timeout が長くても、別端末の認証で送信待ちが即座に中断され SUPERSEDED を送れる
    let config = GatewayConfig {
        send_timeout: Duration::from_secs(3),
        outbound_capacity: 2,
        ping_interval: Duration::from_secs(60),
        status_interval: Duration::from_secs(60),
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, Arc::new(DefaultHostInfo)).await;

    let mut ws1 = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws1,
        &hello_envelope("c-1", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws1).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut ws1).await.kind, "host.status");

    // ws1 の受信を止めて TCP バッファと outbound キューを満杯にする
    assert!(fill_outbound_until_blocked(&srv.state).await);

    // 2 台目が認証すると、ws1 が送信待ち中でも即座に 2 台目が接続できる
    let mut ws2 = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws2,
        &hello_envelope("c-2", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws2).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut ws2).await.kind, "host.status");

    // ws1 が受信を再開すると、滞留フレームの後に SUPERSEDED を受け取って切断される
    let got_superseded = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match ws1.next().await {
                Some(Ok(ClientMessage::Text(text))) => {
                    let env: Envelope = serde_json::from_str(text.as_str()).unwrap();
                    if env.kind == "conn.deny" {
                        assert_eq!(env.error.as_ref().unwrap().code, ErrorCode::Superseded);
                        return true;
                    }
                }
                Some(Ok(ClientMessage::Ping(_) | ClientMessage::Pong(_))) => continue,
                other => panic!("SUPERSEDED 前に想定外の終了: {other:?}"),
            }
        }
    })
    .await
    .expect("SUPERSEDED 受信がタイムアウトしました");
    assert!(got_superseded);
    assert_ws_closed(&mut ws1).await;

    // 2) ws1 が全く受信を再開しない場合も send_timeout で終了し、ws2 に影響しない
    let config2 = GatewayConfig {
        send_timeout: Duration::from_millis(180),
        outbound_capacity: 2,
        ping_interval: Duration::from_secs(60),
        status_interval: Duration::from_secs(60),
        ..GatewayConfig::default()
    };
    let srv2 = TestServer::start(config2, Arc::new(DefaultHostInfo)).await;

    let mut stalled = connect_ws(&srv2.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut stalled,
        &hello_envelope("c-old", PROTOCOL_VERSION, srv2.token.as_str()),
    )
    .await;
    assert_eq!(
        recv_client_envelope(&mut stalled).await.kind,
        "conn.welcome"
    );
    assert_eq!(recv_client_envelope(&mut stalled).await.kind, "host.status");
    assert!(fill_outbound_until_blocked(&srv2.state).await);

    let mut fresh = connect_ws(&srv2.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut fresh,
        &hello_envelope("c-new", PROTOCOL_VERSION, srv2.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut fresh).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut fresh).await.kind, "host.status");

    // send_timeout を十分過ぎてから stalled を読むと、サーバー側が既に閉じている
    tokio::time::sleep(Duration::from_millis(300)).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match stalled.next().await {
                None | Some(Ok(ClientMessage::Close(_))) | Some(Err(_)) => return,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await
    .expect("受信しない旧接続が send_timeout 後も閉じられませんでした");

    assert_eq!(srv2.state.connected_clients(), 1);
    let check_msg = Envelope {
        v: PROTOCOL_VERSION,
        id: srv2.state.next_id(),
        kind: "chat.chunk".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::json!({ "alive": true }),
        error: None,
    };
    assert!(srv2.state.send(check_msg.clone()).await);
    assert_eq!(recv_client_envelope(&mut fresh).await, check_msg);
}

#[tokio::test]
async fn ws_inbound_full_still_processes_keepalive_status_and_close() {
    let config = GatewayConfig {
        inbound_capacity: 4,
        inbound_send_timeout: Duration::from_secs(5),
        ping_interval: Duration::from_millis(40),
        max_missed_pongs: 2,
        status_interval: Duration::from_secs(60),
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, Arc::new(DefaultHostInfo)).await;

    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "host.status");

    // inbound_rx を保持したまま読み出さず、容量 4 を超える 6 件を送信する
    for i in 1..=6u32 {
        send_client_envelope(
            &mut ws,
            &Envelope {
                v: PROTOCOL_VERSION,
                id: format!("c-{i:06}"),
                kind: "chat.send".to_string(),
                r#ref: None,
                seq: None,
                data: serde_json::json!({ "seq": i }),
                error: None,
            },
        )
        .await;
    }

    // host.status の変化通知が通常通り処理される
    srv.state.notify_status_changed();
    let status = recv_client_envelope(&mut ws).await;
    assert_eq!(status.kind, "host.status");

    // ping/pong の keepalive も通常通り処理され、3 回分以上経過しても切れない
    let mut saw_ping = false;
    let until = tokio::time::Instant::now() + Duration::from_millis(160);
    while tokio::time::Instant::now() < until {
        let remaining = until.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, ws.next()).await {
            Ok(Some(Ok(ClientMessage::Ping(_)))) => {
                saw_ping = true;
                ws.flush().await.unwrap();
            }
            Ok(Some(Ok(ClientMessage::Pong(_)))) => {}
            Ok(other) => panic!("inbound 満杯中の keepalive で想定外のイベント: {other:?}"),
            Err(_) => break,
        }
    }
    assert!(
        saw_ping,
        "inbound 満杯中にサーバーから ping が届きませんでした"
    );
    assert_eq!(srv.state.connected_clients(), 1);

    // クライアントの Close も即座に処理されて接続スロットが空く
    ws.close(None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while srv.state.connected_clients() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("inbound 満杯中のクライアント Close でスロットが解放されませんでした");

    // srv（inbound_rx を含む）が最後まで保持されていたことを明示
    drop(srv);
}

#[tokio::test]
async fn ws_inbound_full_timeout_disconnects_with_internal() {
    let config = GatewayConfig {
        inbound_capacity: 4,
        inbound_send_timeout: Duration::from_millis(120),
        ping_interval: Duration::from_secs(60),
        status_interval: Duration::from_secs(60),
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, Arc::new(DefaultHostInfo)).await;

    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "host.status");

    // inbound_rx を読み出さずに容量を超える件数を送る
    for i in 1..=5u32 {
        send_client_envelope(
            &mut ws,
            &Envelope {
                v: PROTOCOL_VERSION,
                id: format!("c-{i:06}"),
                kind: "chat.send".to_string(),
                r#ref: None,
                seq: None,
                data: serde_json::json!({ "seq": i }),
                error: None,
            },
        )
        .await;
    }

    // 上限時間を超えると INTERNAL で切断される
    let deny = recv_client_envelope(&mut ws).await;
    assert_eq!(deny.kind, "conn.deny");
    assert!(deny.r#ref.is_none());
    assert_eq!(deny.error.as_ref().unwrap().code, ErrorCode::Internal);
    assert_ws_closed(&mut ws).await;

    tokio::time::timeout(Duration::from_secs(1), async {
        while srv.state.connected_clients() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("INTERNAL 切断後に接続スロットが解放されませんでした");

    drop(srv);
}

#[tokio::test]
async fn ws_inbound_full_recovers_in_order_when_drained() {
    let config = GatewayConfig {
        inbound_capacity: 2,
        inbound_send_timeout: Duration::from_secs(2),
        ping_interval: Duration::from_secs(60),
        status_interval: Duration::from_secs(60),
        ..GatewayConfig::default()
    };
    let mut srv = TestServer::start(config, Arc::new(DefaultHostInfo)).await;

    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "conn.welcome");
    assert_eq!(recv_client_envelope(&mut ws).await.kind, "host.status");

    for i in 1..=4u32 {
        send_client_envelope(
            &mut ws,
            &Envelope {
                v: PROTOCOL_VERSION,
                id: format!("c-{i}"),
                kind: "chat.send".to_string(),
                r#ref: None,
                seq: None,
                data: serde_json::json!({ "i": i }),
                error: None,
            },
        )
        .await;
    }

    // 少し待って pending_inbound に溜まった状態を作ってから順に読み出す
    tokio::time::sleep(Duration::from_millis(40)).await;
    for i in 1..=4u32 {
        let received = tokio::time::timeout(Duration::from_secs(2), srv.inbound_rx.recv())
            .await
            .expect("inbound 受信がタイムアウトしました")
            .expect("inbound チャネルが閉じています");
        assert_eq!(received.id, format!("c-{i}"));
    }
    assert_eq!(srv.state.connected_clients(), 1);
}

// -------------------------------------------------------------------------
// 再レビュー指摘の再発防止テスト（2 回目の修正）
// -------------------------------------------------------------------------

#[tokio::test]
async fn ws_welcome_fetch_releases_slot_when_client_disconnects() {
    // 1) クライアントが Close を送って切断した場合、send_timeout を待たずにスロットが解放される
    let first_entered = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());
    let info = Arc::new(DelayedCapabilitiesHostInfo {
        calls: AtomicUsize::new(0),
        first_entered: Arc::clone(&first_entered),
        release_first: Arc::clone(&release_first),
    });
    let config = GatewayConfig {
        send_timeout: Duration::from_secs(10),
        outbound_capacity: 1,
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, info).await;

    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-close", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), first_entered.notified())
        .await
        .expect("capabilities() に到達しませんでした");
    assert_eq!(srv.state.connected_clients(), 1);

    // capabilities() を止めたままクライアントを切断する
    ws.close(None).await.unwrap();
    drop(ws);

    tokio::time::timeout(Duration::from_secs(1), async {
        while srv.state.connected_clients() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("welcome 情報取得中のクライアント切断で connected_clients() が 0 に戻りませんでした");

    // 送信キューが詰まって待ち続けることもない
    let probe = Envelope {
        v: PROTOCOL_VERSION,
        id: srv.state.next_id(),
        kind: "chat.chunk".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::json!({}),
        error: None,
    };
    let sent = tokio::time::timeout(Duration::from_millis(200), srv.state.send(probe))
        .await
        .expect("切断後の state.send() がブロックしました");
    assert!(!sent);

    // 2) Close なしで TCP を即座に落とした場合も同様にスロットが解放される
    let second_entered = Arc::new(Notify::new());
    let release_second = Arc::new(Notify::new());
    let info2 = Arc::new(DelayedCapabilitiesHostInfo {
        calls: AtomicUsize::new(0),
        first_entered: Arc::clone(&second_entered),
        release_first: Arc::clone(&release_second),
    });
    let srv2 = TestServer::start(
        GatewayConfig {
            send_timeout: Duration::from_secs(10),
            ..GatewayConfig::default()
        },
        info2,
    )
    .await;

    let mut ws2 = connect_ws(&srv2.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws2,
        &hello_envelope("c-drop", PROTOCOL_VERSION, srv2.token.as_str()),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), second_entered.notified())
        .await
        .expect("2 台目が capabilities() に到達しませんでした");
    assert_eq!(srv2.state.connected_clients(), 1);

    drop(ws2);

    tokio::time::timeout(Duration::from_secs(1), async {
        while srv2.state.connected_clients() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("TCP 即断で connected_clients() が 0 に戻りませんでした");
}

#[tokio::test]
async fn ws_welcome_fetch_times_out_and_releases_slot() {
    let first_entered = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());
    let info = Arc::new(DelayedCapabilitiesHostInfo {
        calls: AtomicUsize::new(0),
        first_entered: Arc::clone(&first_entered),
        release_first: Arc::clone(&release_first),
    });
    let config = GatewayConfig {
        send_timeout: Duration::from_millis(120),
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, info).await;

    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-timeout", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), first_entered.notified())
        .await
        .expect("capabilities() に到達しませんでした");

    // 期限切れで INTERNAL の conn.deny を返して切断し、スロットを解放する
    let deny = recv_client_envelope(&mut ws).await;
    assert_eq!(deny.kind, "conn.deny");
    assert_eq!(deny.r#ref.as_deref(), Some("c-timeout"));
    assert_eq!(deny.error.as_ref().unwrap().code, ErrorCode::Internal);
    assert_ws_closed(&mut ws).await;

    tokio::time::timeout(Duration::from_secs(1), async {
        while srv.state.connected_clients() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("welcome タイムアウト後に connected_clients() が 0 に戻りませんでした");
}

#[test]
fn origin_check_rejects_invalid_explicit_ports() {
    let make_headers = |origin: &str, host: &str| {
        let mut map = HeaderMap::new();
        map.insert(ORIGIN, HeaderValue::from_str(origin).unwrap());
        map.insert(HOST, HeaderValue::from_str(host).unwrap());
        map
    };

    // Origin に明示された不正ポート（範囲外・非数値・空）は省略扱いせず 403 にする
    for invalid_origin in [
        "http://example.com:65536",
        "http://example.com:999999",
        "http://example.com:abc",
        "http://example.com:80abc",
        "http://example.com:+80",
        "http://example.com:",
        "http://example.com:80:80",
        "https://example.com:65536",
        "https://example.com:abc",
        "https://example.com:",
    ] {
        assert_eq!(
            check_origin(&make_headers(invalid_origin, "example.com:80")),
            OriginCheck::Forbidden,
            "Origin={invalid_origin} と Host=example.com:80 は 403 のはず"
        );
        assert_eq!(
            check_origin(&make_headers(invalid_origin, "example.com")),
            OriginCheck::Forbidden,
            "Origin={invalid_origin} と Host=example.com は 403 のはず"
        );
    }

    // IPv6 リテラルに対する不正ポートも 403
    for invalid_ipv6_origin in [
        "http://[::1]:65536",
        "http://[::1]:abc",
        "http://[::1]:",
        "https://[::1]:65536",
        "https://[::1]:abc",
        "https://[::1]:",
    ] {
        assert_eq!(
            check_origin(&make_headers(invalid_ipv6_origin, "[::1]:80")),
            OriginCheck::Forbidden,
            "Origin={invalid_ipv6_origin} は 403 のはず"
        );
        assert_eq!(
            check_origin(&make_headers(invalid_ipv6_origin, "[::1]")),
            OriginCheck::Forbidden,
            "Origin={invalid_ipv6_origin} は 403 のはず"
        );
    }

    // Host 側の不正な明示ポートも 403
    for invalid_host in [
        "example.com:65536",
        "example.com:abc",
        "example.com:",
        "[::1]:65536",
        "[::1]:abc",
        "[::1]:",
    ] {
        let origin = if invalid_host.starts_with('[') {
            "http://[::1]"
        } else {
            "http://example.com"
        };
        assert_eq!(
            check_origin(&make_headers(origin, invalid_host)),
            OriginCheck::Forbidden,
            "Host={invalid_host} は 403 のはず"
        );
    }

    // 境界の有効ポート（65535）は一致すれば許可
    assert_eq!(
        check_origin(&make_headers(
            "http://example.com:65535",
            "example.com:65535"
        )),
        OriginCheck::Allowed
    );
}

#[cfg(unix)]
#[test]
fn token_fd_based_rejects_symlinks_without_modifying_target_and_resists_dir_swap() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = TempDir::new().unwrap();

    // 1) データディレクトリ自体がシンボリックリンクの場合、リンク先の権限を変えずに拒否する
    let real_dir = tmp.path().join("real-data-dir");
    std::fs::create_dir(&real_dir).unwrap();
    std::fs::write(token_path(&real_dir), "real-token\n").unwrap();
    std::fs::set_permissions(&real_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    let sym_data_dir = tmp.path().join("sym-data-dir");
    symlink(&real_dir, &sym_data_dir).unwrap();

    let err = load_token(&sym_data_dir).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidPathKind { .. }));
    let err = load_or_create_token(&sym_data_dir).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidPathKind { .. }));
    // 末尾スラッシュ付きでも拒否する
    let sym_with_slash = PathBuf::from(format!("{}/", sym_data_dir.display()));
    let err = load_token(&sym_with_slash).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidPathKind { .. }));
    // リンク先ディレクトリの権限は 0755 のまま変わっていない
    assert_eq!(
        std::fs::metadata(&real_dir).unwrap().permissions().mode() & 0o7777,
        0o755
    );

    // 2) 壊れたシンボリックリンク（リンク先が存在しない）にもディレクトリを作らず拒否する
    let dangling_target = tmp.path().join("does-not-exist");
    let dangling_link = tmp.path().join("dangling-data-dir");
    symlink(&dangling_target, &dangling_link).unwrap();
    let err = load_or_create_token(&dangling_link).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidPathKind { .. }));
    assert!(!dangling_target.exists());

    // 3) token が通常ファイルへのシンボリックリンクの場合、リンク先の権限を変えずに拒否する
    let dir_with_sym_token = tmp.path().join("dir-with-sym-token");
    std::fs::create_dir(&dir_with_sym_token).unwrap();
    std::fs::set_permissions(&dir_with_sym_token, std::fs::Permissions::from_mode(0o700)).unwrap();

    let victim_file = tmp.path().join("victim-file");
    std::fs::write(&victim_file, "victim-contents\n").unwrap();
    std::fs::set_permissions(&victim_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    symlink(&victim_file, token_path(&dir_with_sym_token)).unwrap();

    let err = load_token(&dir_with_sym_token).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidPathKind { .. }));
    let err = load_or_create_token(&dir_with_sym_token).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidPathKind { .. }));
    // リンク先ファイルの権限は 0644 のまま変わっていない
    assert_eq!(
        std::fs::metadata(&victim_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o644
    );

    // 4) token がディレクトリの場合も拒否する
    let dir_with_dir_token = tmp.path().join("dir-with-dir-token");
    std::fs::create_dir(&dir_with_dir_token).unwrap();
    std::fs::set_permissions(&dir_with_dir_token, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir(token_path(&dir_with_dir_token)).unwrap();
    let err = load_token(&dir_with_dir_token).unwrap_err();
    assert!(matches!(err, GatewayError::InvalidPathKind { .. }));

    // 5) ディレクトリ FD 検証後にパス上のディレクトリを差し替えても、
    //    検証済みディレクトリ FD 内の正規トークンだけを読み、差し替え先の別ファイルは触らない
    let swap_path = tmp.path().join("swappable-dir");
    let moved_orig = tmp.path().join("moved-orig-dir");
    let attacker_dir = tmp.path().join("attacker-dir");
    std::fs::create_dir(&swap_path).unwrap();
    std::fs::write(token_path(&swap_path), "genuine-token\n").unwrap();
    std::fs::set_permissions(&swap_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(
        token_path(&swap_path),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();

    std::fs::create_dir(&attacker_dir).unwrap();
    let victim2 = tmp.path().join("victim-2");
    std::fs::write(&victim2, "forged-token\n").unwrap();
    std::fs::set_permissions(&victim2, std::fs::Permissions::from_mode(0o644)).unwrap();
    symlink(&victim2, token_path(&attacker_dir)).unwrap();

    let uid = current_uid();
    let verified_dir_fd = open_and_verify_dir_for_uid(&swap_path, uid).unwrap();

    // 検証済みディレクトリを退避して攻撃者ディレクトリへ差し替える
    std::fs::rename(&swap_path, &moved_orig).unwrap();
    std::fs::rename(&attacker_dir, &swap_path).unwrap();

    let loaded =
        verify_and_read_token_file_in_dir(&verified_dir_fd, &token_path(&swap_path), uid).unwrap();
    assert_eq!(loaded.as_str(), "genuine-token");
    assert_eq!(
        std::fs::metadata(token_path(&moved_orig))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&victim2).unwrap().permissions().mode() & 0o7777,
        0o644
    );
}

// -------------------------------------------------------------------------
// conn.resync・再送の重複抑止・chunk の貯め（#5）
// -------------------------------------------------------------------------

/// hello → welcome → 初期 host.status まで済ませたクライアントを返す。
async fn connect_authenticated(srv: &TestServer, hello_id: &str) -> WsClient {
    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope(hello_id, PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    let welcome = recv_client_envelope(&mut ws).await;
    assert_eq!(welcome.kind, "conn.welcome");
    let status = recv_client_envelope(&mut ws).await;
    assert_eq!(status.kind, "host.status");
    ws
}

fn resync_envelope(id: &str, last_seq: u64) -> Envelope {
    let data = serde_json::to_value(ConnResync { last_seq }).unwrap();
    Envelope {
        v: PROTOCOL_VERSION,
        id: id.to_string(),
        kind: "conn.resync".to_string(),
        r#ref: None,
        seq: None,
        data,
        error: None,
    }
}

fn shell_chunk_envelope(run_id: &str, body: &str) -> Envelope {
    let data = serde_json::json!({ "sessionId": "s-1", "runId": run_id, "data": body });
    Envelope {
        v: PROTOCOL_VERSION,
        id: "h-000001".to_string(),
        kind: "shell.chunk".to_string(),
        r#ref: None,
        seq: None,
        data,
        error: None,
    }
}

/// しばらく待ってもこれ以上メッセージが届かないことを確かめる。
async fn expect_no_more_messages(ws: &mut WsClient) {
    let incoming = tokio::time::timeout(Duration::from_millis(400), async {
        loop {
            match ws.next().await {
                None | Some(Err(_)) | Some(Ok(ClientMessage::Close(_))) => return,
                Some(Ok(ClientMessage::Ping(_) | ClientMessage::Pong(_))) => continue,
                Some(Ok(other)) => {
                    panic!("これ以上メッセージが無いはずでしたが届きました: {other:?}")
                }
            }
        }
    })
    .await;
    assert!(
        incoming.is_err(),
        "これ以上メッセージが無いはずでしたが届きました"
    );
}

#[tokio::test]
async fn ws_resync_replays_missed_events_then_completion() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;

    // 切断中に ★ イベントが 3 件起きたことにする
    let now = now_epoch_ms();
    for i in 1..=3u64 {
        srv.store
            .append_journal(
                "repo.changed".to_string(),
                serde_json::json!({ "change": i }),
                now,
            )
            .await
            .unwrap();
    }

    let mut ws = connect_authenticated(&srv, "c-000100").await;
    send_client_envelope(&mut ws, &resync_envelope("c-000101", 0)).await;

    // 元の type・seq・data のまま昇順に届く
    for i in 1..=3u64 {
        let env = recv_client_envelope(&mut ws).await;
        assert_eq!(env.kind, "repo.changed");
        assert_eq!(env.seq, Some(i));
        assert_eq!(env.data, serde_json::json!({ "change": i }));
        assert!(env.r#ref.is_none());
    }

    // 最後に完了の応答
    let done = recv_client_envelope(&mut ws).await;
    assert_eq!(done.kind, "conn.resync");
    assert_eq!(done.r#ref.as_deref(), Some("c-000101"));
    assert!(done.error.is_none());
    assert!(done.seq.is_none());

    // もう一度最新の lastSeq で送ると、再送は無く完了の応答だけ
    send_client_envelope(&mut ws, &resync_envelope("c-000102", 3)).await;
    let done2 = recv_client_envelope(&mut ws).await;
    assert_eq!(done2.kind, "conn.resync");
    assert_eq!(done2.r#ref.as_deref(), Some("c-000102"));
    expect_no_more_messages(&mut ws).await;
}

#[tokio::test]
async fn ws_resync_replays_missed_events_and_active_run_chunks_in_order() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;

    // 切断中に：★ イベント → 実行中 r-1 の chunk 3 件 → 別の ★ イベント、の順で起きる
    srv.state
        .journal_event("repo.changed", serde_json::json!({ "change": 1 }))
        .await
        .unwrap();
    for i in 1..=3 {
        let delivered = srv
            .state
            .send_chunk("r-1", shell_chunk_envelope("r-1", &format!("chunk-{i}")))
            .await;
        assert!(
            !delivered,
            "クライアント未接続なので chunk は貯めにだけ入るはず"
        );
    }
    srv.state
        .journal_event("file.changed", serde_json::json!({ "path": "src/main.rs" }))
        .await
        .unwrap();

    // 再接続して lastSeq=0 で再同期
    let mut ws = connect_authenticated(&srv, "c-000110").await;
    send_client_envelope(&mut ws, &resync_envelope("c-000111", 0)).await;

    let event1 = recv_client_envelope(&mut ws).await;
    assert_eq!(event1.kind, "repo.changed");
    assert_eq!(event1.seq, Some(1));
    let event2 = recv_client_envelope(&mut ws).await;
    assert_eq!(event2.kind, "file.changed");
    assert_eq!(event2.seq, Some(2));

    // 完了の応答のあとに、実行中 chunk の続きがまとめて届く
    let done = recv_client_envelope(&mut ws).await;
    assert_eq!(done.kind, "conn.resync");
    assert_eq!(done.r#ref.as_deref(), Some("c-000111"));
    for i in 1..=3 {
        let chunk = recv_client_envelope(&mut ws).await;
        assert_eq!(chunk.kind, "shell.chunk");
        assert_eq!(chunk.data["runId"], serde_json::json!("r-1"));
        assert_eq!(chunk.data["data"], serde_json::json!(format!("chunk-{i}")));
    }
    expect_no_more_messages(&mut ws).await;
}

#[tokio::test]
async fn ws_resync_returns_seq_too_old_for_expired_or_future_last_seq() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;

    // 保持期間（7 日）より前のイベント 2 件。再同期時の掃除で消える
    let now = now_epoch_ms();
    let expired = now - 8 * 24 * 60 * 60 * 1000;
    for _ in 0..2 {
        srv.store
            .append_journal("repo.changed".to_string(), serde_json::json!({}), expired)
            .await
            .unwrap();
    }

    let mut ws = connect_authenticated(&srv, "c-000200").await;

    // 起点がジャーナルより古ければ SEQ_TOO_OLD
    send_client_envelope(&mut ws, &resync_envelope("c-000201", 0)).await;
    let err = recv_client_envelope(&mut ws).await;
    assert_eq!(err.kind, "conn.resync");
    assert_eq!(err.r#ref.as_deref(), Some("c-000201"));
    assert_eq!(err.error.expect("エラーのはず").code, ErrorCode::SeqTooOld);

    // 未来の lastSeq も SEQ_TOO_OLD
    send_client_envelope(&mut ws, &resync_envelope("c-000202", 99)).await;
    let err2 = recv_client_envelope(&mut ws).await;
    assert_eq!(err2.kind, "conn.resync");
    assert_eq!(err2.r#ref.as_deref(), Some("c-000202"));
    assert_eq!(err2.error.expect("エラーのはず").code, ErrorCode::SeqTooOld);
}

#[tokio::test]
async fn ws_resync_with_invalid_data_returns_invalid_param() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_authenticated(&srv, "c-000300").await;

    let invalid = Envelope {
        v: PROTOCOL_VERSION,
        id: "c-000301".to_string(),
        kind: "conn.resync".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::json!({}),
        error: None,
    };
    send_client_envelope(&mut ws, &invalid).await;

    let err = recv_client_envelope(&mut ws).await;
    assert_eq!(err.kind, "conn.resync");
    assert_eq!(err.r#ref.as_deref(), Some("c-000301"));
    assert_eq!(
        err.error.expect("エラーのはず").code,
        ErrorCode::InvalidParam
    );
    expect_no_more_messages(&mut ws).await;
}

#[tokio::test]
async fn ws_resync_never_duplicates_live_delivered_events() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_authenticated(&srv, "c-000400").await;

    // クライアントが conn.resync を送った直後に ★ イベントがライブで発生した状況。
    // 再送とライブ送信のどちらが先に処理されても、クライアントには 1 回だけ届くはず
    send_client_envelope(&mut ws, &resync_envelope("c-000401", 0)).await;
    srv.state
        .journal_event("repo.changed", serde_json::json!({ "change": 1 }))
        .await
        .unwrap();

    // 順序はどちらでも良い：再送が先なら再送で、ライブ送信が先ならライブで届き、
    // もう片方は重複として捨てられる
    let mut event_count = 0usize;
    let mut done_count = 0usize;
    for _ in 0..8 {
        if event_count >= 1 && done_count >= 1 {
            break;
        }
        let env = recv_client_envelope(&mut ws).await;
        match env.kind.as_str() {
            "repo.changed" => {
                assert_eq!(env.seq, Some(1));
                event_count += 1;
            }
            "conn.resync" => {
                assert_eq!(env.r#ref.as_deref(), Some("c-000401"));
                assert!(env.error.is_none());
                done_count += 1;
            }
            other => panic!("想定外のメッセージが届きました: {other}"),
        }
    }
    assert_eq!(event_count, 1, "★イベントは 1 回だけ届くはず");
    assert_eq!(done_count, 1, "完了の応答は 1 回だけ届くはず");
    expect_no_more_messages(&mut ws).await;
}

#[tokio::test]
async fn ws_run_end_discards_chunk_buffer_and_resync_skips_finished_runs() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_authenticated(&srv, "c-000500").await;

    // 実行 r-1 の chunk 2 件をライブで送り、chat.done で締める
    for i in 1..=2 {
        let delivered = srv
            .state
            .send_chunk("r-1", shell_chunk_envelope("r-1", &format!("chunk-{i}")))
            .await;
        assert!(
            delivered,
            "クライアント接続中なので chunk はライブで送られるはず"
        );
    }
    srv.state
        .journal_event(
            "chat.done",
            serde_json::json!({
                "sessionId": "s-1", "runId": "r-1", "status": "completed",
                "error": null, "usage": null, "truncated": false
            }),
        )
        .await
        .unwrap();
    srv.state.finish_run("r-1");

    // chunk 2 件 → chat.done の順に届く
    for i in 1..=2 {
        let chunk = recv_client_envelope(&mut ws).await;
        assert_eq!(chunk.kind, "shell.chunk");
        assert_eq!(chunk.data["data"], serde_json::json!(format!("chunk-{i}")));
    }
    let done_env = recv_client_envelope(&mut ws).await;
    assert_eq!(done_env.kind, "chat.done");
    assert_eq!(done_env.seq, Some(1));

    // 再同期しても、すでに受け取った chat.done は再送されず、
    // 終わった run の chunk も送られず、完了の応答だけが届く
    send_client_envelope(&mut ws, &resync_envelope("c-000501", 0)).await;
    let resync_done = recv_client_envelope(&mut ws).await;
    assert_eq!(resync_done.kind, "conn.resync");
    assert_eq!(resync_done.r#ref.as_deref(), Some("c-000501"));
    expect_no_more_messages(&mut ws).await;
}

#[tokio::test]
async fn chunk_buffer_cap_keeps_last_10mb_and_marks_truncated() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;

    // 接続なしのまま 0.5MB の chunk を 24 件（合計 12MB 超）貯める
    let body = "x".repeat(512 * 1024);
    for i in 0..24 {
        srv.state
            .send_chunk("r-1", shell_chunk_envelope("r-1", &format!("{i}:{body}")))
            .await;
    }
    // 上限を超えたので古い分が捨てられている
    assert!(srv.state.run_chunks_truncated("r-1"));

    let buffers = srv.state.snapshot_chunk_buffers();
    let entries = buffers.get("r-1").expect("実行 r-1 の貯めがあるはず");

    // 末尾 10MB 分だけが残る：件数は減り、通し番号は昇順のまま
    assert!(
        entries.len() < 24,
        "上限を超えたので古い分が捨てられているはず"
    );
    assert!(entries.len() > 12, "末尾 10MB 分は残っているはず");
    let total: usize = entries.iter().map(|e| e.bytes).sum();
    assert!(total <= 10 * 1024 * 1024);

    // 残った先頭は捨てた分の直後で、末尾は最新の chunk のまま
    let first = entries.first().unwrap().envelope.data["data"]
        .as_str()
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let last = entries.last().unwrap().envelope.data["data"]
        .as_str()
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert_eq!(first, 24 - entries.len());
    assert_eq!(last, 23);

    // 1 件だけの run では truncated にならない
    srv.state
        .send_chunk("r-2", shell_chunk_envelope("r-2", "small"))
        .await;
    assert!(!srv.state.run_chunks_truncated("r-2"));
}

#[tokio::test]
async fn ws_resync_replays_missed_events_even_after_newer_live_event() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let now = now_epoch_ms();
    // クライアントは seq 2 まで受け取り済み
    for i in 1..=2u64 {
        srv.store
            .append_journal(
                "repo.changed".to_string(),
                serde_json::json!({ "change": i }),
                now,
            )
            .await
            .unwrap();
    }
    let mut ws = connect_authenticated(&srv, "c-000600").await;

    // 切断中に起きて送られていない seq 3・4
    for i in 3..=4u64 {
        srv.store
            .append_journal(
                "repo.changed".to_string(),
                serde_json::json!({ "change": i }),
                now,
            )
            .await
            .unwrap();
    }
    // welcome の後・resync の前に seq 5 がライブで届く
    srv.state
        .journal_event("repo.changed", serde_json::json!({ "change": 5 }))
        .await
        .unwrap();
    let live = recv_client_envelope(&mut ws).await;
    assert_eq!(live.seq, Some(5));

    // lastSeq=2 で再同期すると、ライブで届いた 5 を除いた 3・4 が再送される
    send_client_envelope(&mut ws, &resync_envelope("c-000601", 2)).await;
    for i in 3..=4u64 {
        let env = recv_client_envelope(&mut ws).await;
        assert_eq!(env.kind, "repo.changed");
        assert_eq!(env.seq, Some(i), "取りこぼした seq が再送されるはず");
    }
    let done = recv_client_envelope(&mut ws).await;
    assert_eq!(done.kind, "conn.resync");
    assert_eq!(done.r#ref.as_deref(), Some("c-000601"));
    expect_no_more_messages(&mut ws).await;

    // 再同期の後のライブ送信は通常どおり届く
    srv.state
        .journal_event("repo.changed", serde_json::json!({ "change": 6 }))
        .await
        .unwrap();
    assert_eq!(recv_client_envelope(&mut ws).await.seq, Some(6));
}

#[tokio::test]
async fn concurrent_journal_events_arrive_in_seq_order_without_loss() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_authenticated(&srv, "c-000700").await;

    const N: u64 = 40;
    let mut tasks = Vec::new();
    for i in 0..N {
        let sender = srv.state.sender();
        tasks.push(tokio::spawn(async move {
            sender
                .journal_event("repo.changed", serde_json::json!({ "change": i }))
                .await
                .unwrap()
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }

    // 並行に呼んでも seq の昇順に、1 件も捨てられずに届く
    for expected in 1..=N {
        let env = recv_client_envelope(&mut ws).await;
        assert_eq!(env.kind, "repo.changed");
        assert_eq!(env.seq, Some(expected));
    }
    expect_no_more_messages(&mut ws).await;
}

#[tokio::test]
async fn chunk_buffer_total_cap_evicts_oldest_run_first() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let inner = &srv.state.inner;
    let one = |run: &str, i: usize| {
        Arc::new(shell_chunk_envelope(
            run,
            &format!("{i}:{}", "x".repeat(1000)),
        ))
    };
    let size = serde_json::to_string(&*one("r-a", 0)).unwrap().len();

    // 実行ごとの上限は大きく、全体の上限は 6 件ぶん
    let total_cap = size * 6;
    for i in 0..4 {
        inner.buffer_chunk_with_limits("r-a", one("r-a", i), usize::MAX, total_cap);
    }
    for i in 0..4 {
        inner.buffer_chunk_with_limits("r-b", one("r-b", i), usize::MAX, total_cap);
    }

    // 合計 8 件 → 古い実行 r-a の先頭 2 件が捨てられる
    let buffers = srv.state.snapshot_chunk_buffers();
    assert_eq!(buffers["r-a"].len(), 2);
    assert_eq!(buffers["r-a"][0].index, 2);
    assert_eq!(buffers["r-b"].len(), 4);
    assert!(srv.state.run_chunks_truncated("r-a"));
    assert!(!srv.state.run_chunks_truncated("r-b"));
    {
        let guard = inner.chunk_buffers.lock().unwrap();
        assert!(guard.total_bytes <= total_cap);
        let sum: usize = guard.runs.values().map(|b| b.total_bytes).sum();
        assert_eq!(guard.total_bytes, sum);
    }

    // finish_run で合計も減る
    srv.state.finish_run("r-a");
    let guard = inner.chunk_buffers.lock().unwrap();
    assert_eq!(guard.total_bytes, size * 4);
}

#[tokio::test]
async fn run_guard_discards_chunk_buffer_on_drop() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    {
        let guard = srv.state.run_guard("r-1");
        assert_eq!(guard.run_id(), "r-1");
        srv.state
            .send_chunk("r-1", shell_chunk_envelope("r-1", "a"))
            .await;
        assert!(srv.state.snapshot_chunk_buffers().contains_key("r-1"));
    }
    assert!(!srv.state.snapshot_chunk_buffers().contains_key("r-1"));
    assert_eq!(srv.state.inner.chunk_buffers.lock().unwrap().total_bytes, 0);
}

#[tokio::test]
async fn ws_rejects_connections_over_pending_auth_limit() {
    let config = GatewayConfig {
        max_pending_auth: 1,
        ..GatewayConfig::default()
    };
    let srv = TestServer::start(config, Arc::new(DefaultHostInfo)).await;

    // 1 本目は conn.hello を送らずに枠を占有する
    let _first = connect_ws(&srv.ws_url(), None).await.unwrap();
    // 2 本目は認証前の上限を超えるので断られる
    assert!(connect_ws(&srv.ws_url(), None).await.is_err());
}

#[tokio::test]
async fn ws_rejects_oversized_message() {
    let srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    let big = "x".repeat(super::config::MAX_MESSAGE_SIZE + 1);
    let _ = ws.send(ClientMessage::Text(big.into())).await;
    assert_ws_closed(&mut ws).await;
}

#[tokio::test]
async fn ws_accepts_single_frame_as_large_as_file_limit() {
    // file.save は 2MB までのファイル内容を 1 フレームで送る。フレーム上限がメッセージ上限より
    // 小さいと、届く前に切断されて保存できない（#22 の実機確認で発生）
    let mut srv = TestServer::start(GatewayConfig::default(), Arc::new(DefaultHostInfo)).await;
    let mut ws = connect_ws(&srv.ws_url(), None).await.unwrap();
    send_client_envelope(
        &mut ws,
        &hello_envelope("c-000001", PROTOCOL_VERSION, srv.token.as_str()),
    )
    .await;
    let welcome = recv_client_envelope(&mut ws).await;
    assert_eq!(welcome.kind, "conn.welcome");
    let status = recv_client_envelope(&mut ws).await;
    assert_eq!(status.kind, "host.status");

    // 改行・タブ・引用符・バックスラッシュは通常のテキストでも JSON で拡大する。
    let content = "\n\t\"\\".repeat(crate::filesvc::MAX_FILE_SIZE as usize / 4);
    let save = Envelope {
        v: PROTOCOL_VERSION,
        id: "c-000002".to_string(),
        kind: "file.save".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::json!({ "sessionId": "s", "path": "big.txt", "baseRev": "", "content": content }),
        error: None,
    };
    assert!(serde_json::to_vec(&save).unwrap().len() > 4 * 1024 * 1024);
    send_client_envelope(&mut ws, &save).await;

    let received = tokio::time::timeout(Duration::from_secs(10), srv.inbound_rx.recv())
        .await
        .expect("2MB の file.save が届く前にタイムアウトしました（フレーム上限で切られた）")
        .expect("inbound チャネルが閉じています");
    assert_eq!(received.kind, "file.save");
    assert_eq!(received.data["content"].as_str().unwrap(), content);
}

#[test]
fn limit_kind_truncates_to_128_chars() {
    let mut env = Envelope {
        v: PROTOCOL_VERSION,
        id: "c-1".to_string(),
        kind: "あ".repeat(300),
        r#ref: None,
        seq: None,
        data: serde_json::Value::Null,
        error: None,
    };
    super::ws::limit_kind(&mut env);
    assert_eq!(env.kind.chars().count(), 128);
}
