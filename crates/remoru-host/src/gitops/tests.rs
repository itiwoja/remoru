use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use remoru_protocol::conn::{ClientOs, ConnHello};
use remoru_protocol::hist::{HistKind, HistRole, HistStatus};
use remoru_protocol::repo::{
    ClonePhase, RepoAdd, RepoAddResponse, RepoChanged, RepoCloneProgress, RepoDelete,
    RepoListResponse, RepoSetHarness, RepoStatus, TreeCreate, TreeDelete, TreeList,
    TreeListResponse, WorktreeInfo,
};
use remoru_protocol::{
    Envelope, ErrorCode, ErrorDetails, HarnessKind, PROTOCOL_VERSION, Part, ToolState,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

use crate::gateway::config::{GatewayConfig, WS_PATH};
use crate::gateway::token::load_or_create_token;
use crate::gateway::web::TestAssets;
use crate::gateway::{GatewayState, router};
use crate::id::new_ulid;
use crate::session::{DispatchContext, Dispatcher, MessageHandler};
use crate::store::handle::StoreHandle;
use crate::store::model::{NewMessage, RepoRecord, WorktreeRecord};

use super::{
    GitExecError, GitOps, SavedPgid, build_git_command, cap_pending, checked_delete_target,
    extract_repo_name, owned_repo_cleanup_target, parse_clone_progress_line, read_capped,
    run_git_output_until, terminate_and_reap_child, validate_branch_name, validate_repo_url,
};

type WsClient =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// テスト用のホスト環境（Store + Gateway + Dispatcher + WebSocket 接続済みクライアント）。
struct TestHarness {
    _root: Option<TempDir>,
    repos_root: PathBuf,
    store: StoreHandle,
    gitops: Arc<GitOps>,
    ctx: DispatchContext,
    ws: WsClient,
    req_seq: AtomicU64,
    server_handle: tokio::task::JoinHandle<()>,
    dispatcher_handle: tokio::task::JoinHandle<()>,
}

impl TestHarness {
    async fn start() -> Self {
        Self::start_with_git_bin(None, None).await
    }

    async fn start_with_git_bin(
        git_bin: Option<PathBuf>,
        extra_handler: Option<(&'static str, Arc<dyn MessageHandler>)>,
    ) -> Self {
        Self::start_with_options(git_bin, None, extra_handler).await
    }

    async fn start_with_options(
        git_bin: Option<PathBuf>,
        timeouts: Option<(Duration, Duration)>,
        extra_handler: Option<(&'static str, Arc<dyn MessageHandler>)>,
    ) -> Self {
        let root = TempDir::new().unwrap();
        let data_dir = root.path().join("data");
        let repos_root = root.path().join("repos");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&repos_root).unwrap();
        let mut h =
            Self::start_on_dirs(&data_dir, &repos_root, git_bin, timeouts, extra_handler).await;
        h._root = Some(root);
        h
    }

    /// 本番と同じディスパッチャ（shell.* / hist.* と実行を止める口を含む）で起動する。
    async fn start_full() -> Self {
        let root = TempDir::new().unwrap();
        let data_dir = root.path().join("data");
        let repos_root = root.path().join("repos");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&repos_root).unwrap();
        let mut h =
            Self::start_on_dirs_inner(&data_dir, &repos_root, None, None, None, Vec::new(), true)
                .await;
        h._root = Some(root);
        h
    }

    async fn start_on_dirs(
        data_dir: &Path,
        repos_root: &Path,
        git_bin: Option<PathBuf>,
        timeouts: Option<(Duration, Duration)>,
        extra_handler: Option<(&'static str, Arc<dyn MessageHandler>)>,
    ) -> Self {
        Self::start_on_dirs_inner(
            data_dir,
            repos_root,
            git_bin,
            timeouts,
            extra_handler,
            Vec::new(),
            false,
        )
        .await
    }

    /// 既定の repo.* / tree.* に加え、完全一致のテスト用ハンドラを登録して起動する。
    async fn start_with_exact_handlers(
        extra_handler: Option<(&'static str, Arc<dyn MessageHandler>)>,
        exact_handlers: Vec<(&'static str, Arc<dyn MessageHandler>)>,
    ) -> Self {
        let root = TempDir::new().unwrap();
        let data_dir = root.path().join("data");
        let repos_root = root.path().join("repos");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&repos_root).unwrap();
        let mut h = Self::start_on_dirs_inner(
            &data_dir,
            &repos_root,
            None,
            None,
            extra_handler,
            exact_handlers,
            false,
        )
        .await;
        h._root = Some(root);
        h
    }

    async fn start_on_dirs_inner(
        data_dir: &Path,
        repos_root: &Path,
        git_bin: Option<PathBuf>,
        timeouts: Option<(Duration, Duration)>,
        extra_handler: Option<(&'static str, Arc<dyn MessageHandler>)>,
        exact_handlers: Vec<(&'static str, Arc<dyn MessageHandler>)>,
        full_dispatcher: bool,
    ) -> Self {
        let db_path = data_dir.join("remoru.redb");
        let store = StoreHandle::open(&db_path).await.unwrap();
        let token = load_or_create_token(data_dir).unwrap();
        let (state, inbound_rx) =
            GatewayState::with_default_info(store.clone(), token.clone(), GatewayConfig::default());

        let mut gitops = GitOps::with_repos_root(store.clone(), repos_root.to_path_buf());
        if let Some(bin) = git_bin {
            gitops = gitops.with_git_bin(bin);
        }
        if let Some((clone_timeout, git_op_timeout)) = timeouts {
            gitops = gitops.with_timeouts(clone_timeout, git_op_timeout);
        }
        gitops.recover_interrupted_clones().await.unwrap();
        let gitops = Arc::new(gitops);

        let (ctx, dispatcher) = if full_dispatcher {
            let dispatcher = crate::session::build_dispatcher_with_gitops(
                store.clone(),
                state.sender(),
                Arc::clone(&gitops),
            );
            (dispatcher.context().clone(), dispatcher)
        } else {
            let ctx = DispatchContext::new(store.clone(), state.sender());
            let mut dispatcher = Dispatcher::new(ctx.clone());
            dispatcher.register_prefix("repo.", Arc::clone(&gitops) as Arc<dyn MessageHandler>);
            dispatcher.register_prefix("tree.", Arc::clone(&gitops) as Arc<dyn MessageHandler>);
            if let Some((prefix, handler)) = extra_handler {
                dispatcher.register_prefix(prefix, handler);
            }
            for (kind, handler) in exact_handlers {
                dispatcher.register(kind, handler);
            }
            (ctx, dispatcher)
        };
        let dispatcher_handle = tokio::spawn(dispatcher.run(inbound_rx));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(state, Arc::new(TestAssets));
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("ws://{addr}{WS_PATH}");
        let (mut ws, _resp) = tokio_tungstenite::connect_async(&url).await.unwrap();

        // conn.hello で認証し、conn.welcome と初回の host.status を消費する
        let hello = Envelope {
            v: PROTOCOL_VERSION,
            id: "c-hello".to_string(),
            kind: "conn.hello".to_string(),
            r#ref: None,
            seq: None,
            data: serde_json::to_value(ConnHello {
                token: token.as_str().to_string(),
                client_version: "0.1.0".to_string(),
                client_os: ClientOs::Linux,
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

        let mut got_welcome = false;
        while !got_welcome {
            let env = recv_raw_envelope(&mut ws, Duration::from_secs(5)).await;
            if env.kind == "conn.welcome" {
                got_welcome = true;
            }
        }

        Self {
            _root: None,
            repos_root: repos_root.to_path_buf(),
            store,
            gitops,
            ctx,
            ws,
            req_seq: AtomicU64::new(1),
            server_handle,
            dispatcher_handle,
        }
    }

    async fn send_request(&mut self, kind: &str, data: serde_json::Value) -> String {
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

    /// `host.status` を読み飛ばしながら次の `Envelope` を受信する。
    async fn recv_envelope(&mut self, wait: Duration) -> Envelope {
        loop {
            let env = recv_raw_envelope(&mut self.ws, wait).await;
            if env.kind != "host.status" {
                return env;
            }
        }
    }

    /// 指定リクエスト `ref_id` の応答が届くまで読み進め、途中で届いたイベントと応答を返す。
    async fn wait_reply(&mut self, ref_id: &str) -> (Envelope, Vec<Envelope>) {
        let mut events = Vec::new();
        loop {
            let env = self.recv_envelope(Duration::from_secs(10)).await;
            if env.r#ref.as_deref() == Some(ref_id) {
                return (env, events);
            }
            events.push(env);
        }
    }
    async fn shutdown(mut self) {
        let _ = self.ws.close(None).await;
        self.server_handle.abort();
        self.dispatcher_handle.abort();
        let _ = (&mut self.server_handle).await;
        let _ = (&mut self.dispatcher_handle).await;
        drop(self);
        // StoreHandle の専用 writer スレッドが Arc<Store> を解放するまで少し待つ
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        self.server_handle.abort();
        self.dispatcher_handle.abort();
    }
}

async fn recv_raw_envelope(ws: &mut WsClient, wait: Duration) -> Envelope {
    timeout(wait, async {
        loop {
            match ws.next().await {
                Some(Ok(ClientMessage::Text(txt))) => {
                    return serde_json::from_str::<Envelope>(&txt).unwrap();
                }
                Some(Ok(ClientMessage::Ping(_))) | Some(Ok(ClientMessage::Pong(_))) => continue,
                other => panic!("予期しない WebSocket メッセージ: {other:?}"),
            }
        }
    })
    .await
    .expect("Envelope の受信がタイムアウトしました")
}

/// ローカルの一時ディレクトリに bare リポジトリ（`main` ブランチ＋コミット 1 件＋任意ブランチ）を作る。
fn create_local_bare_repo(parent: &Path, name: &str, extra_branches: &[&str]) -> PathBuf {
    let bare = parent.join(format!("{name}.git"));
    let seed = parent.join(format!("{name}-seed"));

    run_git_ok(
        parent,
        &[
            "init",
            "--bare",
            "--initial-branch=main",
            bare.to_str().unwrap(),
        ],
    );
    run_git_ok(
        parent,
        &["init", "--initial-branch=main", seed.to_str().unwrap()],
    );
    run_git_ok(&seed, &["config", "user.email", "test@example.com"]);
    run_git_ok(&seed, &["config", "user.name", "Remoru Test"]);
    fs::write(seed.join("README.md"), "# remoru test\n").unwrap();
    run_git_ok(&seed, &["add", "README.md"]);
    run_git_ok(&seed, &["commit", "-m", "initial commit"]);
    run_git_ok(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
    run_git_ok(&seed, &["push", "-u", "origin", "main"]);

    for branch in extra_branches {
        run_git_ok(&seed, &["checkout", "-b", branch]);
        fs::write(
            seed.join(format!("{}.txt", branch.replace('/', "_"))),
            "ok\n",
        )
        .unwrap();
        run_git_ok(&seed, &["add", "."]);
        run_git_ok(&seed, &["commit", "-m", &format!("add {branch}")]);
        run_git_ok(&seed, &["push", "-u", "origin", branch]);
        run_git_ok(&seed, &["checkout", "main"]);
    }

    bare
}

fn run_git_ok(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("git の起動に失敗");
    assert!(
        out.status.success(),
        "git {:?} 失敗:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write_executable_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

// =============================================================================
// 1. ローカル bare リポジトリの clone 成功 & repo.list が status: ready
// 2. repo.cloneProgress が connecting -> receiving -> checkout -> done の順
// 9. repo.changed が ★ イベントとして journal_event で送られる
// =============================================================================

#[tokio::test]
async fn gitops_clone_local_bare_repo_succeeds_progress_order_and_journal() {
    let bare_dir = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(bare_dir.path(), "sample-app", &[]);

    let mut h = TestHarness::start().await;

    let req_id = h
        .send_request(
            "repo.add",
            serde_json::to_value(RepoAdd {
                url: bare_path.to_string_lossy().into_owned(),
                harness: HarnessKind::Pi,
            })
            .unwrap(),
        )
        .await;

    let (reply, mut events) = h.wait_reply(&req_id).await;
    assert_eq!(reply.kind, "repo.add");
    assert!(reply.error.is_none(), "repo.add error: {:?}", reply.error);
    let added: RepoAddResponse = serde_json::from_value(reply.data).unwrap();
    assert_eq!(added.status, RepoStatus::Cloning);
    assert_eq!(added.repo_id.len(), 26, "repo_id は 26 文字の ULID");

    // repo.changed（ready）が届くまでイベントを集める
    let mut phases = Vec::new();
    let mut ready_changed_seq = None;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        while let Some(ev) = (!events.is_empty()).then(|| events.remove(0)) {
            match ev.kind.as_str() {
                "repo.cloneProgress" => {
                    assert!(
                        ev.error.is_none(),
                        "cloneProgress に予期しないエラー: {:?}",
                        ev.error
                    );
                    assert!(ev.seq.is_none(), "cloneProgress は ★ イベントではない");
                    let p: RepoCloneProgress = serde_json::from_value(ev.data).unwrap();
                    if p.repo_id == added.repo_id {
                        phases.push(p.phase);
                    }
                }
                "repo.changed" => {
                    let seq = ev.seq.expect("repo.changed は ★ イベントなので seq が必須");
                    let changed: RepoChanged = serde_json::from_value(ev.data).unwrap();
                    if changed
                        .repos
                        .iter()
                        .any(|r| r.repo_id == added.repo_id && r.status == RepoStatus::Ready)
                    {
                        ready_changed_seq = Some(seq);
                    }
                }
                _ => {}
            }
        }
        if ready_changed_seq.is_some() {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "clone 完了の repo.changed が届きませんでした"
        );
        let ev = h.recv_envelope(remaining).await;
        events.push(ev);
    }

    // 進捗フェーズの重複を潰して順序を検証: connecting -> receiving -> checkout -> done
    let mut deduped = Vec::new();
    for p in phases {
        if deduped.last() != Some(&p) {
            deduped.push(p);
        }
    }
    assert_eq!(
        deduped,
        vec![
            ClonePhase::Connecting,
            ClonePhase::Receiving,
            ClonePhase::Checkout,
            ClonePhase::Done,
        ],
        "repo.cloneProgress の順序が設計どおりであること"
    );

    // ジャーナルに repo.changed が記録されていること
    let journal = h.store.list_journal().await.unwrap();
    assert!(
        journal.iter().any(|j| {
            j.seq == ready_changed_seq.unwrap() && j.record.event_type == "repo.changed"
        }),
        "repo.changed が redb ジャーナルに記録されていること"
    );

    // repo.list が ready を返すこと
    let list_id = h.send_request("repo.list", serde_json::json!({})).await;
    let (list_reply, _) = h.wait_reply(&list_id).await;
    assert!(list_reply.error.is_none());
    let list: RepoListResponse = serde_json::from_value(list_reply.data).unwrap();
    assert_eq!(list.repos.len(), 1);
    let repo = &list.repos[0];
    assert_eq!(repo.repo_id, added.repo_id);
    assert_eq!(repo.name, "sample-app");
    assert_eq!(repo.default_branch, "main");
    assert_eq!(repo.harness, HarnessKind::Pi);
    assert_eq!(repo.status, RepoStatus::Ready);

    // 実体がディスクに clone されていること
    let stored = h
        .store
        .get_repo(added.repo_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(Path::new(&stored.path).join("README.md").is_file());
}

// =============================================================================
// 3. clone 失敗: CLONE_FAILED (details.reason)、途中のディレクトリ削除、
//    他リポジトリは無傷、一覧に failed で残る、自動再試行しない
// =============================================================================

#[tokio::test]
async fn gitops_clone_failure_returns_clone_failed_cleans_partial_and_does_not_retry() {
    let scripts_dir = TempDir::new().unwrap();
    let attempts_file = scripts_dir.path().join("attempts.log");
    let fake_git = scripts_dir.path().join("fake-git");

    // clone 先に途中ファイルを作ってから非ゼロ終了する偽 git（再試行が起きれば行数が増える）
    let script = format!(
        r#"#!/bin/sh
echo "attempt" >> "{attempts}"
dest=""
for arg in "$@"; do
  dest="$arg"
done
if [ "$3" = "clone" ] && [ -n "$dest" ]; then
  mkdir -p "$dest"
  echo "partial" > "$dest/partial.tmp"
  echo "fatal: repository 'broken' does not exist" >&2
  exit 128
fi
exit 1
"#,
        attempts = attempts_file.display()
    );
    write_executable_script(&fake_git, &script);

    let mut h = TestHarness::start_with_git_bin(Some(fake_git), None).await;

    // 既存の別リポジトリ相当のディレクトリを事前に置いておき、片付けで消えないことを確かめる
    let sibling_repo = h.repos_root.join("existing-other-repo");
    fs::create_dir_all(&sibling_repo).unwrap();
    let sentinel = sibling_repo.join("keep.txt");
    fs::write(&sentinel, "do not touch").unwrap();

    let req_id = h
        .send_request(
            "repo.add",
            serde_json::to_value(RepoAdd {
                url: "https://example.invalid/broken/repo.git".to_string(),
                harness: HarnessKind::Pi,
            })
            .unwrap(),
        )
        .await;

    let (reply, mut events) = h.wait_reply(&req_id).await;
    assert!(reply.error.is_none());
    let added: RepoAddResponse = serde_json::from_value(reply.data).unwrap();

    let mut clone_failed_reason: Option<String> = None;
    let mut saw_failed_changed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        while let Some(ev) = (!events.is_empty()).then(|| events.remove(0)) {
            if let Some(err) = &ev.error
                && err.code == ErrorCode::CloneFailed
            {
                match &err.details {
                    Some(ErrorDetails::CloneFailed(d)) => {
                        clone_failed_reason = Some(d.reason.clone());
                    }
                    other => panic!("CloneFailedDetails が必要: {other:?}"),
                }
            }
            if ev.kind == "repo.changed" {
                assert!(ev.seq.is_some());
                let changed: RepoChanged = serde_json::from_value(ev.data).unwrap();
                if changed
                    .repos
                    .iter()
                    .any(|r| r.repo_id == added.repo_id && r.status == RepoStatus::Failed)
                {
                    saw_failed_changed = true;
                }
            }
        }
        if clone_failed_reason.is_some() && saw_failed_changed {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "CLONE_FAILED と failed の repo.changed が届きませんでした"
        );
        events.push(h.recv_envelope(remaining).await);
    }

    let reason = clone_failed_reason.unwrap();
    assert!(
        reason.contains("does not exist"),
        "details.reason に失敗理由が含まれること: {reason}"
    );

    // 途中のディレクトリは消え、既存の別リポジトリは無傷であること
    assert!(
        !h.repos_root.join(&added.repo_id).exists(),
        "失敗した clone の途中ディレクトリが消えていること"
    );
    assert!(sentinel.is_file(), "既存の別リポジトリを消していないこと");

    // 一覧には failed で残ること
    let list_id = h.send_request("repo.list", serde_json::json!({})).await;
    let (list_reply, _) = h.wait_reply(&list_id).await;
    let list: RepoListResponse = serde_json::from_value(list_reply.data).unwrap();
    assert_eq!(list.repos.len(), 1);
    assert_eq!(list.repos[0].repo_id, added.repo_id);
    assert_eq!(list.repos[0].status, RepoStatus::Failed);

    // 少し待っても自動再試行されないこと（試行回数は 1 回だけ）
    tokio::time::sleep(Duration::from_millis(200)).await;
    let attempts = fs::read_to_string(&attempts_file).unwrap();
    assert_eq!(attempts.lines().count(), 1, "clone は自動再試行しないこと");

    // failed 状態のリポジトリは repo.delete で削除できること
    let del_id = h
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: added.repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_reply, _) = h.wait_reply(&del_id).await;
    assert!(del_reply.error.is_none());
    assert!(h.store.get_repo(added.repo_id).await.unwrap().is_none());
}

#[tokio::test]
async fn gitops_real_git_clone_nonexistent_local_path_fails_cleanly() {
    let missing = TempDir::new().unwrap().path().join("does-not-exist.git");
    let mut h = TestHarness::start().await;

    let req_id = h
        .send_request(
            "repo.add",
            serde_json::to_value(RepoAdd {
                url: missing.to_string_lossy().into_owned(),
                harness: HarnessKind::Pi,
            })
            .unwrap(),
        )
        .await;
    let (reply, mut events) = h.wait_reply(&req_id).await;
    assert!(reply.error.is_none());
    let added: RepoAddResponse = serde_json::from_value(reply.data).unwrap();

    let mut got_clone_failed = false;
    let mut got_failed_list = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        while let Some(ev) = (!events.is_empty()).then(|| events.remove(0)) {
            if let Some(err) = &ev.error
                && err.code == ErrorCode::CloneFailed
                && let Some(ErrorDetails::CloneFailed(d)) = &err.details
            {
                assert!(!d.reason.is_empty());
                got_clone_failed = true;
            }
            if ev.kind == "repo.changed"
                && let Ok(changed) = serde_json::from_value::<RepoChanged>(ev.data)
                && changed
                    .repos
                    .iter()
                    .any(|r| r.repo_id == added.repo_id && r.status == RepoStatus::Failed)
            {
                got_failed_list = true;
            }
        }
        if got_clone_failed && got_failed_list {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "実 git clone の失敗通知が届きませんでした"
        );
        events.push(h.recv_envelope(remaining).await);
    }

    assert!(!h.repos_root.join(&added.repo_id).exists());
}

// =============================================================================
// 4. repo.setHarness が保存され repo.list に反映される
// =============================================================================

#[tokio::test]
async fn gitops_set_harness_persists_and_reflects_in_repo_list() {
    let bare_dir = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(bare_dir.path(), "harness-repo", &[]);

    let mut h = TestHarness::start().await;
    let repo_id = clone_repo_and_wait_ready(&mut h, &bare_path, HarnessKind::Pi).await;

    let set_id = h
        .send_request(
            "repo.setHarness",
            serde_json::to_value(RepoSetHarness {
                repo_id: repo_id.clone(),
                harness: HarnessKind::ClaudeCode,
            })
            .unwrap(),
        )
        .await;
    let (set_reply, mut events) = h.wait_reply(&set_id).await;
    assert!(
        set_reply.error.is_none(),
        "setHarness error: {:?}",
        set_reply.error
    );

    // repo.changed が ★ イベントとして届くこと
    let mut saw_updated_event = events.iter().any(|ev| {
        ev.kind == "repo.changed"
            && ev.seq.is_some()
            && serde_json::from_value::<RepoChanged>(ev.data.clone())
                .ok()
                .is_some_and(|c| {
                    c.repos
                        .iter()
                        .any(|r| r.repo_id == repo_id && r.harness == HarnessKind::ClaudeCode)
                })
    });
    if !saw_updated_event {
        let ev = h.recv_envelope(Duration::from_secs(5)).await;
        events.push(ev);
        saw_updated_event = events.iter().any(|ev| {
            ev.kind == "repo.changed"
                && ev.seq.is_some()
                && serde_json::from_value::<RepoChanged>(ev.data.clone())
                    .ok()
                    .is_some_and(|c| {
                        c.repos
                            .iter()
                            .any(|r| r.repo_id == repo_id && r.harness == HarnessKind::ClaudeCode)
                    })
        });
    }
    assert!(
        saw_updated_event,
        "repo.setHarness 後に repo.changed ★ が届くこと"
    );

    // repo.list に反映されていること
    let list_id = h.send_request("repo.list", serde_json::json!({})).await;
    let (list_reply, _) = h.wait_reply(&list_id).await;
    let list: RepoListResponse = serde_json::from_value(list_reply.data).unwrap();
    assert_eq!(list.repos[0].harness, HarnessKind::ClaudeCode);

    // 存在しない repoId は NOT_FOUND
    let nf_id = h
        .send_request(
            "repo.setHarness",
            serde_json::to_value(RepoSetHarness {
                repo_id: "01NONEXISTENT0000000000000".to_string(),
                harness: HarnessKind::Opencode,
            })
            .unwrap(),
        )
        .await;
    let (nf_reply, _) = h.wait_reply(&nf_id).await;
    assert_eq!(nf_reply.error.unwrap().code, ErrorCode::NotFound);
}

// =============================================================================
// 5. clone 中の repo.delete を拒否する
// =============================================================================

#[tokio::test]
async fn gitops_delete_rejected_while_cloning() {
    let tmp = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(tmp.path(), "slow-repo", &[]);
    let started_flag = tmp.path().join("started");
    let release_flag = tmp.path().join("release");
    let gate_git = tmp.path().join("gate-git");

    // clone 開始を通知し、release ファイルが置かれるまで待機してから本物の git を呼ぶ
    let script = format!(
        r#"#!/bin/sh
if [ "$3" = "clone" ]; then
  touch "{started}"
  while [ ! -f "{release}" ]; do
    sleep 0.05
  done
fi
exec git "$@"
"#,
        started = started_flag.display(),
        release = release_flag.display()
    );
    write_executable_script(&gate_git, &script);

    let mut h = TestHarness::start_with_git_bin(Some(gate_git), None).await;

    let add_id = h
        .send_request(
            "repo.add",
            serde_json::to_value(RepoAdd {
                url: bare_path.to_string_lossy().into_owned(),
                harness: HarnessKind::Pi,
            })
            .unwrap(),
        )
        .await;
    let (add_reply, _) = h.wait_reply(&add_id).await;
    let added: RepoAddResponse = serde_json::from_value(add_reply.data).unwrap();

    // git clone が実際に走っている状態になるまで待つ
    let wait_start = tokio::time::Instant::now() + Duration::from_secs(5);
    while !started_flag.exists() {
        assert!(
            tokio::time::Instant::now() < wait_start,
            "clone が開始されませんでした"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // clone 中の削除は拒否されること
    let del_id = h
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: added.repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_reply, _) = h.wait_reply(&del_id).await;
    assert!(
        del_reply.error.is_some(),
        "clone 中の repo.delete はエラーで拒否されること"
    );
    assert_eq!(del_reply.error.unwrap().code, ErrorCode::InvalidParam);

    // ストアから消えていないこと
    let rec = h.store.get_repo(added.repo_id.clone()).await.unwrap();
    assert!(rec.is_some());

    // clone を解放して完了を確認する
    fs::write(&release_flag, "go").unwrap();
    wait_repo_status(&mut h, &added.repo_id, RepoStatus::Ready).await;

    // ready になった後は削除できること
    let del_id2 = h
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: added.repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_reply2, _) = h.wait_reply(&del_id2).await;
    assert!(del_reply2.error.is_none());
    assert!(
        h.store
            .get_repo(added.repo_id.clone())
            .await
            .unwrap()
            .is_none()
    );
    assert!(!h.repos_root.join(&added.repo_id).exists());
}

// =============================================================================
// 6. tree.create が同じブランチで SESSION_EXISTS (details.sessionId) を返し、
//    既存セッションを作り直さない
// =============================================================================

#[tokio::test]
async fn gitops_tree_create_duplicate_branch_returns_session_exists_without_recreating() {
    let bare_dir = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(bare_dir.path(), "wt-repo", &["existing-br"]);

    let mut h = TestHarness::start().await;
    let repo_id = clone_repo_and_wait_ready(&mut h, &bare_path, HarnessKind::Pi).await;

    // 新規ブランチでワークツリー作成
    let create_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "feat/demo".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    let (create_reply, _) = h.wait_reply(&create_id).await;
    assert!(
        create_reply.error.is_none(),
        "tree.create error: {:?}",
        create_reply.error
    );
    let wt: WorktreeInfo = serde_json::from_value(create_reply.data).unwrap();
    assert_eq!(wt.branch, "feat/demo");
    assert!(!wt.is_main);
    let first_session_id = wt
        .session_id
        .expect("新規ワークツリーに sessionId があること");
    assert_eq!(first_session_id.len(), 26);

    // 既存セッションにメッセージを追加しておき、作り直されないことを確かめる
    h.store
        .append_message(
            repo_id.clone(),
            first_session_id.clone(),
            NewMessage {
                role: HistRole::User,
                kind: HistKind::Chat,
                content: "keep me".to_string(),
                harness: Some(HarnessKind::Pi),
                model: None,
                effort: None,
                status: HistStatus::Complete,
                exit_code: None,
                output_bytes: None,
                output_truncated: None,
                created_at: 1000,
            },
        )
        .await
        .unwrap();

    let sessions_before = h.store.list_sessions(repo_id.clone()).await.unwrap();

    // 同じブランチで再度 tree.create -> SESSION_EXISTS + 既存 sessionId
    let dup_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "feat/demo".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    let (dup_reply, _) = h.wait_reply(&dup_id).await;
    let err = dup_reply.error.expect("重複ブランチはエラーになること");
    assert_eq!(err.code, ErrorCode::SessionExists);
    match err.details {
        Some(ErrorDetails::SessionExists(details)) => {
            assert_eq!(details.session_id, first_session_id);
        }
        other => panic!("SessionExistsDetails が必要: {other:?}"),
    }

    // セッションが増えておらず、既存メッセージも消えていないこと
    let sessions_after = h.store.list_sessions(repo_id.clone()).await.unwrap();
    assert_eq!(sessions_after.len(), sessions_before.len());
    let msgs = h
        .store
        .list_messages_latest(first_session_id.clone(), 10)
        .await
        .unwrap();
    assert_eq!(msgs.messages.len(), 1);
    assert_eq!(msgs.messages[0].content, "keep me");

    // tree.list でメインと feat/demo の両方が見えること
    let tlist_id = h
        .send_request(
            "tree.list",
            serde_json::to_value(TreeList {
                repo_id: repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (tlist_reply, _) = h.wait_reply(&tlist_id).await;
    assert!(tlist_reply.error.is_none());
    let tlist: TreeListResponse = serde_json::from_value(tlist_reply.data).unwrap();
    assert!(
        tlist
            .worktrees
            .iter()
            .any(|w| w.branch == "main" && w.is_main)
    );
    assert!(tlist.worktrees.iter().any(|w| {
        w.branch == "feat/demo"
            && !w.is_main
            && w.session_id.as_deref() == Some(first_session_id.as_str())
    }));

    // 不正なブランチ名は INVALID_PARAM で拒否されること
    let bad_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "../escape".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    let (bad_reply, _) = h.wait_reply(&bad_id).await;
    assert_eq!(bad_reply.error.unwrap().code, ErrorCode::InvalidParam);

    // メインワークツリーのブランチ（main）に対する tree.create も SESSION_EXISTS を返すこと
    let main_dup_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "main".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    let (main_dup_reply, _) = h.wait_reply(&main_dup_id).await;
    let main_err = main_dup_reply.error.expect("main の重複作成はエラー");
    assert_eq!(main_err.code, ErrorCode::SessionExists);
    let main_session_id = match main_err.details {
        Some(ErrorDetails::SessionExists(d)) => d.session_id,
        other => panic!("SessionExistsDetails が必要: {other:?}"),
    };

    // メインワークツリーは tree.delete で削除できないこと
    let del_main_id = h
        .send_request(
            "tree.delete",
            serde_json::to_value(TreeDelete {
                session_id: main_session_id,
            })
            .unwrap(),
        )
        .await;
    let (del_main_reply, _) = h.wait_reply(&del_main_id).await;
    assert_eq!(del_main_reply.error.unwrap().code, ErrorCode::InvalidParam);

    // リモートに既存のブランチ（existing-br）を baseBranch 空でワークツリー作成できること
    let existing_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "existing-br".to_string(),
                base_branch: String::new(),
            })
            .unwrap(),
        )
        .await;
    let (existing_reply, _) = h.wait_reply(&existing_id).await;
    assert!(
        existing_reply.error.is_none(),
        "既存ブランチの tree.create エラー: {:?}",
        existing_reply.error
    );
    let existing_wt = h
        .store
        .get_worktree(repo_id.clone(), "existing-br".to_string())
        .await
        .unwrap()
        .unwrap();
    assert!(
        Path::new(&existing_wt.path)
            .join("existing-br.txt")
            .is_file(),
        "リモート既存ブランチのファイルがチェックアウトされていること"
    );
}

// =============================================================================
// 7. tree.delete で wt・sess・msg・part・shout が消える
// =============================================================================

#[tokio::test]
async fn gitops_tree_delete_removes_worktree_session_msg_part_and_shout() {
    let bare_dir = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(bare_dir.path(), "del-wt-repo", &[]);

    let mut h = TestHarness::start().await;
    let repo_id = clone_repo_and_wait_ready(&mut h, &bare_path, HarnessKind::Pi).await;

    let create_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "feat/to-delete".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    let (create_reply, _) = h.wait_reply(&create_id).await;
    let wt: WorktreeInfo = serde_json::from_value(create_reply.data).unwrap();
    let session_id = wt.session_id.unwrap();

    let wt_rec = h
        .store
        .get_worktree(repo_id.clone(), "feat/to-delete".to_string())
        .await
        .unwrap()
        .unwrap();
    let wt_path = PathBuf::from(&wt_rec.path);
    assert!(
        wt_path.is_dir(),
        "ワークツリーの実体ディレクトリが作られていること"
    );

    // msg / part / shout をすべて書き込んでおく
    let chat_msg = h
        .store
        .append_message(
            repo_id.clone(),
            session_id.clone(),
            NewMessage {
                role: HistRole::Assistant,
                kind: HistKind::Chat,
                content: String::new(),
                harness: Some(HarnessKind::Pi),
                model: Some("test-model".to_string()),
                effort: None,
                status: HistStatus::Complete,
                exit_code: None,
                output_bytes: None,
                output_truncated: None,
                created_at: 2000,
            },
        )
        .await
        .unwrap();
    h.store
        .append_part(
            session_id.clone(),
            chat_msg.seq,
            Part::Tool {
                tool_id: "t1".to_string(),
                name: "read".to_string(),
                summary: "README.md".to_string(),
                state: ToolState::Done,
            },
        )
        .await
        .unwrap();

    let shell_msg = h
        .store
        .append_message(
            repo_id.clone(),
            session_id.clone(),
            NewMessage {
                role: HistRole::User,
                kind: HistKind::Shell,
                content: "ls".to_string(),
                harness: None,
                model: None,
                effort: None,
                status: HistStatus::Complete,
                exit_code: Some(0),
                output_bytes: Some(0),
                output_truncated: Some(false),
                created_at: 2001,
            },
        )
        .await
        .unwrap();
    h.store
        .append_shell_output(session_id.clone(), shell_msg.seq, b"README.md\n".to_vec())
        .await
        .unwrap();

    // 削除前にデータが入っていることを確かめる
    assert_eq!(
        h.store
            .list_parts(session_id.clone(), chat_msg.seq)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        h.store
            .list_shell_chunks(session_id.clone(), shell_msg.seq)
            .await
            .unwrap()
            .len(),
        1
    );

    // tree.delete を実行
    let del_id = h
        .send_request(
            "tree.delete",
            serde_json::to_value(TreeDelete {
                session_id: session_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_reply, _) = h.wait_reply(&del_id).await;
    assert!(
        del_reply.error.is_none(),
        "tree.delete error: {:?}",
        del_reply.error
    );

    // wt / sess / msg / part / shout とディスク上のワークツリーがすべて消えていること
    assert!(
        !wt_path.exists(),
        "ディスク上のワークツリーが消えていること"
    );
    assert!(
        h.store
            .get_worktree(repo_id.clone(), "feat/to-delete".to_string())
            .await
            .unwrap()
            .is_none(),
        "wt が消えていること"
    );
    assert!(
        h.store
            .find_session(session_id.clone())
            .await
            .unwrap()
            .is_none(),
        "sess が消えていること"
    );
    assert!(
        h.store
            .list_messages_latest(session_id.clone(), 500)
            .await
            .unwrap()
            .messages
            .is_empty(),
        "msg が消えていること"
    );
    assert!(
        h.store
            .list_parts(session_id.clone(), chat_msg.seq)
            .await
            .unwrap()
            .is_empty(),
        "part が消えていること"
    );
    assert!(
        h.store
            .list_shell_chunks(session_id.clone(), shell_msg.seq)
            .await
            .unwrap()
            .is_empty(),
        "shout が消えていること"
    );
}

// =============================================================================
// 8. git は CLI 子プロセスで起動し、ホストのユーザーの認証をそのまま使う
//    （GIT_* を上書きしない・-c credential.helper= で無効化しない）
// =============================================================================

#[tokio::test]
async fn gitops_git_cli_preserves_host_auth_env_and_does_not_disable_credentials() {
    let tmp = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(tmp.path(), "auth-check", &[]);
    let args_log = tmp.path().join("git-args.log");
    let env_log = tmp.path().join("git-env.log");
    let spy_git = tmp.path().join("spy-git");

    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$@" >> "{args}"
echo "---" >> "{args}"
if [ "$3" = "clone" ]; then
  env > "{env}"
fi
exec git "$@"
"#,
        args = args_log.display(),
        env = env_log.display()
    );
    write_executable_script(&spy_git, &script);

    let mut h = TestHarness::start_with_git_bin(Some(spy_git), None).await;
    let _repo_id = clone_repo_and_wait_ready(&mut h, &bare_path, HarnessKind::Pi).await;

    let logged_args = fs::read_to_string(&args_log).unwrap();
    assert!(
        logged_args.contains("protocol.ext.allow=never"),
        "clone に -c protocol.ext.allow=never を付けること:\n{logged_args}"
    );
    assert!(
        !logged_args.contains("credential.helper="),
        "credential.helper を無効化していないこと:\n{logged_args}"
    );

    let logged_env = fs::read_to_string(&env_log).unwrap();
    let child_env: std::collections::BTreeMap<String, String> = logged_env
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();

    // 親プロセスに設定されていない認証系 GIT_* 変数を勝手に差し込んでいないこと
    for key in [
        "GIT_SSH_COMMAND",
        "GIT_SSH",
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_TERMINAL_PROMPT",
    ] {
        assert_eq!(
            child_env.get(key).map(String::as_str),
            std::env::var(key).ok().as_deref(),
            "環境変数 {key} が親プロセスから上書きされていないこと"
        );
    }

    // HOME がそのまま引き継がれていること（~/.ssh・gh の認証をそのまま使う）
    assert_eq!(
        child_env.get("HOME").map(String::as_str),
        std::env::var("HOME").ok().as_deref(),
        "HOME がホストユーザーのまま引き継がれること"
    );
}

// =============================================================================
// 補助テスト: ディスパッチャの差し込み口・未知 kind・ULID・ヘルパー関数
// =============================================================================

struct DummyShellHandler;

#[async_trait]
impl MessageHandler for DummyShellHandler {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope) {
        ctx.reply_ok(&envelope, serde_json::json!({ "handled": envelope.kind }))
            .await;
    }
}

#[tokio::test]
async fn gitops_dispatcher_allows_plugging_in_future_handlers_and_rejects_unknown_kind() {
    let mut h = TestHarness::start_with_git_bin(
        None,
        Some((
            "shell.",
            Arc::new(DummyShellHandler) as Arc<dyn MessageHandler>,
        )),
    )
    .await;

    // 追加登録した shell.* ハンドラへ届くこと（#10 / #11 の差し込み確認）
    let ok_id = h.send_request("shell.exec", serde_json::json!({})).await;
    let (ok_reply, _) = h.wait_reply(&ok_id).await;
    assert!(ok_reply.error.is_none());
    assert_eq!(
        ok_reply.data,
        serde_json::json!({ "handled": "shell.exec" })
    );

    // 未登録の kind は INVALID_PARAM を返すこと
    let unknown_id = h
        .send_request("unknown.action", serde_json::json!({}))
        .await;
    let (unknown_reply, _) = h.wait_reply(&unknown_id).await;
    assert_eq!(unknown_reply.error.unwrap().code, ErrorCode::InvalidParam);
}

#[test]
fn gitops_ulid_format_and_uniqueness() {
    const CROCKFORD: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut seen = HashSet::new();
    let mut prev = String::new();
    for _ in 0..500 {
        let id = new_ulid();
        assert_eq!(id.len(), 26);
        assert!(
            id.chars().all(|c| CROCKFORD.contains(c)),
            "invalid ULID: {id}"
        );
        assert!(seen.insert(id.clone()), "ULID 重複: {id}");
        if !prev.is_empty() {
            assert!(
                id >= prev,
                "ULID が単調増加であること: prev={prev}, curr={id}"
            );
        }
        prev = id;
    }
}

#[test]
fn gitops_helpers_validate_branch_extract_name_and_parse_progress() {
    assert!(validate_branch_name("main"));
    assert!(validate_branch_name("feat/gitops-8"));
    assert!(validate_branch_name("release/v1.0.0"));

    assert!(!validate_branch_name(""));
    assert!(!validate_branch_name("-flag"));
    assert!(!validate_branch_name("../escape"));
    assert!(!validate_branch_name("a..b"));
    assert!(!validate_branch_name("a//b"));
    assert!(!validate_branch_name("/leading"));
    assert!(!validate_branch_name("trailing/"));
    assert!(!validate_branch_name(".hidden"));
    assert!(!validate_branch_name("foo.lock"));
    assert!(!validate_branch_name("foo bar"));
    assert!(!validate_branch_name("foo@{1}"));
    assert!(!validate_branch_name("@"));

    assert_eq!(
        extract_repo_name("https://github.com/org/remoru.git").as_deref(),
        Some("remoru")
    );
    assert_eq!(
        extract_repo_name("git@github.com:org/remoru.git").as_deref(),
        Some("remoru")
    );
    assert_eq!(
        extract_repo_name("/tmp/repos/sample-app/").as_deref(),
        Some("sample-app")
    );

    assert_eq!(
        parse_clone_progress_line("Receiving objects:  50% (10/20), 1.50 MiB | 500.00 KiB/s"),
        Some((ClonePhase::Receiving, Some(1_572_864)))
    );
    assert_eq!(
        parse_clone_progress_line("Updating files: 100% (5/5), done."),
        Some((ClonePhase::Checkout, None))
    );
}

#[tokio::test]
async fn gitops_delete_rejects_cloning_state_persisted_in_store() {
    let mut h = TestHarness::start().await;
    let repo_id = new_ulid();
    h.store
        .put_repo(
            repo_id.clone(),
            RepoRecord {
                name: "stuck".to_string(),
                remote_url: "https://example.invalid/stuck.git".to_string(),
                path: h
                    .repos_root
                    .join(&repo_id)
                    .join("main")
                    .to_string_lossy()
                    .into_owned(),
                default_harness: HarnessKind::Pi,
                clone_state: RepoStatus::Cloning,
                created_at: 1,
            },
        )
        .await
        .unwrap();

    let del_id = h
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_reply, _) = h.wait_reply(&del_id).await;
    assert_eq!(del_reply.error.unwrap().code, ErrorCode::InvalidParam);
}

// =============================================================================
// テスト内共通ヘルパー
// =============================================================================

async fn clone_repo_and_wait_ready(
    h: &mut TestHarness,
    bare_path: &Path,
    harness: HarnessKind,
) -> String {
    let add_id = h
        .send_request(
            "repo.add",
            serde_json::to_value(RepoAdd {
                url: bare_path.to_string_lossy().into_owned(),
                harness,
            })
            .unwrap(),
        )
        .await;
    let (add_reply, events) = h.wait_reply(&add_id).await;
    assert!(
        add_reply.error.is_none(),
        "repo.add error: {:?}",
        add_reply.error
    );
    let added: RepoAddResponse = serde_json::from_value(add_reply.data).unwrap();

    for ev in events {
        if ev.kind == "repo.changed"
            && let Ok(changed) = serde_json::from_value::<RepoChanged>(ev.data)
            && changed
                .repos
                .iter()
                .any(|r| r.repo_id == added.repo_id && r.status == RepoStatus::Ready)
        {
            return added.repo_id;
        }
    }

    wait_repo_status(h, &added.repo_id, RepoStatus::Ready).await;
    added.repo_id
}

async fn wait_repo_status(h: &mut TestHarness, repo_id: &str, expected: RepoStatus) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "repo {repo_id} が {expected:?} になる前にタイムアウトしました"
        );
        let ev = h.recv_envelope(remaining).await;
        if ev.kind == "repo.changed"
            && let Ok(changed) = serde_json::from_value::<RepoChanged>(ev.data)
            && changed
                .repos
                .iter()
                .any(|r| r.repo_id == repo_id && r.status == expected)
        {
            return;
        }
    }
}

/// テスト終了時（panic 時含む）にディレクトリのパーミッションを確実に 0o755 へ戻すガード。
struct RestorePermissionsGuard {
    paths: Vec<PathBuf>,
}

impl RestorePermissionsGuard {
    fn new() -> Self {
        Self { paths: Vec::new() }
    }

    fn set_readonly(&mut self, path: &Path) {
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o555);
        fs::set_permissions(path, perms).unwrap();
        self.paths.push(path.to_path_buf());
    }

    fn restore_all(&mut self) {
        // 後から変更した親ディレクトリを先に 0o755 へ戻す
        for path in self.paths.drain(..).rev() {
            if let Ok(meta) = fs::metadata(&path) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = fs::set_permissions(&path, perms);
            }
        }
    }
}

impl Drop for RestorePermissionsGuard {
    fn drop(&mut self) {
        self.restore_all();
    }
}

// =============================================================================
// レビュー指摘 1: clone 完了・失敗処理と repo.setHarness の競合で
// clone_state / default_harness が上書き消失しないこと
// =============================================================================

#[tokio::test]
async fn gitops_review1_set_harness_race_with_clone_complete_and_fail() {
    let tmp = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(tmp.path(), "race-ok", &[]);
    let fail_git = tmp.path().join("fail-git");
    write_executable_script(
        &fail_git,
        r#"#!/bin/sh
if [ "$3" = "clone" ]; then
  echo "fatal: simulated failure" >&2
  exit 128
fi
exec git "$@"
"#,
    );

    // 1-A. clone 完了 vs repo.setHarness の競合を複数回繰り返して検証
    let mut h_ok = TestHarness::start().await;
    for i in 0..15 {
        let add_id = h_ok
            .send_request(
                "repo.add",
                serde_json::to_value(RepoAdd {
                    url: bare_path.to_string_lossy().into_owned(),
                    harness: HarnessKind::Pi,
                })
                .unwrap(),
            )
            .await;
        let (add_reply, mut events) = h_ok.wait_reply(&add_id).await;
        assert!(add_reply.error.is_none());
        let added: RepoAddResponse = serde_json::from_value(add_reply.data).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let gitops = Arc::clone(&h_ok.gitops);
        let ctx = h_ok.ctx.clone();
        let rid = added.repo_id.clone();
        let racer = tokio::spawn(async move {
            let mut n = 0u64;
            while !stop_clone.load(Ordering::Relaxed) {
                n += 1;
                let env = Envelope {
                    v: PROTOCOL_VERSION,
                    id: format!("race-ok-{i}-{n}"),
                    kind: "repo.setHarness".to_string(),
                    r#ref: None,
                    seq: None,
                    data: serde_json::to_value(RepoSetHarness {
                        repo_id: rid.clone(),
                        harness: HarnessKind::ClaudeCode,
                    })
                    .unwrap(),
                    error: None,
                };
                gitops.handle(&ctx, env).await;
            }
        });

        // cloneProgress(Done) が届くまで待つ
        let mut saw_done = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !saw_done {
            while let Some(ev) = (!events.is_empty()).then(|| events.remove(0)) {
                if ev.kind == "repo.cloneProgress"
                    && let Ok(p) = serde_json::from_value::<RepoCloneProgress>(ev.data)
                    && p.repo_id == added.repo_id
                    && p.phase == ClonePhase::Done
                {
                    saw_done = true;
                }
            }
            if saw_done {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "iteration {i}: Done が届きませんでした"
            );
            events.push(h_ok.recv_envelope(remaining).await);
        }

        // 完了直後の書き込みウィンドウと確実に重ねるため少しだけ回してから停止
        tokio::time::sleep(Duration::from_millis(15)).await;
        stop.store(true, Ordering::Relaxed);
        racer.await.unwrap();

        // 念のためバックグラウンドタスクの最終書き込み完了を少し待つ
        tokio::time::sleep(Duration::from_millis(20)).await;

        let rec = h_ok
            .store
            .get_repo(added.repo_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            rec.clone_state,
            RepoStatus::Ready,
            "iteration {i}: setHarness との競合で clone_state が cloning に戻ってはいけない"
        );
        assert_eq!(
            rec.default_harness,
            HarnessKind::ClaudeCode,
            "iteration {i}: clone 完了処理との競合で default_harness が失われてはいけない"
        );

        // cloning に戻っていないので削除も受け付けられること
        let del_id = h_ok
            .send_request(
                "repo.delete",
                serde_json::to_value(RepoDelete {
                    repo_id: added.repo_id,
                })
                .unwrap(),
            )
            .await;
        let (del_reply, _) = h_ok.wait_reply(&del_id).await;
        assert!(
            del_reply.error.is_none(),
            "iteration {i}: ready のはずが repo.delete に失敗: {:?}",
            del_reply.error
        );
    }

    // 1-B. clone 失敗 vs repo.setHarness の競合を複数回繰り返して検証
    let mut h_fail = TestHarness::start_with_git_bin(Some(fail_git), None).await;
    for i in 0..15 {
        let add_id = h_fail
            .send_request(
                "repo.add",
                serde_json::to_value(RepoAdd {
                    url: "https://example.invalid/race/fail.git".to_string(),
                    harness: HarnessKind::Pi,
                })
                .unwrap(),
            )
            .await;
        let (add_reply, mut events) = h_fail.wait_reply(&add_id).await;
        assert!(add_reply.error.is_none());
        let added: RepoAddResponse = serde_json::from_value(add_reply.data).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let gitops = Arc::clone(&h_fail.gitops);
        let ctx = h_fail.ctx.clone();
        let rid = added.repo_id.clone();
        let racer = tokio::spawn(async move {
            let mut n = 0u64;
            while !stop_clone.load(Ordering::Relaxed) {
                n += 1;
                let env = Envelope {
                    v: PROTOCOL_VERSION,
                    id: format!("race-fail-{i}-{n}"),
                    kind: "repo.setHarness".to_string(),
                    r#ref: None,
                    seq: None,
                    data: serde_json::to_value(RepoSetHarness {
                        repo_id: rid.clone(),
                        harness: HarnessKind::Opencode,
                    })
                    .unwrap(),
                    error: None,
                };
                gitops.handle(&ctx, env).await;
            }
        });

        let mut saw_failed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !saw_failed {
            while let Some(ev) = (!events.is_empty()).then(|| events.remove(0)) {
                if ev.kind == "repo.cloneProgress"
                    && ev
                        .error
                        .as_ref()
                        .is_some_and(|e| e.code == ErrorCode::CloneFailed)
                    && let Ok(p) = serde_json::from_value::<RepoCloneProgress>(ev.data)
                    && p.repo_id == added.repo_id
                {
                    saw_failed = true;
                }
            }
            if saw_failed {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "iteration {i}: CLONE_FAILED が届きませんでした"
            );
            events.push(h_fail.recv_envelope(remaining).await);
        }

        tokio::time::sleep(Duration::from_millis(10)).await;
        stop.store(true, Ordering::Relaxed);
        racer.await.unwrap();

        let rec = h_fail
            .store
            .get_repo(added.repo_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            rec.clone_state,
            RepoStatus::Failed,
            "iteration {i}: setHarness との競合で clone_state が cloning に戻ってはいけない"
        );
        assert_eq!(
            rec.default_harness,
            HarnessKind::Opencode,
            "iteration {i}: clone 失敗処理との競合で default_harness が失われてはいけない"
        );
    }
}

// =============================================================================
// レビュー指摘 2: clone 中にホストを再起動すると起動時に中断 clone を検出し、
// 途中実体を消して failed に変更し、repo.delete 可能にすること
// =============================================================================

#[tokio::test]
async fn gitops_review2_restart_recovers_interrupted_clones_and_cleans_partial_files() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    let repos_root = root.path().join("repos");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&repos_root).unwrap();

    let bare_path = create_local_bare_repo(root.path(), "healthy-repo", &[]);

    // 起動 1 回目: 正常リポジトリを 1 件 clone し、別リポジトリの clone 中にプロセスが落ちた状態を残す
    let (healthy_id, interrupted_id) = {
        let mut h1 = TestHarness::start_on_dirs(&data_dir, &repos_root, None, None, None).await;
        let healthy_id = clone_repo_and_wait_ready(&mut h1, &bare_path, HarnessKind::Pi).await;

        let interrupted_id = new_ulid();
        let partial_main = repos_root.join(&interrupted_id).join("main");
        fs::create_dir_all(&partial_main).unwrap();
        fs::write(partial_main.join("partial.tmp"), "halfway").unwrap();

        h1.store
            .put_repo(
                interrupted_id.clone(),
                RepoRecord {
                    name: "interrupted-repo".to_string(),
                    remote_url: "https://example.invalid/interrupted/repo.git".to_string(),
                    path: partial_main.to_string_lossy().into_owned(),
                    default_harness: HarnessKind::ClaudeCode,
                    clone_state: RepoStatus::Cloning,
                    created_at: 1000,
                },
            )
            .await
            .unwrap();

        // ホスト停止（DB ロック解放）
        h1.shutdown().await;
        (healthy_id, interrupted_id)
    };

    // 起動 2 回目: 同じ data_dir / repos_root で再起動
    let mut h2 = TestHarness::start_on_dirs(&data_dir, &repos_root, None, None, None).await;

    // 1. 中断された clone は failed になっており、正常リポジトリは ready のまま
    let list_id = h2.send_request("repo.list", serde_json::json!({})).await;
    let (list_reply, _) = h2.wait_reply(&list_id).await;
    assert!(list_reply.error.is_none());
    let list: RepoListResponse = serde_json::from_value(list_reply.data).unwrap();

    let interrupted = list
        .repos
        .iter()
        .find(|r| r.repo_id == interrupted_id)
        .expect("中断されたリポジトリが一覧に残っていること");
    assert_eq!(
        interrupted.status,
        RepoStatus::Failed,
        "起動時復旧で中断 clone は failed になること"
    );
    assert_eq!(
        interrupted.harness,
        HarnessKind::ClaudeCode,
        "default_harness は維持されること"
    );

    let healthy = list
        .repos
        .iter()
        .find(|r| r.repo_id == healthy_id)
        .expect("正常リポジトリが一覧に残っていること");
    assert_eq!(healthy.status, RepoStatus::Ready);

    // 2. 中断リポジトリの途中実体は削除され、正常リポジトリの実体は無傷
    assert!(
        !repos_root.join(&interrupted_id).exists(),
        "中断された clone の途中ディレクトリが起動時に削除されていること"
    );
    assert!(
        repos_root
            .join(&healthy_id)
            .join("main/README.md")
            .is_file(),
        "他リポジトリの実体が無傷であること"
    );

    // 3. failed になったため repo.delete で削除できること
    let del_id = h2
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: interrupted_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_reply, _) = h2.wait_reply(&del_id).await;
    assert!(
        del_reply.error.is_none(),
        "復旧後の repo.delete は成功すること: {:?}",
        del_reply.error
    );
    assert!(h2.store.get_repo(interrupted_id).await.unwrap().is_none());
}

