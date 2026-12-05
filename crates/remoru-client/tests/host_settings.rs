use remoru_client::app::AppModel;
use remoru_client::config::{self, Config, FontSize, HostEntry, Language, SendKey, ThemePref};

fn host(name: &str) -> HostEntry {
    HostEntry {
        name: name.into(),
        address: format!("{name}:4649"),
        token: "secret".into(),
    }
}

#[test]
fn host_changes_and_preferences_survive_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut cfg = Config::default();
    cfg.remember_host(host("one"));
    cfg.remember_host(host("two"));
    assert!(cfg.remove_host("one"));
    cfg.ui.language = Some(Language::En);
    cfg.ui.theme = ThemePref::Dark;
    cfg.ui.font_size = FontSize::Large;
    cfg.ui.send_key = SendKey::CtrlEnter;
    config::save(&path, &cfg).unwrap();
    assert_eq!(config::load(&path).unwrap(), cfg);
}

#[test]
fn switch_host_clears_host_state_and_fails_pending_requests() {
    use remoru_client::rpc::ReqKind;
    let mut cfg = Config::default();
    cfg.remember_host(host("one"));
    cfg.remember_host(host("two"));
    let mut app = AppModel::new(cfg, Language::En);
    app.main.sidebar.selected = Some(remoru_client::sidebar::Selection {
        repo_id: "old-repo".into(),
        session_id: "old-session".into(),
    });
    app.main.tracker.issue(ReqKind::RepoList, 0);
    assert!(app.switch_host("one").is_some());
    assert_eq!(app.main.tracker.pending_len(), 0);
    assert!(app.main.sidebar.selected.is_none());
    assert_eq!(app.config.ui.last_host.as_deref(), Some("one"));
}

#[test]
fn switching_host_updates_last_host_and_starts_a_new_generation() {
    use remoru_client::conn::ConnCommand;
    let mut cfg = Config::default();
    cfg.remember_host(host("one"));
    cfg.remember_host(host("two"));
    let mut app = AppModel::new(cfg, Language::En);
    let Some(ConnCommand::Connect {
        address,
        generation,
        ..
    }) = app.switch_host("one")
    else {
        panic!("Connect を返すはず");
    };
    assert_eq!(address, "one:4649");
    let Some(ConnCommand::Connect {
        generation: next, ..
    }) = app.switch_host("two")
    else {
        panic!("Connect を返すはず");
    };
    assert!(next > generation);
    assert_eq!(app.config.ui.last_host.as_deref(), Some("two"));
    assert!(app.switch_host("missing").is_none());
}

#[test]
fn connecting_from_the_add_host_modal_resets_state_and_closes_it() {
    let mut app = AppModel::new(Config::default(), Language::En);
    app.host_modal = true;
    app.main.sidebar.selected = Some(remoru_client::sidebar::Selection {
        repo_id: "r".into(),
        session_id: "s".into(),
    });
    assert!(app.on_connect_clicked("", "").is_err());
    assert!(app.host_modal, "入力が不正なら閉じない");
    assert!(app.on_connect_clicked("three:4649", "tok").is_ok());
    assert!(!app.host_modal);
    assert!(app.main.sidebar.selected.is_none());
}

#[test]
fn removing_a_host_saves_but_never_removes_the_current_one() {
    use remoru_client::app::Effect;
    let mut cfg = Config::default();
    cfg.remember_host(host("one"));
    cfg.remember_host(host("two"));
    let mut app = AppModel::new(cfg, Language::En);
    assert_eq!(app.config.ui.last_host.as_deref(), Some("two"));
    assert!(app.remove_host("two").is_empty());
    assert_eq!(app.config.hosts.len(), 2);
    assert_eq!(app.remove_host("one"), vec![Effect::SaveConfig]);
    assert_eq!(app.config.hosts.len(), 1);
    assert!(app.remove_host("one").is_empty());
}

#[test]
fn preference_setters_apply_immediately_and_save_only_on_change() {
    use remoru_client::app::Effect;
    let mut app = AppModel::new(Config::default(), Language::En);
    assert_eq!(app.set_theme(ThemePref::Dark), vec![Effect::SaveConfig]);
    assert!(app.set_theme(ThemePref::Dark).is_empty());
    assert_eq!(app.set_font_size(FontSize::Large), vec![Effect::SaveConfig]);
    assert_eq!(
        app.set_send_key(SendKey::ShiftEnter),
        vec![Effect::SaveConfig]
    );
    assert!(app.set_send_key(SendKey::ShiftEnter).is_empty());
    assert_eq!(app.config.ui.theme, ThemePref::Dark);
    assert_eq!(app.config.ui.font_size, FontSize::Large);
    assert_eq!(app.config.ui.send_key, SendKey::ShiftEnter);
}

#[test]
fn system_theme_follows_the_os_and_explicit_theme_does_not() {
    let mut app = AppModel::new(Config::default(), Language::En);
    assert_eq!(app.config.ui.theme, ThemePref::System);
    assert!(app.is_dark(Some(true)));
    assert!(!app.is_dark(Some(false)));
    app.set_theme(ThemePref::Light);
    assert!(!app.is_dark(Some(true)));
    app.set_theme(ThemePref::Dark);
    assert!(app.is_dark(Some(false)));
}
