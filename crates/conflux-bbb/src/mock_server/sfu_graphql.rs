use super::*;

pub(super) async fn serve_demo_slide_svg() -> impl IntoResponse {
    const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="720" viewBox="0 0 1280 720">
  <rect width="1280" height="720" fill="#f8fafc"/>
  <rect x="0" y="0" width="1280" height="92" fill="#1e293b"/>
  <text x="48" y="58" font-family="Sans" font-size="34" font-weight="bold" fill="#f8fafc">Conflux — Multi-Protocol Architecture</text>
  <rect x="64" y="140" width="520" height="480" rx="14" fill="#ffffff" stroke="#cbd5e1" stroke-width="2"/>
  <text x="96" y="196" font-family="Sans" font-size="26" font-weight="bold" fill="#0f172a">Supported Backends</text>
  <text x="96" y="254" font-family="Sans" font-size="22" fill="#334155">• Skype for Business 2019 (UCWA + ICE + SRTP)</text>
  <text x="96" y="302" font-family="Sans" font-size="22" fill="#334155">• BigBlueButton 3.0+ (GraphQL WS + WebRTC)</text>
  <text x="96" y="350" font-family="Sans" font-size="22" fill="#334155">• Capability-driven Breakouts &amp; Whiteboard</text>
  <rect x="640" y="140" width="576" height="480" rx="14" fill="#ffffff" stroke="#cbd5e1" stroke-width="2"/>
  <text x="676" y="196" font-family="Sans" font-size="26" font-weight="bold" fill="#0f172a">Media Pipeline</text>
  <rect x="688" y="420" width="90" height="150" rx="6" fill="#3b82f6"/>
  <rect x="818" y="340" width="90" height="230" rx="6" fill="#10b981"/>
  <rect x="948" y="260" width="90" height="310" rx="6" fill="#8b5cf6"/>
  <rect x="1078" y="300" width="90" height="270" rx="6" fill="#f59e0b"/>
</svg>"##;
    ([(header::CONTENT_TYPE, "image/svg+xml")], SVG)
}

pub(super) async fn sfu_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<RwLock<MockRoomState>>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_sfu_ws(socket, state))
}

