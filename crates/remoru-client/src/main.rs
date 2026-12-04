//! remoru-client（exe）のエントリポイント。
//!
//! 設定（`config.toml`）・接続タスク（tokio 別スレッド）・Slint UI を結線する。
//! 設計は docs/design/03_architecture.md「動き方」「配置 > exe」に従う。

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use remoru_client::app::{AppModel, BannerKind, Effect};
use remoru_client::config::{self, Language};
use remoru_client::conn::task::ConnOptions;
use remoru_client::conn::{self, ConnCommand, ConnEnvelope};
use remoru_client::{i18n, strings, theme, ui};
use slint::ComponentHandle;

fn main() -> Result<(), slint::PlatformError> {
    init_tracing();

    let config_path = config::default_path();
    let (loaded_config, config_load_failed) = match &config_path {
        Some(path) => match config::load(path) {
            Ok(cfg) => (cfg, false),
            Err(err) => {
                // ConfigError はトークンを含まない（config.rs）
                tracing::warn!(
                    error = %err,
                    "設定ファイルの読み込みに失敗したため既定値で起動します"
                );
                (config::Config::default(), true)
            }
        },
        None => {
            tracing::warn!("設定ファイルの保存先ディレクトリを取得できませんでした");
            (config::Config::default(), false)
        }
    };

    let window = ui::AppWindow::new()?;

    let language = i18n::resolve_language(loaded_config.ui.language);
    let os_dark = Some(window.get_os_dark());
    let theme_global = window.global::<ui::Theme>();
    theme_global.set_dark(theme::resolve_dark(loaded_config.ui.theme, os_dark));
    theme_global.set_font_size(theme::font_px(loaded_config.ui.font_size));
    window
        .global::<ui::Tr>()
        .set_s(strings::strings_for(language));

    let mut initial_model = AppModel::new(loaded_config, language);
    let startup_cmd = initial_model.startup_command();
    if config_load_failed {
        initial_model.set_status_error("error.unknown");
    }
    sync_ui(&window, &initial_model, true);

    let model = Arc::new(Mutex::new(initial_model));
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<ConnCommand>();
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<ConnEnvelope>();

    // 接続タスクを tokio マルチスレッドランタイムの別スレッドで動かす
    let weak_for_net = window.as_weak();
    let model_for_net = Arc::clone(&model);
    let cfg_path_for_net = config_path.clone();
    let net_thread = match std::thread::Builder::new()
        .name("remoru-net".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    tracing::error!(error = %err, "tokio ランタイムの起動に失敗しました");
                    return;
                }
            };
            rt.block_on(async move {
                let conn_handle = conn::task::spawn(ConnOptions::default(), cmd_rx, ev_tx);
                while let Some(event) = ev_rx.recv().await {
                    let weak = weak_for_net.clone();
                    let model = Arc::clone(&model_for_net);
                    let cfg_path = cfg_path_for_net.clone();
                    if let Err(err) = slint::invoke_from_event_loop(move || {
                        let (effects, config_snapshot) = {
                            let mut guard = lock_model(&model);
                            let effects = guard.on_envelope(&event);
                            if let Some(win) = weak.upgrade() {
                                sync_ui(&win, &guard, false);
                            }
                            let snapshot = if effects.is_empty() {
                                None
                            } else {
                                Some(guard.config.clone())
                            };
                            (effects, snapshot)
                        };
                        if let Some(cfg) = config_snapshot {
                            run_effects(&effects, &cfg, cfg_path.as_deref());
                        }
                    }) {
                        tracing::debug!(
                            error = %err,
                            "UI イベントループが終了したためイベント配送を終了します"
                        );
                        break;
                    }
                }
                let _ = conn_handle.await;
            });
        }) {
        Ok(handle) => Some(handle),
        Err(err) => {
            tracing::error!(error = %err, "通信スレッドの起動に失敗しました");
            None
        }
    };

    // コールバック：接続ボタン
    {
        let weak = window.as_weak();
        let model = Arc::clone(&model);
        let cmd_tx = cmd_tx.clone();
        window.on_connect_clicked(move |address, token| {
            let cmd = {
                let mut guard = lock_model(&model);
                let result = guard.on_connect_clicked(address.as_str(), token.as_str());
                if let Some(win) = weak.upgrade() {
                    sync_ui(&win, &guard, false);
                }
                result.ok()
            };
            if let Some(cmd) = cmd
                && cmd_tx.send(cmd).is_err()
            {
                tracing::warn!("接続タスクへの接続コマンド送信に失敗しました");
            }
        });
    }

    // コールバック：SUPERSEDED 時の「この端末で再接続」
    {
        let model = Arc::clone(&model);
        let cmd_tx = cmd_tx.clone();
        window.on_reconnect_here(move || {
            let cmd = {
                let mut guard = lock_model(&model);
                guard.on_reconnect_here()
            };
            if let Some(cmd) = cmd
                && cmd_tx.send(cmd).is_err()
            {
                tracing::warn!("接続タスクへの再接続コマンド送信に失敗しました");
            }
        });
    }

    // コールバック：言語切替（ja / en）
    {
        let weak = window.as_weak();
        let model = Arc::clone(&model);
        let cfg_path = config_path.clone();
        window.on_set_language(move |code| {
            let lang = match code.as_str() {
                "ja" => Language::Ja,
                "en" => Language::En,
                _ => return,
            };
            let (effects, config_snapshot) = {
                let mut guard = lock_model(&model);
                let effects = guard.set_language(lang);
                if let Some(win) = weak.upgrade() {
                    win.global::<ui::Tr>().set_s(strings::strings_for(lang));
                    sync_ui(&win, &guard, false);
                }
                let snapshot = if effects.is_empty() {
                    None
                } else {
                    Some(guard.config.clone())
                };
                (effects, snapshot)
            };
            if let Some(cfg) = config_snapshot {
                run_effects(&effects, &cfg, cfg_path.as_deref());
            }
        });
    }

    // 起動時の自動接続（ui.last_host がある場合）
    if let Some(cmd) = startup_cmd
        && cmd_tx.send(cmd).is_err()
    {
        tracing::warn!("起動時の自動接続コマンド送信に失敗しました");
    }

    let run_result = window.run();

    // 窓を閉じたら Shutdown を送る。窓のコールバックが cmd_tx の複製を持っていても、
    // Shutdown で接続タスクが終わり ev_tx が drop されて配送ループも終わる。
    let _ = cmd_tx.send(ConnCommand::Shutdown);
    drop(cmd_tx);
    drop(window);
    if let Some(handle) = net_thread {
        let _ = handle.join();
    }

    run_result
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn lock_model(model: &Mutex<AppModel>) -> MutexGuard<'_, AppModel> {
    match model.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("AppModel のロックが poisoned 状態のため復帰します");
            poisoned.into_inner()
        }
    }
}

