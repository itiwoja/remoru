use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use remoru_protocol::chat::{
    AiModel, ChatDone, ChatSend, ChatStatus, HarnessStatus, ShellExec, ShellExit,
};
use remoru_protocol::conn::{ClientOs, ConnHello, ConnResync};
use remoru_protocol::file::{
    EntryKind, FileChanged, FileEntry, FileList, FileListResponse, FileRead, FileReadResponse,
    FileSave,
};
use remoru_protocol::repo::RepoStatus;
use remoru_protocol::{Envelope, ErrorCode, ErrorDetails, HarnessKind, PROTOCOL_VERSION, Part};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

use crate::gateway::config::{GatewayConfig, WS_PATH};
use crate::gateway::token::{PairingToken, load_or_create_token};
use crate::gateway::web::TestAssets;
use crate::gateway::{GatewayState, router};
use crate::gitops::GitOps;
use crate::harness::{
    AbortSignal, Harness, HarnessError, Run, RunDone, RunEvent, RunRequest, SigninBeginOutcome,
    abort_channel,
};
use crate::id::new_ulid;
use crate::session::{build_dispatcher, build_dispatcher_with_harnesses};
use crate::store::handle::StoreHandle;
use crate::store::model::RepoRecord;

use super::{
    ATOMIC_TMP_PREFIX, FileError, FileService, FileWatchManager, MAX_FILE_SIZE, SaveHooks,
    read_blocking_with_hook, save_blocking_with_hooks, sha256_hex,
};

type WsClient =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct TestEnv {
    _root: TempDir,
    outside_dir: PathBuf,
    worktree_dir: PathBuf,
    session_id: String,
    _store: StoreHandle,
    svc: FileService,
}

impl TestEnv {
    async fn new() -> Self {
        let root = TempDir::new().unwrap();
        let data_dir = root.path().join("data");
        let worktree_dir = root.path().join("worktree");
        let outside_dir = root.path().join("outside");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&worktree_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let store = StoreHandle::open(data_dir.join("remoru.redb"))
            .await
            .unwrap();
        let repo_id = new_ulid();
        let session_id = new_ulid();
        store
            .put_repo(
                repo_id.clone(),
                RepoRecord {
                    name: "demo".to_string(),
                    remote_url: "https://example.com/demo.git".to_string(),
                    path: worktree_dir.to_string_lossy().to_string(),
                    default_harness: HarnessKind::Pi,
                    clone_state: RepoStatus::Ready,
                    created_at: 1,
                },
            )
            .await
            .unwrap();
        store
            .create_worktree_with_session(
                repo_id,
                "main".to_string(),
                session_id.clone(),
                worktree_dir.to_string_lossy().to_string(),
                1,
            )
            .await
            .unwrap();

        let watcher = Arc::new(FileWatchManager::new());
        let svc = FileService::new(store.clone(), watcher);
        Self {
            _root: root,
            outside_dir,
            worktree_dir,
            session_id,
            _store: store,
            svc,
        }
    }
}

struct WsFileHarness {
    _root: TempDir,
    worktree_dir: PathBuf,
    session_id: String,
    store: StoreHandle,
    addr: std::net::SocketAddr,
    token: PairingToken,
    ws: WsClient,
    req_seq: AtomicU64,
    server_handle: tokio::task::JoinHandle<()>,
    dispatcher_handle: tokio::task::JoinHandle<()>,
}

impl WsFileHarness {
    async fn start() -> Self {
        Self::start_with_harnesses(None).await
    }

    async fn start_with_harnesses(harnesses: Option<Vec<Arc<dyn Harness>>>) -> Self {
        let root = TempDir::new().unwrap();
        let data_dir = root.path().join("data");
        let worktree_dir = root.path().join("worktree");
        let repos_root = root.path().join("repos");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&worktree_dir).unwrap();
        fs::create_dir_all(&repos_root).unwrap();

        let store = StoreHandle::open(data_dir.join("remoru.redb"))
            .await
            .unwrap();
        let token = load_or_create_token(&data_dir).unwrap();
        let (gateway, inbound_rx) =
            GatewayState::with_default_info(store.clone(), token.clone(), GatewayConfig::default());

        let repo_id = new_ulid();
        let session_id = new_ulid();
        store
            .put_repo(
                repo_id.clone(),
                RepoRecord {
                    name: "demo".to_string(),
                    remote_url: "https://example.com/demo.git".to_string(),
                    path: worktree_dir.to_string_lossy().to_string(),
                    default_harness: HarnessKind::Pi,
                    clone_state: RepoStatus::Ready,
                    created_at: 1,
                },
            )
            .await
            .unwrap();
        store
            .create_worktree_with_session(
                repo_id,
                "main".to_string(),
                session_id.clone(),
                worktree_dir.to_string_lossy().to_string(),
                1,
            )
            .await
            .unwrap();

        let dispatcher = match harnesses {
            Some(list) => {
                let gitops = Arc::new(GitOps::with_repos_root(store.clone(), repos_root));
                build_dispatcher_with_harnesses(store.clone(), gateway.sender(), gitops, list)
            }
            None => build_dispatcher(store.clone(), gateway.sender()),
        };
        let dispatcher_handle = tokio::spawn(dispatcher.run(inbound_rx));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(gateway, Arc::new(TestAssets));
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let ws = connect_and_hello(addr, &token).await;
        Self {
            _root: root,
            worktree_dir,
            session_id,
            store,
            addr,
            token,
            ws,
            req_seq: AtomicU64::new(1),
            server_handle,
            dispatcher_handle,
        }
    }

    async fn send_req(&mut self, kind: &str, data: serde_json::Value) -> String {
        let id = format!("c-{:06}", self.req_seq.fetch_add(1, Ordering::Relaxed));
        let env = Envelope {
            v: PROTOCOL_VERSION,
            id: id.clone(),
            kind: kind.to_string(),
            r#ref: None,
            seq: None,
            data,
            error: None,
        };
        self.ws
            .send(ClientMessage::Text(
                serde_json::to_string(&env).unwrap().into(),
            ))
            .await
            .unwrap();
        id
    }

    async fn recv_matching(
        &mut self,
        wait: Duration,
        pred: impl Fn(&Envelope) -> bool,
    ) -> Envelope {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !rem.is_zero(),
                "期待するメッセージが期限内に届きませんでした"
            );
            let env = recv_envelope(&mut self.ws, rem).await;
            if pred(&env) {
                return env;
            }
        }
    }

    async fn request(&mut self, kind: &str, data: serde_json::Value) -> Envelope {
        let id = self.send_req(kind, data).await;
        self.recv_matching(Duration::from_secs(5), |e| {
            e.r#ref.as_deref() == Some(id.as_str())
        })
        .await
    }

    async fn disconnect(&mut self) {
        let _ = self.ws.close(None).await;
    }

    async fn reconnect(&mut self) {
        self.ws = connect_and_hello(self.addr, &self.token).await;
    }
}