// =============================================================================
// レビュー指摘 3: git の stderr 読み取り・終了待ち・worktree 操作にタイムアウトがあり、
// 超過時は子プロセスを終了・回収し、clone は途中実体削除＋CLONE_FAILED 通知、
// worktree は直列ディスパッチャの後続要求を止めないこと
// =============================================================================

#[tokio::test]
async fn gitops_review3_clone_and_worktree_timeout_kills_child_and_unblocks_dispatcher() {
    // 3-A. clone タイムアウト（stderr も終了も無期限にハングする git）
    let tmp = TempDir::new().unwrap();
    let pid_file = tmp.path().join("clone.pid");
    let hang_clone_git = tmp.path().join("hang-clone-git");
    write_executable_script(
        &hang_clone_git,
        &format!(
            r#"#!/bin/sh
dest=""
for arg in "$@"; do
  dest="$arg"
done
if [ "$3" = "clone" ]; then
  echo $$ > "{pid_file}"
  mkdir -p "$dest"
  echo "partial" > "$dest/partial.tmp"
  echo "Cloning into '$dest'..." >&2
  exec sleep 60
fi
exec git "$@"
"#,
            pid_file = pid_file.display()
        ),
    );

    let mut h_clone = TestHarness::start_with_options(
        Some(hang_clone_git),
        Some((Duration::from_millis(250), Duration::from_millis(250))),
        None,
    )
    .await;
    let add_id = h_clone
        .send_request(
            "repo.add",
            serde_json::to_value(RepoAdd {
                url: "https://example.invalid/hang/repo.git".to_string(),
                harness: HarnessKind::Pi,
            })
            .unwrap(),
        )
        .await;
    let (add_reply, mut events) = h_clone.wait_reply(&add_id).await;
    assert!(add_reply.error.is_none());
    let added: RepoAddResponse = serde_json::from_value(add_reply.data).unwrap();

    let mut got_clone_failed = false;
    let mut got_failed_changed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        while let Some(ev) = (!events.is_empty()).then(|| events.remove(0)) {
            if let Some(err) = &ev.error
                && err.code == ErrorCode::CloneFailed
                && let Some(ErrorDetails::CloneFailed(d)) = &err.details
            {
                assert!(!d.reason.is_empty());
                got_clone_failed = true;
            }
            if ev.kind == "repo.changed"
                && let Ok(changed) = serde_json::from_value::<RepoChanged>(ev.data)
                && changed
                    .repos
                    .iter()
                    .any(|r| r.repo_id == added.repo_id && r.status == RepoStatus::Failed)
            {
                got_failed_changed = true;
            }
        }
        if got_clone_failed && got_failed_changed {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "ハングした git clone がタイムアウトして CLONE_FAILED / failed になりませんでした"
        );
        let ev = timeout(remaining, h_clone.recv_envelope(remaining))
            .await
            .expect("ハングした git clone がタイムアウトしませんでした");
        events.push(ev);
    }

    // 途中実体が消えていること
    assert!(
        !h_clone.repos_root.join(&added.repo_id).exists(),
        "タイムアウト後に途中ディレクトリが消えていること"
    );

    // 起動した子プロセスが終了・回収されていること
    if let Ok(pid_str) = fs::read_to_string(&pid_file)
        && let Ok(pid) = pid_str.trim().parse::<i32>()
    {
        let alive = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
        assert!(
            !alive,
            "タイムアウトした子プロセス (pid={pid}) が終了していること"
        );
    }

    // 3-B. worktree 操作タイムアウト（直列ディスパッチャの後続要求が止まらないこと）
    let bare_path = create_local_bare_repo(tmp.path(), "wt-timeout-repo", &[]);
    let hang_wt_git = tmp.path().join("hang-wt-git");
    write_executable_script(
        &hang_wt_git,
        r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "worktree" ]; then
    exec sleep 60
  fi