pub(super) async fn handle_sfu_ws(socket: WebSocket, state: Arc<RwLock<MockRoomState>>) {
    let cfg = state.read().await.config.clone();
    let (mut sink, mut stream) = socket.split();
    while let Some(Ok(msg)) = stream.next().await {
        if let Message::Text(txt) = msg
            && let Ok(v) = serde_json::from_str::<Value>(&txt)
        {
            match v.get("id").and_then(Value::as_str).unwrap_or("") {
                "ping" => {
                    let _ = sink
                        .send(Message::Text(json!({ "id": "pong" }).to_string().into()))
                        .await;
                }
                "start" => {
                    let media_type = v.get("type").and_then(Value::as_str).unwrap_or("audio");
                    if media_type == "audio" && cfg.fail_sfu_audio {
                        let _ = sink
                            .send(Message::Text(
                                json!({
                                    "id": "error",
                                    "type": "audio",
                                    "code": 2200,
                                    "reason": "MEDIA_SERVER_GENERIC_ERROR",
                                })
                                .to_string()
                                .into(),
                            ))
                            .await;
                        continue;
                    }
                    let sdp_offer = v.get("sdpOffer").and_then(Value::as_str).unwrap_or("");
                    if !sdp_offer.is_empty() {
                        state
                            .write()
                            .await
                            .received_offers
                            .push(sdp_offer.to_string());
                    }
                    let sdp_answer = if sdp_offer.is_empty() {
                        // Server-offered BBB 3.0 fullaudio / video viewer SDP offer
                        let (m_line, rtpmap, dir) = if media_type == "audio" {
                            (
                                "m=audio 9 UDP/TLS/RTP/SAVPF 111",
                                "a=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1",
                                "a=sendrecv",
                            )
                        } else {
                            (
                                "m=video 9 UDP/TLS/RTP/SAVPF 96",
                                "a=rtpmap:96 VP8/90000",
                                "a=sendonly",
                            )
                        };
                        format!(
                            "v=0\r\n\
                             o=mediasoup-mock 10000 1 IN IP4 127.0.0.1\r\n\
                             s=-\r\n\
                             t=0 0\r\n\
                             a=ice-lite\r\n\
                             a=group:BUNDLE 0\r\n\
                             a=msid-semantic: WMS *\r\n\
                             {m_line}\r\n\
                             c=IN IP4 127.0.0.1\r\n\
                             a=mid:0\r\n\
                             a=ice-ufrag:mockufrag\r\n\
                             a=ice-pwd:mockpassword123456789012\r\n\
                             a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
                             a=setup:actpass\r\n\
                             {dir}\r\n\
                             a=rtcp-mux\r\n\
                             {rtpmap}\r\n"
                        )
                    } else {
                        // Client-offered: echo a valid mock WebRTC answer SDP preserving media sections
                        sdp_offer.replace("a=setup:actpass", "a=setup:active")
                    };
                    let _ = sink
                        .send(Message::Text(
                            json!({
                                "id": "startResponse",
                                "type": media_type,
                                "response": "accepted",
                                "sdpAnswer": sdp_answer,
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    if !sdp_offer.is_empty() {
                        let _ = sink
                            .send(Message::Text(
                                json!({
                                    "id": "playStart",
                                    "type": media_type,
                                })
                                .to_string()
                                .into(),
                            ))
                            .await;
                        if media_type == "screenshare"
                            && let Some(delay) = cfg.interrupt_screenshare_after
                        {
                            tokio::time::sleep(delay).await;
                            let _ = sink
                                .send(Message::Text(
                                    json!({
                                        "id": "stopSharing",
                                        "type": "screenshare",
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                    }
                }
                "subscriberAnswer" => {
                    let media_type = v.get("type").and_then(Value::as_str).unwrap_or("audio");
                    let ack = if media_type == "audio" {
                        json!({
                            "type": "audio",
                            "id": "webRTCAudioSuccess",
                            "success": "MEDIA_FLOWING",
                        })
                    } else {
                        json!({
                            "type": media_type,
                            "id": "playStart",
                        })
                    };
                    let _ = sink.send(Message::Text(ack.to_string().into())).await;
                }
                "stop" => break,
                _ => {}
            }
        }
    }
}

pub(super) async fn greenlight_redirect(
    State(state): State<Arc<RwLock<MockRoomState>>>,
    Path(slug): Path<String>,
) -> impl IntoResponse {
    let base = state.read().await.base_url.clone();
    let tok = format!("tok-{slug}-{}", Uuid::new_v4());
    Redirect::temporary(&format!("{base}/html5client/?sessionToken={tok}"))
}

pub(super) async fn greenlight_v3_join(
    State(state): State<Arc<RwLock<MockRoomState>>>,
    Path(slug): Path<String>,
) -> impl IntoResponse {
    let base = state.read().await.base_url.clone();
    let tok = format!("tok-gl3-{slug}-{}", Uuid::new_v4());
    Json(json!({
        "data": {
            "joinUrl": format!("{base}/html5client/?sessionToken={tok}")
        }
    }))
}

pub(super) async fn graphql_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<RwLock<MockRoomState>>>,
) -> impl IntoResponse {
    ws.protocols(["graphql-transport-ws"])
        .on_upgrade(move |socket| handle_ws(socket, state))
        .into_response()
        .tap_header()
}

pub(super) trait TapHeader {
    fn tap_header(self) -> Self;
}
impl TapHeader for axum::response::Response {
    fn tap_header(mut self) -> Self {
        let _ = self.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        self
    }
}

pub(super) async fn handle_ws(socket: WebSocket, state: Arc<RwLock<MockRoomState>>) {
    let (mut sink, mut stream) = socket.split();
    let (mut change_rx, mut drop_ws_rx) = {
        let s = state.read().await;
        (s.change_tx.subscribe(), s.drop_ws_tx.subscribe())
    };
    let user_id = format!("w_{}", &Uuid::new_v4().to_string()[..8]);
    let mut display_name = "BBB Guest".to_string();

    // Wait for connection_init
    while let Some(Ok(msg)) = stream.next().await {
        if let Message::Text(txt) = msg
            && let Ok(v) = serde_json::from_str::<Value>(&txt)
            && v.get("type").and_then(Value::as_str) == Some("connection_init")
        {
            if let Some(n) = v
                .pointer("/payload/headers/X-ClientName")
                .and_then(Value::as_str)
            {
                display_name = n.to_string();
            }
            let _ = sink
                .send(Message::Text(
                    json!({ "type": "connection_ack" }).to_string().into(),
                ))
                .await;
            break;
        }
    }

    let (cfg, base_url) = {
        let s = state.read().await;
        (s.config.clone(), s.base_url.clone())
    };
    let role = if cfg.moderator { "MODERATOR" } else { "VIEWER" };

    // Emit initial WAIT state, then ALLOW / DENY after lobby_delay
    let wait_msg = json!({
        "id": "sub-user-current",
        "type": "next",
        "payload": {
            "data": {
                "user_current": [{
                    "userId": user_id,
                    "name": display_name,
                    "role": role,
                    "guestStatus": "WAIT",
                    "loggedOut": false,
                    "presenter": cfg.moderator
                }]
            }
        }
    });
    let _ = sink.send(Message::Text(wait_msg.to_string().into())).await;

    let (admit_tx, mut admit_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        tokio::time::sleep(cfg.lobby_delay).await;
        let _ = admit_tx.send(());
    });

    let (stop_cam_tx, mut stop_cam_rx) = tokio::sync::oneshot::channel::<()>();
    if let Some(delay) = cfg.stop_remote_camera_after {
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = stop_cam_tx.send(());
        });
    } else {
        std::mem::forget(stop_cam_tx);
    }

    let mut admitted = false;
    let mut cam_stopped = false;

    loop {
        tokio::select! {
            Ok(()) = drop_ws_rx.recv() => {
                let _ = sink.close().await;
                break;
            }
            Ok(()) = &mut admit_rx, if !admitted => {
                admitted = true;
                let status = if cfg.deny_lobby { "DENY" } else { "ALLOW" };
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-user-current",
                    "type": "next",
                    "payload": {
                        "data": {
                            "user_current": [{
                                "userId": user_id,
                                "name": display_name,
                                "role": role,
                                "guestStatus": status,
                                "loggedOut": false,
                                "presenter": cfg.moderator
                            }]
                        }
                    }
                }).to_string().into())).await;

                if !cfg.deny_lobby {
                    // Push initial roster (optionally with duplicate userId entries to test deduplication)
                    let mut users_payload = vec![
                        json!({
                            "userId": "mod-1",
                            "name": "Prof. Ada Lovelace",
                            "role": "MODERATOR",
                            "presenter": true,
                            "raiseHand": false,
                            "voice": { "muted": false },
                            "cameras": [{ "streamId": "cam-1" }]
                        }),
                        json!({
                            "userId": user_id,
                            "name": display_name,
                            "role": role,
                            "presenter": cfg.moderator,
                            "raiseHand": false,
                            "voice": { "muted": true },
                            "cameras": []
                        }),
                    ];
                    if cfg.emit_duplicate_users {
                        users_payload.push(users_payload[0].clone());
                        users_payload.push(users_payload[1].clone());
                    }
                    let _ = sink.send(Message::Text(json!({
                        "id": "sub-users",
                        "type": "next",
                        "payload": {
                            "data": {
                                "user": users_payload
                            }
                        }
                    }).to_string().into())).await;
                    if cfg.stop_remote_camera_after.is_some() {
                        let _ = sink.send(Message::Text(json!({
                            "id": "sub-cameras",
                            "type": "next",
                            "payload": {
                                "data": {
                                    "user_camera": [{
                                        "streamId": "cam-1",
                                        "userId": "mod-1",
                                        "user": { "name": "Prof. Ada Lovelace" }
                                    }]
                                }
                            }
                        }).to_string().into())).await;
                    }

                    // Push initial read-only presentation slide + tldraw v2 annotations
                    if cfg.include_initial_slide {
                        let _ = sink.send(Message::Text(json!({
                            "id": "sub-pres",
                            "type": "next",
                            "payload": {
                                "data": {
                                    "pres_page_curr": [{
                                        "presentationId": "pres-q4",
                                        "presentationName": "Architecture Slides.pdf",
                                        "num": 1,
                                        "totalPages": 5,
                                        "svgUrl": "/slides/1.svg",
                                        "width": 1280.0,
                                        "height": 720.0
                                    }]
                                }
                            }
                        }).to_string().into())).await;
                        let _ = sink.send(Message::Text(json!({
                            "id": "sub-wb",
                            "type": "next",
                            "payload": {
                                "data": {
                                    "pres_annotation_curr": [
                                        {
                                            "annotationId": "wb-1",
                                            "annotationInfo": {
                                                "type": "geo",
                                                "x": 120.0,
                                                "y": 140.0,
                                                "props": { "geo": "rectangle", "w": 360.0, "h": 180.0, "color": "blue", "size": "m" }
                                            }
                                        },
                                        {
                                            "annotationId": "wb-2",
                                            "annotationInfo": {
                                                "type": "text",
                                                "x": 160.0,
                                                "y": 210.0,
                                                "props": { "text": "BBB 3.0 Read-Only Whiteboard", "color": "red", "size": "l" }
                                            }
                                        }
                                    ]
                                }
                            }
                        }).to_string().into())).await;
                    }
                }
            }
            Ok(()) = &mut stop_cam_rx, if admitted && !cam_stopped => {
                cam_stopped = true;
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-cameras",
                    "type": "next",
                    "payload": {
                        "data": {
                            "user_camera": []
                        }
                    }
                }).to_string().into())).await;
            }
            Ok(()) = change_rx.recv() => {
                let (msgs, rooms, poll) = {
                    let s = state.read().await;
                    (s.messages.clone(), s.breakout_rooms.clone(), s.active_poll.clone())
                };
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-chat",
                    "type": "next",
                    "payload": { "data": { "chat_message_public": msgs } }
                }).to_string().into())).await;
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-breakouts",
                    "type": "next",
                    "payload": { "data": { "breakoutRoom": rooms } }
                }).to_string().into())).await;
                let poll_arr: Vec<Value> = poll.into_iter().collect();
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-poll",
                    "type": "next",
                    "payload": { "data": { "poll": poll_arr } }
                }).to_string().into())).await;
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(txt))) => {
                        let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue; };
                        let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                        let query = v.pointer("/payload/query").and_then(Value::as_str).unwrap_or("");
                        let op_name = v.pointer("/payload/operationName").and_then(Value::as_str).unwrap_or("");
                        let vars = v.pointer("/payload/variables").cloned().unwrap_or(json!({}));
                        if !op_name.is_empty() {
                            state.write().await.subscribed_ops.push(op_name.to_string());
                        }

                        if query.contains("livekitRooms") {
                            if cfg.mode == BbbMockServerMode::V4LiveKit {
                                let jwt = make_mock_livekit_jwt("livekit");
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "next",
                                    "payload": {
                                        "data": {
                                            "user_current": [{
                                                "livekitRooms": [{
                                                    "roomName": "demo-room-lk",
                                                    "purpose": "primary",
                                                    "token": jwt
                                                }]
                                            }]
                                        }
                                    }
                                }).to_string().into())).await;
                            } else {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "field 'livekitRooms' not found in type: 'user_current'" }]
                                }).to_string().into())).await;
                            }
                        } else if query.contains("livekitToken") {
                            if cfg.mode == BbbMockServerMode::V3LiveKit {
                                let jwt = make_mock_livekit_jwt("livekit");
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "next",
                                    "payload": {
                                        "data": {
                                            "user_current": [{
                                                "livekit": { "livekitToken": jwt }
                                            }]
                                        }
                                    }
                                }).to_string().into())).await;
                            } else {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "next",
                                    "payload": {
                                        "data": {
                                            "user_current": [{ "livekit": null }]
                                        }
                                    }
                                }).to_string().into())).await;
                            }
                        } else if query.contains("meeting_clientSettings") {
                            let ws_lk = format!("{}/livekit", base_url.replacen("http://", "ws://", 1));
                            let ver = match cfg.mode {
                                BbbMockServerMode::V4LiveKit => "4.0.7",
                                _ => "3.0.12",
                            };
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": {
                                    "data": {
                                        "meeting_clientSettings": [{
                                            "clientSettingsJson": {
                                                "public": {
                                                    "app": { "bbbServerVersion": ver },
                                                    "media": { "livekit": { "url": ws_lk } }
                                                }
                                            }
                                        }]
                                    }
                                }
                            }).to_string().into())).await;
                        } else if query.contains("audioBridge") {
                            let bridge = match cfg.mode {
                                BbbMockServerMode::V4LiveKit | BbbMockServerMode::V3LiveKit => "livekit",
                                _ => "bbb-webrtc-sfu",
                            };
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": {
                                    "data": {
                                        "meeting": [{
                                            "meetingId": "mock-meeting-id-30",
                                            "voiceSettings": { "voiceConf": "70001" },
                                            "audioBridge": bridge,
                                            "cameraBridge": bridge,
                                            "screenShareBridge": bridge,
                                            "screenshare": null,
                                            "breakoutRoomsCommonProperties": null
                                        }]
                                    }
                                }
                            }).to_string().into())).await;
                        } else if query.contains("chatSendMessage") {
                            let text = vars.get("chatMessageInMarkdownFormat").and_then(Value::as_str).unwrap_or("").to_string();
                            {
                                let mut s = state.write().await;
                                s.messages.push(json!({
                                    "messageId": Uuid::new_v4().to_string(),
                                    "senderId": user_id,
                                    "senderName": display_name,
                                    "message": text,
                                    "createdAt": Utc::now().to_rfc3339()
                                }));
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "chatSendMessage": true } }
                            }).to_string().into())).await;
                        } else if query.contains("chatSetTyping") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "chatSetTyping": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetListenOnlyInput") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetListenOnlyInput": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetSpeechOptions") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetSpeechOptions": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetConnectionAlive") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetConnectionAlive": true } }
                            }).to_string().into())).await;
                        } else if query.contains("chatSetLastSeen") {
                            if let Some(ts) = vars.get("lastSeenAt").and_then(Value::as_str) {
                                state.write().await.chat_last_seen_calls.push(ts.to_string());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "chatSetLastSeen": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetPresenter") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetPresenter": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetRaiseHand") {
                            let raised = vars.get("raiseHand").and_then(Value::as_bool).unwrap_or(false);
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetRaiseHand": raised } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomCreate") {
                            // Strictly enforce official BBB 3.0 (`durationInMinutes`) / 4.0 (`durationInSeconds`) + `inheritLockSettings` + `[BreakoutRoom]!` fields
                            let dur_secs = if cfg.mode == BbbMockServerMode::V4LiveKit {
                                vars.get("durationInSeconds").and_then(Value::as_u64)
                            } else {
                                vars.get("durationInMinutes").and_then(Value::as_u64).map(|m| m * 60)
                            };
                            let has_lock_flag = vars.get("inheritLockSettings").and_then(Value::as_bool).is_some();
                            let rooms_in = vars.get("rooms").and_then(Value::as_array).cloned().unwrap_or_default();
                            let rooms_valid = !rooms_in.is_empty() && rooms_in.iter().all(|r| {
                                r.get("shortName").and_then(Value::as_str).is_some()
                                    && r.get("captureNotesFilename").and_then(Value::as_str).is_some()
                                    && r.get("captureSlidesFilename").and_then(Value::as_str).is_some()
                                    && r.get("allPages").and_then(Value::as_bool).is_some()
                                    && r.get("presId").and_then(Value::as_str).is_some()
                            });
                            if dur_secs.is_none() || !has_lock_flag || !rooms_valid || !query.contains("[BreakoutRoom]!") {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "Invalid breakoutRoomCreate schema for BBB 3.0/4.0" }]
                                }).to_string().into())).await;
                                continue;
                            }
                            let dur_secs = dur_secs.unwrap_or(900) as u32;
                            {
                                let mut s = state.write().await;
                                s.breakout_rooms.clear();
                                for (idx, r) in rooms_in.iter().enumerate() {
                                    let seq = (idx + 1) as u32;
                                    let rname = r.get("shortName")
                                        .or_else(|| r.get("name"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("Room")
                                        .to_string();
                                    let free = r.get("freeJoin").and_then(Value::as_bool).unwrap_or(true);
                                    let rid = format!("br-{seq}");
                                    s.breakout_rooms.push(json!({
                                        "breakoutRoomMeetingId": rid,
                                        "shortName": rname,
                                        "sequence": seq,
                                        "durationInSeconds": dur_secs,
                                        "timeRemaining": dur_secs,
                                        "isFreeJoin": free,
                                        "isUserCurrentlyInRoom": false,
                                        "joinURL": Value::Null,
                                        "participants": []
                                    }));
                                }
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomCreate": true } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomRequestJoinUrl") {
                            let Some(rid) = vars.get("breakoutRoomMeetingId").and_then(Value::as_str) else {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "Missing breakoutRoomMeetingId argument" }]
                                }).to_string().into())).await;
                                continue;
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
                            // Real BBB 3.0/4.0 returns Boolean `true` and delivers `joinURL` on the `breakoutRoom` subscription
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomRequestJoinUrl": true } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomSetTime") {
                            let new_secs = if cfg.mode == BbbMockServerMode::V4LiveKit {
                                vars.get("timeInSeconds").and_then(Value::as_u64)
                            } else {
                                vars.get("timeInMinutes").and_then(Value::as_u64).map(|m| m * 60)
                            };
                            let Some(new_secs) = new_secs else {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "Invalid breakoutRoomSetTime variable for BBB 3.0/4.0" }]
                                }).to_string().into())).await;
                                continue;
                            };
                            {
                                let mut s = state.write().await;
                                for r in &mut s.breakout_rooms {
                                    r["timeRemaining"] = json!(new_secs);
                                    r["durationInSeconds"] = json!(new_secs);
                                }
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomSetTime": true } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomSendMessageToAll") {
                            let msg = vars.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                            state.write().await.broadcasts.push(msg);
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomSendMessageToAll": true } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomEndAll") {
                            {
                                let mut s = state.write().await;
                                s.breakout_rooms.clear();
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomEndAll": true } }
                            }).to_string().into())).await;
                        } else if query.contains("pollCreate") {
                            if vars.get("multipleResponse").and_then(Value::as_bool).is_none()
                                || vars.get("quiz").and_then(Value::as_bool).is_none()
                            {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "Invalid pollCreate schema: requires multipleResponse & quiz" }]
                                }).to_string().into())).await;
                                continue;
                            }
                            let pid = vars.get("pollId").and_then(Value::as_str).unwrap_or("poll-1").to_string();
                            let question = vars.get("question").and_then(Value::as_str).unwrap_or("Quick Poll").to_string();
                            let raw_answers: Vec<String> = vars
                                .get("answers")
                                .and_then(Value::as_array)
                                .map(|a| {
                                    a.iter()
                                        .map(|v| v.as_str().unwrap_or("Option").to_string())
                                        .collect()
                                })
                                .unwrap_or_else(|| vec!["Yes".into(), "No".into()]);
                            let options: Vec<Value> = raw_answers
                                .iter()
                                .enumerate()
                                .map(|(i, desc)| {
                                    json!({
                                        "optionId": i as u32,
                                        "optionDesc": desc,
                                    })
                                })
                                .collect();
                            let responses: Vec<Value> = raw_answers
                                .iter()
                                .enumerate()
                                .map(|(i, desc)| {
                                    json!({
                                        "optionId": i as u32,
                                        "optionDesc": desc,
                                        "optionResponsesCount": 0,
                                    })
                                })
                                .collect();
                            {
                                let mut s = state.write().await;
                                s.active_poll = Some(json!({
                                    "pollId": pid,
                                    "questionText": question,
                                    "multipleResponses": false,
                                    "ended": false,
                                    "published": false,
                                    "options": options,
                                    "responses": responses,
                                }));
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "pollCreate": true } }
                            }).to_string().into())).await;
                        } else if query.contains("pollSubmitUserVote") {
                            let answer_ids: Vec<u64> = vars
                                .get("answerIds")
                                .and_then(Value::as_array)
                                .map(|a| a.iter().filter_map(Value::as_u64).collect())
                                .unwrap_or_default();
                            {
                                let mut s = state.write().await;
                                if let Some(ref mut poll) = s.active_poll
                                    && let Some(resps) = poll.get_mut("responses").and_then(Value::as_array_mut)
                                {
                                    for r in resps {
                                        if let Some(oid) = r.get("optionId").and_then(Value::as_u64)
                                            && answer_ids.contains(&oid)
                                        {
                                            let cur = r.get("optionResponsesCount").and_then(Value::as_u64).unwrap_or(0);
                                            r["optionResponsesCount"] = json!(cur + 1);
                                        }
                                    }
                                }
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "pollSubmitUserVote": true } }
                            }).to_string().into())).await;
                        } else if query.contains("pollPublishResult") {
                            {
                                let mut s = state.write().await;
                                if let Some(ref mut poll) = s.active_poll {
                                    poll["published"] = json!(true);
                                    poll["ended"] = json!(true);
                                }
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "pollPublishResult": true } }
                            }).to_string().into())).await;
                        } else if query.contains("pollCancel") {
                            {
                                let mut s = state.write().await;
                                s.active_poll = None;
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "pollCancel": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userLeaveMeeting") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userLeaveMeeting": true } }
                            }).to_string().into())).await;
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}