fn lang_code(lang: Language) -> &'static str {
    match lang {
        Language::Ja => "ja",
        Language::En => "en",
    }
}

fn to_ui_banner(kind: BannerKind) -> ui::BannerKind {
    match kind {
        BannerKind::None => ui::BannerKind::None,
        BannerKind::Disconnected => ui::BannerKind::Disconnected,
        BannerKind::Superseded => ui::BannerKind::Superseded,
        BannerKind::Reloading => ui::BannerKind::Reloading,
    }
}

fn sync_ui(window: &ui::AppWindow, model: &AppModel, sync_inputs: bool) {
    if sync_inputs {
        window.set_address(model.address.clone().into());
        window.set_token(model.token.clone().into());
    }
    window.set_show_connect_screen(model.shows_connect_screen());
    window.set_language(lang_code(model.language).into());
    window.set_connecting(model.is_connecting());

    let status_text = model
        .status_key()
        .map(|key| i18n::text(model.language, key))
        .unwrap_or_default();
    window.set_status_text(status_text.into());
    window.set_status_is_error(model.status_is_error());

    window.set_banner_kind(to_ui_banner(model.banner()));
    window.set_connected(model.conn.can_send());
    window.set_connected_host(model.connected_host_name.clone().unwrap_or_default().into());
    window.set_host_version(model.host_version.clone().unwrap_or_default().into());
}

fn run_effects(effects: &[Effect], config: &config::Config, config_path: Option<&Path>) {
    for effect in effects {
        match effect {
            Effect::SaveConfig => {
                let Some(path) = config_path else {
                    tracing::warn!("設定ファイルの保存先が未確定のため保存を省略しました");
                    continue;
                };
                if let Err(err) = config::save(path, config) {
                    tracing::warn!(error = %err, "設定ファイルの保存に失敗しました");
                }
            }
        }
    }
}