impl Drop for WsFileHarness {
    fn drop(&mut self) {
        self.server_handle.abort();
        self.dispatcher_handle.abort();
    }
}

async fn connect_and_hello(addr: std::net::SocketAddr, token: &PairingToken) -> WsClient {
    let url = format!("ws://{addr}{WS_PATH}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let hello = Envelope {
        v: PROTOCOL_VERSION,
        id: "c-hello".to_string(),
        kind: "conn.hello".to_string(),
        r#ref: None,
        seq: None,
        data: serde_json::to_value(ConnHello {
            token: token.as_str().to_string(),
            client_version: "0.1.0".to_string(),
            client_os: ClientOs::Web,
            user_agent: None,
        })
        .unwrap(),
        error: None,
    };
    ws.send(ClientMessage::Text(
        serde_json::to_string(&hello).unwrap().into(),
    ))
    .await
    .unwrap();
    let welcome = recv_envelope(&mut ws, Duration::from_secs(5)).await;
    assert_eq!(welcome.kind, "conn.welcome");
    let status = recv_envelope(&mut ws, Duration::from_secs(5)).await;
    assert_eq!(status.kind, "host.status");
    ws
}

async fn recv_envelope(ws: &mut WsClient, wait: Duration) -> Envelope {
    let frame = timeout(wait, ws.next())
        .await
        .expect("WS 受信タイムアウト")
        .expect("WS ストリーム終了")
        .expect("WS 受信エラー");
    match frame {
        ClientMessage::Text(text) => serde_json::from_str(&text).unwrap(),
        other => panic!("想定外のフレーム: {other:?}"),
    }
}

/// ワークツリー内にファイルを書き換えるテスト用フェイクハーネス。
struct FileEditingFakeHarness {
    edits: Mutex<VecDeque<Vec<(String, String)>>>,
}

impl FileEditingFakeHarness {
    fn new(edits: Vec<(String, String)>) -> Arc<Self> {
        let mut q = VecDeque::new();
        q.push_back(edits);
        Arc::new(Self {
            edits: Mutex::new(q),
        })
    }
}

#[async_trait]
impl Harness for FileEditingFakeHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Pi
    }

    async fn models(&self) -> Result<Vec<AiModel>, HarnessError> {
        Ok(vec![AiModel {
            id: "test/model".to_string(),
            efforts: vec![],
            default_effort: None,
        }])
    }

    async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError> {
        Ok(vec![HarnessStatus {
            harness: HarnessKind::Pi,
            provider: Some("anthropic".to_string()),
            signed_in: true,
        }])
    }

    async fn signin_begin(
        &self,
        _provider: Option<&str>,
        _abort: AbortSignal,
    ) -> Result<SigninBeginOutcome, HarnessError> {
        Ok(SigninBeginOutcome::AlreadySignedIn)
    }

    async fn signin_token(
        &self,
        _provider: Option<&str>,
        _token: &str,
    ) -> Result<(), HarnessError> {
        Ok(())
    }

    async fn start(&self, req: RunRequest) -> Result<Run, HarnessError> {
        let edits = self.edits.lock().unwrap().pop_front().unwrap_or_default();
        let cwd = req.cwd;
        let (tx, rx) = mpsc::channel(16);
        let (abort_handle, _abort_signal) = abort_channel();
        tokio::spawn(async move {
            for (rel, body) in edits {
                let target = cwd.join(&rel);
                if let Some(parent) = target.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&target, body);
            }
            let _ = tx
                .send(RunEvent::Part(Part::Text {
                    text: "edited".to_string(),
                }))
                .await;
            let _ = tx
                .send(RunEvent::Done(RunDone {
                    status: ChatStatus::Completed,
                    error: None,
                    usage: None,
                }))
                .await;
        });
        Ok(Run::new(rx, abort_handle))
    }
}

// =========================================================================
// file.list のテスト
// =========================================================================

