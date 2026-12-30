use super::*;

impl JitsiClient {
    pub(super) async fn send_raw(&self, stanza: String) -> Result<()> {
        let guard = self.conn.lock().await;
        let Some(conn) = guard.as_ref() else {
            return Err(JitsiError::NotConnected);
        };
        conn.ws_tx
            .send(stanza)
            .await
            .map_err(|_| JitsiError::NotConnected)
    }

    async fn broadcast_presence(&self) -> Result<()> {
        if self.conn.lock().await.is_none() {
            return Err(JitsiError::NotConnected);
        }
        let (rjid, lnick, dname, am, vm, hr) = {
            let s = self.shared.read().await;
            if !s.joined_muc {
                // Never transmit raw `<presence>` over an unauthenticated / unbound XMPP stream;
                // Prosody closes the socket with `<not-authorized/>`. The updated mute/hand flags
                // stay in `SharedJitsiState` and will be sent in the initial MUC presence once
                // Jicofo confirms `conf-1`.
                return Ok(());
            }
            (
                s.room_jid.clone(),
                s.local_nick.clone(),
                s.display_name.clone(),
                s.audio_muted,
                s.video_muted,
                s.hand_raised_ts,
            )
        };
        let xml = build_muc_presence(&rjid, &lnick, &dname, am, vm, hr);
        self.send_raw(xml).await
    }

    pub async fn send_chat(&self, text: &str) -> Result<()> {
        let room_jid = self.shared.read().await.room_jid.clone();
        let mid = Uuid::new_v4().to_string();
        let xml = format!(
            "<message id='{}' to='{}' type='groupchat' xmlns='jabber:client'><body>{}</body></message>",
            xml_escape_attr(&mid),
            xml_escape_attr(&room_jid),
            xml_esc(text)
        );
        self.send_raw(xml).await
    }

    pub async fn send_private_chat(&self, target_nick: &str, text: &str) -> Result<()> {
        let (room_jid, lnick, dname, target_name) = {
            let s = self.shared.read().await;
            let tname = s
                .participants
                .get(target_nick)
                .map(|p| p.display_name.clone())
                .unwrap_or_else(|| target_nick.to_string());
            (
                s.room_jid.clone(),
                s.local_nick.clone(),
                s.display_name.clone(),
                tname,
            )
        };
        let mid = Uuid::new_v4().to_string();
        let xml = format!(
            "<message id='{}' to='{}/{}' type='chat' xmlns='jabber:client'><body>{}</body></message>",
            xml_escape_attr(&mid),
            xml_escape_attr(&room_jid),
            xml_escape_attr(target_nick),
            xml_esc(text)
        );
        self.send_raw(xml).await?;
        let _ = self
            .events_tx
            .send(JitsiEvent::ChatReceived(JitsiChatMessage {
                id: mid,
                sender_nick: lnick,
                sender_name: dname,
                text: text.to_string(),
                timestamp: Timestamp::now(),
                is_self: true,
                recipient_nick: Some(target_nick.to_string()),
                recipient_name: Some(target_name),
            }));
        Ok(())
    }

    pub async fn send_reaction(&self, emoji: &str) -> Result<()> {
        let room_jid = self.shared.read().await.room_jid.clone();
        // Official Jitsi Meet (`features/reactions/constants.ts`) exchanges symbolic reaction IDs
        // over `<json-message>` (`like`, `clap`, `laugh`, `surprised`, `boo`, `silence`).
        let wire_reaction = match emoji.trim() {
            "👍" => "like",
            "👏" => "clap",
            "😀" | "😂" => "laugh",
            "😮" => "surprised",
            "🙁" | "👎" => "boo",
            "😶" | "🤫" => "silence",
            other => other,
        };
        let payload = serde_json::json!({
            "type": "reactions",
            "reactions": [wire_reaction],
        })
        .to_string();
        let xml = format!(
            "<message to='{}' type='groupchat' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/protocol/json-message'>{}</json-message></message>",
            xml_escape_attr(&room_jid),
            xml_esc(&payload)
        );
        self.send_raw(xml).await
    }

