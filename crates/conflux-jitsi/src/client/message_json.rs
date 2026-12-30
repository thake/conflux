use super::*;

/// Handles Jitsi `<json-message>` XMPP payloads (reactions, polls, breakout rooms).
/// Returns `true` when the payload was consumed and caller should skip `<body>` parsing.
pub(super) async fn handle_json_message_payload(
    jm: &str,
    from: &str,
    domain: &str,
    sender_nick: &str,
    sender_name: &str,
    events_tx: &broadcast::Sender<JitsiEvent>,
    shared: &Arc<RwLock<SharedJitsiState>>,
) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(jm) else {
        return false;
    };
    let jtype = v
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match jtype {
        "reactions" => {
            if let Some(arr) = v.get("reactions").and_then(serde_json::Value::as_array) {
                for r in arr {
                    if let Some(raw) = r.as_str().filter(|e| !e.is_empty()) {
                        let emoji = match raw {
                            "like" | "thumbs_up" => "👍",
                            "clap" => "👏",
                            "laugh" | "laughter" => "😀",
                            "surprised" => "😮",
                            "boo" | "booing" => "🙁",
                            "silence" => "😶",
                            other => other,
                        };
                        let _ = events_tx.send(JitsiEvent::ReactionReceived {
                            sender_nick: sender_nick.to_string(),
                            sender_name: sender_name.to_string(),
                            emoji: emoji.to_string(),
                        });
                    }
                }
            }
            true
        }
        "new-poll" => {
            if let Some(poll) = parse_jitsi_new_poll(&v) {
                let mut s = shared.write().await;
                if s.active_poll.as_ref().map(|p| p.id.as_str()) != Some(poll.id.as_str()) {
                    s.active_poll = Some(poll.clone());
                    drop(s);
                    let _ = events_tx.send(JitsiEvent::PollUpdated(Some(poll)));
                }
            }
            true
        }
        "answer-poll" => {
            let updated = {
                let mut s = shared.write().await;
                apply_jitsi_poll_answer(s.active_poll.as_mut(), sender_nick, &v)
            };
            if let Some(poll) = updated {
                let _ = events_tx.send(JitsiEvent::PollUpdated(Some(poll)));
            }
            true
        }
        "breakout_rooms" | "breakout-rooms" => {
            let rjid_now = shared.read().await.room_jid.clone();
            let trusted_breakout_sender = from.eq_ignore_ascii_case(&format!("breakout.{domain}"))
                || from == rjid_now
                || from.ends_with("/focus")
                || from.starts_with("focus.")
                || from.starts_with("focus@");
            if !trusted_breakout_sender {
                warn!(
                    %from,
                    "Ignoring breakout_rooms directive from untrusted XMPP sender"
                );
                return true;
            }
            let ev_name = v
                .get("event")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if ev_name == "features/breakout-rooms/move-to-room"
                && let Some(target_jid) = v
                    .get("roomJid")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                let move_ev = {
                    let s = shared.read().await;
                    let matched = s
                        .breakout_rooms
                        .iter()
                        .find(|r| r.jid == target_jid || r.id == target_jid);
                    let is_main = target_jid == s.room_jid || matched.is_some_and(|r| r.is_main);
                    let room_id = matched.map(|r| r.id.clone()).unwrap_or_else(|| {
                        target_jid
                            .split('@')
                            .next()
                            .unwrap_or(target_jid)
                            .to_string()
                    });
                    let room_name = matched
                        .map(|r| r.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| {
                            if is_main {
                                "Main Room".into()
                            } else {
                                room_id.clone()
                            }
                        });
                    let join_url = if is_main {
                        None
                    } else {
                        let slug = target_jid.split('@').next().unwrap_or(room_id.as_str());
                        if !conflux_common::is_safe_room_slug(slug) {
                            warn!(
                                %slug,
                                "Ignoring Jitsi breakout move-to-room with unsafe room slug"
                            );
                            return true;
                        }
                        s.url.as_ref().map(|u| u.breakout_join_url(target_jid))
                    };
                    JitsiEvent::BreakoutMoveRequested {
                        room_id,
                        room_name,
                        join_url,
                    }
                };
                let _ = events_tx.send(move_ev);
            } else if let Some(rooms) = parse_jitsi_breakout_rooms(&v) {
                let jid_map = parse_jitsi_breakout_participant_jids(&v);
                {
                    let mut s = shared.write().await;
                    s.breakout_rooms = rooms.clone();
                    if !jid_map.is_empty() {
                        s.breakout_participant_jids.extend(jid_map);
                    }
                }
                let _ = events_tx.send(JitsiEvent::BreakoutRoomsUpdated(rooms));
            }
            true
        }
        _ => false,
    }
}
