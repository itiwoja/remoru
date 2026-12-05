use remoru_client::notification::{NotificationCandidate, should_notify};
use remoru_protocol::chat::ChatStatus;

#[test]
fn only_live_inactive_unnotified_ai_completions_are_notified() {
    let candidate = NotificationCandidate {
        inactive: true,
        replayed: false,
        already_notified: false,
        live_ai_run: true,
        status: ChatStatus::Completed,
    };
    assert!(should_notify(candidate));
    assert!(should_notify(NotificationCandidate {
        status: ChatStatus::Failed,
        ..candidate
    }));
    assert!(!should_notify(NotificationCandidate {
        status: ChatStatus::Aborted,
        ..candidate
    }));
    assert!(!should_notify(NotificationCandidate {
        inactive: false,
        ..candidate
    }));
    assert!(!should_notify(NotificationCandidate {
        replayed: true,
        ..candidate
    }));
    assert!(!should_notify(NotificationCandidate {
        already_notified: true,
        ..candidate
    }));
    assert!(!should_notify(NotificationCandidate {
        live_ai_run: false,
        ..candidate
    }));
}