    pub async fn set_audio_muted(&self, muted: bool) -> Result<()> {
        self.shared.write().await.audio_muted = muted;
        self.broadcast_presence().await
    }

    pub async fn set_video_muted(&self, muted: bool) -> Result<()> {
        self.shared.write().await.video_muted = muted;
        self.broadcast_presence().await
    }

    pub async fn set_raise_hand(&self, raised: bool) -> Result<()> {
        self.shared.write().await.hand_raised_ts =
            raised.then(|| Timestamp::now().as_millisecond());
        self.broadcast_presence().await
    }

    pub async fn mute_participant(&self, target_nick: &str, muted: bool) -> Result<()> {
        let room_jid = self.shared.read().await.room_jid.clone();
        let iq_id = format!("mute-{}", Uuid::new_v4().simple());
        let xml = format!(
            "<iq id='{}' to='{}/{}' type='set' xmlns='jabber:client'><mute xmlns='http://jitsi.org/protocol/audio'>{}</mute></iq>",
            xml_escape_attr(&iq_id),
            xml_escape_attr(&room_jid),
            xml_escape_attr(target_nick),
            if muted { "true" } else { "false" }
        );
        self.send_raw(xml).await
    }

    pub async fn kick_participant(&self, target_nick: &str) -> Result<()> {
        let room_jid = self.shared.read().await.room_jid.clone();
        let iq_id = format!("kick-{}", Uuid::new_v4().simple());
        let xml = format!(
            "<iq id='{}' to='{}' type='set' xmlns='jabber:client'><query xmlns='http://jabber.org/protocol/muc#admin'><item nick='{}' role='none'/></query></iq>",
            xml_escape_attr(&iq_id),
            xml_escape_attr(&room_jid),
            xml_escape_attr(target_nick)
        );
        self.send_raw(xml).await
    }

    pub async fn send_jingle_xml(&self, xml: String) -> Result<()> {
        self.send_raw(xml).await
    }

    /// Enables or disables Prosody Lobby (`mod_muc_lobby_rooms`) on the active room via XEP-0045
    /// owner room configuration (`muc#roomconfig_membersonly`).
    pub async fn set_lobby_enabled(&self, enabled: bool) -> Result<()> {
        let (room_jid, lobby_jid, lnick, dname) = {
            let mut s = self.shared.write().await;
            let room = s.room_jid.split('@').next().unwrap_or("room");
            let lobby = s
                .lobby_room_jid
                .clone()
                .unwrap_or_else(|| format!("{room}@lobby.{}", s.domain));
            if enabled {
                s.lobby_room_jid = Some(lobby.clone());
            } else {
                s.lobby_room_jid = None;
                s.lobby_real_jids.clear();
                let removed_lobby: Vec<String> = s
                    .participants
                    .iter()
                    .filter(|(_, p)| p.in_lobby)
                    .map(|(k, _)| k.clone())
                    .collect();
                s.participants.retain(|_, p| !p.in_lobby);
                for nick in removed_lobby {
                    let _ = self.events_tx.send(JitsiEvent::ParticipantLeft { nick });
                }
            }
            (
                s.room_jid.clone(),
                lobby,
                s.local_nick.clone(),
                s.display_name.clone(),
            )
        };
        let val = if enabled { "1" } else { "0" };
        let xml = format!(
            "<iq id='lobby-cfg-{}' to='{}' type='set' xmlns='jabber:client'><query xmlns='http://jabber.org/protocol/muc#owner'><x xmlns='jabber:x:data' type='submit'><field var='FORM_TYPE'><value>http://jabber.org/protocol/muc#roomconfig</value></field><field var='muc#roomconfig_membersonly'><value>{val}</value></field></x></query></iq>",
            Uuid::new_v4().simple(),
            xml_escape_attr(&room_jid),
        );
        self.send_raw(xml).await?;
        if enabled {
            let pres = super::build_muc_presence(&lobby_jid, &lnick, &dname, true, true, None);
            let _ = self.send_raw(pres).await;
        }
        Ok(())
    }

