//! 実ホストとの結合テスト。先に `cargo build -p remoru-host` を実行する。
//! HTTPS 形式の URL は Git の一時設定でローカルリポジトリへ置換する。
use remoru_client::{
    app::{AppModel, BannerKind, Effect},
    config::{self, Config, Language},
    conn::{self, ConnCommand},
    main_model::Cx,
    modals::ModalKind,
};
use remoru_protocol::{HarnessKind, repo::RepoStatus};
use std::{
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    sync::mpsc,
    time::{Instant, timeout},
};

struct Host {
    child: Option<Child>,
    dir: TempDir,
    port: u16,
    binary: PathBuf,
}
impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.git");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "-b", "main"]);
        git(
            &source,
            &[
                "-c",
                "user.name=E2E",
                "-c",
                "user.email=e2e@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        let cfg = dir.path().join("gitconfig");
        std::fs::write(
            &cfg,
            format!(
                "[url \"{}\"]\n\tinsteadOf = https://e2e.invalid/source.git\n",
                source.display()
            ),
        )
        .unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let binary =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/remoru-host");
        assert!(
            binary.exists(),
            "先に cargo build -p remoru-host を実行してください"
        );
        let mut host = Self {
            child: None,
            dir,
            port,
            binary,
        };
        host.start();
        host
    }
    fn start(&mut self) {
        self.child = Some(
            Command::new(&self.binary)
                .args(["host", "serve"])
                .env("REMORU_DATA_DIR", self.dir.path().join("data"))
                .env("REMORU_PORT", self.port.to_string())
                .env("HOME", self.dir.path())
                .env("GIT_CONFIG_GLOBAL", self.dir.path().join("gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_ALLOW_PROTOCOL", "file")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
    }
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    async fn ready(&self) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(token) = std::fs::read_to_string(self.dir.path().join("data/token"))
                && tokio::net::TcpStream::connect(("127.0.0.1", self.port))
                    .await
                    .is_ok()
            {
                return token.trim().into();
            }
            assert!(Instant::now() < deadline, "host did not start");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}
fn git(dir: &std::path::Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
}
struct Client {
    model: AppModel,
    tx: mpsc::UnboundedSender<ConnCommand>,
    rx: mpsc::UnboundedReceiver<conn::ConnEnvelope>,
    seen: Vec<String>,
}
impl Client {
    async fn connect(host: &Host) -> Self {
        let token = host.ready().await;
        let mut model = AppModel::new(Config::default(), Language::En);
        let (tx, commands) = mpsc::unbounded_channel();
        let (events, rx) = mpsc::unbounded_channel();
        let opts = conn::task::ConnOptions {
            backoff_initial: Duration::from_millis(100),
            backoff_max: Duration::from_millis(300),
            ..Default::default()
        };
        conn::task::spawn(opts, model.id_gen(), commands, events);
        tx.send(
            model
                .on_connect_clicked(&format!("127.0.0.1:{}", host.port), &token)
                .unwrap(),
        )
        .unwrap();
        let mut client = Self {
            model,
            tx,
            rx,
            seen: Vec::new(),
        };
        client.wait("welcome", |m| m.conn.can_send()).await;
        client
    }
    fn send(&self, effects: Vec<Effect>) {
        for effect in effects {
            if let Effect::Send { id, kind, data } = effect {
                self.tx.send(ConnCommand::Send { id, kind, data }).unwrap();
            }
        }
    }
    fn action(&mut self, f: impl FnOnce(&mut remoru_client::main_model::MainModel, &mut Cx<'_>)) {
        let AppModel { main, config, .. } = &mut self.model;
        let mut tracker = std::mem::replace(
            &mut main.tracker,
            remoru_client::rpc::RequestTracker::new(conn::IdGen::new()),
        );
        let mut cx = Cx {
            tracker: &mut tracker,
            config,
            now_ms: 0,
            effects: vec![],
        };
        f(main, &mut cx);
        let effects = std::mem::take(&mut cx.effects);
        main.tracker = tracker;
        self.send(effects);
    }
    async fn wait(&mut self, what: &str, predicate: impl Fn(&AppModel) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(25);
        while !predicate(&self.model) {
            let event = timeout(
                deadline.saturating_duration_since(Instant::now()),
                self.rx.recv(),
            )
            .await
            .unwrap_or_else(|_| panic!("timeout: {what}; model: {:?}", self.model.main))
            .expect("connection task ended");
            if let conn::ConnEvent::Message(ref message) = event.event {
                self.seen.push(message.kind.clone());
            }
            let effects = self.model.on_envelope(&event);
            self.send(effects);
        }
    }
    async fn wait_kind(&mut self, kind: &str, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(25);
        while self.seen.iter().filter(|k| k.as_str() == kind).count() < count {
            let event = timeout(
                deadline.saturating_duration_since(Instant::now()),
                self.rx.recv(),
            )
            .await
            .expect("event timeout")
            .expect("connection ended");
            if let conn::ConnEvent::Message(ref message) = event.event {
                self.seen.push(message.kind.clone());
            }
            let effects = self.model.on_envelope(&event);
            self.send(effects);
        }
    }
    fn select(&mut self, repo: &str, session: &str) {
        self.action(|m, cx| m.sidebar.select_and_clear(repo, session, &mut m.thread, cx));
    }
    fn submit(&mut self, session: &str, text: &str) {
        self.model.main.composer.set_draft(session, text);
        let connected = self.model.conn.can_send();
        self.action(|m, cx| m.composer.submit(session, connected, &m.thread, cx));
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.tx.send(ConnCommand::Shutdown);
    }
}

#[tokio::test]
#[ignore = "実ホストと git を使う手動実行テスト"]
async fn host_main_flow() {
    let mut host = Host::new();
    let mut c = Client::connect(&host).await;
    c.model.main.modals.show(ModalKind::RepoAdd, "add");
    c.action(|m, cx| {
        assert!(
            !m.modals
                .submit_repo("invalid", HarnessKind::Pi, &m.sidebar, cx)
        );
    });
    assert_eq!(
        c.model.main.modals.error.as_deref(),
        Some("repo.invalidUrl")
    );
    c.action(|m, cx| {
        assert!(m.modals.submit_repo(
            "https://e2e.invalid/source.git",
            HarnessKind::Pi,
            &m.sidebar,
            cx
        ));
    });
    c.wait("clone ready and modal closed", |m| {
        m.main
            .sidebar
            .repos
            .iter()
            .any(|r| r.status == RepoStatus::Ready)
            && m.main.modals.open == ModalKind::None
    })
    .await;
    assert!(
        c.seen.iter().any(|kind| kind == "repo.cloneProgress"),
        "clone progress not delivered"
    );
    let repo = c.model.main.sidebar.repos[0].repo_id.clone();
    c.model.main.modals.show(ModalKind::RepoAdd, "add");
    c.action(|m, cx| {
        assert!(!m.modals.submit_repo(
            "https://e2e.invalid/source.git",
            HarnessKind::Pi,
            &m.sidebar,
            cx
        ));
    });
    assert_eq!(c.model.main.modals.error.as_deref(), Some("repo.duplicate"));
    c.model.main.modals.show(
        ModalKind::TreeCreate {
            repo_id: repo.clone(),
        },
        "create",
    );
    c.action(|m, cx| m.modals.submit_tree("e2e-one", "main", cx));
    c.wait("tree one", |m| {
        m.main.sidebar.selected.is_some() && m.main.modals.open == ModalKind::None
    })
    .await;
    let one = c
        .model
        .main
        .sidebar
        .selected
        .as_ref()
        .unwrap()
        .session_id
        .clone();
    c.model.main.modals.show(
        ModalKind::TreeCreate {
            repo_id: repo.clone(),
        },
        "create",
    );
    c.action(|m, cx| m.modals.submit_tree("e2e-one", "main", cx));
    c.wait("existing session", |m| {
        m.main.modals.existing_session.is_some()
    })
    .await;
    assert_eq!(
        c.model.main.modals.existing_session.as_deref(),
        Some(one.as_str())
    );
    c.model.main.modals.close();
    c.model.main.modals.show(
        ModalKind::TreeCreate {
            repo_id: repo.clone(),
        },
        "create",
    );
    c.action(|m, cx| m.modals.submit_tree("e2e-two", "main", cx));
    c.wait("tree two", |m| {
        m.main
            .sidebar
            .selected
            .as_ref()
            .is_some_and(|s| s.session_id != one)
            && m.main.modals.open == ModalKind::None
    })
    .await;
    let two = c
        .model
        .main
        .sidebar
        .selected
        .as_ref()
        .unwrap()
        .session_id
        .clone();
    c.model.main.modals.show(
        ModalKind::TreeCreate {
            repo_id: repo.clone(),
        },
        "create",
    );
    c.action(|m, cx| m.modals.submit_tree("e2e-one", "main", cx));
    c.wait("existing session from another tree", |m| {
        m.main.modals.existing_session.is_some()
    })
    .await;
    let existing = c.model.main.modals.existing_session.clone().unwrap();
    c.model.main.modals.close();
    c.select(&repo, &existing);
    assert_eq!(
        c.model.main.sidebar.selected.as_ref().unwrap().session_id,
        one
    );
    c.select(&repo, &two);
    c.submit(&two, "!echo second-marker");
    c.wait("echo", |m| {
        m.main
            .thread
            .completed_shells
            .get(&two)
            .is_some_and(|v| !v.is_empty())
    })
    .await;
    assert!(
        c.model.main.thread.completed_shells[&two]
            .last()
            .unwrap()
            .lines
            .iter()
            .any(|l| l.contains("second-marker"))
    );
    c.select(&repo, &one);
    c.select(&repo, &two);
    c.select(&repo, &one);
    c.wait("selected history", |m| {
        m.main.thread.history_session.as_deref() == Some(one.as_str())
    })
    .await;
    assert!(
        c.model
            .main
            .thread
            .history
            .iter()
            .all(|h| !h.content.contains("second-marker"))
    );
    c.submit(&one, "!exit 7");
    c.wait("nonzero exit", |m| {
        m.main
            .thread
            .completed_shells
            .get(&one)
            .is_some_and(|v| !v.is_empty())
    })
    .await;
    assert_eq!(
        c.model.main.thread.completed_shells[&one]
            .last()
            .unwrap()
            .status
            .unwrap()
            .1,
        Some(7)
    );
    c.wait("shell history", |m| {
        m.main.thread.history.iter().any(|h| h.content == "exit 7")
    })
    .await;
    c.select(&repo, &two);
    c.select(&repo, &one);
    c.wait("last selected history", |m| {
        m.main.thread.history.iter().any(|h| h.content == "exit 7")
    })
    .await;
    assert!(
        c.model
            .main
            .thread
            .history
            .iter()
            .all(|h| !h.content.contains("second-marker"))
    );
    assert!(
        remoru_client::thread::rows::flatten(&c.model.main.thread, &one)
            .iter()
            .any(|row| row.kind == remoru_client::thread::rows::RowKind::ShellErr)
    );
    let shell_seq = c
        .model
        .main
        .thread
        .history
        .iter()
        .find(|h| h.content == "exit 7")
        .unwrap()
        .seq;
    assert!(
        c.model.main.thread.edit(&one, shell_seq).is_none(),
        "shell history cannot be edited as a chat message"
    );
    c.model.main.thread.begin_rewind(shell_seq);
    assert!(
        remoru_client::thread::rows::flatten(&c.model.main.thread, &one)
            .iter()
            .all(|row| row.seq != Some(shell_seq))
    );
    assert!(
        remoru_client::thread::rows::flatten(&c.model.main.thread, &one)
            .iter()
            .all(|row| row.text != "exit 7")
    );
    c.model.main.thread.finish_rewind(false);
    c.submit(&one, "!seq 1 200000");
    c.wait("long output", |m| {
        m.main
            .thread
            .completed_shells
            .get(&one)
            .is_some_and(|v| v.len() >= 2)
    })
    .await;
    assert!(
        c.model.main.thread.completed_shells[&one]
            .last()
            .unwrap()
            .lines
            .iter()
            .any(|l| l == "200000")
    );
    c.submit(&one, "!sleep 30");
    c.wait("shell running", |m| {
        m.main.thread.shell_runs.contains_key(&one)
    })
    .await;
    c.action(|m, cx| m.composer.abort(&one, true, &m.thread, cx));
    c.wait("shell aborted", |m| {
        m.main
            .thread
            .completed_shells
            .get(&one)
            .is_some_and(|v| v.len() >= 3)
    })
    .await;
    assert_eq!(
        c.model.main.thread.completed_shells[&one]
            .last()
            .unwrap()
            .status
            .unwrap()
            .0,
        remoru_protocol::chat::ShellExitStatus::Aborted
    );
    c.model.main.composer.set_draft(&one, "keep me");
    host.stop();
    c.wait("disconnect", |m| m.banner() == BannerKind::Disconnected)
        .await;
    assert_eq!(c.model.main.composer.draft(&one), "keep me");
    let history_count = c
        .seen
        .iter()
        .filter(|kind| kind.as_str() == "hist.load")
        .count();
    host.start();
    host.ready().await;
    c.wait("reconnect and history", |m| {
        m.conn.can_send() && m.main.thread.history_session.as_deref() == Some(one.as_str())
    })
    .await;
    c.wait_kind("hist.load", history_count + 1).await;
    assert!(
        c.model
            .main
            .thread
            .history
            .iter()
            .any(|h| h.content == "exit 7")
    );
    assert_eq!(c.model.main.composer.draft(&one), "keep me");
    c.model.main.modals.show(
        ModalKind::DeleteTree {
            session_id: one.clone(),
        },
        "delete",
    );
    c.action(|m, cx| m.modals.submit_delete(cx));
    c.wait("tree delete", |m| {
        m.main.modals.open == ModalKind::None && m.main.sidebar.selected.is_none()
    })
    .await;
    c.model
        .main
        .modals
        .show(ModalKind::DeleteRepo { repo_id: repo }, "delete");
    c.action(|m, cx| m.modals.submit_delete(cx));
    c.wait("repo delete", |m| {
        m.main.modals.open == ModalKind::None && m.main.sidebar.repos.is_empty()
    })
    .await;
}

#[test]
#[ignore = "layout の保存を手動実行する"]
fn layout_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut config = Config::default();
    config.ui.sidebar_width = remoru_client::layout::clamp_width(
        remoru_client::layout::Pane::Sidebar,
        320.0,
        1280.0,
        400.0,
    );
    config.ui.file_pane_width = remoru_client::layout::clamp_width(
        remoru_client::layout::Pane::Files,
        480.0,
        1280.0,
        320.0,
    );
    config::save(&path, &config).unwrap();
    let loaded = config::load(&path).unwrap();
    assert_eq!(
        (loaded.ui.sidebar_width, loaded.ui.file_pane_width),
        (320, 480)
    );
}

#[test]
#[ignore = "Slint のテストバックエンドでコールバックを実行する"]
fn slint_callbacks_and_layout() {
    use remoru_client::{ui, wire};
    use slint::ComponentHandle;
    use std::sync::{Arc, Mutex};
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let model = Arc::new(Mutex::new(AppModel::new(Config::default(), Language::En)));
    let (tx, _rx) = mpsc::unbounded_channel();
    let ctx = wire::Ctx {
        model: model.clone(),
        cmd_tx: tx,
        config_path: Some(path.clone()),
    };
    let window = ui::AppWindow::new().unwrap();
    wire::sidebar::bind(&window, &ctx);
    wire::modals::bind(&window, &ctx);
    wire::layout::bind(&window, &ctx);
    window.global::<ui::SidebarState>().invoke_add();
    let modal = window.global::<ui::ModalState>();
    modal.set_url("invalid".into());
    modal.invoke_submit();
    assert_eq!(
        model.lock().unwrap().main.modals.error.as_deref(),
        Some("repo.invalidUrl")
    );
    let layout = window.global::<ui::MainState>();
    layout.invoke_resize(0, 320.0, 1280.0, 400.0, true);
    layout.invoke_resize(1, 480.0, 1280.0, 320.0, true);
    let saved = config::load(&path).unwrap();
    assert_eq!(
        (saved.ui.sidebar_width, saved.ui.file_pane_width),
        (320, 480)
    );
}
