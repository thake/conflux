use super::*;

impl JitsiClient {
    pub async fn join(&self, raw_url: &str, display_name: &str) -> Result<()> {
        let (parsed, cfg) = self.probe(raw_url).await?;
        let _ = self
            .events_tx
            .send(JitsiEvent::StateChanged(JitsiState::Connecting));

        let local_nick = Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect::<String>();
        let muc_domain = parsed
            .muc_domain_override
            .as_deref()
            .filter(|d| {
                d.starts_with("breakout.")
                    && d.ends_with(&format!(".{}", cfg.domain.to_ascii_lowercase()))
            })
            .unwrap_or(&cfg.muc_domain);
        let room_jid = format!("{}@{}", parsed.room, muc_domain);
        let name_clean = if display_name.trim().is_empty() {
            "Fellow Jitster".to_string()
        } else {
            display_name.trim().to_string()
        };

        {
            let mut s = self.shared.write().await;
            s.url = Some(parsed.clone());
            s.domain = cfg.domain.clone();
            s.muc_domain = cfg.muc_domain.clone();
            s.room_jid = room_jid.clone();
            s.local_nick = local_nick.clone();
            s.display_name = name_clean.clone();
            s.joined_muc = false;
            s.participants.clear();
            s.last_jingle_offer = None;
            s.accepted_jingle_sid = None;
            s.pending_source_adds.clear();
            s.audio_muted = true;
            s.video_muted = true;
            s.hand_raised_ts = None;
            s.stun_urls = cfg.stun_urls.clone();
            s.lobby_room_jid = None;
            s.lobby_real_jids.clear();
            s.active_poll = None;
            s.breakout_rooms.clear();
            s.breakout_participant_jids.clear();
        }

        // Official `lib-jitsi-meet` appends `?room=<room>` so Prosody populates
        // `session.jitsi_web_query_room` (required by `mod_muc_breakout_rooms` & lobby modules).
        let ws_with_room = if cfg.ws_url.contains("room=") {
            cfg.ws_url.clone()
        } else if cfg.ws_url.contains('?') {
            format!("{}&room={}", cfg.ws_url, parsed.room)
        } else {
            format!("{}?room={}", cfg.ws_url, parsed.room)
        };
        let req = build_jitsi_ws_request(&ws_with_room, Some("xmpp"))?;

        let safe_ws = redact_url_query(&ws_with_room);
        let mut ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
        ws_cfg.max_message_size = Some(4 * 1024 * 1024);
        ws_cfg.max_frame_size = Some(1024 * 1024);
        let (ws_stream, _) = conflux_common::proxy::connect_ws_with_proxy(
            req,
            Some(ws_cfg),
            conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
        )
        .await
        .map_err(|e| JitsiError::WebSocket(format!("connect {safe_ws}: {e}")))?;

        info!(ws = %safe_ws, room = %room_jid, nick = %local_nick, "Connected to Jitsi XMPP WebSocket");

        let (mut sink, mut stream) = ws_stream.split();
        let (ws_tx, mut ws_rx) = mpsc::channel::<String>(128);
        let leaving = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let leaving_bg = Arc::clone(&leaving);

        let domain = cfg.domain.clone();
        let events_tx = self.events_tx.clone();
        let shared = Arc::clone(&self.shared);
        let ws_tx_bg = ws_tx.clone();

        // Send initial RFC 7395 XMPP stream open
        let open_frame = format!(
            "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' to='{}' version='1.0'/>",
            xml_escape_attr(&domain)
        );
        let _ = sink.send(Message::Text(open_frame.into())).await;

        let task = tokio::spawn(async move {
            let mut authed = false;
            let mut bound = false;
            let mut joined_muc = false;
            let mut connected_emitted = false;
            let mut last_is_moderator: Option<bool> = None;
            let mut terminal_state_sent = false;
            let mut ping_iv = tokio::time::interval(std::time::Duration::from_secs(20));
            ping_iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ping_iv.tick().await;
            let mut last_rx = tokio::time::Instant::now();

            loop {
                tokio::select! {
                    _ = ping_iv.tick() => {
                        if last_rx.elapsed() >= std::time::Duration::from_secs(50) {
                            warn!("Jitsi XMPP WebSocket silent for >50 s (half-open socket); disconnecting");
                            let _ = events_tx.send(JitsiEvent::Error(
                                "Jitsi signaling connection timed out".into(),
                            ));
                            break;
                        }
                        let ping_id = format!("ping-{}", Uuid::new_v4().simple());
                        let ping_iq = format!(
                            "<iq id='{ping_id}' to='{}' type='get' xmlns='jabber:client'><ping xmlns='urn:xmpp:ping'/></iq>",
                            xml_escape_attr(&domain)
                        );
                        if sink.send(Message::Text(ping_iq.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(outbound) = ws_rx.recv() => {
                        if sink.send(Message::Text(outbound.into())).await.is_err() {
                            break;
                        }
                    }
                    incoming = stream.next() => {
                        let Some(frame_res) = incoming else {
                            break;
                        };
                        let Ok(frame) = frame_res else {
                            break;
                        };
                        last_rx = tokio::time::Instant::now();
                        let text = match frame {
                            Message::Text(t) => t.to_string(),
                            Message::Ping(p) => {
                                let _ = sink.send(Message::Pong(p)).await;
                                continue;
                            }
                            Message::Close(_) => break,
                            _ => continue,
                        };
                        let redacted_preview = if text.contains("<password") {
                            "<redacted stanza containing password>".to_string()
                        } else {
                            text.chars().take(240).collect::<String>()
                        };
                        debug!(stanza = %redacted_preview, "Jitsi XMPP RX");

                        let Ok(doc) = Document::parse(&text) else {
                            continue;
                        };
                        let root = doc.root_element();
                        match root.tag_name().name() {
                            "features" => {
                                if !authed {
                                    let auth = "<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='ANONYMOUS'/>";
                                    let _ = ws_tx_bg.send(auth.to_string()).await;
                                } else if !bound {
                                    let bind_iq = "<iq id='bind-1' type='set' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></iq>";
                                    let _ = ws_tx_bg.send(bind_iq.to_string()).await;
                                }
                            }
                            "success" => {
                                authed = true;
                                let reopen = format!(
                                    "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' to='{}' version='1.0'/>",
                                    xml_escape_attr(&domain)
                                );
                                let _ = ws_tx_bg.send(reopen).await;
                            }
                            "failure" => {
                                let _ = events_tx.send(JitsiEvent::Error("Jitsi XMPP SASL authentication failed".into()));
                                let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Failed("SASL auth failed".into())));
                                terminal_state_sent = true;
                                break;
                            }
                            "iq" => {
                                let iq_id = root.attribute("id").unwrap_or("");
                                let iq_type = root.attribute("type").unwrap_or("");
                                let iq_from = root.attribute("from").unwrap_or("");

                                // 1. Resource bind response -> allocate focus + join MUC!
                                if iq_id == "bind-1" && iq_type == "result" {
                                    if let Some(jid_node) = root
                                        .descendants()
                                        .find(|n| n.is_element() && n.tag_name().name() == "jid")
                                        && let Some(jid) = jid_node.text()
                                    {
                                        let jid_trimmed = jid.trim();
                                        let mut s = shared.write().await;
                                        s.local_jid = jid_trimmed.to_string();
                                        // Match official `lib-jitsi-meet`: derive the 8-hex MUC
                                        // endpoint ID from the anonymous bare JID UUID prefix
                                        // (`ad36654a-156f-...` -> `ad36654a`).
                                        if let Some(prefix) = jid_trimmed
                                            .split('@')
                                            .next()
                                            .filter(|local| local.len() >= 8 && local.contains('-'))
                                            .and_then(|local| local.split('-').next())
                                            .filter(|p| p.len() == 8 && p.chars().all(|c| c.is_ascii_hexdigit()))
                                        {
                                            s.local_nick = prefix.to_ascii_lowercase();
                                        }
                                        let bound_nick = s.local_nick.clone();
                                        info!(local_jid = %jid_trimmed, local_nick = %bound_nick, "Jitsi XMPP resource bound");
                                        if !bound_nick.is_empty() {
                                            let _ = events_tx.send(JitsiEvent::SelfNick(bound_nick));
                                        }
                                    }
                                    bound = true;
                                    let extdisco_iq = format!(
                                        "<iq id='extdisco-1' to='{}' type='get' xmlns='jabber:client'><services xmlns='urn:xmpp:extdisco:2'/></iq>",
                                        xml_escape_attr(&domain)
                                    );
                                    let _ = ws_tx_bg.send(extdisco_iq).await;
                                    // Send Jicofo conference allocation IQ first (matching lib-jitsi-meet);
                                    // MUC presence is sent once Jicofo replies `<iq id='conf-1' type='result'>`.
                                    let rjid = shared.read().await.room_jid.clone();
                                    let conf_iq = format!(
                                        "<iq id='conf-1' to='focus.{}' type='set' xmlns='jabber:client'>\
                                         <conference xmlns='http://jitsi.org/protocol/focus' room='{}'/></iq>",
                                        xml_escape_attr(&domain),
                                        xml_escape_attr(&rjid)
                                    );
                                    let _ = ws_tx_bg.send(conf_iq).await;
                                    continue;
                                }

                                if iq_type == "result" && iq_id == "extdisco-1" {
                                    apply_extdisco_services(root, &shared).await;
                                    continue;
                                }
                                // 1a. Jicofo confirmed conference allocation -> join XEP-0045 MUC now
                                if iq_type == "result" && iq_id == "conf-1" && !joined_muc {
                                    let (rjid, dname, lnick, room_pw, am, vm, hr) = {
                                        let mut s = shared.write().await;
                                        s.joined_muc = true;
                                        (
                                            s.room_jid.clone(),
                                            s.display_name.clone(),
                                            s.local_nick.clone(),
                                            s.url.as_ref().and_then(|u| u.password.clone()),
                                            s.audio_muted,
                                            s.video_muted,
                                            s.hand_raised_ts,
                                        )
                                    };
                                    let pres = build_muc_presence_with_password(
                                        &rjid,
                                        &lnick,
                                        &dname,
                                        am,
                                        vm,
                                        hr,
                                        room_pw.as_deref(),
                                    );
                                    let _ = ws_tx_bg.send(pres).await;
                                    joined_muc = true;
                                    continue;
                                }

                                // 1b. Surface Jicofo conference focus errors (auth / lobby required)
                                if iq_type == "error" && iq_id == "conf-1" {
                                    let err_msg = format!(
                                        "Jitsi conference focus rejected room join ({})",
                                        iq_from
                                    );
                                    tracing::warn!("{err_msg}");
                                    let _ = events_tx.send(JitsiEvent::Error(err_msg.clone()));
                                    let _ = events_tx.send(JitsiEvent::StateChanged(
                                        JitsiState::Failed(err_msg),
                                    ));
                                    terminal_state_sent = true;
                                    break;
                                }

                                // 2. Respond to server ping IQs
                                if iq_type == "get"
                                    && root.children().any(|n| n.is_element() && n.tag_name().name() == "ping")
                                {
                                    let pong = format!(
                                        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'/>",
                                        xml_escape_attr(iq_id),
                                        xml_escape_attr(iq_from)
                                    );
                                    let _ = ws_tx_bg.send(pong).await;
                                    continue;
                                }

                                // 2b. Respond to XEP-0030 / XEP-0115 disco#info feature discovery from Jicofo
                                if iq_type == "get"
                                    && let Some(q) = root.children().find(|n| {
                                        n.is_element()
                                            && n.tag_name().name() == "query"
                                            && n.tag_name().namespace()
                                                == Some("http://jabber.org/protocol/disco#info")
                                    })
                                {
                                    let disco_reply =
                                        build_disco_info_reply(iq_id, iq_from, q.attribute("node"));
                                    let _ = ws_tx_bg.send(disco_reply).await;
                                    continue;
                                }

                                // 3. Incoming moderator mute request
                                if iq_type == "set"
                                    && let Some(mute_node) = root
                                        .children()
                                        .find(|n| n.is_element() && n.tag_name().name() == "mute")
                                {
                                    let muted = mute_node.text().unwrap_or("true").trim() != "false";
                                    let ack = format!(
                                        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'/>",
                                        xml_escape_attr(iq_id),
                                        xml_escape_attr(iq_from)
                                    );
                                    let _ = ws_tx_bg.send(ack).await;
                                    let _ = events_tx.send(JitsiEvent::LocalAudioMuted(muted));
                                    continue;
                                }

                                // 4. Incoming Jingle IQ (`session-initiate`, `source-add`, `source-remove`, `session-terminate`)
                                if iq_type == "set"
                                    && let Some(jingle) = parse_jingle_iq(&text)
                                {
                                    let is_trusted_focus = jingle.from.ends_with("/focus")
                                        || jingle.from.starts_with("focus@")
                                        || jingle.from.starts_with("focus.");
                                    if !is_trusted_focus {
                                        warn!(
                                            from = %jingle.from,
                                            action = %jingle.action,
                                            "Ignoring Jingle IQ from non-focus XMPP sender"
                                        );
                                        continue;
                                    }
                                    // Acknowledge Jingle IQ receipt per XEP-0166
                                    let ack = format!(
                                        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'/>",
                                        xml_escape_attr(&jingle.iq_id),
                                        xml_escape_attr(&jingle.from)
                                    );
                                    let _ = ws_tx_bg.send(ack).await;

                                    match jingle.action.as_str() {
                                        "session-initiate" => {
                                            info!(sid = %jingle.sid, contents = jingle.contents.len(), "Received Jitsi Jingle session-initiate");
                                            {
                                                let mut s = shared.write().await;
                                                s.last_jingle_offer = Some(jingle.clone());
                                                s.pending_source_adds.clear();
                                            }
                                            let _ = events_tx.send(JitsiEvent::JingleOffer(jingle));
                                        }
                                        "source-add" => {
                                            shared.write().await.pending_source_adds.push(jingle.clone());
                                            let _ = events_tx.send(JitsiEvent::JingleSourceAdd(jingle));
                                        }
                                        "source-remove" => {
                                            // Prune removed SSRCs from pending_source_adds so it never grows unboundedly
                                            let removed_ssrcs: std::collections::HashSet<String> = jingle
                                                .contents
                                                .iter()
                                                .flat_map(|c| c.ssrcs.iter().map(|s| s.ssrc.clone()))
                                                .collect();
                                            if !removed_ssrcs.is_empty() {
                                                let mut s = shared.write().await;
                                                for sa in &mut s.pending_source_adds {
                                                    for c in &mut sa.contents {
                                                        c.ssrcs.retain(|src| !removed_ssrcs.contains(&src.ssrc));
                                                    }
                                                    sa.contents.retain(|c| !c.ssrcs.is_empty());
                                                }
                                                s.pending_source_adds.retain(|sa| !sa.contents.is_empty());
                                            }
                                            let _ = events_tx.send(JitsiEvent::JingleSourceRemove(jingle));
                                        }
                                        "session-terminate" => {
                                            {
                                                let mut s = shared.write().await;
                                                s.last_jingle_offer = None;
                                                s.pending_source_adds.clear();
                                            }
                                            let _ = events_tx.send(JitsiEvent::JingleTerminated {
                                                sid: jingle.sid,
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            "presence" => {
                                let from = root.attribute("from").unwrap_or("");
                                let ptype = root.attribute("type").unwrap_or("");
                                let Some((bare, nick)) = from.split_once('/') else {
                                    continue;
                                };
                                let (rjid, lnick, lobby_jid_cur) = {
                                    let s = shared.read().await;
                                    (
                                        s.room_jid.clone(),
                                        s.local_nick.clone(),
                                        s.lobby_room_jid.clone(),
                                    )
                                };
                                let is_lobby_room = lobby_jid_cur
                                    .as_deref()
                                    .is_some_and(|lj| bare.eq_ignore_ascii_case(lj));
                                if !bare.eq_ignore_ascii_case(&rjid) && !is_lobby_room {
                                    continue;
                                }
                                // Skip Jicofo's hidden `focus` bot from the human roster
                                if nick.eq_ignore_ascii_case("focus") {
                                    continue;
                                }

                                if is_lobby_room {
                                    if ptype == "unavailable" {
                                        if nick == lnick {
                                            if let Some(exit) = check_self_muc_unavailable(root) {
                                                if connected_emitted {
                                                    let mut s = shared.write().await;
                                                    drain_jitsi_lobby_guests(&mut s, &events_tx);
                                                } else {
                                                    shared.write().await.lobby_room_jid = None;
                                                    emit_self_muc_exit(exit, true, &events_tx);
                                                    terminal_state_sent = true;
                                                    break;
                                                }
                                            }
                                        } else {
                                            let mut s = shared.write().await;
                                            s.lobby_real_jids.remove(nick);
                                            let was_in_lobby = s
                                                .participants
                                                .get(nick)
                                                .is_some_and(|p| p.in_lobby);
                                            if was_in_lobby {
                                                s.participants.remove(nick);
                                            }
                                            drop(s);
                                            if was_in_lobby {
                                                let _ = events_tx.send(
                                                    JitsiEvent::ParticipantLeft {
                                                        nick: nick.to_string(),
                                                    },
                                                );
                                            }
                                        }
                                    } else if nick != lnick {
                                        let real_jid = root
                                            .descendants()
                                            .find(|n| {
                                                n.is_element()
                                                    && n.tag_name().name() == "item"
                                                    && n.attribute("jid").is_some()
                                            })
                                            .and_then(|n| n.attribute("jid"))
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_string);
                                        let display = root
                                            .children()
                                            .find(|n| n.is_element() && n.tag_name().name() == "nick")
                                            .and_then(|n| n.text())
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or(nick)
                                            .to_string();
                                        let p = JitsiParticipant {
                                            nick: nick.to_string(),
                                            display_name: display,
                                            is_moderator: false,
                                            in_lobby: true,
                                            audio_muted: true,
                                            video_muted: true,
                                            hand_raised: false,
                                        };
                                        let prev = {
                                            let mut s = shared.write().await;
                                            if s.participants
                                                .get(nick)
                                                .is_some_and(|cur| !cur.in_lobby)
                                            {
                                                continue;
                                            }
                                            if let Some(rjid_guest) = real_jid {
                                                s.lobby_real_jids
                                                    .insert(nick.to_string(), rjid_guest);
                                            }
                                            s.participants.insert(nick.to_string(), p.clone())
                                        };
                                        match prev {
                                            None => {
                                                let _ = events_tx
                                                    .send(JitsiEvent::ParticipantJoined(p));
                                            }
                                            Some(_) => {
                                                let _ = events_tx
                                                    .send(JitsiEvent::ParticipantUpdated(p));
                                            }
                                        }
                                    }
                                    continue;
                                }

                                if ptype == "error" && nick == lnick {
                                    // Prosody Lobby (`mod_muc_lobby_rooms`): `<error><registration-required/><lobbyroom>...</lobbyroom></error>`
                                    let lobby_jid = root
                                        .descendants()
                                        .find(|n| n.is_element() && n.tag_name().name() == "lobbyroom")
                                        .and_then(|n| n.text())
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string);
                                    if let Some(ljid) = lobby_jid {
                                        let dname = {
                                            let mut s = shared.write().await;
                                            s.lobby_room_jid = Some(ljid.clone());
                                            s.last_jingle_offer = None;
                                            s.accepted_jingle_sid = None;
                                            s.pending_source_adds.clear();
                                            s.display_name.clone()
                                        };
                                        info!(lobby = %ljid, "Jitsi Prosody Lobby required; entering waiting room");
                                        connected_emitted = false;
                                        let pres = build_muc_presence(&ljid, &lnick, &dname, true, true, None);
                                        let _ = ws_tx_bg.send(pres).await;
                                        let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::InLobby));
                                    } else {
                                        let needs_password = root.descendants().any(|n| {
                                            n.is_element()
                                                && n.tag_name().name() == "not-authorized"
                                        });
                                        let reason = if needs_password {
                                            "Room password required (not-authorized)".into()
                                        } else {
                                            "Entry rejected by Jitsi room".into()
                                        };
                                        let _ = events_tx.send(JitsiEvent::StateChanged(
                                            JitsiState::Denied(reason),
                                        ));
                                        terminal_state_sent = true;
                                        break;
                                    }
                                    continue;
                                }

                                if ptype == "unavailable" {
                                    if nick != lnick {
                                        let mut s = shared.write().await;
                                        s.participants.remove(nick);
                                        s.lobby_real_jids.remove(nick);
                                        let suffix = format!("/{nick}");
                                        for sa in &mut s.pending_source_adds {
                                            for c in &mut sa.contents {
                                                c.ssrcs.retain(|src| {
                                                    src.owner.as_deref().is_none_or(|o| {
                                                        o != nick && !o.ends_with(&suffix)
                                                    })
                                                });
                                            }
                                            sa.contents.retain(|c| !c.ssrcs.is_empty());
                                        }
                                        s.pending_source_adds
                                            .retain(|sa| !sa.contents.is_empty());
                                        drop(s);
                                        let _ = events_tx.send(JitsiEvent::ParticipantLeft {
                                            nick: nick.to_string(),
                                        });
                                    } else if let Some(exit) = check_self_muc_unavailable(root) {
                                        emit_self_muc_exit(exit, false, &events_tx);
                                        terminal_state_sent = true;
                                        break;
                                    }
                                    continue;
                                }

                                let role_str = root
                                    .descendants()
                                    .find(|n| n.is_element() && n.tag_name().name() == "item")
                                    .and_then(|n| n.attribute("role"))
                                    .unwrap_or("participant");
                                let is_mod = role_str.eq_ignore_ascii_case("moderator");

                                if nick == lnick {
                                    let demoted = last_is_moderator == Some(true) && !is_mod;
                                    {
                                        let mut s = shared.write().await;
                                        s.is_moderator = is_mod;
                                        if demoted {
                                            drain_jitsi_lobby_guests(&mut s, &events_tx);
                                        }
                                    }
                                    if joined_muc && !connected_emitted {
                                        connected_emitted = true;
                                        last_is_moderator = Some(is_mod);
                                        let _ = events_tx
                                            .send(JitsiEvent::StateChanged(JitsiState::Connected));
                                    } else if last_is_moderator != Some(is_mod) {
                                        last_is_moderator = Some(is_mod);
                                        let _ = events_tx.send(JitsiEvent::RoleChanged {
                                            is_moderator: is_mod,
                                        });
                                    }
                                    continue;
                                }

                                let display = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "nick")
                                    .and_then(|n| n.text())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(nick)
                                    .to_string();
                                let audio_muted = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "audiomuted")
                                    .and_then(|n| n.text())
                                    .is_some_and(|t| t.trim() == "true");
                                let video_muted = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "videomuted")
                                    .and_then(|n| n.text())
                                    .is_some_and(|t| t.trim() == "true");
                                let hand_raised = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "jitsi_participant_raisedHand")
                                    .and_then(|n| n.text())
                                    .is_some_and(|t| !t.trim().is_empty() && t.trim() != "0");

                                let p = JitsiParticipant {
                                    nick: nick.to_string(),
                                    display_name: display,
                                    is_moderator: is_mod,
                                    in_lobby: false,
                                    audio_muted,
                                    video_muted,
                                    hand_raised,
                                };
                                let prev = {
                                    let mut s = shared.write().await;
                                    s.lobby_real_jids.remove(nick);
                                    s.participants.insert(nick.to_string(), p.clone())
                                };
                                match prev {
                                    None => {
                                        let _ = events_tx.send(JitsiEvent::ParticipantJoined(p));
                                    }
                                    Some(old) if old != p => {
                                        let _ = events_tx.send(JitsiEvent::ParticipantUpdated(p));
                                    }
                                    _ => {}
                                }
                            }
                            "message" => {
                                let from = root.attribute("from").unwrap_or("");
                                let mtype = root.attribute("type").unwrap_or("groupchat");
                                let mid = root
                                    .attribute("id")
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                                let sender_nick = from
                                    .split_once('/')
                                    .map(|(_, r)| r)
                                    .unwrap_or(from)
                                    .to_string();
                                let (lnick, dname, sender_name) = {
                                    let s = shared.read().await;
                                    let sname = if sender_nick == s.local_nick {
                                        s.display_name.clone()
                                    } else {
                                        s.participants
                                            .get(&sender_nick)
                                            .map(|p| p.display_name.clone())
                                            .unwrap_or_else(|| sender_nick.clone())
                                    };
                                    (s.local_nick.clone(), s.display_name.clone(), sname)
                                };

                                // Prosody Lobby admission invite (`<x xmlns='http://jabber.org/protocol/muc#user'><invite .../><password>...</password></x>`)
                                // or lobby denial (`<decline>`).
                                if let Some(muc_x) = root.children().find(|n| {
                                    n.is_element()
                                        && n.tag_name().name() == "x"
                                        && n.tag_name().namespace()
                                            == Some("http://jabber.org/protocol/muc#user")
                                }) {
                                    if muc_x
                                        .children()
                                        .any(|n| n.is_element() && n.tag_name().name() == "invite")
                                    {
                                        let password = muc_x
                                            .children()
                                            .find(|n| n.is_element() && n.tag_name().name() == "password")
                                            .and_then(|n| n.text())
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty());
                                        let (rjid, dname, lnick_now) = {
                                            let mut s = shared.write().await;
                                            s.lobby_room_jid = None;
                                            (s.room_jid.clone(), s.display_name.clone(), s.local_nick.clone())
                                        };
                                        info!(room = %rjid, "Admitted from Jitsi Prosody Lobby; joining main room");
                                        let pres = build_muc_presence_with_password(
                                            &rjid, &lnick_now, &dname, true, true, None, password,
                                        );
                                        let _ = ws_tx_bg.send(pres).await;
                                        continue;
                                    }
                                    if muc_x
                                        .children()
                                        .any(|n| n.is_element() && n.tag_name().name() == "decline")
                                    {
                                        shared.write().await.lobby_room_jid = None;
                                        let _ = events_tx.send(JitsiEvent::StateChanged(
                                            JitsiState::Denied("Host denied entry from Jitsi Lobby".into()),
                                        ));
                                        terminal_state_sent = true;
                                        break;
                                    }
                                }

                                // Check Jitsi JSON-in-XMPP payloads (`<json-message>`): reactions, polls, breakout rooms
                                if let Some(jm) = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "json-message")
                                    .and_then(|n| n.text())
                                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(jm)
                                {
                                    let jtype = v
                                        .get("type")
                                        .and_then(serde_json::Value::as_str)
                                        .unwrap_or("");
                                    match jtype {
                                        "reactions" => {
                                            if let Some(arr) =
                                                v.get("reactions").and_then(serde_json::Value::as_array)
                                            {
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
                                                            sender_nick: sender_nick.clone(),
                                                            sender_name: sender_name.clone(),
                                                            emoji: emoji.to_string(),
                                                        });
                                                    }
                                                }
                                            }
                                            continue;
                                        }
                                        "new-poll" => {
                                            if let Some(poll) = parse_jitsi_new_poll(&v) {
                                                let mut s = shared.write().await;
                                                if s.active_poll
                                                    .as_ref()
                                                    .map(|p| p.id.as_str())
                                                    != Some(poll.id.as_str())
                                                {
                                                    s.active_poll = Some(poll.clone());
                                                    drop(s);
                                                    let _ = events_tx
                                                        .send(JitsiEvent::PollUpdated(Some(poll)));
                                                }
                                            }
                                            continue;
                                        }
                                        "answer-poll" => {
                                            let updated = {
                                                let mut s = shared.write().await;
                                                apply_jitsi_poll_answer(
                                                    s.active_poll.as_mut(),
                                                    &sender_nick,
                                                    &v,
                                                )
                                            };
                                            if let Some(poll) = updated {
                                                let _ = events_tx.send(JitsiEvent::PollUpdated(Some(poll)));
                                            }
                                            continue;
                                        }
                                        "breakout_rooms" | "breakout-rooms" => {
                                            let rjid_now = shared.read().await.room_jid.clone();
                                            let trusted_breakout_sender = from
                                                .eq_ignore_ascii_case(&format!("breakout.{domain}"))
                                                || from == rjid_now
                                                || from.ends_with("/focus")
                                                || from.starts_with("focus.")
                                                || from.starts_with("focus@");
                                            if !trusted_breakout_sender {
                                                warn!(
                                                    %from,
                                                    "Ignoring breakout_rooms directive from untrusted XMPP sender"
                                                );
                                                continue;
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
                                                    let matched = s.breakout_rooms.iter().find(|r| {
                                                        r.jid == target_jid || r.id == target_jid
                                                    });
                                                    let is_main = target_jid == s.room_jid
                                                        || matched.is_some_and(|r| r.is_main);
                                                    let room_id = matched
                                                        .map(|r| r.id.clone())
                                                        .unwrap_or_else(|| {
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
                                                        let slug = target_jid
                                                            .split('@')
                                                            .next()
                                                            .unwrap_or(room_id.as_str());
                                                        if !conflux_common::is_safe_room_slug(slug) {
                                                            warn!(
                                                                %slug,
                                                                "Ignoring Jitsi breakout move-to-room with unsafe room slug"
                                                            );
                                                            continue;
                                                        }
                                                        s.url
                                                            .as_ref()
                                                            .map(|u| u.breakout_join_url(target_jid))
                                                    };
                                                    JitsiEvent::BreakoutMoveRequested {
                                                        room_id,
                                                        room_name,
                                                        join_url,
                                                    }
                                                };
                                                let _ = events_tx.send(move_ev);
                                            } else if let Some(rooms) =
                                                parse_jitsi_breakout_rooms(&v)
                                            {
                                                let jid_map =
                                                    parse_jitsi_breakout_participant_jids(&v);
                                                {
                                                    let mut s = shared.write().await;
                                                    s.breakout_rooms = rooms.clone();
                                                    if !jid_map.is_empty() {
                                                        s.breakout_participant_jids.extend(jid_map);
                                                    }
                                                }
                                                let _ = events_tx
                                                    .send(JitsiEvent::BreakoutRoomsUpdated(rooms));
                                            }
                                            continue;
                                        }
                                        _ => {}
                                    }
                                }

                                // Standard XEP-0045 `<body>` (groupchat or private `chat`)
                                if let Some(body) = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "body")
                                    .and_then(|n| n.text())
                                    .map(str::trim)
                                    .filter(|b| !b.is_empty())
                                {
                                    let is_self = sender_nick == lnick;
                                    let is_private = mtype == "chat";
                                    if is_private && is_self {
                                        continue;
                                    }
                                    let _ = events_tx.send(JitsiEvent::ChatReceived(
                                        JitsiChatMessage {
                                            id: mid,
                                            sender_nick,
                                            sender_name,
                                            text: body.to_string(),
                                            timestamp: Timestamp::now(),
                                            is_self,
                                            recipient_nick: is_private.then_some(lnick),
                                            recipient_name: is_private.then_some(dname),
                                        },
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            if !terminal_state_sent && !leaving_bg.load(std::sync::atomic::Ordering::SeqCst) {
                let msg = if joined_muc {
                    "Connection to Jitsi server lost. Please rejoin."
                } else {
                    "Disconnected from Jitsi server before joining the room."
                };
                let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Failed(msg.into())));
            }
        });

        *self.conn.lock().await = Some(ActiveJitsiConn {
            ws_tx,
            leaving,
            task,
        });
        Ok(())
    }
}
