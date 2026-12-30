use super::*;

impl LiveKitClient {
    pub fn subscribe(&self) -> broadcast::Receiver<LiveKitEvent> {
        self.events_tx.subscribe()
    }

    async fn send_signal(&self, message: lk::signal_request::Message) -> Result<()> {
        let req = lk::SignalRequest {
            message: Some(message),
        };
        self.ws_tx
            .send(WsOutgoing::Frame(req.encode_to_vec()))
            .await
            .map_err(|_| LiveKitError::NotConnected)
    }

    /// Sends an SDP offer for the Publisher PeerConnection.
    pub async fn send_offer(&self, sdp: &str, id: u32) -> Result<()> {
        self.send_offer_with_mids(sdp, id, HashMap::new()).await
    }

    /// Sends an SDP offer for the Publisher PeerConnection with explicit `mid -> cid` track mapping.
    pub async fn send_offer_with_mids(
        &self,
        sdp: &str,
        id: u32,
        mid_to_track_id: HashMap<String, String>,
    ) -> Result<()> {
        self.send_signal(lk::signal_request::Message::Offer(lk::SessionDescription {
            r#type: "offer".into(),
            sdp: sdp.to_string(),
            id,
            mid_to_track_id,
        }))
        .await
    }

    /// Sends an SDP answer for the Subscriber PeerConnection.
    pub async fn send_answer(&self, sdp: &str, id: u32) -> Result<()> {
        self.send_signal(lk::signal_request::Message::Answer(
            lk::SessionDescription {
                r#type: "answer".into(),
                sdp: sdp.to_string(),
                id,
                mid_to_track_id: HashMap::new(),
            },
        ))
        .await
    }

    /// Sends a Trickle ICE candidate to LiveKit for either Publisher or Subscriber.
    pub async fn send_trickle(
        &self,
        target: LiveKitTarget,
        candidate: &str,
        sdp_mid: Option<&str>,
        sdp_mline_index: Option<u32>,
    ) -> Result<()> {
        let candidate_init = json!({
            "candidate": candidate,
            "sdpMid": sdp_mid.unwrap_or("0"),
            "sdpMLineIndex": sdp_mline_index.unwrap_or(0),
        })
        .to_string();
        self.send_signal(lk::signal_request::Message::Trickle(lk::TrickleRequest {
            candidate_init,
            target: target.to_proto(),
            r#final: false,
        }))
        .await
    }

    /// Registers a local audio/video/screenshare track with LiveKit and awaits `TrackPublished`.
    pub async fn add_track(
        &self,
        cid: &str,
        name: &str,
        kind: LiveKitTrackKind,
        source: LiveKitTrackSource,
        width: u32,
        height: u32,
    ) -> Result<LiveKitTrackInfo> {
        self.add_track_with_simulcast(cid, name, kind, source, width, height, &[])
            .await
    }

    /// Registers a local track with optional RFC 8851/8853 simulcast spatial layers (`q`, `h`, `f`)
    /// using the default `"vp8"` simulcast codec declaration.
    #[allow(deprecated, clippy::too_many_arguments)]
    pub async fn add_track_with_simulcast(
        &self,
        cid: &str,
        name: &str,
        kind: LiveKitTrackKind,
        source: LiveKitTrackSource,
        width: u32,
        height: u32,
        simulcast_layers: &[LiveKitSimulcastLayer],
    ) -> Result<LiveKitTrackInfo> {
        self.add_track_with_simulcast_codec(
            cid,
            name,
            kind,
            source,
            width,
            height,
            simulcast_layers,
            "vp8",
        )
        .await
    }

