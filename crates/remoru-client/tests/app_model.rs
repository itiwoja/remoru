//! AppModel（UI 非依存のアプリ状態・振る舞い）のテスト。
//!
//! 初回起動・自動接続・トークン誤り・SUPERSEDED と再接続・切断→再接続→読み直し・
//! アドレス不正・言語切替・Welcome で config 保存・トークンのログ非出力を検証する。

use remoru_client::app::{AppModel, BannerKind, Effect, error_key_for_code, host_name};
use remoru_client::config::{Config, HostEntry, Language};
use remoru_client::conn::{ConnCommand, ConnEnvelope, ConnEvent};
use remoru_client::state::ConnPhase;
use remoru_protocol::ErrorCode;
use remoru_protocol::conn::ConnWelcome;

fn sample_welcome(host_version: &str, current_seq: u64) -> ConnWelcome {
    ConnWelcome {
        host_version: host_version.to_string(),
        current_seq,
        capabilities: vec![],
        active_runs: vec![],
    }
}

#[test]
fn first_launch_shows_connect_screen_without_startup_command() {
    let config = Config::default();
    let mut model = AppModel::new(config, Language::Ja);
    assert_eq!(model.startup_command(), None);
    assert!(model.shows_connect_screen());
    assert!(!model.is_connecting());
    assert_eq!(model.status_key(), None);
    assert!(!model.status_is_error());
    assert_eq!(model.banner(), BannerKind::None);
    assert_eq!(model.banner().text_key(), None);
    assert_eq!(model.address, "");
    assert_eq!(model.token, "");
    assert_eq!(model.language, Language::Ja);
}

#[test]
fn startup_with_last_host_emits_connect_command_and_prefills_fields() {
    let mut config = Config::default();
    config.remember_host(HostEntry {
        name: "dev-server-01".to_string(),
        address: "dev-server-01:4649".to_string(),
        token: "saved-token-123".to_string(),
    });

    let mut model = AppModel::new(config, Language::En);
    let cmd = model.startup_command();
    assert_eq!(
        cmd,
        Some(ConnCommand::Connect {
            address: "dev-server-01:4649".to_string(),
            token: "saved-token-123".to_string(),
            generation: 1,
        })
    );
    assert_eq!(model.address, "dev-server-01:4649");
    assert_eq!(model.token, "saved-token-123");

    let effects = model.on_event(&ConnEvent::Connecting { reconnect: false });
    assert!(effects.is_empty());
    assert!(model.shows_connect_screen());
    assert!(model.is_connecting());
    assert_eq!(model.status_key(), Some("conn.connecting"));
    assert!(!model.status_is_error());
    assert_eq!(model.banner(), BannerKind::None);

    let effects = model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.2.0", 10),
        reconnect: false,
    });
    assert!(effects.contains(&Effect::SaveConfig));
    assert!(!model.shows_connect_screen());
    assert!(!model.is_connecting());
    assert_eq!(model.status_key(), None);
    assert_eq!(model.banner(), BannerKind::None);
    assert_eq!(model.connected_host_name.as_deref(), Some("dev-server-01"));
    assert_eq!(model.host_version.as_deref(), Some("0.2.0"));
}

#[test]
fn invalid_address_or_empty_input_rejects_without_command_and_sets_error() {
    let mut model = AppModel::new(Config::default(), Language::Ja);

    // アドレス空
    let err = model.on_connect_clicked("   ", "tok").unwrap_err();
    assert_eq!(err, "error.invalidParam");
    assert_eq!(model.status_key(), Some("error.invalidParam"));
    assert!(model.status_is_error());
    assert!(!model.is_connecting());

    // スキーム付きなど ws_url が Err になる不正アドレス
    let err = model
        .on_connect_clicked("ws://127.0.0.1:4650", "tok")
        .unwrap_err();
    assert_eq!(err, "error.invalidParam");
    assert_eq!(model.status_key(), Some("error.invalidParam"));
    assert!(model.status_is_error());

    // ポート不正
    let err = model.on_connect_clicked("127.0.0.1:0", "tok").unwrap_err();
    assert_eq!(err, "error.invalidParam");
    assert_eq!(model.status_key(), Some("error.invalidParam"));

    // トークン空
    let err = model
        .on_connect_clicked("127.0.0.1:4650", "  ")
        .unwrap_err();
    assert_eq!(err, "error.invalidParam");
    assert_eq!(model.status_key(), Some("error.invalidParam"));
    assert!(model.status_is_error());
}

