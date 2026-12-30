use super::*;

/// Pure reducer for `user_reaction`, `chat_message_public`, `chat`, `chat_message_private`,
/// and `user_typing_public` GraphQL subscription payloads.
pub(super) fn reduce_chat_and_reactions(
    data: &Value,
    s: &mut SharedBbbState,
    now: Timestamp,
) -> Vec<BbbEvent> {
    let mut events = Vec::new();
    reduce_user_reactions(data, s, &mut events);
    reduce_public_chat(data, s, now, &mut events);
    reduce_private_chat_index(data, s);
    reduce_private_chat_messages(data, s, now, &mut events);
    reduce_typing_public(data, s, &mut events);
    events
}

fn reduce_user_reactions(data: &Value, s: &mut SharedBbbState, events: &mut Vec<BbbEvent>) {
    let Some(rows) = data.get("user_reaction").and_then(Value::as_array) else {
        return;
    };
    let was_active = s.reactions_stream_active;
    s.reactions_stream_active = true;
    // Allow 2s clock skew between server timestamps and local `joined_at`.
    let historical_cutoff = s.joined_at - jiff::SignedDuration::from_secs(2);
    // Process oldest-first so burst reactions emit in chronological order.
    for row in rows.iter().rev() {
        let Some(uid) = row.get("userId").and_then(Value::as_str) else {
            continue;
        };
        let Some(emoji) = row
            .get("reactionEmoji")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("none"))
        else {
            continue;
        };
        let created_at_raw = row
            .get("createdAt")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let parsed_ts = if created_at_raw.is_empty() {
            None
        } else {
            created_at_raw.parse::<Timestamp>().ok()
        };
        // Only deduplicate timestamped rows; missing timestamps must not permanently block
        // repeated clicks of the same emoji in the next 128 events.
        if !created_at_raw.is_empty() {
            let key = format!("{uid}|{created_at_raw}|{emoji}");
            if !s.seen_reaction_events.insert(key) {
                continue;
            }
        }
        // On the initial subscription snapshot, suppress historical rows predating join while
        // still emitting fresh live pushes (including single-event mock streams without an
        // initial empty `[]` snapshot).
        if !was_active
            && let Some(ts) = parsed_ts
            && ts < historical_cutoff
        {
            continue;
        }
        let name = row
            .pointer("/user/name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| s.participants.get(uid).map(|p| p.display_name.clone()))
            .unwrap_or_else(|| uid.to_string());
        events.push(BbbEvent::ReactionReceived {
            participant_id: uid.to_string(),
            participant_name: name,
            emoji: emoji.to_string(),
        });
    }
}

fn chronological_indices(msgs: &[Value]) -> Vec<usize> {
    let mut idxs: Vec<usize> = (0..msgs.len()).collect();
    if msgs.len() > 1 {
        let first_ts = msgs
            .first()
            .and_then(|m| m.get("createdAt"))
            .and_then(Value::as_str);
        let last_ts = msgs
            .last()
            .and_then(|m| m.get("createdAt"))
            .and_then(Value::as_str);
        if let (Some(f), Some(l)) = (first_ts, last_ts)
            && f > l
        {
            idxs.reverse();
        }
    }
    idxs
}

