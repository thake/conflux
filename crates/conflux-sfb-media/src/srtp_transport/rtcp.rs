use super::*;

pub const MS_RTP_VSR_SOURCE_ANY: u32 = 0xFFFF_FFFE;

/// Builds a 124-byte RFC 3550 **Compound RTCP** packet (`RR PT=201` + `SDES PT=202` +
/// `[MS-RTP]` 2.2.12.2 **VSR Video Source Request** `PSFB FMT=15 PT=206`) requesting active video.
pub fn build_ms_rtp_vsr_rtcp(
    sender_ssrc: u32,
    media_ssrc: u32,
    requested_msi: u32,
    request_id: u16,
    payload_type: u8,
) -> Vec<u8> {
    build_ms_rtp_vsr_rtcp_with_mode(
        sender_ssrc,
        media_ssrc,
        requested_msi,
        request_id,
        payload_type,
        0x00,
    )
}

/// Builds a 124-byte `[MS-RTP]` VSR Compound RTCP packet with an explicit `UCConfig Mode`
/// (`0x00` for `RTCAVMCU` main-video, `0x01` for `RTCASMCU` VbSS screen sharing).
pub fn build_ms_rtp_vsr_rtcp_with_mode(
    sender_ssrc: u32,
    media_ssrc: u32,
    requested_msi: u32,
    request_id: u16,
    payload_type: u8,
    uc_config_mode: u8,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(124);

    // --- 1. 8-byte RFC 3550 Empty Receiver Report (RR, PT=201) ---
    pkt.push(0x80); // V=2, P=0, RC=0
    pkt.push(201); // PT=201 (RR)
    pkt.extend_from_slice(&1u16.to_be_bytes()); // length = 1 (8 bytes)
    pkt.extend_from_slice(&sender_ssrc.to_be_bytes());

    // --- 2. 16-byte RFC 3550 SDES (PT=202, CNAME="sfb") ---
    pkt.push(0x81); // V=2, P=0, SC=1
    pkt.push(202); // PT=202 (SDES)
    pkt.extend_from_slice(&3u16.to_be_bytes()); // length = 3 (16 bytes)
    pkt.extend_from_slice(&sender_ssrc.to_be_bytes());
    pkt.extend_from_slice(&[1, 3, b's', b'f', b'b', 0, 0, 0]); // CNAME="sfb" + END + pad

    // --- 3. 12-byte RFC 4585 PSFB Header ---
    pkt.push(0x8F); // V=2, P=0, FMT=15 (AFB)
    pkt.push(206); // PT=206 (PSFB)
    pkt.extend_from_slice(&24u16.to_be_bytes()); // length in 32-bit words minus 1: (100/4)-1 = 24
    pkt.extend_from_slice(&sender_ssrc.to_be_bytes());
    pkt.extend_from_slice(&media_ssrc.to_be_bytes());

    // --- 20-byte [MS-RTP] VSR Header ---
    pkt.extend_from_slice(&1u16.to_be_bytes()); // AFB Type = 0x0001 (VSR)
    pkt.extend_from_slice(&88u16.to_be_bytes()); // FCI Length = 20 + 68 = 88 bytes
    pkt.extend_from_slice(&requested_msi.to_be_bytes()); // Requested MSI (0xFFFFFFFE = SOURCE_ANY)
    pkt.extend_from_slice(&request_id.to_be_bytes()); // Request Id
    pkt.extend_from_slice(&0u16.to_be_bytes()); // Reserve1
    pkt.push(0x00); // Version = 0
    pkt.push(if uc_config_mode == 0x01 { 0x01 } else { 0x80 }); // K=1 (request keyframe)
    pkt.push(0x01); // Number of Entries = 1
    pkt.push(0x44); // Entry Length = 68 bytes (0x44)
    pkt.extend_from_slice(&0u32.to_be_bytes()); // Reserve3

    // --- 68-byte (0x44) [MS-RTP] VSR Entry (exact Wireshark / MS-RTP 2.2.12.2.2 layout) ---
    let mut entry = [0u8; 68];
    entry[0] = payload_type; // offset 0 (1B): Payload Type (122 = X-H264UC)
    entry[1] = uc_config_mode; // offset 1 (1B): UCConfig Mode (0 = main-video, 1 = VbSS)
    entry[2] = 0x00; // offset 2 (1B): NoSPFrames / Baseline / CGS flags
    entry[3] = 0x3F; // offset 3 (1B): Aspect Ratio Bitmask (4:3, 16:9, 1:1, 3:4, 9:16, 20:3)
    entry[4..6].copy_from_slice(&1920u16.to_be_bytes()); // offset 4..6 (2B): Max Width (1080p Full HD)
    entry[6..8].copy_from_slice(&1080u16.to_be_bytes()); // offset 6..8 (2B): Max Height (1080p Full HD)
    entry[8..12].copy_from_slice(&50_000u32.to_be_bytes()); // offset 8..12 (4B): Min Bitrate (50 kbps)
    // offset 12..16 (4B): Reserved = 0
    entry[16..20].copy_from_slice(&200_000u32.to_be_bytes()); // offset 16..20 (4B): Bitrate Per Level (200 kbps)
    // offset 20..40 (20B = 10 x u16): Bitrate Histogram -> 1 receiver at bin 9 (2.05 Mbps for 1080p)
    entry[38..40].copy_from_slice(&1u16.to_be_bytes());
    // offset 40..44 (4B): Frame Rate Bit Mask (7.5, 12.5, 15, 25, 30 fps)
    entry[40..44].copy_from_slice(&0x0000_003Fu32.to_be_bytes());
    // offset 44..46 (2B): Number of MUST instances = 1
    entry[44..46].copy_from_slice(&1u16.to_be_bytes());
    // offset 46..48 (2B): Number of MAY instances = 0
    entry[46..48].copy_from_slice(&0u16.to_be_bytes());
    // offset 48..64 (16B = 8 x u16): Quality Histogram -> 1 receiver at quality level 7
    entry[60..62].copy_from_slice(&1u16.to_be_bytes());
    // offset 64..68 (4B): Max Number of Pixels (1920 * 1080 = 2,073,600)
    entry[64..68].copy_from_slice(&(1920u32 * 1080u32).to_be_bytes());
    pkt.extend_from_slice(&entry);

    debug_assert_eq!(pkt.len(), 124);
    pkt
}