#[test]
fn manual_connect_and_welcome_remembers_host_and_saves_config() {
    let mut model = AppModel::new(Config::default(), Language::Ja);

    let cmd = model
        .on_connect_clicked("  127.0.0.1:4650 ", " my-token ")
        .expect("有効なアドレスとトークンなら Connect コマンドを返す");
    assert_eq!(
        cmd,
        ConnCommand::Connect {
            address: "127.0.0.1:4650".to_string(),
            token: "my-token".to_string(),
            generation: 1,
        }
    );
    assert!(model.is_connecting());
    assert_eq!(model.status_key(), Some("conn.connecting"));
    assert!(!model.status_is_error());

    assert!(
        model
            .on_event(&ConnEvent::Connecting { reconnect: false })
            .is_empty()
    );

    let effects = model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 5),
        reconnect: false,
    });
    assert!(effects.contains(&Effect::SaveConfig));
    assert!(!model.shows_connect_screen());
    assert_eq!(model.connected_host_name.as_deref(), Some("127.0.0.1"));
    assert_eq!(model.host_version.as_deref(), Some("0.1.0"));

    // config に host 部分の名前で保存されている
    assert_eq!(model.config.ui.last_host.as_deref(), Some("127.0.0.1"));
    let saved = model
        .config
        .last_host()
        .expect("last_host が保存されている");
    assert_eq!(saved.name, "127.0.0.1");
    assert_eq!(saved.address, "127.0.0.1:4650");
    assert_eq!(saved.token, "my-token");
}

#[test]
fn auth_failed_shows_invalid_token_and_keeps_token_and_saved_config() {
    let mut config = Config::default();
    config.remember_host(HostEntry {
        name: "dev-01".to_string(),
        address: "dev-01:4649".to_string(),
        token: "old-secret-token".to_string(),
    });
    let mut model = AppModel::new(config, Language::Ja);

    model.on_event(&ConnEvent::Connecting { reconnect: false });
    let effects = model.on_event(&ConnEvent::Denied(ErrorCode::AuthFailed));

    assert!(effects.is_empty());
    assert!(model.shows_connect_screen());
    assert!(!model.is_connecting());
    assert_eq!(model.conn.phase, ConnPhase::Unregistered);
    assert_eq!(model.status_key(), Some("conn.invalidToken"));
    assert!(model.status_is_error());
    assert_eq!(model.banner(), BannerKind::None);
    // トークンは入力欄からも保存済み config からも消さない（03_architecture.md）
    assert_eq!(model.token, "old-secret-token");
    assert_eq!(model.config.last_host().unwrap().token, "old-secret-token");
}

#[test]
fn denied_error_codes_map_to_expected_i18n_keys() {
    assert_eq!(
        error_key_for_code(ErrorCode::AuthFailed),
        "conn.invalidToken"
    );
    assert_eq!(
        error_key_for_code(ErrorCode::ProtocolVersionMismatch),
        "error.protocolMismatch"
    );
    assert_eq!(
        error_key_for_code(ErrorCode::InvalidParam),
        "error.invalidParam"
    );
    assert_eq!(error_key_for_code(ErrorCode::Internal), "error.unknown");
    assert_eq!(error_key_for_code(ErrorCode::NotFound), "error.unknown");

    let mut model = AppModel::new(Config::default(), Language::Ja);
    model
        .on_connect_clicked("dev:4649", "tok")
        .expect("connect");
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    model.on_event(&ConnEvent::Denied(ErrorCode::ProtocolVersionMismatch));
    assert!(model.shows_connect_screen());
    assert_eq!(model.status_key(), Some("error.protocolMismatch"));
    assert!(model.status_is_error());
}

