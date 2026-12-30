use super::*;

pub(super) struct OutboundWriterState {
    pub(super) audio_clock: RtpTimestampClock,
    pub(super) screen_audio_clock: RtpTimestampClock,
    pub(super) video_base_ts: u64,
    pub(super) video_ts_by_rid: std::collections::HashMap<Option<Rid>, u64>,
    pub(super) screen_video_base_ts: u64,
    pub(super) screen_video_ts: u64,
    pub(super) vp8_state_by_rid: std::collections::HashMap<Option<Rid>, (u16, u64)>,
    pub(super) screen_vp8_picture_id: u16,
    pub(super) screen_vp8_seq_no: u64,
    pub(super) write_err_logged: bool,
    pub(super) codec_mismatch_logged: bool,
    pub(super) first_video_tx_logged: bool,
    pub(super) first_screen_tx_logged: bool,
    pub(super) first_screen_audio_tx_logged: bool,
    pub(super) fallback_active_rids: std::collections::HashMap<String, Instant>,
    pub(super) local_addr: SocketAddr,
    pub(super) extended_vp8_descriptor: bool,
    pub(super) connected_bg: Arc<AtomicBool>,
    pub(super) tx_audio_bg: Arc<AtomicU64>,
    pub(super) tx_screen_audio_bg: Arc<AtomicU64>,
    pub(super) tx_video_bg: Arc<AtomicU64>,
    pub(super) tx_screen_video_bg: Arc<AtomicU64>,
    pub(super) tx_simulcast_bg: Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>>,
}