#[tokio::test]
async fn file_list_returns_single_level_sorted_and_excludes_git() {
    let env = TestEnv::new().await;
    fs::create_dir_all(env.worktree_dir.join(".git/objects")).unwrap();
    fs::write(env.worktree_dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(env.worktree_dir.join("src/nested")).unwrap();
    fs::write(env.worktree_dir.join("src/main.rs"), "fn main() {}").unwrap();
    fs::write(env.worktree_dir.join("src/nested/deep.rs"), "// deep").unwrap();
    fs::create_dir_all(env.worktree_dir.join("docs")).unwrap();
    fs::write(env.worktree_dir.join("README.md"), "# demo").unwrap();
    fs::write(env.worktree_dir.join(".gitignore"), "target/\n").unwrap();

    // ルート（"" と "." の両方で 1 階層だけ返り、dir 先頭・昇順・.git 除外）
    for root_path in ["", "."] {
        let res = env
            .svc
            .list(FileList {
                session_id: env.session_id.clone(),
                path: root_path.to_string(),
            })
            .await
            .unwrap();
        assert_eq!(
            res.entries,
            vec![
                FileEntry {
                    name: "docs".to_string(),
                    kind: EntryKind::Dir,
                },
                FileEntry {
                    name: "src".to_string(),
                    kind: EntryKind::Dir,
                },
                FileEntry {
                    name: ".gitignore".to_string(),
                    kind: EntryKind::File,
                },
                FileEntry {
                    name: "README.md".to_string(),
                    kind: EntryKind::File,
                },
            ]
        );
    }

    // 1 階層下（src の直下のみ、nested/deep.rs は含まない）
    let sub = env
        .svc
        .list(FileList {
            session_id: env.session_id.clone(),
            path: "src".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(
        sub.entries,
        vec![
            FileEntry {
                name: "nested".to_string(),
                kind: EntryKind::Dir,
            },
            FileEntry {
                name: "main.rs".to_string(),
                kind: EntryKind::File,
            },
        ]
    );

    // 存在しないディレクトリは NOT_FOUND
    let err = env
        .svc
        .list(FileList {
            session_id: env.session_id.clone(),
            path: "missing_dir".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    // ファイルを指定したら INVALID_PARAM
    let err = env
        .svc
        .list(FileList {
            session_id: env.session_id.clone(),
            path: "README.md".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidParam);

    // 存在しないセッションは NOT_FOUND
    let err = env
        .svc
        .list(FileList {
            session_id: "unknown-session".to_string(),
            path: "".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

// =========================================================================
// file.read のテスト（UTF-8・SHA-256・2MB境界・バイナリ）
// =========================================================================

#[tokio::test]
async fn file_read_text_utf8_empty_and_sha256_rev() {
    let env = TestEnv::new().await;
    fs::create_dir_all(env.worktree_dir.join("src")).unwrap();
    let content = "こんにちは、世界\nfn main() {}\n";
    fs::write(env.worktree_dir.join("src/main.rs"), content).unwrap();
    fs::write(env.worktree_dir.join("empty.txt"), "").unwrap();

    let res = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "./src/main.rs".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(res.path, "src/main.rs");
    assert_eq!(res.content, content);
    assert_eq!(res.rev, sha256_hex(content.as_bytes()));
    assert_eq!(res.rev.len(), 64);

    // 空ファイルの SHA-256 は既知値と一致する
    let empty = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "empty.txt".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(empty.content, "");
    assert_eq!(
        empty.rev,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );

    // ディレクトリ・空パスは INVALID_PARAM
    let dir_err = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "src".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(dir_err.code(), ErrorCode::InvalidParam);

    let root_err = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(root_err.code(), ErrorCode::InvalidParam);

    // 存在しないファイルは NOT_FOUND
    let nf = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "src/missing.rs".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(nf.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn file_read_enforces_2mb_limit_and_rejects_binary() {
    let env = TestEnv::new().await;

    // ちょうど 2MB は読める
    let exact_2mb = vec![b'a'; MAX_FILE_SIZE as usize];
    fs::write(env.worktree_dir.join("exact_2mb.txt"), &exact_2mb).unwrap();
    let ok = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "exact_2mb.txt".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(ok.content.len(), MAX_FILE_SIZE as usize);
    assert_eq!(ok.rev, sha256_hex(&exact_2mb));

    // 2MB + 1 バイトは INVALID_PARAM
    let over_2mb = vec![b'a'; (MAX_FILE_SIZE as usize) + 1];
    fs::write(env.worktree_dir.join("over_2mb.txt"), &over_2mb).unwrap();
    let err = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "over_2mb.txt".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidParam);

    // NUL バイトを含むファイルは INVALID_PARAM
    fs::write(env.worktree_dir.join("nul.bin"), b"hello\0world").unwrap();
    let nul_err = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "nul.bin".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(nul_err.code(), ErrorCode::InvalidParam);

    // 不正 UTF-8 バイト列（PNG ヘッダ等）は INVALID_PARAM
    fs::write(
        env.worktree_dir.join("img.png"),
        [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0xFF, 0xFE],
    )
    .unwrap();
    let utf8_err = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "img.png".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(utf8_err.code(), ErrorCode::InvalidParam);
}

// =========================================================================
// file.save と衝突（FILE_CONFLICT）のテスト
// =========================================================================

#[tokio::test]
async fn file_save_succeeds_detects_conflict_and_preserves_permissions() {
    let env = TestEnv::new().await;
    let file_path = env.worktree_dir.join("script.sh");
    fs::write(&file_path, "#!/bin/sh\necho v1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let first = env
        .svc
        .read(FileRead {
            session_id: env.session_id.clone(),
            path: "script.sh".to_string(),
        })
        .await
        .unwrap();

    // baseRev 一致で保存成功
    let v2 = "#!/bin/sh\necho v2\n";
    env.svc
        .save(FileSave {
            session_id: env.session_id.clone(),
            path: "script.sh".to_string(),
            base_rev: first.rev.clone(),
            content: v2.to_string(),
        })
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&file_path).unwrap(), v2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "上書き保存後も実行権限を維持すること");
    }

    // 古い baseRev のまま再送すると FILE_CONFLICT（details に最新の rev と content）
    let conflict = env
        .svc
        .save(FileSave {
            session_id: env.session_id.clone(),
            path: "script.sh".to_string(),
            base_rev: first.rev.clone(),
            content: "#!/bin/sh\necho v3\n".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(conflict.code(), ErrorCode::FileConflict);
    match conflict {
        FileError::Conflict {
            current_rev,
            current_content,
        } => {
            assert_eq!(current_rev, sha256_hex(v2.as_bytes()));
            assert_eq!(current_content, v2);
            // 衝突でファイルは壊れていない
            assert_eq!(fs::read_to_string(&file_path).unwrap(), v2);

            // 取得した currentRev を baseRev に指定して上書きすれば成功
            let v3 = "#!/bin/sh\necho v3\n";
            env.svc
                .save(FileSave {
                    session_id: env.session_id.clone(),
                    path: "script.sh".to_string(),
                    base_rev: current_rev,
                    content: v3.to_string(),
                })
                .await
                .unwrap();
            assert_eq!(fs::read_to_string(&file_path).unwrap(), v3);
        }
        other => panic!("FileError::Conflict を期待: {other:?}"),
    }

    // 存在しないファイルへ非空 baseRev で保存は NOT_FOUND
    let nf = env
        .svc
        .save(FileSave {
            session_id: env.session_id.clone(),
            path: "missing.txt".to_string(),
            base_rev: "0000".to_string(),
            content: "x".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(nf.code(), ErrorCode::NotFound);

    // baseRev="" なら新規ファイル作成が可能（既存なら FILE_CONFLICT）
    env.svc
        .save(FileSave {
            session_id: env.session_id.clone(),
            path: "brand_new.txt".to_string(),
            base_rev: String::new(),
            content: "hello".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(env.worktree_dir.join("brand_new.txt")).unwrap(),
        "hello"
    );
    let exists_conflict = env
        .svc
        .save(FileSave {
            session_id: env.session_id.clone(),
            path: "brand_new.txt".to_string(),
            base_rev: String::new(),
            content: "again".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(exists_conflict.code(), ErrorCode::FileConflict);

    // 2MB 超の保存・NUL 含む保存は INVALID_PARAM
    let too_big = "x".repeat((MAX_FILE_SIZE as usize) + 1);
    let err_big = env
        .svc
        .save(FileSave {
            session_id: env.session_id.clone(),
            path: "brand_new.txt".to_string(),
            base_rev: sha256_hex(b"hello"),
            content: too_big,
        })
        .await
        .unwrap_err();
    assert_eq!(err_big.code(), ErrorCode::InvalidParam);

    let err_nul = env
        .svc
        .save(FileSave {
            session_id: env.session_id.clone(),
            path: "brand_new.txt".to_string(),
            base_rev: sha256_hex(b"hello"),
            content: "a\0b".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(err_nul.code(), ErrorCode::InvalidParam);
}

// =========================================================================
// パス逸脱（.. / 絶対パス / シンボリックリンク）拒否のテスト
// =========================================================================

#[tokio::test]
async fn path_traversal_and_outside_symlinks_are_rejected() {
    let env = TestEnv::new().await;
    let secret = env.outside_dir.join("secret.txt");
    fs::write(&secret, "top-secret").unwrap();
    fs::create_dir_all(env.worktree_dir.join("sub")).unwrap();
    fs::write(env.worktree_dir.join("inside.txt"), "safe").unwrap();

    // 1. `..` と絶対パス
    for bad_path in [
        "../outside/secret.txt",
        "sub/../../outside/secret.txt",
        "..",
        "/etc/passwd",
        secret.to_str().unwrap(),
    ] {
        let e1 = env
            .svc
            .list(FileList {
                session_id: env.session_id.clone(),
                path: bad_path.to_string(),
            })
            .await
            .unwrap_err();
        assert_eq!(e1.code(), ErrorCode::InvalidParam, "list: {bad_path}");

        let e2 = env
            .svc
            .read(FileRead {
                session_id: env.session_id.clone(),
                path: bad_path.to_string(),
            })
            .await
            .unwrap_err();
        assert_eq!(e2.code(), ErrorCode::InvalidParam, "read: {bad_path}");

        let e3 = env
            .svc
            .save(FileSave {
                session_id: env.session_id.clone(),
                path: bad_path.to_string(),
                base_rev: String::new(),
                content: "pwned".to_string(),
            })
            .await
            .unwrap_err();
        assert_eq!(e3.code(), ErrorCode::InvalidParam, "save: {bad_path}");
    }

    // 2. シンボリックリンク経由のワークツリー外アクセス
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // 外のファイルを指す絶対シンボリックリンク
        symlink(&secret, env.worktree_dir.join("evil_file")).unwrap();
        // 外のディレクトリを指す絶対シンボリックリンク
        symlink(&env.outside_dir, env.worktree_dir.join("evil_dir")).unwrap();
        // 外の存在しないファイルを指すダングリングリンク（save で外に作られないこと）
        let outside_new = env.outside_dir.join("created_via_symlink.txt");
        symlink(&outside_new, env.worktree_dir.join("dangling_evil")).unwrap();
        // 相対パスで外へ出るシンボリックリンク
        symlink(
            "../../outside/secret.txt",
            env.worktree_dir.join("sub/rel_evil"),
        )
        .unwrap();
        // 循環シンボリックリンク
        symlink("loop_b", env.worktree_dir.join("loop_a")).unwrap();
        symlink("loop_a", env.worktree_dir.join("loop_b")).unwrap();
        // ワークツリー内を指す正常なシンボリックリンク
        symlink("../inside.txt", env.worktree_dir.join("sub/ok_link")).unwrap();

        for evil in [
            "evil_file",
            "evil_dir/secret.txt",
            "evil_dir/nonexistent.txt",
            "dangling_evil",
            "sub/rel_evil",
            "loop_a",
        ] {
            let r = env
                .svc
                .read(FileRead {
                    session_id: env.session_id.clone(),
                    path: evil.to_string(),
                })
                .await
                .unwrap_err();
            assert_eq!(r.code(), ErrorCode::InvalidParam, "read symlink: {evil}");

            let s = env
                .svc
                .save(FileSave {
                    session_id: env.session_id.clone(),
                    path: evil.to_string(),
                    base_rev: String::new(),
                    content: "pwned".to_string(),
                })
                .await
                .unwrap_err();
            assert_eq!(s.code(), ErrorCode::InvalidParam, "save symlink: {evil}");
        }

        // 外のディレクトリへの list も拒否
        let l = env
            .svc
            .list(FileList {
                session_id: env.session_id.clone(),
                path: "evil_dir".to_string(),
            })
            .await
            .unwrap_err();
        assert_eq!(l.code(), ErrorCode::InvalidParam);

        // 外部ファイルが書き換えられても新規作成されてもいないこと
        assert_eq!(fs::read_to_string(&secret).unwrap(), "top-secret");
        assert!(!outside_new.exists());

        // ワークツリー内を指すシンボリックリンクは許可される
        let ok = env
            .svc
            .read(FileRead {
                session_id: env.session_id.clone(),
                path: "sub/ok_link".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(ok.content, "safe");
    }
}

// =========================================================================
// WebSocket 経由の file.list / file.read / file.save 往復テスト
// =========================================================================

#[tokio::test]
async fn ws_file_list_read_save_and_conflict_details_roundtrip() {
    let mut h = WsFileHarness::start().await;
    fs::write(h.worktree_dir.join("note.txt"), "v1").unwrap();

    // file.list
    let list_env = h
        .request(
            "file.list",
            serde_json::to_value(FileList {
                session_id: h.session_id.clone(),
                path: "".to_string(),
            })
            .unwrap(),
        )
        .await;
    assert!(list_env.error.is_none());
    let list: FileListResponse = serde_json::from_value(list_env.data).unwrap();
    assert_eq!(
        list.entries,
        vec![FileEntry {
            name: "note.txt".to_string(),
            kind: EntryKind::File,
        }]
    );

    // file.read
    let read_env = h
        .request(
            "file.read",
            serde_json::to_value(FileRead {
                session_id: h.session_id.clone(),
                path: "note.txt".to_string(),
            })
            .unwrap(),
        )
        .await;
    assert!(read_env.error.is_none());
    let read: FileReadResponse = serde_json::from_value(read_env.data).unwrap();
    assert_eq!(read.content, "v1");
    assert_eq!(read.rev, sha256_hex(b"v1"));

    // file.save（成功）
    let save_env = h
        .request(
            "file.save",
            serde_json::to_value(FileSave {
                session_id: h.session_id.clone(),
                path: "note.txt".to_string(),
                base_rev: read.rev.clone(),
                content: "v2".to_string(),
            })
            .unwrap(),
        )
        .await;
    assert!(save_env.error.is_none());

    // file.save（古い baseRev で FILE_CONFLICT + details）
    let conflict_env = h
        .request(
            "file.save",
            serde_json::to_value(FileSave {
                session_id: h.session_id.clone(),
                path: "note.txt".to_string(),
                base_rev: read.rev,
                content: "v3".to_string(),
            })
            .unwrap(),
        )
        .await;
    let err = conflict_env.error.expect("FILE_CONFLICT を返すこと");
    assert_eq!(err.code, ErrorCode::FileConflict);
    match err.details {
        Some(ErrorDetails::FileConflict(d)) => {
            assert_eq!(d.current_rev, sha256_hex(b"v2"));
            assert_eq!(d.current_content, "v2");
        }
        other => panic!("FileConflict details を期待: {other:?}"),
    }
}

#[tokio::test]
async fn ws_saves_and_reads_max_file_with_six_byte_json_escapes() {
    let mut h = WsFileHarness::start().await;
    // UTF-8 は 1 バイトずつ、JSON では \\u000b の 6 バイトずつ。
    let content = "\u{000b}".repeat(MAX_FILE_SIZE as usize);
    let save = h
        .request(
            "file.save",
            serde_json::to_value(FileSave {
                session_id: h.session_id.clone(),
                path: "max.txt".into(),
                base_rev: String::new(),
                content: content.clone(),
            })
            .unwrap(),
        )
        .await;
    assert!(save.error.is_none(), "{:?}", save.error);
    assert!(fs::read(h.worktree_dir.join("max.txt")).unwrap() == content.as_bytes());
    let read = h
        .request(
            "file.read",
            serde_json::to_value(FileRead {
                session_id: h.session_id.clone(),
                path: "max.txt".into(),
            })
            .unwrap(),
        )
        .await;
    assert!(read.error.is_none(), "{:?}", read.error);
    let read: FileReadResponse = serde_json::from_value(read.data).unwrap();
    assert!(read.content == content);
}

// =========================================================================
// notify 監視・file.changed 通知のテスト（シェル実行 & AI 実行 & 再同期）
// =========================================================================

#[tokio::test]
async fn shell_exec_batches_file_changes_into_single_journaled_event_after_exit() {
    let mut h = WsFileHarness::start().await;
    fs::create_dir_all(h.worktree_dir.join(".git")).unwrap();
    fs::write(h.worktree_dir.join("existing.txt"), "old").unwrap();
    fs::write(h.worktree_dir.join("to_delete.txt"), "bye").unwrap();

    // 複数回の書き換え・新規サブディレクトリ内作成・削除・一時ファイル作成削除・.git 書き換えを 1 回のシェルで実行
    let cmd = concat!(
        "printf 'step1' > existing.txt; ",
        "printf 'final' > existing.txt; ",
        "mkdir -p nested/sub && printf 'hello' > nested/sub/new.txt; ",
        "rm to_delete.txt; ",
        "printf 'tmp' > scratch.tmp && rm scratch.tmp; ",
        "printf 'ref' > .git/HEAD"
    );
    let req_id = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: cmd.to_string(),
            })
            .unwrap(),
        )
        .await;

    // 応答 -> shell.exit -> file.changed の順で届くこと
    let mut saw_reply = false;
    let mut saw_exit = false;
    let mut file_changed_events: Vec<Envelope> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(saw_reply && saw_exit && !file_changed_events.is_empty()) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "shell.exit と file.changed が届きませんでした"
        );
        let env = recv_envelope(&mut h.ws, rem).await;
        if env.r#ref.as_deref() == Some(req_id.as_str()) {
            assert!(env.error.is_none());
            saw_reply = true;
        } else if env.kind == "shell.exit" {
            let exit: ShellExit = serde_json::from_value(env.data).unwrap();
            assert_eq!(exit.exit_code, Some(0));
            assert!(
                file_changed_events.is_empty(),
                "file.changed は shell.exit より前に送られないこと"
            );
            saw_exit = true;
        } else if env.kind == "file.changed" {
            file_changed_events.push(env);
        }
    }

    // 追加の file.changed が重複送信されないことを少し待って確かめる
    let extra = timeout(Duration::from_millis(200), h.ws.next()).await;
    if let Ok(Some(Ok(ClientMessage::Text(txt)))) = extra {
        let env: Envelope = serde_json::from_str(&txt).unwrap();
        assert_ne!(
            env.kind, "file.changed",
            "file.changed は 1 回にまとめて送られること"
        );
    }

    assert_eq!(file_changed_events.len(), 1);
    let fc_env = &file_changed_events[0];
    assert!(
        fc_env.seq.is_some(),
        "file.changed は ★ イベントとして seq が付くこと"
    );
    let fc: FileChanged = serde_json::from_value(fc_env.data.clone()).unwrap();
    assert_eq!(fc.session_id, h.session_id);

    let map: std::collections::BTreeMap<String, String> =
        fc.changes.into_iter().map(|c| (c.path, c.rev)).collect();
    assert_eq!(
        map.get("existing.txt").map(String::as_str),
        Some(sha256_hex(b"final").as_str())
    );
    assert_eq!(
        map.get("nested/sub/new.txt").map(String::as_str),
        Some(sha256_hex(b"hello").as_str())
    );
    assert_eq!(map.get("to_delete.txt").map(String::as_str), Some(""));
    assert!(
        !map.contains_key("scratch.tmp"),
        "実行中に作って消した一時ファイルは含めないこと"
    );
    assert!(
        !map.keys().any(|k| k.starts_with(".git")),
        ".git 配下の変更は含めないこと"
    );

    // ジャーナルにも記録されていること
    let journal = h.store.list_journal().await.unwrap();
    assert!(
        journal
            .iter()
            .any(|j| j.seq == fc_env.seq.unwrap() && j.record.event_type == "file.changed")
    );
}

#[tokio::test]
async fn shell_exec_with_no_file_changes_does_not_emit_file_changed() {
    let mut h = WsFileHarness::start().await;
    let _req_id = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "echo no-file-edits".to_string(),
            })
            .unwrap(),
        )
        .await;

    let _exit = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "shell.exit")
        .await;

    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    while let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) {
        if rem.is_zero() {
            break;
        }
        match timeout(rem, h.ws.next()).await {
            Ok(Some(Ok(ClientMessage::Text(txt)))) => {
                let env: Envelope = serde_json::from_str(&txt).unwrap();
                assert_ne!(
                    env.kind, "file.changed",
                    "ファイル変更が無いシェル実行では file.changed を送らないこと"
                );
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
}

#[tokio::test]
async fn ai_chat_batches_file_changes_after_chat_done_and_replays_on_resync() {
    let fake = FileEditingFakeHarness::new(vec![
        ("a.txt".to_string(), "alpha".to_string()),
        ("dir/b.txt".to_string(), "beta".to_string()),
    ]);
    let mut h = WsFileHarness::start_with_harnesses(Some(vec![fake])).await;

    let req_id = h
        .send_req(
            "chat.send",
            serde_json::to_value(ChatSend {
                session_id: h.session_id.clone(),
                harness: HarnessKind::Pi,
                model: "test/model".to_string(),
                effort: None,
                text: "edit files".to_string(),
                rewind_from_seq: None,
            })
            .unwrap(),
        )
        .await;

    let mut saw_done = false;
    let mut fc_env: Option<Envelope> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(saw_done && fc_env.is_some()) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "chat.done と file.changed が届きませんでした"
        );
        let env = recv_envelope(&mut h.ws, rem).await;
        if env.r#ref.as_deref() == Some(req_id.as_str()) {
            assert!(env.error.is_none());
        } else if env.kind == "chat.done" {
            let done: ChatDone = serde_json::from_value(env.data).unwrap();
            assert_eq!(done.status, ChatStatus::Completed);
            assert!(
                fc_env.is_none(),
                "file.changed は chat.done より後に送られること"
            );
            saw_done = true;
        } else if env.kind == "file.changed" {
            fc_env = Some(env);
        }
    }

    let fc_env = fc_env.unwrap();
    let fc_seq = fc_env.seq.expect("file.changed に seq が付くこと");
    let fc: FileChanged = serde_json::from_value(fc_env.data).unwrap();
    assert_eq!(fc.session_id, h.session_id);
    let map: std::collections::BTreeMap<String, String> =
        fc.changes.into_iter().map(|c| (c.path, c.rev)).collect();
    assert_eq!(
        map.get("a.txt").map(String::as_str),
        Some(sha256_hex(b"alpha").as_str())
    );
    assert_eq!(
        map.get("dir/b.txt").map(String::as_str),
        Some(sha256_hex(b"beta").as_str())
    );

    // 再接続して conn.resync(lastSeq: 0) で file.changed が元の seq のまま再送されること
    h.disconnect().await;
    h.reconnect().await;
    let resync_id = h
        .send_req(
            "conn.resync",
            serde_json::to_value(ConnResync { last_seq: 0 }).unwrap(),
        )
        .await;

    let mut replayed_fc: Option<Envelope> = None;
    loop {
        let env = recv_envelope(&mut h.ws, Duration::from_secs(5)).await;
        if env.r#ref.as_deref() == Some(resync_id.as_str()) {
            assert!(env.error.is_none());
            break;
        }
        if env.kind == "file.changed" {
            replayed_fc = Some(env);
        }
    }
    let replayed = replayed_fc.expect("conn.resync で file.changed が再送されること");
    assert_eq!(replayed.seq, Some(fc_seq));
}

#[tokio::test]
async fn overlapping_runs_keep_watcher_alive_and_suppress_self_save() {
    let mut h = WsFileHarness::start().await;
    fs::write(h.worktree_dir.join("self_edited.txt"), "v1").unwrap();

    // 長めのシェル実行 A・短いシェル実行 B・ユーザー自身の file.save を連続して投入する
    let req_a = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "sleep 0.25 && printf 'from-a' > after_b.txt".to_string(),
            })
            .unwrap(),
        )
        .await;
    let req_b = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "printf 'from-b' > b.txt".to_string(),
            })
            .unwrap(),
        )
        .await;
    let req_save = h
        .send_req(
            "file.save",
            serde_json::to_value(FileSave {
                session_id: h.session_id.clone(),
                path: "self_edited.txt".to_string(),
                base_rev: sha256_hex(b"v1"),
                content: "v2-by-user".to_string(),
            })
            .unwrap(),
        )
        .await;

    // A・B の両方が終わるまでに b.txt と after_b.txt の変更通知が届くこと（B の終了で監視が消えないこと）
    let mut saw_a = false;
    let mut saw_b = false;
    let mut saw_save = false;
    let mut exits = 0usize;
    let mut seen_paths = std::collections::BTreeSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(saw_a
        && saw_b
        && saw_save
        && exits >= 2
        && seen_paths.contains("b.txt")
        && seen_paths.contains("after_b.txt"))
    {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "重複実行の完了と通知が揃いませんでした: saw=({saw_a},{saw_b},{saw_save}), exits={exits}, seen={seen_paths:?}"
        );
        let env = recv_envelope(&mut h.ws, rem).await;
        if env.r#ref.as_deref() == Some(req_a.as_str()) {
            assert!(env.error.is_none());
            saw_a = true;
        } else if env.r#ref.as_deref() == Some(req_b.as_str()) {
            assert!(env.error.is_none());
            saw_b = true;
        } else if env.r#ref.as_deref() == Some(req_save.as_str()) {
            assert!(env.error.is_none());
            saw_save = true;
        } else if env.kind == "shell.exit" {
            exits += 1;
        } else if env.kind == "file.changed" {
            let fc: FileChanged = serde_json::from_value(env.data).unwrap();
            for c in fc.changes {
                seen_paths.insert(c.path);
            }
        }
    }

    assert!(seen_paths.contains("b.txt"));
    assert!(seen_paths.contains("after_b.txt"));
    assert!(
        !seen_paths.contains("self_edited.txt"),
        "ユーザー自身の file.save は外部変更として重複通知しないこと"
    );
}

