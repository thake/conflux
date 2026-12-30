//! Pure-Rust, GTK-free session lifecycle state machine ("Functional Core, Imperative Shell").
//!
//! Models every session transition (`Join -> Lobby -> Meeting -> Breakout -> Leave -> Rejoin`)
//! and enforces all generation-gating and privacy invariants without requiring GTK or Xvfb:
//! - Stale `SessionScoped` events (`session_gen` mismatch) are dropped without mutating state.
//! - Lobby privacy invariant: entering Lobby from Meeting tears down live media, invalidates
//!   in-flight WebRTC starts (`webrtc_start_gen++`), and re-arms `webrtc_media_pending`.
//! - Late `WebRtcMediaReady` arriving while in Lobby/Join or with a stale `start_gen` is dropped.
//! - Abandoned breakout switches (`breakout_gen` or `session_gen` mismatch) cannot commit.
//! - Late `Connecting` after `JoinError` while on Join with `join_in_flight == false` is ignored.
//! - Transient `JoinFailed` / `ServerFailed` preserves typed E2EE passphrases (`clear_passphrase = false`),
//!   while `LeaveRequested` / `ServerLeft` / `ServerDenied` clears them (`clear_passphrase = true`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Join,
    Lobby,
    Meeting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    Ready,
    Connecting,
    InLobby,
    Live,
    Reconnecting,
    MediaError,
    MediaLost,
    Denied,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionState {
    pub page: Page,
    pub status: SessionStatus,
    pub session_gen: u64,
    pub webrtc_start_gen: u64,
    pub breakout_gen: u64,
    pub join_in_flight: bool,
    pub in_breakout: bool,
    pub webrtc_media_started: bool,
    pub webrtc_media_pending: bool,
    pub is_reconnecting: bool,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            page: Page::Join,
            status: SessionStatus::Ready,
            session_gen: 0,
            webrtc_start_gen: 0,
            breakout_gen: 0,
            join_in_flight: false,
            in_breakout: false,
            webrtc_media_started: false,
            webrtc_media_pending: false,
            is_reconnecting: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionInput {
    JoinRequested,
    LeaveRequested,
    ServerConnecting { session_gen: u64 },
    ServerInLobby { session_gen: u64 },
    ServerConnected { session_gen: u64 },
    ServerMediaReady { session_gen: u64, media_ready: bool },
    ServerDenied { session_gen: u64 },
    ServerLeft { session_gen: u64 },
    ServerFailed { session_gen: u64 },
    JoinFailed { session_gen: u64 },
    WebRtcMediaReady { session_gen: u64, start_gen: u64 },
    WebRtcMediaFailed { session_gen: u64, start_gen: u64 },
    WebRtcMediaPermanentlyLost { session_gen: u64 },
    BreakoutSwitchStarted,
    BreakoutSwitchCommit { session_gen: u64, breakout_gen: u64 },
    ReturnToMainStarted,
    ReturnToMainCommit { session_gen: u64, breakout_gen: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEffect {
    ShowPage(Page),
    SetStatus(SessionStatus),
    TeardownMedia,
    CleanupSession {
        disconnect_backends: bool,
        clear_passphrase: bool,
    },
    StartWebRtcMedia {
        start_gen: u64,
    },
    AbortInFlightWebRtcStart,
    CommitBreakout,
    CommitReturnToMain,
    RejectStaleBreakout,
    DropStaleEvent,
}

#[derive(Debug, Default, Clone)]
pub struct SessionMachine {
    state: SessionState,
}

impl SessionMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn is_current_session(&self, session_gen: u64) -> bool {
        session_gen == self.state.session_gen
    }

    pub fn can_commit_breakout(
        &self,
        expected_session_gen: u64,
        expected_breakout_gen: u64,
    ) -> bool {
        self.state.session_gen == expected_session_gen
            && self.state.breakout_gen == expected_breakout_gen
    }

    pub fn can_accept_webrtc_start(&self, session_gen: u64, start_gen: u64) -> bool {
        self.state.page == Page::Meeting
            && session_gen == self.state.session_gen
            && start_gen == self.state.webrtc_start_gen
    }

    pub fn should_trigger_webrtc_start(&self) -> bool {
        self.state.page == Page::Meeting
            && !self.state.webrtc_media_started
            && self.state.webrtc_media_pending
    }

    /// Synchronize external generation counters (used when the GTK shell still tracks
    /// `Arc<AtomicU64>` counters for Tokio tasks).
    pub fn sync_generations(&mut self, session_gen: u64, webrtc_start_gen: u64, breakout_gen: u64) {
        self.state.session_gen = session_gen;
        self.state.webrtc_start_gen = webrtc_start_gen;
        self.state.breakout_gen = breakout_gen;
    }

    /// Synchronize `webrtc_media_started` / `webrtc_media_pending` when an imperative shell
    /// transition (e.g., native media or breakout return) adjusts media flags directly.
    pub fn sync_media_flags(&mut self, webrtc_media_started: bool, webrtc_media_pending: bool) {
        self.state.webrtc_media_started = webrtc_media_started;
        self.state.webrtc_media_pending = webrtc_media_pending;
    }

    /// Synchronize active page when the imperative shell transitions directly (e.g., test harness).
    pub fn sync_page(&mut self, page: Page) {
        self.state.page = page;
    }

    pub fn reduce(&mut self, input: SessionInput) -> Vec<SessionEffect> {
        match input {
            SessionInput::JoinRequested => {
                self.state.session_gen = self.state.session_gen.wrapping_add(1);
                self.state.breakout_gen = self.state.breakout_gen.wrapping_add(1);
                self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                self.state.join_in_flight = true;
                self.state.in_breakout = false;
                self.state.webrtc_media_started = false;
                self.state.webrtc_media_pending = true;
                self.state.is_reconnecting = false;
                self.state.status = SessionStatus::Connecting;
                vec![
                    SessionEffect::AbortInFlightWebRtcStart,
                    SessionEffect::SetStatus(SessionStatus::Connecting),
                ]
            }
            SessionInput::LeaveRequested => {
                self.state.session_gen = self.state.session_gen.wrapping_add(1);
                self.state.breakout_gen = self.state.breakout_gen.wrapping_add(1);
                self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                self.state.page = Page::Join;
                self.state.status = SessionStatus::Ready;
                self.state.join_in_flight = false;
                self.state.in_breakout = false;
                self.state.webrtc_media_started = false;
                self.state.webrtc_media_pending = false;
                self.state.is_reconnecting = false;
                vec![
                    SessionEffect::AbortInFlightWebRtcStart,
                    SessionEffect::TeardownMedia,
                    SessionEffect::CleanupSession {
                        disconnect_backends: true,
                        clear_passphrase: true,
                    },
                    SessionEffect::ShowPage(Page::Join),
                    SessionEffect::SetStatus(SessionStatus::Ready),
                ]
            }
            SessionInput::ServerConnecting { session_gen } => {
                if !self.is_current_session(session_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                if self.state.page == Page::Join && !self.state.join_in_flight {
                    return vec![SessionEffect::DropStaleEvent];
                }
                if self.state.page == Page::Meeting {
                    self.state.is_reconnecting = true;
                    self.state.status = SessionStatus::Reconnecting;
                    vec![SessionEffect::SetStatus(SessionStatus::Reconnecting)]
                } else {
                    self.state.status = SessionStatus::Connecting;
                    vec![SessionEffect::SetStatus(SessionStatus::Connecting)]
                }
            }
            SessionInput::ServerInLobby { session_gen } => {
                if !self.is_current_session(session_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                let had_live_call =
                    self.state.page == Page::Meeting || self.state.webrtc_media_started;
                let had_media_armed =
                    self.state.webrtc_media_started || self.state.webrtc_media_pending;
                self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                self.state.page = Page::Lobby;
                self.state.status = SessionStatus::InLobby;
                self.state.join_in_flight = false;
                self.state.is_reconnecting = false;
                self.state.in_breakout = false;
                self.state.webrtc_media_started = false;
                self.state.webrtc_media_pending = had_media_armed;
                let mut effects = vec![SessionEffect::AbortInFlightWebRtcStart];
                if had_live_call {
                    effects.push(SessionEffect::TeardownMedia);
                }
                effects.push(SessionEffect::ShowPage(Page::Lobby));
                effects.push(SessionEffect::SetStatus(SessionStatus::InLobby));
                effects
            }
            SessionInput::ServerConnected { session_gen } => {
                if !self.is_current_session(session_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                self.state.page = Page::Meeting;
                self.state.status = SessionStatus::Live;
                self.state.join_in_flight = false;
                self.state.is_reconnecting = false;
                let mut effects = vec![
                    SessionEffect::ShowPage(Page::Meeting),
                    SessionEffect::SetStatus(SessionStatus::Live),
                ];
                if self.should_trigger_webrtc_start() {
                    self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                    self.state.webrtc_media_pending = false;
                    self.state.webrtc_media_started = true;
                    effects.push(SessionEffect::StartWebRtcMedia {
                        start_gen: self.state.webrtc_start_gen,
                    });
                }
                effects
            }
            SessionInput::ServerMediaReady {
                session_gen,
                media_ready,
            } => {
                if !self.is_current_session(session_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                if !media_ready {
                    if !self.state.webrtc_media_started {
                        self.state.webrtc_media_pending = false;
                    }
                    return Vec::new();
                }
                if self.state.webrtc_media_started {
                    return Vec::new();
                }
                if self.state.page == Page::Meeting {
                    self.state.webrtc_media_pending = false;
                    self.state.webrtc_media_started = true;
                    self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                    vec![SessionEffect::StartWebRtcMedia {
                        start_gen: self.state.webrtc_start_gen,
                    }]
                } else {
                    self.state.webrtc_media_pending = true;
                    Vec::new()
                }
            }
            SessionInput::ServerDenied { session_gen } => {
                if !self.is_current_session(session_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                self.exit_to_join(SessionStatus::Denied, true)
            }
            SessionInput::ServerLeft { session_gen } => {
                if !self.is_current_session(session_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                self.exit_to_join(SessionStatus::Ready, true)
            }
            SessionInput::ServerFailed { session_gen }
            | SessionInput::JoinFailed { session_gen } => {
                if !self.is_current_session(session_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                self.exit_to_join(SessionStatus::Error, false)
            }
            SessionInput::WebRtcMediaReady {
                session_gen,
                start_gen,
            } => {
                if !self.can_accept_webrtc_start(session_gen, start_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                self.state.webrtc_media_started = true;
                self.state.webrtc_media_pending = false;
                self.state.status = SessionStatus::Live;
                vec![SessionEffect::SetStatus(SessionStatus::Live)]
            }
            SessionInput::WebRtcMediaFailed {
                session_gen,
                start_gen,
            } => {
                if !self.can_accept_webrtc_start(session_gen, start_gen) {
                    return vec![SessionEffect::DropStaleEvent];
                }
                self.state.webrtc_media_started = false;
                self.state.webrtc_media_pending = true;
                self.state.status = SessionStatus::MediaError;
                vec![SessionEffect::SetStatus(SessionStatus::MediaError)]
            }
            SessionInput::WebRtcMediaPermanentlyLost { session_gen } => {
                if !self.is_current_session(session_gen) || self.state.page != Page::Meeting {
                    return vec![SessionEffect::DropStaleEvent];
                }
                self.state.webrtc_media_started = false;
                self.state.webrtc_media_pending = false;
                self.state.is_reconnecting = false;
                self.state.status = SessionStatus::MediaLost;
                vec![SessionEffect::SetStatus(SessionStatus::MediaLost)]
            }
            SessionInput::BreakoutSwitchStarted => {
                if self.state.page != Page::Meeting {
                    return vec![SessionEffect::RejectStaleBreakout];
                }
                self.state.breakout_gen = self.state.breakout_gen.wrapping_add(1);
                self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                self.state.webrtc_media_started = false;
                self.state.webrtc_media_pending = false;
                vec![
                    SessionEffect::AbortInFlightWebRtcStart,
                    SessionEffect::TeardownMedia,
                ]
            }
            SessionInput::BreakoutSwitchCommit {
                session_gen,
                breakout_gen,
            } => {
                if self.state.page != Page::Meeting
                    || !self.can_commit_breakout(session_gen, breakout_gen)
                {
                    return vec![SessionEffect::RejectStaleBreakout];
                }
                self.state.in_breakout = true;
                self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                vec![
                    SessionEffect::CommitBreakout,
                    SessionEffect::StartWebRtcMedia {
                        start_gen: self.state.webrtc_start_gen,
                    },
                ]
            }
            SessionInput::ReturnToMainStarted => {
                if self.state.page != Page::Meeting {
                    return vec![SessionEffect::RejectStaleBreakout];
                }
                self.state.breakout_gen = self.state.breakout_gen.wrapping_add(1);
                self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                self.state.in_breakout = false;
                self.state.webrtc_media_started = false;
                self.state.webrtc_media_pending = true;
                vec![
                    SessionEffect::AbortInFlightWebRtcStart,
                    SessionEffect::TeardownMedia,
                ]
            }
            SessionInput::ReturnToMainCommit {
                session_gen,
                breakout_gen,
            } => {
                if self.state.page != Page::Meeting
                    || !self.can_commit_breakout(session_gen, breakout_gen)
                {
                    return vec![SessionEffect::RejectStaleBreakout];
                }
                self.state.in_breakout = false;
                self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
                vec![
                    SessionEffect::CommitReturnToMain,
                    SessionEffect::StartWebRtcMedia {
                        start_gen: self.state.webrtc_start_gen,
                    },
                ]
            }
        }
    }

    fn exit_to_join(
        &mut self,
        status: SessionStatus,
        clear_passphrase: bool,
    ) -> Vec<SessionEffect> {
        self.state.session_gen = self.state.session_gen.wrapping_add(1);
        self.state.breakout_gen = self.state.breakout_gen.wrapping_add(1);
        self.state.webrtc_start_gen = self.state.webrtc_start_gen.wrapping_add(1);
        self.state.page = Page::Join;
        self.state.status = status;
        self.state.join_in_flight = false;
        self.state.in_breakout = false;
        self.state.webrtc_media_started = false;
        self.state.webrtc_media_pending = false;
        self.state.is_reconnecting = false;
        vec![
            SessionEffect::AbortInFlightWebRtcStart,
            SessionEffect::TeardownMedia,
            SessionEffect::CleanupSession {
                disconnect_backends: true,
                clear_passphrase,
            },
            SessionEffect::ShowPage(Page::Join),
            SessionEffect::SetStatus(status),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_lifecycle_join_lobby_meeting_breakout_return_leave() {
        let mut sm = SessionMachine::new();
        assert_eq!(sm.state().page, Page::Join);
        assert_eq!(sm.state().status, SessionStatus::Ready);

        // 1. User clicks Join
        let fx = sm.reduce(SessionInput::JoinRequested);
        assert!(fx.contains(&SessionEffect::SetStatus(SessionStatus::Connecting)));
        let gen1 = sm.state().session_gen;
        assert!(sm.state().join_in_flight);
        assert!(sm.state().webrtc_media_pending);

        // 2. Server places user in Lobby (no live call yet -> no TeardownMedia)
        let fx = sm.reduce(SessionInput::ServerInLobby { session_gen: gen1 });
        assert_eq!(sm.state().page, Page::Lobby);
        assert_eq!(sm.state().status, SessionStatus::InLobby);
        assert!(!fx.contains(&SessionEffect::TeardownMedia));
        assert!(sm.state().webrtc_media_pending);

        // 3. Host admits user -> Meeting & triggers StartWebRtcMedia
        let fx = sm.reduce(SessionInput::ServerConnected { session_gen: gen1 });
        assert_eq!(sm.state().page, Page::Meeting);
        assert_eq!(sm.state().status, SessionStatus::Live);
        let start_gen = sm.state().webrtc_start_gen;
        assert!(fx.contains(&SessionEffect::StartWebRtcMedia { start_gen }));

        // 4. WebRtcMediaReady attaches cleanly
        let fx = sm.reduce(SessionInput::WebRtcMediaReady {
            session_gen: gen1,
            start_gen,
        });
        assert_eq!(fx, vec![SessionEffect::SetStatus(SessionStatus::Live)]);
        assert!(sm.state().webrtc_media_started);
        assert!(!sm.state().webrtc_media_pending);

        // 5. Switch to Breakout room and commit
        let fx = sm.reduce(SessionInput::BreakoutSwitchStarted);
        assert!(fx.contains(&SessionEffect::TeardownMedia));
        let br_gen = sm.state().breakout_gen;
        let fx = sm.reduce(SessionInput::BreakoutSwitchCommit {
            session_gen: gen1,
            breakout_gen: br_gen,
        });
        assert!(fx.contains(&SessionEffect::CommitBreakout));
        assert!(sm.state().in_breakout);

        // 6. Return to Main room and commit
        let fx = sm.reduce(SessionInput::ReturnToMainStarted);
        assert!(fx.contains(&SessionEffect::TeardownMedia));
        let br_gen2 = sm.state().breakout_gen;
        let fx = sm.reduce(SessionInput::ReturnToMainCommit {
            session_gen: gen1,
            breakout_gen: br_gen2,
        });
        assert!(fx.contains(&SessionEffect::CommitReturnToMain));
        assert!(!sm.state().in_breakout);

        // 7. User clicks Leave
        let fx = sm.reduce(SessionInput::LeaveRequested);
        assert_eq!(sm.state().page, Page::Join);
        assert_eq!(sm.state().status, SessionStatus::Ready);
        assert!(fx.contains(&SessionEffect::CleanupSession {
            disconnect_backends: true,
            clear_passphrase: true,
        }));
        assert_ne!(sm.state().session_gen, gen1);
    }

    #[test]
    fn lobby_privacy_invariant_tears_down_live_media_and_blocks_stale_webrtc_ready() {
        let mut sm = SessionMachine::new();
        sm.reduce(SessionInput::JoinRequested);
        let gen1 = sm.state().session_gen;
        sm.reduce(SessionInput::ServerConnected { session_gen: gen1 });
        let start_gen = sm.state().webrtc_start_gen;
        sm.reduce(SessionInput::WebRtcMediaReady {
            session_gen: gen1,
            start_gen,
        });
        assert!(sm.state().webrtc_media_started);

        // Moderator moves participant back to Lobby mid-call
        let fx = sm.reduce(SessionInput::ServerInLobby { session_gen: gen1 });
        assert_eq!(sm.state().page, Page::Lobby);
        assert!(fx.contains(&SessionEffect::AbortInFlightWebRtcStart));
        assert!(fx.contains(&SessionEffect::TeardownMedia));
        assert!(!sm.state().webrtc_media_started);
        assert!(sm.state().webrtc_media_pending);

        // Late WebRtcMediaReady arriving while in Lobby MUST be dropped!
        let fx = sm.reduce(SessionInput::WebRtcMediaReady {
            session_gen: gen1,
            start_gen,
        });
        assert_eq!(fx, vec![SessionEffect::DropStaleEvent]);
        assert!(!sm.state().webrtc_media_started);

        // Re-admitting to Meeting re-triggers WebRtc media with a NEW start_gen
        let fx = sm.reduce(SessionInput::ServerConnected { session_gen: gen1 });
        let new_start_gen = sm.state().webrtc_start_gen;
        assert!(new_start_gen > start_gen);
        assert!(fx.contains(&SessionEffect::StartWebRtcMedia {
            start_gen: new_start_gen,
        }));
    }

    #[test]
    fn stale_session_events_after_leave_or_rejoin_are_dropped() {
        let mut sm = SessionMachine::new();
        sm.reduce(SessionInput::JoinRequested);
        let gen1 = sm.state().session_gen;
        sm.reduce(SessionInput::LeaveRequested);

        for stale in [
            SessionInput::ServerConnecting { session_gen: gen1 },
            SessionInput::ServerInLobby { session_gen: gen1 },
            SessionInput::ServerConnected { session_gen: gen1 },
            SessionInput::ServerDenied { session_gen: gen1 },
            SessionInput::ServerLeft { session_gen: gen1 },
            SessionInput::ServerFailed { session_gen: gen1 },
            SessionInput::JoinFailed { session_gen: gen1 },
        ] {
            let fx = sm.reduce(stale);
            assert_eq!(fx, vec![SessionEffect::DropStaleEvent]);
            assert_eq!(sm.state().page, Page::Join);
            assert_eq!(sm.state().status, SessionStatus::Ready);
        }
    }

    #[test]
    fn late_connecting_after_join_error_is_ignored_and_passphrase_preserved() {
        let mut sm = SessionMachine::new();
        sm.reduce(SessionInput::JoinRequested);
        let gen1 = sm.state().session_gen;

        let fx = sm.reduce(SessionInput::JoinFailed { session_gen: gen1 });
        assert!(fx.contains(&SessionEffect::CleanupSession {
            disconnect_backends: true,
            clear_passphrase: false,
        }));
        assert_eq!(sm.state().status, SessionStatus::Error);
        assert!(!sm.state().join_in_flight);

        // Even a Connecting tagged with the current gen while on Join with join_in_flight=false
        // must NOT overwrite the Error badge!
        let cur_gen = sm.state().session_gen;
        let fx = sm.reduce(SessionInput::ServerConnecting {
            session_gen: cur_gen,
        });
        assert_eq!(fx, vec![SessionEffect::DropStaleEvent]);
        assert_eq!(sm.state().status, SessionStatus::Error);
    }

    #[test]
    fn abandoned_breakout_switch_cannot_commit_after_return_to_main() {
        let mut sm = SessionMachine::new();
        sm.reduce(SessionInput::JoinRequested);
        let gen1 = sm.state().session_gen;
        sm.reduce(SessionInput::ServerConnected { session_gen: gen1 });

        sm.reduce(SessionInput::BreakoutSwitchStarted);
        let br_gen1 = sm.state().breakout_gen;

        // User immediately clicks Return to Main before Breakout #1 finishes connecting
        sm.reduce(SessionInput::ReturnToMainStarted);
        let br_gen2 = sm.state().breakout_gen;
        assert_ne!(br_gen1, br_gen2);

        // Abandoned Breakout #1 tries to commit -> MUST BE REJECTED
        let fx = sm.reduce(SessionInput::BreakoutSwitchCommit {
            session_gen: gen1,
            breakout_gen: br_gen1,
        });
        assert_eq!(fx, vec![SessionEffect::RejectStaleBreakout]);
        assert!(!sm.state().in_breakout);

        // Return to Main #2 commits cleanly
        let fx = sm.reduce(SessionInput::ReturnToMainCommit {
            session_gen: gen1,
            breakout_gen: br_gen2,
        });
        assert!(fx.contains(&SessionEffect::CommitReturnToMain));
    }

    #[test]
    fn permanent_media_loss_and_failed_webrtc_retry_states() {
        let mut sm = SessionMachine::new();
        sm.reduce(SessionInput::JoinRequested);
        let gen1 = sm.state().session_gen;
        sm.reduce(SessionInput::ServerConnected { session_gen: gen1 });
        let start_gen = sm.state().webrtc_start_gen;

        // First WebRTC attempt fails -> status MediaError & re-arms pending
        let fx = sm.reduce(SessionInput::WebRtcMediaFailed {
            session_gen: gen1,
            start_gen,
        });
        assert_eq!(
            fx,
            vec![SessionEffect::SetStatus(SessionStatus::MediaError)]
        );
        assert!(sm.state().webrtc_media_pending);
        assert!(!sm.state().webrtc_media_started);

        // Reconnecting mid-call sets Reconnecting status
        let fx = sm.reduce(SessionInput::ServerConnecting { session_gen: gen1 });
        assert_eq!(
            fx,
            vec![SessionEffect::SetStatus(SessionStatus::Reconnecting)]
        );
        assert!(sm.state().is_reconnecting);

        // Permanent media loss transitions to MediaLost & clears reconnecting
        let fx = sm.reduce(SessionInput::WebRtcMediaPermanentlyLost { session_gen: gen1 });
        assert_eq!(fx, vec![SessionEffect::SetStatus(SessionStatus::MediaLost)]);
        assert!(!sm.state().is_reconnecting);
        assert!(!sm.state().webrtc_media_pending);
    }
}