impl OutboundWriterState {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        local_addr: SocketAddr,
        extended_vp8_descriptor: bool,
        connected_bg: Arc<AtomicBool>,
        tx_audio_bg: Arc<AtomicU64>,
        tx_screen_audio_bg: Arc<AtomicU64>,
        tx_video_bg: Arc<AtomicU64>,
        tx_screen_video_bg: Arc<AtomicU64>,
        tx_simulcast_bg: Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>>,
    ) -> Self {
        let screen_video_base_ts = random_initial_rtp_timestamp(90_000);
        Self {
            audio_clock: RtpTimestampClock::new_randomized(48_000),
            screen_audio_clock: RtpTimestampClock::new_randomized(48_000),
            video_base_ts: random_initial_rtp_timestamp(90_000),
            video_ts_by_rid: std::collections::HashMap::new(),
            screen_video_base_ts,
            screen_video_ts: screen_video_base_ts,
            vp8_state_by_rid: std::collections::HashMap::new(),
            screen_vp8_picture_id: 0,
            screen_vp8_seq_no: 1,
            write_err_logged: false,
            codec_mismatch_logged: false,
            first_video_tx_logged: false,
            first_screen_tx_logged: false,
            first_screen_audio_tx_logged: false,
            fallback_active_rids: std::collections::HashMap::new(),
            local_addr,
            extended_vp8_descriptor,
            connected_bg,
            tx_audio_bg,
            tx_screen_audio_bg,
            tx_video_bg,
            tx_screen_video_bg,
            tx_simulcast_bg,
        }
    }

    pub(super) fn handle_sample(&mut self, peer: &mut WebRtcPeer, sample: WebRtcOutboundSample) {
        let mid_opt = match sample.kind {
            WebRtcMediaKind::Audio => peer.audio_mid,
            WebRtcMediaKind::ScreenAudio => peer.screen_audio_mid,
            WebRtcMediaKind::Video => peer.video_mid,
            WebRtcMediaKind::ScreenVideo => peer.screen_video_mid,
        };
        if let Some(mid) = mid_opt {
            // Resolve effective simulcast RID against negotiated `rids_tx()` on `mid`:
            // - Simulcast negotiated (`Rids::Specific`): validate requested RID, or route
            //   untagged frames (`sample.rid == None`) to the highest negotiated layer.
            // - Non-simulcast (`Rids::None`): if a multi-layer sender pushes `q`/`h`/`f`,
            //   forward only the highest layer (`"f"`) stripped of RID for seamless fallback.
            let effective_rid: Option<Rid> = if sample.kind == WebRtcMediaKind::Video {
                match peer.rtc.media(mid).map(|m| m.rids_tx()) {
                    Some(Rids::Specific(allowed)) => {
                        if let Some(ref wanted_str) = sample.rid {
                            let wanted = Rid::from(wanted_str.as_str());
                            if allowed.contains(&wanted) {
                                Some(wanted)
                            } else {
                                return;
                            }
                        } else {
                            // Route untagged single-layer frames onto the base
                            // simulcast layer (`q`, first SSRC) so SFUs like JVB
                            // and LiveKit always have an active primary stream.
                            allowed.first().copied()
                        }
                    }
                    Some(Rids::Any) => sample.rid.as_deref().map(Rid::from),
                    _ => {
                        if let Some(ref wanted_str) = sample.rid {
                            // Non-simulcast answerer fallback (`C2.2`): track all
                            // recently-active RIDs (450 ms window) and forward only
                            // the highest active RID (`"f" > "h" > "q"`) so 2-layer
                            // configs and low-BWE `"f"`-suspended states never black out!
                            let now_fb = Instant::now();
                            self.fallback_active_rids.insert(wanted_str.clone(), now_fb);
                            self.fallback_active_rids.retain(|_, t| {
                                now_fb.saturating_duration_since(*t) <= Duration::from_millis(450)
                            });
                            let rid_rank = |r: &str| -> u8 {
                                match r {
                                    "f" => 3,
                                    "h" => 2,
                                    "q" => 1,
                                    _ => 0,
                                }
                            };
                            let best_rank = self
                                .fallback_active_rids
                                .keys()
                                .map(|k| rid_rank(k))
                                .max()
                                .unwrap_or(0);
                            if rid_rank(wanted_str) < best_rank {
                                return;
                            }
                        }
                        None
                    }
                }
            } else {
                None
            };

            let now_sample = Instant::now();
            let (clock_hz, ts) = match sample.kind {
                WebRtcMediaKind::Audio => (
                    48_000u32,
                    self.audio_clock
                        .next_timestamp(now_sample, sample.duration_ms),
                ),
                WebRtcMediaKind::ScreenAudio => (
                    48_000u32,
                    self.screen_audio_clock
                        .next_timestamp(now_sample, sample.duration_ms),
                ),
                WebRtcMediaKind::Video => {
                    let entry = self
                        .video_ts_by_rid
                        .entry(effective_rid)
                        .or_insert(self.video_base_ts);
                    let t = if let Some(pts_90k) = sample.rtp_pts_90k {
                        let shifted = self.video_base_ts.wrapping_add(pts_90k);
                        let next = shifted.max(*entry);
                        *entry = next.wrapping_add(1);
                        next
                    } else {
                        let cur = *entry;
                        *entry = entry.wrapping_add((sample.duration_ms as u64) * 90);
                        cur
                    };
                    (90_000u32, t)
                }
                WebRtcMediaKind::ScreenVideo => {
                    let t = if let Some(pts_90k) = sample.rtp_pts_90k {
                        let shifted = self.screen_video_base_ts.wrapping_add(pts_90k);
                        let next = shifted.max(self.screen_video_ts);
                        self.screen_video_ts = next.wrapping_add(1);
                        next
                    } else {
                        let cur = self.screen_video_ts;
                        self.screen_video_ts = self
                            .screen_video_ts
                            .wrapping_add((sample.duration_ms as u64) * 90);
                        cur
                    };
                    (90_000u32, t)
                }
            };
            let fallback_pt = peer
                .rtc
                .media(mid)
                .and_then(|m| m.remote_pts().first().copied());
            if let Some(writer) = peer.rtc.writer(mid) {
                let is_video_kind = matches!(
                    sample.kind,
                    WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo
                );
                let chosen = if is_video_kind {
                    if let Some(wanted) = sample.codec {
                        let str0m_wanted = match wanted {
                            VideoCodec::H264 => str0m::format::Codec::H264,
                            VideoCodec::Vp8 => str0m::format::Codec::Vp8,
                            VideoCodec::Vp9 => str0m::format::Codec::Vp9,
                            VideoCodec::Av1 => str0m::format::Codec::Av1,
                        };
                        writer
                            .payload_params()
                            .find(|p| p.spec().codec == str0m_wanted)
                            .map(|p| (p.pt(), p.spec().codec))
                    } else {
                        writer
                            .payload_params()
                            .find(|p| p.spec().codec != str0m::format::Codec::Rtx)
                            .map(|p| (p.pt(), p.spec().codec))
                            .or_else(|| fallback_pt.map(|pt| (pt, str0m::format::Codec::Vp8)))
                    }
                } else {
                    writer
                        .payload_params()
                        .find(|p| p.spec().codec != str0m::format::Codec::Rtx)
                        .map(|p| (p.pt(), p.spec().codec))
                        .or_else(|| fallback_pt.map(|pt| (pt, str0m::format::Codec::Opus)))
                };
                if let Some((pt, negotiated_codec)) = chosen {
                    let is_vp8 = is_video_kind && negotiated_codec == str0m::format::Codec::Vp8;
                    // Frame-level SFrame / LiveKit / Jitsi AES-128-GCM E2EE
                    let wire_data = if let Some(ref cryptor) = peer.e2ee
                        && cryptor.is_enabled()
                    {
                        let e2ee_codec = match negotiated_codec {
                            str0m::format::Codec::Opus => crate::e2ee::E2eeMediaCodec::Opus,
                            str0m::format::Codec::Vp8 => crate::e2ee::E2eeMediaCodec::Vp8,
                            str0m::format::Codec::Vp9 => crate::e2ee::E2eeMediaCodec::Vp9,
                            str0m::format::Codec::H264 => crate::e2ee::E2eeMediaCodec::H264,
                            str0m::format::Codec::Av1 => crate::e2ee::E2eeMediaCodec::Av1,
                            _ => crate::e2ee::E2eeMediaCodec::Opus,
                        };
                        let Some(enc) = cryptor.encrypt_frame(e2ee_codec, ts as u32, &sample.data)
                        else {
                            if !self.write_err_logged {
                                self.write_err_logged = true;
                                warn!(
                                    %self.local_addr,
                                    kind = ?sample.kind,
                                    "Dropping outbound frame: E2EE enabled but encrypt_frame returned None"
                                );
                            }
                            return;
                        };
                        OutboundPayload::Owned(enc)
                    } else {
                        sample.data
                    };
                    let sample_len = wire_data.len();
                    let is_keyframe = is_video_kind
                        && if is_vp8 {
                            wire_data.first().is_some_and(|b| (b & 0x01) == 0)
                        } else {
                            true
                        };
                    let res: std::result::Result<(), String> = if is_vp8
                        && self.extended_vp8_descriptor
                    {
                        // mediasoup 3.14.x AND LiveKit VP8 SFU forwarding benefit from
                        // RFC 7741 extended 15-bit PictureID (`X=1, I=1, M=1`).
                        // `str0m`'s `DirectApi::stream_tx_by_mid(mid, effective_rid)`
                        // automatically stamps both `sdes:mid` and `sdes:rtp-stream-id`
                        // (`rid`) RTP header extensions per simulcast layer!
                        let (pic_id, seq_start) = if sample.kind == WebRtcMediaKind::ScreenVideo {
                            let pid = self.screen_vp8_picture_id;
                            self.screen_vp8_picture_id = pid.wrapping_add(1) & 0x7FFF;
                            let total = wire_data.len().div_ceil(1160) as u64;
                            let s = self.screen_vp8_seq_no;
                            self.screen_vp8_seq_no = self.screen_vp8_seq_no.wrapping_add(total);
                            (pid, s)
                        } else {
                            let st = self.vp8_state_by_rid.entry(effective_rid).or_insert((0, 1));
                            let pid = st.0;
                            st.0 = pid.wrapping_add(1) & 0x7FFF;
                            let total = wire_data.len().div_ceil(1160) as u64;
                            let s = st.1;
                            st.1 = st.1.wrapping_add(total);
                            (pid, s)
                        };
                        let now_wc = Instant::now();
                        let rtp_ts = ts as u32;
                        if let Some(stream) =
                            peer.rtc.direct_api().stream_tx_by_mid(mid, effective_rid)
                        {
                            const MAX_VP8_PAYLOAD: usize = 1160;
                            let mut pkt_buf = [0u8; MAX_VP8_PAYLOAD + 4];
                            let pid_hi = 0x80 | ((pic_id >> 8) as u8 & 0x7F);
                            let pid_lo = (pic_id & 0xFF) as u8;
                            let total_chunks = wire_data.len().div_ceil(MAX_VP8_PAYLOAD);
                            for (idx, chunk) in wire_data.chunks(MAX_VP8_PAYLOAD).enumerate() {
                                let seq = SeqNo::from(seq_start.wrapping_add(idx as u64));
                                pkt_buf[0] = if idx == 0 { 0x90 } else { 0x80 };
                                pkt_buf[1] = 0x80;
                                pkt_buf[2] = pid_hi;
                                pkt_buf[3] = pid_lo;
                                let end = 4 + chunk.len();
                                pkt_buf[4..end].copy_from_slice(chunk);
                                stream.write_rtp(
                                    RtpWrite::new(pt, seq, rtp_ts, now_wc, &pkt_buf[..end])
                                        .marker(idx + 1 == total_chunks)
                                        .nackable(true),
                                );
                            }
                            let _ = peer.rtc.handle_input(Input::Timeout(Instant::now()));
                            Ok(())
                        } else {
                            Err("no StreamTx for video mid/rid".into())
                        }
                    } else {
                        let writer = if let Some(rid) = effective_rid {
                            writer.rid(rid)
                        } else {
                            writer
                        };
                        writer
                            .write(
                                pt,
                                Instant::now(),
                                str0m::media::MediaTime::new(
                                    ts,
                                    str0m::media::Frequency::new(clock_hz).unwrap(),
                                ),
                                wire_data.into_vec(),
                            )
                            .map_err(|e| e.to_string())
                    };
                    match res {
                        Ok(()) => match sample.kind {
                            WebRtcMediaKind::Audio => {
                                self.tx_audio_bg.fetch_add(1, Ordering::Relaxed);
                            }
                            WebRtcMediaKind::ScreenAudio => {
                                self.tx_audio_bg.fetch_add(1, Ordering::Relaxed);
                                let n = self.tx_screen_audio_bg.fetch_add(1, Ordering::Relaxed) + 1;
                                if !self.first_screen_audio_tx_logged
                                    && self.connected_bg.load(Ordering::Relaxed)
                                {
                                    self.first_screen_audio_tx_logged = true;
                                    info!(
                                        %self.local_addr,
                                        ?pt,
                                        bytes = sample_len,
                                        pkt_num = n,
                                        "WebRTC sending outbound screen-share audio over DTLS-SRTP"
                                    );
                                }
                            }
                            WebRtcMediaKind::Video => {
                                if let Some(rid) = effective_rid
                                    && let Ok(mut map) = self.tx_simulcast_bg.lock()
                                {
                                    if let Some(cnt) = map.get_mut(&*rid) {
                                        *cnt += 1;
                                    } else {
                                        map.insert(rid.to_string(), 1);
                                    }
                                }
                                let n = self.tx_video_bg.fetch_add(1, Ordering::Relaxed) + 1;
                                if !self.first_video_tx_logged
                                    && self.connected_bg.load(Ordering::Relaxed)
                                {
                                    self.first_video_tx_logged = true;
                                    info!(
                                        %self.local_addr,
                                        ?pt,
                                        ?negotiated_codec,
                                        rid = ?effective_rid,
                                        bytes = sample_len,
                                        is_keyframe,
                                        frame_num = n,
                                        "WebRTC sending outbound video over DTLS-SRTP"
                                    );
                                }
                            }
                            WebRtcMediaKind::ScreenVideo => {
                                self.tx_video_bg.fetch_add(1, Ordering::Relaxed);
                                let n = self.tx_screen_video_bg.fetch_add(1, Ordering::Relaxed) + 1;
                                if !self.first_screen_tx_logged
                                    && self.connected_bg.load(Ordering::Relaxed)
                                {
                                    self.first_screen_tx_logged = true;
                                    info!(
                                        %self.local_addr,
                                        ?pt,
                                        ?negotiated_codec,
                                        bytes = sample_len,
                                        is_keyframe,
                                        frame_num = n,
                                        "WebRTC sending outbound screen share over DTLS-SRTP"
                                    );
                                }
                            }
                        },
                        Err(e) if !self.write_err_logged => {
                            self.write_err_logged = true;
                            warn!(error = %e, ?pt, kind = ?sample.kind, "WebRTC writer.write error");
                        }
                        Err(_) => {}
                    }
                } else if is_video_kind && !self.codec_mismatch_logged {
                    self.codec_mismatch_logged = true;
                    warn!(
                        %self.local_addr,
                        wanted_codec = ?sample.codec,
                        kind = ?sample.kind,
                        "Dropping outbound WebRTC video sample: codec not negotiated on transceiver"
                    );
                }
            }
        }
    }
}