done
exec git "$@"
"#,
    );

    let mut h_wt = TestHarness::start_with_options(
        Some(hang_wt_git),
        Some((Duration::from_secs(10), Duration::from_millis(250))),
        None,
    )
    .await;
    let repo_id = clone_repo_and_wait_ready(&mut h_wt, &bare_path, HarnessKind::Pi).await;

    let create_id = h_wt
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "feat/hang".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    // 直列ディスパッチャに後続要求を積む
    let list_id = h_wt.send_request("repo.list", serde_json::json!({})).await;

    let create_reply = timeout(Duration::from_secs(2), h_wt.wait_reply(&create_id))
        .await
        .expect("ハングした tree.create がタイムアウトしませんでした")
        .0;
    assert!(
        create_reply.error.is_some(),
        "タイムアウトした tree.create はエラーを返すこと"
    );

    let list_reply = timeout(Duration::from_secs(2), h_wt.wait_reply(&list_id))
        .await
        .expect("後続の repo.list がブロックされずに応答すること")
        .0;
    assert!(
        list_reply.error.is_none(),
        "後続の repo.list が正常に応答すること: {:?}",
        list_reply.error
    );
}

// =============================================================================
// レビュー指摘 4: 実体削除に失敗したときはエラーを返し、DB の参照を保持して
// 追跡可能なままにすること（tree.delete・repo.delete 両方）
// =============================================================================

