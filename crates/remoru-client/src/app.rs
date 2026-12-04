//! UI に依存しないアプリの状態と振る舞い（SCR-002・SCR-015・接続状態・言語切替）。
//!
//! 設計は docs/design/02_ui.md「SCR-002」「SCR-015」「接続状態」および
//! docs/design/03_architecture.md「配置 > exe」に従う。

use remoru_protocol::ErrorCode;

use crate::config::{Config, HostEntry, Language};
use crate::conn::{ConnCommand, ConnEnvelope, ConnEvent};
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// `config.toml` を保存する
    SaveConfig,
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
        Self {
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

    /// 起動時に自動接続するコマンド。`ui.last_host` の接続先があれば `Connect`（世代を 1 増やす）。
    pub fn startup_command(&mut self) -> Option<ConnCommand> {
        let (address, token) = {
            let entry = self.config.last_host()?;
            (entry.address.clone(), entry.token.clone())
        };
        Some(self.next_connect(address, token))
    }

    /// `Connect` を作る。出すたびに世代を 1 増やして覚える。
    fn next_connect(&mut self, address: String, token: String) -> ConnCommand {
        self.generation = self.generation.saturating_add(1);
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

        Ok(self.next_connect(trimmed_addr.to_string(), trimmed_token.to_string()))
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
                        self.connected_host_name = Some(name.clone());
                        self.config.remember_host(HostEntry {
                            name,
                            address: addr,
                            token: tok,
                        });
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
