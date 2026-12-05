//! UI に依存しないアプリの状態と振る舞い（SCR-002・SCR-015・接続状態・言語切替）。
//!
//! 設計は docs/design/02_ui.md「SCR-002」「SCR-015」「接続状態」および
//! docs/design/03_architecture.md「配置 > exe」に従う。

use remoru_protocol::ErrorCode;

use crate::config::{Config, FontSize, HostEntry, Language, SendKey, ThemePref};
use crate::conn::{ConnCommand, ConnEnvelope, ConnEvent, IdGen};
use crate::main_model::MainModel;
use crate::notification::PendingNotification;
use crate::rpc::LocalFailure;
use crate::state::{ConnPhase, ConnState};

/// SCR-015 のバナー表示の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    /// 表示しない
    None,
    /// 切断・自動再接続中（`conn.disconnected`）
    Disconnected,
    /// 別端末による置き換え済み（`conn.superseded` + `conn.reconnectHere`）
    Superseded,
    /// 復帰後の履歴読み直し中（`conn.reloading`）
    Reloading,
}

impl BannerKind {
    /// バナーに出す文言の辞書キー。非表示のときは `None`。
    pub fn text_key(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Disconnected => Some("conn.disconnected"),
            Self::Superseded => Some("conn.superseded"),
            Self::Reloading => Some("conn.reloading"),
        }
    }
}

/// UI・状態遷移の結果として呼び出し元（main.rs）が実行する副作用。
#[derive(Clone, PartialEq, Eq)]
pub enum Effect {
    /// `config.toml` を保存する
    SaveConfig,
    /// ホストへ要求を送る（`ConnCommand::Send` にする。`id` は `IdGen` で振り済み）
    Send {
        id: String,
        kind: String,
        data: serde_json::Value,
    },
    /// 既定のブラウザで URL を開く（https だけ。`links::open_in_browser`）
    OpenUrl(String),
    /// クリップボードへ文字列をコピーする
    CopyText(String),
    /// 入力欄にフォーカスを戻す
    FocusComposer,
}

impl std::fmt::Debug for Effect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SaveConfig => f.write_str("SaveConfig"),
            Self::Send { id, kind, data } => f
                .debug_struct("Send")
                .field("id", id)
                .field("kind", kind)
                .field("data", &format_args!("<{} bytes>", data.to_string().len()))
                .finish(),
            Self::OpenUrl(url) => f.debug_tuple("OpenUrl").field(url).finish(),
            Self::CopyText(text) => f.debug_tuple("CopyText").field(text).finish(),
            Self::FocusComposer => f.write_str("FocusComposer"),
        }
    }
}

/// 接続エラーコードに対応する i18n 文言キー。
pub fn error_key_for_code(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::AuthFailed => "conn.invalidToken",
        ErrorCode::ProtocolVersionMismatch => "error.protocolMismatch",
        ErrorCode::InvalidParam => "error.invalidParam",
        _ => "error.unknown",
    }
}

/// アドレスからホスト名部分を取り出す（`remember_host` の `name` に使う）。
/// 例：`127.0.0.1:4650` -> `127.0.0.1`、`dev-01` -> `dev-01`、`[::1]:4649` -> `::1`。
pub fn host_name(address: &str) -> String {
    let trimmed = address.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((v6, _)) = rest.split_once(']')
    {
        return v6.to_string();
    }
    match trimmed.split_once(':') {
        Some((host, _)) => host.to_string(),
        None => trimmed.to_string(),
    }
}