#[tokio::test]
async fn gitops_review4_delete_preserves_db_when_disk_removal_fails() {
    let bare_dir = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(bare_dir.path(), "perm-repo", &[]);

    let mut h = TestHarness::start().await;
    let repo_id = clone_repo_and_wait_ready(&mut h, &bare_path, HarnessKind::Pi).await;

    // ワークツリーを作成し、履歴も保存しておく
    let create_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "feat/locked".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    let (create_reply, _) = h.wait_reply(&create_id).await;
    assert!(create_reply.error.is_none());
    let wt: WorktreeInfo = serde_json::from_value(create_reply.data).unwrap();
    let session_id = wt.session_id.unwrap();

    h.store
        .append_message(
            repo_id.clone(),
            session_id.clone(),
            NewMessage {
                role: HistRole::User,
                kind: HistKind::Chat,
                content: "must survive failed delete".to_string(),
                harness: Some(HarnessKind::Pi),
                model: None,
                effort: None,
                status: HistStatus::Complete,
                exit_code: None,
                output_bytes: None,
                output_truncated: None,
                created_at: 3000,
            },
        )
        .await
        .unwrap();

    let wt_rec = h
        .store
        .get_worktree(repo_id.clone(), "feat/locked".to_string())
        .await
        .unwrap()
        .unwrap();
    let wt_path = PathBuf::from(&wt_rec.path);
    assert!(wt_path.join("README.md").is_file());

    // 4-A. tree.delete: wt_path を読み取り専用にして削除失敗を発生させる
    let mut perm_guard = RestorePermissionsGuard::new();
    perm_guard.set_readonly(&wt_path);
    if let Some(parent) = wt_path.parent() {
        perm_guard.set_readonly(parent);
    }

    let del_wt_id = h
        .send_request(
            "tree.delete",
            serde_json::to_value(TreeDelete {
                session_id: session_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_wt_reply, _) = h.wait_reply(&del_wt_id).await;
    assert!(
        del_wt_reply.error.is_some(),
        "実体削除に失敗した tree.delete はエラー応答すること"
    );

    // 実体も DB の wt / sess / msg も残っており追跡可能であること
    assert!(wt_path.exists(), "削除できなかった実体が残っていること");
    assert!(
        h.store
            .get_worktree(repo_id.clone(), "feat/locked".to_string())
            .await
            .unwrap()
            .is_some(),
        "tree.delete 失敗時は wt を DB に保持すること"
    );
    assert!(
        h.store
            .find_session(session_id.clone())
            .await
            .unwrap()
            .is_some(),
        "tree.delete 失敗時は sess を DB に保持すること"
    );
    let msgs = h
        .store
        .list_messages_latest(session_id.clone(), 10)
        .await
        .unwrap();
    assert_eq!(
        msgs.messages.len(),
        1,
        "tree.delete 失敗時は履歴も DB に保持すること"
    );

    // 権限を戻して再実行すれば正常に消えること
    perm_guard.restore_all();
    let del_wt_retry = h
        .send_request(
            "tree.delete",
            serde_json::to_value(TreeDelete {
                session_id: session_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_wt_retry_reply, _) = h.wait_reply(&del_wt_retry).await;
    assert!(
        del_wt_retry_reply.error.is_none(),
        "権限回復後の tree.delete は成功すること: {:?}",
        del_wt_retry_reply.error
    );
    assert!(!wt_path.exists());
    assert!(h.store.find_session(session_id).await.unwrap().is_none());

    // 4-B. repo.delete: リポジトリ実体を削除できないようにしてエラー応答＋DB 保持を検証
    let repo_container = h.repos_root.join(&repo_id);
    let main_dir = repo_container.join("main");
    perm_guard.set_readonly(&main_dir);
    perm_guard.set_readonly(&repo_container);

    let del_repo_id = h
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_repo_reply, _) = h.wait_reply(&del_repo_id).await;
    assert!(
        del_repo_reply.error.is_some(),
        "実体削除に失敗した repo.delete はエラー応答すること"
    );

    // 実体も DB の repo / wt / sess も残っており追跡可能であること
    assert!(repo_container.exists());
    assert!(
        h.store.get_repo(repo_id.clone()).await.unwrap().is_some(),
        "repo.delete 失敗時は repo を DB に保持すること"
    );
    assert!(
        !h.store
            .list_worktrees(repo_id.clone())
            .await
            .unwrap()
            .is_empty(),
        "repo.delete 失敗時は wt を DB に保持すること"
    );

    // 権限を戻して再実行すれば正常に消えること
    perm_guard.restore_all();
    let del_repo_retry = h
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_repo_retry_reply, _) = h.wait_reply(&del_repo_retry).await;
    assert!(
        del_repo_retry_reply.error.is_none(),
        "権限回復後の repo.delete は成功すること: {:?}",
        del_repo_retry_reply.error
    );
    assert!(!repo_container.exists());
    assert!(h.store.get_repo(repo_id).await.unwrap().is_none());
}

// =============================================================================
// レビュー指摘 5: メイン wt / sess 作成と ready 保存を 1 トランザクションで確定し、
// 保存失敗時は ready にせず done も通知せず失敗扱いにすること
// =============================================================================

#[tokio::test]
async fn gitops_review5_clone_save_failure_rolls_back_ready_and_skips_done() {
    let tmp = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(tmp.path(), "tx-fail-repo", &[]);
    let started_flag = tmp.path().join("started");
    let release_flag = tmp.path().join("release");
    let gate_git = tmp.path().join("gate-git");
    write_executable_script(
        &gate_git,
        &format!(
            r#"#!/bin/sh
if [ "$3" = "clone" ]; then
  touch "{started}"
  while [ ! -f "{release}" ]; do
    sleep 0.02
  done
fi
exec git "$@"
"#,
            started = started_flag.display(),
            release = release_flag.display()
        ),
    );

    let mut h = TestHarness::start_with_git_bin(Some(gate_git), None).await;

    let add_id = h
        .send_request(
            "repo.add",
            serde_json::to_value(RepoAdd {
                url: bare_path.to_string_lossy().into_owned(),
                harness: HarnessKind::Pi,
            })
            .unwrap(),
        )
        .await;
    let (add_reply, mut events) = h.wait_reply(&add_id).await;
    assert!(add_reply.error.is_none());
    let added: RepoAddResponse = serde_json::from_value(add_reply.data).unwrap();

    // clone がゲートに到達するまで待つ
    let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !started_flag.exists() {
        assert!(
            tokio::time::Instant::now() < wait_deadline,
            "clone が開始されませんでした"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // メインワークツリーの作成が重複エラーで失敗するよう競合エントリを注入する
    h.store
        .put_worktree(
            added.repo_id.clone(),
            "main".to_string(),
            WorktreeRecord {
                path: h
                    .repos_root
                    .join(&added.repo_id)
                    .join("main")
                    .to_string_lossy()
                    .into_owned(),
                session_id: String::new(),
                created_at: 1,
            },
        )
        .await
        .unwrap();

    // clone を解放
    fs::write(&release_flag, "go").unwrap();

    let mut saw_done = false;
    let mut saw_ready = false;
    let mut saw_clone_failed = false;
    let mut saw_failed_changed = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        while let Some(ev) = (!events.is_empty()).then(|| events.remove(0)) {
            if ev.kind == "repo.cloneProgress" {
                if ev
                    .error
                    .as_ref()
                    .is_some_and(|e| e.code == ErrorCode::CloneFailed)
                {
                    saw_clone_failed = true;
                }
                if let Ok(p) = serde_json::from_value::<RepoCloneProgress>(ev.data.clone())
                    && p.repo_id == added.repo_id
                    && p.phase == ClonePhase::Done
                {
                    saw_done = true;
                }
            }
            if ev.kind == "repo.changed"
                && let Ok(changed) = serde_json::from_value::<RepoChanged>(ev.data)
                && let Some(r) = changed.repos.iter().find(|r| r.repo_id == added.repo_id)
            {
                if r.status == RepoStatus::Ready {
                    saw_ready = true;
                }
                if r.status == RepoStatus::Failed {
                    saw_failed_changed = true;
                }
            }
        }
        if (saw_clone_failed && saw_failed_changed) || saw_ready {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "保存失敗時の CLONE_FAILED / failed が届きませんでした"
        );
        events.push(h.recv_envelope(remaining).await);
    }

    assert!(
        !saw_done,
        "メイン wt / sess 保存失敗時に ClonePhase::Done を通知してはいけない"
    );
    assert!(
        !saw_ready,
        "メイン wt / sess 保存失敗時に RepoStatus::Ready を通知してはいけない"
    );
    assert!(
        saw_clone_failed,
        "メイン wt / sess 保存失敗時は CLONE_FAILED を通知すること"
    );

    let stored = h
        .store
        .get_repo(added.repo_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.clone_state,
        RepoStatus::Failed,
        "DB 保存失敗時は ready ではなく failed になること"
    );
    assert!(
        !h.repos_root.join(&added.repo_id).exists(),
        "DB 保存失敗時は clone 先の途中ディレクトリを片付けること"
    );

    // complete_repo_clone のトランザクション原子性も直接検証する:
    // sess 衝突で失敗した場合、wt も ready 状態も一切コミットされないこと
    let atomic_repo_id = new_ulid();
    let existing_sid = new_ulid();
    h.store
        .put_repo(
            atomic_repo_id.clone(),
            RepoRecord {
                name: "atomic-check".to_string(),
                remote_url: "https://example.invalid/atomic.git".to_string(),
                path: "/tmp/atomic/main".to_string(),
                default_harness: HarnessKind::ClaudeCode,
                clone_state: RepoStatus::Cloning,
                created_at: 10,
            },
        )
        .await
        .unwrap();
    h.store
        .create_worktree_with_session(
            atomic_repo_id.clone(),
            "other".to_string(),
            existing_sid.clone(),
            "/tmp/atomic/other".to_string(),
            10,
        )
        .await
        .unwrap();

    let err = h
        .store
        .complete_repo_clone(
            atomic_repo_id.clone(),
            "main".to_string(),
            existing_sid,
            "/tmp/atomic/main".to_string(),
            20,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            crate::store::error::StoreError::SessionAlreadyExists(_)
        ),
        "セッション ID 衝突で complete_repo_clone が失敗すること: {err:?}"
    );
    assert!(
        h.store
            .get_worktree(atomic_repo_id.clone(), "main".to_string())
            .await
            .unwrap()
            .is_none(),
        "トランザクション失敗時に main の wt が残らないこと"
    );
    let atomic_repo = h.store.get_repo(atomic_repo_id).await.unwrap().unwrap();
    assert_eq!(
        atomic_repo.clone_state,
        RepoStatus::Cloning,
        "トランザクション失敗時に ready へ変わらないこと"
    );
    assert_eq!(atomic_repo.default_harness, HarnessKind::ClaudeCode);
}

// =============================================================================
// 再レビュー指摘: run_git_output_until で git 本体が先に終了し、子孫プロセスが
// stdout / stderr パイプを保持したままタイムアウトした場合も保存した PGID で
// 子孫プロセスを終了させ、無関係な別プロセスには影響しないこと
// =============================================================================

#[cfg(unix)]
struct KillPidOnDrop(Option<i32>);

#[cfg(unix)]
impl Drop for KillPidOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take()
            && pid > 0
        {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn gitops_run_git_output_until_kills_descendant_holding_pipes_after_main_exits() {
    let tmp = TempDir::new().unwrap();
    let parent_pid_file = tmp.path().join("parent.pid");
    let helper_pid_file = tmp.path().join("helper.pid");
    let script_path = tmp.path().join("exit-with-helper.sh");

    write_executable_script(
        &script_path,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$$" > "{parent}.tmp"
mv "{parent}.tmp" "{parent}"
sleep 60 &
helper_pid=$!
printf '%s\n' "$helper_pid" > "{helper}.tmp"
mv "{helper}.tmp" "{helper}"
echo "main-exiting"
exit 0
"#,
            parent = parent_pid_file.display(),
            helper = helper_pid_file.display(),
        ),
    );

    // 無関係な別プロセスグループの子プロセスを用意し、巻き添えで終了しないことも確かめる
    let mut bystander_cmd = build_git_command(Path::new("sleep"));
    bystander_cmd.arg("60");
    let mut bystander = bystander_cmd.spawn().unwrap();
    let bystander_pid = i32::try_from(bystander.id().expect("bystander pid")).unwrap();
    let _bystander_guard = KillPidOnDrop(Some(bystander_pid));

    let cmd = build_git_command(&script_path);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    let res = run_git_output_until(cmd, deadline).await;

    let helper_pid: i32 = fs::read_to_string(&helper_pid_file)
        .expect("子孫プロセスの PID ファイルが書かれていること")
        .trim()
        .parse()
        .expect("helper PID が整数であること");
    let mut helper_guard = KillPidOnDrop(Some(helper_pid));

    let parent_pid: i32 = fs::read_to_string(&parent_pid_file)
        .expect("親プロセスの PID ファイルが書かれていること")
        .trim()
        .parse()
        .expect("parent PID が整数であること");

    assert!(
        matches!(res, Err(GitExecError::Timeout)),
        "子孫がパイプを保持したままの場合はタイムアウトになること: {res:?}"
    );

    // SIGKILL 配信後の回収の微小な遅延だけ待つ（最大 400ms）
    let mut helper_gone = false;
    for _ in 0..40 {
        match nix::sys::signal::kill(nix::unistd::Pid::from_raw(helper_pid), None) {
            Err(nix::errno::Errno::ESRCH) => {
                helper_gone = true;
                break;
            }
            _ => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
    assert!(
        helper_gone,
        "本体終了後にパイプを保持していた子孫プロセス (pid={helper_pid}) がタイムアウト時に killpg で終了していること"
    );
    helper_guard.0 = None;

    // 本体プロセスも回収されていること
    let parent_alive = nix::sys::signal::kill(nix::unistd::Pid::from_raw(parent_pid), None).is_ok();
    assert!(
        !parent_alive,
        "タイムアウトした本体プロセス (pid={parent_pid}) が終了・回収されていること"
    );

    // 無関係な別プロセスは生存したままであること
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(bystander_pid), None).is_ok(),
        "無関係な別プロセス (pid={bystander_pid}) を誤って殺していないこと"
    );
    let _ = bystander.kill().await;
}

#[cfg(unix)]
#[tokio::test]
async fn gitops_terminate_and_reap_child_handles_esrch_and_skips_own_pgid() {
    // 1. 既に終了・回収されて PGID が存在しない（ESRCH）ケース
    let mut short_cmd = build_git_command(Path::new("/bin/sh"));
    short_cmd.args(["-c", "exit 0"]);
    let mut short_child = short_cmd.spawn().unwrap();
    let dead_pgid = SavedPgid::from_child(&short_child);
    let status = short_child.wait().await.unwrap();
    assert!(status.success());

    let raw_dead_pgid = dead_pgid.pgid.expect("spawn 直後に PGID が取得できること");
    assert_eq!(
        nix::sys::signal::killpg(raw_dead_pgid, None),
        Err(nix::errno::Errno::ESRCH),
        "対象 PGID が既に終了している（ESRCH）こと"
    );

    // 無関係な別プロセスが影響を受けないこと
    let mut bystander_cmd = build_git_command(Path::new("sleep"));
    bystander_cmd.arg("60");
    let mut bystander = bystander_cmd.spawn().unwrap();
    let bystander_pid = i32::try_from(bystander.id().expect("bystander pid")).unwrap();
    let _bystander_guard = KillPidOnDrop(Some(bystander_pid));

    terminate_and_reap_child(&mut short_child, dead_pgid).await;

    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(bystander_pid), None).is_ok(),
        "ESRCH 時に無関係な別プロセス (pid={bystander_pid}) を誤って殺していないこと"
    );

    // 2. 万一自プロセスグループと同じ PGID が渡されても自グループへ killpg しないこと
    let own_pgid = SavedPgid {
        pgid: Some(nix::unistd::getpgrp()),
    };
    terminate_and_reap_child(&mut short_child, own_pgid).await;

    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(bystander_pid), None).is_ok(),
        "自 PGID ガード後も無関係な別プロセスが生存していること"
    );
    let _ = bystander.kill().await;
}

