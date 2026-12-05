//! 本体画面（SCR-001〜010）の状態（`AppModel.main`）。UI に依存しない。
//!
//! Envelope を kind で各領域へ振り分け、応答は [`RequestTracker`] で `ref` から引き当てる。
//! 領域ごとのモジュール（sidebar / thread / composer / models / signin / modals）は
//! #21 の U2〜U5 が埋める。ここ（U1）は振り分けと、各領域が呼ぶ [`Cx`] を決める。

use remoru_protocol::chat::{
    AiModelsResponse, AiSigninStatusResponse, ChatChunk, ChatDone, ChatSendResponse, ShellChunk,
    ShellExecResponse, ShellExit, ShellOutputResponse,
};
use remoru_protocol::conn::ConnWelcome;
use remoru_protocol::file::{FileChanged, FileListResponse, FileReadResponse};
use remoru_protocol::hist::HistLoadResponse;
use remoru_protocol::repo::{
    RepoAddResponse, RepoChanged, RepoCloneProgress, RepoListResponse, TreeListResponse,
    WorktreeInfo,
};
use remoru_protocol::{Envelope, ErrorBody, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::app::Effect;
use crate::composer::{AbortKind, Composer};
use crate::config::Config;
use crate::conn::IdGen;
use crate::files::Files;
use crate::modals::Modals;
use crate::models::Models;
use crate::rpc::{LocalFailure, ReqKind, RequestTracker, Resolved};
use crate::sidebar::Sidebar;
use crate::signin::Signin;
use crate::thread::Thread;

/// 左右ペインの既定幅・範囲（ui/mock/client.html）。
pub const SIDEBAR_DEFAULT: u32 = 264;
pub const SIDEBAR_MIN: u32 = 200;
pub const SIDEBAR_MAX: u32 = 480;
pub const FILE_PANE_DEFAULT: u32 = 400;

/// 各領域が状態を変えるときに受け取る文脈。要求の送信は [`Cx::send`] を通す。
pub struct Cx<'a> {
    pub tracker: &'a mut RequestTracker,
    pub config: &'a mut Config,
    /// 現在時刻（ms。起動からの経過）
    pub now_ms: u64,
    /// 領域が積んだ副作用（呼び出し元が実行する）
    pub effects: Vec<Effect>,
}

impl Cx<'_> {
    /// 要求を送る。ID を振って応答待ちに入れ、`Effect::Send` を積む。ID を返す。
    pub fn send<T: Serialize>(&mut self, req: ReqKind, kind: &str, data: &T) -> String {
        let id = self.tracker.issue(req, self.now_ms);
        let data = serde_json::to_value(data).unwrap_or(serde_json::Value::Null);
        self.effects.push(Effect::Send {
            id: id.clone(),
            kind: kind.to_string(),
            data,
        });
        id
    }

    /// 副作用を積む。
    pub fn push(&mut self, effect: Effect) {
        self.effects.push(effect);
    }

    /// `config.toml` の保存を頼む。
    pub fn save_config(&mut self) {
        if !self.effects.contains(&Effect::SaveConfig) {
            self.effects.push(Effect::SaveConfig);
        }
    }
}

/// ペインの開閉と幅（SCR-001。操作は U6）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub sidebar_open: bool,
    pub files_open: bool,
    pub sidebar_width: u32,
    pub file_pane_width: u32,
}

impl Layout {
    pub fn from_config(config: &Config) -> Self {
        Self {
            sidebar_open: true,
            files_open: false,
            sidebar_width: config.ui.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX),
            file_pane_width: config.ui.file_pane_width.max(1),
        }
    }
}