/// Microsoft `[MS-H264PF]` Stream Layout SEI UUID (`{139FB1A9-446A-4DEC-8CBF-65B1E12D2CFD}`).
const MS_H264PF_STREAM_LAYOUT_UUID: [u8; 16] = [
    0x13, 0x9f, 0xb1, 0xa9, 0x44, 0x6a, 0x4d, 0xec, 0x8c, 0xbf, 0x65, 0xb1, 0xe1, 0x2d, 0x2c, 0xfd,
];

/// Microsoft `[MS-H264PF]` Bitstream Information SEI UUID (`{05FBC6B9-5A80-40E5-A22A-AB4020267E26}`).
const MS_H264PF_BITSTREAM_INFO_UUID: [u8; 16] = [
    0x05, 0xfb, 0xc6, 0xb9, 0x5a, 0x80, 0x40, 0xe5, 0xa2, 0x2a, 0xab, 0x40, 0x20, 0x26, 0x7e, 0x26,
];

/// Builds an `[MS-H264PF]` PACSI NAL unit (NAL type 30) matching native Skype for Business 2019:
/// `7e c0/80 80 07 22 <donc:u16>` + Stream Layout SEI (on IDR) + Bitstream Information SEI (every AU).
pub fn build_ms_h264pf_pacsi_nal(
    is_idr: bool,
    include_stream_layout: bool,
    donc: u16,
    ref_frm_cnt: u8,
    num_nalus: u8,
) -> Vec<u8> {
    build_ms_h264pf_pacsi_nal_with_layout(
        is_idr,
        include_stream_layout,
        donc,
        ref_frm_cnt,
        num_nalus,
        320,
        180,
        200_000,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_ms_h264pf_pacsi_nal_with_layout(
    is_idr: bool,
    include_stream_layout: bool,
    donc: u16,
    ref_frm_cnt: u8,
    num_nalus: u8,
    width: u16,
    height: u16,
    bitrate_bps: u32,
) -> Vec<u8> {
    let mut nal = Vec::with_capacity(96);
    // 1-byte PACSI NAL header: F=0, Type=30; NRI=3 (0x7E) on IDR, NRI=2 (0x5E) on P-frames (matches Android/Windows SfB)
    nal.push(if is_idr { 0x7E } else { 0x5E });
    // 3-byte RFC 6190 SVC NAL header extension (R=1, I=is_idr, PRID=0, N=1, DID=0, QID=0, TID=0, O=1, RR=3)
    nal.push(if is_idr { 0xC0 } else { 0x80 });
    nal.push(0x80);
    nal.push(0x07);
    // 1-byte PACSI flags matching native SfB 2019: T=1 (0x20 -> 2-byte DONC), S=1 (0x02)
    nal.push(0x22);
    nal.extend_from_slice(&donc.to_be_bytes());

    if include_stream_layout {
        // User Data Unregistered SEI NAL unit (type 6) carrying Microsoft Stream Layout SEI
        let mut sei_payload = Vec::with_capacity(42);
        sei_payload.extend_from_slice(&MS_H264PF_STREAM_LAYOUT_UUID);
        // LPB0..LPB7 (8 bytes): bit 0 of LPB0 set => PRID 0 layer present
        sei_payload.extend_from_slice(&[0x01, 0, 0, 0, 0, 0, 0, 0]);
        // R (7 bits = 0) | P (1 bit = 1 => Layer Description present)
        sei_payload.push(0x01);
        // LDSize = 16 bytes
        sei_payload.push(16);
        // 16-byte Layer Description matching native SfB 2019 & MCU VSR
        sei_payload.extend_from_slice(&width.to_be_bytes());
        sei_payload.extend_from_slice(&height.to_be_bytes());
        sei_payload.extend_from_slice(&width.to_be_bytes());
        sei_payload.extend_from_slice(&height.to_be_bytes());
        sei_payload.extend_from_slice(&bitrate_bps.to_be_bytes());
        sei_payload.push(0x00);
        sei_payload.push(0x00);
        sei_payload.extend_from_slice(&[0x00, 0x00]);

        let mut sei_nal = Vec::with_capacity(3 + sei_payload.len());
        sei_nal.push(0x06); // SEI NAL type 6
        sei_nal.push(0x05); // payloadType = 5 (user_data_unregistered)
        sei_nal.push(sei_payload.len() as u8);
        sei_nal.extend_from_slice(&sei_payload);

        nal.extend_from_slice(&(sei_nal.len() as u16).to_be_bytes());
        nal.extend_from_slice(&sei_nal);
    }

    // Per [MS-H264PF] & live Windows/Android SfB captures: 21-byte (0x15) Bitstream Info SEI
    // (16-byte UUID + ref_frm_cnt + num_nalus + 0x02 + 16-bit ms capture clock)
    let ts_ms = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u16)
        .unwrap_or(0))
    .to_be_bytes();
    let mut bs_nal = Vec::with_capacity(24);
    bs_nal.push(0x06); // SEI NAL type 6
    bs_nal.push(0x05); // payloadType = 5 (user_data_unregistered)
    bs_nal.push(21); // 0x15: 16-byte UUID + 5 bytes (matches Windows & Android SfB wire capture)
    bs_nal.extend_from_slice(&MS_H264PF_BITSTREAM_INFO_UUID);
    bs_nal.push(ref_frm_cnt);
    bs_nal.push(num_nalus);
    bs_nal.push(0x02);
    bs_nal.extend_from_slice(&ts_ms);
    nal.extend_from_slice(&(bs_nal.len() as u16).to_be_bytes());
    nal.extend_from_slice(&bs_nal);

    nal
}