// =========================================================================
// Sol レビュー指摘に対する回帰テスト
// =========================================================================

#[cfg(unix)]
#[tokio::test]
async fn file_save_new_file_is_created_with_0600_mode() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new().await;
    env.svc
        .save(FileSave {
            session_id: env.session_id.clone(),
            path: "secret.env".to_string(),
            base_rev: String::new(),
            content: "TOKEN=super-secret\n".to_string(),
        })
        .await
        .unwrap();

    let mode = fs::metadata(env.worktree_dir.join("secret.env"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "新規保存ファイルは 0600 で作成されること");
}

#[cfg(unix)]
#[tokio::test]
async fn watcher_does_not_follow_symlinks_outside_worktree() {
    use std::os::unix::fs::symlink;

    let mut h = WsFileHarness::start().await;
    let outside_dir = h._root.path().join("outside_watch");
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("preexisting.txt"), "before").unwrap();
    symlink(&outside_dir, h.worktree_dir.join("ext_link")).unwrap();

    // ワークツリー外のリンク先ディレクトリ内で作成・変更・削除を行う。
    // follow_symlinks=true のままだと notify がリンク先まで監視し、
    // 削除された ext_link/preexisting.txt 等を file.changed で通知してしまう。
    let outside_str = outside_dir.to_str().unwrap();
    let cmd =
        format!("printf 'changed' > '{outside_str}/added.txt'; rm '{outside_str}/preexisting.txt'");
    let _req_id = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: cmd,
            })
            .unwrap(),
        )
        .await;

    let _exit = h
        .recv_matching(Duration::from_secs(5), |e| e.kind == "shell.exit")
        .await;

    let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    while let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) {
        if rem.is_zero() {
            break;
        }
        match timeout(rem, h.ws.next()).await {
            Ok(Some(Ok(ClientMessage::Text(txt)))) => {
                let env: Envelope = serde_json::from_str(&txt).unwrap();
                assert_ne!(
                    env.kind, "file.changed",
                    "ワークツリー外を指すシンボリックリンク先の変更で file.changed を送らないこと: {env:?}"
                );
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
}

#[tokio::test]
async fn watcher_notifies_final_delete_after_delete_recreate_delete_of_preexisting_file() {
    let mut h = WsFileHarness::start().await;
    fs::write(h.worktree_dir.join("preexisting.txt"), "initial").unwrap();

    // 開始前から存在したファイルを 削除 -> 再作成 -> 再削除
    let cmd = "rm preexisting.txt && printf 'temp' > preexisting.txt && rm preexisting.txt";
    let _req_id = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: cmd.to_string(),
            })
            .unwrap(),
        )
        .await;

    let mut saw_exit = false;
    let mut fc_env: Option<Envelope> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(saw_exit && fc_env.is_some()) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "開始前から存在したファイルの削除→再作成→再削除で file.changed が届きませんでした"
        );
        let env = recv_envelope(&mut h.ws, rem).await;
        if env.kind == "shell.exit" {
            saw_exit = true;
        } else if env.kind == "file.changed" {
            fc_env = Some(env);
        }
    }

    let fc: FileChanged = serde_json::from_value(fc_env.unwrap().data).unwrap();
    let map: std::collections::BTreeMap<String, String> =
        fc.changes.into_iter().map(|c| (c.path, c.rev)).collect();
    assert_eq!(
        map.get("preexisting.txt").map(String::as_str),
        Some(""),
        "開始前から存在したファイルの最終削除は rev='' で通知されること"
    );
}