/// 本体画面の状態。
#[derive(Debug, Clone)]
pub struct MainModel {
    pub tracker: RequestTracker,
    pub layout: Layout,
    pub capabilities: Vec<remoru_protocol::HarnessKind>,
    pub sidebar: Sidebar,
    pub thread: Thread,
    pub composer: Composer,
    pub models: Models,
    pub signin: Signin,
    pub modals: Modals,
    pub files: Files,
    pub file_editor: Option<(String, String, crate::file_editor::FileEditor)>,
    /// ウィンドウが前面で操作できる状態か（main.rs が更新する。非アクティブのときだけ OS 通知）
    pub window_active: bool,
    /// 再接続の welcome の時点で終わっていた実行の `runId`（あとで届く `chat.done` は再送。Web と同じ判定）
    replayed_runs: std::collections::HashSet<String>,
    /// 再接続の welcome から resync 完了まで true。この間に初めて見る `runId`（welcome で実行中でないもの）は再送
    pub resyncing: bool,
    welcome_active_runs: std::collections::HashSet<String>,
    notifier: crate::notification::Notifier,
}

impl MainModel {
    pub fn new(ids: IdGen, config: &Config) -> Self {
        Self {
            tracker: RequestTracker::new(ids),
            layout: Layout::from_config(config),
            capabilities: Vec::new(),
            sidebar: Sidebar::default(),
            thread: Thread::default(),
            composer: Composer::default(),
            models: Models::default(),
            signin: Signin::default(),
            modals: Modals::default(),
            files: Files::default(),
            file_editor: None,
            window_active: true,
            replayed_runs: std::collections::HashSet::new(),
            resyncing: false,
            welcome_active_runs: std::collections::HashSet::new(),
            notifier: crate::notification::Notifier::default(),
        }
    }

    /// 送る必要のある OS 通知を取り出す（`runId` ごとに 1 件。判定は `notification::should_notify`）。
    pub fn take_notifications(&mut self) -> Vec<crate::notification::PendingNotification> {
        self.notifier.take()
    }

    /// 通知に添えるスレッド名。分かれば main はリポジトリ名・それ以外はブランチ名、無ければ sessionId。
    pub fn thread_label(&self, session_id: &str) -> String {
        thread_label_in(&self.sidebar, session_id)
    }

    /// 一覧に読み込み済みのスレッドか。
    pub fn has_session(&self, session_id: &str) -> bool {
        self.sidebar.repos.iter().any(|repo| {
            self.sidebar.trees.get(&repo.repo_id).is_some_and(|trees| {
                trees
                    .iter()
                    .any(|t| t.session_id.as_deref() == Some(session_id))
            })
        })
    }

    /// サイドバーの一覧のうち、未取得で要求待ちでもないものを要求する（通知クリック）。
    pub fn ensure_sidebar_loaded(&mut self, config: &mut Config, now_ms: u64) -> Vec<Effect> {
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        self.sidebar.ensure_loaded(&mut cx);
        cx.effects
    }

    /// 一覧のキャッシュを信用せず、`repo.list` と既知の全リポジトリの `tree.list` を取り直す。
    pub fn refetch_sidebar(
        &mut self,
        asked: &mut std::collections::HashSet<String>,
        config: &mut Config,
        now_ms: u64,
    ) -> Vec<Effect> {
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        self.sidebar.request_repo_list(&mut cx);
        let ids: Vec<String> = self
            .sidebar
            .repos
            .iter()
            .map(|r| r.repo_id.clone())
            .collect();
        asked.clear();
        for id in ids {
            asked.insert(id.clone());
            self.sidebar.request_tree_list(&id, &mut cx);
        }
        cx.effects
    }

    /// 取り直しの途中で見つかった、まだ一度も取っていないリポジトリの `tree.list` を要求する。
    pub fn request_missing_trees(
        &mut self,
        asked: &mut std::collections::HashSet<String>,
        config: &mut Config,
        now_ms: u64,
    ) -> Vec<Effect> {
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        let ids: Vec<String> = self
            .sidebar
            .repos
            .iter()
            .filter(|r| !self.sidebar.trees.contains_key(&r.repo_id) && !asked.contains(&r.repo_id))
            .map(|r| r.repo_id.clone())
            .collect();
        for id in ids {
            asked.insert(id.clone());
            self.sidebar.request_tree_list(&id, &mut cx);
        }
        cx.effects
    }

