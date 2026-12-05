//! OS 通知の送出（UI に依存しない）。クリックされたら `on_click` を別スレッドから呼ぶ。
//!
//! - Windows：トースト（`tauri-winrt-notification`）。`on_activated` でクリックを受ける。
//!   インストーラ前でアプリ ID が未登録でも出せるよう、PowerShell のアプリ ID を借りる。
//!   このとき通知の発信元の表示は「Windows PowerShell」になる（docs に無い既知の制約）。
//! - Linux：D-Bus の通知サービス（`notify-rust`）。既定アクション `default` のクリックを待つ。
//!   通知サービスが無い環境では何もしない。
//! - 失敗は握りつぶさず `tracing::warn!` にだけ出す（本文・トークンは出さない）。

/// 通知を出す。クリックされたら `on_click` を呼ぶ（呼ばれるスレッドは UI スレッドではない）。
pub fn show(title: &str, body: &str, on_click: impl FnOnce() + Send + 'static) {
    show_impl(title, body, on_click);
}

#[cfg(windows)]
fn show_impl(title: &str, body: &str, on_click: impl FnOnce() + Send + 'static) {
    use std::sync::Mutex;
    use tauri_winrt_notification::Toast;
    let slot = Mutex::new(Some(on_click));
    let result = Toast::new(Toast::POWERSHELL_APP_ID)
        .title(title)
        .text1(body)
        .on_activated(move |_| {
            if let Ok(mut guard) = slot.lock()
                && let Some(f) = guard.take()
            {
                f();
            }
            Ok(())
        })
        .show();
    if let Err(err) = result {
        tracing::warn!(error = %err, "OS 通知を出せませんでした");
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn show_impl(title: &str, body: &str, on_click: impl FnOnce() + Send + 'static) {
    let (title, body) = (title.to_owned(), body.to_owned());
    // wait_for_action は閉じられるまで返らないので専用スレッドで待つ
    let spawned = std::thread::Builder::new()
        .name("remoru-notify".to_string())
        .spawn(move || {
            let handle = notify_rust::Notification::new()
                .appname("Remoru")
                .summary(&title)
                .body(&body)
                .action("default", "Open")
                .show();
            match handle {
                Ok(handle) => handle.wait_for_action(|action| {
                    if action == "default" {
                        on_click();
                    }
                }),
                Err(err) => tracing::warn!(error = %err, "OS 通知を出せませんでした"),
            }
        });
    if let Err(err) = spawned {
        tracing::warn!(error = %err, "OS 通知のスレッドを起動できませんでした");
    }
}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
fn show_impl(_title: &str, _body: &str, _on_click: impl FnOnce() + Send + 'static) {}
