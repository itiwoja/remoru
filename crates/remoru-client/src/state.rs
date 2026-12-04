//! 接続状態（docs/design/02_ui.md「接続状態」）。副作用のない遷移だけを置く。

use remoru_protocol::ErrorCode;

/// 接続の段階。再接続の待ち時間も `Disconnected` のまま扱う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnPhase {
    /// 接続先が無い・トークンが違った（SCR-002 を出す）
    #[default]
    Unregistered,
    /// 接続を試している（まだ一度もつながっていない）
    Connecting,
    /// `conn.welcome` を受けた
    Connected,
    /// 一度つながった後に切れた。自動で再接続している（SCR-015）
    Disconnected,
    /// `SUPERSEDED`。自動では再接続しない
    Superseded,
}

/// 画面が読む接続状態。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConnState {
    pub phase: ConnPhase,
    /// 一度でも `conn.welcome` を受けたか（再接続で `conn.resync` を送るかの判断）
    pub has_connected_once: bool,
    /// 受け取った最大の `seq`
    pub last_seq: u64,
    /// 最後に受けた拒否・エラー（SCR-002 の状態行に出す）
    pub last_error: Option<ErrorCode>,
    /// 再接続で履歴を読み直している間 true
    pub reloading: bool,
}

impl ConnState {
    /// 接続タスクのイベントで状態を進める（副作用なし）。
    /// 遷移は docs/design/02_ui.md「接続状態」の図のとおり。
    pub fn apply(&mut self, event: &crate::conn::ConnEvent) {
        use crate::conn::ConnEvent;

        match event {
            ConnEvent::Connecting { reconnect } => {
                if !reconnect {
                    self.last_error = None;
                    self.phase = if self.has_connected_once {
                        ConnPhase::Disconnected
                    } else {
                        ConnPhase::Connecting
                    };
                }
            }
            ConnEvent::Welcome { welcome, reconnect } => {
                self.phase = ConnPhase::Connected;
                self.has_connected_once = true;
                self.last_error = None;
                self.reloading = *reconnect;
                if !reconnect {
                    self.last_seq = self.last_seq.max(welcome.current_seq);
                }
            }
            ConnEvent::Denied(code) => {
                self.reloading = false;
                self.last_error = Some(*code);
                self.phase = if *code == ErrorCode::Superseded {
                    ConnPhase::Superseded
                } else {
                    ConnPhase::Unregistered
                };
            }
            ConnEvent::Closed => {
                self.reloading = false;
                self.phase = if self.has_connected_once {
                    ConnPhase::Disconnected
                } else {
                    ConnPhase::Connecting
                };
            }
            // 接続先が変わったら別ホストの状態を引きずらない（直後の Connecting で Connecting になる）
            ConnEvent::TargetChanged => *self = ConnState::default(),
            ConnEvent::Stopped => {
                self.phase = ConnPhase::Unregistered;
                self.reloading = false;
                self.last_error = None;
            }
            ConnEvent::ResyncDone { last_seq } | ConnEvent::SeqTooOld { last_seq } => {
                self.reloading = false;
                // タスクが確定したカーソルに合わせる
                self.last_seq = *last_seq;
            }
            ConnEvent::Message(env) => {
                // 再同期中は進めない（ResyncDone / SeqTooOld の確定値で合わせる）
                if self.reloading {
                    return;
                }
                if let Some(seq) = env.seq {
                    self.last_seq = self.last_seq.max(seq);
                }
            }
        }
    }

    /// SCR-002（初回接続）を出すか。
    pub fn shows_connect_screen(&self) -> bool {
        self.phase == ConnPhase::Unregistered
            || (self.phase == ConnPhase::Connecting && !self.has_connected_once)
    }

    /// 送信できるか（切断中は送らず下書きを残す）。
    pub fn can_send(&self) -> bool {
        self.phase == ConnPhase::Connected
    }
}

#[cfg(test)]
mod tests {
    use remoru_protocol::{Envelope, ErrorCode, PROTOCOL_VERSION, conn::ConnWelcome};

    use super::{ConnPhase, ConnState};
    use crate::conn::ConnEvent;

    fn sample_welcome(current_seq: u64) -> ConnWelcome {
        ConnWelcome {
            host_version: "0.1.0".to_string(),
            current_seq,
            capabilities: vec![],
            active_runs: vec![],
        }
    }

    fn sample_envelope(seq: Option<u64>) -> Envelope {
        Envelope {
            v: PROTOCOL_VERSION,
            id: "h-000001".to_string(),
            kind: "repo.changed".to_string(),
            r#ref: None,
            seq,
            data: serde_json::json!({}),
            error: None,
        }
    }