#[tokio::test]
async fn watcher_directory_move_expands_removed_source_files_into_changes() {
    let mut h = WsFileHarness::start().await;
    fs::create_dir_all(h.worktree_dir.join("old/nested")).unwrap();
    fs::write(h.worktree_dir.join("old/a.txt"), "alpha").unwrap();
    fs::write(h.worktree_dir.join("old/nested/b.txt"), "beta").unwrap();

    let _req_id = h
        .send_req(
            "shell.exec",
            serde_json::to_value(ShellExec {
                session_id: h.session_id.clone(),
                command: "mv old new".to_string(),
            })
            .unwrap(),
        )
        .await;

    let mut saw_exit = false;
    let mut fc_env: Option<Envelope> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(saw_exit && fc_env.is_some()) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "mv old new 後に file.changed が届きませんでした"
        );
        let env = recv_envelope(&mut h.ws, rem).await;
        if env.kind == "shell.exit" {
            saw_exit = true;
        } else if env.kind == "file.changed" {
            fc_env = Some(env);
        }
    }

    let fc: FileChanged = serde_json::from_value(fc_env.unwrap().data).unwrap();
    let map: std::collections::BTreeMap<String, String> =
        fc.changes.into_iter().map(|c| (c.path, c.rev)).collect();

    assert_eq!(
        map.get("old/a.txt").map(String::as_str),
        Some(""),
        "移動元配下のファイル old/a.txt の消失が rev='' で展開されること: {map:?}"
    );
    assert_eq!(
        map.get("old/nested/b.txt").map(String::as_str),
        Some(""),
        "移動元配下のネストファイル old/nested/b.txt の消失が rev='' で展開されること: {map:?}"
    );
    assert!(
        !map.contains_key("old"),
        "ディレクトリ名そのもの 'old' をファイル削除として通知しないこと: {map:?}"
    );
    assert_eq!(
        map.get("new/a.txt").map(String::as_str),
        Some(sha256_hex(b"alpha").as_str())
    );
    assert_eq!(
        map.get("new/nested/b.txt").map(String::as_str),
        Some(sha256_hex(b"beta").as_str())
    );
}