#[test]
fn disconnect_reconnect_and_reloading_banner_lifecycle() {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model.on_connect_clicked("127.0.0.1:4650", "tok").unwrap();
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 10),
        reconnect: false,
    });
    assert_eq!(model.banner(), BannerKind::None);

    // 切断 → 切断バナー（本体画面のまま）
    let effects = model.on_event(&ConnEvent::Closed);
    assert!(effects.is_empty());
    assert!(!model.shows_connect_screen());
    assert_eq!(model.banner(), BannerKind::Disconnected);
    assert_eq!(model.banner().text_key(), Some("conn.disconnected"));

    // 自動再接続試行中も切断バナーのまま
    model.on_event(&ConnEvent::Connecting { reconnect: true });
    assert_eq!(model.banner(), BannerKind::Disconnected);

    // 再接続成功 → 履歴読み直し中バナー
    let effects = model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 20),
        reconnect: true,
    });
    assert!(!effects.contains(&Effect::SaveConfig));
    assert!(!model.shows_connect_screen());
    assert_eq!(model.banner(), BannerKind::Reloading);
    assert_eq!(model.banner().text_key(), Some("conn.reloading"));

    // 再同期完了 → バナー消去
    model.on_event(&ConnEvent::ResyncDone { last_seq: 20 });
    assert_eq!(model.banner(), BannerKind::None);
    assert_eq!(model.banner().text_key(), None);

    // もう一度切断→再接続→SeqTooOld でも読み直しバナーが消える
    model.on_event(&ConnEvent::Closed);
    assert_eq!(model.banner(), BannerKind::Disconnected);
    model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 30),
        reconnect: true,
    });
    assert_eq!(model.banner(), BannerKind::Reloading);
    model.on_event(&ConnEvent::SeqTooOld { last_seq: 30 });
    assert_eq!(model.banner(), BannerKind::None);
}

#[test]
fn stopped_returns_to_connect_screen() {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model.on_connect_clicked("127.0.0.1:4650", "tok").unwrap();
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 10),
        reconnect: false,
    });
    assert!(!model.shows_connect_screen());

    model.on_event(&ConnEvent::Stopped);
    assert!(model.shows_connect_screen());
    assert_eq!(model.banner(), BannerKind::None);
}

#[test]
fn target_changed_then_connecting_shows_no_disconnect_banner() {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model.on_connect_clicked("127.0.0.1:4650", "tok").unwrap();
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 10),
        reconnect: false,
    });

    // 別ホストへ切り替え：TargetChanged の後の初回接続は切断バナーにならない
    model.on_connect_clicked("127.0.0.2:4650", "tok2").unwrap();
    model.on_event(&ConnEvent::TargetChanged);
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    assert_eq!(model.banner(), BannerKind::None);
    assert!(model.shows_connect_screen());
}

#[test]
fn superseded_banner_and_reconnect_here() {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model.on_connect_clicked("127.0.0.1:4650", "tok").unwrap();
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 10),
        reconnect: false,
    });

    // 別端末接続 → 置き換え済みバナー
    let effects = model.on_event(&ConnEvent::Denied(ErrorCode::Superseded));
    assert!(effects.is_empty());
    assert!(!model.shows_connect_screen());
    assert_eq!(model.conn.phase, ConnPhase::Superseded);
    assert_eq!(model.banner(), BannerKind::Superseded);
    assert_eq!(model.banner().text_key(), Some("conn.superseded"));

    // 「この端末で再接続」→ ReconnectHere コマンド
    assert_eq!(model.on_reconnect_here(), Some(ConnCommand::ReconnectHere));

    // 再接続開始 → 切断バナーへ
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    assert_eq!(model.banner(), BannerKind::Disconnected);

    // 復帰 → 読み直し中 → 完了
    model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 15),
        reconnect: true,
    });
    assert_eq!(model.banner(), BannerKind::Reloading);
    model.on_event(&ConnEvent::ResyncDone { last_seq: 15 });
    assert_eq!(model.banner(), BannerKind::None);

    // Superseded 以外のときは on_reconnect_here は None
    assert_eq!(model.on_reconnect_here(), None);
}

#[test]
fn language_switch_updates_config_and_requests_save() {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    assert_eq!(model.config.ui.language, None);

    // Ja -> En で config.ui.language が更新され SaveConfig が出る
    let effects = model.set_language(Language::En);
    assert!(effects.contains(&Effect::SaveConfig));
    assert_eq!(model.language, Language::En);
    assert_eq!(model.config.ui.language, Some(Language::En));

    // 同じ言語を再度選んでも余計な SaveConfig は出ない
    let effects = model.set_language(Language::En);
    assert!(effects.is_empty());

    // En -> Ja で再度 SaveConfig が出る
    let effects = model.set_language(Language::Ja);
    assert!(effects.contains(&Effect::SaveConfig));
    assert_eq!(model.language, Language::Ja);
    assert_eq!(model.config.ui.language, Some(Language::Ja));
}