// =============================================================================
// 監査対応: URL 検証・削除範囲・出力上限
// =============================================================================

#[test]
fn gitops_validate_repo_url_allows_only_remote_forms() {
    for ok in [
        "https://github.com/org/repo.git",
        "ssh://git@github.com/org/repo.git",
        "ssh://git@host:2222/org/repo.git",
        "git@github.com:org/repo.git",
        "user@host.example:path/to/repo",
    ] {
        assert!(validate_repo_url(ok, false), "許可されること: {ok}");
    }
    for ng in [
        "",
        "-uhttps://x",
        "file:///etc/repo",
        "/tmp/repo",
        "./repo",
        "../repo",
        "repo",
        "ext::sh -c touch% /tmp/pwned",
        "ext::ssh",
        "http://example.com/repo.git",
        "git://example.com/repo.git",
        "fd::17",
        "host:path",
        "https://",
        "https://-oProxyCommand=x/repo",
        "git@-oProxy:repo",
        "https://host/repo\nx",
        "C:/repo",
    ] {
        assert!(!validate_repo_url(ng, false), "拒否されること: {ng:?}");
    }
    // テスト用フラグがあるときだけ絶対パスのローカルを許す
    assert!(validate_repo_url("/tmp/repo", true));
    assert!(!validate_repo_url("file:///tmp/repo", true));
    assert!(!validate_repo_url("ext::sh", true));
}