/// Generates a randomized non-zero initial RTP timestamp per RFC 3550 §5.1 using OS-seeded entropy.
fn random_initial_rtp_timestamp(min_floor: u64) -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u64(min_floor);
    let raw = (h.finish() as u32 & 0x7FFF_FFFF) as u64;
    raw.max(min_floor)
}

/// Monotonic RTP sample clock that advances smoothly by exact frame durations during contiguous
/// capture and catches up to wall-clock elapsed time after mute/DTX silence gaps so `str0m`'s
/// RTCP Sender Report NTP↔RTP mapping never jumps backwards on unmute.
pub(super) struct RtpTimestampClock {
    clock_hz: u64,
    next_ts: u64,
    last_sent_at: Option<Instant>,
    last_duration_ms: u32,
}

impl RtpTimestampClock {
    fn new_randomized(clock_hz: u64) -> Self {
        Self {
            clock_hz,
            next_ts: random_initial_rtp_timestamp(clock_hz),
            last_sent_at: None,
            last_duration_ms: 0,
        }
    }

    fn next_timestamp(&mut self, now: Instant, duration_ms: u32) -> u64 {
        let dur_ticks = (duration_ms as u64).saturating_mul(self.clock_hz) / 1000;
        if let Some(prev_at) = self.last_sent_at {
            let elapsed = now.saturating_duration_since(prev_at);
            let gap_threshold_ms = ((self.last_duration_ms.max(20) as u64) * 4).max(200);
            if elapsed.as_millis() as u64 > gap_threshold_ms {
                let elapsed_ticks = (elapsed.as_secs_f64() * self.clock_hz as f64).round() as u64;
                let prev_dur_ticks =
                    (self.last_duration_ms as u64).saturating_mul(self.clock_hz) / 1000;
                let extra_ticks = elapsed_ticks.saturating_sub(prev_dur_ticks);
                self.next_ts = self.next_ts.wrapping_add(extra_ticks);
            }
        }
        let ts = self.next_ts;
        self.next_ts = self.next_ts.wrapping_add(dur_ticks.max(1));
        self.last_sent_at = Some(now);
        self.last_duration_ms = duration_ms;
        ts
    }
}