/// Wraps an RTP H.264 packet's single-NAL or STAP-A payload with an `[MS-H264PF]` PACSI NAL (type 30)
/// inside a STAP-A (type 24) container (utility for tests/interoperability).
pub fn inject_ms_h264pf_pacsi_into_rtp(rtp: &[u8]) -> Option<Vec<u8>> {
    if rtp.len() < 13 {
        return None;
    }
    let payload = &rtp[12..];
    let nal_type = payload[0] & 0x1F;
    if nal_type == 28 || nal_type == 29 || nal_type == 30 {
        return None;
    }
    let is_idr = nal_type == 5 || nal_type == 7 || nal_type == 8;
    let pacsi = build_ms_h264pf_pacsi_nal(is_idr, is_idr, 0, 1, if is_idr { 3 } else { 1 });
    let mut out = Vec::with_capacity(rtp.len() + pacsi.len() + 6);
    out.extend_from_slice(&rtp[..12]);
    out.push(0x78);
    out.extend_from_slice(&(pacsi.len() as u16).to_be_bytes());
    out.extend_from_slice(&pacsi);
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// Standalone SRTCP TX/RX bridge for Video RTCP (`component_id = 2`):
/// - Outbound: `appsrc` (raw RTCP VSR) -> `srtpenc` (`rtcp_sink_0`/`rtcp_src_0`) -> `udpsink`
/// - Inbound:  `udpsrc` -> `srtpdec` (`rtcp_sink`/`rtcp_src`) -> `fakesink` (logs decrypted RTCP)
pub struct SrtpRtcpBridge {
    pipeline: gst::Pipeline,
    appsrc: gst::Element,
    rx_decrypted_rtcp: Arc<AtomicU64>,
    discovered_remote_msi: Arc<std::sync::atomic::AtomicU32>,
    quality: Arc<AdaptiveVideoQuality>,
}

impl SrtpRtcpBridge {
    pub fn new(cfg: &SrtpEndpointConfig) -> Result<Self> {
        Self::new_with_quality(
            cfg,
            Arc::new(AdaptiveVideoQuality::new(
                AdaptiveBitrateConfig::sfb_camera(),
            )),
        )
    }

    pub fn new_with_quality(
        cfg: &SrtpEndpointConfig,
        quality: Arc<AdaptiveVideoQuality>,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-srtp-rtcp-bridge");
        conflux_media::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-rtcp-bridge");

        let rtcp_caps = gst::Caps::builder("application/x-rtcp").build();
        let appsrc = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("caps", &rtcp_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("appsrc".into()))?;
        if let Ok(app_src) = appsrc.clone().downcast::<gst_app::AppSrc>() {
            conflux_media::pipeline::configure_live_appsrc(&app_src, 32, 64 * 1024);
        }

        let srtpenc = gst::ElementFactory::make("srtpenc")
            .property("key", gst::Buffer::from_slice(cfg.local_key))
            .property("mki", gst::Buffer::from_slice([1u8]))
            .property_from_str("rtp-cipher", "aes-128-icm")
            .property_from_str("rtp-auth", "hmac-sha1-80")
            .property_from_str("rtcp-cipher", "aes-128-icm")
            .property_from_str("rtcp-auth", "hmac-sha1-80")
            .build()
            .map_err(|_| MediaError::MissingElement("srtpenc".into()))?;

        let udpsink = gst::ElementFactory::make("udpsink")
            .property("host", &cfg.remote_host)
            .property("port", i32::from(cfg.remote_port))
            .property("sync", false)
            .property("async", false)
            .build()
            .map_err(|_| MediaError::MissingElement("udpsink".into()))?;

        let srtcp_caps = gst::Caps::builder("application/x-srtcp")
            .field("srtp-key", gst::Buffer::from_slice(cfg.remote_key))
            .field("mki", gst::Buffer::from_slice([1u8]))
            .field("srtp-cipher", "aes-128-icm")
            .field("srtp-auth", "hmac-sha1-80")
            .field("srtcp-cipher", "aes-128-icm")
            .field("srtcp-auth", "hmac-sha1-80")
            .field("roc", 0u32)
            .build();

        let udpsrc = gst::ElementFactory::make("udpsrc")
            .property("address", "127.0.0.1")
            .property("port", i32::from(cfg.local_bind_port))
            .property("caps", &srtcp_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("udpsrc".into()))?;

        let srtpdec = make("srtpdec")?;
        let caps_for_key = srtcp_caps.clone();
        srtpdec.connect("request-key", false, move |_args| {
            Some(caps_for_key.to_value())
        });

        let fakesink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .map_err(|_| MediaError::MissingElement("fakesink".into()))?;

        pipeline
            .add_many([&appsrc, &srtpenc, &udpsink, &udpsrc, &srtpdec, &fakesink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        appsrc
            .link_pads(Some("src"), &srtpenc, Some("rtcp_sink_0"))
            .map_err(|e| MediaError::Pipeline(format!("appsrc->srtpenc rtcp failed: {e}")))?;
        srtpenc
            .link_pads(Some("rtcp_src_0"), &udpsink, Some("sink"))
            .map_err(|e| MediaError::Pipeline(format!("srtpenc->udpsink rtcp failed: {e}")))?;

        udpsrc
            .link_pads(Some("src"), &srtpdec, Some("rtcp_sink"))
            .map_err(|e| MediaError::Pipeline(format!("udpsrc->srtpdec rtcp failed: {e}")))?;
        srtpdec
            .link_pads(Some("rtcp_src"), &fakesink, Some("sink"))
            .map_err(|e| MediaError::Pipeline(format!("srtpdec->fakesink rtcp failed: {e}")))?;

        let rx_decrypted_rtcp = Arc::new(AtomicU64::new(0));
        let discovered_remote_msi = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = Arc::clone(&rx_decrypted_rtcp);
        let msi_slot = Arc::clone(&discovered_remote_msi);
        let quality_bg = Arc::clone(&quality);
        if let Some(rtcp_src) = srtpdec.static_pad("rtcp_src") {
            rtcp_src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                let n = counter.fetch_add(1, Ordering::Relaxed);
                if let Some(gst::PadProbeData::Buffer(ref buf)) = info.data
                    && let Ok(map) = buf.map_readable()
                {
                    let bytes = map.as_slice();
                    // Feed decrypted RTCP Receiver Reports, REMB, and [MS-RTP] VSR ceilings
                    // directly into the adaptive video bitrate controller.
                    for fb in parse_rtcp_video_feedback(bytes) {
                        let prev = quality_bg.target_bps();
                        let next = quality_bg.on_rtcp_feedback(fb);
                        if next.abs_diff(prev) >= (prev / 10).max(15_000) {
                            info!(
                                feedback = ?fb,
                                prev_kbps = prev / 1000,
                                target_kbps = next / 1000,
                                tier = quality_bg.tier().label(),
                                "SDES-SRTCP video feedback adapted target bitrate"
                            );
                        }
                    }
                    // Scan compound RTCP sub-packets for SDES (PT=202) carrying a remote MSI
                    let mut off = 0usize;
                    while off + 8 <= bytes.len() {
                        let pt = bytes[off + 1];
                        let words = u16::from_be_bytes([bytes[off + 2], bytes[off + 3]]) as usize;
                        let sub_len = (words + 1) * 4;
                        if sub_len == 0 || off + sub_len > bytes.len() {
                            break;
                        }
                        if pt == 202 && sub_len >= 8 {
                            let ssrc = u32::from_be_bytes([
                                bytes[off + 4],
                                bytes[off + 5],
                                bytes[off + 6],
                                bytes[off + 7],
                            ]);
                            if ssrc > 0 {
                                msi_slot.store(ssrc, Ordering::Relaxed);
                            }
                        }
                        off += sub_len;
                    }
                    if n < 5 {
                        let pt = bytes.get(1).copied().unwrap_or(0);
                        let preview_len = bytes.len().min(160);
                        let hex: String = bytes[..preview_len]
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        info!(
                            pkt_idx = n,
                            len = bytes.len(),
                            rtcp_pt = pt,
                            hex_prefix = %hex,
                            "srtpdec decrypted inbound VIDEO RTCP packet!"
                        );
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        Ok(Self {
            pipeline,
            appsrc,
            rx_decrypted_rtcp,
            discovered_remote_msi,
            quality,
        })
    }

    pub fn quality(&self) -> Arc<AdaptiveVideoQuality> {
        Arc::clone(&self.quality)
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("SDES-SRTCP video RTCP/VSR bridge started");
        Ok(())
    }

    /// Encrypts and sends a raw RTCP packet (such as an `[MS-RTP]` VSR Video Source Request) via SRTCP.
    pub fn send_rtcp(&self, rtcp_bytes: &[u8]) {
        let buf = gst::Buffer::from_slice(rtcp_bytes.to_vec());
        let _: gst::FlowReturn = self.appsrc.emit_by_name("push-buffer", &[&buf]);
    }

    pub fn rx_decrypted_count(&self) -> u64 {
        self.rx_decrypted_rtcp.load(Ordering::Relaxed)
    }

    pub fn discovered_remote_msi(&self) -> Option<u32> {
        let v = self.discovered_remote_msi.load(Ordering::Relaxed);
        (v != 0).then_some(v)
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for SrtpRtcpBridge {
    fn drop(&mut self) {
        self.stop();
    }
}