#[cfg(unix)]
#[test]
fn read_rejects_leaf_symlink_swap_and_pins_parent_dir_after_resolution() {
    use std::os::unix::fs::symlink;

    let root = TempDir::new().unwrap();
    let worktree = root.path().join("worktree");
    let outside = root.path().join("outside");
    fs::create_dir_all(worktree.join("sub")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let secret = outside.join("secret.txt");
    fs::write(&secret, "top-secret").unwrap();
    fs::write(outside.join("target.txt"), "outside-secret").unwrap();
    fs::write(worktree.join("sub/target.txt"), "inside-safe").unwrap();

    // 1. パス解決直後に末尾ファイルをワークツリー外シンボリックリンクへ差し替えても拒否されること
    let swap_target = worktree.join("sub/target.txt");
    let err = read_blocking_with_hook(&worktree, "sub/target.txt", || {
        fs::remove_file(&swap_target).unwrap();
        symlink(&secret, &swap_target).unwrap();
    })
    .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::InvalidParam,
        "解決後の末尾シンボリックリンク差し替えは INVALID_PARAM で拒否すること"
    );

    // 2. パス解決直後に親ディレクトリをワークツリー外へのシンボリックリンクへ差し替えても、
    //    固定済み親 FD 経由でワークツリー内ファイルのみを読み、外部ファイルは読まないこと
    fs::remove_file(&swap_target).unwrap();
    fs::write(&swap_target, "inside-safe").unwrap();
    let sub_dir = worktree.join("sub");
    let sub_moved = worktree.join("sub_moved");
    let res = read_blocking_with_hook(&worktree, "sub/target.txt", || {
        fs::rename(&sub_dir, &sub_moved).unwrap();
        symlink(&outside, &sub_dir).unwrap();
    })
    .unwrap();
    assert_eq!(res.content, "inside-safe");
}

