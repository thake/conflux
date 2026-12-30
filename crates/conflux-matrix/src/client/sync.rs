use super::*;

pub(super) async fn sync_once_inner(
    http: &Client,
    events_tx: &broadcast::Sender<MatrixEvent>,
    shared: &Arc<RwLock<SharedMatrixState>>,
    since: Option<&str>,
    timeout_ms: u64,
) -> Result<Option<String>> {
    let (hs, token, target_room, my_uid) = {
        let s = shared.read().await;
        (
            s.homeserver_url.clone(),
            s.access_token.clone(),
            s.room_id.clone(),
            s.user_id.clone(),
        )
    };
    if token.is_empty() || target_room.is_empty() {
        return Err(MatrixError::NotConnected);
    }

    let mut url = format!("{hs}/_matrix/client/v3/sync?timeout={timeout_ms}&use_state_after=true");
    if let Some(tok) = since {
        url.push_str(&format!("&since={}", percent_encode(tok)));
    } else {
        url.push_str(&format!(
            "&_cacheBuster={}",
            Timestamp::now().as_millisecond()
        ));
    }

    let resp = http
        .get(&url)
        .bearer_auth(&token)
        .timeout(std::time::Duration::from_millis(
            timeout_ms.saturating_add(15_000),
        ))
        .send()
        .await?
        .error_for_status()?;
    let body: Value = resp.json().await?;
    let next_batch = body
        .get("next_batch")
        .and_then(Value::as_str)
        .map(str::to_string);

    let Some(room_obj) = body
        .pointer("/rooms/join")
        .and_then(Value::as_object)
        .and_then(|m| m.get(&target_room))
    else {
        if let Some(leave_obj) = body
            .pointer("/rooms/leave")
            .and_then(Value::as_object)
            .and_then(|m| m.get(&target_room))
        {
            let timeline_ev = leave_obj
                .pointer("/timeline/events")
                .and_then(Value::as_array);
            let state_ev = leave_obj.pointer("/state/events").and_then(Value::as_array);
            let self_member = timeline_ev
                .into_iter()
                .flatten()
                .rev()
                .chain(state_ev.into_iter().flatten().rev())
                .find(|ev| {
                    ev.get("type").and_then(Value::as_str) == Some("m.room.member")
                        && ev.get("state_key").and_then(Value::as_str) == Some(my_uid.as_str())
                        && matches!(
                            ev.pointer("/content/membership").and_then(Value::as_str),
                            Some("leave" | "ban")
                        )
                });
            {
                let mut s = shared.write().await;
                s.room_id.clear();
            }
            if let Some(ev) = self_member {
                let membership = ev
                    .pointer("/content/membership")
                    .and_then(Value::as_str)
                    .unwrap_or("leave");
                let sender = ev
                    .get("sender")
                    .and_then(Value::as_str)
                    .unwrap_or("moderator");
                let reason_suffix = ev
                    .pointer("/content/reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default();
                if membership == "ban" {
                    let _ = events_tx.send(MatrixEvent::StateChanged(MatrixState::Failed(
                        format!("Banned from Matrix room by {sender}{reason_suffix}"),
                    )));
                } else if sender != my_uid {
                    let _ = events_tx.send(MatrixEvent::StateChanged(MatrixState::Failed(
                        format!("Removed from Matrix room by {sender}{reason_suffix}"),
                    )));
                } else {
                    let _ = events_tx.send(MatrixEvent::StateChanged(MatrixState::Left));
                }
            } else {
                let _ = events_tx.send(MatrixEvent::StateChanged(MatrixState::Failed(
                    "Removed from Matrix room".into(),
                )));
            }
            return Err(MatrixError::NotConnected);
        }
        return Ok(next_batch);
    };

    let is_initial = since.is_none();
    let state_events = room_obj
        .pointer("/state/events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let timeline_events = room_obj
        .pointer("/timeline/events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ephemeral_events = room_obj
        .pointer("/ephemeral/events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // Process ephemeral typing notifications (`m.typing`)
    for ev in &ephemeral_events {
        if ev.get("type").and_then(Value::as_str) == Some("m.typing")
            && let Some(arr) = ev.pointer("/content/user_ids").and_then(Value::as_array)
        {
            let current: std::collections::HashSet<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|u| *u != my_uid)
                .map(str::to_string)
                .collect();
            let mut started: Vec<String> = Vec::new();
            let mut stopped: Vec<String> = Vec::new();
            {
                let mut s = shared.write().await;
                let prev = std::mem::replace(&mut s.typing_users, current.clone());
                for u in current.difference(&prev) {
                    let name = s
                        .participants
                        .get(u)
                        .map(|p| p.display_name.clone())
                        .unwrap_or_else(|| u.clone());
                    started.push(name);
                }
                for u in prev.difference(&current) {
                    let name = s
                        .participants
                        .get(u)
                        .map(|p| p.display_name.clone())
                        .unwrap_or_else(|| u.clone());
                    stopped.push(name);
                }
            }
            for participant_name in started {
                let _ = events_tx.send(MatrixEvent::TypingStatus {
                    participant_name,
                    is_typing: true,
                });
            }
            for participant_name in stopped {
                let _ = events_tx.send(MatrixEvent::TypingStatus {
                    participant_name,
                    is_typing: false,
                });
            }
        }
    }

    for (is_timeline, ev) in state_events
        .iter()
        .map(|e| (false, e))
        .chain(timeline_events.iter().map(|e| (true, e)))
    {
        let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let sender = ev.get("sender").and_then(Value::as_str).unwrap_or("");
        let ev_id = ev
            .get("event_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if is_timeline && ev_type == "m.room.message" && !ev_id.is_empty() {
            shared.write().await.last_event_id = Some(ev_id.clone());
        }

        match ev_type {
            "m.room.member" => {
                let uid = ev
                    .get("state_key")
                    .and_then(Value::as_str)
                    .unwrap_or(sender);
                if uid.is_empty() || uid == my_uid {
                    continue;
                }
                let membership = ev
                    .pointer("/content/membership")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if membership == "join" {
                    let dname = ev
                        .pointer("/content/displayname")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(uid)
                        .to_string();
                    let mut s = shared.write().await;
                    let (in_rtc, hand) = s
                        .participants
                        .get(uid)
                        .map(|p| (p.in_rtc_call, p.hand_raised))
                        .unwrap_or((false, false));
                    let p = MatrixParticipant {
                        user_id: uid.to_string(),
                        display_name: dname,
                        in_rtc_call: in_rtc,
                        hand_raised: hand,
                    };
                    let existed = s.participants.insert(uid.to_string(), p.clone()).is_some();
                    drop(s);
                    let _ = events_tx.send(if existed {
                        MatrixEvent::ParticipantUpdated(p)
                    } else {
                        MatrixEvent::ParticipantJoined(p)
                    });
                } else if matches!(membership, "leave" | "ban")
                    && shared.write().await.participants.remove(uid).is_some()
                {
                    let _ = events_tx.send(MatrixEvent::ParticipantLeft {
                        user_id: uid.to_string(),
                    });
                }
            }
            "org.matrix.msc3401.call.member" => {
                if sender.is_empty() || sender == my_uid {
                    continue;
                }
                let content = ev.get("content").and_then(Value::as_object);
                let active = content.is_some_and(|obj| {
                    obj.get("application").and_then(Value::as_str).is_some()
                        || obj
                            .get("memberships")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty())
                });
                let mut s = shared.write().await;
                let updated = if active {
                    let entry = s.participants.entry(sender.to_string()).or_insert_with(|| {
                        MatrixParticipant {
                            user_id: sender.to_string(),
                            display_name: sender.to_string(),
                            in_rtc_call: true,
                            hand_raised: false,
                        }
                    });
                    entry.in_rtc_call = true;
                    Some(entry.clone())
                } else if let Some(entry) = s.participants.get_mut(sender) {
                    entry.in_rtc_call = false;
                    Some(entry.clone())
                } else {
                    None
                };
                drop(s);
                if let Some(p) = updated {
                    let _ = events_tx.send(MatrixEvent::ParticipantUpdated(p));
                }
            }
            "org.matrix.msc4143.raise_hand" | "m.call.raise_hand" => {
                let uid = ev
                    .get("state_key")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(sender);
                if uid.is_empty() || uid == my_uid {
                    continue;
                }
                let raised = ev
                    .pointer("/content/raised")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| ev.pointer("/content/timestamp").is_some());
                let mut s = shared.write().await;
                let updated = if raised {
                    let entry = s.participants.entry(uid.to_string()).or_insert_with(|| {
                        MatrixParticipant {
                            user_id: uid.to_string(),
                            display_name: uid.to_string(),
                            in_rtc_call: true,
                            hand_raised: true,
                        }
                    });
                    entry.hand_raised = true;
                    Some(entry.clone())
                } else if let Some(entry) = s.participants.get_mut(uid) {
                    entry.hand_raised = false;
                    Some(entry.clone())
                } else {
                    None
                };
                drop(s);
                if let Some(p) = updated {
                    let _ = events_tx.send(MatrixEvent::ParticipantUpdated(p));
                }
            }
            "m.poll.start" | "org.matrix.msc3381.poll.start" => {
                if let Some(content) = ev.get("content")
                    && !ev_id.is_empty()
                    && let Some(poll) = parse_matrix_poll_start(&ev_id, content)
                {
                    let mut s = shared.write().await;
                    if let std::collections::hash_map::Entry::Vacant(e) = s.polls.entry(ev_id) {
                        e.insert(poll.clone());
                        drop(s);
                        let _ = events_tx.send(MatrixEvent::PollUpdated(Some(poll)));
                    }
                }
            }
            "m.poll.response" | "org.matrix.msc3381.poll.response" => {
                let poll_id = ev
                    .pointer("/content/m.relates_to/event_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let answers: Vec<String> = ev
                    .pointer("/content/org.matrix.msc3381.poll.response/answers")
                    .or_else(|| ev.pointer("/content/m.poll.response/answers"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if !poll_id.is_empty() && !sender.is_empty() {
                    let updated = {
                        let mut guard = shared.write().await;
                        let s = &mut *guard;
                        if let Some(poll) = s.polls.get_mut(poll_id)
                            && !poll.ended
                        {
                            let voters = s.poll_voters.entry(poll_id.to_string()).or_default();
                            apply_matrix_poll_response(poll, voters, sender, &answers);
                            Some(poll.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(p) = updated {
                        let _ = events_tx.send(MatrixEvent::PollUpdated(Some(p)));
                    }
                }
            }
            "m.poll.end" | "org.matrix.msc3381.poll.end" => {
                let poll_id = ev
                    .pointer("/content/m.relates_to/event_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !poll_id.is_empty() {
                    let updated = {
                        let mut s = shared.write().await;
                        s.poll_voters.remove(poll_id);
                        let res = if let Some(poll) = s.polls.get_mut(poll_id) {
                            poll.ended = true;
                            Some(poll.clone())
                        } else {
                            None
                        };
                        if s.polls.len() > 64 {
                            s.polls.retain(|id, p| id == poll_id || !p.ended);
                        }
                        res
                    };
                    if let Some(p) = updated {
                        let _ = events_tx.send(MatrixEvent::PollUpdated(Some(p)));
                    }
                }
            }
            "m.room.message" => {
                if is_initial {
                    continue;
                }
                let body_text = ev
                    .pointer("/content/body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if body_text.is_empty() {
                    continue;
                }
                let sender_name = {
                    let s = shared.read().await;
                    if sender == my_uid {
                        s.display_name.clone()
                    } else {
                        s.participants
                            .get(sender)
                            .map(|p| p.display_name.clone())
                            .unwrap_or_else(|| sender.to_string())
                    }
                };
                let ts = ev
                    .get("origin_server_ts")
                    .and_then(Value::as_i64)
                    .and_then(|ms| Timestamp::from_millisecond(ms).ok())
                    .unwrap_or_else(Timestamp::now);
                let _ = events_tx.send(MatrixEvent::ChatReceived(MatrixChatMessage {
                    id: if ev_id.is_empty() {
                        Uuid::new_v4().to_string()
                    } else {
                        ev_id
                    },
                    sender_id: sender.to_string(),
                    sender_name,
                    text: body_text,
                    timestamp: ts,
                    is_self: sender == my_uid,
                }));
            }
            "m.reaction" => {
                if is_initial {
                    continue;
                }
                if let Some(emoji) = ev
                    .pointer("/content/m.relates_to/key")
                    .and_then(Value::as_str)
                    .filter(|k| !k.is_empty())
                {
                    let sender_name = {
                        let s = shared.read().await;
                        if sender == my_uid && !s.display_name.trim().is_empty() {
                            s.display_name.clone()
                        } else {
                            s.participants
                                .get(sender)
                                .map(|p| p.display_name.clone())
                                .unwrap_or_else(|| sender.to_string())
                        }
                    };
                    let _ = events_tx.send(MatrixEvent::ReactionReceived {
                        sender_id: sender.to_string(),
                        sender_name,
                        emoji: emoji.to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    Ok(next_batch)
}

pub(super) fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        // Match JS `encodeURIComponent` unescaped set (`A-Za-z0-9-_.!~*'()`) so Matrix room IDs
        // keep `!` unencoded (`!room%3Amatrix.local`) like `matrix-js-sdk`.
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
