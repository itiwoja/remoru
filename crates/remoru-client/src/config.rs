//! `config.toml` の読み書き（docs/design/03_architecture.md「配置 > exe」）。
//!
//! 型は親（#20 の骨組み）が決めたもの。中身の実装とテストは作業単位 B。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// 接続先ごとの設定（`[[hosts]]`）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    pub name: String,
    /// `host:port`。ポートを省いたら 4649。`ws://` は付けない
    pub address: String,
    pub token: String,
}

/// 言語。無ければ OS のロケールから決める（`crate::i18n`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Ja,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    Light,
    Dark,
    #[default]
    System,
}

/// 文字サイズ。13 / 14 / 15.5px（docs/design/02_ui.md）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontSize {
    Small,
    #[default]
    Normal,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SendKey {
    #[default]
    Enter,
    CtrlEnter,
    ShiftEnter,
}

/// `[ui]`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    /// 起動時に自動で接続する先（最後に接続できた `hosts.name`）
    pub last_host: Option<String>,
    pub language: Option<Language>,
    pub theme: ThemePref,
    pub font_size: FontSize,
    pub send_key: SendKey,
    pub sidebar_width: u32,
    pub file_pane_width: u32,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            last_host: None,
            language: None,
            theme: ThemePref::default(),
            font_size: FontSize::default(),
            send_key: SendKey::default(),
            sidebar_width: 264,
            file_pane_width: 400,
        }
    }
}

/// トークンをログに出さないよう伏せる。
impl std::fmt::Debug for HostEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostEntry")
            .field("name", &self.name)
            .field("address", &self.address)
            .field("token", &"***")
            .finish()
    }
}

/// `config.toml` 全体。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hosts: Vec<HostEntry>,
    pub ui: UiPrefs,
    /// `[chat."<sessionId>"]`。SCR-006 で選んだ内容（スレッドごと）
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub chat: BTreeMap<String, ChatPref>,
}

/// `[chat."<sessionId>"]` の 1 件（docs/design/03_architecture.md「配置 > exe」）。
/// 未知のキーは読み飛ばす（保存で消える。`[ui]` などと同じ方針）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatPref {
    pub harness: remoru_protocol::HarnessKind,
    pub model: String,
    /// ハーネスが effort に対応しないときは省く
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("設定ファイルを読み書きできません: {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("設定ファイルの形式が正しくありません: {path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("設定を書き出せません: {0}")]
    Serialize(String),
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 既定の置き場所。Windows は `%APPDATA%\remoru\config.toml`、Linux は `~/.config/remoru/config.toml`。
pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("remoru").join("config.toml"))
}

/// 読む。ファイルが無ければ既定値。
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    toml::from_str::<Config>(&raw).map_err(|err| {
        // トークンがエラー文に漏れないよう、入力の抜粋は含めず行番号だけを返す。
        let message = match err.span() {
            Some(span) => {
                let offset = span.start.min(raw.len());
                let line = raw.as_bytes()[..offset]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                format!("{line} 行目の構文または値が正しくありません")
            }
            None => "TOML の構文または値が正しくありません".to_string(),
        };
        ConfigError::Parse {
            path: path.to_path_buf(),
            message,
        }
    })
}