/// アプリ全体の状態モデル（UI フレームワークに依存しない）。
#[derive(Clone)]
pub struct AppModel {
    pub config: Config,
    pub conn: ConnState,
    pub language: Language,
    /// SCR-002 のアドレス入力値
    pub address: String,
    /// SCR-002 のトークン入力値（AUTH_FAILED でも消さない）
    pub token: String,
    /// 接続先ホスト名（接続中画面の表示用）
    pub connected_host_name: Option<String>,
    /// `conn.welcome` で受けたホストのバージョン
    pub host_version: Option<String>,
    status_key: Option<&'static str>,
    status_is_error: bool,
    pending_target: Option<(String, String)>,
    /// 直近に出した `Connect` の世代（これと違う世代のイベントは捨てる）
    generation: u64,
    /// 2 台目以降の登録（SCR-002 と同じ部品）をモーダルで出しているか
    pub host_modal: bool,
    /// 今つないでいる（つなごうとしている）接続先の `hosts.name`
    current_host: Option<String>,
    /// 接続先を変えたあと、一覧が読めたら選ぶスレッド（通知のクリック）
    /// （ホスト名, スレッド, 接続の世代）。一致する接続でだけ適用する
    pending_select: Option<(String, String, u64)>,
    /// 選択待ちのために一覧を取り直し済みか（押し直すと戻る）
    pending_select_expanded: bool,
    /// この取り直しで `tree.list` を要求済みのリポジトリ（失敗しても繰り返さない）
    pending_select_asked: std::collections::HashSet<String>,
    /// `Connect` を出してから Welcome・拒否・停止を受けるまで true
    connect_in_flight: bool,
    /// address・token を画面の入力欄へ反映し直す必要があるか
    form_dirty: bool,
    /// 設定（SCR-014）を開いているか
    pub settings_open: bool,
    /// 本体画面（SCR-001〜010）の状態
    pub main: MainModel,
    ids: IdGen,
    /// 現在時刻（ms。main.rs が `tick` で進める）
    now_ms: u64,
}

/// トークンをログに出さないよう伏せる。
impl std::fmt::Debug for AppModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppModel")
            .field("config", &self.config)
            .field("conn", &self.conn)
            .field("language", &self.language)
            .field("address", &self.address)
            .field("token", &"***")
            .field("connected_host_name", &self.connected_host_name)
            .field("host_version", &self.host_version)
            .field("status_key", &self.status_key)
            .field("status_is_error", &self.status_is_error)
            .finish()
    }
}

impl AppModel {
    /// 設定と解決済み言語から初期状態を作る。
    /// `ui.last_host` があれば入力欄の初期値と自動接続先にも反映する。
    pub fn new(config: Config, language: Language) -> Self {
        let (address, token, pending_target) = match config.last_host() {
            Some(entry) => (
                entry.address.clone(),
                entry.token.clone(),
                Some((entry.address.clone(), entry.token.clone())),
            ),
            None => (String::new(), String::new(), None),
        };
        let ids = IdGen::new();
        let main = MainModel::new(ids.clone(), &config);
        Self {
            current_host: config.ui.last_host.clone(),
            pending_select: None,
            pending_select_expanded: false,
            pending_select_asked: std::collections::HashSet::new(),
            connect_in_flight: false,
            form_dirty: false,
            host_modal: false,
            settings_open: false,
            main,
            ids,
            now_ms: 0,
            config,
            conn: ConnState::default(),
            language,
            address,
            token,
            connected_host_name: None,
            host_version: None,
            status_key: None,
            status_is_error: false,
            pending_target,
            generation: 0,
        }
    }

    /// 要求 ID の採番器（接続タスクと共有する）。
    pub fn id_gen(&self) -> IdGen {
        self.ids.clone()
    }

    /// 現在時刻（ms）を設定する。
    pub fn set_now(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
    }

    /// 1 秒ごとの時計（期限切れの要求を失敗にする）。
    pub fn tick(&mut self, now_ms: u64) -> Vec<Effect> {
        self.now_ms = now_ms;
        self.main.tick(&mut self.config, now_ms)
    }

    /// 起動時に自動接続するコマンド。`ui.last_host` の接続先があれば `Connect`（世代を 1 増やす）。
    pub fn startup_command(&mut self) -> Option<ConnCommand> {
        let (address, token) = {
            let entry = self.config.last_host()?;
            (entry.address.clone(), entry.token.clone())
        };
        Some(self.next_connect(address, token))
    }