    /// Admits or denies a participant waiting in the Jitsi Prosody Lobby.
    pub async fn admit_lobby_guest(&self, target_nick: &str, allow: bool) -> Result<()> {
        let (room_jid, lobby_jid, real_jid) = {
            let s = self.shared.read().await;
            let lobby = s.lobby_room_jid.clone().unwrap_or_else(|| {
                let room = s.room_jid.split('@').next().unwrap_or("room");
                format!("{room}@lobby.{}", s.domain)
            });
            let rjid = s.lobby_real_jids.get(target_nick).cloned();
            (s.room_jid.clone(), lobby, rjid)
        };
        if allow {
            let invite_target = real_jid
                .clone()
                .unwrap_or_else(|| format!("{lobby_jid}/{target_nick}"));
            if let Some(full_real) = real_jid {
                let bare_real = full_real.split('/').next().unwrap_or(&full_real);
                let grant_xml = format!(
                    "<iq id='allow-{}' to='{}' type='set' xmlns='jabber:client'><query xmlns='http://jabber.org/protocol/muc#admin'><item jid='{}' affiliation='member'/></query></iq>",
                    Uuid::new_v4().simple(),
                    xml_escape_attr(&room_jid),
                    xml_escape_attr(bare_real),
                );
                self.send_raw(grant_xml).await?;
            }
            let invite_xml = format!(
                "<message to='{}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><invite to='{}'/></x></message>",
                xml_escape_attr(&room_jid),
                xml_escape_attr(&invite_target),
            );
            self.send_raw(invite_xml).await
        } else {
            let deny_xml = format!(
                "<iq id='deny-{}' to='{}' type='set' xmlns='jabber:client'><query xmlns='http://jabber.org/protocol/muc#admin'><item nick='{}' role='none'/></query></iq>",
                Uuid::new_v4().simple(),
                xml_escape_attr(&lobby_jid),
                xml_escape_attr(target_nick)
            );
            self.send_raw(deny_xml).await
        }
    }

    /// Creates and broadcasts a Jitsi MUC JSON poll (`type: "new-poll"`).
    pub async fn create_poll(&self, question: &str, options: &[String]) -> Result<JitsiPoll> {
        let (room_jid, lnick, dname) = {
            let s = self.shared.read().await;
            (
                s.room_jid.clone(),
                s.local_nick.clone(),
                s.display_name.clone(),
            )
        };
        let poll_id = Uuid::new_v4().to_string();
        let answers_json: Vec<serde_json::Value> = options
            .iter()
            .map(|o| serde_json::json!({ "name": o }))
            .collect();
        let payload = serde_json::json!({
            "type": "new-poll",
            "pollId": poll_id,
            "senderId": lnick,
            "senderName": dname,
            "question": question,
            "answers": answers_json,
        })
        .to_string();
        let xml = format!(
            "<message to='{}' type='groupchat' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/protocol/json-message'>{}</json-message></message>",
            xml_escape_attr(&room_jid),
            xml_esc(&payload)
        );
        self.send_raw(xml).await?;
        let poll = JitsiPoll {
            id: poll_id,
            question: question.to_string(),
            options: options
                .iter()
                .enumerate()
                .map(|(i, label)| JitsiPollOption {
                    id: i as u32,
                    label: label.clone(),
                    votes: 0,
                })
                .collect(),
            voters: HashMap::new(),
            ended: false,
        };
        self.shared.write().await.active_poll = Some(poll.clone());
        let _ = self
            .events_tx
            .send(JitsiEvent::PollUpdated(Some(poll.clone())));
        Ok(poll)
    }