    /// Registers a local track with optional RFC 8851/8853 simulcast spatial layers (`q`, `h`, `f`)
    /// and explicit simulcast codec declaration (`"vp8"`, `"vp9"`, `"h264"`, or `"av1"`).
    #[allow(deprecated, clippy::too_many_arguments)]
    pub async fn add_track_with_simulcast_codec(
        &self,
        cid: &str,
        name: &str,
        kind: LiveKitTrackKind,
        source: LiveKitTrackSource,
        width: u32,
        height: u32,
        simulcast_layers: &[LiveKitSimulcastLayer],
        simulcast_codec: &str,
    ) -> Result<LiveKitTrackInfo> {
        let (tx, rx) = oneshot::channel();
        self.pending_tracks.lock().await.insert(cid.to_string(), tx);

        let layers = if kind == LiveKitTrackKind::Video && simulcast_layers.len() >= 2 {
            simulcast_layers
                .iter()
                .enumerate()
                .map(|(idx, l)| {
                    let quality = match l.rid.as_str() {
                        "q" => lk::VideoQuality::Low as i32,
                        "h" => lk::VideoQuality::Medium as i32,
                        "f" => lk::VideoQuality::High as i32,
                        _ if idx == 0 => lk::VideoQuality::Low as i32,
                        _ if idx + 1 == simulcast_layers.len() => lk::VideoQuality::High as i32,
                        _ => lk::VideoQuality::Medium as i32,
                    };
                    lk::VideoLayer {
                        quality,
                        width: l.width,
                        height: l.height,
                        bitrate: l.bitrate,
                        ssrc: 0,
                        rid: l.rid.clone(),
                        ..Default::default()
                    }
                })
                .collect()
        } else if kind == LiveKitTrackKind::Video && width > 0 && height > 0 {
            vec![lk::VideoLayer {
                quality: lk::VideoQuality::High as i32,
                width,
                height,
                bitrate: 500_000,
                ssrc: 0,
                ..Default::default()
            }]
        } else {
            Vec::new()
        };

        let is_mic = kind == LiveKitTrackKind::Audio && source == LiveKitTrackSource::Microphone;
        let disable_dtx = is_mic;
        let audio_features = if is_mic {
            vec![
                lk::AudioTrackFeature::TfNoDtx as i32,
                lk::AudioTrackFeature::TfAutoGainControl as i32,
                lk::AudioTrackFeature::TfEchoCancellation as i32,
                lk::AudioTrackFeature::TfNoiseSuppression as i32,
            ]
        } else {
            Vec::new()
        };
        let stream = match source {
            LiveKitTrackSource::ScreenShare | LiveKitTrackSource::ScreenShareAudio => {
                "screen_share".to_string()
            }
            _ => "camera".to_string(),
        };
        let norm_codec = match simulcast_codec.trim().to_ascii_lowercase().as_str() {
            "vp9" | "vp9-svc" => "vp9",
            "h264" | "h.264" => "h264",
            "av1" => "av1",
            _ => "vp8",
        };
        let simulcast_codecs = if kind == LiveKitTrackKind::Video && layers.len() >= 2 {
            vec![lk::SimulcastCodec {
                codec: norm_codec.into(),
                cid: cid.to_string(),
                layers: layers.clone(),
                video_layer_mode: lk::video_layer::Mode::OneSpatialLayerPerStream as i32,
            }]
        } else {
            Vec::new()
        };
        let backup_codec_policy = if kind == LiveKitTrackKind::Video {
            lk::BackupCodecPolicy::PreferRegression as i32
        } else {
            lk::BackupCodecPolicy::Simulcast as i32
        };

        if let Err(e) = self
            .send_signal(lk::signal_request::Message::AddTrack(lk::AddTrackRequest {
                cid: cid.to_string(),
                name: name.to_string(),
                r#type: kind.to_proto(),
                width,
                height,
                muted: false,
                disable_dtx,
                disable_red: kind == LiveKitTrackKind::Video,
                source: source.to_proto(),
                layers,
                simulcast_codecs,
                stream,
                backup_codec_policy,
                audio_features,
                ..Default::default()
            }))
            .await
        {
            self.pending_tracks.lock().await.remove(cid);
            return Err(e);
        }

        match tokio::time::timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(info)) => Ok(info),
            Ok(Err(_)) => {
                self.pending_tracks.lock().await.remove(cid);
                Err(LiveKitError::NotConnected)
            }
            Err(_) => {
                self.pending_tracks.lock().await.remove(cid);
                Err(LiveKitError::WebSocket(
                    "Timed out waiting for LiveKit TrackPublished".into(),
                ))
            }
        }
    }

    /// Mutes or unmutes a published LiveKit track.
    pub async fn mute_track(&self, track_sid: &str, muted: bool) -> Result<()> {
        self.send_signal(lk::signal_request::Message::Mute(lk::MuteTrackRequest {
            sid: track_sid.to_string(),
            muted,
        }))
        .await
    }

    /// Explicitly subscribes or unsubscribes from remote LiveKit track SIDs (used when connected
    /// with `auto_subscribe = false`, matching official BBB 4.0 selective track subscriptions).
    pub async fn update_subscription(
        &self,
        participant_sid: &str,
        track_sids: Vec<String>,
        subscribe: bool,
    ) -> Result<()> {
        if track_sids.is_empty() {
            return Ok(());
        }
        let participant_tracks = if participant_sid.is_empty() {
            Vec::new()
        } else {
            vec![lk::ParticipantTracks {
                participant_sid: participant_sid.to_string(),
                track_sids: track_sids.clone(),
            }]
        };
        self.send_signal(lk::signal_request::Message::Subscription(
            lk::UpdateSubscription {
                track_sids,
                subscribe,
                participant_tracks,
            },
        ))
        .await
    }

    /// Sends receive-side Adaptive Stream / simulcast layer preferences (`UpdateTrackSettings`)
    /// for one or more subscribed remote tracks so LiveKit's SFU forwards the optimal spatial
    /// layer (`q` / `h` / `f`) or pauses hidden tiles (`disabled = true`).
    pub async fn update_track_settings(&self, settings: &LiveKitTrackSettings) -> Result<()> {
        if settings.track_sids.is_empty() {
            return Ok(());
        }
        self.send_signal(lk::signal_request::Message::TrackSetting(
            lk::UpdateTrackSettings {
                track_sids: settings.track_sids.clone(),
                disabled: settings.disabled,
                quality: settings.quality.to_proto(),
                width: settings.width,
                height: settings.height,
                fps: settings.fps,
                priority: settings.priority,
                fec: None,
            },
        ))
        .await
    }

    /// Updates the local participant's display name on LiveKit.
    pub async fn update_name(&self, name: &str) -> Result<()> {
        self.send_signal(lk::signal_request::Message::UpdateMetadata(
            lk::UpdateParticipantMetadata {
                name: name.to_string(),
                metadata: String::new(),
                attributes: HashMap::new(),
                request_id: 0,
            },
        ))
        .await
    }

    /// Sends a graceful `LeaveRequest`, flushes the WebSocket close frame, and stops the signaling task.
    pub async fn leave(&self) -> Result<()> {
        self.intentional_leave.store(true, Ordering::Relaxed);
        let req = lk::SignalRequest {
            message: Some(lk::signal_request::Message::Leave(lk::LeaveRequest {
                can_reconnect: false,
                reason: lk::DisconnectReason::ClientInitiated as i32,
                action: lk::leave_request::Action::Disconnect as i32,
                regions: None,
            })),
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .ws_tx
            .send(WsOutgoing::LeaveAndClose(req.encode_to_vec(), ack_tx))
            .await
            .is_ok()
        {
            let _ = tokio::time::timeout(Duration::from_millis(500), ack_rx).await;
        }
        self.task.abort();
        Ok(())
    }
}