/// Non-blocking UDP burst pacer for `!bwe_enabled` peers (e.g. BBB 3.0 SFU):
/// sends small packets (<400 B: STUN, RTCP, DTLS, Opus audio) and the first 10 large video
/// packets immediately, then drains excess keyframe packets 10 per 2 ms via `tokio::select!`.
/// Extracts the 4-byte RTP SSRC when `bytes` is an RTP packet per RFC 7983 / RFC 5761
/// (first byte `128..=191`, second byte outside RTCP `192..=223`, length >= 12).
/// Returns `None` for STUN (`0..=3`), DTLS (`20..=63`), and RTCP (`192..=223`).
fn rtp_ssrc_if_rtp(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 12 {
        return None;
    }
    let b0 = bytes[0];
    let b1 = bytes[1];
    if (128..=191).contains(&b0) && !(192..=223).contains(&b1) {
        Some(u32::from_be_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11],
        ]))
    } else {
        None
    }
}

/// Non-blocking outbound UDP burst pacer for non-BWE peers (e.g. BBB 3.0 SFU).
///
/// Spreads large RTP video keyframe bursts into 10-packet / 2 ms batches drained via the
/// `tokio::select!` loop without blocking `poll_output()` or delaying STUN/DTLS/RTCP/audio.
/// Tracks queued SSRCs so small trailing RTP packets (`M=1` or delta frames < 400 B) on a
/// video SSRC that already has queued packets stay strictly in sequence order instead of
/// reordering ahead and triggering spurious SFU NACKs.
pub(super) struct NonBweBurstPacer {
    queue: std::collections::VecDeque<(Option<u32>, str0m::net::Transmit)>,
    queued_ssrcs: std::collections::HashMap<u32, usize>,
    next_flush: Option<Instant>,
    burst_window_start: Option<Instant>,
    burst_large_sent: u32,
    overflow_drops: u64,
}

