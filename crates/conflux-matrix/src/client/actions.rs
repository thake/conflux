use super::*;

impl MatrixClient {
    pub async fn send_chat(&self, text: &str) -> Result<()> {
        let (hs, token, room_id) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let txn = next_txn_id();
        let resp = self
            .http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/m.room.message/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "msgtype": "m.text",
                "body": text,
            }))
            .send()
            .await?
            .error_for_status()?;
        if let Ok(v) = resp.json::<Value>().await
            && let Some(eid) = v.get("event_id").and_then(Value::as_str)
        {
            self.shared.write().await.last_event_id = Some(eid.to_string());
        }
        Ok(())
    }

    pub async fn send_reaction(&self, emoji: &str) -> Result<()> {
        let (hs, token, room_id, rel_ev) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                s.last_event_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let Some(target_ev) = rel_ev else {
            return Err(MatrixError::Protocol(
                "No Matrix room event available to attach reaction".into(),
            ));
        };
        let txn = next_txn_id();
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/m.reaction/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "m.relates_to": {
                    "rel_type": "m.annotation",
                    "event_id": target_ev,
                    "key": emoji
                }
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Sends a Matrix `m.typing` ephemeral indicator (`PUT /rooms/{roomId}/typing/{userId}`).
    pub async fn send_typing(&self, typing: bool, timeout_ms: u64) -> Result<()> {
        let (hs, token, room_id, uid) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                s.user_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() || uid.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let body = if typing {
            json!({ "typing": true, "timeout": timeout_ms.max(3_000) })
        } else {
            json!({ "typing": false })
        };
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/typing/{}",
                percent_encode(&room_id),
                percent_encode(&uid)
            ))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Publishes an Element Call hand-raise state event (`org.matrix.msc4143.raise_hand`).
    pub async fn set_raise_hand(&self, raised: bool) -> Result<()> {
        let (hs, token, room_id, uid) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                s.user_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() || uid.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let body = if raised {
            json!({
                "raised": true,
                "timestamp": Timestamp::now().as_millisecond(),
            })
        } else {
            json!({ "raised": false })
        };
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/state/org.matrix.msc4143.raise_hand/{}",
                percent_encode(&room_id),
                percent_encode(&uid)
            ))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Creates a live MSC3381 Matrix poll (`org.matrix.msc3381.poll.start`).
    pub async fn create_poll(&self, question: &str, options: &[String]) -> Result<String> {
        let (hs, token, room_id) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let clean_q = question.trim();
        let answers: Vec<Value> = options
            .iter()
            .enumerate()
            .filter_map(|(idx, opt)| {
                let t = opt.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(json!({
                        "id": format!("opt-{idx}"),
                        "org.matrix.msc1767.text": t,
                        "m.text": t,
                    }))
                }
            })
            .collect();
        if clean_q.is_empty() || answers.is_empty() {
            return Err(MatrixError::Protocol(
                "Poll requires a question and at least one option".into(),
            ));
        }
        let txn = Uuid::new_v4().simple().to_string();
        let fallback_lines: Vec<String> = options
            .iter()
            .enumerate()
            .map(|(i, o)| format!("{}. {}", i + 1, o.trim()))
            .collect();
        let payload = json!({
            "org.matrix.msc3381.poll.start": {
                "question": {
                    "org.matrix.msc1767.text": clean_q,
                    "m.text": clean_q,
                    "body": clean_q,
                },
                "kind": "org.matrix.msc3381.poll.disclosed",
                "max_selections": 1,
                "answers": answers,
            },
            "org.matrix.msc1767.text": format!("{clean_q}\n{}", fallback_lines.join("\n")),
        });
        let resp = self
            .http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/org.matrix.msc3381.poll.start/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&payload)
            .send()
            .await?
            .error_for_status()?;
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        let event_id = body
            .get("event_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or(txn);
        if let Some(poll) = parse_matrix_poll_start(&event_id, &payload) {
            self.shared
                .write()
                .await
                .polls
                .insert(event_id.clone(), poll.clone());
            let _ = self.events_tx.send(MatrixEvent::PollUpdated(Some(poll)));
        }
        Ok(event_id)
    }

    /// Votes in an MSC3381 Matrix poll (`org.matrix.msc3381.poll.response`).
    pub async fn vote_poll(&self, poll_id: &str, option_indices: &[u32]) -> Result<()> {
        let (hs, token, room_id, answer_ids, uid) = {
            let s = self.shared.read().await;
            let ids: Vec<String> = if let Some(poll) = s.polls.get(poll_id) {
                option_indices
                    .iter()
                    .filter_map(|idx| {
                        poll.options
                            .iter()
                            .find(|o| o.index == *idx)
                            .map(|o| o.answer_id.clone())
                    })
                    .collect()
            } else {
                option_indices
                    .iter()
                    .map(|idx| format!("opt-{idx}"))
                    .collect()
            };
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                ids,
                s.user_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let txn = Uuid::new_v4().simple().to_string();
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/org.matrix.msc3381.poll.response/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "m.relates_to": {
                    "rel_type": "m.reference",
                    "event_id": poll_id,
                },
                "org.matrix.msc3381.poll.response": {
                    "answers": answer_ids,
                }
            }))
            .send()
            .await?
            .error_for_status()?;
        let updated = {
            let mut guard = self.shared.write().await;
            let s = &mut *guard;
            if let Some(poll) = s.polls.get_mut(poll_id)
                && !poll.ended
            {
                let voters = s.poll_voters.entry(poll_id.to_string()).or_default();
                apply_matrix_poll_response(poll, voters, &uid, &answer_ids);
                Some(poll.clone())
            } else {
                None
            }
        };
        if let Some(p) = updated {
            let _ = self.events_tx.send(MatrixEvent::PollUpdated(Some(p)));
        }
        Ok(())
    }

    /// Closes an MSC3381 Matrix poll (`org.matrix.msc3381.poll.end`).
    pub async fn polls(&self) -> Vec<MatrixPoll> {
        self.shared.read().await.polls.values().cloned().collect()
    }

    pub async fn end_poll(&self, poll_id: &str) -> Result<()> {
        let (hs, token, room_id) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let txn = Uuid::new_v4().simple().to_string();
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/org.matrix.msc3381.poll.end/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "m.relates_to": {
                    "rel_type": "m.reference",
                    "event_id": poll_id,
                },
                "org.matrix.msc3381.poll.end": {},
                "org.matrix.msc1767.text": "Poll closed.",
            }))
            .send()
            .await?
            .error_for_status()?;
        let updated = {
            let mut s = self.shared.write().await;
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
            let _ = self.events_tx.send(MatrixEvent::PollUpdated(Some(p)));
        }
        Ok(())
    }

    /// Removes (kicks) a user from the Matrix room (requires room moderator power level).
    pub async fn kick_participant(&self, user_id: &str, reason: &str) -> Result<()> {
        let (hs, token, room_id) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        self.http
            .post(format!(
                "{hs}/_matrix/client/v3/rooms/{}/kick",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "user_id": user_id,
                "reason": reason,
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}

pub fn parse_matrix_poll_start(event_id: &str, content: &Value) -> Option<MatrixPoll> {
    let start = content
        .get("org.matrix.msc3381.poll.start")
        .or_else(|| content.get("m.poll.start"))?;
    let question = start
        .pointer("/question/org.matrix.msc1767.text")
        .or_else(|| start.pointer("/question/m.text"))
        .or_else(|| start.pointer("/question/body"))
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    let answers = start.get("answers").and_then(Value::as_array)?;
    let options: Vec<MatrixPollOption> = answers
        .iter()
        .enumerate()
        .filter_map(|(idx, a)| {
            let answer_id = a.get("id").and_then(Value::as_str)?.to_string();
            let label = a
                .get("org.matrix.msc1767.text")
                .or_else(|| a.get("m.text"))
                .or_else(|| a.get("body"))
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            Some(MatrixPollOption {
                index: idx as u32,
                answer_id,
                label,
                votes: 0,
            })
        })
        .collect();
    if question.is_empty() || options.is_empty() {
        return None;
    }
    Some(MatrixPoll {
        id: event_id.to_string(),
        question,
        options,
        ended: false,
    })
}

/// Applies a voter's latest MSC3381 `poll.response` selection and recomputes tallies.
pub fn apply_matrix_poll_response(
    poll: &mut MatrixPoll,
    voters: &mut HashMap<String, Vec<String>>,
    voter_id: &str,
    answer_ids: &[String],
) {
    if poll.ended {
        return;
    }
    voters.insert(voter_id.to_string(), answer_ids.to_vec());
    for opt in &mut poll.options {
        opt.votes = voters
            .values()
            .filter(|chosen| chosen.iter().any(|id| id == &opt.answer_id))
            .count() as u32;
    }
}