    /// 保存済みの接続先に切り替える。今の接続を閉じて（待っている要求はすべて失敗）、
    /// スレッド一覧・開いているスレッド・ファイルペインを新しいホストのものに入れ替え、`ui.last_host` を更新する。
    /// 呼び出し側は返した `Connect` を送り、設定を保存する。今つながっている接続先と同じ名前なら何もしない。
    pub fn switch_host(&mut self, name: &str) -> Option<ConnCommand> {
        if self.current_host.as_deref() == Some(name) && self.conn.can_send() {
            return None;
        }
        let host = self
            .config
            .hosts
            .iter()
            .find(|host| host.name == name)?
            .clone();
        let command = self.on_connect_clicked(&host.address, &host.token).ok()?;
        self.pending_select = None;
        self.reset_host_state();
        // last_host は「最後に接続できた」先。保存は Welcome を受けたときに行う
        self.current_host = Some(host.name);
        self.form_dirty = true;
        Some(command)
    }

    /// 一覧・開いているスレッド・ファイルペインなど、接続先ごとの状態を捨てる。
    fn reset_host_state(&mut self) {
        self.main = MainModel::new(self.ids.clone(), &self.config);
        self.connected_host_name = None;
        self.host_version = None;
    }

    /// 2 台目以降の登録モーダルを開く（入力欄と状態行は空にする）。
    pub fn open_host_modal(&mut self) {
        self.host_modal = true;
        self.form_dirty = true;
        self.address.clear();
        self.token.clear();
        self.status_key = None;
        self.status_is_error = false;
    }

    /// 今の接続先の名前（接続先の一覧の「現在」の印に使う）。
    pub fn current_host_name(&self) -> Option<&str> {
        self.current_host.as_deref()
    }

    /// 入力欄の値を画面へ反映し直す必要があれば true（読むと false に戻る）。
    pub fn take_form_dirty(&mut self) -> bool {
        std::mem::take(&mut self.form_dirty)
    }

    /// 送る必要のある OS 通知を、接続元ホストの名前を付けて取り出す。
    pub fn take_notifications(&mut self) -> Vec<PendingNotification> {
        let host = self.current_host.clone();
        let address = host.as_deref().and_then(|name| self.host_address(name));
        let mut list = self.main.take_notifications();
        for note in &mut list {
            note.host = host.clone();
            note.host_address = address.clone();
        }
        list
    }

    /// 登録済みの接続先 `name` のアドレス。
    fn host_address(&self, name: &str) -> Option<String> {
        self.config
            .hosts
            .iter()
            .find(|host| host.name == name)
            .map(|host| host.address.clone())
    }

    /// 通知のクリックの入口。通知の接続元が今も同じアドレスで登録されているときだけ、
    /// [`Self::open_notification_thread`] に進む。削除・付け替えで名前が別の接続先に
    /// 使い回されていたら何もしない（#63）。
    pub fn open_notification(
        &mut self,
        note: &PendingNotification,
        now_ms: u64,
    ) -> (Vec<Effect>, Option<ConnCommand>) {
        if let (Some(name), Some(address)) = (note.host.as_deref(), note.host_address.as_deref())
            && self.host_address(name).as_deref() != Some(address)
        {
            return (Vec::new(), None);
        }
        self.open_notification_thread(note.host.as_deref(), &note.session_id, now_ms)
    }

    /// 通知のクリックの決まり（ここ 1 か所）。
    /// 1. 選択待ちを (ホスト, スレッド, 接続の世代) で上書きする（最後に押したものが勝つ）
    /// 2. 今の接続先がそのホストで接続が生きていて、スレッドが一覧にあれば、すぐ選んで選択待ちを消す
    /// 3. 今の接続先がそのホストで接続中（一覧の読み込み中を含む）なら、選択待ちのまま待つ
    /// 4. それ以外は `switch_host` し、選択待ちの世代を新しい接続のものにする
    ///
    /// 一覧が届いたあとの適用は [`Self::try_pending_select`]。
    pub fn open_notification_thread(
        &mut self,
        host: Option<&str>,
        session_id: &str,
        now_ms: u64,
    ) -> (Vec<Effect>, Option<ConnCommand>) {
        let Some(host) = host else {
            return (
                self.main
                    .select_session(session_id, &mut self.config, now_ms),
                None,
            );
        };
        self.pending_select = Some((host.to_owned(), session_id.to_owned(), self.generation));
        self.pending_select_expanded = false;
        if self.current_host.as_deref() == Some(host) && self.target_is_live() {
            let mut effects = if self.conn.can_send() {
                self.main.ensure_sidebar_loaded(&mut self.config, now_ms)
            } else {
                Vec::new()
            };
            effects.extend(self.try_pending_select());
            return (effects, None);
        }
        match self.switch_host(host) {
            Some(command) => {
                self.pending_select =
                    Some((host.to_owned(), session_id.to_owned(), self.generation));
                self.pending_select_expanded = false;
                (Vec::new(), Some(command))
            }
            None => {
                self.pending_select = None;
                (Vec::new(), None)
            }
        }
    }

