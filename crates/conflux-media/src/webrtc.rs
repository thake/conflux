//! Standard WebRTC (ICE + DTLS-SRTP + SDP Offer/Answer + Opus/VP8/H.264) transport
//! powered by pure-Rust [`str0m`].
//!
//! Used by modern WebRTC-based conferencing backends (BigBlueButton 3.0+ `bbb-webrtc-sfu` /
//! LiveKit, and future Jitsi / Matrix / WebRTC protocols) with zero extra C `-dev` dependencies.

use crate::error::{MediaError, Result};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::media::{Direction, MediaKind, Mid};
use str0m::net::Receive;
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebRtcDirection {
    SendRecv,
    SendOnly,
    RecvOnly,
}

impl WebRtcDirection {
    fn to_str0m(self) -> Direction {
        match self {
            Self::SendRecv => Direction::SendRecv,
            Self::SendOnly => Direction::SendOnly,
            Self::RecvOnly => Direction::RecvOnly,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WebRtcSessionConfig {
    pub audio: bool,
    pub video: bool,
    pub direction: WebRtcDirection,
    /// Bind address for the local UDP ICE socket (use `127.0.0.1:0` for loopback tests,
    /// `0.0.0.0:0` for real network sessions).
    pub bind_addr: SocketAddr,
}

impl Default for WebRtcSessionConfig {
    fn default() -> Self {
        Self {
            audio: true,
            video: true,
            direction: WebRtcDirection::SendRecv,
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WebRtcOutboundSample {
    pub kind: WebRtcMediaKind,
    pub data: Vec<u8>,
    pub duration_ms: u32,
}

#[derive(Debug, Clone)]
pub struct WebRtcInboundSample {
    pub kind: WebRtcMediaKind,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebRtcMediaKind {
    Audio,
    Video,
}

pub struct WebRtcPeer {
    rtc: Rtc,
    socket: UdpSocket,
    local_addr: SocketAddr,
    pending_offer: Option<SdpPendingOffer>,
    audio_mid: Option<Mid>,
    video_mid: Option<Mid>,
}

enum WebRtcControl {
    AddRemoteCandidate(String),
    AcceptReoffer {
        offer_sdp: String,
        reply: oneshot::Sender<Result<String>>,
    },
}

pub struct WebRtcHandle {
    pub local_addr: SocketAddr,
    pub outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
    pub inbound_rx: mpsc::Receiver<WebRtcInboundSample>,
    control_tx: mpsc::Sender<WebRtcControl>,
    connected: Arc<AtomicBool>,
    rx_samples: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl WebRtcHandle {
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn rx_sample_count(&self) -> u64 {
        self.rx_samples.load(Ordering::Relaxed)
    }

    /// Feeds a Trickle ICE candidate (`candidate:...` or `a=candidate:...`) to the running peer.
    pub async fn add_remote_candidate(&self, candidate_sdp: impl Into<String>) -> Result<()> {
        self.control_tx
            .send(WebRtcControl::AddRemoteCandidate(candidate_sdp.into()))
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))
    }

    /// Applies a mid-call SDP re-offer (e.g. LiveKit subscriber track addition) and returns the new SDP answer.
    pub async fn accept_reoffer(&self, offer_sdp: impl Into<String>) -> Result<String> {
        let (tx, rx) = oneshot::channel();
        self.control_tx
            .send(WebRtcControl::AcceptReoffer {
                offer_sdp: offer_sdp.into(),
                reply: tx,
            })
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))?;
        rx.await
            .map_err(|_| MediaError::Pipeline("WebRTC peer closed before answering re-offer".into()))?
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for WebRtcHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn discover_local_ip(bind_addr: SocketAddr) -> IpAddr {
    if !bind_addr.ip().is_unspecified() {
        return bind_addr.ip();
    }
    if let Ok(s) = StdUdpSocket::bind("0.0.0.0:0")
        && s.connect("8.8.8.8:80").is_ok()
        && let Ok(local) = s.local_addr()
    {
        return local.ip();
    }
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

impl WebRtcPeer {
    /// Creates an offering WebRTC peer and generates its initial SDP offer.
    pub async fn new_offerer(cfg: WebRtcSessionConfig) -> Result<(Self, String)> {
        let socket = UdpSocket::bind(cfg.bind_addr)
            .await
            .map_err(|e| MediaError::Pipeline(format!("WebRTC UDP bind failed: {e}")))?;
        let raw_local = socket
            .local_addr()
            .map_err(|e| MediaError::Pipeline(format!("WebRTC local_addr failed: {e}")))?;
        let local_ip = discover_local_ip(cfg.bind_addr);
        let local_addr = SocketAddr::new(local_ip, raw_local.port());

        let mut rtc = Rtc::new(Instant::now());
        let cand = Candidate::host(local_addr, "udp")
            .map_err(|e| MediaError::Pipeline(format!("WebRTC host candidate failed: {e}")))?;
        rtc.add_local_candidate(cand);

        let mut change = rtc.sdp_api();
        let dir = cfg.direction.to_str0m();
        let audio_mid = if cfg.audio {
            Some(change.add_media(MediaKind::Audio, dir, None, None, None))
        } else {
            None
        };
        let video_mid = if cfg.video {
            Some(change.add_media(MediaKind::Video, dir, None, None, None))
        } else {
            None
        };
        let (offer, pending) = change
            .apply()
            .ok_or_else(|| MediaError::Pipeline("WebRTC SDP offer had no media lines".into()))?;
        let offer_sdp = offer.to_sdp_string();

        Ok((
            Self {
                rtc,
                socket,
                local_addr,
                pending_offer: Some(pending),
                audio_mid,
                video_mid,
            },
            offer_sdp,
        ))
    }

    /// Creates an answering WebRTC peer from a remote SDP offer and returns `(peer, answer_sdp)`.
    pub async fn accept_offer(offer_sdp: &str, bind_addr: SocketAddr) -> Result<(Self, String)> {
        let socket = UdpSocket::bind(bind_addr)
            .await
            .map_err(|e| MediaError::Pipeline(format!("WebRTC UDP bind failed: {e}")))?;
        let raw_local = socket
            .local_addr()
            .map_err(|e| MediaError::Pipeline(format!("WebRTC local_addr failed: {e}")))?;
        let local_ip = discover_local_ip(bind_addr);
        let local_addr = SocketAddr::new(local_ip, raw_local.port());

        let mut rtc = Rtc::new(Instant::now());
        let cand = Candidate::host(local_addr, "udp")
            .map_err(|e| MediaError::Pipeline(format!("WebRTC host candidate failed: {e}")))?;
        rtc.add_local_candidate(cand);

        let offer = SdpOffer::from_sdp_string(offer_sdp)
            .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC SDP offer: {e}")))?;
        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_offer failed: {e}")))?;
        let answer_sdp = answer.to_sdp_string();

        Ok((
            Self {
                rtc,
                socket,
                local_addr,
                pending_offer: None,
                audio_mid: None,
                video_mid: None,
            },
            answer_sdp,
        ))
    }

    /// Applies the remote SDP answer to an offering peer.
    pub fn apply_answer(&mut self, answer_sdp: &str) -> Result<()> {
        let pending = self
            .pending_offer
            .take()
            .ok_or_else(|| MediaError::Pipeline("WebRTC peer has no pending offer".into()))?;
        let answer = SdpAnswer::from_sdp_string(answer_sdp)
            .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC SDP answer: {e}")))?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_answer failed: {e}")))?;
        Ok(())
    }

    /// Adds a Trickle ICE candidate (`candidate:...` or `a=candidate:...`).
    pub fn add_remote_candidate(&mut self, candidate_sdp: &str) -> Result<()> {
        let trimmed = candidate_sdp
            .trim()
            .strip_prefix("a=")
            .unwrap_or(candidate_sdp.trim());
        let cand = Candidate::from_sdp_string(trimmed)
            .map_err(|e| MediaError::Pipeline(format!("Invalid ICE candidate: {e}")))?;
        self.rtc.add_remote_candidate(cand);
        Ok(())
    }

    /// Starts the async ICE + DTLS-SRTP + media I/O pump loop.
    pub fn start(mut self) -> WebRtcHandle {
        let local_addr = self.local_addr;
        let (outbound_tx, mut outbound_rx) = mpsc::channel::<WebRtcOutboundSample>(128);
        let (inbound_tx, inbound_rx) = mpsc::channel::<WebRtcInboundSample>(128);
        let (control_tx, mut control_rx) = mpsc::channel::<WebRtcControl>(64);
        let connected = Arc::new(AtomicBool::new(false));
        let connected_bg = Arc::clone(&connected);
        let rx_samples = Arc::new(AtomicU64::new(0));
        let rx_samples_bg = Arc::clone(&rx_samples);

        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            let mut audio_ts: u64 = 0;
            let mut video_ts: u64 = 0;

            loop {
                // Drain all str0m outputs until next timeout
                let timeout = loop {
                    match self.rtc.poll_output() {
                        Ok(Output::Timeout(t)) => break t,
                        Ok(Output::Transmit(t)) => {
                            let _ = self.socket.send_to(&t.contents, t.destination).await;
                        }
                        Ok(Output::Event(ev)) => match ev {
                            Event::Connected => {
                                info!(%local_addr, "WebRTC ICE + DTLS-SRTP connected!");
                                connected_bg.store(true, Ordering::Relaxed);
                            }
                            Event::IceConnectionStateChange(st) => {
                                debug!(?st, "WebRTC ICE state change");
                            }
                            Event::MediaAdded(m) => {
                                match m.kind {
                                    MediaKind::Audio => {
                                        self.audio_mid.get_or_insert(m.mid);
                                    }
                                    MediaKind::Video => {
                                        self.video_mid.get_or_insert(m.mid);
                                    }
                                }
                                debug!(mid = ?m.mid, kind = ?m.kind, "WebRTC remote media added");
                            }
                            Event::MediaData(data) => {
                                let kind = if Some(data.mid) == self.audio_mid {
                                    WebRtcMediaKind::Audio
                                } else {
                                    WebRtcMediaKind::Video
                                };
                                rx_samples_bg.fetch_add(1, Ordering::Relaxed);
                                let _ = inbound_tx.try_send(WebRtcInboundSample {
                                    kind,
                                    data: data.data.to_vec(),
                                });
                            }
                            _ => {}
                        },
                        Err(e) => {
                            warn!(error = %e, "WebRTC poll_output error");
                            return;
                        }
                    }
                };

                let now = Instant::now();
                let sleep_dur = timeout.saturating_duration_since(now);

                tokio::select! {
                    _ = tokio::time::sleep(sleep_dur) => {
                        if self.rtc.handle_input(Input::Timeout(Instant::now())).is_err() {
                            break;
                        }
                    }
                    res = self.socket.recv_from(&mut buf) => {
                        match res {
                            Ok((n, source)) => {
                                if let Ok(recv) = Receive::new(
                                    str0m::net::Protocol::Udp,
                                    source,
                                    local_addr,
                                    &buf[..n],
                                ) {
                                    let _ = self.rtc.handle_input(Input::Receive(Instant::now(), recv));
                                }
                            }
                            Err(e) => {
                                warn!(error = %e, "WebRTC UDP recv error");
                                break;
                            }
                        }
                    }
                    Some(ctrl) = control_rx.recv() => {
                        match ctrl {
                            WebRtcControl::AddRemoteCandidate(cand_sdp) => {
                                if let Err(e) = self.add_remote_candidate(&cand_sdp) {
                                    debug!(error = %e, "Ignoring invalid trickle ICE candidate");
                                }
                            }
                            WebRtcControl::AcceptReoffer { offer_sdp, reply } => {
                                let res = SdpOffer::from_sdp_string(&offer_sdp)
                                    .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC re-offer SDP: {e}")))
                                    .and_then(|offer| {
                                        self.rtc
                                            .sdp_api()
                                            .accept_offer(offer)
                                            .map(|ans| ans.to_sdp_string())
                                            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_reoffer failed: {e}")))
                                    });
                                let _ = reply.send(res);
                            }
                        }
                    }
                    Some(sample) = outbound_rx.recv() => {
                        let (mid_opt, clock_hz, ts) = match sample.kind {
                            WebRtcMediaKind::Audio => {
                                let t = audio_ts;
                                audio_ts = audio_ts.wrapping_add((sample.duration_ms as u64) * 48);
                                (self.audio_mid, 48_000u32, t)
                            }
                            WebRtcMediaKind::Video => {
                                let t = video_ts;
                                video_ts = video_ts.wrapping_add((sample.duration_ms as u64) * 90);
                                (self.video_mid, 90_000u32, t)
                            }
                        };
                        if let Some(mid) = mid_opt
                            && let Some(media) = self.rtc.media(mid)
                            && let Some(pt) = media.remote_pts().first().copied()
                            && let Some(writer) = self.rtc.writer(mid)
                        {
                            let _ = writer.write(
                                pt,
                                Instant::now(),
                                str0m::media::MediaTime::new(ts, str0m::media::Frequency::new(clock_hz).unwrap()),
                                sample.data,
                            );
                        }
                    }
                }
            }
        });

        WebRtcHandle {
            local_addr,
            outbound_tx,
            inbound_rx,
            control_tx,
            connected,
            rx_samples,
            task,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn webrtc_dtls_srtp_loopback_connects_and_exchanges_media() {
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: true,
            video: true,
            direction: WebRtcDirection::SendRecv,
            bind_addr: loopback,
        })
        .await
        .expect("create WebRTC offerer");

        assert!(offer_sdp.contains("m=audio"));
        assert!(offer_sdp.contains("m=video"));
        assert!(offer_sdp.contains("a=fingerprint:"));

        let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, loopback)
            .await
            .expect("accept WebRTC offer");
        offerer
            .apply_answer(&answer_sdp)
            .expect("apply WebRTC answer");

        let handle_a = offerer.start();
        let mut handle_b = answerer.start();

        // Wait up to 4s for ICE + DTLS-SRTP handshake to complete on both peers
        let mut both_connected = false;
        for _ in 0..80 {
            if handle_a.is_connected() && handle_b.is_connected() {
                both_connected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            both_connected,
            "WebRTC ICE + DTLS-SRTP loopback handshake did not complete"
        );

        // Send synthetic Opus audio payloads from Offerer -> Answerer over DTLS-SRTP
        for _ in 0..5 {
            handle_a
                .outbound_tx
                .send(WebRtcOutboundSample {
                    kind: WebRtcMediaKind::Audio,
                    data: vec![0xFC, 0xFF, 0xFE, 0x01, 0x02, 0x03],
                    duration_ms: 20,
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let got = tokio::time::timeout(Duration::from_secs(2), handle_b.inbound_rx.recv())
            .await
            .ok()
            .flatten();
        assert!(
            got.is_some(),
            "Answerer did not receive decrypted WebRTC media sample from Offerer"
        );
        assert!(handle_b.rx_sample_count() >= 1);

        handle_a.stop();
        handle_b.stop();
    }
}
