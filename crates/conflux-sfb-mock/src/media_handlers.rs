use super::*;

pub(super) async fn post_chat_plain(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    body: String,
) -> impl IntoResponse {
    let other_peers = {
        let mut sessions = state.sessions.write().await;
        let Some(rec) = sessions.get(&sid) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let sender_name = rec.display_name.clone();
        let meeting_uri = rec.meeting_uri.clone();
        let other_peers: Vec<String> = sessions
            .iter()
            .filter(|(other_sid, r)| *other_sid != &sid && r.meeting_uri == meeting_uri)
            .map(|(other_sid, _)| other_sid.clone())
            .collect();

        let msg_id = Uuid::new_v4();
        if let Some(sender) = sessions.get_mut(&sid) {
            sender.events.push(json!({
                "link": { "rel": "message", "href": format!("/messages/{msg_id}") },
                "type": "added",
                "_embedded": {
                    "message": {
                        "senderName": sender_name,
                        "senderId": format!("sip:guest-{sid}@mock.local"),
                        "direction": "Outgoing",
                        "text": body
                    }
                }
            }));
            sender.notify.notify_waiters();
        }

        // Broadcast to all other participants in the same meeting room and clear sender's typing indicator
        for peer_sid in &other_peers {
            if let Some(peer) = sessions.get_mut(peer_sid) {
                peer.events.push(json!({
                    "link": {
                        "rel": "participantIsTyping",
                        "href": format!("/typing/{sid}"),
                        "title": sender_name
                    },
                    "type": "deleted"
                }));
                peer.events.push(json!({
                    "link": { "rel": "message", "href": format!("/messages/{msg_id}") },
                    "type": "added",
                    "_embedded": {
                        "message": {
                            "senderName": sender_name,
                            "senderId": format!("sip:guest-{sid}@mock.local"),
                            "direction": "Incoming",
                            "text": body
                        }
                    }
                }));
                peer.notify.notify_waiters();
            }
        }
        other_peers
    };

    // When solo in the room (or auto_reply_bot enabled with no other peers), simulate a friendly
    // typing indicator + reply from the mock host so solo testing feels interactive.
    if state.config.auto_reply_bot && other_peers.is_empty() {
        let state_bg = Arc::clone(&state);
        let sid_bg = sid.clone();
        let reply_text = format!("Received: \"{body}\"");
        tokio::spawn(async move {
            {
                let mut sessions = state_bg.sessions.write().await;
                if let Some(rec) = sessions.get_mut(&sid_bg) {
                    rec.events.push(json!({
                        "link": {
                            "rel": "participantIsTyping",
                            "href": "/typing/org-1",
                            "title": "Alice Organizer (Mock Host)"
                        },
                        "type": "added",
                        "_embedded": {
                            "participantIsTyping": {
                                "_embedded": {
                                    "participant": { "name": "Alice Organizer (Mock Host)" }
                                }
                            }
                        }
                    }));
                    rec.notify.notify_waiters();
                }
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
            let mut sessions = state_bg.sessions.write().await;
            if let Some(rec) = sessions.get_mut(&sid_bg) {
                rec.events.push(json!({
                    "link": {
                        "rel": "participantIsTyping",
                        "href": "/typing/org-1",
                        "title": "Alice Organizer (Mock Host)"
                    },
                    "type": "deleted"
                }));
                rec.events.push(json!({
                    "link": { "rel": "message", "href": format!("/messages/{}", Uuid::new_v4()) },
                    "type": "added",
                    "_embedded": {
                        "message": {
                            "senderName": "Alice Organizer (Mock Host)",
                            "senderId": "sip:alice.organizer@mock.local",
                            "direction": "Incoming",
                            "text": reply_text
                        }
                    }
                }));
                rec.notify.notify_waiters();
            }
        });
    }

    StatusCode::CREATED.into_response()
}

pub(super) async fn post_set_is_typing(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> impl IntoResponse {
    let mut sessions = state.sessions.write().await;
    let Some(rec) = sessions.get(&sid) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let sender_name = rec.display_name.clone();
    let meeting_uri = rec.meeting_uri.clone();
    let other_peers: Vec<String> = sessions
        .iter()
        .filter(|(other_sid, r)| *other_sid != &sid && r.meeting_uri == meeting_uri)
        .map(|(other_sid, _)| other_sid.clone())
        .collect();

    for peer_sid in other_peers {
        if let Some(peer) = sessions.get_mut(&peer_sid) {
            peer.events.push(json!({
                "link": {
                    "rel": "participantIsTyping",
                    "href": format!("/typing/{sid}"),
                    "title": sender_name
                },
                "type": "added",
                "_embedded": {
                    "participantIsTyping": {
                        "_embedded": {
                            "participant": { "name": sender_name }
                        }
                    }
                }
            }));
            peer.notify.notify_waiters();
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

pub(super) async fn post_media(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Json(req): Json<MediaNegotiationRequest>,
) -> impl IntoResponse {
    let sessions = state.sessions.read().await;
    if !sessions.contains_key(&sid) {
        return StatusCode::NOT_FOUND.into_response();
    }

    let answer = MediaNegotiationResponse {
        modality: req.modality,
        sdp_answer: "v=0\r\no=- 99999 1 IN IP4 127.0.0.1\r\ns=mock-avmcu\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 50004 RTP/SAVP 9 0\r\na=rtpmap:9 G722/8000\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n".into(),
        turn_credentials: Some(TurnCredentials {
            server_fqdn: state.config.server_fqdn.clone(),
            udp_port: 3478,
            tcp_port: 443,
            username: "mock-mras-user".into(),
            password: "mock-mras-password".into(),
            duration_secs: 480,
        }),
    };

    (StatusCode::OK, Json(answer)).into_response()
}

pub(super) async fn post_audio_video_invitation(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let offer_href = match body
        .pointer("/_links/mediaOffer/href")
        .and_then(Value::as_str)
    {
        Some(h) => h.to_string(),
        None => {
            return (StatusCode::BAD_REQUEST, "missing _links.mediaOffer.href").into_response();
        }
    };

    let mut sessions = state.sessions.write().await;
    let meeting_uri = match sessions.get_mut(&sid) {
        Some(rec) => {
            rec.av_offer_href = Some(offer_href.clone());
            rec.meeting_uri.clone()
        }
        None => return StatusCode::NOT_FOUND.into_response(),
    };

    // Find another participant in the same meeting who already submitted an A/V offer
    let peer_match: Option<(String, String)> = sessions
        .iter()
        .find(|(other_sid, rec)| {
            *other_sid != &sid && rec.meeting_uri == meeting_uri && rec.av_offer_href.is_some()
        })
        .map(|(other_sid, rec)| (other_sid.clone(), rec.av_offer_href.clone().unwrap()));

    if let Some((peer_sid, peer_offer_href)) = peer_match {
        // Deliver peer's SDP offer as our mediaAnswer
        if let Some(me) = sessions.get_mut(&sid) {
            me.events.push(json!({
                "link": { "rel": "audioVideoNegotiation", "href": format!("/conversations/{sid}/audioVideo/negotiation") },
                "type": "completed",
                "_embedded": {
                    "audioVideoNegotiation": {
                        "state": "Connected",
                        "_links": {
                            "mediaAnswer": { "href": peer_offer_href },
                            "audioVideoSession": {
                                "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession")
                            },
                            "renegotiations": {
                                "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession/renegotiations")
                            }
                        }
                    }
                }
            }));
            me.events.push(json!({
                "link": { "rel": "audioVideoSession", "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession") },
                "type": "added"
            }));
            me.notify.notify_waiters();
        }
        // Deliver our SDP offer as peer's mediaAnswer
        if let Some(peer) = sessions.get_mut(&peer_sid) {
            peer.events.push(json!({
                "link": { "rel": "audioVideoNegotiation", "href": format!("/conversations/{peer_sid}/audioVideo/negotiation") },
                "type": "completed",
                "_embedded": {
                    "audioVideoNegotiation": {
                        "state": "Connected",
                        "_links": {
                            "mediaAnswer": { "href": offer_href },
                            "audioVideoSession": {
                                "href": format!("/ucwa/oauth/v1/applications/{peer_sid}/communication/audioVideoSession")
                            },
                            "renegotiations": {
                                "href": format!("/ucwa/oauth/v1/applications/{peer_sid}/communication/audioVideoSession/renegotiations")
                            }
                        }
                    }
                }
            }));
            peer.events.push(json!({
                "link": { "rel": "audioVideoSession", "href": format!("/ucwa/oauth/v1/applications/{peer_sid}/communication/audioVideoSession") },
                "type": "added"
            }));
            peer.notify.notify_waiters();
        }
        info!(%sid, %peer_sid, "Brokered two-client addAudioVideo SDP offer/answer");
    } else {
        info!(%sid, "Stored addAudioVideo SDP offer, waiting for peer client");
    }

    StatusCode::CREATED.into_response()
}

pub(super) async fn get_media_relay_token(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> impl IntoResponse {
    if !state.sessions.read().await.contains_key(&sid) {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "username": "mock-mras-user",
            "password": "mock-mras-password",
            "duration": 480,
            "relays": [
                {
                    "hostName": state.config.server_fqdn,
                    "udpPort": 3478,
                    "tcpPort": 443,
                    "location": "Internet"
                }
            ]
        })),
    )
        .into_response()
}