    #[test]
    fn apply_transitions_table() {
        struct Case {
            name: &'static str,
            initial: ConnState,
            event: ConnEvent,
            expected: ConnState,
            shows_connect: bool,
            can_send: bool,
        }

        let cases = vec![
            Case {
                name: "初回接続の開始: Unregistered -> Connecting",
                initial: ConnState::default(),
                event: ConnEvent::Connecting { reconnect: false },
                expected: ConnState {
                    phase: ConnPhase::Connecting,
                    has_connected_once: false,
                    last_seq: 0,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: true,
                can_send: false,
            },
            Case {
                name: "初回接続前の切断は Connecting のまま再試行中を保つ",
                initial: ConnState {
                    phase: ConnPhase::Connecting,
                    has_connected_once: false,
                    last_seq: 0,
                    last_error: None,
                    reloading: false,
                },
                event: ConnEvent::Closed,
                expected: ConnState {
                    phase: ConnPhase::Connecting,
                    has_connected_once: false,
                    last_seq: 0,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: true,
                can_send: false,
            },
            Case {
                name: "初回 Welcome で Connected になり has_connected_once と last_seq が進む",
                initial: ConnState {
                    phase: ConnPhase::Connecting,
                    has_connected_once: false,
                    last_seq: 0,
                    last_error: Some(ErrorCode::AuthFailed),
                    reloading: false,
                },
                event: ConnEvent::Welcome {
                    welcome: sample_welcome(42),
                    reconnect: false,
                },
                expected: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 42,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: true,
            },
            Case {
                name: "Message で大きい seq を受けたら last_seq が進む",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 42,
                    last_error: None,
                    reloading: false,
                },
                event: ConnEvent::Message(sample_envelope(Some(50))),
                expected: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: true,
            },
            Case {
                name: "Message で小さい seq を受けても last_seq は戻らない",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                event: ConnEvent::Message(sample_envelope(Some(30))),
                expected: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: true,
            },
            Case {
                name: "reloading 中の Message では last_seq を進めない",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 10,
                    last_error: None,
                    reloading: true,
                },
                event: ConnEvent::Message(sample_envelope(Some(15))),
                expected: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 10,
                    last_error: None,
                    reloading: true,
                },
                shows_connect: false,
                can_send: true,
            },
            Case {
                name: "reloading 中に seq=15 の Message の後 Closed でも last_seq は据え置き",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 10,
                    last_error: None,
                    reloading: true,
                },
                event: ConnEvent::Closed,
                expected: ConnState {
                    phase: ConnPhase::Disconnected,
                    has_connected_once: true,
                    last_seq: 10,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: false,
            },
            Case {
                name: "接続済みの後に Closed を受けたら Disconnected",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: true,
                },
                event: ConnEvent::Closed,
                expected: ConnState {
                    phase: ConnPhase::Disconnected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: false,
            },
            Case {
                name: "has_connected_once=true の Connecting(reconnect=false) は Disconnected のまま",
                initial: ConnState {
                    phase: ConnPhase::Disconnected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                event: ConnEvent::Connecting { reconnect: false },
                expected: ConnState {
                    phase: ConnPhase::Disconnected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: false,
            },
            Case {
                name: "再接続中の Connecting(reconnect=true) も Disconnected のまま",
                initial: ConnState {
                    phase: ConnPhase::Disconnected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                event: ConnEvent::Connecting { reconnect: true },
                expected: ConnState {
                    phase: ConnPhase::Disconnected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: false,
            },
            Case {
                name: "再接続の Welcome で Connected かつ reloading=true",
                initial: ConnState {
                    phase: ConnPhase::Disconnected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                event: ConnEvent::Welcome {
                    welcome: sample_welcome(60),
                    reconnect: true,
                },
                expected: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: true,
                },
                shows_connect: false,
                can_send: true,
            },
            Case {
                name: "ResyncDone で reloading=false かつ last_seq が同期される",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: true,
                },
                event: ConnEvent::ResyncDone { last_seq: 60 },
                expected: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 60,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: true,
            },
            Case {
                name: "SeqTooOld で reloading=false かつ last_seq が同期される",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: true,
                },
                event: ConnEvent::SeqTooOld { last_seq: 999 },
                expected: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 999,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: true,
            },
            Case {
                name: "TargetChanged で ConnState::default() に戻る",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: Some(ErrorCode::AuthFailed),
                    reloading: true,
                },
                event: ConnEvent::TargetChanged,
                expected: ConnState::default(),
                shows_connect: true,
                can_send: false,
            },
            Case {
                name: "Stopped で Unregistered・reloading=false・last_error=None（履歴と seq は維持）",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: Some(ErrorCode::Superseded),
                    reloading: true,
                },
                event: ConnEvent::Stopped,
                expected: ConnState {
                    phase: ConnPhase::Unregistered,
                    has_connected_once: true,
                    last_seq: 50,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: true,
                can_send: false,
            },
            Case {
                name: "Denied(SUPERSEDED) で Superseded",
                initial: ConnState {
                    phase: ConnPhase::Connected,
                    has_connected_once: true,
                    last_seq: 60,
                    last_error: None,
                    reloading: true,
                },
                event: ConnEvent::Denied(ErrorCode::Superseded),
                expected: ConnState {
                    phase: ConnPhase::Superseded,
                    has_connected_once: true,
                    last_seq: 60,
                    last_error: Some(ErrorCode::Superseded),
                    reloading: false,
                },
                shows_connect: false,
                can_send: false,
            },
            Case {
                name: "Superseded から ReconnectHere の Connecting(reconnect=false) で Disconnected",
                initial: ConnState {
                    phase: ConnPhase::Superseded,
                    has_connected_once: true,
                    last_seq: 60,
                    last_error: Some(ErrorCode::Superseded),
                    reloading: false,
                },
                event: ConnEvent::Connecting { reconnect: false },
                expected: ConnState {
                    phase: ConnPhase::Disconnected,
                    has_connected_once: true,
                    last_seq: 60,
                    last_error: None,
                    reloading: false,
                },
                shows_connect: false,
                can_send: false,
            },
            Case {
                name: "Denied(AUTH_FAILED) で Unregistered と last_error を設定",
                initial: ConnState {
                    phase: ConnPhase::Connecting,
                    has_connected_once: false,
                    last_seq: 0,
                    last_error: None,
                    reloading: false,
                },
                event: ConnEvent::Denied(ErrorCode::AuthFailed),
                expected: ConnState {
                    phase: ConnPhase::Unregistered,
                    has_connected_once: false,
                    last_seq: 0,
                    last_error: Some(ErrorCode::AuthFailed),
                    reloading: false,
                },
                shows_connect: true,
                can_send: false,
            },
            Case {
                name: "Denied(PROTOCOL_VERSION_MISMATCH) で Unregistered と last_error を設定",
                initial: ConnState {
                    phase: ConnPhase::Connecting,
                    has_connected_once: false,
                    last_seq: 0,
                    last_error: None,
                    reloading: false,
                },
                event: ConnEvent::Denied(ErrorCode::ProtocolVersionMismatch),
                expected: ConnState {
                    phase: ConnPhase::Unregistered,
                    has_connected_once: false,
                    last_seq: 0,
                    last_error: Some(ErrorCode::ProtocolVersionMismatch),
                    reloading: false,
                },
                shows_connect: true,
                can_send: false,
            },
        ];

        for case in cases {
            let mut state = case.initial;
            state.apply(&case.event);
            assert_eq!(state, case.expected, "ケース失敗: {}", case.name);
            assert_eq!(
                state.shows_connect_screen(),
                case.shows_connect,
                "shows_connect_screen 不一致: {}",
                case.name
            );
            assert_eq!(
                state.can_send(),
                case.can_send,
                "can_send 不一致: {}",
                case.name
            );
        }
    }

    /// 指摘 4: reloading 中の seq=15 を受けてから Closed でも、カーソルはタスクと同じ 10 のまま
    #[test]
    fn reloading_message_then_closed_keeps_last_seq() {
        let mut state = ConnState {
            phase: ConnPhase::Disconnected,
            has_connected_once: true,
            last_seq: 10,
            ..Default::default()
        };
        state.apply(&ConnEvent::Welcome {
            welcome: sample_welcome(20),
            reconnect: true,
        });
        state.apply(&ConnEvent::Message(sample_envelope(Some(15))));
        state.apply(&ConnEvent::Closed);
        assert_eq!(state.last_seq, 10);
    }

    #[test]
    fn shows_connect_screen_is_false_when_connecting_after_connected_once() {
        let state = ConnState {
            phase: ConnPhase::Connecting,
            has_connected_once: true,
            ..Default::default()
        };
        assert!(!state.shows_connect_screen());
        assert!(!state.can_send());
    }
}
