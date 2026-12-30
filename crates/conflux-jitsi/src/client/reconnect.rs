use super::*;
use futures_util::stream::{SplitSink, SplitStream};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

pub(super) type JitsiWsStream = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<conflux_common::proxy::ProxyStream>,
>;

/// Attempts exponential-backoff XMPP WebSocket reconnection after an established MUC session
/// drops unexpectedly. Clears stale participant & Jingle state before rejoining so the room
/// roster and JVB media renegotiate cleanly without ghost participants.
pub(super) async fn reconnect_xmpp_ws(
    ws_with_room: &str,
    domain: &str,
    events_tx: &broadcast::Sender<JitsiEvent>,
    shared: &Arc<RwLock<SharedJitsiState>>,
    leaving: &Arc<std::sync::atomic::AtomicBool>,
) -> Option<(
    SplitSink<JitsiWsStream, Message>,
    SplitStream<JitsiWsStream>,
)> {
    const BACKOFF_SECS: [u64; 6] = [1, 2, 4, 8, 12, 15];
    let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Reconnecting));

    let safe_ws = crate::url::redact_url_for_error(ws_with_room);
    for (idx, delay_secs) in BACKOFF_SECS.iter().enumerate() {
        if leaving.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_secs(*delay_secs)).await;
        if leaving.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        let Ok(req) = build_jitsi_ws_request(ws_with_room, Some("xmpp")) else {
            return None;
        };
        let mut ws_cfg = WebSocketConfig::default();
        ws_cfg.max_message_size = Some(4 * 1024 * 1024);
        ws_cfg.max_frame_size = Some(1024 * 1024);
        match conflux_common::proxy::connect_ws_with_proxy(
            req,
            Some(ws_cfg),
            conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
        )
        .await
        {
            Ok((ws_stream, _)) => {
                let (mut sink, stream) = ws_stream.split();
                let open_frame = format!(
                    "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' to='{}' version='1.0'/>",
                    xml_escape_attr(domain)
                );
                if sink.send(Message::Text(open_frame.into())).await.is_ok() {
                    // Prune stale roster & Jingle session state ONLY once the replacement socket
                    // is live so transient disconnects never flash an empty roster, and MUC
                    // rejoin rebuilds cleanly with zero ghost participants.
                    let stale_nicks: Vec<String> = {
                        let mut s = shared.write().await;
                        s.joined_muc = false;
                        s.last_jingle_offer = None;
                        s.accepted_jingle_sid = None;
                        s.pending_source_adds.clear();
                        s.lobby_room_jid = None;
                        s.lobby_real_jids.clear();
                        s.breakout_rooms.clear();
                        s.breakout_participant_jids.clear();
                        s.active_poll = None;
                        s.participants.drain().map(|(nick, _)| nick).collect()
                    };
                    for nick in stale_nicks {
                        let _ = events_tx.send(JitsiEvent::ParticipantLeft { nick });
                    }
                    info!(
                        ws = %safe_ws,
                        attempt = idx + 1,
                        "Reconnected Jitsi XMPP WebSocket; re-authenticating & rejoining MUC"
                    );
                    return Some((sink, stream));
                }
            }
            Err(e) => {
                let safe_err = conflux_common::redact_embedded_url_secrets(&e.to_string());
                warn!(
                    ws = %safe_ws,
                    attempt = idx + 1,
                    error = %safe_err,
                    "Jitsi XMPP WebSocket reconnect attempt failed"
                );
            }
        }
    }
    None
}
