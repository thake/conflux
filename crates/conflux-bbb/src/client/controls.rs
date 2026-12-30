use super::*;

impl BbbClient {
    pub(super) async fn execute_mutation(&self, query: &str, variables: Value) -> Result<Value> {
        let (ws_tx, pending_map) = {
            let guard = self.conn.lock().await;
            let Some(c) = guard.as_ref() else {
                return Err(BbbError::NotConnected);
            };
            (c.ws_tx.clone(), Arc::clone(&c.pending_mutations))
        };
        let id = format!("mut-{}", Uuid::new_v4());
        let (tx, rx) = oneshot::channel();
        pending_map.lock().await.insert(id.clone(), tx);

        let op_name = query
            .trim_start()
            .strip_prefix("mutation ")
            .or_else(|| query.trim_start().strip_prefix("query "))
            .and_then(|rest| rest.split(['(', '{', ' ']).next())
            .filter(|s| !s.is_empty());
        let mut inner = json!({
            "query": query,
            "variables": variables,
            "extensions": {},
        });
        if let Some(name) = op_name {
            inner["operationName"] = json!(name);
        }
        let payload = json!({
            "id": id,
            "type": "subscribe",
            "payload": inner,
        });
        if ws_tx.send(payload.to_string()).await.is_err() {
            pending_map.lock().await.remove(&id);
            return Err(BbbError::NotConnected);
        }

        match tokio::time::timeout(std::time::Duration::from_secs(10), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                pending_map.lock().await.remove(&id);
                Err(BbbError::GraphQl("GraphQL mutation channel closed".into()))
            }
            Err(_) => {
                pending_map.lock().await.remove(&id);
                Err(BbbError::GraphQl("GraphQL mutation timed out".into()))
            }
        }
    }

    pub async fn send_chat(&self, text: &str) -> Result<()> {
        self.execute_mutation(
            "mutation ChatSendMessage($chatId: String!, $chatMessageInMarkdownFormat: String!) { chatSendMessage(chatId: $chatId, chatMessageInMarkdownFormat: $chatMessageInMarkdownFormat) }",
            json!({
                "chatId": "MAIN-PUBLIC-GROUP-CHAT",
                "chatMessageInMarkdownFormat": text,
            }),
        )
        .await?;
        Ok(())
    }

    /// Creates (if needed) a BBB 3.0/4.0 private 1:1 chat with `recipient_user_id` and sends `text`.
    pub async fn send_private_chat(&self, recipient_user_id: &str, text: &str) -> Result<()> {
        let mut chat_id = self
            .shared
            .read()
            .await
            .private_chats_by_user
            .get(recipient_user_id)
            .cloned();
        if chat_id.is_none() {
            let _ = self
                .execute_mutation(
                    "mutation ChatCreateWithUser($userId: String!) { chatCreateWithUser(userId: $userId) }",
                    json!({ "userId": recipient_user_id }),
                )
                .await?;
            // Wait briefly for Hasura `chat` subscription to populate the new private `chatId`.
            for _ in 0..20 {
                if let Some(id) = self
                    .shared
                    .read()
                    .await
                    .private_chats_by_user
                    .get(recipient_user_id)
                    .cloned()
                {
                    chat_id = Some(id);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        let Some(cid) = chat_id else {
            return Err(BbbError::GraphQl(format!(
                "Private chat with user '{recipient_user_id}' was not created by server"
            )));
        };
        self.execute_mutation(
            "mutation ChatSendMessage($chatId: String!, $chatMessageInMarkdownFormat: String!) { chatSendMessage(chatId: $chatId, chatMessageInMarkdownFormat: $chatMessageInMarkdownFormat) }",
            json!({
                "chatId": cid,
                "chatMessageInMarkdownFormat": text,
            }),
        )
        .await?;
        Ok(())
    }

    /// Sets a quick reaction emoji (`👍`, `👏`, `❤️`, etc., or `"none"` to clear) via BBB GraphQL.
    pub async fn send_reaction(&self, emoji: &str) -> Result<()> {
        let val = if emoji.trim().is_empty() {
            "none"
        } else {
            emoji.trim()
        };
        self.execute_mutation(
            "mutation UserSetReactionEmoji($reactionEmoji: String!) { userSetReactionEmoji(reactionEmoji: $reactionEmoji) }",
            json!({ "reactionEmoji": val }),
        )
        .await?;
        Ok(())
    }

    /// Moderator action: mute or unmute another participant's microphone.
    pub async fn mute_participant(&self, user_id: &str, muted: bool) -> Result<()> {
        self.execute_mutation(
            "mutation UserSetMuted($userId: String!, $muted: Boolean!) { userSetMuted(userId: $userId, muted: $muted) }",
            json!({ "userId": user_id, "muted": muted }),
        )
        .await?;
        Ok(())
    }

    /// Moderator action: mute all participants in the meeting (optionally sparing the presenter).
    pub async fn mute_all(&self, except_presenter: bool) -> Result<()> {
        self.execute_mutation(
            "mutation MeetingSetMuted($muted: Boolean!, $exceptPresenter: Boolean!) { meetingSetMuted(muted: $muted, exceptPresenter: $exceptPresenter) }",
            json!({ "muted": true, "exceptPresenter": except_presenter }),
        )
        .await?;
        Ok(())
    }

    /// Moderator action: admit (`ALLOW`) or deny (`DENY`) a waiting-room guest user.
    pub async fn admit_guest(&self, user_id: &str, allow: bool) -> Result<()> {
        let status = if allow { "ALLOW" } else { "DENY" };
        self.execute_mutation(
            "mutation GuestUsersSubmitApprovalStatus($guests: [GuestUserApprovalStatus]!) { guestUsersSubmitApprovalStatus(guests: $guests) }",
            json!({ "guests": [{ "guest": user_id, "status": status }] }),
        )
        .await?;
        Ok(())
    }

    /// Moderator action: remove a participant from the meeting.
    pub async fn kick_participant(&self, user_id: &str, ban_user: bool) -> Result<()> {
        self.execute_mutation(
            "mutation UserEjectFromMeeting($userId: String!, $banUser: Boolean!) { userEjectFromMeeting(userId: $userId, banUser: $banUser) }",
            json!({ "userId": user_id, "banUser": ban_user }),
        )
        .await?;
        Ok(())
    }

    /// Presenter action: submits a whiteboard `tldraw` v2 annotation onto `page_id`.
    pub async fn submit_whiteboard_annotation(
        &self,
        page_id: &str,
        shape: &BbbWhiteboardShape,
    ) -> Result<()> {
        let (sw, sh, resolved_page_id, self_uid, is_mod) = {
            let s = self.shared.read().await;
            let slide = s.current_slide.as_ref();
            let pid = if !page_id.is_empty() {
                page_id.to_string()
            } else {
                slide.map(|sl| sl.page_id.clone()).unwrap_or_default()
            };
            let w = slide.map(|sl| sl.width).unwrap_or(1280.0);
            let h = slide.map(|sl| sl.height).unwrap_or(720.0);
            (
                w,
                h,
                pid,
                s.self_user_id.clone().unwrap_or_default(),
                s.is_moderator,
            )
        };
        if resolved_page_id.is_empty() {
            return Err(BbbError::GraphQl(
                "No active presentation pageId for whiteboard drawing".into(),
            ));
        }
        let ann_id = if shape.id.starts_with("shape:") {
            shape.id.clone()
        } else {
            format!("shape:{}", shape.id)
        };
        let mut info = encode_tldraw_annotation(shape, sw, sh);
        if let Some(obj) = info.as_object_mut() {
            obj.insert("isModerator".into(), json!(is_mod));
        }
        self.execute_mutation(
            "mutation PresAnnotationSubmit($pageId: String!, $annotations: json!) { presAnnotationSubmit(pageId: $pageId, annotations: $annotations) }",
            json!({
                "pageId": resolved_page_id,
                "annotations": [{
                    "id": ann_id,
                    "annotationInfo": info,
                    "wbId": resolved_page_id,
                    "userId": self_uid,
                }],
            }),
        )
        .await?;
        Ok(())
    }

    /// Presenter action: deletes whiteboard annotations from `page_id`.
    pub async fn delete_whiteboard_annotations(
        &self,
        page_id: &str,
        annotation_ids: Vec<String>,
    ) -> Result<()> {
        let resolved_page_id = if !page_id.is_empty() {
            page_id.to_string()
        } else {
            self.shared
                .read()
                .await
                .current_slide
                .as_ref()
                .map(|sl| sl.page_id.clone())
                .unwrap_or_default()
        };
        if resolved_page_id.is_empty() || annotation_ids.is_empty() {
            return Ok(());
        }
        self.execute_mutation(
            "mutation PresAnnotationDelete($pageId: String!, $annotationsIds: [String!]!) { presAnnotationDelete(pageId: $pageId, annotationsIds: $annotationsIds) }",
            json!({
                "pageId": resolved_page_id,
                "annotationsIds": annotation_ids,
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn send_typing(&self) -> Result<()> {
        self.execute_mutation(
            "mutation ChatSetTyping($chatId: String) { chatSetTyping(chatId: $chatId) }",
            json!({ "chatId": "MAIN-PUBLIC-GROUP-CHAT" }),
        )
        .await?;
        Ok(())
    }

    pub async fn set_raise_hand(&self, raised: bool) -> Result<()> {
        let user_id = self.shared.read().await.self_user_id.clone();
        self.execute_mutation(
            "mutation UserSetRaiseHand($raiseHand: Boolean!, $userId: String) { userSetRaiseHand(raiseHand: $raiseHand, userId: $userId) }",
            json!({
                "raiseHand": raised,
                "userId": user_id,
            }),
        )
        .await?;
        Ok(())
    }

    /// Mutes or unmutes the local user's voice state in BBB 3.0/4.0 GraphQL (`userSetMuted`).
    /// Deduplicates against the last acknowledged local voice mute state to avoid redundant no-op mutations.
    pub async fn set_audio_muted(&self, muted: bool) -> Result<()> {
        {
            let mut s = self.shared.write().await;
            if s.last_self_muted == Some(muted) {
                return Ok(());
            }
            s.last_self_muted = Some(muted);
        }
        let res = self
            .execute_mutation(
                "mutation UserSetMuted($muted: Boolean!) { userSetMuted(muted: $muted) }",
                json!({ "muted": muted }),
            )
            .await;
        if res.is_err() {
            // Roll back optimistic cache so a subsequent retry is not suppressed.
            self.shared.write().await.last_self_muted = None;
        }
        res?;
        Ok(())
    }

    /// Notifies BBB 3.0/4.0 GraphQL whether the user is using a listen-only audio input device
    /// (`userSetListenOnlyInput`), matching the official BBB HTML5 audio lifecycle.
    pub async fn set_listen_only_input(&self, listen_only_input: bool) -> Result<()> {
        if !listen_only_input {
            // Classic BBB 3.0 FreeSWITCH fullaudio joins unmuted (`muted: false`); seed
            // `last_self_muted` so an immediate UI mic sync does not emit a redundant
            // `userSetMuted(false)`. On LiveKit, voice joins `muted: true` until unmuted.
            let mut s = self.shared.write().await;
            if s.last_self_muted.is_none() && !s.media_bridges.uses_livekit() {
                s.last_self_muted = Some(false);
            }
        }
        self.execute_mutation(
            "mutation UserSetListenOnlyInput($listenOnlyInputDevice: Boolean!) { userSetListenOnlyInput(listenOnlyInputDevice: $listenOnlyInputDevice) }",
            json!({ "listenOnlyInputDevice": listen_only_input }),
        )
        .await?;
        Ok(())
    }

    /// Waits up to `timeout` until BigBlueButton's GraphQL `user.voice.joined` reports `true`
    /// for the local user (preventing startup `userSetMuted` races before voice conf join).
    pub async fn wait_for_voice_joined(&self, timeout: std::time::Duration) -> bool {
        let notify = {
            let s = self.shared.read().await;
            if s.self_voice_joined {
                return true;
            }
            Arc::clone(&s.voice_joined_notify)
        };
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.shared.read().await.self_voice_joined {
                return true;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let _ = tokio::time::timeout(remaining, notify.notified()).await;
        }
    }

    /// Performs the LiveKit JS SDK's non-fatal pre-connect `HEAD /livekit` reachability check
    /// using the BBB browser HTTP client.
    pub async fn probe_livekit_http(&self) {
        let (origin, ws_lk_url) = {
            let s = self.shared.read().await;
            (s.origin.clone(), s.ws_livekit_url.clone())
        };
        let target = ws_lk_url
            .as_deref()
            .map(|u| {
                u.trim_end_matches("/rtc")
                    .trim_end_matches('/')
                    .replacen("wss://", "https://", 1)
                    .replacen("ws://", "http://", 1)
            })
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .unwrap_or_else(|| format!("{}/livekit", origin.trim_end_matches('/')));
        let referer = format!("{}/html5client/", origin.trim_end_matches('/'));
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.http
                .head(&target)
                .header("Referer", &referer)
                .header("Sec-Fetch-Site", "same-origin")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .send(),
        )
        .await;
    }

    /// Announces a published camera or screenshare LiveKit/SFU stream to BBB 3.0/4.0 GraphQL.
    pub async fn camera_broadcast_start(
        &self,
        stream: &str,
        content_type: &str,
        has_audio: bool,
    ) -> Result<()> {
        self.execute_mutation(
            "mutation CameraBroadcastStart($stream: String!, $contentType: String!, $hasAudio: Boolean!) { cameraBroadcastStart(stream: $stream, contentType: $contentType, hasAudio: $hasAudio) }",
            json!({
                "stream": stream,
                "contentType": content_type,
                "hasAudio": has_audio,
            }),
        )
        .await?;
        Ok(())
    }

    /// Stops a previously announced camera or screenshare stream in BBB 3.0/4.0 GraphQL.
    pub async fn camera_broadcast_stop(&self, stream: &str) -> Result<()> {
        self.execute_mutation(
            "mutation CameraBroadcastStop($stream: String!) { cameraBroadcastStop(stream: $stream) }",
            json!({ "stream": stream }),
        )
        .await?;
        Ok(())
    }

    /// Returns `(ws_sfu_url, session_token)` once joined, for connecting [`crate::BbbSfuClient`].
    pub async fn sfu_connection_info(&self) -> Result<(String, String)> {
        let s = self.shared.read().await;
        match (&s.ws_sfu_url, &s.session_token) {
            (Some(u), Some(t)) => Ok((u.clone(), t.clone())),
            _ => Err(BbbError::NotConnected),
        }
    }

    pub async fn sfu_cookie(&self) -> Option<String> {
        self.shared.read().await.ws_cookie.clone()
    }

    /// Queries BigBlueButton's `/bigbluebutton/api/stuns?sessionToken=...` endpoint to obtain
    /// server-configured STUN URLs and TURN `(url, username, password)` relay credentials for
    /// NAT and corporate firewall traversal.
    pub async fn fetch_ice_servers(&self) -> (Vec<String>, Vec<(String, String, String)>) {
        let (ws_sfu_url, token) = {
            let s = self.shared.read().await;
            match (&s.ws_sfu_url, &s.session_token) {
                (Some(u), Some(t)) => (u.clone(), t.clone()),
                _ => return (Vec::new(), Vec::new()),
            }
        };
        let Some(origin) = conflux_common::derive_http_origin(&ws_sfu_url) else {
            return (Vec::new(), Vec::new());
        };
        let stuns_url = format!("{origin}/bigbluebutton/api/stuns?sessionToken={token}");
        let html5_referer = format!("{origin}/html5client/");
        let Ok(Ok(resp)) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.http
                .get(&stuns_url)
                .header("Referer", &html5_referer)
                .header("Sec-Fetch-Site", "same-origin")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .send(),
        )
        .await
        else {
            return (Vec::new(), Vec::new());
        };
        if !resp.status().is_success() {
            return (Vec::new(), Vec::new());
        }
        let Ok(val) = resp.json::<Value>().await else {
            return (Vec::new(), Vec::new());
        };
        let mut stuns = Vec::new();
        if let Some(arr) = val.get("stunServers").and_then(Value::as_array) {
            for item in arr {
                if let Some(url) = item.get("url").and_then(Value::as_str)
                    && !url.trim().is_empty()
                {
                    stuns.push(url.trim().to_string());
                } else if let Some(url) = item.as_str()
                    && !url.trim().is_empty()
                {
                    stuns.push(url.trim().to_string());
                }
            }
        }
        let mut turns = Vec::new();
        if let Some(arr) = val.get("turnServers").and_then(Value::as_array) {
            for item in arr {
                let url = item.get("url").and_then(Value::as_str).unwrap_or("");
                let user = item.get("username").and_then(Value::as_str).unwrap_or("");
                let pass = item
                    .get("password")
                    .or_else(|| item.get("credential"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !url.is_empty() && !user.is_empty() && !pass.is_empty() {
                    turns.push((url.to_string(), user.to_string(), pass.to_string()));
                }
            }
        }
        (stuns, turns)
    }

    /// Fetches BBB's STUN/TURN servers and returns only the TURN `(url, username, password)` tuples.
    pub async fn fetch_turn_servers(&self) -> Vec<(String, String, String)> {
        self.fetch_ice_servers().await.1
    }

    /// Returns the detected BigBlueButton server version (3.0, 4.0+, etc.).
    pub async fn server_version(&self) -> BbbServerVersion {
        self.shared.read().await.server_version.clone()
    }

    /// Returns the active media bridges (`LiveKit` vs `bbb-webrtc-sfu`) for this meeting.
    pub async fn media_bridges(&self) -> BbbMediaBridges {
        self.shared.read().await.media_bridges.clone()
    }

    /// Returns `(ws_livekit_url, jwt_token, room_name)` once LiveKit credentials have been
    /// received from BBB 3.0 (`user_current.livekit.livekitToken`) or BBB 4.0 (`user_current.livekitRooms`).
    pub async fn livekit_connection_info(&self) -> Result<(String, String, Option<String>)> {
        let s = self.shared.read().await;
        match (&s.ws_livekit_url, &s.livekit_token) {
            (Some(url), Some(token)) => {
                Ok((url.clone(), token.clone(), s.livekit_room_name.clone()))
            }
            _ => Err(BbbError::GraphQl(
                "LiveKit credentials not yet available for this BigBlueButton session".into(),
            )),
        }
    }

    pub async fn list_breakout_rooms(&self) -> Result<Vec<BbbBreakoutRoom>> {
        Ok(self.shared.read().await.breakout_rooms.clone())
    }

    pub async fn create_breakout_rooms(&self, req: BbbCreateBreakoutRoomsRequest) -> Result<()> {
        let (is_v4, current_pres_id) = {
            let s = self.shared.read().await;
            (
                s.server_version.generation == BbbGeneration::V4,
                s.current_slide
                    .as_ref()
                    .map(|sl| sl.presentation_id.clone())
                    .unwrap_or_default(),
            )
        };
        let rooms: Vec<Value> = (1..=req.room_count.max(1))
            .map(|seq| {
                let custom_name = req
                    .room_names
                    .get((seq - 1) as usize)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                let short_name = custom_name
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Room {seq}"));
                let users: Vec<String> = req
                    .assignments
                    .iter()
                    .filter(|(s, _)| *s == seq)
                    .map(|(_, uid)| uid.clone())
                    .collect();
                json!({
                    "name": short_name,
                    "shortName": short_name,
                    "sequence": seq,
                    "isDefaultName": custom_name.is_none(),
                    "freeJoin": req.free_join,
                    "users": users,
                    "captureNotesFilename": format!("Room_{seq}_Notes"),
                    "captureSlidesFilename": format!("Room_{seq}_Slides"),
                    "allPages": false,
                    "presId": current_pres_id,
                })
            })
            .collect();

        // BBB 3.0/4.0's `MeetingActor` closes breakout rooms immediately when `durationInSeconds == 0`,
        // so map `0` ("Unlimited") to the protocol-safe maximum of 24 hours (1440 minutes / 86400s),
        // and cap arbitrary caller values below `i32::MAX / 60` to prevent GraphQL `Int!` overflow.
        const BBB_UNLIMITED_BREAKOUT_DURATION_MINUTES: u32 = 1440;
        const BBB_MAX_SAFE_MINUTES: u32 = (i32::MAX as u32) / 60;
        let effective_duration_minutes = if req.duration_minutes == 0 {
            BBB_UNLIMITED_BREAKOUT_DURATION_MINUTES
        } else {
            req.duration_minutes.min(BBB_MAX_SAFE_MINUTES)
        };

        if is_v4 {
            self.execute_mutation(
                "mutation BreakoutRoomCreate($record: Boolean!, $captureNotes: Boolean!, $captureSlides: Boolean!, $durationInSeconds: Int!, $sendInviteToModerators: Boolean!, $inheritLockSettings: Boolean!, $rooms: [BreakoutRoom]!) { breakoutRoomCreate(record: $record, captureNotes: $captureNotes, captureSlides: $captureSlides, durationInSeconds: $durationInSeconds, sendInviteToModerators: $sendInviteToModerators, inheritLockSettings: $inheritLockSettings, rooms: $rooms) }",
                json!({
                    "record": req.record,
                    "captureNotes": false,
                    "captureSlides": false,
                    "durationInSeconds": effective_duration_minutes.saturating_mul(60),
                    "sendInviteToModerators": false,
                    "inheritLockSettings": false,
                    "rooms": rooms,
                }),
            )
            .await?;
        } else {
            self.execute_mutation(
                "mutation BreakoutRoomCreate($record: Boolean!, $captureNotes: Boolean!, $captureSlides: Boolean!, $durationInMinutes: Int!, $sendInviteToModerators: Boolean!, $inheritLockSettings: Boolean!, $rooms: [BreakoutRoom]!) { breakoutRoomCreate(record: $record, captureNotes: $captureNotes, captureSlides: $captureSlides, durationInMinutes: $durationInMinutes, sendInviteToModerators: $sendInviteToModerators, inheritLockSettings: $inheritLockSettings, rooms: $rooms) }",
                json!({
                    "record": req.record,
                    "captureNotes": false,
                    "captureSlides": false,
                    "durationInMinutes": effective_duration_minutes,
                    "sendInviteToModerators": false,
                    "inheritLockSettings": false,
                    "rooms": rooms,
                }),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn join_breakout_room(&self, room_id: &str) -> Result<(String, String)> {
        let mut join_url: Option<String> = {
            let s = self.shared.read().await;
            s.breakout_rooms
                .iter()
                .find(|r| r.id == room_id)
                .and_then(|r| r.join_url.clone())
        };
        if join_url.is_none() {
            let resp = self
                .execute_mutation(
                    "mutation BreakoutRoomRequestJoinUrl($breakoutRoomMeetingId: String!) { breakoutRoomRequestJoinUrl(breakoutRoomMeetingId: $breakoutRoomMeetingId) }",
                    json!({ "breakoutRoomMeetingId": room_id }),
                )
                .await?;

            // Official BBB 3.0 & 4.0 return `Boolean` (`true`) from `breakoutRoomRequestJoinUrl`
            // and deliver the actual `joinURL` asynchronously on the `breakoutRoom` subscription.
            // Also support a direct string return for lightweight mocks.
            join_url = resp
                .pointer("/data/breakoutRoomRequestJoinUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }

        let mut room_name = room_id.to_string();
        for attempt in 0..30 {
            {
                let s = self.shared.read().await;
                if let Some(r) = s.breakout_rooms.iter().find(|r| r.id == room_id) {
                    room_name = r.name.clone();
                    if join_url.is_none() && r.join_url.is_some() {
                        join_url = r.join_url.clone();
                    }
                }
            }
            if join_url.is_some() || attempt == 29 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        let url = join_url.ok_or_else(|| {
            BbbError::Breakout(format!("No join URL returned for room {room_id}"))
        })?;
        let url = {
            let origin = self.shared.read().await.origin.clone();
            if origin.is_empty() {
                url
            } else {
                let normalized = normalize_bbb_resource_url(&url, &origin);
                if !conflux_common::is_same_origin(&origin, &normalized) {
                    return Err(BbbError::Breakout(format!(
                        "Refusing cross-origin breakout join URL '{}'",
                        conflux_common::redact_url_query(&normalized)
                    )));
                }
                normalized
            }
        };

        self.shared.write().await.active_breakout_id = Some(room_id.to_string());
        let _ = self.events_tx.send(BbbEvent::BreakoutRoomJoined {
            room_id: room_id.to_string(),
            room_name: room_name.clone(),
        });
        Ok((room_name, url))
    }

    pub async fn leave_breakout_room(&self) -> Result<()> {
        let active = self.shared.write().await.active_breakout_id.take();
        if active.is_some() {
            let _ = self.events_tx.send(BbbEvent::BreakoutRoomLeft);
        }
        Ok(())
    }

    pub async fn close_all_breakout_rooms(&self) -> Result<()> {
        self.execute_mutation(
            "mutation BreakoutRoomEndAll { breakoutRoomEndAll }",
            json!({}),
        )
        .await?;
        self.shared.write().await.active_breakout_id = None;
        Ok(())
    }

    pub async fn extend_breakout_rooms(&self, extra_minutes: u32) -> Result<()> {
        let (is_v4, base_remaining_secs) = {
            let s = self.shared.read().await;
            let rem = s
                .breakout_rooms
                .first()
                .and_then(|r| r.remaining_secs)
                .or_else(|| {
                    compute_breakout_remaining_secs(s.breakout_duration_secs, s.breakout_started_at)
                })
                .or(s.breakout_duration_secs)
                .unwrap_or(15 * 60);
            (s.server_version.generation == BbbGeneration::V4, rem)
        };
        let new_total_secs = base_remaining_secs.saturating_add(extra_minutes.saturating_mul(60));
        if is_v4 {
            self.execute_mutation(
                "mutation BreakoutRoomSetTime($timeInSeconds: Int!) { breakoutRoomSetTime(timeInSeconds: $timeInSeconds) }",
                json!({ "timeInSeconds": new_total_secs }),
            )
            .await?;
        } else {
            let new_total_mins = new_total_secs.div_ceil(60).max(1);
            self.execute_mutation(
                "mutation BreakoutRoomSetTime($timeInMinutes: Int!) { breakoutRoomSetTime(timeInMinutes: $timeInMinutes) }",
                json!({ "timeInMinutes": new_total_mins }),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn send_breakout_broadcast(&self, message: &str) -> Result<()> {
        self.execute_mutation(
            "mutation BreakoutRoomSendMessageToAll($message: String!) { breakoutRoomSendMessageToAll(message: $message) }",
            json!({ "message": message }),
        )
        .await?;
        Ok(())
    }

    /// Moves or invites a participant into a target breakout room (or back to the main room when
    /// `to_room_id` is empty `""`) using BBB 3.0/4.0's `breakoutRoomMoveUser` GraphQL mutation.
    pub async fn move_breakout_room_user(&self, user_id: &str, to_room_id: &str) -> Result<()> {
        let from_room_id = {
            let s = self.shared.read().await;
            s.breakout_rooms
                .iter()
                .find(|r| r.participants.iter().any(|p| p.user_id == user_id))
                .map(|r| r.id.clone())
                .unwrap_or_default()
        };
        self.execute_mutation(
            "mutation BreakoutRoomMoveUser($userId: String!, $fromBreakoutRoomMeetingId: String!, $toBreakoutRoomMeetingId: String!) { breakoutRoomMoveUser(userId: $userId, fromBreakoutRoomMeetingId: $fromBreakoutRoomMeetingId, toBreakoutRoomMeetingId: $toBreakoutRoomMeetingId) }",
            json!({
                "userId": user_id,
                "fromBreakoutRoomMeetingId": from_room_id,
                "toBreakoutRoomMeetingId": to_room_id,
            }),
        )
        .await?;
        Ok(())
    }

    pub(super) async fn ensure_presenter_if_moderator(&self) {
        let maybe_uid = {
            let s = self.shared.read().await;
            if s.is_moderator && !s.is_presenter {
                s.self_user_id.clone()
            } else {
                None
            }
        };
        if let Some(uid) = maybe_uid {
            let _ = self.set_presenter(&uid).await;
        }
    }

    pub async fn create_poll(&self, question: &str, options: Vec<String>) -> Result<()> {
        self.ensure_presenter_if_moderator().await;
        self.execute_mutation(
            "mutation PollCreate($pollType: String!, $pollId: String!, $secretPoll: Boolean!, $question: String!, $multipleResponse: Boolean!, $quiz: Boolean!, $answers: [String]!, $correctAnswer: String) { pollCreate(pollType: $pollType, pollId: $pollId, secretPoll: $secretPoll, question: $question, multipleResponse: $multipleResponse, quiz: $quiz, answers: $answers, correctAnswer: $correctAnswer) }",
            json!({
                "pollType": "CUSTOM",
                "pollId": format!("poll-{}", Uuid::new_v4()),
                "secretPoll": false,
                "question": question,
                "multipleResponse": false,
                "quiz": false,
                "answers": options,
                "correctAnswer": "",
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn vote_poll(&self, poll_id: &str, option_ids: Vec<u32>) -> Result<()> {
        self.execute_mutation(
            "mutation PollSubmitVote($pollId: String!, $answerIds: [Int]!) { pollSubmitUserVote(pollId: $pollId, answerIds: $answerIds) }",
            json!({
                "pollId": poll_id,
                "answerIds": option_ids,
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn publish_poll_results(&self, poll_id: &str) -> Result<()> {
        self.ensure_presenter_if_moderator().await;
        self.execute_mutation(
            "mutation PollPublishResult($pollId: String!, $showAnswer: Boolean) { pollPublishResult(pollId: $pollId, showAnswer: $showAnswer) }",
            json!({ "pollId": poll_id, "showAnswer": false }),
        )
        .await?;
        Ok(())
    }

    pub async fn cancel_poll(&self) -> Result<()> {
        self.ensure_presenter_if_moderator().await;
        self.execute_mutation("mutation PollCancel { pollCancel }", json!({}))
            .await?;
        Ok(())
    }

    pub async fn current_slide(&self) -> Option<BbbPresentationSlide> {
        self.shared.read().await.current_slide.clone()
    }

    pub async fn leave(&self) -> Result<()> {
        {
            let mut s = self.shared.write().await;
            s.state = Some(BbbState::Left);
            if let Some(h) = s.slide_fetch_task.take() {
                h.abort();
            }
            if let Some(sl) = s.current_slide.take()
                && let Some(bytes) = sl.image_bytes
            {
                bytes.clear();
            }
            s.seen_chat_ids.clear();
            s.seen_reaction_events.clear();
            s.reactions_stream_active = false;
            s.roster_initialized = false;
            s.participants.clear();
            s.lobby_guests.clear();
            s.guest_sub_sent = false;
            s.active_cameras.clear();
            s.active_typers.clear();
            s.private_chats_by_user.clear();
            s.private_chat_peers.clear();
            s.breakout_rooms.clear();
            s.pending_chat_last_seen = None;
        }
        if self.conn.lock().await.is_some() {
            let _ = self
                .execute_mutation("mutation UserLeaveMeeting { userLeaveMeeting }", json!({}))
                .await;
        }
        if let Some(mut c) = self.conn.lock().await.take() {
            // Send empty sentinel so the WS task transmits an RFC 6455 `1001 StatusGoingAway`
            // close frame (matching browser window close) before exiting cleanly.
            let _ = c.ws_tx.send(String::new()).await;
            if tokio::time::timeout(std::time::Duration::from_millis(120), &mut c.task)
                .await
                .is_err()
            {
                c.task.abort();
            }
        }
        let _ = self.events_tx.send(BbbEvent::StateChanged(BbbState::Left));
        Ok(())
    }
}