    /// `repo.list`・`tree.list` の応答待ちがあるか。
    pub fn sidebar_loading(&self) -> bool {
        self.tracker.is_pending(&ReqKind::RepoList)
            || self.sidebar.repos.iter().any(|r| {
                self.tracker.is_pending(&ReqKind::TreeList {
                    repo_id: r.repo_id.clone(),
                })
            })
    }

    /// リポジトリを開く（ワークツリー一覧を読む）。
    pub fn expand_repos(
        &mut self,
        ids: &[String],
        config: &mut Config,
        now_ms: u64,
    ) -> Vec<Effect> {
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        for id in ids {
            self.sidebar.expand_repo(id, &mut cx);
        }
        cx.effects
    }

    /// 通知のクリックなどで、sessionId のスレッドを選ぶ（リポジトリを開き、履歴を読み直す）。
    /// 一覧に無い sessionId なら何もしない。
    pub fn select_session(
        &mut self,
        session_id: &str,
        config: &mut Config,
        now_ms: u64,
    ) -> Vec<Effect> {
        let Some(repo_id) = self.sidebar.repos.iter().find_map(|repo| {
            self.sidebar
                .trees
                .get(&repo.repo_id)?
                .iter()
                .any(|t| t.session_id.as_deref() == Some(session_id))
                .then(|| repo.repo_id.clone())
        }) else {
            return Vec::new();
        };
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        self.sidebar.expanded.insert(repo_id.clone());
        self.sidebar
            .select_and_clear(&repo_id, session_id, &mut self.thread, &mut cx);
        let mut effects = cx.effects;
        effects.extend(self.sync_files(config, now_ms));
        effects
    }

    /// `conn.welcome`（初回・再接続とも）。一覧を取り直す。
    pub fn on_welcome(
        &mut self,
        welcome: &ConnWelcome,
        config: &mut Config,
        now_ms: u64,
    ) -> Vec<Effect> {
        self.capabilities = welcome.capabilities.clone();
        self.welcome_active_runs = welcome
            .active_runs
            .iter()
            .map(|r| r.run_id.clone())
            .collect();
        // welcome の時点で実行中でない（追っていたのに終わっていた）実行は、あとで届く完了が再送
        for (session, run_id) in self
            .thread
            .chat_runs
            .iter()
            .chain(self.thread.pending_chat_done.iter())
        {
            let still_active = welcome.active_runs.iter().any(|r| {
                r.kind == remoru_protocol::conn::RunKind::Chat
                    && &r.session_id == session
                    && &r.run_id == run_id
            });
            if !still_active {
                self.replayed_runs.insert(run_id.clone());
            }
        }
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        self.sidebar.reload(&mut cx);
        sync_files(&mut self.files, &self.sidebar, &self.layout, &mut cx);
        self.files.on_welcome(&mut cx);
        self.composer
            .on_active_runs(&welcome.active_runs, &self.thread);
        self.thread.on_active_runs(&welcome.active_runs, &mut cx);
        self.models.on_welcome(welcome, &mut cx);
        self.signin.on_welcome(welcome, &mut cx);
        cx.effects
    }

    /// `conn.resync` の完了、または `SEQ_TOO_OLD`。一覧・ワークツリー・履歴を取り直す。
    pub fn on_resync(&mut self, config: &mut Config, now_ms: u64) -> Vec<Effect> {
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        self.sidebar.reload(&mut cx);
        sync_files(&mut self.files, &self.sidebar, &self.layout, &mut cx);
        self.files.on_resync(&mut cx);
        cx.effects
    }

    /// サイドバーの選択（ワークツリー）とペインの開閉（`layout.files_open`）に、ファイル領域を合わせる。
    /// 選び直したら一覧を読み直す。`MainModel` の入口（メッセージ・応答・時計）は自分で呼ぶが、
    /// 画面の操作で選択やペインの開閉を変えた直後は呼び出し側がこれを呼ぶ。
    pub fn sync_files(&mut self, config: &mut Config, now_ms: u64) -> Vec<Effect> {
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        sync_files(&mut self.files, &self.sidebar, &self.layout, &mut cx);
        cx.effects
    }