    /// 今の接続先への接続が生きている、または接続しようとしているか。
    fn target_is_live(&self) -> bool {
        self.connect_in_flight
            || matches!(
                self.conn.phase,
                ConnPhase::Connected | ConnPhase::Connecting | ConnPhase::Disconnected
            )
    }

    /// 一覧が届いたら、ホストと世代が一致する選択待ちだけを適用する。
    /// 一覧に無ければ（ワークツリー未読み込みなら読んでから）判断して消す。
    fn try_pending_select(&mut self) -> Vec<Effect> {
        let Some((host, session, generation)) = self.pending_select.clone() else {
            return Vec::new();
        };
        if generation != self.generation || self.current_host.as_deref() != Some(host.as_str()) {
            self.pending_select = None;
            return Vec::new();
        }
        if !self.conn.can_send() {
            return Vec::new();
        }
        if self.main.has_session(&session) {
            self.pending_select = None;
            return self
                .main
                .select_session(&session, &mut self.config, self.now_ms);
        }
        // キャッシュに無い：一覧を 1 回だけ取り直し、応答がすべて届いてから「無い」と判断する
        if !self.pending_select_expanded {
            self.pending_select_expanded = true;
            return self.main.refetch_sidebar(
                &mut self.pending_select_asked,
                &mut self.config,
                self.now_ms,
            );
        }
        let effects = self.main.request_missing_trees(
            &mut self.pending_select_asked,
            &mut self.config,
            self.now_ms,
        );
        if effects.is_empty() && !self.main.sidebar_loading() {
            self.pending_select = None;
        }
        effects
    }

    /// 登録済みの接続先を削除する。今の接続先（`ui.last_host`）は消さない。
    pub fn remove_host(&mut self, name: &str) -> Vec<Effect> {
        if self.config.ui.last_host.as_deref() == Some(name)
            || self.current_host.as_deref() == Some(name)
            || !self.config.remove_host(name)
        {
            return Vec::new();
        }
        vec![Effect::SaveConfig]
    }

    /// 今のテーマ設定と OS の判定からダークテーマを使うか（`system` は OS に追従する）。
    pub fn is_dark(&self, os_dark: Option<bool>) -> bool {
        crate::theme::resolve_dark(self.config.ui.theme, os_dark)
    }

    pub fn set_theme(&mut self, theme: ThemePref) -> Vec<Effect> {
        if self.config.ui.theme == theme {
            return Vec::new();
        }
        self.config.ui.theme = theme;
        vec![Effect::SaveConfig]
    }

    pub fn set_font_size(&mut self, size: FontSize) -> Vec<Effect> {
        if self.config.ui.font_size == size {
            return Vec::new();
        }
        self.config.ui.font_size = size;
        vec![Effect::SaveConfig]
    }

    pub fn set_send_key(&mut self, key: SendKey) -> Vec<Effect> {
        if self.config.ui.send_key == key {
            return Vec::new();
        }
        self.config.ui.send_key = key;
        vec![Effect::SaveConfig]
    }

    /// `Connect` を作る。出すたびに世代を 1 増やして覚える。
    fn next_connect(&mut self, address: String, token: String) -> ConnCommand {
        self.main
            .on_connection_lost(LocalFailure::TargetChanged, &mut self.config, self.now_ms);
        self.generation = self.generation.saturating_add(1);
        self.connect_in_flight = true;
        ConnCommand::Connect {
            address,
            token,
            generation: self.generation,
        }
    }