#[tokio::test]
async fn gitops_repo_add_rejects_local_url_without_test_flag() {
    let root = TempDir::new().unwrap();
    let store = StoreHandle::open(root.path().join("remoru.redb"))
        .await
        .unwrap();
    let gitops = GitOps::new(store.clone()).with_allow_local_urls(false);
    assert!(!gitops.allow_local_urls);
    assert!(
        GitOps::new(store).allow_local_urls,
        "テストビルドでは既定で許可"
    );
}

#[test]
fn gitops_delete_target_must_stay_under_repo_container() {
    let tmp = TempDir::new().unwrap();
    let repos_root = tmp.path().join("repos");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(repos_root.join("R1").join("main")).unwrap();
    fs::create_dir_all(repos_root.join("R1").join("worktrees").join("w1")).unwrap();
    fs::create_dir_all(repos_root.join("R2").join("main")).unwrap();
    fs::create_dir_all(outside.join("R1").join("main")).unwrap();

    // 正常: <root>/R1/main → <root>/R1
    assert_eq!(
        owned_repo_cleanup_target(&repos_root, "R1", &repos_root.join("R1").join("main")),
        Ok(Some(repos_root.join("R1")))
    );
    // 配下のワークツリー
    let wt = repos_root.join("R1").join("worktrees").join("w1");
    assert_eq!(
        checked_delete_target(&repos_root, "R1", &wt),
        Ok(Some(wt.clone()))
    );
    // 実体が無ければ消すものなし
    assert_eq!(
        checked_delete_target(&repos_root, "R1", &repos_root.join("R1").join("gone")),
        Ok(None)
    );
    // 別リポジトリ・保存先の外・.. による脱出・保存先そのものは拒否
    assert!(
        owned_repo_cleanup_target(&repos_root, "R1", &outside.join("R1").join("main")).is_err()
    );
    assert!(checked_delete_target(&repos_root, "R1", &repos_root.join("R2").join("main")).is_err());
    assert!(checked_delete_target(&repos_root, "R1", &outside).is_err());
    assert!(
        checked_delete_target(
            &repos_root,
            "R1",
            &repos_root.join("R1").join("..").join("R2")
        )
        .is_err()
    );
    assert!(checked_delete_target(&repos_root, "R1", &repos_root).is_err());
    assert!(checked_delete_target(&repos_root, "..", &repos_root.join("..")).is_err());

    // 保存先の中のシンボリックリンク経由で外を指す親ディレクトリは拒否
    let link = repos_root.join("R1").join("link");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(checked_delete_target(&repos_root, "R1", &link.join("R1")).is_err());
    // 末端のリンクそのものは配下なので許す（削除はリンクだけ消える）
    assert_eq!(
        checked_delete_target(&repos_root, "R1", &link),
        Ok(Some(link.clone()))
    );
    assert!(outside.join("R1").join("main").exists());
}

