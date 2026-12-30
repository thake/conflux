//! Unified, protocol-agnostic in-meeting command dispatch (`MeetingCommand`).
//!
//! Instead of requiring callers (`conflux-ui`, `conflux-cli`) to probe and lock 6 separate
//! optional controller trait objects (`PollController`, `BreakoutController`,
//! `ModeratorController`, `WhiteboardController`, `PresentationController`, `MeetingBackend`),
//! every backend automatically supports [`MeetingBackend::send_command`] with uniform
//! [`CoreError::UnsupportedCapability`] reporting.

use crate::protocol::{
    CoreError, CoreResult, CreateBreakoutRoomsRequest, MeetingBackend, WhiteboardShape,
};

/// Protocol-agnostic in-meeting control command executed through [`MeetingBackend::send_command`].
#[derive(Debug, Clone)]
pub enum MeetingCommand {
    SendChat {
        text: String,
    },
    SendPrivateChat {
        recipient_id: String,
        text: String,
    },
    SendTyping,
    SetRaiseHand(bool),
    SendReaction {
        emoji: String,
    },
    CreatePoll {
        question: String,
        options: Vec<String>,
    },
    VotePoll {
        poll_id: String,
        option_ids: Vec<u32>,
    },
    PublishPollResults {
        poll_id: String,
    },
    CancelPoll,
    MuteParticipant {
        user_id: String,
        muted: bool,
    },
    MuteAll {
        except_presenters: bool,
    },
    AdmitGuest {
        user_id: String,
        allow: bool,
    },
    KickParticipant {
        user_id: String,
    },
    AssignPresenter {
        user_id: String,
    },
    SetSlidePage(u32),
    UploadPresentation {
        filename: String,
        data: Vec<u8>,
    },
    SubmitAnnotation {
        page_id: String,
        shape: WhiteboardShape,
    },
    DeleteAnnotations {
        page_id: String,
        annotation_ids: Vec<String>,
    },
    CreateBreakoutRooms(CreateBreakoutRoomsRequest),
    LeaveBreakoutRoom,
    CloseBreakoutRooms,
    BroadcastBreakoutMessage {
        text: String,
    },
    ExtendBreakoutDuration {
        minutes: u32,
    },
    MoveParticipantToBreakout {
        user_id: String,
        room_id: String,
    },
}