    /// 世代付きイベントを反映する。覚えている世代と違うものは適用せずに捨てる。
    pub fn on_envelope(&mut self, envelope: &ConnEnvelope) -> Vec<Effect> {
        if envelope.generation != self.generation {
            tracing::debug!(
                event_generation = envelope.generation,
                current_generation = self.generation,
                "古い世代のイベントを破棄しました"
            );
            return Vec::new();
        }
        self.on_event(&envelope.event)
    }

    /// 起動時の設定読み込み失敗など、状態行にエラーを設定する。
    pub fn set_status_error(&mut self, key: &'static str) {
        self.status_key = Some(key);
        self.status_is_error = true;
    }

    /// SCR-002（初回接続画面）を出すか。
    pub fn shows_connect_screen(&self) -> bool {
        self.conn.shows_connect_screen()
    }

    /// 接続試行中か（接続ボタンの無効化に使う）。
    pub fn is_connecting(&self) -> bool {
        (self.conn.phase == ConnPhase::Connecting && !self.conn.has_connected_once)
            || (self.status_key == Some("conn.connecting") && !self.status_is_error)
    }

    /// SCR-002 の状態行に出す文言キー。
    pub fn status_key(&self) -> Option<&'static str> {
        if self.conn.phase == ConnPhase::Connecting && !self.conn.has_connected_once {
            Some("conn.connecting")
        } else {
            self.status_key
        }
    }

    /// SCR-002 の状態行をエラー色で出すか。
    pub fn status_is_error(&self) -> bool {
        if self.conn.phase == ConnPhase::Connecting && !self.conn.has_connected_once {
            false
        } else {
            self.status_is_error
        }
    }

    /// SCR-015 のバナーの種類。
    pub fn banner(&self) -> BannerKind {
        match self.conn.phase {
            ConnPhase::Disconnected => BannerKind::Disconnected,
            ConnPhase::Superseded => BannerKind::Superseded,
            ConnPhase::Connected if self.conn.reloading => BannerKind::Reloading,
            _ => BannerKind::None,
        }
    }

    /// SCR-002 の「接続」ボタン押下。空・アドレス不正はコマンドを出さず状態行にエラー。
    pub fn on_connect_clicked(
        &mut self,
        address: &str,
        token: &str,
    ) -> Result<ConnCommand, &'static str> {
        self.address = address.to_string();
        self.token = token.to_string();

        let trimmed_addr = address.trim();
        let trimmed_token = token.trim();

        if crate::conn::url::ws_url(trimmed_addr).is_err() || trimmed_token.is_empty() {
            self.status_key = Some("error.invalidParam");
            self.status_is_error = true;
            return Err("error.invalidParam");
        }

        self.status_key = Some("conn.connecting");
        self.status_is_error = false;
        self.pending_target = Some((trimmed_addr.to_string(), trimmed_token.to_string()));

        let command = self.next_connect(trimmed_addr.to_string(), trimmed_token.to_string());
        // 接続しようとしている先。未登録なら None（Welcome で保存名が決まる）。last_host は成功時だけ更新する
        self.current_host = self
            .config
            .hosts
            .iter()
            .find(|h| h.address == trimmed_addr)
            .map(|h| h.name.clone());
        if self.host_modal {
            // 2 台目以降の登録：別ホストの状態は引きずらない
            self.reset_host_state();
            self.host_modal = false;
        }
        Ok(command)
    }

    /// SCR-015 の「この端末で再接続」ボタン押下。
    pub fn on_reconnect_here(&mut self) -> Option<ConnCommand> {
        if self.conn.phase == ConnPhase::Superseded {
            Some(ConnCommand::ReconnectHere)
        } else {
            None
        }
    }

    /// 接続タスクからのイベントを反映し、必要な副作用を返す。
    pub fn on_event(&mut self, event: &ConnEvent) -> Vec<Effect> {
        self.conn.apply(event);
        let mut effects = Vec::new();

        if matches!(
            event,
            ConnEvent::Welcome { .. } | ConnEvent::Denied(_) | ConnEvent::Stopped
        ) {
            self.connect_in_flight = false;
        }
        if matches!(event, ConnEvent::Denied(_) | ConnEvent::Stopped) {
            self.pending_select = None;
        }
        match event {
            ConnEvent::Connecting { reconnect } => {
                if !*reconnect {
                    self.status_key = None;
                    self.status_is_error = false;
                }
            }
            ConnEvent::Welcome { welcome, reconnect } => {
                self.status_key = None;
                self.status_is_error = false;
                self.host_version = Some(welcome.host_version.clone());

                // 利用者が入れた接続先（pending_target）があれば reconnect を問わず保存する。
                // 自動の再接続（pending なし・reconnect=true）では保存しない。
                let target = self.pending_target.take().or_else(|| {
                    if *reconnect {
                        return None;
                    }
                    let addr = self.address.trim();
                    let tok = self.token.trim();
                    if !addr.is_empty() && !tok.is_empty() {
                        Some((addr.to_string(), tok.to_string()))
                    } else {
                        None
                    }
                });
                {
                    if let Some((addr, tok)) = target {
                        let name = self
                            .config
                            .hosts
                            .iter()
                            .find(|h| h.address == addr && !h.name.is_empty())
                            .map(|h| h.name.clone())
                            .unwrap_or_else(|| host_name(&addr));
                        self.config.remember_host(HostEntry {
                            name: name.clone(),
                            address: addr,
                            token: tok,
                        });
                        // 名前の衝突で保存名が変わることがある。確定した名前に合わせる
                        let saved = self.config.ui.last_host.clone().unwrap_or(name);
                        self.connected_host_name = Some(saved.clone());
                        self.current_host = Some(saved);
                        effects.push(Effect::SaveConfig);
                    }
                }
            }
            ConnEvent::Denied(code) => {
                if *code == ErrorCode::Superseded {
                    self.status_key = None;
                    self.status_is_error = false;
                } else {
                    // AUTH_FAILED 等でもトークンは消さない（docs/design/03_architecture.md）
                    self.status_key = Some(error_key_for_code(*code));
                    self.status_is_error = true;
                }
            }
            ConnEvent::TargetChanged
            | ConnEvent::Stopped
            | ConnEvent::Closed
            | ConnEvent::ResyncDone { .. }
            | ConnEvent::SeqTooOld { .. }
            | ConnEvent::Message(_) => {}
        }

        // 本体画面（応答待ちの失敗・一覧と履歴の取り直し・メッセージの振り分け）
        let now = self.now_ms;
        match event {
            ConnEvent::Welcome { welcome, reconnect } => {
                // 新しい接続：選択待ちのための取り直しはやり直す
                self.pending_select_expanded = false;
                effects.extend(self.main.on_welcome(welcome, &mut self.config, now));
                self.main.resyncing = *reconnect;
            }
            ConnEvent::ResyncDone { .. } | ConnEvent::SeqTooOld { .. } => {
                self.main.resyncing = false;
                effects.extend(self.main.on_resync(&mut self.config, now));
            }
            ConnEvent::Closed => {
                self.main.resyncing = false;
                effects.extend(self.main.on_connection_lost(
                    LocalFailure::Closed,
                    &mut self.config,
                    now,
                ));
            }
            ConnEvent::Stopped => {
                effects.extend(self.main.on_connection_lost(
                    LocalFailure::Stopped,
                    &mut self.config,
                    now,
                ));
            }
            ConnEvent::Denied(_) => {
                effects.extend(self.main.on_connection_lost(
                    LocalFailure::Denied,
                    &mut self.config,
                    now,
                ));
            }
            ConnEvent::TargetChanged => {
                effects.extend(self.main.on_connection_lost(
                    LocalFailure::TargetChanged,
                    &mut self.config,
                    now,
                ));
                self.main.reset(self.ids.clone(), &self.config);
            }
            ConnEvent::Message(env) => {
                effects.extend(self.main.on_message(env, &mut self.config, now));
            }
            ConnEvent::Connecting { .. } => {}
        }

        effects.extend(self.try_pending_select());
        effects
    }

    /// 言語を切り替える。`config.ui.language` を更新し、保存が必要なら `Effect::SaveConfig` を返す。
    pub fn set_language(&mut self, lang: Language) -> Vec<Effect> {
        self.language = lang;
        if self.config.ui.language != Some(lang) {
            self.config.ui.language = Some(lang);
            vec![Effect::SaveConfig]
        } else {
            Vec::new()
        }
    }
}
