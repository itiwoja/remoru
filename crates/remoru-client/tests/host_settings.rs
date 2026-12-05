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
}

#[test]
fn switching_host_starts_a_new_generation() {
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

fn welcome_for(app: &mut AppModel, reconnect: bool) {
    use remoru_client::conn::ConnEvent;
    app.on_event(&ConnEvent::Welcome {
        welcome: remoru_protocol::conn::ConnWelcome {
            host_version: "0.1.0".into(),
            current_seq: 0,
            capabilities: vec![],
            active_runs: vec![],
        },
        reconnect,
    });
}

#[test]
fn last_host_is_saved_only_after_the_new_host_welcomes() {
    use remoru_client::conn::ConnEvent;
    let mut cfg = Config::default();
    cfg.remember_host(host("one"));
    cfg.remember_host(host("two"));
    cfg.ui.last_host = Some("one".into());
    let mut app = AppModel::new(cfg, Language::En);
    app.switch_host("two").unwrap();
    assert_eq!(app.config.ui.last_host.as_deref(), Some("one"));
    app.on_event(&ConnEvent::Denied(remoru_protocol::ErrorCode::AuthFailed));
    assert_eq!(app.config.ui.last_host.as_deref(), Some("one"));
    app.switch_host("two").unwrap();
    welcome_for(&mut app, false);
    assert_eq!(app.config.ui.last_host.as_deref(), Some("two"));
}

#[test]
fn switching_host_marks_the_connect_form_for_resync_with_the_screen() {
    let mut cfg = Config::default();
    cfg.remember_host(host("one"));
    cfg.remember_host(host("two"));
    let mut app = AppModel::new(cfg, Language::En);
    assert!(!app.take_form_dirty());
    app.switch_host("one").unwrap();
    assert_eq!(
        (app.address.as_str(), app.token.as_str()),
        ("one:4649", "secret")
    );
    assert!(app.take_form_dirty());
    assert!(!app.take_form_dirty());
    app.open_host_modal();
    assert!(app.take_form_dirty());
}

#[test]
fn notification_click_on_another_host_switches_then_selects_after_the_list_loads() {
    use remoru_client::conn::{ConnCommand, ConnEvent};
    use remoru_protocol::repo::{RepoInfo, RepoStatus, WorktreeInfo};
    let mut cfg = Config::default();
    cfg.remember_host(host("a"));
    cfg.remember_host(host("b"));
    let mut app = AppModel::new(cfg, Language::En);
    app.switch_host("b").unwrap();
    welcome_for(&mut app, false);
    // ホスト A の通知を、B に切り替えたあとで押す
    let (_, command) = app.open_notification_thread(Some("a"), "s-a", 0);
    let Some(ConnCommand::Connect { address, .. }) = command else {
        panic!("A へ接続し直すはず");
    };
    assert_eq!(address, "a:4649");
    assert!(app.main.sidebar.selected.is_none());
    welcome_for(&mut app, false);
    app.main.sidebar.repos.push(RepoInfo {
        repo_id: "repo".into(),
        name: "p".into(),
        default_branch: "main".into(),
        harness: remoru_protocol::HarnessKind::Pi,
        status: RepoStatus::Ready,
    });
    app.main.sidebar.trees.insert(
        "repo".into(),
        vec![WorktreeInfo {
            session_id: Some("s-a".into()),
            branch: "x".into(),
            is_main: false,
        }],
    );
    app.on_event(&ConnEvent::Message(remoru_protocol::Envelope {
        v: remoru_protocol::PROTOCOL_VERSION,
        id: "h".into(),
        kind: "unknown".into(),
        r#ref: None,
        seq: None,
        data: serde_json::Value::Null,
        error: None,
    }));
    assert_eq!(
        app.main
            .sidebar
            .selected
            .as_ref()
            .map(|s| s.session_id.as_str()),
        Some("s-a")
    );
    // 今のホストの通知なら切り替えない
    let (_, command) = app.open_notification_thread(Some("a"), "s-a", 0);
    assert!(command.is_none());
}

#[test]
fn pending_notification_selection_does_not_carry_over_to_another_host() {
    use remoru_client::conn::ConnEvent;
    use remoru_protocol::repo::{RepoInfo, RepoStatus, WorktreeInfo};
    let mut cfg = Config::default();
    cfg.remember_host(host("a"));
    cfg.remember_host(host("b"));
    let mut app = AppModel::new(cfg, Language::En);
    app.switch_host("b").unwrap();
    welcome_for(&mut app, false);
    app.open_notification_thread(Some("a"), "same", 0);
    // A の一覧が届く前に B へ切り替える
    app.switch_host("b").unwrap();
    welcome_for(&mut app, false);
    app.main.sidebar.repos.push(RepoInfo {
        repo_id: "repo".into(),
        name: "p".into(),
        default_branch: "main".into(),
        harness: remoru_protocol::HarnessKind::Pi,
        status: RepoStatus::Ready,
    });
    app.main.sidebar.trees.insert(
        "repo".into(),
        vec![WorktreeInfo {
            session_id: Some("same".into()),
            branch: "x".into(),
            is_main: false,
        }],
    );
    app.on_event(&ConnEvent::Message(remoru_protocol::Envelope {
        v: remoru_protocol::PROTOCOL_VERSION,
        id: "h".into(),
        kind: "unknown".into(),
        r#ref: None,
        seq: None,
        data: serde_json::Value::Null,
        error: None,
    }));
    assert!(app.main.sidebar.selected.is_none());
}

#[test]
fn same_name_different_port_keeps_current_host_in_sync_with_saved_name() {
    use remoru_client::conn::ConnCommand;
    let mut cfg = Config::default();
    cfg.remember_host(HostEntry {
        name: "dev".into(),
        address: "dev:4649".into(),
        token: "t1".into(),
    });
    let mut app = AppModel::new(cfg, Language::En);
    // 追加モーダルから同じ名前（dev）の別ポートへ接続
    app.open_host_modal();
    app.on_connect_clicked("dev:4650", "t2").unwrap();
    welcome_for(&mut app, false);
    let saved = app.config.ui.last_host.clone().unwrap();
    assert_eq!(saved, "dev:4650");
    assert_eq!(app.current_host_name(), Some(saved.as_str()));
    assert_eq!(app.connected_host_name.as_deref(), Some(saved.as_str()));
    // 通知の接続元も保存された名前
    app.main.window_active = false;
    assert_eq!(app.take_notifications().len(), 0);
    // 元の dev:4649 へ切り替えられる（同じホスト扱いにならない）
    let Some(ConnCommand::Connect { address, .. }) = app.switch_host("dev") else {
        panic!("dev:4649 へ切り替わるはず");
    };
    assert_eq!(address, "dev:4649");
    welcome_for(&mut app, false);
    // dev:4650 の通知を押すと dev:4650 へ切り替わる
    let (_, command) = app.open_notification_thread(Some("dev:4650"), "s", 0);
    let Some(ConnCommand::Connect { address, .. }) = command else {
        panic!("dev:4650 へ切り替わるはず");
    };
    assert_eq!(address, "dev:4650");
}

#[test]
fn notification_click_during_or_after_a_failed_add_connect_reconnects_to_its_host() {
    use remoru_client::conn::{ConnCommand, ConnEvent};
    let mut cfg = Config::default();
    cfg.remember_host(host("a"));
    let mut app = AppModel::new(cfg, Language::En);
    app.switch_host("a").unwrap();
    welcome_for(&mut app, false);
    // 追加モーダルから B へ接続を始める（Welcome 前）
    app.open_host_modal();
    app.on_connect_clicked("b:4649", "tok").unwrap();
    let (_, command) = app.open_notification_thread(Some("a"), "s", 0);
    assert!(matches!(
        command,
        Some(ConnCommand::Connect { ref address, .. }) if address == "a:4649"
    ));
    // 別の接続を始め直し、B が認証に失敗したあと
    app.open_host_modal();
    app.on_connect_clicked("b:4649", "bad").unwrap();
    app.on_event(&ConnEvent::Denied(remoru_protocol::ErrorCode::AuthFailed));
    let (_, command) = app.open_notification_thread(Some("a"), "s", 0);
    assert!(matches!(
        command,
        Some(ConnCommand::Connect { ref address, .. }) if address == "a:4649"
    ));
    assert_eq!(app.config.ui.last_host.as_deref(), Some("a"));
}

/// #63：削除した接続先の名前が別の接続先に使い回されても、古い通知はそこへ当てはめない。
#[test]
fn notification_of_a_removed_host_is_not_applied_to_a_new_host_with_the_same_name() {
    use remoru_client::notification::PendingNotification;
    let mut cfg = Config::default();
    cfg.remember_host(host("dev"));
    cfg.remember_host(host("other"));
    let mut app = AppModel::new(cfg, Language::En);
    // dev:4649 の通知（接続元のアドレス付き）
    let note = PendingNotification {
        session_id: "s".into(),
        run_id: "r".into(),
        thread_label: "t".into(),
        host: Some("dev".into()),
        host_address: Some("dev:4649".into()),
    };
    // dev を消して、同じ名前で別のポートを登録する
    assert!(!app.remove_host("dev").is_empty());
    app.config.remember_host(HostEntry {
        name: "dev".into(),
        address: "dev:4650".into(),
        token: "t2".into(),
    });
    let (effects, command) = app.open_notification(&note, 0);
    assert!(command.is_none(), "別の接続先へつながない");
    assert!(effects.is_empty());
    // 同じアドレスの登録が残っていれば、従来どおり切り替える
    app.config.remember_host(HostEntry {
        name: "dev".into(),
        address: "dev:4649".into(),
        token: "t3".into(),
    });
    let renamed = app
        .config
        .hosts
        .iter()
        .find(|h| h.address == "dev:4649")
        .map(|h| h.name.clone())
        .unwrap();
    let note = PendingNotification {
        host: Some(renamed),
        ..note
    };
    let (_, command) = app.open_notification(&note, 0);
    assert!(matches!(
        command,
        Some(remoru_client::conn::ConnCommand::Connect { ref address, .. }) if address == "dev:4649"
    ));
}
