//! RequestTracker（要求 ID の採番・応答の ref 対応・期限・切断時の一括失敗）のテスト。

use remoru_client::conn::IdGen;
use remoru_client::rpc::{LocalFailure, ReqKind, RequestTracker};
use remoru_protocol::{Envelope, ErrorBody, ErrorCode, HarnessKind, PROTOCOL_VERSION};

fn response(ref_id: Option<&str>, data: serde_json::Value, error: Option<ErrorBody>) -> Envelope {
    Envelope {
        v: PROTOCOL_VERSION,
        id: "h-000001".to_string(),
        kind: "repo.list".to_string(),
        r#ref: ref_id.map(str::to_string),
        seq: None,
        data,
        error,
    }
}

#[test]
fn ids_are_unique_across_ui_and_task() {
    let ids = IdGen::new();
    let mut tracker = RequestTracker::new(ids.clone());
    let task_ids = ids.clone();
    let handle = std::thread::spawn(move || (0..200).map(|_| task_ids.next()).collect::<Vec<_>>());
    let mut all: Vec<String> = (0..200)
        .map(|_| tracker.issue(ReqKind::RepoList, 0))
        .collect();
    all.extend(handle.join().unwrap());
    assert!(all.iter().all(|id| id.starts_with("c-")));
    let mut sorted = all.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 400, "ID が重複した");
}

#[test]
fn response_resolves_by_ref() {
    let mut tracker = RequestTracker::new(IdGen::new());
    let id = tracker.issue(ReqKind::RepoList, 0);
    let data = serde_json::json!({ "repos": [] });
    let resolved = tracker
        .resolve(&response(Some(&id), data.clone(), None))
        .expect("ref で引けるはず");
    assert_eq!(resolved.id, id);
    assert_eq!(resolved.kind, ReqKind::RepoList);
    assert_eq!(resolved.result, Ok(data));
    assert_eq!(resolved.local, None);
    // 二重には解決しない
    assert!(
        tracker
            .resolve(&response(Some(&id), serde_json::json!({}), None))
            .is_none()
    );
    assert_eq!(tracker.pending_len(), 0);
}

#[test]
fn unknown_ref_ignored() {
    let mut tracker = RequestTracker::new(IdGen::new());
    let _ = tracker.issue(ReqKind::RepoList, 0);
    assert!(
        tracker
            .resolve(&response(Some("c-999999"), serde_json::json!({}), None))
            .is_none()
    );
    assert!(
        tracker
            .resolve(&response(None, serde_json::json!({}), None))
            .is_none()
    );
    assert_eq!(tracker.pending_len(), 1);
}

#[test]
fn timeout_30s_and_signin_90s() {
    let mut tracker = RequestTracker::new(IdGen::new());
    let list_id = tracker.issue(ReqKind::RepoList, 0);
    let signin_id = tracker.issue(
        ReqKind::AiSigninBegin {
            harness: HarnessKind::Pi,
            provider: None,
        },
        0,
    );
    assert!(tracker.tick(29_999).is_empty());
    let expired = tracker.tick(30_000);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].id, list_id);
    assert_eq!(expired[0].local, Some(LocalFailure::Timeout));
    assert!(expired[0].result.is_err());
    assert!(tracker.tick(89_999).is_empty());
    let expired = tracker.tick(90_000);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].id, signin_id);
    assert_eq!(tracker.pending_len(), 0);
}

#[test]
fn fail_all_on_closed_and_target_changed() {
    for reason in [
        LocalFailure::Closed,
        LocalFailure::Stopped,
        LocalFailure::TargetChanged,
        LocalFailure::Denied,
    ] {
        let mut tracker = RequestTracker::new(IdGen::new());
        tracker.issue(ReqKind::RepoList, 0);
        tracker.issue(
            ReqKind::TreeList {
                repo_id: "r".into(),
            },
            5,
        );
        let failed = tracker.fail_all(reason);
        assert_eq!(failed.len(), 2);
        assert!(
            failed
                .iter()
                .all(|r| r.local == Some(reason) && r.result.is_err())
        );
        assert_eq!(tracker.pending_len(), 0);
    }
}

#[test]
fn error_body_maps_to_err() {
    let mut tracker = RequestTracker::new(IdGen::new());
    let id = tracker.issue(
        ReqKind::TreeCreate {
            repo_id: "r".into(),
        },
        0,
    );
    let body = ErrorBody {
        code: ErrorCode::SessionExists,
        message: "exists".to_string(),
        details: None,
    };
    let resolved = tracker
        .resolve(&response(
            Some(&id),
            serde_json::json!({}),
            Some(body.clone()),
        ))
        .unwrap();
    assert_eq!(resolved.result, Err(body));
    assert_eq!(resolved.local, None);
}