    /// Votes in an active Jitsi MUC JSON poll (`type: "answer-poll"`).
    pub async fn vote_poll(&self, poll_id: &str, option_ids: &[u32]) -> Result<()> {
        let (room_jid, lnick, num_opts) = {
            let s = self.shared.read().await;
            let cnt = s
                .active_poll
                .as_ref()
                .filter(|p| p.id == poll_id)
                .map(|p| p.options.len())
                .unwrap_or(0);
            (s.room_jid.clone(), s.local_nick.clone(), cnt)
        };
        let answers: Vec<bool> = (0..num_opts)
            .map(|i| option_ids.contains(&(i as u32)))
            .collect();
        let payload = serde_json::json!({
            "type": "answer-poll",
            "id": poll_id,
            "answers": answers,
        });
        let xml = format!(
            "<message to='{}' type='groupchat' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/protocol/json-message'>{}</json-message></message>",
            xml_escape_attr(&room_jid),
            xml_esc(&payload.to_string())
        );
        self.send_raw(xml).await?;
        let updated = {
            let mut s = self.shared.write().await;
            apply_jitsi_poll_answer(s.active_poll.as_mut(), &lnick, &payload)
        };
        if let Some(p) = updated {
            let _ = self.events_tx.send(JitsiEvent::PollUpdated(Some(p)));
        }
        Ok(())
    }

    /// Requests creation of a Prosody Jitsi breakout room (`mod_muc_breakout_rooms`).
    pub async fn create_breakout_room(&self, name: &str) -> Result<()> {
        let domain = self.shared.read().await.domain.clone();
        let xml = format!(
            "<message to='breakout.{}' xmlns='jabber:client'><breakout_rooms type='features/breakout-rooms/add' subject='{}'/></message>",
            xml_escape_attr(&domain),
            xml_escape_attr(name)
        );
        self.send_raw(xml).await
    }

    /// Requests removal of a Prosody Jitsi breakout room.
    pub async fn remove_breakout_room(&self, room_jid: &str) -> Result<()> {
        let domain = self.shared.read().await.domain.clone();
        let xml = format!(
            "<message to='breakout.{}' xmlns='jabber:client'><breakout_rooms type='features/breakout-rooms/remove' breakoutRoomJid='{}'/></message>",
            xml_escape_attr(&domain),
            xml_escape_attr(room_jid)
        );
        self.send_raw(xml).await
    }

    /// Moves a participant (`participant_id`: MUC nick, `room/nick`, or full JID) into a target
    /// Prosody breakout room (`target_room_id`: room id, room JID, or `""` / `"main"` for the
    /// main room) using `mod_muc_breakout_rooms` `features/breakout-rooms/move-to-room`.
    pub async fn move_participant_to_breakout_room(
        &self,
        participant_id: &str,
        target_room_id: &str,
    ) -> Result<()> {
        let (domain, participant_jid, target_room_jid) = {
            let s = self.shared.read().await;
            let nick = participant_id.rsplit('/').next().unwrap_or(participant_id);
            let pjid = s
                .breakout_participant_jids
                .get(participant_id)
                .or_else(|| s.breakout_participant_jids.get(nick))
                .cloned()
                .unwrap_or_else(|| {
                    if participant_id.contains('@') {
                        participant_id.to_string()
                    } else {
                        format!("{}/{}", s.room_jid, participant_id)
                    }
                });
            let tjid = if target_room_id.is_empty() || target_room_id.eq_ignore_ascii_case("main") {
                s.breakout_rooms
                    .iter()
                    .find(|r| r.is_main)
                    .map(|r| r.jid.clone())
                    .unwrap_or_else(|| s.room_jid.clone())
            } else if let Some(room) = s
                .breakout_rooms
                .iter()
                .find(|r| r.id == target_room_id || r.jid == target_room_id)
            {
                room.jid.clone()
            } else if target_room_id.contains('@') {
                target_room_id.to_string()
            } else {
                return Err(JitsiError::Xmpp(format!(
                    "Jitsi breakout room '{target_room_id}' not found"
                )));
            };
            (s.domain.clone(), pjid, tjid)
        };
        let xml = format!(
            "<message to='breakout.{}' xmlns='jabber:client'><breakout_rooms type='features/breakout-rooms/move-to-room' participantJid='{}' roomJid='{}'/></message>",
            xml_escape_attr(&domain),
            xml_escape_attr(&participant_jid),
            xml_escape_attr(&target_room_jid)
        );
        self.send_raw(xml).await
    }