#[tokio::test]
async fn gitops_repo_and_tree_delete_refuse_paths_outside_repos_root() {
    let mut h = TestHarness::start().await;
    let outside = TempDir::new().unwrap();
    let victim_repo = outside.path().join("victim-repo");
    let victim_wt = outside.path().join("victim-wt");
    fs::create_dir_all(&victim_repo).unwrap();
    fs::create_dir_all(&victim_wt).unwrap();
    fs::write(victim_repo.join("keep.txt"), "x").unwrap();
    fs::write(victim_wt.join("keep.txt"), "x").unwrap();

    let repo_id = new_ulid();
    let session_id = new_ulid();
    h.store
        .put_repo(
            repo_id.clone(),
            RepoRecord {
                name: "victim".to_string(),
                remote_url: "https://example.invalid/victim.git".to_string(),
                path: victim_repo.to_string_lossy().into_owned(),
                default_harness: HarnessKind::Pi,
                clone_state: RepoStatus::Ready,
                created_at: 1,
            },
        )
        .await
        .unwrap();
    h.store
        .create_worktree_with_session(
            repo_id.clone(),
            "feat".to_string(),
            session_id.clone(),
            victim_wt.to_string_lossy().into_owned(),
            1,
        )
        .await
        .unwrap();

    // tree.delete: 保存先の外のワークツリーは消さずにエラー
    let del_id = h
        .send_request(
            "tree.delete",
            serde_json::to_value(TreeDelete {
                session_id: session_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (reply, _) = h.wait_reply(&del_id).await;
    assert!(reply.error.is_some(), "tree.delete はエラーになること");
    assert!(victim_wt.join("keep.txt").exists());
    assert!(
        h.store
            .get_worktree(repo_id.clone(), "feat".to_string())
            .await
            .unwrap()
            .is_some()
    );

    // repo.delete: 保存先の外の実体は消さずにエラー、DB も保持
    let del_id = h
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (reply, _) = h.wait_reply(&del_id).await;
    assert!(reply.error.is_some(), "repo.delete はエラーになること");
    assert!(victim_repo.join("keep.txt").exists());
    assert!(victim_wt.join("keep.txt").exists());
    assert!(h.store.get_repo(repo_id).await.unwrap().is_some());
}

#[test]
fn gitops_cap_pending_drops_overflow() {
    let mut pending = vec![b'a'; 100];
    cap_pending(&mut pending, 64);
    assert_eq!(pending.len(), 64);
    let mut small = vec![b'a'; 10];
    cap_pending(&mut small, 64);
    assert_eq!(small.len(), 10);
}

#[tokio::test]
async fn gitops_read_capped_keeps_head_and_drains_rest() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let out = read_capped(&data[..], 10_000).await;
    assert_eq!(out, data[..10_000]);
    let out = read_capped(&data[..], 1_000_000).await;
    assert_eq!(out, data);
}

// =============================================================================
// ディスパッチャ: repo.* / tree.* は専用キューで順に処理し、他はその場で処理する
// =============================================================================

/// 呼ばれた順を記録し、ゲートが開くまで待ってから応答するテスト用ハンドラ。
struct RecordingHandler {
    name: &'static str,
    log: Arc<std::sync::Mutex<Vec<String>>>,
    gate: Option<Arc<tokio::sync::Notify>>,
    panic: bool,
}

#[async_trait]
impl MessageHandler for RecordingHandler {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope) {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:start", self.name));
        if self.panic {
            panic!("テスト用ハンドラの panic");
        }
        if let Some(gate) = &self.gate {
            gate.notified().await;
        }
        self.log.lock().unwrap().push(format!("{}:end", self.name));
        ctx.reply_ok(&envelope, serde_json::json!({ "name": self.name }))
            .await;
    }
}

fn recording(
    name: &'static str,
    log: &Arc<std::sync::Mutex<Vec<String>>>,
    gate: Option<Arc<tokio::sync::Notify>>,
    panic: bool,
) -> Arc<dyn MessageHandler> {
    Arc::new(RecordingHandler {
        name,
        log: Arc::clone(log),
        gate,
        panic,
    })
}

#[tokio::test]
async fn dispatcher_serial_queue_does_not_block_shell_and_keeps_gitops_order() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let gate = Arc::new(tokio::sync::Notify::new());
    let mut h = TestHarness::start_with_exact_handlers(
        Some((
            "shell.",
            Arc::new(DummyShellHandler) as Arc<dyn MessageHandler>,
        )),
        vec![
            (
                "repo.slow",
                recording("slow", &log, Some(Arc::clone(&gate)), false),
            ),
            ("tree.fast", recording("fast", &log, None, false)),
        ],
    )
    .await;

    let slow_id = h.send_request("repo.slow", serde_json::json!({})).await;
    let fast_id = h.send_request("tree.fast", serde_json::json!({})).await;
    let abort_id = h.send_request("shell.abort", serde_json::json!({})).await;

    // 遅い gitops が処理中でも shell.* は即時に応答されること
    let shell_reply = timeout(Duration::from_secs(2), h.wait_reply(&abort_id))
        .await
        .expect("gitops の処理中に shell.* が待たされた")
        .0;
    assert!(shell_reply.error.is_none());
    assert_eq!(
        *log.lock().unwrap(),
        vec!["slow:start".to_string()],
        "2 件目の gitops は 1 件目が終わるまで始まらないこと"
    );

    // ゲートを開けると、gitops は受信順に 1 件ずつ処理されること
    gate.notify_one();
    let (slow_reply, _) = h.wait_reply(&slow_id).await;
    assert!(slow_reply.error.is_none());
    let (fast_reply, _) = h.wait_reply(&fast_id).await;
    assert!(fast_reply.error.is_none());
    assert_eq!(
        *log.lock().unwrap(),
        vec!["slow:start", "slow:end", "fast:start", "fast:end"]
    );
    h.shutdown().await;
}