fn parse_track(t: &lk::TrackInfo) -> LiveKitTrackInfo {
    LiveKitTrackInfo {
        sid: t.sid.clone(),
        name: t.name.clone(),
        kind: LiveKitTrackKind::from_proto(t.r#type),
        source: LiveKitTrackSource::from_proto(t.source),
        muted: t.muted,
        width: t.width,
        height: t.height,
    }
}

fn parse_participant(p: &lk::ParticipantInfo) -> LiveKitParticipant {
    let state = match lk::participant_info::State::try_from(p.state) {
        Ok(lk::participant_info::State::Joining) => LiveKitParticipantState::Joining,
        Ok(lk::participant_info::State::Joined) => LiveKitParticipantState::Joined,
        Ok(lk::participant_info::State::Disconnected) => LiveKitParticipantState::Disconnected,
        _ => LiveKitParticipantState::Active,
    };
    LiveKitParticipant {
        sid: p.sid.clone(),
        identity: p.identity.clone(),
        name: p.name.clone(),
        state,
        tracks: p.tracks.iter().map(parse_track).collect(),
        can_publish: p.permission.as_ref().map(|perm| perm.can_publish),
        can_publish_data: p.permission.as_ref().map(|perm| perm.can_publish_data),
    }
}

pub(super) fn parse_join_response(j: &lk::JoinResponse) -> LiveKitJoinInfo {
    let room = j.room.as_ref();
    let local = j.participant.as_ref();
    let server_version = j
        .server_info
        .as_ref()
        .map(|s| s.version.clone())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| j.server_version.clone());

    LiveKitJoinInfo {
        room_sid: room.map(|r| r.sid.clone()).unwrap_or_default(),
        room_name: room.map(|r| r.name.clone()).unwrap_or_default(),
        local_sid: local.map(|p| p.sid.clone()).unwrap_or_default(),
        local_identity: local.map(|p| p.identity.clone()).unwrap_or_default(),
        local_name: local.map(|p| p.name.clone()).unwrap_or_default(),
        can_publish: local
            .and_then(|p| p.permission.as_ref())
            .is_none_or(|perm| perm.can_publish),
        can_publish_data: local
            .and_then(|p| p.permission.as_ref())
            .is_none_or(|perm| perm.can_publish_data),
        can_update_own_metadata: local
            .and_then(|p| p.permission.as_ref())
            .is_some_and(|perm| perm.can_update_metadata),
        server_version,
        subscriber_primary: j.subscriber_primary,
        ping_interval_secs: if j.ping_interval > 0 {
            j.ping_interval as u64
        } else {
            15
        },
        other_participants: j.other_participants.iter().map(parse_participant).collect(),
        ice_servers: j
            .ice_servers
            .iter()
            .map(|s| LiveKitIceServer {
                urls: s.urls.clone(),
                username: s.username.clone(),
                credential: s.credential.clone(),
            })
            .collect(),
    }
}