#[test]
fn host_name_extracts_host_part_for_ipv4_hostname_and_ipv6() {
    assert_eq!(host_name("127.0.0.1:4650"), "127.0.0.1");
    assert_eq!(host_name("127.0.0.1"), "127.0.0.1");
    assert_eq!(host_name("dev-server-01:4649"), "dev-server-01");
    assert_eq!(
        host_name("  dev-server-01.tail1234.ts.net  "),
        "dev-server-01.tail1234.ts.net"
    );
    assert_eq!(host_name("[::1]:4649"), "::1");
    assert_eq!(host_name("[2001:db8::1]"), "2001:db8::1");
}

#[test]
fn config_load_error_can_be_displayed_in_status_line_and_cleared_on_connect() {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model.set_status_error("error.unknown");
    assert_eq!(model.status_key(), Some("error.unknown"));
    assert!(model.status_is_error());

    // 接続操作でエラーはクリアされ connecting になる
    model.on_connect_clicked("127.0.0.1:4650", "tok").unwrap();
    assert_eq!(model.status_key(), Some("conn.connecting"));
    assert!(!model.status_is_error());
}

fn env(generation: u64, event: ConnEvent) -> ConnEnvelope {
    ConnEnvelope { generation, event }
}

/// 指摘 2: 成功 → AUTH_FAILED → 同じアドレスへ新トークンで接続 → Welcome(reconnect:true) で新トークンが保存される
#[test]
fn token_reentered_after_auth_failed_is_saved_even_when_welcome_is_reconnect() {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model
        .on_connect_clicked("127.0.0.1:4650", "old-token")
        .unwrap();
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    let effects = model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 10),
        reconnect: false,
    });
    assert!(effects.contains(&Effect::SaveConfig));
    assert_eq!(model.config.last_host().unwrap().token, "old-token");

    // 自動再接続の Welcome（pending なし）では保存しない
    model.on_event(&ConnEvent::Closed);
    model.on_event(&ConnEvent::Connecting { reconnect: true });
    let effects = model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 12),
        reconnect: true,
    });
    assert!(
        !effects.contains(&Effect::SaveConfig),
        "自動再接続で保存してはいけない"
    );

    // トークン再発行 → 再接続が AUTH_FAILED
    model.on_event(&ConnEvent::Closed);
    model.on_event(&ConnEvent::Connecting { reconnect: true });
    model.on_event(&ConnEvent::Denied(ErrorCode::AuthFailed));
    assert_eq!(model.config.last_host().unwrap().token, "old-token");

    // 同じアドレスへ新トークンで接続（タスクの履歴が残るので Welcome は reconnect:true）
    model
        .on_connect_clicked("127.0.0.1:4650", "new-token")
        .unwrap();
    model.on_event(&ConnEvent::Connecting { reconnect: false });
    let effects = model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 20),
        reconnect: true,
    });
    assert!(effects.contains(&Effect::SaveConfig));
    assert_eq!(model.config.last_host().unwrap().token, "new-token");

    // 保存したら pending は消える（次の自動再接続では保存しない）
    model.on_event(&ConnEvent::Closed);
    let effects = model.on_event(&ConnEvent::Welcome {
        welcome: sample_welcome("0.1.0", 21),
        reconnect: true,
    });
    assert!(!effects.contains(&Effect::SaveConfig));
}

/// 指摘 3: A の Welcome がキューに残っている間に B を接続 → A の Welcome は保存も Connected もしない
#[test]
fn stale_generation_welcome_is_discarded_after_new_connect() {
    let mut config = Config::default();
    config.remember_host(HostEntry {
        name: "a".to_string(),
        address: "host-a:4649".to_string(),
        token: "tok-a".to_string(),
    });
    let mut model = AppModel::new(config, Language::Ja);

    // 起動時の自動接続 A（世代 1）
    let cmd_a = model.startup_command().unwrap();
    assert!(matches!(cmd_a, ConnCommand::Connect { generation: 1, .. }));

    // A の Welcome が配送待ちのうちに利用者が B を接続（世代 2）
    let cmd_b = model.on_connect_clicked("host-b:4649", "tok-b").unwrap();
    assert!(matches!(cmd_b, ConnCommand::Connect { generation: 2, .. }));

    let effects = model.on_envelope(&env(
        1,
        ConnEvent::Welcome {
            welcome: sample_welcome("0.1.0", 5),
            reconnect: false,
        },
    ));
    assert!(effects.is_empty(), "古い世代の Welcome で保存された");
    assert_ne!(model.conn.phase, ConnPhase::Connected);
    assert_eq!(model.host_version, None);
    assert_eq!(model.config.last_host().unwrap().token, "tok-a");

    // B の世代のイベントは適用される
    model.on_envelope(&env(2, ConnEvent::Connecting { reconnect: false }));
    let effects = model.on_envelope(&env(
        2,
        ConnEvent::Welcome {
            welcome: sample_welcome("0.2.0", 7),
            reconnect: false,
        },
    ));
    assert!(effects.contains(&Effect::SaveConfig));
    assert_eq!(model.conn.phase, ConnPhase::Connected);
    let saved = model.config.last_host().unwrap();
    assert_eq!(saved.address, "host-b:4649");
    assert_eq!(saved.token, "tok-b");
}