impl NonBweBurstPacer {
    pub(super) fn new() -> Self {
        Self {
            queue: std::collections::VecDeque::new(),
            queued_ssrcs: std::collections::HashMap::new(),
            next_flush: None,
            burst_window_start: None,
            burst_large_sent: 0,
            overflow_drops: 0,
        }
    }

    pub(super) fn begin_poll_pass(&mut self) {
        let now = Instant::now();
        if self
            .burst_window_start
            .is_some_and(|start| now.saturating_duration_since(start) >= Duration::from_millis(2))
        {
            self.burst_window_start = None;
            self.burst_large_sent = 0;
        }
    }

    /// Returns `None` if `t` was queued for paced delivery, or `Some(t)` to transmit immediately.
    pub(super) fn enqueue_or_pass(
        &mut self,
        bwe_enabled: bool,
        t: str0m::net::Transmit,
    ) -> Option<str0m::net::Transmit> {
        if bwe_enabled {
            return Some(t);
        }
        let Some(ssrc) = rtp_ssrc_if_rtp(&t.contents) else {
            // STUN, DTLS, and RTCP always bypass pacing immediately.
            return Some(t);
        };
        let ssrc_already_queued = self.queued_ssrcs.get(&ssrc).copied().unwrap_or(0) > 0;
        let is_large = t.contents.len() >= 400;
        let now = Instant::now();
        if self
            .burst_window_start
            .is_some_and(|start| now.saturating_duration_since(start) >= Duration::from_millis(2))
        {
            self.burst_window_start = None;
            self.burst_large_sent = 0;
        }
        let must_queue = ssrc_already_queued
            || (is_large && (!self.queue.is_empty() || self.burst_large_sent >= 10));
        if must_queue {
            if self.queue.len() < 512 {
                *self.queued_ssrcs.entry(ssrc).or_insert(0) += 1;
                self.queue.push_back((Some(ssrc), t));
                if self.next_flush.is_none() {
                    self.next_flush = Some(now + Duration::from_millis(2));
                }
            } else {
                self.overflow_drops += 1;
                if self.overflow_drops == 1 || self.overflow_drops.is_multiple_of(100) {
                    warn!(
                        drops = self.overflow_drops,
                        "NonBweBurstPacer queue full (512 pkts); dropping excess RTP packet"
                    );
                }
            }
            return None;
        }
        if is_large {
            if self.burst_window_start.is_none() {
                self.burst_window_start = Some(now);
            }
            self.burst_large_sent += 1;
        }
        Some(t)
    }

