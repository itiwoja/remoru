//! remoru-client（exe）のエントリポイント。
//!
//! 設定（`config.toml`）・接続タスク（tokio 別スレッド）・Slint UI を結線する。
//! 設計は docs/design/03_architecture.md「動き方」「配置 > exe」に従う。

#[cfg(debug_assertions)]
mod demo;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use remoru_client::app::{AppModel, BannerKind, Effect};
use remoru_client::config::{self, Language};
use remoru_client::conn::task::ConnOptions;
use remoru_client::conn::{self, ConnCommand, ConnEnvelope};
use remoru_client::{i18n, strings, theme, ui, wire};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, ModelRc, VecModel};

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
    #[cfg(debug_assertions)]
    let demo_enabled = std::env::var_os("REMORU_DEMO").is_some_and(|v| v == "1");
    #[cfg(debug_assertions)]
    if demo_enabled {
        demo::populate(&mut initial_model);
        window.global::<ui::Theme>().set_dark(false);
        window.global::<ui::Theme>().set_font_size(14.0);
        window
            .global::<ui::Tr>()
            .set_s(strings::strings_for(initial_model.language));
    }
    #[cfg(debug_assertions)]
    let startup_cmd = if demo_enabled {
        None
    } else {
        initial_model.startup_command()
    };
    #[cfg(not(debug_assertions))]
    let startup_cmd = initial_model.startup_command();
    if config_load_failed {
        initial_model.set_status_error("error.unknown");
    }
    sync_ui(&window, &initial_model, true);

    let model = Arc::new(Mutex::new(initial_model));
    let ids_for_net = model.lock().map(|m| m.id_gen()).unwrap_or_default();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<ConnCommand>();
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<ConnEnvelope>();

    // 接続タスクを tokio マルチスレッドランタイムの別スレッドで動かす
    let weak_for_net = window.as_weak();
    let model_for_net = Arc::clone(&model);
    let cfg_path_for_net = config_path.clone();
    let cmd_tx_for_net = cmd_tx.clone();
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
                let conn_handle =
                    conn::task::spawn(ConnOptions::default(), ids_for_net, cmd_rx, ev_tx);
                while let Some(event) = ev_rx.recv().await {
                    let weak = weak_for_net.clone();
                    let model = Arc::clone(&model_for_net);
                    let cfg_path = cfg_path_for_net.clone();
                    let cmd_tx_net = cmd_tx_for_net.clone();
                    if let Err(err) = slint::invoke_from_event_loop(move || {
                        let (effects, config_snapshot, notes, language) = {
                            let mut guard = lock_model(&model);
                            if let Some(win) = weak.upgrade() {
                                guard.main.window_active = !window_inactive(&win);
                            }
                            let effects = guard.on_envelope(&event);
                            if let Some(win) = weak.upgrade() {
                                sync_ui(&win, &guard, false);
                            }
                            let snapshot = if effects.is_empty() {
                                None
                            } else {
                                Some(guard.config.clone())
                            };
                            let notes = guard.main.take_notifications();
                            (effects, snapshot, notes, guard.language)
                        };
                        if let Some(cfg) = config_snapshot {
                            run_effects(&effects, &cfg, cfg_path.as_deref(), &cmd_tx_net);
                        }
                        if !notes.is_empty() {
                            let shared = Shared {
                                model,
                                cmd_tx: cmd_tx_net,
                                cfg_path,
                                weak,
                            };
                            show_notifications(&shared, language, notes);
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

    let shared = Shared {
        model: Arc::clone(&model),
        cmd_tx: cmd_tx.clone(),
        cfg_path: config_path.clone(),
        weak: window.as_weak(),
    };

    // コールバック：言語切替（ja / en）。SCR-002 の切替と設定（SCR-014）の両方から呼ぶ
    {
        let from_connect = shared.clone();
        window.on_set_language(move |code| from_connect.set_language(code.as_str()));
        let from_settings = shared.clone();
        window
            .global::<ui::SettingsState>()
            .on_set_language(move |code| from_settings.set_language(code.as_str()));
    }

    // 設定（SCR-014）：変更はすぐ反映し、config.toml の [ui] に保存する
    {
        let state = window.global::<ui::SettingsState>();
        let shared_theme = shared.clone();
        state.on_set_theme(move |value| {
            let pref = match value.as_str() {
                "light" => config::ThemePref::Light,
                "dark" => config::ThemePref::Dark,
                "system" => config::ThemePref::System,
                _ => return,
            };
            shared_theme.update(move |m| (m.set_theme(pref), None));
        });
        let shared_font = shared.clone();
        state.on_set_font_size(move |value| {
            let size = match value.as_str() {
                "small" => config::FontSize::Small,
                "normal" => config::FontSize::Normal,
                "large" => config::FontSize::Large,
                _ => return,
            };
            shared_font.update(move |m| (m.set_font_size(size), None));
        });
        let shared_key = shared.clone();
        state.on_set_send_key(move |value| {
            let key = match value.as_str() {
                "enter" => config::SendKey::Enter,
                "ctrl-enter" => config::SendKey::CtrlEnter,
                "shift-enter" => config::SendKey::ShiftEnter,
                _ => return,
            };
            shared_key.update(move |m| (m.set_send_key(key), None));
        });
    }

    // 接続先の切り替え・追加・削除（SCR-003）と、追加モーダルの閉じる操作
    {
        let state = window.global::<ui::HostsState>();
        let shared_select = shared.clone();
        state.on_select(move |index| {
            if let Some(win) = shared_select.weak.upgrade() {
                win.global::<ui::HostsState>().set_open(false);
            }
            shared_select.update(move |m| {
                let name = usize::try_from(index)
                    .ok()
                    .and_then(|i| m.config.hosts.get(i))
                    .map(|h| h.name.clone());
                let command = name.and_then(|n| m.switch_host(&n));
                let effects = if command.is_some() {
                    vec![Effect::SaveConfig]
                } else {
                    Vec::new()
                };
                (effects, command)
            });
        });
        let shared_remove = shared.clone();
        state.on_remove(move |index| {
            if let Some(win) = shared_remove.weak.upgrade() {
                win.global::<ui::HostsState>().set_open(false);
            }
            shared_remove.update(move |m| {
                let name = usize::try_from(index)
                    .ok()
                    .and_then(|i| m.config.hosts.get(i))
                    .map(|h| h.name.clone());
                if let Some(name) = name
                    && m.config.ui.last_host.as_deref() != Some(name.as_str())
                {
                    m.main.modals.show(
                        remoru_client::modals::ModalKind::DeleteHost { name },
                        "hosts",
                    );
                }
                (Vec::new(), None)
            });
        });
        let shared_add = shared.clone();
        state.on_add(move || {
            if let Some(win) = shared_add.weak.upgrade() {
                win.global::<ui::HostsState>().set_open(false);
                win.set_address("".into());
                win.set_token("".into());
            }
            shared_add.update(|m| {
                m.open_host_modal();
                (Vec::new(), None)
            });
        });
        let shared_close = shared.clone();
        window.on_host_modal_close(move || {
            shared_close.update(|m| {
                m.host_modal = false;
                (Vec::new(), None)
            });
        });
    }

    // 領域ごとのコールバック結線
    let ctx = wire::Ctx {
        model: Arc::clone(&model),
        cmd_tx: cmd_tx.clone(),
        config_path: config_path.clone(),
    };
    wire::layout::bind(&window, &ctx);
    wire::sidebar::bind(&window, &ctx);
    wire::thread::bind(&window, &ctx);
    wire::files::bind(&window, &ctx);
    wire::composer::bind(&window, &ctx);
    wire::modals::bind(&window, &ctx);
    wire::signin::bind(&window, &ctx);

    // 1 秒ごとの時計（要求の期限・サインインの期限）
    let started = std::time::Instant::now();
    let tick_timer = slint::Timer::default();
    {
        let weak = window.as_weak();
        let model = Arc::clone(&model);
        let cmd_tx = cmd_tx.clone();
        let cfg_path = config_path.clone();
        tick_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(1),
            move || {
                let now_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let (effects, snapshot) = {
                    let mut guard = lock_model(&model);
                    let effects = guard.tick(now_ms);
                    if let Some(win) = weak.upgrade() {
                        // system テーマは OS の設定変更に追従する（sync_ui が毎秒 OS の判定を読み直す）
                        sync_ui(&win, &guard, false);
                    }
                    let snapshot = (!effects.is_empty()).then(|| guard.config.clone());
                    (effects, snapshot)
                };
                if let Some(cfg) = snapshot {
                    run_effects(&effects, &cfg, cfg_path.as_deref(), &cmd_tx);
                }
            },
        );
    }

    #[cfg(debug_assertions)]
    install_snapshot_hook(&window);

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
    {
        let main = window.global::<ui::MainState>();
        main.set_sidebar_width(model.main.layout.sidebar_width as f32);
        main.set_file_pane_width(model.main.layout.file_pane_width as f32);
        main.set_sidebar_open(model.main.layout.sidebar_open);
        main.set_files_open(model.main.layout.files_open);
        main.set_connected(model.conn.can_send());
        main.set_host_label(model.connected_host_name.clone().unwrap_or_default().into());
    }
    window.set_connected_host(model.connected_host_name.clone().unwrap_or_default().into());
    window.set_host_version(model.host_version.clone().unwrap_or_default().into());
    window.set_host_modal_open(model.host_modal);

    if !demo_mode() {
        let theme_global = window.global::<ui::Theme>();
        theme_global.set_dark(model.is_dark(Some(window.get_os_dark())));
        theme_global.set_font_size(theme::font_px(model.config.ui.font_size));
    }

    let settings = window.global::<ui::SettingsState>();
    settings.set_language(lang_code(model.language).into());
    settings.set_theme(
        match model.config.ui.theme {
            config::ThemePref::Light => "light",
            config::ThemePref::Dark => "dark",
            config::ThemePref::System => "system",
        }
        .into(),
    );
    settings.set_font_size(
        match model.config.ui.font_size {
            config::FontSize::Small => "small",
            config::FontSize::Normal => "normal",
            config::FontSize::Large => "large",
        }
        .into(),
    );
    settings.set_send_key(
        match model.config.ui.send_key {
            config::SendKey::Enter => "enter",
            config::SendKey::CtrlEnter => "ctrl-enter",
            config::SendKey::ShiftEnter => "shift-enter",
        }
        .into(),
    );

    let hosts = window.global::<ui::HostsState>();
    let current = model.config.ui.last_host.as_deref();
    hosts.set_current_name(
        model
            .connected_host_name
            .clone()
            .or_else(|| current.map(str::to_owned))
            .unwrap_or_default()
            .into(),
    );
    hosts.set_items(ModelRc::new(VecModel::from(
        model
            .config
            .hosts
            .iter()
            .map(|host| ui::HostRowView {
                name: host.name.clone().into(),
                address: host.address.clone().into(),
                current: current == Some(host.name.as_str()),
            })
            .collect::<Vec<_>>(),
    )));
}

/// デバッグビルドの `REMORU_DEMO=1`（見た目の確認用）。テーマと文字サイズを固定する。
fn demo_mode() -> bool {
    cfg!(debug_assertions) && std::env::var_os("REMORU_DEMO").is_some_and(|v| v == "1")
}

/// 共有物をまとめた束。コールバック・通知のクリック（別スレッド経由）から使う。
#[derive(Clone)]
struct Shared {
    model: Arc<Mutex<AppModel>>,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<ConnCommand>,
    cfg_path: Option<std::path::PathBuf>,
    weak: slint::Weak<ui::AppWindow>,
}

impl Shared {
    /// モデルを変え、画面へ反映し、副作用（保存・送信）と接続コマンドを実行する。
    fn update(&self, f: impl FnOnce(&mut AppModel) -> (Vec<Effect>, Option<ConnCommand>)) {
        let (effects, command, snapshot) = {
            let mut guard = lock_model(&self.model);
            let (effects, command) = f(&mut guard);
            if let Some(win) = self.weak.upgrade() {
                sync_ui(&win, &guard, false);
            }
            let snapshot = (!effects.is_empty()).then(|| guard.config.clone());
            (effects, command, snapshot)
        };
        if let Some(cfg) = snapshot {
            run_effects(&effects, &cfg, self.cfg_path.as_deref(), &self.cmd_tx);
        }
        if let Some(command) = command
            && self.cmd_tx.send(command).is_err()
        {
            tracing::warn!("接続タスクへのコマンド送信に失敗しました");
        }
    }

    fn set_language(&self, code: &str) {
        let lang = match code {
            "ja" => Language::Ja,
            "en" => Language::En,
            _ => return,
        };
        self.update(|m| (m.set_language(lang), None));
        if let Some(win) = self.weak.upgrade() {
            win.global::<ui::Tr>().set_s(strings::strings_for(lang));
        }
    }

    /// 通知のクリック：ウィンドウを前に出して、そのスレッドを選ぶ。
    fn open_thread(&self, session_id: &str) {
        if let Some(win) = self.weak.upgrade() {
            bring_to_front(&win);
        }
        self.update(|m| {
            let now = wire::sidebar::now_ms();
            let effects = m.main.select_session(session_id, &mut m.config, now);
            (effects, None)
        });
    }
}

/// ウィンドウが前面で操作できる状態でないか（フォーカスが無い・最小化）。取れなければ「前面」とみなす。
fn window_inactive(win: &ui::AppWindow) -> bool {
    win.window()
        .with_winit_window(|w| !w.has_focus() || w.is_minimized().unwrap_or(false))
        .unwrap_or(false)
}

fn bring_to_front(win: &ui::AppWindow) {
    if let Err(err) = win.show() {
        tracing::warn!(error = %err, "ウィンドウを表示できませんでした");
    }
    win.window().set_minimized(false);
    win.window().with_winit_window(|w| {
        w.set_minimized(false);
        w.focus_window();
    });
}

/// 待ち行列の通知を OS 通知として出す。クリックされたらそのスレッドを開く。
fn show_notifications(
    shared: &Shared,
    language: Language,
    notes: Vec<remoru_client::notification::PendingNotification>,
) {
    for note in notes {
        let title = i18n::text(language, "chat.notificationTitle");
        let body =
            i18n::text(language, "chat.notificationBody").replace("{thread}", &note.thread_label);
        let shared = shared.clone();
        let session_id = note.session_id;
        remoru_client::os_notify::show(&title, &body, move || {
            let _ = slint::invoke_from_event_loop(move || shared.open_thread(&session_id));
        });
    }
}

fn run_effects(
    effects: &[Effect],
    config: &config::Config,
    config_path: Option<&Path>,
    cmd_tx: &tokio::sync::mpsc::UnboundedSender<ConnCommand>,
) {
    for effect in effects {
        match effect {
            Effect::Send { id, kind, data } => {
                if cmd_tx
                    .send(ConnCommand::Send {
                        id: id.clone(),
                        kind: kind.clone(),
                        data: data.clone(),
                    })
                    .is_err()
                {
                    tracing::warn!("接続タスクへの送信コマンドの送信に失敗しました");
                }
            }
            Effect::OpenUrl(url) => {
                remoru_client::links::open_in_browser(url);
            }
            Effect::CopyText(_) | Effect::FocusComposer => {
                // 結線は wire/* で入る（U1 の骨組みでは何もしない）
            }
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

/// デバッグビルド限定：環境変数 `REMORU_SNAPSHOT=<path>` のとき、数秒後に窓を PNG で保存する。
#[cfg(debug_assertions)]
fn install_snapshot_hook(window: &ui::AppWindow) {
    let Some(path) = std::env::var_os("REMORU_SNAPSHOT") else {
        return;
    };
    let weak = window.as_weak();
    let timer = Box::new(slint::Timer::default());
    timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_secs(6),
        move || {
            let Some(win) = weak.upgrade() else { return };
            match win.window().take_snapshot() {
                Ok(buf) => {
                    let bytes: Vec<u8> = buf
                        .as_slice()
                        .iter()
                        .flat_map(|p| [p.r, p.g, p.b, p.a])
                        .collect();
                    match image_png(&path, buf.width(), buf.height(), &bytes) {
                        Ok(()) => tracing::info!("スナップショットを保存しました"),
                        Err(err) => tracing::warn!(error = %err, "スナップショットの保存に失敗"),
                    }
                }
                Err(err) => tracing::warn!(error = %err, "スナップショットを撮れませんでした"),
            }
        },
    );
    Box::leak(timer);
}

#[cfg(debug_assertions)]
fn image_png(path: &std::ffi::OsStr, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    // PNG エンコーダを依存に足さないため、無圧縮（stored）の zlib で書く最小実装
    fn crc(data: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    fn adler(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &x in data {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend((body.len() as u32).to_be_bytes());
        let mut tagged = kind.to_vec();
        tagged.extend(body);
        out.extend(&tagged);
        out.extend(crc(&tagged).to_be_bytes());
    }
    let row = width as usize * 4;
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for line in rgba.chunks(row) {
        raw.push(0);
        raw.extend(line);
    }
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    while let Some(b) = blocks.next() {
        z.push(u8::from(blocks.peek().is_none()));
        z.extend((b.len() as u16).to_le_bytes());
        z.extend((!(b.len() as u16)).to_le_bytes());
        z.extend(b);
    }
    z.extend(adler(&raw).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend(width.to_be_bytes());
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    std::fs::write(path, out).map_err(|e| e.to_string())
}