#[tokio::test]
async fn dispatcher_serial_worker_survives_handler_panic() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut h = TestHarness::start_with_exact_handlers(
        None,
        vec![
            ("repo.boom", recording("boom", &log, None, true)),
            ("repo.after", recording("after", &log, None, false)),
        ],
    )
    .await;

    let boom_id = h.send_request("repo.boom", serde_json::json!({})).await;
    let after_id = h.send_request("repo.after", serde_json::json!({})).await;

    let (boom_reply, _) = h.wait_reply(&boom_id).await;
    assert_eq!(
        boom_reply
            .error
            .expect("panic した要求には INTERNAL を返す")
            .code,
        ErrorCode::Internal
    );
    let (after_reply, _) = h.wait_reply(&after_id).await;
    assert!(
        after_reply.error.is_none(),
        "panic の後も次の要求が処理されること: {:?}",
        after_reply.error
    );
    assert_eq!(
        *log.lock().unwrap(),
        vec!["boom:start", "after:start", "after:end"]
    );
    h.shutdown().await;
}

// =============================================================================
// 実行中のシェルがあるワークツリー・リポジトリの削除
// =============================================================================

/// `sleep 30` を `session_id` で実行し、PID を `pid_file` から読んで返す。
async fn start_sleep_shell(h: &mut TestHarness, session_id: &str, pid_file: &Path) -> i32 {
    let exec_id = h
        .send_request(
            "shell.exec",
            serde_json::to_value(remoru_protocol::chat::ShellExec {
                session_id: session_id.to_string(),
                command: format!("echo $$ > '{}'; exec sleep 30", pid_file.display()),
            })
            .unwrap(),
        )
        .await;
    let (reply, _) = h.wait_reply(&exec_id).await;
    assert!(reply.error.is_none(), "shell.exec error: {:?}", reply.error);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(s) = fs::read_to_string(pid_file)
            && let Ok(pid) = s.trim().parse::<i32>()
        {
            return pid;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "シェルの PID が書かれない"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn process_alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

fn aborted_exits(events: &[Envelope]) -> Vec<remoru_protocol::chat::ShellExit> {
    events
        .iter()
        .filter(|e| e.kind == "shell.exit")
        .map(|e| {
            serde_json::from_value::<remoru_protocol::chat::ShellExit>(e.data.clone()).unwrap()
        })
        .filter(|x| x.status == remoru_protocol::chat::ShellExitStatus::Aborted)
        .collect()
}

#[tokio::test]
async fn tree_delete_aborts_running_shell_before_removing() {
    let tmp = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(tmp.path(), "run-del-wt", &[]);
    let mut h = TestHarness::start_full().await;
    let repo_id = clone_repo_and_wait_ready(&mut h, &bare_path, HarnessKind::Pi).await;

    let create_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "feat/running".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    let (create_reply, _) = h.wait_reply(&create_id).await;
    let wt: WorktreeInfo = serde_json::from_value(create_reply.data).unwrap();
    let session_id = wt.session_id.unwrap();
    let wt_rec = h
        .store
        .get_worktree(repo_id.clone(), "feat/running".to_string())
        .await
        .unwrap()
        .unwrap();
    let wt_path = PathBuf::from(&wt_rec.path);

    let pid = start_sleep_shell(&mut h, &session_id, &tmp.path().join("wt.pid")).await;
    assert!(process_alive(pid));

    let del_id = h
        .send_request(
            "tree.delete",
            serde_json::to_value(TreeDelete {
                session_id: session_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_reply, events) = h.wait_reply(&del_id).await;
    assert!(
        del_reply.error.is_none(),
        "tree.delete error: {:?}",
        del_reply.error
    );
    let exits = aborted_exits(&events);
    assert_eq!(
        exits.len(),
        1,
        "削除の応答より前に shell.exit(aborted) が出ること"
    );
    assert_eq!(exits[0].session_id, session_id);
    assert!(!process_alive(pid), "シェルのプロセスが消えていること");
    assert!(!wt_path.exists(), "ワークツリーが消えていること");
    assert!(h.store.find_session(session_id).await.unwrap().is_none());
    h.shutdown().await;
}

#[tokio::test]
async fn repo_delete_aborts_running_shells_in_all_sessions() {
    let tmp = TempDir::new().unwrap();
    let bare_path = create_local_bare_repo(tmp.path(), "run-del-repo", &[]);
    let mut h = TestHarness::start_full().await;
    let repo_id = clone_repo_and_wait_ready(&mut h, &bare_path, HarnessKind::Pi).await;

    let create_id = h
        .send_request(
            "tree.create",
            serde_json::to_value(TreeCreate {
                repo_id: repo_id.clone(),
                branch: "feat/running".to_string(),
                base_branch: "main".to_string(),
            })
            .unwrap(),
        )
        .await;
    let (create_reply, _) = h.wait_reply(&create_id).await;
    assert!(create_reply.error.is_none());

    let worktrees: Vec<_> = h
        .store
        .list_worktrees(repo_id.clone())
        .await
        .unwrap()
        .into_iter()
        .filter(|wt| !wt.record.session_id.is_empty())
        .collect();
    assert!(
        !worktrees.is_empty(),
        "セッションのあるワークツリーがあること"
    );
    let mut pids = Vec::new();
    for (i, wt) in worktrees.iter().enumerate() {
        let pid_file = tmp.path().join(format!("repo-{i}.pid"));
        pids.push(start_sleep_shell(&mut h, &wt.record.session_id, &pid_file).await);
    }

    let del_id = h
        .send_request(
            "repo.delete",
            serde_json::to_value(RepoDelete {
                repo_id: repo_id.clone(),
            })
            .unwrap(),
        )
        .await;
    let (del_reply, events) = h.wait_reply(&del_id).await;
    assert!(
        del_reply.error.is_none(),
        "repo.delete error: {:?}",
        del_reply.error
    );
    let mut exited: Vec<String> = aborted_exits(&events)
        .into_iter()
        .map(|x| x.session_id)
        .collect();
    exited.sort();
    let mut expected: Vec<String> = worktrees
        .iter()
        .map(|wt| wt.record.session_id.clone())
        .collect();
    expected.sort();
    assert_eq!(
        exited, expected,
        "配下の全セッションで shell.exit(aborted) が出ること"
    );
    for pid in pids {
        assert!(!process_alive(pid), "シェルのプロセスが消えていること");
    }
    assert!(!h.repos_root.join(&repo_id).exists());
    assert!(h.store.get_repo(repo_id).await.unwrap().is_none());
    h.shutdown().await;
}