#[test]
fn app_model_debug_redacts_token() {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model
        .on_connect_clicked("127.0.0.1:4650", "top-secret-pairing-token")
        .unwrap();
    let rendered = format!("{model:?}");
    assert!(!rendered.contains("top-secret-pairing-token"));
    assert!(rendered.contains("***"));
}

// ---- #21 U1：再読み込み・MainModel の振り分け ----

fn sends(effects: &[Effect]) -> Vec<(String, serde_json::Value)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Send { id, kind, data } => {
                assert!(id.starts_with("c-"), "id={id}");
                Some((kind.clone(), data.clone()))
            }
            _ => None,
        })
        .collect()
}

fn connected_model() -> AppModel {
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model.on_connect_clicked("127.0.0.1:4649", "tok").unwrap();
    model
}

fn select_worktree(model: &mut AppModel) {
    model.main.sidebar.selected = Some(remoru_client::sidebar::Selection {
        repo_id: "r-1".to_string(),
        session_id: "s-1".to_string(),
    });
}

#[test]
fn welcome_requests_repo_list() {
    let mut model = connected_model();
    let effects = model.on_envelope(&env(
        1,
        ConnEvent::Welcome {
            welcome: sample_welcome("0.1.0", 3),
            reconnect: false,
        },
    ));
    let s = sends(&effects);
    assert!(s.iter().any(|(k, _)| k == "repo.list"), "{effects:?}");

    // 応答は ref で引かれて一覧に入る
    let id = effects
        .iter()
        .find_map(|e| match e {
            Effect::Send { id, kind, .. } if kind == "repo.list" => Some(id.clone()),
            _ => None,
        })
        .unwrap();
    let reply = remoru_protocol::Envelope {
        v: 1,
        id: "h-1".to_string(),
        kind: "repo.list".to_string(),
        r#ref: Some(id),
        seq: None,
        data: serde_json::json!({ "repos": [
            { "repoId": "r-1", "name": "remoru", "defaultBranch": "main", "harness": "pi", "status": "ready" }
        ]}),
        error: None,
    };
    model.on_envelope(&env(1, ConnEvent::Message(reply)));
    assert_eq!(model.main.sidebar.repos.len(), 1);
    assert_eq!(model.main.tracker.pending_len(), 0);
}

#[test]
fn resync_done_triggers_reload_effects() {
    let mut model = connected_model();
    select_worktree(&mut model);
    let effects = model.on_envelope(&env(1, ConnEvent::ResyncDone { last_seq: 9 }));
    let s = sends(&effects);
    let kinds: Vec<&str> = s.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        kinds,
        ["repo.list", "tree.list", "hist.load"],
        "{effects:?}"
    );
    assert_eq!(s[1].1, serde_json::json!({ "repoId": "r-1" }));
    assert_eq!(s[2].1, serde_json::json!({ "sessionId": "s-1" }));
}

#[test]
fn seq_too_old_reloads_repos_trees_hist() {
    let mut model = connected_model();
    select_worktree(&mut model);
    let effects = model.on_envelope(&env(1, ConnEvent::SeqTooOld { last_seq: 9 }));
    let s = sends(&effects);
    let kinds: Vec<&str> = s.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        kinds,
        ["repo.list", "tree.list", "hist.load"],
        "{effects:?}"
    );
}

#[test]
fn closed_fails_pending_requests() {
    let mut model = connected_model();
    model.on_envelope(&env(
        1,
        ConnEvent::Welcome {
            welcome: sample_welcome("0.1.0", 3),
            reconnect: false,
        },
    ));
    assert_eq!(model.main.tracker.pending_len(), 1);
    model.on_envelope(&env(1, ConnEvent::Closed));
    assert_eq!(model.main.tracker.pending_len(), 0);
}

