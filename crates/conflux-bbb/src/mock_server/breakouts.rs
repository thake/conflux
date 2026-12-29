use super::*;

/// Handles BBB 3.0/4.0 `breakoutRoom*` GraphQL mutations in the mock server.
/// Returns `Some(response_json)` if `query` matched a breakout mutation, or `None` otherwise.
#[allow(clippy::too_many_arguments)]
pub(super) async fn try_handle_breakout_mutation(
    id: &str,
    query: &str,
    vars: &Value,
    cfg: &BbbMockConfig,
    base_url: &str,
    user_id: &str,
    display_name: &str,
    state: &Arc<RwLock<MockRoomState>>,
) -> Option<Value> {
    if query.contains("breakoutRoomCreate") {
        // Strictly enforce official BBB 3.0 (`durationInMinutes`) / 4.0 (`durationInSeconds`) + `inheritLockSettings` + `[BreakoutRoom]!` fields
        let dur_secs = if cfg.mode == BbbMockServerMode::V4LiveKit {
            vars.get("durationInSeconds").and_then(Value::as_u64)
        } else {
            vars.get("durationInMinutes")
                .and_then(Value::as_u64)
                .map(|m| m * 60)
        };
        let has_lock_flag = vars
            .get("inheritLockSettings")
            .and_then(Value::as_bool)
            .is_some();
        let rooms_in = vars
            .get("rooms")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let rooms_valid = !rooms_in.is_empty()
            && rooms_in.iter().all(|r| {
                r.get("shortName").and_then(Value::as_str).is_some()
                    && r.get("captureNotesFilename")
                        .and_then(Value::as_str)
                        .is_some()
                    && r.get("captureSlidesFilename")
                        .and_then(Value::as_str)
                        .is_some()
                    && r.get("allPages").and_then(Value::as_bool).is_some()
                    && r.get("presId").and_then(Value::as_str).is_some()
            });
        if dur_secs.is_none_or(|d| d == 0)
            || !has_lock_flag
            || !rooms_valid
            || !query.contains("[BreakoutRoom]!")
        {
            return Some(json!({
                "id": id,
                "type": "error",
                "payload": [{ "message": "Invalid breakoutRoomCreate schema for BBB 3.0/4.0" }]
            }));
        }
        let dur_secs = dur_secs.unwrap_or(900) as u32;
        {
            let mut s = state.write().await;
            s.breakout_rooms.clear();
            for (idx, r) in rooms_in.iter().enumerate() {
                let seq = (idx + 1) as u32;
                let rname = r
                    .get("shortName")
                    .or_else(|| r.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("Room")
                    .to_string();
                let free = r.get("freeJoin").and_then(Value::as_bool).unwrap_or(true);
                let rid = format!("br-{seq}");
                let assigned_users: Vec<Value> = r
                    .get("users")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(|uid| {
                                let uname = mock_user_name(uid, user_id, display_name);
                                json!({
                                    "userId": uid,
                                    "user": { "name": uname }
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let assigned_self = assigned_users
                    .iter()
                    .any(|u| u.get("userId").and_then(Value::as_str) == Some(user_id));
                let join_url_val = if assigned_self {
                    json!(format!(
                        "{base_url}/html5client/?sessionToken=breakout-{rid}"
                    ))
                } else {
                    Value::Null
                };
                s.breakout_rooms.push(json!({
                    "breakoutRoomMeetingId": rid,
                    "shortName": rname,
                    "sequence": seq,
                    "durationInSeconds": dur_secs,
                    "timeRemaining": dur_secs,
                    "isFreeJoin": free,
                    "isUserCurrentlyInRoom": false,
                    "joinURL": join_url_val,
                    "participants": assigned_users
                }));
            }
            let _ = s.change_tx.send(());
        }
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "breakoutRoomCreate": true } }
        }));
    }

    if query.contains("breakoutRoomMoveUser") {
        let uid = vars.get("userId").and_then(Value::as_str);
        let from_id = vars
            .get("fromBreakoutRoomMeetingId")
            .and_then(Value::as_str);
        let to_id = vars.get("toBreakoutRoomMeetingId").and_then(Value::as_str);
        let (Some(uid), Some(from_id), Some(to_id)) = (uid, from_id, to_id) else {
            return Some(json!({
                "id": id,
                "type": "error",
                "payload": [{ "message": "Invalid breakoutRoomMoveUser variables" }]
            }));
        };
        {
            let mut s = state.write().await;
            for r in &mut s.breakout_rooms {
                let rid = r
                    .get("breakoutRoomMeetingId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if (from_id.is_empty() || rid == from_id || rid != to_id)
                    && let Some(arr) = r.get_mut("participants").and_then(Value::as_array_mut)
                {
                    arr.retain(|p| p.get("userId").and_then(Value::as_str) != Some(uid));
                }
                if !to_id.is_empty()
                    && rid == to_id
                    && let Some(arr) = r.get_mut("participants").and_then(Value::as_array_mut)
                    && !arr
                        .iter()
                        .any(|p| p.get("userId").and_then(Value::as_str) == Some(uid))
                {
                    let uname = mock_user_name(uid, user_id, display_name);
                    arr.push(json!({
                        "userId": uid,
                        "user": { "name": uname }
                    }));
                }
            }
            let _ = s.change_tx.send(());
        }
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "breakoutRoomMoveUser": true } }
        }));
    }

    if query.contains("breakoutRoomRequestJoinUrl") {
        let Some(rid) = vars.get("breakoutRoomMeetingId").and_then(Value::as_str) else {
            return Some(json!({
                "id": id,
                "type": "error",
                "payload": [{ "message": "Missing breakoutRoomMeetingId argument" }]
            }));
        };
        let join_url = format!("{base_url}/html5client/?sessionToken=breakout-{rid}");
        {
            let mut s = state.write().await;
            for r in &mut s.breakout_rooms {
                if r.get("breakoutRoomMeetingId").and_then(Value::as_str) == Some(rid) {
                    r["joinURL"] = json!(join_url);
                    r["isUserCurrentlyInRoom"] = json!(true);
                    if let Some(arr) = r.get_mut("participants").and_then(Value::as_array_mut) {
                        arr.push(json!({
                            "userId": user_id,
                            "user": { "name": display_name }
                        }));
                    }
                }
            }
            let _ = s.change_tx.send(());
        }
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "breakoutRoomRequestJoinUrl": true } }
        }));
    }

    if query.contains("breakoutRoomSetTime") {
        let new_secs = if cfg.mode == BbbMockServerMode::V4LiveKit {
            vars.get("timeInSeconds").and_then(Value::as_u64)
        } else {
            vars.get("timeInMinutes")
                .and_then(Value::as_u64)
                .map(|m| m * 60)
        };
        let Some(new_secs) = new_secs else {
            return Some(json!({
                "id": id,
                "type": "error",
                "payload": [{ "message": "Invalid breakoutRoomSetTime variable for BBB 3.0/4.0" }]
            }));
        };
        {
            let mut s = state.write().await;
            for r in &mut s.breakout_rooms {
                r["timeRemaining"] = json!(new_secs);
                r["durationInSeconds"] = json!(new_secs);
            }
            let _ = s.change_tx.send(());
        }
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "breakoutRoomSetTime": true } }
        }));
    }

    if query.contains("breakoutRoomSendMessageToAll") {
        let msg = vars
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        state.write().await.broadcasts.push(msg);
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "breakoutRoomSendMessageToAll": true } }
        }));
    }

    if query.contains("breakoutRoomEndAll") {
        {
            let mut s = state.write().await;
            s.breakout_rooms.clear();
            let _ = s.change_tx.send(());
        }
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "breakoutRoomEndAll": true } }
        }));
    }

    None
}

fn mock_user_name(uid: &str, self_id: &str, self_name: &str) -> String {
    if uid == self_id {
        self_name.to_string()
    } else if uid == "mod-1" {
        "Prof. Ada Lovelace".to_string()
    } else {
        format!("User {uid}")
    }
}