    /// 接続が切れた・止まった・拒否された・接続先が変わった。応答待ちをすべて失敗にする。
    pub fn on_connection_lost(
        &mut self,
        reason: LocalFailure,
        config: &mut Config,
        now_ms: u64,
    ) -> Vec<Effect> {
        self.files.on_disconnected();
        let failed = self.tracker.fail_all(reason);
        self.dispatch_resolved(failed, config, now_ms)
    }

    /// 接続先が変わったので、別ホストの状態を引きずらないよう作り直す。
    pub fn reset(&mut self, ids: IdGen, config: &Config) {
        *self = Self::new(ids, config);
    }

    /// 1 秒ごとの時計。期限切れの要求を失敗にし、領域の時計（サインイン期限など）を進める。
    pub fn tick(&mut self, config: &mut Config, now_ms: u64) -> Vec<Effect> {
        let expired = self.tracker.tick(now_ms);
        let mut effects = self.dispatch_resolved(expired, config, now_ms);
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        sync_files(&mut self.files, &self.sidebar, &self.layout, &mut cx);
        self.signin.tick(&mut cx);
        effects.append(&mut cx.effects);
        effects
    }

    /// ホストからのメッセージ（応答は `ref`、それ以外は kind で振り分ける）。
    pub fn on_message(&mut self, env: &Envelope, config: &mut Config, now_ms: u64) -> Vec<Effect> {
        if env.r#ref.is_some() {
            return match self.tracker.resolve(env) {
                Some(resolved) => self.dispatch_resolved(vec![resolved], config, now_ms),
                None => {
                    tracing::debug!(kind = %env.kind, "応答待ちにない ref のメッセージを無視しました");
                    Vec::new()
                }
            };
        }
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        self.thread.generation = self.sidebar.load_gen();
        sync_files(&mut self.files, &self.sidebar, &self.layout, &mut cx);
        match env.kind.as_str() {
            "file.changed" => {
                if let Ok(m) = parse::<FileChanged>(&env.data) {
                    self.files.on_file_changed(&m, &mut cx);
                }
            }
            "repo.changed" => {
                if let Ok(m) = parse::<RepoChanged>(&env.data) {
                    self.modals.on_repo_changed(&m);
                    self.sidebar.on_repo_changed(m, &mut cx);
                }
            }
            "repo.cloneProgress" => {
                if let Ok(m) = parse::<RepoCloneProgress>(&env.data) {
                    self.sidebar.on_clone_progress(&m, &mut cx);
                    self.modals
                        .on_clone_progress(&m, &mut self.sidebar, &mut cx);
                }
            }
            "chat.chunk" => {
                if let Ok(m) = parse::<ChatChunk>(&env.data) {
                    self.files.on_chat_chunk(&m);
                    self.thread.on_chat_chunk(m, &mut cx);
                }
            }
            "chat.done" => {
                if let Ok(m) = parse::<ChatDone>(&env.data) {
                    if crate::thread::active_chat_run(&self.thread, &m.session_id)
                        == Some(m.run_id.as_str())
                    {
                        self.composer.on_run_finished(&m.session_id);
                    }
                    let (session_id, run_id, status) =
                        (m.session_id.clone(), m.run_id.clone(), m.status);
                    let live_ai_run = self.thread.on_chat_done(m, &mut cx);
                    let label = thread_label_in(&self.sidebar, &session_id);
                    self.notifier.on_chat_done(
                        crate::notification::NotificationCandidate {
                            inactive: !self.window_active,
                            replayed: self.replayed_runs.contains(&run_id)
                                || (self.resyncing && !self.welcome_active_runs.contains(&run_id)),
                            already_notified: false,
                            live_ai_run,
                            status,
                        },
                        &session_id,
                        &run_id,
                        label,
                    );
                }
            }
            "shell.chunk" => {
                if let Ok(m) = parse::<ShellChunk>(&env.data) {
                    self.thread.on_shell_chunk(m, &mut cx);
                }
            }
            "shell.exit" => {
                if let Ok(m) = parse::<ShellExit>(&env.data) {
                    if crate::thread::active_shell_run(&self.thread, &m.session_id)
                        == Some(m.run_id.as_str())
                    {
                        self.composer.on_run_finished(&m.session_id);
                    }
                    self.thread.on_shell_exit(m, &mut cx);
                }
            }
            "ai.signin.status" => {
                if env.error.is_none()
                    && let Ok(m) = parse::<AiSigninStatusResponse>(&env.data)
                {
                    crate::composer::clear_signed_in_errors(
                        &m.statuses,
                        &mut self.thread,
                        cx.config,
                        &self.capabilities,
                        &self.sidebar,
                    );
                    self.signin.on_status(Ok(m), &mut cx);
                }
            }
            other => tracing::debug!(kind = %other, "未対応のメッセージを無視しました"),
        }
        cx.effects
    }

    /// 引き当てた応答（成功・失敗）を領域へ渡す。
    fn dispatch_resolved(
        &mut self,
        list: Vec<Resolved>,
        config: &mut Config,
        now_ms: u64,
    ) -> Vec<Effect> {
        let mut cx = Cx {
            tracker: &mut self.tracker,
            config,
            now_ms,
            effects: Vec::new(),
        };
        sync_files(&mut self.files, &self.sidebar, &self.layout, &mut cx);
        for res in list {
            let Resolved {
                id, kind, result, ..
            } = res;
            match kind {
                ReqKind::RepoList => {
                    self.sidebar
                        .on_repo_list(parse_result::<RepoListResponse>(result), &mut cx);
                }
                ReqKind::RepoAdd => {
                    self.modals.on_repo_add(
                        parse_result::<RepoAddResponse>(result),
                        &mut self.sidebar,
                        &mut cx,
                    );
                }
                ReqKind::RepoDelete { repo_id } => {
                    self.modals.on_repo_delete(
                        &repo_id,
                        result.map(|_| ()),
                        &mut self.sidebar,
                        &mut self.thread,
                        &mut cx,
                    );
                }
                ReqKind::TreeList { repo_id } => {
                    self.sidebar.on_tree_list(
                        &repo_id,
                        parse_result::<TreeListResponse>(result),
                        &mut cx,
                    );
                }
                ReqKind::TreeCreate { repo_id } => {
                    self.modals.on_tree_create(
                        &repo_id,
                        parse_result::<WorktreeInfo>(result),
                        &mut self.sidebar,
                        &mut self.thread,
                        &mut cx,
                    );
                }
                ReqKind::TreeDelete { session_id } => {
                    self.modals.on_tree_delete(
                        &session_id,
                        result.map(|_| ()),
                        &mut self.sidebar,
                        &mut self.thread,
                        &mut cx,
                    );
                }
                ReqKind::HistLoad {
                    session_id,
                    generation,
                } => {
                    let current = self.sidebar.load_gen();
                    let loaded = parse_result::<HistLoadResponse>(result);
                    if let Ok(l) = &loaded {
                        self.files.on_history(&session_id, &l.messages);
                    }
                    self.thread.on_hist_load(
                        &session_id,
                        generation == current
                            && self.sidebar.accepts_history(&session_id, generation),
                        loaded,
                        &mut cx,
                    );
                }
                ReqKind::HistMore {
                    session_id,
                    generation,
                } => {
                    let current = self.sidebar.load_gen();
                    let loaded = parse_result::<HistLoadResponse>(result);
                    if let Ok(l) = &loaded {
                        self.files.on_history(&session_id, &l.messages);
                    }
                    self.thread.on_hist_more(
                        &session_id,
                        generation == current
                            && self.sidebar.accepts_history(&session_id, generation),
                        loaded,
                        &mut cx,
                    );
                }
                ReqKind::AiModels { harness } => {
                    self.models.on_ai_models(
                        harness,
                        parse_result::<AiModelsResponse>(result),
                        &mut cx,
                    );
                }
                ReqKind::AiSigninBegin { harness, provider } => {
                    self.signin
                        .on_begin_response(&id, harness, provider, result, &mut cx);
                }
                ReqKind::AiSigninToken { harness, provider } => {
                    self.signin.on_token(
                        &id,
                        harness,
                        provider,
                        parse_result::<AiSigninStatusResponse>(result),
                        &mut cx,
                    );
                }
                ReqKind::AiSigninStatus => {
                    let status = parse_result::<AiSigninStatusResponse>(result);
                    if let Ok(status) = &status {
                        crate::composer::clear_signed_in_errors(
                            &status.statuses,
                            &mut self.thread,
                            cx.config,
                            &self.capabilities,
                            &self.sidebar,
                        );
                    }
                    self.signin.on_status(status, &mut cx);
                }
                ReqKind::ChatSend { session_id } => {
                    self.composer.on_chat_send(
                        &session_id,
                        parse_result::<ChatSendResponse>(result),
                        &mut self.thread,
                        &mut self.models,
                        &mut cx,
                    );
                }
                ReqKind::ShellExec { session_id } => {
                    self.composer.on_shell_exec(
                        &session_id,
                        parse_result::<ShellExecResponse>(result),
                        &mut self.thread,
                        &mut cx,
                    );
                }
                ReqKind::ChatAbort { session_id } => {
                    self.composer
                        .on_abort_result(&session_id, AbortKind::Chat, result.map(|_| ()))
                }
                ReqKind::ShellAbort { session_id } => {
                    self.composer
                        .on_abort_result(&session_id, AbortKind::Shell, result.map(|_| ()))
                }
                ReqKind::ShellOutput {
                    session_id,
                    seq,
                    offset,
                    generation,
                } => {
                    let fresh = self.sidebar.accepts_history(&session_id, generation);
                    self.thread.on_shell_output(
                        &id,
                        &session_id,
                        seq,
                        offset,
                        fresh,
                        parse_result::<ShellOutputResponse>(result),
                    );
                }
                ReqKind::FileList {
                    session_id,
                    path,
                    generation,
                } => {
                    self.files.on_file_list(
                        &session_id,
                        &path,
                        generation,
                        parse_result::<FileListResponse>(result),
                        &mut cx,
                    );
                }
                ReqKind::FileRead {
                    session_id,
                    path,
                    generation,
                    reload,
                } => {
                    self.files.on_file_read(
                        &session_id,
                        &path,
                        generation,
                        reload,
                        parse_result::<FileReadResponse>(result),
                    );
                }
                ReqKind::FileSave {
                    session_id,
                    path,
                    overwrite,
                } => {
                    self.files
                        .on_file_save(&session_id, &path, overwrite, result);
                }
            }
        }
        cx.effects
    }
}