/// 一時ファイルに書いてから rename で置き換える。Unix はファイル 0600・ディレクトリ 0700。
pub fn save(path: &Path, config: &Config) -> Result<(), ConfigError> {
    // 失敗時にもトークンが漏れないよう固定文言にする。
    let serialized = toml::to_string_pretty(config)
        .map_err(|_| ConfigError::Serialize("TOML への変換に失敗しました".to_string()))?;

    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    ensure_parent_dir(parent, path)?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let pid = std::process::id();

    let (tmp_path, mut file) = loop {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    };

    let write_result = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(serialized.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(source) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    if let Err(source) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    Ok(())
}

fn ensure_parent_dir(parent: &Path, target_path: &Path) -> Result<(), ConfigError> {
    if parent.exists() {
        // アプリ専用ディレクトリ（`remoru`）は既存でも 0700 に補正する（docs/design/03_architecture.md「配置 > exe」）。
        // それ以外の親（任意の保存先）は既存権限を触らない。
        #[cfg(unix)]
        if parent.is_dir() && parent.file_name() == Some(std::ffi::OsStr::new("remoru")) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).map_err(
                |source| ConfigError::Io {
                    path: target_path.to_path_buf(),
                    source,
                },
            )?;
        }
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(parent).map_err(|source| ConfigError::Io {
        path: target_path.to_path_buf(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).map_err(
            |source| ConfigError::Io {
                path: target_path.to_path_buf(),
                source,
            },
        )?;
    }
    Ok(())
}

impl Config {
    /// セッションで選んだハーネス・モデル・effort。
    pub fn chat_pref(&self, session_id: &str) -> Option<&ChatPref> {
        self.chat.get(session_id)
    }

    /// セッションの選択を覚える。変わったら true（保存が要る）。
    pub fn set_chat_pref(&mut self, session_id: &str, pref: ChatPref) -> bool {
        if self.chat.get(session_id) == Some(&pref) {
            return false;
        }
        self.chat.insert(session_id.to_string(), pref);
        true
    }

    /// セッションの選択を消す（ワークツリーを消したとき）。あれば true。
    pub fn remove_chat_pref(&mut self, session_id: &str) -> bool {
        self.chat.remove(session_id).is_some()
    }

    /// `ui.last_host` の接続先。無い・名前が見つからなければ None。
    pub fn last_host(&self) -> Option<&HostEntry> {
        let name = self.ui.last_host.as_deref()?;
        self.hosts.iter().find(|entry| entry.name == name)
    }

    /// 保存済みの接続先を削除する。
    pub fn remove_host(&mut self, name: &str) -> bool {
        let before = self.hosts.len();
        self.hosts.retain(|host| host.name != name);
        if self.hosts.len() == before {
            return false;
        }
        if self.ui.last_host.as_deref() == Some(name) {
            self.ui.last_host = None;
        }
        true
    }

    /// 接続に成功した先を記録する。同じ address があれば name・token を上書きし、無ければ足す。
    /// 別の address の既存エントリと name が衝突する場合は `address`（それでも衝突すれば `address (2)` 以降の連番）
    /// にして一意性を保ち、`ui.last_host` を確定した名前にする。
    pub fn remember_host(&mut self, mut entry: HostEntry) {
        let existing_idx = self
            .hosts
            .iter()
            .position(|existing| existing.address == entry.address);

        entry.name = self.resolve_unique_name(&entry.name, &entry.address, existing_idx);
        self.ui.last_host = Some(entry.name.clone());

        if let Some(idx) = existing_idx {
            self.hosts[idx].name = entry.name;
            self.hosts[idx].token = entry.token;
        } else {
            self.hosts.push(entry);
        }
    }

    fn resolve_unique_name(&self, desired: &str, address: &str, skip_idx: Option<usize>) -> String {
        let is_taken = |candidate: &str| {
            self.hosts
                .iter()
                .enumerate()
                .any(|(idx, existing)| Some(idx) != skip_idx && existing.name == candidate)
        };

        if !is_taken(desired) {
            return desired.to_string();
        }
        if !is_taken(address) {
            return address.to_string();
        }
        let mut n = 2usize;
        loop {
            let candidate = format!("{address} ({n})");
            if !is_taken(&candidate) {
                return candidate;
            }
            n += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_path_points_to_remoru_config_toml() {
        let expected = dirs::config_dir().map(|dir| dir.join("remoru").join("config.toml"));
        assert_eq!(default_path(), expected);
        if let Some(path) = default_path() {
            assert!(path.ends_with(Path::new("remoru").join("config.toml")));
        }
    }

    #[test]
    fn load_missing_file_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.toml");
        let loaded = load(&path).unwrap();
        assert_eq!(loaded, Config::default());
    }

    #[test]
    fn load_architecture_doc_toml_example() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        // docs/design/03_architecture.md「配置 > exe」の TOML 例（コメントを除く）
        let toml = r#"
[[hosts]]
name = "dev-server-01"
address = "dev-server-01:4649"
token = "sample-token-123"

[ui]
last_host = "dev-server-01"
language = "ja"
theme = "system"
font_size = "normal"
send_key = "enter"
sidebar_width = 264
file_pane_width = 400
"#;
        std::fs::write(&path, toml).unwrap();

        let loaded = load(&path).unwrap();
        assert_eq!(
            loaded,
            Config {
                hosts: vec![HostEntry {
                    name: "dev-server-01".to_string(),
                    address: "dev-server-01:4649".to_string(),
                    token: "sample-token-123".to_string(),
                }],
                ui: UiPrefs {
                    last_host: Some("dev-server-01".to_string()),
                    language: Some(Language::Ja),
                    theme: ThemePref::System,
                    font_size: FontSize::Normal,
                    send_key: SendKey::Enter,
                    sidebar_width: 264,
                    file_pane_width: 400,
                },
                chat: BTreeMap::new(),
            }
        );
    }

    #[test]
    fn load_partial_ui_fills_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let toml = r#"
[ui]
theme = "dark"
send_key = "ctrl-enter"
"#;
        std::fs::write(&path, toml).unwrap();

        let loaded = load(&path).unwrap();
        assert!(loaded.hosts.is_empty());
        assert_eq!(
            loaded.ui,
            UiPrefs {
                theme: ThemePref::Dark,
                send_key: SendKey::CtrlEnter,
                ..UiPrefs::default()
            }
        );

        // 空ファイルでも既定値になる
        std::fs::write(&path, "").unwrap();
        assert_eq!(load(&path).unwrap(), Config::default());
    }

    #[test]
    fn load_broken_toml_returns_parse_error_without_token() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "super-secret-token-xyz-98765";

        let cases = [
            // トークン行の直後に構文エラー
            format!(
                "[[hosts]]\nname = \"dev\"\naddress = \"dev:4649\"\ntoken = \"{secret}\"\n[ui]\nbroken =\n"
            ),
            // トークン行自体が壊れている（引用符なし）
            format!("[[hosts]]\nname = \"dev\"\naddress = \"dev:4649\"\ntoken = {secret}\n"),
            // 不正な列挙値にトークン相当の文字列が入っている
            format!("[ui]\ntheme = \"{secret}\"\n"),
        ];

        for (idx, body) in cases.iter().enumerate() {
            let path = dir.path().join(format!("broken-{idx}.toml"));
            std::fs::write(&path, body).unwrap();

            let err = load(&path).unwrap_err();
            assert!(
                matches!(err, ConfigError::Parse { .. }),
                "case {idx}: expected Parse error, got {err:?}"
            );
            let display = err.to_string();
            let debug = format!("{err:?}");
            assert!(
                !display.contains(secret),
                "case {idx}: Display にトークンが含まれている: {display}"
            );
            assert!(
                !debug.contains(secret),
                "case {idx}: Debug にトークンが含まれている: {debug}"
            );
        }
    }

    #[test]
    fn save_creates_parent_dir_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("remoru").join("config.toml");

        let config = Config {
            hosts: vec![
                HostEntry {
                    name: "dev-01".to_string(),
                    address: "dev-01:4649".to_string(),
                    token: "tok-aaa".to_string(),
                },
                HostEntry {
                    name: "dev-02".to_string(),
                    address: "100.81.57.32:5000".to_string(),
                    token: "tok-bbb".to_string(),
                },
            ],
            ui: UiPrefs {
                last_host: Some("dev-02".to_string()),
                language: Some(Language::En),
                theme: ThemePref::Light,
                font_size: FontSize::Large,
                send_key: SendKey::ShiftEnter,
                sidebar_width: 300,
                file_pane_width: 450,
            },
            chat: BTreeMap::new(),
        };

        save(&path, &config).unwrap();
        assert_eq!(load(&path).unwrap(), config);

        // 上書き保存でも一時ファイルが残らず更新される
        let mut updated = config.clone();
        updated.ui.theme = ThemePref::Dark;
        save(&path, &updated).unwrap();
        assert_eq!(load(&path).unwrap(), updated);

        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(entries.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn save_sets_unix_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("remoru");
        let path = parent.join("config.toml");

        let config = Config {
            hosts: vec![HostEntry {
                name: "dev".to_string(),
                address: "dev:4649".to_string(),
                token: "secret-tok".to_string(),
            }],
            ui: UiPrefs::default(),
            chat: BTreeMap::new(),
        };

        save(&path, &config).unwrap();

        let dir_mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        // 上書き保存後も 0o600 を保つ
        save(&path, &config).unwrap();
        let file_mode_after = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode_after, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn save_fixes_existing_remoru_dir_permissions_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let config = Config::default();

        // 既存の remoru/ が 0755・0777 なら 0700 に補正する
        for (label, initial_mode) in [("mode755", 0o755), ("mode777", 0o777)] {
            let parent = dir.path().join(label).join("remoru");
            std::fs::create_dir_all(&parent).unwrap();
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(initial_mode))
                .unwrap();
            assert_eq!(
                std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
                initial_mode
            );

            let path = parent.join("config.toml");
            save(&path, &config).unwrap();

            assert_eq!(
                std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
                0o700,
                "{label}: remoru/ は 0700 に補正されること"
            );
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // アプリ専用でない既存の other/ は権限を変えない
        let other = dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            std::fs::metadata(&other).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let other_path = other.join("config.toml");
        save(&other_path, &config).unwrap();

        assert_eq!(
            std::fs::metadata(&other).unwrap().permissions().mode() & 0o777,
            0o755,
            "other/ の既存権限は変えないこと"
        );
        assert_eq!(
            std::fs::metadata(&other_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // 新規作成する other_new/ は 0700 で作る
        let other_new = dir.path().join("other_new");
        save(&other_new.join("config.toml"), &config).unwrap();
        assert_eq!(
            std::fs::metadata(&other_new).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn save_rename_failure_leaves_target_and_cleans_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("remoru");
        let path = parent.join("config.toml");
        std::fs::create_dir_all(&path).unwrap();
        let marker = path.join("keep.txt");
        std::fs::write(&marker, "keep").unwrap();

        let err = save(&path, &Config::default()).unwrap_err();
        assert!(
            matches!(err, ConfigError::Io { .. }),
            "expected Io error, got {err:?}"
        );
        assert!(path.is_dir());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "keep");

        // 一時ファイルが残っていないこと
        let entries: Vec<_> = std::fs::read_dir(&parent)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].file_name(), "config.toml");
    }

    #[cfg(unix)]
    #[test]
    fn save_failure_keeps_existing_config_and_leaves_no_temp_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        // remoru/ だと save が 0700 に戻すため、アプリ専用でないディレクトリを使う
        let parent = dir.path().join("readonly_other");
        let path = parent.join("config.toml");

        let original = Config {
            hosts: vec![HostEntry {
                name: "dev".to_string(),
                address: "dev:4649".to_string(),
                token: "tok-orig".to_string(),
            }],
            ui: UiPrefs::default(),
            chat: BTreeMap::new(),
        };
        save(&path, &original).unwrap();
        let before = std::fs::read(&path).unwrap();

        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o500)).unwrap();
        let updated = Config {
            hosts: vec![HostEntry {
                name: "dev".to_string(),
                address: "dev:4649".to_string(),
                token: "tok-new".to_string(),
            }],
            ui: UiPrefs::default(),
            chat: BTreeMap::new(),
        };
        let result = save(&path, &updated);
        // tempdir の後片付けが失敗しないよう先に権限を戻す
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();

        let err = result.unwrap_err();
        assert!(
            matches!(err, ConfigError::Io { .. }),
            "expected Io error, got {err:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(load(&path).unwrap(), original);

        let entries: Vec<_> = std::fs::read_dir(&parent)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].file_name(), "config.toml");
    }

    #[test]
    fn remember_host_avoids_name_collisions() {
        use std::collections::BTreeSet;

        let assert_unique_names = |cfg: &Config| {
            let unique: BTreeSet<&str> = cfg.hosts.iter().map(|h| h.name.as_str()).collect();
            assert_eq!(
                unique.len(),
                cfg.hosts.len(),
                "hosts の name が重複している: {:?}",
                cfg.hosts
            );
        };

        // 1. 同名・別アドレス
        let mut cfg = Config::default();
        cfg.remember_host(HostEntry {
            name: "dev".to_string(),
            address: "host-a:4649".to_string(),
            token: "tok-a".to_string(),
        });
        cfg.remember_host(HostEntry {
            name: "dev".to_string(),
            address: "host-b:4649".to_string(),
            token: "tok-b".to_string(),
        });
        assert_unique_names(&cfg);
        assert_eq!(cfg.hosts.len(), 2);
        assert_eq!(cfg.hosts[0].name, "dev");
        assert_eq!(cfg.hosts[1].name, "host-b:4649");
        assert_eq!(cfg.last_host(), Some(&cfg.hosts[1]));
        assert_eq!(cfg.last_host().unwrap().address, "host-b:4649");

        // 2. 既存エントリの名前変更での衝突
        cfg.remember_host(HostEntry {
            name: "staging".to_string(),
            address: "host-c:4649".to_string(),
            token: "tok-c".to_string(),
        });
        cfg.remember_host(HostEntry {
            name: "dev".to_string(),
            address: "host-c:4649".to_string(),
            token: "tok-c-updated".to_string(),
        });
        assert_unique_names(&cfg);
        assert_eq!(cfg.hosts.len(), 3);
        assert_eq!(cfg.hosts[2].name, "host-c:4649");
        assert_eq!(cfg.hosts[2].token, "tok-c-updated");
        assert_eq!(cfg.last_host(), Some(&cfg.hosts[2]));

        // 3. 同じホストの別ポート（127.0.0.1:4649 と 127.0.0.1:4650 を host 部分の名前 127.0.0.1 で登録）
        let mut same_host = Config::default();
        same_host.remember_host(HostEntry {
            name: "127.0.0.1".to_string(),
            address: "127.0.0.1:4649".to_string(),
            token: "tok-4649".to_string(),
        });
        assert_eq!(same_host.last_host().unwrap().address, "127.0.0.1:4649");

        same_host.remember_host(HostEntry {
            name: "127.0.0.1".to_string(),
            address: "127.0.0.1:4650".to_string(),
            token: "tok-4650".to_string(),
        });
        assert_unique_names(&same_host);
        assert_eq!(same_host.hosts.len(), 2);
        assert_eq!(same_host.hosts[0].name, "127.0.0.1");
        assert_eq!(same_host.hosts[1].name, "127.0.0.1:4650");
        assert_eq!(same_host.last_host().unwrap().address, "127.0.0.1:4650");
        assert_eq!(same_host.last_host().unwrap().token, "tok-4650");

        // 4. address そのものも既存 name と衝突するときは連番 (2), (3) を付ける
        let mut seq_cfg = Config::default();
        seq_cfg.remember_host(HostEntry {
            name: "host-x:4649".to_string(),
            address: "other-1:4649".to_string(),
            token: "t1".to_string(),
        });
        seq_cfg.remember_host(HostEntry {
            name: "host-x:4649 (2)".to_string(),
            address: "other-2:4649".to_string(),
            token: "t2".to_string(),
        });
        seq_cfg.remember_host(HostEntry {
            name: "dev".to_string(),
            address: "other-3:4649".to_string(),
            token: "t3".to_string(),
        });
        seq_cfg.remember_host(HostEntry {
            name: "dev".to_string(),
            address: "host-x:4649".to_string(),
            token: "tx".to_string(),
        });
        assert_unique_names(&seq_cfg);
        assert_eq!(seq_cfg.last_host().unwrap().address, "host-x:4649");
        assert_eq!(seq_cfg.last_host().unwrap().name, "host-x:4649 (3)");
    }

    #[test]
    fn last_host_and_remember_host() {
        let mut cfg = Config::default();
        assert_eq!(cfg.last_host(), None);

        cfg.ui.last_host = Some("ghost".to_string());
        assert_eq!(cfg.last_host(), None);

        cfg.remember_host(HostEntry {
            name: "first".to_string(),
            address: "host-a:4649".to_string(),
            token: "tok-1".to_string(),
        });
        assert_eq!(cfg.hosts.len(), 1);
        assert_eq!(cfg.ui.last_host.as_deref(), Some("first"));
        assert_eq!(cfg.last_host().unwrap().token, "tok-1");

        // 別アドレスは末尾に追加
        cfg.remember_host(HostEntry {
            name: "second".to_string(),
            address: "host-b:4649".to_string(),
            token: "tok-2".to_string(),
        });
        assert_eq!(cfg.hosts.len(), 2);
        assert_eq!(cfg.hosts[1].name, "second");
        assert_eq!(cfg.ui.last_host.as_deref(), Some("second"));
        assert_eq!(cfg.last_host().unwrap().address, "host-b:4649");

        // 同じ address は name と token を上書きし重複させない
        cfg.remember_host(HostEntry {
            name: "first-renamed".to_string(),
            address: "host-a:4649".to_string(),
            token: "tok-1-new".to_string(),
        });
        assert_eq!(cfg.hosts.len(), 2);
        assert_eq!(cfg.hosts[0].name, "first-renamed");
        assert_eq!(cfg.hosts[0].token, "tok-1-new");
        assert_eq!(cfg.ui.last_host.as_deref(), Some("first-renamed"));
        assert_eq!(cfg.last_host().unwrap(), &cfg.hosts[0]);
    }

    #[test]
    fn chat_pref_roundtrip_and_effort_optional() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = Config::default();
        assert!(cfg.set_chat_pref(
            "s-1",
            ChatPref {
                harness: remoru_protocol::HarnessKind::ClaudeCode,
                model: "anthropic/claude-sonnet-5-5".to_string(),
                effort: Some("medium".to_string()),
            },
        ));
        assert!(cfg.set_chat_pref(
            "s-2",
            ChatPref {
                harness: remoru_protocol::HarnessKind::Pi,
                model: "m".to_string(),
                effort: None,
            },
        ));
        // 同じ内容なら保存不要
        assert!(!cfg.set_chat_pref(
            "s-2",
            ChatPref {
                harness: remoru_protocol::HarnessKind::Pi,
                model: "m".to_string(),
                effort: None,
            },
        ));
        save(&path, &cfg).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            raw.contains("[chat.s-1]") || raw.contains("[chat.\"s-1\"]"),
            "{raw}"
        );
        assert!(raw.contains("harness = \"claude-code\""), "{raw}");
        assert_eq!(raw.matches("effort").count(), 1, "effort は省く: {raw}");
        assert_eq!(load(&path).unwrap(), cfg);
        assert!(cfg.remove_chat_pref("s-1"));
        assert!(!cfg.remove_chat_pref("s-1"));
    }

    #[test]
    fn chat_pref_loads_without_effort_and_ignores_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let toml = r#"
[chat."s-9"]
harness = "opencode"
model = "x/y"
future_key = 1
"#;
        std::fs::write(&path, toml).unwrap();
        let loaded = load(&path).unwrap();
        let pref = loaded.chat_pref("s-9").unwrap();
        assert_eq!(pref.harness, remoru_protocol::HarnessKind::Opencode);
        assert_eq!(pref.effort, None);
        // 空の chat は書き出さない
        save(&path, &Config::default()).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("chat"));
    }

    #[test]
    fn host_entry_debug_redacts_token() {
        let entry = HostEntry {
            name: "dev-01".to_string(),
            address: "dev-01:4649".to_string(),
            token: "my-very-secret-token".to_string(),
        };
        let rendered = format!("{entry:?}");
        assert!(!rendered.contains("my-very-secret-token"));
        assert!(rendered.contains("***"));
        assert!(rendered.contains("dev-01"));

        let cfg = Config {
            hosts: vec![entry],
            ui: UiPrefs::default(),
            chat: BTreeMap::new(),
        };
        assert!(!format!("{cfg:?}").contains("my-very-secret-token"));
    }
}