    /// Returns a joinable Jitsi room URL for a given breakout room JID.
    pub async fn breakout_room_join_url(&self, room_id: &str) -> Option<String> {
        let s = self.shared.read().await;
        let url = s.url.as_ref()?;
        let room = s
            .breakout_rooms
            .iter()
            .find(|r| r.id == room_id || r.jid == room_id)?;
        let target = if room.jid.contains('@') {
            room.jid.as_str()
        } else {
            room.id.as_str()
        };
        Some(url.breakout_join_url(target))
    }

    pub async fn leave(&self) -> Result<()> {
        if let Some(conn) = self.conn.lock().await.take() {
            conn.leaving
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let (rjid, lnick, joined) = {
                let s = self.shared.read().await;
                (s.room_jid.clone(), s.local_nick.clone(), s.joined_muc)
            };
            if joined && !rjid.is_empty() && !lnick.is_empty() {
                let _ = conn
                    .ws_tx
                    .send(format!(
                        "<presence to='{}/{}' type='unavailable' xmlns='jabber:client'/>",
                        xml_escape_attr(&rjid),
                        xml_escape_attr(&lnick)
                    ))
                    .await;
            }
            let _ = conn
                .ws_tx
                .send("<close xmlns='urn:ietf:params:xml:ns:xmpp-framing'/>".to_string())
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            drop(conn);
        }
        {
            let mut s = self.shared.write().await;
            s.joined_muc = false;
            s.participants.clear();
            s.lobby_room_jid = None;
            s.lobby_real_jids.clear();
            s.active_poll = None;
            s.breakout_rooms.clear();
            s.breakout_participant_jids.clear();
            s.stun_urls.clear();
            s.last_jingle_offer = None;
            s.pending_source_adds.clear();
        }
        let _ = self
            .events_tx
            .send(JitsiEvent::StateChanged(JitsiState::Left));
        Ok(())
    }
}

pub(super) fn build_muc_presence(
    room_jid: &str,
    nick: &str,
    display_name: &str,
    audio_muted: bool,
    video_muted: bool,
    hand_raised_ts: Option<i64>,
) -> String {
    build_muc_presence_with_password(
        room_jid,
        nick,
        display_name,
        audio_muted,
        video_muted,
        hand_raised_ts,
        None,
    )
}

pub(super) fn build_muc_presence_with_password(
    room_jid: &str,
    nick: &str,
    display_name: &str,
    audio_muted: bool,
    video_muted: bool,
    hand_raised_ts: Option<i64>,
    password: Option<&str>,
) -> String {
    let hand_el = match hand_raised_ts {
        Some(ts) => format!("<jitsi_participant_raisedHand>{ts}</jitsi_participant_raisedHand>"),
        None => "<jitsi_participant_raisedHand/>".to_string(),
    };
    let muc_x = match password {
        Some(pw) => format!(
            "<x xmlns='http://jabber.org/protocol/muc'><password>{}</password></x>",
            xml_esc(pw)
        ),
        None => "<x xmlns='http://jabber.org/protocol/muc'/>".to_string(),
    };
    let stats_id = derive_jitsi_stats_id(nick);
    format!(
        "<presence to='{}/{}' xmlns='jabber:client'>\
         {muc_x}\
         <c hash='sha-1' node='https://jitsi.org/jitsi-meet' ver='jm2026v1' xmlns='http://jabber.org/protocol/caps'/>\
         <stats-id>{}</stats-id>\
         <nick xmlns='http://jabber.org/protocol/nick'>{}</nick>\
         <audiomuted>{}</audiomuted>\
         <videomuted>{}</videomuted>\
         {hand_el}\
         </presence>",
        xml_escape_attr(room_jid),
        xml_escape_attr(nick),
        xml_esc(&stats_id),
        xml_esc(display_name),
        audio_muted,
        video_muted,
    )
}