/// ファイル領域を、サイドバーの選択とペインの開閉に合わせる。
fn sync_files(files: &mut Files, sidebar: &Sidebar, layout: &Layout, cx: &mut Cx<'_>) {
    let session = sidebar.selected.as_ref().map(|s| s.session_id.as_str());
    files.sync_selection(session, sidebar.select_gen(), cx);
    files.set_pane_open(layout.files_open, cx);
}

fn parse<T: DeserializeOwned>(data: &serde_json::Value) -> Result<T, ErrorBody> {
    serde_json::from_value(data.clone()).map_err(|err| {
        tracing::warn!(error = %err, "メッセージの data を読めませんでした");
        bad_data()
    })
}

fn parse_result<T: DeserializeOwned>(
    result: Result<serde_json::Value, ErrorBody>,
) -> Result<T, ErrorBody> {
    parse(&result?)
}

fn bad_data() -> ErrorBody {
    ErrorBody {
        code: ErrorCode::Internal,
        message: "invalid response data".to_string(),
        details: None,
    }
}

fn thread_label_in(sidebar: &Sidebar, session_id: &str) -> String {
    for repo in &sidebar.repos {
        let found = sidebar.trees.get(&repo.repo_id).and_then(|trees| {
            trees
                .iter()
                .find(|t| t.session_id.as_deref() == Some(session_id))
        });
        if let Some(tree) = found {
            return if tree.is_main {
                repo.name.clone()
            } else {
                tree.branch.clone()
            };
        }
    }
    session_id.to_owned()
}