/// Default dispatcher backing [`MeetingBackend::send_command`].
pub(crate) async fn dispatch_meeting_command<B: MeetingBackend + ?Sized>(
    backend: &B,
    cmd: MeetingCommand,
) -> CoreResult<()> {
    let proto = backend.protocol_id();
    match cmd {
        MeetingCommand::SendChat { text } => backend.send_chat(&text).await,
        MeetingCommand::SendPrivateChat { recipient_id, text } => {
            backend.send_private_chat(&recipient_id, &text).await
        }
        MeetingCommand::SendTyping => backend.send_typing().await,
        MeetingCommand::SetRaiseHand(raised) => backend.set_raise_hand(raised).await,
        MeetingCommand::SendReaction { emoji } => backend.send_reaction(&emoji).await,
        MeetingCommand::CreatePoll { question, options } => {
            let ctrl = backend.polls().ok_or(CoreError::UnsupportedCapability {
                backend: proto,
                capability: "polls",
            })?;
            ctrl.create_poll(&question, options).await
        }
        MeetingCommand::VotePoll {
            poll_id,
            option_ids,
        } => {
            let ctrl = backend.polls().ok_or(CoreError::UnsupportedCapability {
                backend: proto,
                capability: "polls",
            })?;
            ctrl.vote(&poll_id, option_ids).await
        }
        MeetingCommand::PublishPollResults { poll_id } => {
            let ctrl = backend.polls().ok_or(CoreError::UnsupportedCapability {
                backend: proto,
                capability: "poll_publish",
            })?;
            ctrl.publish_results(&poll_id).await
        }
        MeetingCommand::CancelPoll => {
            let ctrl = backend.polls().ok_or(CoreError::UnsupportedCapability {
                backend: proto,
                capability: "poll_cancel",
            })?;
            ctrl.cancel_poll().await
        }
        MeetingCommand::MuteParticipant { user_id, muted } => {
            let ctrl = backend
                .moderation()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "moderator_controls",
                })?;
            ctrl.mute_participant(&user_id, muted).await
        }
        MeetingCommand::MuteAll { except_presenters } => {
            let ctrl = backend
                .moderation()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "moderator_controls",
                })?;
            ctrl.mute_all(except_presenters).await
        }
        MeetingCommand::AdmitGuest { user_id, allow } => {
            let ctrl = backend
                .moderation()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "moderator_controls",
                })?;
            ctrl.admit_guest(&user_id, allow).await
        }
        MeetingCommand::KickParticipant { user_id } => {
            let ctrl = backend
                .moderation()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "moderator_controls",
                })?;
            ctrl.kick_participant(&user_id).await
        }
        MeetingCommand::AssignPresenter { user_id } => {
            let ctrl = backend
                .moderation()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "assign_presenter",
                })?;
            ctrl.assign_presenter(&user_id).await
        }
        MeetingCommand::SetSlidePage(page_num) => {
            let ctrl =
                backend
                    .presentation_controller()
                    .ok_or(CoreError::UnsupportedCapability {
                        backend: proto,
                        capability: "presentation_view",
                    })?;
            ctrl.set_slide_page(page_num).await
        }
        MeetingCommand::UploadPresentation { filename, data } => {
            let ctrl =
                backend
                    .presentation_controller()
                    .ok_or(CoreError::UnsupportedCapability {
                        backend: proto,
                        capability: "presentation_view",
                    })?;
            ctrl.upload_presentation(filename, data).await
        }
        MeetingCommand::SubmitAnnotation { page_id, shape } => {
            let ctrl = backend
                .whiteboard()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "whiteboard_draw",
                })?;
            ctrl.submit_annotation(&page_id, shape).await
        }
        MeetingCommand::DeleteAnnotations {
            page_id,
            annotation_ids,
        } => {
            let ctrl = backend
                .whiteboard()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "whiteboard_draw",
                })?;
            ctrl.delete_annotations(&page_id, annotation_ids).await
        }
        MeetingCommand::CreateBreakoutRooms(req) => {
            let ctrl = backend
                .breakouts()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "breakout_control",
                })?;
            ctrl.create_rooms(req).await
        }
        MeetingCommand::LeaveBreakoutRoom => {
            let ctrl = backend
                .breakouts()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "breakout_rooms",
                })?;
            ctrl.leave_room().await
        }
        MeetingCommand::CloseBreakoutRooms => {
            let ctrl = backend
                .breakouts()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "breakout_control",
                })?;
            ctrl.close_all_rooms().await
        }
        MeetingCommand::BroadcastBreakoutMessage { text } => {
            let ctrl = backend
                .breakouts()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "breakout_broadcast",
                })?;
            ctrl.send_broadcast_message(&text).await
        }
        MeetingCommand::ExtendBreakoutDuration { minutes } => {
            let ctrl = backend
                .breakouts()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "breakout_duration",
                })?;
            ctrl.extend_rooms(minutes).await
        }
        MeetingCommand::MoveParticipantToBreakout { user_id, room_id } => {
            let ctrl = backend
                .breakouts()
                .ok_or(CoreError::UnsupportedCapability {
                    backend: proto,
                    capability: "breakout_control",
                })?;
            ctrl.move_participant(&user_id, &room_id).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        BackendProbeReport, BreakoutController, BreakoutJoinTarget, BreakoutRoom, Capabilities,
        ConferenceEvent, ModeratorController, PollController, WhiteboardColor,
        WhiteboardController, WhiteboardShapeKind,
    };
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;

    struct MockSubCtrl {
        log: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl ModeratorController for MockSubCtrl {
        async fn mute_participant(&self, user_id: &str, muted: bool) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("mute:{user_id}:{muted}"));
            Ok(())
        }
        async fn mute_all(&self, except_presenters: bool) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("mute_all:{except_presenters}"));
            Ok(())
        }
        async fn admit_guest(&self, user_id: &str, allow: bool) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("admit:{user_id}:{allow}"));
            Ok(())
        }
        async fn kick_participant(&self, user_id: &str) -> CoreResult<()> {
            self.log.lock().unwrap().push(format!("kick:{user_id}"));
            Ok(())
        }
        async fn assign_presenter(&self, user_id: &str) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("presenter:{user_id}"));
            Ok(())
        }
    }

    #[async_trait]
    impl PollController for MockSubCtrl {
        async fn create_poll(&self, q: &str, opts: Vec<String>) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("poll_create:{q}:{}", opts.len()));
            Ok(())
        }
        async fn vote(&self, pid: &str, ids: Vec<u32>) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("poll_vote:{pid}:{ids:?}"));
            Ok(())
        }
        async fn publish_results(&self, pid: &str) -> CoreResult<()> {
            self.log.lock().unwrap().push(format!("poll_pub:{pid}"));
            Ok(())
        }
        async fn cancel_poll(&self) -> CoreResult<()> {
            self.log.lock().unwrap().push("poll_cancel".into());
            Ok(())
        }
    }

    #[async_trait]
    impl WhiteboardController for MockSubCtrl {
        async fn submit_annotation(&self, page_id: &str, shape: WhiteboardShape) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("wb_add:{page_id}:{}", shape.id));
            Ok(())
        }
        async fn delete_annotations(&self, page_id: &str, ids: Vec<String>) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("wb_del:{page_id}:{}", ids.len()));
            Ok(())
        }
    }

    #[async_trait]
    impl BreakoutController for MockSubCtrl {
        async fn list_rooms(&self) -> CoreResult<Vec<BreakoutRoom>> {
            Ok(Vec::new())
        }
        async fn create_rooms(&self, req: CreateBreakoutRoomsRequest) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("bo_create:{}", req.room_count));
            Ok(())
        }
        async fn join_room(&self, room_id: &str) -> CoreResult<BreakoutJoinTarget> {
            Ok(BreakoutJoinTarget {
                room_id: room_id.into(),
                room_name: room_id.into(),
                join_url: String::new(),
            })
        }
        async fn leave_room(&self) -> CoreResult<()> {
            self.log.lock().unwrap().push("bo_leave".into());
            Ok(())
        }
        async fn close_all_rooms(&self) -> CoreResult<()> {
            self.log.lock().unwrap().push("bo_close".into());
            Ok(())
        }
        async fn extend_rooms(&self, extra_minutes: u32) -> CoreResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("bo_extend:{extra_minutes}"));
            Ok(())
        }
        async fn send_broadcast_message(&self, message: &str) -> CoreResult<()> {
            self.log.lock().unwrap().push(format!("bo_bcast:{message}"));
            Ok(())
        }
    }

    struct StubBackend {
        tx: broadcast::Sender<ConferenceEvent>,
        sub: Option<Arc<MockSubCtrl>>,
        log: Arc<Mutex<Vec<String>>>,
        include_breakouts: bool,
    }

    #[async_trait]
    impl MeetingBackend for StubBackend {
        fn protocol_id(&self) -> &'static str {
            "stub"
        }
        fn display_name(&self) -> &'static str {
            "Stub"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent> {
            self.tx.subscribe()
        }
        async fn probe(&self, _url: &str) -> CoreResult<BackendProbeReport> {
            unreachable!()
        }
        async fn join(&mut self, _url: &str, _display_name: &str) -> CoreResult<()> {
            Ok(())
        }
        async fn send_chat(&self, text: &str) -> CoreResult<()> {
            self.log.lock().unwrap().push(format!("chat:{text}"));
            Ok(())
        }
        async fn send_typing(&self) -> CoreResult<()> {
            self.log.lock().unwrap().push("typing".into());
            Ok(())
        }
        async fn leave(&mut self) -> CoreResult<()> {
            Ok(())
        }
        fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
            self.sub.clone().map(|c| c as Arc<dyn ModeratorController>)
        }
        fn polls(&self) -> Option<Arc<dyn PollController>> {
            self.sub.clone().map(|c| c as Arc<dyn PollController>)
        }
        fn whiteboard(&self) -> Option<Arc<dyn WhiteboardController>> {
            self.sub.clone().map(|c| c as Arc<dyn WhiteboardController>)
        }
        fn breakouts(&self) -> Option<Arc<dyn BreakoutController>> {
            if self.include_breakouts {
                self.sub.clone().map(|c| c as Arc<dyn BreakoutController>)
            } else {
                None
            }
        }
    }

    #[tokio::test]
    async fn send_command_routes_supported_commands_and_rejects_unsupported_capabilities() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (tx, _) = broadcast::channel(8);
        let backend = StubBackend {
            tx: tx.clone(),
            sub: Some(Arc::new(MockSubCtrl {
                log: Arc::clone(&log),
            })),
            log: Arc::clone(&log),
            include_breakouts: false,
        };

        backend
            .send_command(MeetingCommand::SendChat {
                text: "hello".into(),
            })
            .await
            .unwrap();
        backend
            .send_command(MeetingCommand::MuteAll {
                except_presenters: true,
            })
            .await
            .unwrap();
        backend
            .send_command(MeetingCommand::AdmitGuest {
                user_id: "u1".into(),
                allow: true,
            })
            .await
            .unwrap();
        backend
            .send_command(MeetingCommand::VotePoll {
                poll_id: "p1".into(),
                option_ids: vec![0, 2],
            })
            .await
            .unwrap();
        backend
            .send_command(MeetingCommand::SubmitAnnotation {
                page_id: "pg1".into(),
                shape: WhiteboardShape {
                    id: "s1".into(),
                    kind: WhiteboardShapeKind::Polyline {
                        points: vec![(0.1, 0.2), (0.3, 0.4)],
                    },
                    color: WhiteboardColor {
                        r: 1.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    },
                    stroke_width: 2.0,
                },
            })
            .await
            .unwrap();

        // Unsupported controllers return structured UnsupportedCapability errors
        let err = backend
            .send_command(MeetingCommand::CloseBreakoutRooms)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::UnsupportedCapability {
                backend: "stub",
                capability: "breakout_control"
            }
        ));
        let slide_err = backend
            .send_command(MeetingCommand::SetSlidePage(2))
            .await
            .unwrap_err();
        assert!(matches!(
            slide_err,
            CoreError::UnsupportedCapability {
                backend: "stub",
                capability: "presentation_view"
            }
        ));
        let leave_bo_err = backend
            .send_command(MeetingCommand::LeaveBreakoutRoom)
            .await
            .unwrap_err();
        assert!(matches!(
            leave_bo_err,
            CoreError::UnsupportedCapability {
                backend: "stub",
                capability: "breakout_rooms"
            }
        ));

        let bo_backend = StubBackend {
            tx,
            sub: Some(Arc::new(MockSubCtrl {
                log: Arc::clone(&log),
            })),
            log: Arc::clone(&log),
            include_breakouts: true,
        };
        bo_backend
            .send_command(MeetingCommand::LeaveBreakoutRoom)
            .await
            .unwrap();

        assert_eq!(
            *log.lock().unwrap(),
            vec![
                "chat:hello",
                "mute_all:true",
                "admit:u1:true",
                "poll_vote:p1:[0, 2]",
                "wb_add:pg1:s1",
                "bo_leave",
            ]
        );
    }
}