fn reduce_public_chat(
    data: &Value,
    s: &mut SharedBbbState,
    now: Timestamp,
    events: &mut Vec<BbbEvent>,
) {
    let Some(msgs) = data.get("chat_message_public").and_then(Value::as_array) else {
        return;
    };
    let self_uid = s.self_user_id.clone();
    let mut latest_seen_ts: Option<String> = None;
    for idx in chronological_indices(msgs) {
        let m = &msgs[idx];
        let Some(mid) = m.get("messageId").and_then(Value::as_str) else {
            continue;
        };
        if !s.seen_chat_ids.insert(mid.to_string()) {
            continue;
        }
        let sender_id = m
            .get("senderId")
            .or_else(|| m.pointer("/user/userId"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let msg_type = m
            .get("messageType")
            .and_then(Value::as_str)
            .unwrap_or("default");
        let mut text = m
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut sender_name = m
            .get("senderName")
            .or_else(|| m.pointer("/user/name"))
            .and_then(Value::as_str)
            .unwrap_or("Participant")
            .to_string();
        if text.trim().is_empty() && msg_type == "poll" {
            let meta_val = m.get("messageMetadata").and_then(|v| {
                v.as_str()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .or_else(|| v.is_object().then(|| v.clone()))
            });
            if let Some(meta) = meta_val {
                let q = meta
                    .get("questionText")
                    .and_then(Value::as_str)
                    .unwrap_or("Poll");
                let parts: Vec<String> = meta
                    .get("answers")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|a| {
                                let key = a.get("key").and_then(Value::as_str)?;
                                let votes = a.get("numVotes").and_then(Value::as_u64).unwrap_or(0);
                                Some(format!("{key}: {votes}"))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !parts.is_empty() {
                    text = format!("Poll results ({q}): {}", parts.join(", "));
                    if sender_name.trim().is_empty() || sender_name == "Participant" {
                        sender_name = "Poll".to_string();
                    }
                }
            }
        }
        if text.trim().is_empty() {
            continue;
        }
        let ts = m
            .get("createdAt")
            .and_then(Value::as_str)
            .and_then(|t| t.parse::<Timestamp>().ok())
            .unwrap_or(now);
        let is_self = self_uid.as_deref() == Some(sender_id.as_str());
        // Match JavaScript `Date.prototype.toISOString()` (`...Z` with millisecond precision).
        latest_seen_ts = Some(format_rfc3339_millis(ts));
        events.push(BbbEvent::ChatReceived(BbbChatMessage {
            id: mid.to_string(),
            sender_id,
            sender_name,
            text,
            timestamp: ts,
            is_self,
            recipient_id: None,
            recipient_name: None,
        }));
    }
    if let Some(last_seen_at) = latest_seen_ts {
        s.pending_chat_last_seen = Some(("MAIN-PUBLIC-GROUP-CHAT".to_string(), last_seen_at));
    }
}

fn reduce_private_chat_index(data: &Value, s: &mut SharedBbbState) {
    let Some(chats) = data.get("chat").and_then(Value::as_array) else {
        return;
    };
    for c in chats {
        let Some(cid) = c.get("chatId").and_then(Value::as_str) else {
            continue;
        };
        if let Some(uid) = c.pointer("/participant/userId").and_then(Value::as_str) {
            let name = c
                .pointer("/participant/name")
                .and_then(Value::as_str)
                .unwrap_or("Participant")
                .to_string();
            s.private_chats_by_user
                .insert(uid.to_string(), cid.to_string());
            s.private_chat_peers
                .insert(cid.to_string(), (uid.to_string(), name));
        }
    }
}

fn reduce_private_chat_messages(
    data: &Value,
    s: &mut SharedBbbState,
    now: Timestamp,
    events: &mut Vec<BbbEvent>,
) {
    let Some(msgs) = data.get("chat_message_private").and_then(Value::as_array) else {
        return;
    };
    let self_uid = s.self_user_id.clone();
    let self_name = s.self_display_name.clone();
    let mut latest_seen: Option<(String, String)> = None;
    for idx in chronological_indices(msgs) {
        let m = &msgs[idx];
        let Some(mid) = m.get("messageId").and_then(Value::as_str) else {
            continue;
        };
        if !s.seen_chat_ids.insert(mid.to_string()) {
            continue;
        }
        let text = m
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if text.trim().is_empty() {
            continue;
        }
        let chat_id = m.get("chatId").and_then(Value::as_str).unwrap_or("");
        let sender_id = m
            .get("senderId")
            .or_else(|| m.pointer("/user/userId"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let sender_name = m
            .get("senderName")
            .or_else(|| m.pointer("/user/name"))
            .and_then(Value::as_str)
            .unwrap_or("Participant")
            .to_string();
        let is_self = self_uid.as_deref() == Some(sender_id.as_str());
        let (recipient_id, recipient_name) = if is_self {
            s.private_chat_peers
                .get(chat_id)
                .cloned()
                .map(|(uid, nm)| (Some(uid), Some(nm)))
                .unwrap_or((Some(chat_id.to_string()), Some("Direct".to_string())))
        } else {
            (
                self_uid.clone().or_else(|| Some("self".to_string())),
                self_name.clone().or_else(|| Some("You".to_string())),
            )
        };
        let ts = m
            .get("createdAt")
            .and_then(Value::as_str)
            .and_then(|t| t.parse::<Timestamp>().ok())
            .unwrap_or(now);
        if !chat_id.is_empty() {
            latest_seen = Some((chat_id.to_string(), format_rfc3339_millis(ts)));
        }
        events.push(BbbEvent::ChatReceived(BbbChatMessage {
            id: mid.to_string(),
            sender_id,
            sender_name,
            text,
            timestamp: ts,
            is_self,
            recipient_id,
            recipient_name,
        }));
    }
    if let Some(last_seen) = latest_seen {
        s.pending_chat_last_seen = Some(last_seen);
    }
}

fn reduce_typing_public(data: &Value, s: &mut SharedBbbState, events: &mut Vec<BbbEvent>) {
    let Some(typers) = data.get("user_typing_public").and_then(Value::as_array) else {
        return;
    };
    let self_uid = s.self_user_id.clone();
    let mut current_typers: HashMap<String, String> = HashMap::new();
    for t in typers {
        let uid = t
            .get("userId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = t
            .pointer("/user/name")
            .and_then(Value::as_str)
            .unwrap_or("Someone")
            .to_string();
        if let Some(explicit) = t.get("isTyping").and_then(Value::as_bool) {
            events.push(BbbEvent::TypingStatus {
                participant_name: name,
                is_typing: explicit,
            });
            continue;
        }
        if !uid.is_empty() && self_uid.as_deref() == Some(uid.as_str()) {
            continue;
        }
        let key = if uid.is_empty() { name.clone() } else { uid };
        current_typers.insert(key, name);
    }
    for (k, prev_name) in &s.active_typers {
        if !current_typers.contains_key(k) {
            events.push(BbbEvent::TypingStatus {
                participant_name: prev_name.clone(),
                is_typing: false,
            });
        }
    }
    for (k, name) in &current_typers {
        if !s.active_typers.contains_key(k) {
            events.push(BbbEvent::TypingStatus {
                participant_name: name.clone(),
                is_typing: true,
            });
        }
    }
    s.active_typers = current_typers;
}

/// Diffs BBB `user_guest` rows (pending waiting-room guests visible to moderators) against
/// `s.lobby_guests` and emits `ParticipantJoined`/`ParticipantUpdated`/`ParticipantLeft` events
/// with `in_lobby: true` so Conflux moderators can Admit/Deny guests from the People panel.
pub(super) fn reduce_lobby_guests(data: &Value, s: &mut SharedBbbState) -> Vec<BbbEvent> {
    if !s.is_moderator {
        return Vec::new();
    }
    let Some(guests) = data.get("user_guest").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut new_guests = HashMap::new();
    for g in guests {
        let Some(uid) = g.get("userId").and_then(Value::as_str) else {
            continue;
        };
        if g.get("isAllowed").and_then(Value::as_bool).unwrap_or(false)
            || g.get("isDenied").and_then(Value::as_bool).unwrap_or(false)
            || g.get("isWaiting").and_then(Value::as_bool) == Some(false)
            || g.get("loggedOut").and_then(Value::as_bool).unwrap_or(false)
            || g.get("approved").and_then(Value::as_bool).is_some()
        {
            continue;
        }
        let name = g
            .pointer("/user/name")
            .and_then(Value::as_str)
            .or_else(|| g.get("name").and_then(Value::as_str))
            .unwrap_or("Guest")
            .to_string();
        new_guests.insert(
            uid.to_string(),
            BbbParticipant {
                id: uid.to_string(),
                display_name: name,
                role: BbbRole::Viewer,
                in_lobby: true,
                audio_muted: true,
                talking: false,
                video_active: false,
                hand_raised: false,
                reaction_emoji: None,
            },
        );
    }
    let mut events = Vec::new();
    for old_id in s.lobby_guests.keys() {
        if !new_guests.contains_key(old_id) && !s.participants.contains_key(old_id) {
            events.push(BbbEvent::ParticipantLeft { id: old_id.clone() });
        }
    }
    for (uid, p) in &new_guests {
        match s.lobby_guests.get(uid) {
            None => events.push(BbbEvent::ParticipantJoined(p.clone())),
            Some(prev) if prev != p => events.push(BbbEvent::ParticipantUpdated(p.clone())),
            _ => {}
        }
    }
    s.lobby_guests = new_guests;
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::graphql_users::handle_graphql_frame;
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

    #[test]
    fn reduce_lobby_guests_tracks_pending_waiting_room_users() {
        let mut s = SharedBbbState::default();
        s.is_moderator = true;
        let evs1 = reduce_lobby_guests(
            &json!({
                "user_guest": [
                    { "userId": "g_1", "isWaiting": true, "isAllowed": false, "isDenied": false, "user": { "name": "Waiting Alice" } },
                    { "userId": "g_2", "isWaiting": false, "isAllowed": true, "isDenied": false, "user": { "name": "Approved Bob" } },
                    { "userId": "g_3", "isWaiting": true, "isAllowed": false, "isDenied": true, "user": { "name": "Denied Carl" } }
                ]
            }),
            &mut s,
        );
        assert_eq!(evs1.len(), 1);
        assert!(matches!(
            &evs1[0],
            BbbEvent::ParticipantJoined(p) if p.id == "g_1" && p.display_name == "Waiting Alice" && p.in_lobby
        ));
        let evs2 = reduce_lobby_guests(&json!({ "user_guest": [] }), &mut s);
        assert!(matches!(&evs2[0], BbbEvent::ParticipantLeft { id } if id == "g_1"));
    }
}