#[test]
fn tick_expires_requests() {
    let mut model = connected_model();
    model.set_now(0);
    model.on_envelope(&env(
        1,
        ConnEvent::Welcome {
            welcome: sample_welcome("0.1.0", 3),
            reconnect: false,
        },
    ));
    assert!(model.tick(29_000).is_empty());
    assert_eq!(model.main.tracker.pending_len(), 1);
    model.tick(30_000);
    assert_eq!(model.main.tracker.pending_len(), 0);
}

#[test]
fn welcome_then_resync_deduplicates_reload() {
    for event in [
        ConnEvent::ResyncDone { last_seq: 1 },
        ConnEvent::SeqTooOld { last_seq: 1 },
    ] {
        let mut model = AppModel::new(Config::default(), Language::Ja);
        model.main.sidebar.selected = Some(remoru_client::sidebar::Selection {
            repo_id: "r".into(),
            session_id: "s".into(),
        });
        let mut effects = model.on_event(&ConnEvent::Welcome {
            welcome: sample_welcome("1", 1),
            reconnect: true,
        });
        let kinds: Vec<_> = effects
            .iter()
            .filter_map(|e| {
                if let Effect::Send { kind, .. } = e {
                    Some(kind.as_str())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(kinds, vec!["repo.list", "tree.list", "hist.load"]);
        effects.extend(model.on_event(&event));
        for kind in ["repo.list", "tree.list", "hist.load"] {
            assert_eq!(
                effects
                    .iter()
                    .filter(|e| matches!(e, Effect::Send { kind: k, .. } if k == kind))
                    .count(),
                1
            );
        }
    }
}

#[test]
fn abort_failures_reach_composer() {
    use remoru_client::composer::AbortKind;
    use remoru_client::rpc::ReqKind;
    for mode in 0..3 {
        for kind in [AbortKind::Chat, AbortKind::Shell] {
            let mut model = AppModel::new(Config::default(), Language::Ja);
            let req = match kind {
                AbortKind::Chat => ReqKind::ChatAbort {
                    session_id: "s".into(),
                },
                AbortKind::Shell => ReqKind::ShellAbort {
                    session_id: "s".into(),
                },
            };
            let id = model.main.tracker.issue(req, 0);
            match mode {
                0 => {
                    model.on_event(&ConnEvent::Message(remoru_protocol::Envelope {
                        v: remoru_protocol::PROTOCOL_VERSION,
                        id: "h".into(),
                        kind: "error".into(),
                        r#ref: Some(id),
                        seq: None,
                        data: serde_json::json!({}),
                        error: Some(remoru_protocol::ErrorBody {
                            code: remoru_protocol::ErrorCode::Internal,
                            message: "failed".into(),
                            details: None,
                        }),
                    }));
                }
                1 => {
                    model.tick(30_000);
                }
                _ => {
                    model.on_event(&ConnEvent::Closed);
                }
            }
            assert!(
                model
                    .main
                    .composer
                    .abort_results
                    .get(&("s".to_string(), kind))
                    .unwrap()
                    .is_err()
            );
        }
    }
}

#[test]
fn same_target_connect_immediately_fails_pending() {
    use remoru_client::composer::AbortKind;
    use remoru_client::rpc::ReqKind;
    let mut model = AppModel::new(Config::default(), Language::Ja);
    model.on_connect_clicked("localhost:4649", "token").unwrap();
    model.main.tracker.issue(
        ReqKind::ChatAbort {
            session_id: "s".into(),
        },
        0,
    );
    model.on_connect_clicked("localhost:4649", "token").unwrap();
    assert_eq!(model.main.tracker.pending_len(), 0);
    assert!(
        model
            .main
            .composer
            .abort_results
            .get(&("s".to_string(), AbortKind::Chat))
            .unwrap()
            .is_err()
    );
}

#[test]
fn send_debug_redacts_signin_token_data() {
    let data = serde_json::json!({"token": "secret-token-123"});
    let cmd = ConnCommand::Send {
        id: "c-1".into(),
        kind: "ai.signin.token".into(),
        data: data.clone(),
    };
    let effect = Effect::Send {
        id: "c-1".into(),
        kind: "ai.signin.token".into(),
        data,
    };
    for rendered in [format!("{cmd:?}"), format!("{effect:?}")] {
        assert!(!rendered.contains("secret-token-123"), "{rendered}");
        assert!(rendered.contains("ai.signin.token"));
        assert!(rendered.contains("c-1"));
    }
}