#[cfg(unix)]
#[test]
fn save_rejects_symlink_swap_and_never_writes_outside_worktree() {
    use std::os::unix::fs::symlink;

    let root = TempDir::new().unwrap();
    let worktree = root.path().join("worktree");
    let outside = root.path().join("outside");
    fs::create_dir_all(worktree.join("sub")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let secret = outside.join("secret.txt");
    fs::write(&secret, "top-secret").unwrap();
    let target = worktree.join("sub/target.txt");
    fs::write(&target, "v1").unwrap();
    let watcher = FileWatchManager::new();

    // 1. 解決直後に末尾をワークツリー外シンボリックリンクへ差し替えた場合は拒否し、外部ファイルは不変
    let mut after_resolve = || {
        fs::remove_file(&target).unwrap();
        symlink(&secret, &target).unwrap();
    };
    let err = save_blocking_with_hooks(
        &worktree,
        "sess-1",
        "sub/target.txt",
        &sha256_hex(b"v1"),
        "pwned",
        &watcher,
        SaveHooks {
            after_resolve: Some(&mut after_resolve),
            ..SaveHooks::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidParam);
    assert_eq!(fs::read_to_string(&secret).unwrap(), "top-secret");

    // 2. baseRev 照合＋一時ファイル書き出し後に末尾を外部シンボリックリンクへ差し替えた場合も拒否し、
    //    外部ファイル不変かつ一時ファイルが残らないこと
    fs::remove_file(&target).unwrap();
    fs::write(&target, "v1").unwrap();
    let mut before_commit = |_tmp: &str| {
        fs::remove_file(&target).unwrap();
        symlink(&secret, &target).unwrap();
    };
    let err2 = save_blocking_with_hooks(
        &worktree,
        "sess-1",
        "sub/target.txt",
        &sha256_hex(b"v1"),
        "pwned-2",
        &watcher,
        SaveHooks {
            before_commit: Some(&mut before_commit),
            ..SaveHooks::default()
        },
    )
    .unwrap_err();
    assert_eq!(err2.code(), ErrorCode::InvalidParam);
    assert_eq!(fs::read_to_string(&secret).unwrap(), "top-secret");
    assert_no_tmp_files(&worktree.join("sub"));
}

#[cfg(unix)]
#[test]
fn save_sets_temp_file_permissions_before_writing_body() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new().unwrap();
    let worktree = root.path().join("worktree");
    fs::create_dir_all(&worktree).unwrap();
    let watcher = FileWatchManager::new();

    // 1. 既存の 0600 ファイル上書き時：本文書き込み前（サイズ 0）の時点で一時ファイルが 0600 であること
    let secret_file = worktree.join(".env");
    fs::write(&secret_file, "KEY=old\n").unwrap();
    fs::set_permissions(&secret_file, fs::Permissions::from_mode(0o600)).unwrap();

    let mut observed_mode = None;
    let mut observed_len = None;
    let mut before_write = |tmp_name: &str| {
        let meta = fs::metadata(worktree.join(tmp_name)).unwrap();
        observed_mode = Some(meta.permissions().mode() & 0o777);
        observed_len = Some(meta.len());
    };
    save_blocking_with_hooks(
        &worktree,
        "sess-1",
        ".env",
        &sha256_hex(b"KEY=old\n"),
        "KEY=new-secret\n",
        &watcher,
        SaveHooks {
            before_write_body: Some(&mut before_write),
            ..SaveHooks::default()
        },
    )
    .unwrap();
    assert_eq!(
        observed_len,
        Some(0),
        "本文書き込み前に権限設定済みであること"
    );
    assert_eq!(
        observed_mode,
        Some(0o600),
        "0600 ファイルの一時ファイルは本文書き込み前から 0600 であること"
    );
    assert_eq!(
        fs::metadata(&secret_file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // 2. 既存の 0755 ファイル上書き時：本文書き込み前に 0755 が設定されていること
    let script = worktree.join("run.sh");
    fs::write(&script, "#!/bin/sh\necho 1\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut observed_script_mode = None;
    let mut observed_script_len = None;
    let mut before_write_script = |tmp_name: &str| {
        let meta = fs::metadata(worktree.join(tmp_name)).unwrap();
        observed_script_mode = Some(meta.permissions().mode() & 0o777);
        observed_script_len = Some(meta.len());
    };
    save_blocking_with_hooks(
        &worktree,
        "sess-1",
        "run.sh",
        &sha256_hex(b"#!/bin/sh\necho 1\n"),
        "#!/bin/sh\necho 2\n",
        &watcher,
        SaveHooks {
            before_write_body: Some(&mut before_write_script),
            ..SaveHooks::default()
        },
    )
    .unwrap();
    assert_eq!(observed_script_len, Some(0));
    assert_eq!(observed_script_mode, Some(0o755));
    assert_eq!(
        fs::metadata(&script).unwrap().permissions().mode() & 0o777,
        0o755
    );

    // 3. 新規ファイル作成時：本文書き込み前から 0600 であり、保存後も 0600 であること
    let mut observed_new_mode = None;
    let mut observed_new_len = None;
    let mut before_write_new = |tmp_name: &str| {
        let meta = fs::metadata(worktree.join(tmp_name)).unwrap();
        observed_new_mode = Some(meta.permissions().mode() & 0o777);
        observed_new_len = Some(meta.len());
    };
    save_blocking_with_hooks(
        &worktree,
        "sess-1",
        "created.txt",
        "",
        "fresh\n",
        &watcher,
        SaveHooks {
            before_write_body: Some(&mut before_write_new),
            ..SaveHooks::default()
        },
    )
    .unwrap();
    assert_eq!(observed_new_len, Some(0));
    assert_eq!(observed_new_mode, Some(0o600));
    assert_eq!(
        fs::metadata(worktree.join("created.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_no_tmp_files(&worktree);
}

#[test]
fn save_detects_external_update_between_base_rev_check_and_commit() {
    let root = TempDir::new().unwrap();
    let worktree = root.path().join("worktree");
    fs::create_dir_all(&worktree).unwrap();
    let watcher = FileWatchManager::new();

    // 1. 既存ファイル：初回 baseRev 照合＋一時ファイル書き出し後に外部更新されたら FILE_CONFLICT
    let target = worktree.join("doc.txt");
    fs::write(&target, "v1").unwrap();
    let mut external_update = |_tmp: &str| {
        fs::write(&target, "v2-external").unwrap();
    };
    let err = save_blocking_with_hooks(
        &worktree,
        "sess-1",
        "doc.txt",
        &sha256_hex(b"v1"),
        "v2-user",
        &watcher,
        SaveHooks {
            before_commit: Some(&mut external_update),
            ..SaveHooks::default()
        },
    )
    .unwrap_err();
    match err {
        FileError::Conflict {
            current_rev,
            current_content,
        } => {
            assert_eq!(current_content, "v2-external");
            assert_eq!(current_rev, sha256_hex(b"v2-external"));
        }
        other => panic!("FileError::Conflict を期待: {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        "v2-external",
        "衝突時は外部更新を上書きしないこと"
    );
    assert_no_tmp_files(&worktree);

    // 2. 新規ファイル（baseRev=""）：一時ファイル書き出し後に外部が同ファイルを作成したら linkat で FILE_CONFLICT
    let new_target = worktree.join("race_new.txt");
    let mut external_create = |_tmp: &str| {
        fs::write(&new_target, "created-externally").unwrap();
    };
    let err_new = save_blocking_with_hooks(
        &worktree,
        "sess-1",
        "race_new.txt",
        "",
        "created-by-user",
        &watcher,
        SaveHooks {
            before_commit: Some(&mut external_create),
            ..SaveHooks::default()
        },
    )
    .unwrap_err();
    match err_new {
        FileError::Conflict {
            current_rev,
            current_content,
        } => {
            assert_eq!(current_content, "created-externally");
            assert_eq!(current_rev, sha256_hex(b"created-externally"));
        }
        other => panic!("FileError::Conflict を期待: {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(&new_target).unwrap(),
        "created-externally"
    );
    assert_no_tmp_files(&worktree);
}

fn assert_no_tmp_files(dir: &std::path::Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        assert!(
            !name.starts_with(ATOMIC_TMP_PREFIX),
            "一時ファイルが残っていないこと: {name}"
        );
    }
}