    pub(super) fn sleep_duration(&self, now: Instant) -> Option<Duration> {
        self.next_flush.map(|t| t.saturating_duration_since(now))
    }

    pub(super) fn take_batch(&mut self) -> Vec<str0m::net::Transmit> {
        let mut out = Vec::with_capacity(10);
        for _ in 0..10 {
            let Some((ssrc_opt, t)) = self.queue.pop_front() else {
                break;
            };
            if let Some(ssrc) = ssrc_opt
                && let Some(cnt) = self.queued_ssrcs.get_mut(&ssrc)
            {
                *cnt = cnt.saturating_sub(1);
                if *cnt == 0 {
                    self.queued_ssrcs.remove(&ssrc);
                }
            }
            out.push(t);
        }
        out
    }

    /// Re-arms the next burst flush window *after* the batch UDP sends complete so slow kernel
    /// backpressure cannot starve `socket.recv_from` / `control_rx` in the `biased;` select loop.
    pub(super) fn arm_next_flush_after_send(&mut self, sent_count: usize) {
        let now = Instant::now();
        self.burst_window_start = Some(now);
        self.burst_large_sent = sent_count as u32;
        self.next_flush = if self.queue.is_empty() {
            None
        } else {
            Some(now + Duration::from_millis(2))
        };
    }
}

/// Scans an SDP answer for a secondary outbound video m-section (e.g. Jitsi simultaneous
/// screen share `l-v-screen`) distinct from `primary_video_mid`.
pub(super) fn detect_secondary_screen_video_mid(
    ans_sdp: &str,
    primary_video_mid: Option<Mid>,
) -> Option<Mid> {
    let mut cur_is_video = false;
    let mut cur_mid: Option<String> = None;
    let mut cur_sends = false;
    let mut found_screen_mid: Option<Mid> = None;
    let flush_sec = |is_vid: bool,
                     mid_opt: &Option<String>,
                     sends: bool,
                     v_mid: Option<Mid>,
                     out: &mut Option<Mid>| {
        if is_vid
            && sends
            && let Some(m_str) = mid_opt.as_deref()
        {
            let m = Mid::from(m_str);
            if v_mid != Some(m) && out.is_none() {
                *out = Some(m);
            }
        }
    };
    for raw_l in ans_sdp.lines() {
        let t = raw_l.trim();
        if t.starts_with("m=") {
            flush_sec(
                cur_is_video,
                &cur_mid,
                cur_sends,
                primary_video_mid,
                &mut found_screen_mid,
            );
            cur_is_video = t.starts_with("m=video");
            cur_mid = None;
            cur_sends = false;
        } else if let Some(m_val) = t.strip_prefix("a=mid:") {
            cur_mid = Some(m_val.trim().to_string());
        } else if t == "a=sendonly" || t == "a=sendrecv" {
            cur_sends = true;
        }
    }
    flush_sec(
        cur_is_video,
        &cur_mid,
        cur_sends,
        primary_video_mid,
        &mut found_screen_mid,
    );
    found_screen_mid
}