pub(super) async fn map_signal_events(
    msg: lk::signal_response::Message,
    pending_tracks: Option<&PendingTracks>,
) -> Vec<LiveKitEvent> {
    match msg {
        lk::signal_response::Message::Offer(sd) => vec![LiveKitEvent::OfferReceived {
            sdp: sd.sdp,
            id: sd.id,
        }],
        lk::signal_response::Message::Answer(sd) => vec![LiveKitEvent::AnswerReceived {
            sdp: sd.sdp,
            id: sd.id,
        }],
        lk::signal_response::Message::Trickle(tr) => {
            let parsed: serde_json::Value =
                serde_json::from_str(&tr.candidate_init).unwrap_or_default();
            let candidate = parsed
                .get("candidate")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let sdp_mid = parsed
                .get("sdpMid")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let sdp_mline_index = parsed
                .get("sdpMLineIndex")
                .and_then(serde_json::Value::as_u64)
                .map(|v| v as u32);
            vec![LiveKitEvent::TrickleReceived {
                target: LiveKitTarget::from_proto(tr.target),
                candidate,
                sdp_mid,
                sdp_mline_index,
                is_final: tr.r#final,
            }]
        }
        lk::signal_response::Message::Update(u) => u
            .participants
            .iter()
            .map(|p| {
                let parsed = parse_participant(p);
                if parsed.state == LiveKitParticipantState::Disconnected {
                    LiveKitEvent::ParticipantLeft { sid: parsed.sid }
                } else {
                    LiveKitEvent::ParticipantUpdated(parsed)
                }
            })
            .collect(),
        lk::signal_response::Message::TrackPublished(tp) => {
            let track = tp
                .track
                .as_ref()
                .map(parse_track)
                .unwrap_or(LiveKitTrackInfo {
                    sid: String::new(),
                    name: String::new(),
                    kind: LiveKitTrackKind::Audio,
                    source: LiveKitTrackSource::Unknown,
                    muted: false,
                    width: 0,
                    height: 0,
                });
            if let Some(pending) = pending_tracks
                && let Some(tx) = pending.lock().await.remove(&tp.cid)
            {
                let _ = tx.send(track.clone());
            }
            vec![LiveKitEvent::TrackPublished { cid: tp.cid, track }]
        }
        lk::signal_response::Message::Mute(m) => vec![LiveKitEvent::TrackMuted {
            sid: m.sid,
            muted: m.muted,
        }],
        lk::signal_response::Message::TrackUnpublished(tu) => {
            vec![LiveKitEvent::TrackUnpublished { sid: tu.track_sid }]
        }
        lk::signal_response::Message::SubscribedQualityUpdate(upd) => {
            // LiveKit v1.13+ populates `subscribed_codecs`; older servers populate deprecated
            // `subscribed_qualities`. Merge enabled flags across codecs (OR semantics) so a layer
            // stays enabled if ANY active codec subscriber needs it.
            let mut merged: Vec<(LiveKitVideoQuality, bool)> = Vec::new();
            let mut record = |q: LiveKitVideoQuality, enabled: bool| {
                if let Some(entry) = merged.iter_mut().find(|(eq, _)| *eq == q) {
                    entry.1 |= enabled;
                } else {
                    merged.push((q, enabled));
                }
            };
            if !upd.subscribed_codecs.is_empty() {
                for sc in upd.subscribed_codecs {
                    for sq in sc.qualities {
                        record(LiveKitVideoQuality::from_proto(sq.quality), sq.enabled);
                    }
                }
            } else {
                #[allow(deprecated)]
                for sq in upd.subscribed_qualities {
                    record(LiveKitVideoQuality::from_proto(sq.quality), sq.enabled);
                }
            }
            vec![LiveKitEvent::SubscribedQualityUpdated {
                track_sid: upd.track_sid,
                subscribed_qualities: merged,
            }]
        }
        lk::signal_response::Message::SpeakersChanged(sc) => vec![LiveKitEvent::SpeakersChanged(
            sc.speakers.into_iter().map(|s| (s.sid, s.level)).collect(),
        )],
        lk::signal_response::Message::Leave(l) => vec![LiveKitEvent::Disconnected {
            reason: format!("Server requested leave (reason={})", l.reason),
        }],
        lk::signal_response::Message::PongResp(p) => {
            debug!(ts = p.timestamp, "LiveKit pong received");
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Decoded LiveKit WebRTC DataChannel (`_reliable` / `_lossy`) payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveKitDataMessage {
    /// Standard LiveKit room chat message (`DataPacket::ChatMessage` or `"lk.chat"` `UserPacket`).
    Chat {
        id: String,
        sender_identity: String,
        timestamp_ms: i64,
        text: String,
    },
    /// Generic application `UserPacket` (e.g. `"lk.reaction"` emoji reactions or custom topics).
    User {
        sender_identity: String,
        topic: Option<String>,
        payload: Vec<u8>,
    },
}

/// Encodes a LiveKit reliable `DataPacket::ChatMessage` protobuf payload for transmission on the
/// Publisher `_reliable` WebRTC DataChannel.
pub fn encode_livekit_chat_packet(
    id: &str,
    timestamp_ms: i64,
    text: &str,
    sender_identity: &str,
) -> Vec<u8> {
    #[allow(deprecated)]
    let pkt = lk::DataPacket {
        kind: lk::data_packet::Kind::Reliable as i32,
        participant_identity: sender_identity.to_string(),
        value: Some(lk::data_packet::Value::ChatMessage(lk::ChatMessage {
            id: id.to_string(),
            timestamp: timestamp_ms,
            edit_timestamp: None,
            message: text.to_string(),
            deleted: false,
            generated: false,
        })),
        ..Default::default()
    };
    pkt.encode_to_vec()
}

/// Encodes a LiveKit reliable `DataPacket::User` protobuf payload under `topic` (e.g. `"lk.chat"`
/// or `"lk.reaction"`).
pub fn encode_livekit_user_packet(
    topic: &str,
    payload: Vec<u8>,
    sender_identity: &str,
    destination_identities: Vec<String>,
) -> Vec<u8> {
    static USER_PKT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = USER_PKT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[allow(deprecated)]
    let pkt = lk::DataPacket {
        kind: lk::data_packet::Kind::Reliable as i32,
        participant_identity: sender_identity.to_string(),
        destination_identities: destination_identities.clone(),
        value: Some(lk::data_packet::Value::User(lk::UserPacket {
            participant_sid: String::new(),
            participant_identity: sender_identity.to_string(),
            payload,
            destination_sids: Vec::new(),
            destination_identities,
            topic: Some(topic.to_string()),
            id: Some(format!("lk-u-{seq}")),
            start_time: None,
            end_time: None,
            nonce: Vec::new(),
        })),
        ..Default::default()
    };
    pkt.encode_to_vec()
}

/// Decodes an inbound LiveKit protobuf `DataPacket` received on `_reliable` or `_lossy`
/// DataChannels (supporting both native `ChatMessage` and legacy/JS-SDK `"lk.chat"` `UserPacket`).
pub fn decode_livekit_data_packet(bytes: &[u8]) -> Option<LiveKitDataMessage> {
    let pkt = lk::DataPacket::decode(bytes).ok()?;
    let top_identity = pkt.participant_identity;
    match pkt.value? {
        lk::data_packet::Value::ChatMessage(cm) => {
            if cm.deleted || cm.message.trim().is_empty() {
                return None;
            }
            Some(LiveKitDataMessage::Chat {
                id: cm.id,
                sender_identity: top_identity,
                timestamp_ms: cm.timestamp,
                text: cm.message,
            })
        }
        lk::data_packet::Value::User(up) => {
            #[allow(deprecated)]
            let sender_identity = if !top_identity.is_empty() {
                top_identity
            } else {
                up.participant_identity
            };
            if up.topic.as_deref() == Some("lk.chat") {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&up.payload)
                    && let Some(msg) = v.get("message").and_then(serde_json::Value::as_str)
                {
                    let id = v
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let ts = v
                        .get("timestamp")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0);
                    return Some(LiveKitDataMessage::Chat {
                        id,
                        sender_identity,
                        timestamp_ms: ts,
                        text: msg.to_string(),
                    });
                }
                if let Ok(text) = String::from_utf8(up.payload.clone())
                    && !text.trim().is_empty()
                {
                    return Some(LiveKitDataMessage::Chat {
                        id: up.id.unwrap_or_default(),
                        sender_identity,
                        timestamp_ms: 0,
                        text,
                    });
                }
            }
            Some(LiveKitDataMessage::User {
                sender_identity,
                topic: up.topic,
                payload: up.payload,
            })
        }
        _ => None,
    }
}
