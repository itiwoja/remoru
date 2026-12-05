//! UI に依存しない AI 完了通知の判定。
use remoru_protocol::chat::ChatStatus;

#[derive(Debug, Clone, Copy)]
pub struct NotificationCandidate {
    pub inactive: bool,
    pub replayed: bool,
    pub already_notified: bool,
    pub live_ai_run: bool,
    pub status: ChatStatus,
}

pub fn should_notify(candidate: NotificationCandidate) -> bool {
    candidate.inactive
        && !candidate.replayed
        && !candidate.already_notified
        && candidate.live_ai_run
        && matches!(candidate.status, ChatStatus::Completed | ChatStatus::Failed)
}

/// OS 通知に出す 1 件。文言は言語を知る側（main.rs）が `chat.notificationBody` で作る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingNotification {
    pub session_id: String,
    pub run_id: String,
    pub thread_label: String,
    /// 通知を出した時点でつないでいたホスト（`hosts.name`。`AppModel::take_notifications` が付ける）
    pub host: Option<String>,
    /// そのホストのアドレス。名前が使い回されたときに取り違えないよう、押したときに照合する（#63）
    pub host_address: Option<String>,
}

/// `runId` ごとに 1 件だけ通知するための記録と、まだ送っていない通知の待ち行列。
#[derive(Debug, Clone, Default)]
pub struct Notifier {
    notified: std::collections::HashSet<String>,
    outbox: Vec<PendingNotification>,
}

impl Notifier {
    /// `chat.done` を受けた。出す条件を満たせば待ち行列に積む（`runId` は 1 回だけ）。
    pub fn on_chat_done(
        &mut self,
        candidate: NotificationCandidate,
        session_id: &str,
        run_id: &str,
        thread_label: String,
    ) {
        let candidate = NotificationCandidate {
            already_notified: self.notified.contains(run_id),
            ..candidate
        };
        if !should_notify(candidate) {
            return;
        }
        self.notified.insert(run_id.to_owned());
        self.outbox.push(PendingNotification {
            session_id: session_id.to_owned(),
            run_id: run_id.to_owned(),
            thread_label,
            host: None,
            host_address: None,
        });
    }

    pub fn take(&mut self) -> Vec<PendingNotification> {
        std::mem::take(&mut self.outbox)
    }
}