/// Generates a `lib-jitsi-meet`-style session `<stats-id>` (`<FirstName>-<3-alnum>`, e.g.
/// `Maya-K4p`) deterministically from the participant's endpoint ID so every presence stanza
/// within a conference carries a consistent stats-id.
pub(super) fn derive_jitsi_stats_id(nick: &str) -> String {
    const NAMES: [&str; 16] = [
        "Aria", "Cora", "Elena", "Finn", "Iris", "Jude", "Lila", "Milo", "Nora", "Owen", "Ruby",
        "Theo", "Vera", "Wren", "Zara", "Liam",
    ];
    const ALNUM: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut h: u64 = 0xcbf29ce484222325;
    for b in nick.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let name = NAMES[(h as usize) % NAMES.len()];
    let c1 = ALNUM[((h >> 8) as usize) % ALNUM.len()] as char;
    let c2 = ALNUM[((h >> 16) as usize) % ALNUM.len()] as char;
    let c3 = ALNUM[((h >> 24) as usize) % ALNUM.len()] as char;
    format!("{name}-{c1}{c2}{c3}")
}

pub(super) fn extract_stun_urls(js: &str) -> Vec<String> {
    let Ok(re) = Regex::new(r#"['"](stuns?:[^'"]+)['"]"#) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for cap in re.captures_iter(js) {
        if let Some(m) = cap.get(1) {
            let url = m.as_str().trim().to_string();
            if !url.is_empty() && !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

pub fn parse_jitsi_new_poll(v: &serde_json::Value) -> Option<JitsiPoll> {
    let id = v
        .get("pollId")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let question = v
        .get("question")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let options = v
        .get("answers")
        .and_then(serde_json::Value::as_array)?
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let label = a
                .get("name")
                .and_then(serde_json::Value::as_str)
                .or_else(|| a.as_str())
                .unwrap_or("Option")
                .to_string();
            JitsiPollOption {
                id: i as u32,
                label,
                votes: 0,
            }
        })
        .collect();
    Some(JitsiPoll {
        id,
        question,
        options,
        voters: HashMap::new(),
        ended: false,
    })
}

pub fn apply_jitsi_poll_answer(
    active: Option<&mut JitsiPoll>,
    voter_nick: &str,
    v: &serde_json::Value,
) -> Option<JitsiPoll> {
    let poll = active?;
    let pid = v.get("id").and_then(serde_json::Value::as_str)?;
    if poll.id != pid {
        return None;
    }
    let answers: Vec<bool> = v
        .get("answers")
        .and_then(serde_json::Value::as_array)?
        .iter()
        .map(|b| b.as_bool().unwrap_or(false))
        .collect();
    poll.voters.insert(voter_nick.to_string(), answers);
    for (idx, opt) in poll.options.iter_mut().enumerate() {
        opt.votes = poll
            .voters
            .values()
            .filter(|a| a.get(idx).copied().unwrap_or(false))
            .count() as u32;
    }
    Some(poll.clone())
}

pub fn parse_jitsi_breakout_rooms(v: &serde_json::Value) -> Option<Vec<JitsiBreakoutRoom>> {
    let rooms_obj = v.get("rooms").and_then(serde_json::Value::as_object)?;
    let mut rooms = Vec::new();
    for (key, val) in rooms_obj {
        let id = val
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(key.as_str())
            .to_string();
        let full_jid = val
            .get("jid")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(key.as_str())
            .to_string();
        let name = val
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Breakout Room")
            .to_string();
        let is_main = val
            .get("isMainRoom")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let participants = val
            .get("participants")
            .and_then(serde_json::Value::as_object)
            .map(|pm| {
                pm.iter()
                    .map(|(pjid, pv)| {
                        let nick = pjid.rsplit('/').next().unwrap_or(pjid.as_str()).to_string();
                        let pname = pv
                            .get("displayName")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or(nick.as_str())
                            .to_string();
                        (nick, pname)
                    })
                    .collect()
            })
            .unwrap_or_default();
        rooms.push(JitsiBreakoutRoom {
            id,
            jid: full_jid,
            name,
            is_main,
            participants,
        });
    }
    rooms.sort_by(|a, b| a.name.cmp(&b.name));
    Some(rooms)
}

/// Extracts real full XMPP JIDs (`occupant.jid`) from Prosody `features/breakout-rooms/update`
/// payloads, keyed by both full room-nick (`room@muc/nick`) and short MUC nick (`nick`).
pub(super) fn parse_jitsi_breakout_participant_jids(
    v: &serde_json::Value,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(rooms_obj) = v.get("rooms").and_then(serde_json::Value::as_object) else {
        return out;
    };
    for val in rooms_obj.values() {
        let Some(pm) = val
            .get("participants")
            .and_then(serde_json::Value::as_object)
        else {
            continue;
        };
        for (pjid, pv) in pm {
            let Some(real_jid) = pv
                .get("jid")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            out.insert(pjid.clone(), real_jid.to_string());
            if let Some(nick) = pjid.rsplit('/').next().filter(|n| !n.is_empty()) {
                out.insert(nick.to_string(), real_jid.to_string());
            }
        }
    }
    out
}

pub(super) fn extract_js_string(js: &str, key: &str) -> Option<String> {
    // 1. Handle JS assignment expressions including Jitsi's `'muc.' + subdomain + 'meet.jitsi'`
    //    and `'wss://host/' + subdir + 'xmpp-websocket'` concatenations.
    let assign_pat = format!(r#"(?m)(?:^|[\s.;])(?:[\w.]+\.)?{key}\s*=\s*([^\r\n;]+)"#);
    if let Ok(re) = Regex::new(&assign_pat)
        && let Some(cap) = re.captures(js)
        && let Some(rhs) = cap.get(1)
    {
        let lit_re = Regex::new(r#"['"]([^'"]*)['"]"#).ok()?;
        let combined: String = lit_re
            .captures_iter(rhs.as_str())
            .filter_map(|c| c.get(1).map(|m| m.as_str()))
            .collect();
        if !combined.trim().is_empty() {
            return Some(combined.trim().to_string());
        }
    }
    // 2. Handle JS object literal properties (`domain: 'meet.jitsi'`)
    let pattern = format!(r#"(?m)(?:^|[\s{{,])['"]?{key}['"]?\s*:\s*['"]([^'"]+)['"]"#);
    let re = Regex::new(&pattern).ok()?;
    re.captures(js)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(super) fn redact_url_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

pub(super) fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn xml_escape_attr(s: &str) -> String {
    xml_esc(s).replace('\'', "&apos;").replace('"', "&quot;")
}

/// Snaps a requested UI tile height in pixels to a standard JVB simulcast/constraint rung.
pub fn snap_jvb_height(height: u32, visible: bool) -> u32 {
    if !visible || height == 0 {
        0
    } else if height <= 200 {
        180
    } else if height <= 420 {
        360
    } else if height <= 800 {
        720
    } else {
        1080
    }
}

/// Builds a JVB Colibri `ReceiverVideoConstraints` JSON message from per-participant viewport
/// tuples `(endpoint_nick, height_px, visible, priority)`.
pub fn build_colibri_receiver_constraints(
    viewports: &[(String, u32, bool, u8)],
    default_max_height: u32,
    default_last_n: usize,
) -> serde_json::Value {
    let mut constraints = serde_json::Map::new();
    let mut on_stage: Vec<serde_json::Value> = Vec::new();
    let mut visible_count = 0usize;

    for (nick, height, visible, priority) in viewports {
        let source_name = if nick
            .rsplit_once("-v")
            .is_some_and(|(_, idx)| !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()))
        {
            nick.clone()
        } else {
            format!("{nick}-v0")
        };
        let max_h = snap_jvb_height(*height, *visible);
        constraints.insert(
            source_name.clone(),
            serde_json::json!({ "maxHeight": max_h }),
        );
        if *visible && max_h > 0 {
            visible_count += 1;
            if *priority > 0 {
                on_stage.push(serde_json::Value::String(source_name));
            }
        }
    }

    let last_n = if viewports.is_empty() {
        default_last_n
    } else {
        visible_count.min(25)
    };

    let mut obj = serde_json::json!({
        "colibriClass": "ReceiverVideoConstraints",
        "defaultConstraints": { "maxHeight": default_max_height },
        "lastN": last_n,
    });
    if !constraints.is_empty() {
        obj["constraints"] = serde_json::Value::Object(constraints);
    }
    if !on_stage.is_empty() {
        obj["onStageSources"] = serde_json::Value::Array(on_stage.clone());
        obj["selectedSources"] = serde_json::Value::Array(on_stage);
    }
    obj
}

/// Parses a JVB Colibri `SenderVideoConstraints` message and returns its `idealHeight` ceiling.
pub fn parse_colibri_sender_constraints(raw_json: &str) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    if v.get("colibriClass").and_then(serde_json::Value::as_str) != Some("SenderVideoConstraints") {
        return None;
    }
    v.pointer("/videoConstraints/idealHeight")
        .and_then(serde_json::Value::as_u64)
        .map(|h| h as u32)
}

/// Parses a JVB Colibri `DominantSpeakerEndpointChangeEvent` message and returns the endpoint ID
/// (MUC nick) of the current dominant speaker.
pub fn parse_colibri_dominant_speaker(raw_json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    if v.get("colibriClass").and_then(serde_json::Value::as_str)
        != Some("DominantSpeakerEndpointChangeEvent")
    {
        return None;
    }
    v.get("dominantSpeakerEndpoint")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn build_disco_info_reply(iq_id: &str, iq_from: &str, node: Option<&str>) -> String {
    let node_attr = node
        .map(|n| format!(" node='{}'", xml_escape_attr(n)))
        .unwrap_or_default();
    format!(
        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'>\
         <query xmlns='http://jabber.org/protocol/disco#info'{node_attr}>\
         <identity category='client' name='Jitsi Meet' type='web'/>\
         <feature var='http://jabber.org/protocol/caps'/>\
         <feature var='http://jitsi.org/json-encoded-sources'/>\
         <feature var='http://jitsi.org/receive-multiple-video-streams'/>\
         <feature var='http://jitsi.org/remb'/>\
         <feature var='http://jitsi.org/source-name'/>\
         <feature var='http://jitsi.org/tcc'/>\
         <feature var='http://jitsi.org/visitors-1'/>\
         <feature var='https://jitsi.org/meet/e2ee'/>\
         <feature var='urn:ietf:rfc:4588'/>\
         <feature var='urn:xmpp:jingle:1'/>\
         <feature var='urn:xmpp:jingle:apps:dtls:0'/>\
         <feature var='urn:xmpp:jingle:apps:rtp:1'/>\
         <feature var='urn:xmpp:jingle:apps:rtp:audio'/>\
         <feature var='urn:xmpp:jingle:apps:rtp:video'/>\
         <feature var='urn:xmpp:jingle:transports:dtls-sctp:1'/>\
         <feature var='urn:xmpp:jingle:transports:ice-udp:1'/>\
         <feature var='urn:xmpp:rayo:client:1'/>\
         </query></iq>",
        xml_escape_attr(iq_id),
        xml_escape_attr(iq_from)
    )
}
