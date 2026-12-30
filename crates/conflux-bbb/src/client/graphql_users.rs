use super::*;

pub(super) async fn handle_graphql_frame(
    frame: &Value,
    events_tx: &broadcast::Sender<BbbEvent>,
    shared: &Arc<RwLock<SharedBbbState>>,
    pending_mutations: &PendingMutations,
    http: &Client,
    origin: &str,
    out_frames: &mut Vec<String>,
) {
    let msg_type = frame.get("type").and_then(Value::as_str).unwrap_or("");
    let id = frame.get("id").and_then(Value::as_str).unwrap_or("");

    if msg_type == "next"
        && let Some(tx) = pending_mutations.lock().await.remove(id)
    {
        let payload = frame.get("payload").cloned().unwrap_or(Value::Null);
        if let Some(errs) = payload.get("errors").and_then(Value::as_array)
            && !errs.is_empty()
        {
            let _ = tx.send(Err(BbbError::GraphQl(errs[0].to_string())));
        } else {
            let _ = tx.send(Ok(payload));
        }
        return;
    }

    if msg_type == "error" {
        let err_preview = frame
            .get("payload")
            .map(ToString::to_string)
            .unwrap_or_else(|| "error".into());
        warn!(sub_id = id, error = %err_preview, "BBB GraphQL error frame");
        if let Some(tx) = pending_mutations.lock().await.remove(id) {
            let _ = tx.send(Err(BbbError::GraphQl(frame.to_string())));
            return;
        }
        // Schema compatibility fallbacks when older BBB 3.0.x rejects newer Hasura fields
        // (`livekitRooms` on BBB 3.0, or `voice.deafened` on BBB 3.0.0–3.0.5).
        let (send_v3_fallback, send_user_list_fallback, send_user_current_fallback) = {
            let mut s = shared.write().await;
            let lk = if s.livekit_v4_sub_id.as_deref() == Some(id) && !s.livekit_v3_fallback_sent {
                s.livekit_v3_fallback_sent = true;
                true
            } else {
                false
            };
            let ul = if s.user_list_sub_id.as_deref() == Some(id) && !s.user_list_no_deafened_sent {
                s.user_list_no_deafened_sent = true;
                true
            } else {
                false
            };
            let uc = if s.user_current_state_sub_id.as_deref() == Some(id)
                && !s.user_current_no_deafened_sent
            {
                s.user_current_no_deafened_sent = true;
                true
            } else {
                false
            };
            (lk, ul, uc)
        };
        if send_v3_fallback {
            debug!(
                "BBB 4.0 livekitRooms unavailable; trying BBB 3.0 livekit.livekitToken fallback"
            );
            let fallback_msg = json!({
                "id": Uuid::new_v4().to_string(),
                "type": "subscribe",
                "payload": {
                    "operationName": "userCurrentSubscription",
                    "query": "subscription userCurrentSubscription { user_current { livekit { livekitToken } } }",
                    "variables": {},
                    "extensions": {}
                }
            });
            out_frames.push(fallback_msg.to_string());
        }
        if send_user_list_fallback {
            debug!("BBB UserListSubscription rejected; retrying without voice.deafened");
            let new_id = Uuid::new_v4().to_string();
            shared.write().await.user_list_sub_id = Some(new_id.clone());
            out_frames.push(
                json!({
                    "id": new_id,
                    "type": "subscribe",
                    "payload": {
                        "operationName": "UserListSubscription",
                        "query": "subscription UserListSubscription { user(limit: 100, order_by: [{nameSortable: asc}]) { userId name role presenter pinned raiseHand reactionEmoji voice { joined listenOnly muted talking floor } cameras { streamId } } }",
                        "variables": {},
                        "extensions": {}
                    }
                })
                .to_string(),
            );
        }
        if send_user_current_fallback {
            debug!("BBB UserCurrentStateSubscription rejected; retrying without voice.deafened");
            let new_id = Uuid::new_v4().to_string();
            shared.write().await.user_current_state_sub_id = Some(new_id.clone());
            out_frames.push(
                json!({
                    "id": new_id,
                    "type": "subscribe",
                    "payload": {
                        "operationName": "UserCurrentStateSubscription",
                        "query": "subscription UserCurrentStateSubscription { user_current { userId pinned voice { joined listenOnly muted talking floor } } }",
                        "variables": {},
                        "extensions": {}
                    }
                })
                .to_string(),
            );
        }
        return;
    }

    if msg_type != "next" {
        return;
    }

    let Some(data) = frame.pointer("/payload/data") else {
        return;
    };

    // 1. `user_current` -> LiveKit tokens (BBB 4.0 `livekitRooms` / BBB 3.0 `livekit`) +
    //    Lobby / Connected / Denied + Moderator status + auto `userJoinMeeting`
    if let Some(arr) = data.get("user_current").and_then(Value::as_array)
        && let Some(u) = arr.first()
    {
        // 1a. Extract LiveKit credentials if present in this frame
        let mut livekit_updated = false;
        if let Some(rooms) = u.get("livekitRooms").and_then(Value::as_array) {
            let primary = rooms
                .iter()
                .find(|r| r.get("purpose").and_then(Value::as_str) == Some("primary"))
                .or_else(|| rooms.first());
            if let Some(room) = primary
                && let Some(tok) = room
                    .get("token")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                let room_name = room
                    .get("roomName")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let mut s = shared.write().await;
                s.server_version.mark_v4_from_livekit_rooms();
                if let Some(jwt_bridges) = BbbMediaBridges::from_livekit_jwt(tok)
                    && !s.media_bridges.uses_livekit()
                    && !s.media_bridges.uses_sfu()
                {
                    s.media_bridges = jwt_bridges;
                }
                if s.livekit_token.as_deref() != Some(tok) {
                    s.livekit_token = Some(tok.to_string());
                    s.livekit_room_name = room_name;
                    livekit_updated = true;
                }
            }
        } else if let Some(tok) = u
            .pointer("/livekit/livekitToken")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let mut s = shared.write().await;
            if let Some(jwt_bridges) = BbbMediaBridges::from_livekit_jwt(tok)
                && !s.media_bridges.uses_livekit()
                && !s.media_bridges.uses_sfu()
            {
                s.media_bridges = jwt_bridges;
            }
            if s.livekit_token.as_deref() != Some(tok) {
                s.livekit_token = Some(tok.to_string());
                livekit_updated = true;
            }
        }
        if livekit_updated {
            let (version, bridges, livekit_url) = {
                let s = shared.read().await;
                (
                    s.server_version.clone(),
                    s.media_bridges.clone(),
                    s.ws_livekit_url.clone(),
                )
            };
            info!(
                version = %version.label(),
                bridges = %bridges.summary(),
                livekit_url = ?livekit_url,
                "Received BigBlueButton LiveKit room token"
            );
            let _ = events_tx.send(BbbEvent::ServerInfo {
                version,
                bridges,
                livekit_url,
                livekit_ready: true,
            });
        }

        // 1b. Only drive meeting join/lobby state machine when core user fields are present
        let has_core_user_fields = u.get("userId").is_some()
            || u.get("guestStatus").is_some()
            || u.get("joined").is_some();
        if has_core_user_fields {
            let uid = u.get("userId").and_then(Value::as_str).map(str::to_string);
            let auth_tok = u
                .get("authToken")
                .and_then(Value::as_str)
                .map(str::to_string);
            let joined = u.get("joined").and_then(Value::as_bool).unwrap_or(true);
            let currently_in_meeting = u
                .get("currentlyInMeeting")
                .and_then(Value::as_bool)
                .unwrap_or(joined);
            let role = u.get("role").and_then(Value::as_str).unwrap_or("VIEWER");
            let guest_status = u
                .get("guestStatus")
                .and_then(Value::as_str)
                .unwrap_or("ALLOW");
            let logged_out = u.get("loggedOut").and_then(Value::as_bool).unwrap_or(false);

            if let Some(ref atok) = auth_tok
                && !joined
                && !guest_status.eq_ignore_ascii_case("WAIT")
                && !guest_status.eq_ignore_ascii_case("DENY")
            {
                let should_send_join = {
                    let mut s = shared.write().await;
                    if !s.join_sent {
                        s.join_sent = true;
                        true
                    } else {
                        false
                    }
                };
                if should_send_join {
                    info!("Sending BBB userJoinMeeting mutation with authToken");
                    let join_mut = json!({
                        "id": Uuid::new_v4().to_string(),
                        "type": "subscribe",
                        "payload": {
                            "operationName": "UserJoin",
                            "query": "mutation UserJoin($authToken: String!, $clientType: String!, $clientIsMobile: Boolean!) { userJoinMeeting(authToken: $authToken, clientType: $clientType, clientIsMobile: $clientIsMobile) }",
                            "variables": {
                                "authToken": atok,
                                "clientType": "HTML5",
                                "clientIsMobile": false
                            },
                            "extensions": {}
                        }
                    });
                    out_frames.push(join_mut.to_string());
                }
            }

            let new_state = if logged_out {
                BbbState::Left
            } else if guest_status.eq_ignore_ascii_case("WAIT") {
                BbbState::InLobby
            } else if guest_status.eq_ignore_ascii_case("DENY") {
                BbbState::Denied {
                    reason: "Denied by moderator in BigBlueButton waiting room".into(),
                }
            } else if joined || currently_in_meeting {
                BbbState::Connected
            } else {
                BbbState::Connecting
            };

            let (
                changed,
                should_subscribe_in_meeting,
                generation,
                role_update,
                client_session_uuid,
                self_priv_event,
                self_force_muted_event,
            ) = {
                let mut s = shared.write().await;
                if let Some(uid) = uid {
                    s.self_user_id = Some(uid);
                }
                if let Some(name) = u.get("name").and_then(Value::as_str)
                    && !name.trim().is_empty()
                {
                    s.self_display_name = Some(name.to_string());
                }
                if u.get("role").is_some() || u.get("isModerator").is_some() {
                    s.is_moderator = role.eq_ignore_ascii_case("MODERATOR")
                        || u.get("isModerator")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                }
                if let Some(pres) = u.get("presenter").and_then(Value::as_bool) {
                    s.is_presenter = pres;
                }
                let role_tuple = (s.is_moderator, s.is_presenter);
                let role_update = if (u.get("role").is_some()
                    || u.get("isModerator").is_some()
                    || u.get("presenter").is_some())
                    && s.last_self_role != Some(role_tuple)
                {
                    s.last_self_role = Some(role_tuple);
                    Some(role_tuple)
                } else {
                    None
                };
                // Drive local `self_voice_joined`, `self_camera_privileged` (`pinned || floor`),
                // and `SelfForceMuted` directly from `user_current` so rooms with >100 users or
                // locked BBB 4.0 `hideUserList` rooms never lose self state.
                let mut self_priv_event = None;
                let mut self_force_muted_event = None;
                if u.get("pinned").is_some() || u.get("voice").is_some() {
                    let voice_joined = u
                        .pointer("/voice/joined")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    s.self_voice_joined = voice_joined;
                    if voice_joined {
                        s.voice_joined_notify.notify_waiters();
                    }
                    let pinned = u.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                    let floor = u
                        .pointer("/voice/floor")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let privileged = pinned || floor;
                    if s.self_camera_privileged != privileged {
                        s.self_camera_privileged = privileged;
                        self_priv_event = Some(BbbEvent::SelfCameraPrivilegeUpdated {
                            privileged,
                            pinned,
                            floor,
                        });
                    }
                    if voice_joined {
                        let talking = u
                            .pointer("/voice/talking")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let audio_muted = if talking {
                            false
                        } else {
                            u.pointer("/voice/muted")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                                || u.pointer("/voice/deafened")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false)
                                || u.pointer("/voice/listenOnly")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false)
                        };
                        if let Some(prev_muted) = s.last_self_muted
                            && !prev_muted
                            && audio_muted
                        {
                            self_force_muted_event = Some(BbbEvent::SelfForceMuted(true));
                        }
                        s.last_self_muted = Some(audio_muted);
                    } else {
                        s.last_self_muted = None;
                    }
                }
                let sub_now = new_state == BbbState::Connected && !s.in_meeting_subscribed;
                if sub_now {
                    s.in_meeting_subscribed = true;
                    // Refresh `joined_at` upon lobby admission so reactions sent while waiting in
                    // the lobby are filtered as historical on initial `user_reaction` sync.
                    s.joined_at = Timestamp::now();
                }
                let ch = if u.get("joined").is_some()
                    || u.get("currentlyInMeeting").is_some()
                    || u.get("guestStatus").is_some()
                {
                    if s.state.as_ref() != Some(&new_state) {
                        s.state = Some(new_state.clone());
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                (
                    ch,
                    sub_now,
                    s.server_version.generation,
                    role_update,
                    s.client_session_uuid.clone(),
                    self_priv_event,
                    self_force_muted_event,
                )
            };
            if let Some((is_moderator, is_presenter)) = role_update {
                let _ = events_tx.send(BbbEvent::SelfRoleUpdated {
                    is_moderator,
                    is_presenter,
                });
            }
            if let Some(ev) = self_priv_event {
                let _ = events_tx.send(ev);
            }
            if let Some(ev) = self_force_muted_event {
                let _ = events_tx.send(ev);
            }
            if should_subscribe_in_meeting {
                // Emit official BBB 3.0/4.0 HTML5 post-join speech options + initial chat last-seen.
                out_frames.push(
                    json!({
                        "id": Uuid::new_v4().to_string(),
                        "type": "subscribe",
                        "payload": {
                            "operationName": "UserSetSpeechOptions",
                            "query": "mutation UserSetSpeechOptions($partialUtterances: Boolean!, $minUtteranceLength: Float!) { userSetSpeechOptions(partialUtterances: $partialUtterances, minUtteranceLength: $minUtteranceLength) }",
                            "variables": {
                                "partialUtterances": true,
                                "minUtteranceLength": 1
                            },
                            "extensions": {}
                        }
                    })
                    .to_string(),
                );
                out_frames.push(
                    json!({
                        "id": Uuid::new_v4().to_string(),
                        "type": "subscribe",
                        "payload": {
                            "operationName": "UpdateChatLastSeen",
                            "query": "mutation UpdateChatLastSeen($chatId: String, $lastSeenAt: String) { chatSetLastSeen(chatId: $chatId, lastSeenAt: $lastSeenAt) }",
                            "variables": {
                                "chatId": "MAIN-PUBLIC-GROUP-CHAT",
                                "lastSeenAt": format_rfc3339_millis(Timestamp::now()),
                            },
                            "extensions": {}
                        }
                    })
                    .to_string(),
                );
                for (op_name, query, vars) in [
                    (
                        "ConnStatusWithTraceLog",
                        "subscription ConnStatusWithTraceLog($clientSessionUUID: String!) { user_connectionStatus(where: { clientSessionUUID: { _eq: $clientSessionUUID } }) { meetingId userId sessionToken connectionAliveAt traceLog networkRttInMs applicationRttInMs } }",
                        json!({ "clientSessionUUID": client_session_uuid }),
                    ),
                    (
                        "UserListSubscription",
                        "subscription UserListSubscription { user(limit: 100, order_by: [{nameSortable: asc}]) { userId name role presenter pinned raiseHand reactionEmoji voice { joined listenOnly deafened muted talking floor } cameras { streamId } } }",
                        json!({}),
                    ),
                    (
                        "UserCurrentStateSubscription",
                        "subscription UserCurrentStateSubscription { user_current { userId pinned voice { joined listenOnly deafened muted talking floor } } }",
                        json!({}),
                    ),
                    (
                        "UserReactionSubscription",
                        "subscription UserReactionSubscription { user_reaction(order_by: [{createdAt: desc}], limit: 25) { userId reactionEmoji createdAt user { name } } }",
                        json!({}),
                    ),
                    (
                        "chatMessages",
                        "subscription chatMessages($limit: Int!, $offset: Int!) { chat_message_public(limit: $limit, offset: $offset, order_by: [{createdAt: desc}]) { messageId message messageType messageMetadata senderId senderName createdAt user { userId name } } }",
                        json!({ "limit": 200, "offset": 0 }),
                    ),
                    (
                        "PrivateChatsSubscription",
                        "subscription PrivateChatsSubscription { chat(where: { public: { _eq: false } }) { chatId participant { userId name } } }",
                        json!({}),
                    ),
                    (
                        "PrivateChatMessagesSubscription",
                        "subscription PrivateChatMessagesSubscription { chat_message_private(limit: 200, order_by: [{createdAt: desc}]) { messageId chatId message senderId senderName createdAt user { userId name } } }",
                        json!({}),
                    ),
                    (
                        "IsTyping",
                        "subscription IsTyping { user_typing_public(order_by: {startedTypingAt: asc}, limit: 4) { chatId userId user { name } } }",
                        json!({}),
                    ),
                    (
                        "CurrentPresentationPagesSubscription",
                        "subscription CurrentPresentationPagesSubscription { pres_page_curr { pageId presentationId presentationName num totalPages svgUrl: urlsJson(path: \"$.svg\") width height } }",
                        json!({}),
                    ),
                    (
                        "CurrentPageAnnotationsQuery",
                        "subscription CurrentPageAnnotationsQuery { pres_annotation_curr { annotationId annotationInfo } }",
                        json!({}),
                    ),
                    (
                        "CurrentPageAnnotationsStream",
                        "subscription CurrentPageAnnotationsStream($updatedAt: timestamptz!) { pres_annotation_history_curr_stream(batch_size: 1000, cursor: {initial_value: {updatedAt: $updatedAt}, ordering: ASC}) { annotationId annotationInfo pageId } }",
                        json!({ "updatedAt": "1970-01-01T00:00:00Z" }),
                    ),
                    (
                        "getBreakouts",
                        "subscription getBreakouts { breakoutRoom(order_by: {sequence: asc}) { breakoutRoomMeetingId shortName sequence joinURL isUserCurrentlyInRoom participants(order_by: {userId: asc}) { userId user { name } } } }",
                        json!({}),
                    ),
                    (
                        "MeetingSubscription",
                        "subscription MeetingSubscription { meeting { meetingId voiceSettings { voiceConf } audioBridge cameraBridge screenShareBridge breakoutRoomsCommonProperties { durationInSeconds freeJoin startedAt } } }",
                        json!({}),
                    ),
                    (
                        "Screenshare",
                        "subscription Screenshare { screenshare { contentType hasAudio screenshareConf screenshareId startedAt stoppedAt stream vidHeight vidWidth voiceConf } }",
                        json!({}),
                    ),
                    (
                        "MeetingClientSettings",
                        "query MeetingClientSettings { meeting_clientSettings { clientSettingsJson } }",
                        json!({}),
                    ),
                    (
                        "PollSubscription",
                        "subscription PollSubscription { poll(order_by: {createdAt: desc}, limit: 1) { pollId questionText multipleResponses ended published options(order_by: {optionId: asc}) { optionId optionDesc } responses(order_by: {optionId: asc}) { optionDesc optionResponsesCount } } }",
                        json!({}),
                    ),
                    (
                        "UserCameraSubscription",
                        "subscription UserCameraSubscription { user_camera { streamId userId user { name } } }",
                        json!({}),
                    ),
                ] {
                    let sub_id = Uuid::new_v4().to_string();
                    if op_name == "UserListSubscription" {
                        let mut st = shared.write().await;
                        st.user_list_sub_id = Some(sub_id.clone());
                        st.user_list_no_deafened_sent = false;
                    } else if op_name == "UserCurrentStateSubscription" {
                        let mut st = shared.write().await;
                        st.user_current_state_sub_id = Some(sub_id.clone());
                        st.user_current_no_deafened_sent = false;
                    }
                    let msg = json!({
                        "id": sub_id,
                        "type": "subscribe",
                        "payload": {
                            "operationName": op_name,
                            "query": query,
                            "variables": vars,
                            "extensions": {}
                        }
                    });
                    out_frames.push(msg.to_string());
                }

                // Subscribe to version-appropriate LiveKit token field (with V4->V3 auto-fallback on error)
                let lk_sub_id = Uuid::new_v4().to_string();
                let lk_query = if generation == BbbGeneration::V3 {
                    "subscription userCurrentSubscription { user_current { livekit { livekitToken } } }"
                } else {
                    shared.write().await.livekit_v4_sub_id = Some(lk_sub_id.clone());
                    "subscription userCurrentSubscription { user_current { livekitRooms(order_by: {roomName: asc}) { roomName purpose token } } }"
                };
                let lk_msg = json!({
                    "id": lk_sub_id,
                    "type": "subscribe",
                    "payload": {
                        "operationName": "userCurrentSubscription",
                        "query": lk_query,
                        "variables": {},
                        "extensions": {}
                    }
                });
                out_frames.push(lk_msg.to_string());
            }
            if changed {
                let _ = events_tx.send(BbbEvent::StateChanged(new_state));
            }
        }
    }

    // 1b. `user_connectionStatus` -> compute real Akka->PG->Hasura `applicationRttInMs` from `traceLog`
    if let Some(statuses) = data.get("user_connectionStatus").and_then(Value::as_array) {
        for st in statuses {
            if let Some(trace) = st.get("traceLog").and_then(Value::as_str)
                && let Some(app_rtt) = parse_tracelog_app_rtt_ms(trace, Timestamp::now())
            {
                shared.write().await.last_app_rtt_ms = Some(app_rtt);
            }
        }
    }

    // 2. `user` -> Participant roster diff
    if let Some(users) = data.get("user").and_then(Value::as_array) {
        let mut new_map = HashMap::new();
        let mut self_voice_joined_opt: Option<bool> = None;
        let mut self_priv_opt: Option<(bool, bool)> = None;
        let current_self_uid = shared.read().await.self_user_id.clone();
        for u in users {
            let Some(uid) = u.get("userId").and_then(Value::as_str) else {
                continue;
            };
            if current_self_uid.as_deref() == Some(uid) {
                self_voice_joined_opt = Some(
                    u.pointer("/voice/joined")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                );
                let pinned = u.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                let floor = u
                    .pointer("/voice/floor")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self_priv_opt = Some((pinned, floor));
            }
            let name = u.get("name").and_then(Value::as_str).unwrap_or("Guest");
            let role_str = u.get("role").and_then(Value::as_str).unwrap_or("VIEWER");
            let presenter = u.get("presenter").and_then(Value::as_bool).unwrap_or(false);
            let role = if role_str.eq_ignore_ascii_case("MODERATOR") {
                BbbRole::Moderator
            } else if presenter {
                BbbRole::Presenter
            } else {
                BbbRole::Viewer
            };
            let talking = u
                .pointer("/voice/talking")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let voice_joined = u
                .pointer("/voice/joined")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // Match official BBB 3.0/4.0 HTML5 behavior:
            // - Actively talking overrides any stale muted flag.
            // - Participants who have NOT joined voice (`voice == null` / `joined == false`, e.g.
            //   webcam-only participants) do not have a muted microphone icon.
            // - Voice-joined participants show muted when `muted`, `deafened`, or `listenOnly`.
            let audio_muted = if talking || !voice_joined {
                false
            } else {
                u.pointer("/voice/muted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || u.pointer("/voice/deafened")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    || u.pointer("/voice/listenOnly")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
            };
            let video_active = u
                .get("cameras")
                .and_then(Value::as_array)
                .is_some_and(|c| !c.is_empty());
            let hand_raised = u.get("raiseHand").and_then(Value::as_bool).unwrap_or(false);
            let reaction_emoji = u
                .get("reactionEmoji")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
                .map(str::to_string);
            new_map.insert(
                uid.to_string(),
                BbbParticipant {
                    id: uid.to_string(),
                    display_name: name.to_string(),
                    role,
                    audio_muted,
                    talking,
                    video_active,
                    hand_raised,
                    reaction_emoji,
                },
            );
        }

        let mut events_to_send = Vec::new();
        {
            let mut s = shared.write().await;
            if let Some(joined) = self_voice_joined_opt {
                s.self_voice_joined = joined;
                if joined {
                    s.voice_joined_notify.notify_waiters();
                }
            }
            if let Some((pinned, floor)) = self_priv_opt {
                let privileged = pinned || floor;
                if s.self_camera_privileged != privileged {
                    s.self_camera_privileged = privileged;
                    events_to_send.push(BbbEvent::SelfCameraPrivilegeUpdated {
                        privileged,
                        pinned,
                        floor,
                    });
                }
            }
            let self_uid = s.self_user_id.clone();
            let collect_remote_speakers = |map: &HashMap<String, BbbParticipant>| -> Vec<String> {
                let mut names: Vec<String> = map
                    .iter()
                    .filter(|(uid, p)| p.talking && self_uid.as_deref() != Some(uid.as_str()))
                    .map(|(_, p)| p.display_name.clone())
                    .collect();
                names.sort();
                names
            };
            let prev_speakers = collect_remote_speakers(&s.participants);
            let new_speakers = collect_remote_speakers(&new_map);
            for old_id in s.participants.keys() {
                if !new_map.contains_key(old_id) {
                    events_to_send.push(BbbEvent::ParticipantLeft { id: old_id.clone() });
                }
            }
            for (uid, p) in &new_map {
                if self_uid.as_deref() == Some(uid.as_str()) {
                    if self_voice_joined_opt.unwrap_or(s.self_voice_joined) {
                        if let Some(prev_muted) = s.last_self_muted
                            && !prev_muted
                            && p.audio_muted
                        {
                            events_to_send.push(BbbEvent::SelfForceMuted(true));
                        }
                        s.last_self_muted = Some(p.audio_muted);
                    } else {
                        s.last_self_muted = None;
                    }
                }
                match s.participants.get(uid) {
                    None => {
                        events_to_send.push(BbbEvent::ParticipantJoined(p.clone()));
                        // Only fall back to `user.reactionEmoji` after initial roster hydration
                        // so pre-existing historical reactions on already-present users never fire
                        // spurious toasts if `user` arrives before `user_reaction`.
                        if s.roster_initialized
                            && !s.reactions_stream_active
                            && let Some(ref emoji) = p.reaction_emoji
                        {
                            events_to_send.push(BbbEvent::ReactionReceived {
                                participant_id: p.id.clone(),
                                participant_name: p.display_name.clone(),
                                emoji: emoji.clone(),
                            });
                        }
                    }
                    Some(prev) if prev != p => {
                        if !s.reactions_stream_active
                            && p.reaction_emoji.is_some()
                            && p.reaction_emoji != prev.reaction_emoji
                            && let Some(ref emoji) = p.reaction_emoji
                        {
                            events_to_send.push(BbbEvent::ReactionReceived {
                                participant_id: p.id.clone(),
                                participant_name: p.display_name.clone(),
                                emoji: emoji.clone(),
                            });
                        }
                        events_to_send.push(BbbEvent::ParticipantUpdated(p.clone()));
                    }
                    _ => {}
                }
            }
            if prev_speakers != new_speakers {
                events_to_send.push(BbbEvent::ActiveSpeakersChanged(
                    new_speakers.into_iter().map(|name| (name, 0.85)).collect(),
                ));
            }
            s.roster_initialized = true;
            s.participants = new_map;
        }
        for ev in events_to_send {
            let _ = events_tx.send(ev);
        }
    }

    // 2b–4. `user_reaction`, `chat_message_public`, `chat`, `chat_message_private`, `user_typing_public`
    let chat_and_reaction_events = {
        let mut s = shared.write().await;
        super::graphql_chat::reduce_chat_and_reactions(data, &mut s, Timestamp::now())
    };
    for ev in chat_and_reaction_events {
        let _ = events_tx.send(ev);
    }

    super::graphql_room::handle_room_media_data(id, data, events_tx, shared, http, origin).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::types::SharedBbbState;

    fn next_frame(data: Value) -> Value {
        json!({
            "id": "sub1",
            "type": "next",
            "payload": { "data": data }
        })
    }

    #[tokio::test]
    async fn self_force_muted_requires_joined_voice_and_preserves_self_user_id() {
        let (events_tx, mut events_rx) = broadcast::channel(32);
        let shared = Arc::new(RwLock::new(SharedBbbState::default()));
        let pending: PendingMutations = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let http = Client::new();
        let mut out_frames = Vec::new();

        // 1. Initial user_current with userId and voice not yet joined (muted=false then muted=true)
        // must set self_user_id and NEVER emit SelfForceMuted before voice is joined.
        let f1 = next_frame(json!({
            "user_current": [{
                "userId": "w_self_1",
                "joined": true,
                "voice": { "joined": false, "muted": false, "talking": false }
            }]
        }));
        handle_graphql_frame(
            &f1,
            &events_tx,
            &shared,
            &pending,
            &http,
            "https://bbb.example.test",
            &mut out_frames,
        )
        .await;
        assert_eq!(
            shared.read().await.self_user_id.as_deref(),
            Some("w_self_1")
        );

        let f2 = next_frame(json!({
            "user_current": [{
                "joined": true,
                "voice": { "joined": false, "muted": true, "talking": false }
            }]
        }));
        handle_graphql_frame(
            &f2,
            &events_tx,
            &shared,
            &pending,
            &http,
            "https://bbb.example.test",
            &mut out_frames,
        )
        .await;
        // Missing userId in partial payload must not wipe self_user_id
        assert_eq!(
            shared.read().await.self_user_id.as_deref(),
            Some("w_self_1")
        );
        while let Ok(ev) = events_rx.try_recv() {
            assert!(
                !matches!(ev, BbbEvent::SelfForceMuted(_)),
                "unexpected SelfForceMuted before voice_joined: {ev:?}"
            );
        }

        // 2. Join voice unmuted -> then muted while joined MUST emit SelfForceMuted(true).
        let f3 = next_frame(json!({
            "user_current": [{
                "joined": true,
                "voice": { "joined": true, "muted": false, "talking": false }
            }]
        }));
        handle_graphql_frame(
            &f3,
            &events_tx,
            &shared,
            &pending,
            &http,
            "https://bbb.example.test",
            &mut out_frames,
        )
        .await;
        let f4 = next_frame(json!({
            "user_current": [{
                "joined": true,
                "voice": { "joined": true, "muted": true, "talking": false }
            }]
        }));
        handle_graphql_frame(
            &f4,
            &events_tx,
            &shared,
            &pending,
            &http,
            "https://bbb.example.test",
            &mut out_frames,
        )
        .await;
        let mut saw_force_muted = false;
        while let Ok(ev) = events_rx.try_recv() {
            if matches!(ev, BbbEvent::SelfForceMuted(true)) {
                saw_force_muted = true;
            }
        }
        assert!(
            saw_force_muted,
            "expected SelfForceMuted(true) on joined unmuted->muted transition"
        );
    }
}