pub(super) async fn send_transmit_pkt(
    sockets: &super::sockets::WebRtcSockets,
    turn_relay: Option<&TurnAllocation>,
    dead_turn_relayed_addr: Option<SocketAddr>,
    local_addr: SocketAddr,
    send_err_logged: &mut bool,
    t: &str0m::net::Transmit,
) {
    if let Some(turn) = turn_relay
        && t.source == turn.relayed_addr()
    {
        turn.send_to_peer(t.destination, t.contents.to_vec());
    } else if dead_turn_relayed_addr == Some(t.source) {
        // TURN TCP/TLS allocation died; drop packets sourced from its stale relayed address
        // rather than sending them out via the local UDP host socket.
    } else if let Err(e) = sockets.send_to(t.source, t.destination, &t.contents).await
        && !*send_err_logged
    {
        *send_err_logged = true;
        warn!(%local_addr, dest = %t.destination, error = %e, "WebRTC UDP send_to error");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use str0m::net::{Protocol, Transmit};

    fn make_rtp(size: usize, ssrc: u32) -> Transmit {
        let addr: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let mut buf = vec![0xAB; size.max(12)];
        buf[0] = 0x80; // V=2 RTP
        buf[1] = 0x60; // PT=96 (video)
        buf[8..12].copy_from_slice(&ssrc.to_be_bytes());
        Transmit {
            proto: Protocol::Udp,
            source: addr,
            destination: addr,
            contents: buf.into(),
        }
    }

    fn make_rtcp(size: usize) -> Transmit {
        let addr: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let mut buf = vec![0x00; size.max(8)];
        buf[0] = 0x80;
        buf[1] = 200; // RTCP SR
        Transmit {
            proto: Protocol::Udp,
            source: addr,
            destination: addr,
            contents: buf.into(),
        }
    }

    #[test]
    fn non_bwe_burst_pacer_preserves_video_ssrc_order_and_bypasses_control_and_audio() {
        let mut pacer = NonBweBurstPacer::new();
        pacer.begin_poll_pass();
        let video_ssrc = 0x1122_3344;
        let audio_ssrc = 0x5566_7788;

        // First 10 large video packets transmit immediately without queueing.
        for _ in 0..10 {
            assert!(
                pacer
                    .enqueue_or_pass(false, make_rtp(1200, video_ssrc))
                    .is_some()
            );
        }
        assert!(pacer.sleep_duration(Instant::now()).is_none());

        // Packets 11..=25 queue for 2 ms paced flush without blocking.
        for _ in 0..15 {
            assert!(
                pacer
                    .enqueue_or_pass(false, make_rtp(1200, video_ssrc))
                    .is_none()
            );
        }
        assert!(pacer.sleep_duration(Instant::now()).is_some());

        // Small trailing video packet (<400 B, e.g. M=1) on the SAME video SSRC MUST queue
        // behind earlier packets of that SSRC so it never reorders and triggers SFU NACKs!
        assert!(
            pacer
                .enqueue_or_pass(false, make_rtp(180, video_ssrc))
                .is_none()
        );

        // RTCP control packets and small Opus audio on a DIFFERENT SSRC still bypass immediately!
        assert!(pacer.enqueue_or_pass(false, make_rtcp(80)).is_some());
        assert!(
            pacer
                .enqueue_or_pass(false, make_rtp(80, audio_ssrc))
                .is_some()
        );

        // Draining takes 10 then 6 packets (15 large + 1 trailing small) and clears the timer.
        let b1 = pacer.take_batch();
        assert_eq!(b1.len(), 10);
        pacer.arm_next_flush_after_send(b1.len());
        assert!(pacer.sleep_duration(Instant::now()).is_some());
        let b2 = pacer.take_batch();
        assert_eq!(b2.len(), 6);
        pacer.arm_next_flush_after_send(b2.len());
        assert!(pacer.sleep_duration(Instant::now()).is_none());
    }
}