pub(super) async fn get_media_policies(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> impl IntoResponse {
    if !state.sessions.read().await.contains_key(&sid) {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "allowIPAudio": true,
            "allowIPVideo": true,
            "maxVideoRateAllowed": "Hd720p15M"
        })),
    )
        .into_response()
}

pub(super) async fn post_application_sharing_invitation(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let Some(answer_href) = state.config.appsharing_answer_href.clone() else {
        return (StatusCode::NOT_FOUND, "applicationSharing disabled").into_response();
    };
    let offer_href = match body
        .pointer("/_links/mediaOffer/href")
        .and_then(Value::as_str)
    {
        Some(h) => h.to_string(),
        None => {
            return (StatusCode::BAD_REQUEST, "missing _links.mediaOffer.href").into_response();
        }
    };
    if let Some(decoded) = conflux_sfb::ucwa::decode_data_uri_sdp(&offer_href) {
        *state.appsharing_offer_sdp.write().await = Some(decoded);
        state.appsharing_offer_notify.notify_waiters();
    }
    let mut sessions = state.sessions.write().await;
    let Some(rec) = sessions.get_mut(&sid) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    rec.events.push(json!({
        "link": { "rel": "applicationSharingNegotiation", "href": format!("/conversations/{sid}/applicationSharing/negotiation") },
        "type": "completed",
        "_embedded": {
            "applicationSharingNegotiation": {
                "state": "Connected",
                "_links": {
                    "mediaAnswer": { "href": answer_href },
                    "renegotiations": {
                        "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/applicationSharingSession/renegotiations")
                    }
                }
            }
        }
    }));
    rec.notify.notify_waiters();
    info!(%sid, "Answered mock addApplicationSharing invitation");
    StatusCode::CREATED.into_response()
}

pub(super) async fn get_audio_video_session(Path(sid): Path<String>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "_links": {
                "self": { "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession") },
                "renegotiations": {
                    "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession/renegotiations")
                }
            }
        })),
    )
}

pub(super) async fn post_audio_video_renegotiation() -> impl IntoResponse {
    StatusCode::CREATED
}

pub(super) async fn post_application_sharing_renegotiation() -> impl IntoResponse {
    StatusCode::CREATED
}

pub(super) async fn delete_application(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> impl IntoResponse {
    let mut sessions = state.sessions.write().await;
    if let Some(removed) = sessions.remove(&sid) {
        let meeting_uri = removed.meeting_uri;
        let name = removed.display_name;
        for peer in sessions.values_mut() {
            if peer.meeting_uri == meeting_uri && !meeting_uri.is_empty() {
                peer.events.push(json!({
                    "link": {
                        "rel": "participant",
                        "href": format!("/participants/{sid}"),
                        "title": name
                    },
                    "type": "deleted"
                }));
                peer.notify.notify_waiters();
            }
        }
    }
    StatusCode::NO_CONTENT
}
