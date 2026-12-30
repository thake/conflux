//! Deterministic mutation-fuzzing smoke suite for Conflux's untrusted wire parsers.
//!
//! Exercises the exact same parser surfaces targeted by `fuzz/fuzz_targets/*` on stable Rust
//! during every `cargo test` / CI run using realistic protocol seeds plus 10,000+ bit-flip,
//! truncation, splice, length-boundary, and adversarial UTF-8/nesting mutations.
//! Any panic, integer overflow, or slice out-of-bounds crash fails CI immediately.

#![cfg(all(
    feature = "protocol-sfb",
    feature = "protocol-bbb",
    feature = "protocol-livekit",
    feature = "protocol-cms",
    feature = "protocol-jitsi",
    feature = "protocol-matrix"
))]

use conflux_media::e2ee::{E2eeMediaCodec, FrameCryptor};

/// Deterministic xorshift64* PRNG so fuzz mutations are 100% reproducible across runs.
struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn mutate(&mut self, seed: &[u8], max_len: usize) -> Vec<u8> {
        let mut buf = seed.to_vec();
        let ops = 1 + self.next_usize(4);
        for _ in 0..ops {
            match self.next_usize(7) {
                0 if !buf.is_empty() => {
                    // Single bit flip
                    let idx = self.next_usize(buf.len());
                    buf[idx] ^= 1u8 << (self.next_usize(8) as u8);
                }
                1 if !buf.is_empty() => {
                    // Replace byte with interesting boundary value
                    const INTERESTING: &[u8] = &[
                        0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff, b'<', b'"', b'{', b'\\', b'\r', b'\n',
                    ];
                    let idx = self.next_usize(buf.len());
                    buf[idx] = INTERESTING[self.next_usize(INTERESTING.len())];
                }
                2 if !buf.is_empty() => {
                    // Truncate to random prefix
                    let new_len = self.next_usize(buf.len());
                    buf.truncate(new_len);
                }
                3 if buf.len() < max_len => {
                    // Insert random bytes
                    let n = 1 + self.next_usize(16);
                    let pos = self.next_usize(buf.len() + 1);
                    for _ in 0..n {
                        if buf.len() >= max_len {
                            break;
                        }
                        buf.insert(pos, (self.next_u64() & 0xff) as u8);
                    }
                }
                4 if buf.len() >= 2 => {
                    // Delete random slice
                    let a = self.next_usize(buf.len());
                    let b = a + 1 + self.next_usize(buf.len() - a);
                    buf.drain(a..b);
                }
                5 if buf.len() >= 4 && buf.len() < max_len => {
                    // Duplicate a slice (tests amplification / repeated headers)
                    let a = self.next_usize(buf.len() - 1);
                    let len = (1 + self.next_usize(buf.len() - a))
                        .min(32)
                        .min(max_len - buf.len());
                    let chunk = buf[a..a + len].to_vec();
                    let pos = self.next_usize(buf.len() + 1);
                    buf.splice(pos..pos, chunk);
                }
                _ => {
                    // Overwrite 2 or 4 bytes with extreme length fields
                    if buf.len() >= 2 {
                        let pos = self.next_usize(buf.len() - 1);
                        let v: u16 = match self.next_usize(4) {
                            0 => 0,
                            1 => 1,
                            2 => u16::MAX,
                            _ => 0x8000,
                        };
                        buf[pos..pos + 2].copy_from_slice(&v.to_be_bytes());
                    }
                }
            }
        }
        buf
    }
}

#[test]
fn fuzz_smoke_sframe_e2ee_never_panics_on_mutated_frames() {
    let cryptor = FrameCryptor::from_passphrase("conflux-fuzz-smoke-key", b"conflux-salt");
    let codecs = [
        E2eeMediaCodec::Opus,
        E2eeMediaCodec::Vp8,
        E2eeMediaCodec::H264,
        E2eeMediaCodec::Vp9,
        E2eeMediaCodec::Av1,
    ];
    let mut seeds: Vec<Vec<u8>> = vec![
        vec![],
        vec![0x00],
        vec![0xff; 32],
        vec![0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00, 0x33],
        vec![
            0x90, 0x01, 0x02, 0x03, 0x9d, 0x01, 0x2a, 0x80, 0x02, 0xe0, 0x01,
        ],
    ];
    // Include genuine SFrame-encrypted frames across all 5 codecs as high-value seeds.
    for (idx, codec) in codecs.iter().copied().enumerate() {
        if let Some(enc) = cryptor.encrypt_frame(
            codec,
            1000 + idx as u32,
            &[0x00, 0x00, 0x01, 0x65, 0xaa, 0xbb, 0xcc, 0xdd, 0xee],
        ) {
            seeds.push(enc);
        }
    }

    let mut rng = XorShift64(0xC0FF_EE01_5F7A_9911);
    for i in 0..3_000 {
        let seed = &seeds[i % seeds.len()];
        let mutated = rng.mutate(seed, 2048);
        let codec = codecs[i % codecs.len()];
        let _ = cryptor.decrypt_frame(codec, &mutated);
        if i % 8 == 0
            && let Some(enc) = cryptor.encrypt_frame(codec, (i as u32).wrapping_add(1), &mutated)
        {
            let _ = cryptor.decrypt_frame(codec, &enc);
        }
    }
}

#[test]
fn fuzz_smoke_sfb_wire_parsers_never_panic_on_mutated_inputs() {
    let binary_seeds: &[&[u8]] = &[
        &[],
        &[
            0x00, 0x17, 0x00, 0x04, 0x21, 0x12, 0xa4, 0x42, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11,
            0x00, 0x12, 0x00, 0x08,
        ],
        &conflux_media::quality::build_rtcp_remb(1000, 2000, 1_500_000),
        &conflux_media::quality::build_rtcp_receiver_report(1000, 2000, 12, 5, 42),
        &conflux_sfb_media::srtp_transport::build_ms_rtp_vsr_rtcp(1000, 2000, 0xFFFF_FFFE, 1, 122),
        &[
            0x80, 0x7a, 0x00, 0x01, 0, 0, 0, 90, 0, 0, 0x03, 0xe8, 0x67, 0x42, 0xc0, 0x1e,
        ],
    ];
    let text_seeds: &[&str] = &[
        "https://meet.example.org/alice/ABCD1234",
        "lync15://confjoin?url=https%3A%2F%2Fmeet.example.org%2Falice%2FABCD1234",
        "<html sb-data-validMeeting='true' sb-data-isLwaEnabled='true' sb-data-conferenceUri='sip:a@example.org;gruu;opaque=app:conf:focus:id:ABCD1234'></html>",
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 5000 RTP/SAVP 9\r\nc=IN IP4 127.0.0.1\r\na=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA|2^31|1:1\r\na=candidate:1 1 UDP 2130706431 127.0.0.1 5000 typ host\r\n",
    ];

    let mut rng = XorShift64(0x5FB0_1234_9988_7766);
    for i in 0..3_000 {
        let bin = rng.mutate(binary_seeds[i % binary_seeds.len()], 2048);
        let _ = conflux_sfb::turn::TurnAllocation::parse_data_indication(&bin);
        let _ = conflux_media::quality::parse_rtcp_video_feedback(&bin);
        let _ = conflux_sfb_media::srtp_transport::inject_ms_h264pf_pacsi_into_rtp(&bin);

        let raw_txt = rng.mutate(text_seeds[i % text_seeds.len()].as_bytes(), 2048);
        let txt = String::from_utf8_lossy(&raw_txt);
        let _ = conflux_sfb::meeting_url::MeetingUrl::parse(&txt);
        let _ = conflux_sfb::launcher::decode_sfb_escaped(&txt);
        let _ = conflux_sfb::launcher::parse_join_launcher_html(
            "https://meet.example.org/alice/ABCD1234",
            200,
            Some("sfb.example.org".into()),
            None,
            &txt,
        );
        let _ = conflux_sfb::media_negotiation::parse_sdp_sections(&txt);
        let _ = conflux_sfb::media_negotiation::parse_sdp_answer(&txt);
    }
}

#[test]
fn fuzz_smoke_jitsi_jingle_and_colibri_never_panic_on_mutated_inputs() {
    let xml_seeds: &[&str] = &[
        "<iq id='1' from='focus@auth.meet.example' type='set'><jingle xmlns='urn:xmpp:jingle:1' action='session-initiate' sid='s1'><content name='audio'><description xmlns='urn:xmpp:jingle:apps:rtp:1' media='audio'><payload-type id='111' name='opus' clockrate='48000' channels='2'/></description><transport xmlns='urn:xmpp:jingle:transports:ice-udp:1' ufrag='abcd' pwd='efghijklmnopqrstuvwxyz'><fingerprint xmlns='urn:xmpp:jingle:apps:dtls:0' hash='sha-256' setup='actpass'>AA:BB:CC</fingerprint><candidate ip='127.0.0.1' port='10000' protocol='udp' type='host' foundation='1' component='1' priority='2130706431'/></transport></content><group xmlns='urn:xmpp:jingle:apps:grouping:0' semantics='BUNDLE'><content name='audio'/></group></jingle></iq>",
        "<iq><jingle action='source-add' sid='x'><content name='video'><description media='video'><source xmlns='urn:xmpp:jingle:apps:rtp:ssma:0' ssrc='12345'><parameter name='cname' value='c1'/></source></description></content></jingle></iq>",
    ];
    let json_seeds: &[&str] = &[
        r#"{"colibriClass":"DominantSpeakerEndpointChangeEvent","dominantSpeakerEndpoint":"a1b2c3d4"}"#,
        r#"{"colibriClass":"SenderVideoConstraints","videoConstraints":{"idealHeight":720}}"#,
        r#"{"type":"new-poll","pollId":"p1","question":"Ship?","answers":[{"name":"Yes"},{"name":"No"}]}"#,
        r#"{"type":"rooms","rooms":{"r1":{"id":"r1","jid":"r1@breakout.meet.example","name":"Alpha","isMainRoom":false,"participants":{"u1":{"displayName":"Alice"}}}}}"#,
        "https://meet.example.org/conflux-room#config.startWithAudioMuted=true",
    ];

    let mut rng = XorShift64(0x1175_1A0B_CDEF_0123);
    for i in 0..3_000 {
        let raw_xml = rng.mutate(xml_seeds[i % xml_seeds.len()].as_bytes(), 4096);
        let xml = String::from_utf8_lossy(&raw_xml);
        if let Some(stanza) = conflux_jitsi::jingle::parse_jingle_iq(&xml) {
            let _ = conflux_jitsi::jingle::jingle_to_unified_plan_sdp_full(
                &stanza,
                &[],
                &["q", "h", "f"],
                Some(true),
            );
        }

        let raw_json = rng.mutate(json_seeds[i % json_seeds.len()].as_bytes(), 2048);
        let txt = String::from_utf8_lossy(&raw_json);
        let _ = conflux_jitsi::url::JitsiMeetingUrl::parse(&txt);
        let _ = conflux_jitsi::client::parse_colibri_dominant_speaker(&txt);
        let _ = conflux_jitsi::client::parse_colibri_sender_constraints(&txt);
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) {
            let _ = conflux_jitsi::client::parse_jitsi_new_poll(&val);
            let _ = conflux_jitsi::client::parse_jitsi_breakout_rooms(&val);
        }
    }
}

#[test]
fn fuzz_smoke_cms_bbb_livekit_matrix_parsers_never_panic_on_mutated_inputs() {
    let seeds: &[&str] = &[
        "https://cms.example.org/en-US/meeting/123456?passcode=9999",
        "https://cms.example.org/invited.sf?id=123456&secret=abc",
        "eyJhbGciOiJIUzI1NiJ9.eyJwYXJ0aWNpcGFudEd1aWQiOiJwMSIsImNhbGxHdWlkIjoiYzEiLCJuYW1lIjoiQWxpY2UifQ.sig",
        "https://bbb.example.org/b/abc-def-ghi",
        "livekit://rtc.example.org/room-1?token=eyJhbGciOiJIUzI1NiJ9.eyJ2aWRlbyI6eyJyb29tIjoiciJ9fQ.sig",
        "matrix://matrix.example.org/room-1",
        "<response><returncode>SUCCESS</returncode><version>2.0</version><bbbVersion>3.0.44</bbbVersion></response>",
        r#"{"type":"draw","x":10.0,"y":20.0,"props":{"color":"red","segments":[{"type":"free","points":[{"x":0.0,"y":0.0},{"x":10.0,"y":5.0}]}]}}"#,
        r#"{"org.matrix.msc3381.poll.start":{"question":{"org.matrix.msc1767.text":"Lunch?"},"answers":[{"id":"a1","org.matrix.msc1767.text":"Pizza"}]}}"#,
    ];

    let mut rng = XorShift64(0xBBBC_3540_4242_CAFE);
    for i in 0..3_000 {
        let raw = rng.mutate(seeds[i % seeds.len()].as_bytes(), 2048);
        let txt = String::from_utf8_lossy(&raw);
        let _ = conflux_cms::url::CmsMeetingUrl::parse(&txt);
        let _ = conflux_cms::types::CmsJwtClaims::decode_unverified(&txt);
        let _ = conflux_bbb::url::BbbMeetingUrl::parse(&txt);
        let _ = conflux_bbb::version::BbbServerVersion::parse_api_response(&txt);
        let _ = conflux_bbb::version::BbbServerVersion::parse_api_xml(&txt);
        let _ = conflux_livekit::url::LiveKitMeetingUrl::parse(&txt);
        let _ = conflux_matrix::url::MatrixCallUrl::parse(&txt);
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) {
            let _ = conflux_bbb::whiteboard::parse_tldraw_annotation("ann-1", &val, 1280.0, 720.0);
            let _ = conflux_matrix::client::parse_matrix_poll_start("$ev1", &val);
        }
    }
}

#[test]
fn fuzz_smoke_adversarial_edge_cases_deep_nesting_utf8_and_boundaries() {
    let cryptor = FrameCryptor::from_passphrase("edge-case-key", b"edge-salt");
    let deep_xml = format!("{}<jingle/>{}", "<a>".repeat(120), "</a>".repeat(120));
    let deep_json = format!("{}0{}", "[".repeat(120), "]".repeat(120));
    let utf8_chaos =
        "🚀🎉\u{202e}https://meet.example.org/äöü/日本語?token=🔥&livekitUrl=ws://127.0.0.1:7880";
    let huge_zeros = vec![0u8; 8192];
    let huge_ff = vec![0xffu8; 8192];

    for bin in [&[][..], &[0x80], &[0xff; 64], &huge_zeros, &huge_ff] {
        let _ = conflux_sfb::turn::TurnAllocation::parse_data_indication(bin);
        let _ = conflux_media::quality::parse_rtcp_video_feedback(bin);
        let _ = conflux_sfb_media::srtp_transport::inject_ms_h264pf_pacsi_into_rtp(bin);
        for codec in [
            E2eeMediaCodec::Opus,
            E2eeMediaCodec::Vp8,
            E2eeMediaCodec::H264,
            E2eeMediaCodec::Vp9,
            E2eeMediaCodec::Av1,
        ] {
            let _ = cryptor.decrypt_frame(codec, bin);
        }
    }

    for txt in ["", &deep_xml, &deep_json, utf8_chaos] {
        let _ = conflux_sfb::meeting_url::MeetingUrl::parse(txt);
        let _ = conflux_sfb::launcher::decode_sfb_escaped(txt);
        let _ = conflux_sfb::media_negotiation::parse_sdp_sections(txt);
        let _ = conflux_sfb::media_negotiation::parse_sdp_answer(txt);
        let _ = conflux_jitsi::jingle::parse_jingle_iq(txt);
        let _ = conflux_jitsi::client::parse_colibri_dominant_speaker(txt);
        let _ = conflux_jitsi::client::parse_colibri_sender_constraints(txt);
        let _ = conflux_cms::url::CmsMeetingUrl::parse(txt);
        let _ = conflux_cms::types::CmsJwtClaims::decode_unverified(txt);
        let _ = conflux_bbb::url::BbbMeetingUrl::parse(txt);
        let _ = conflux_bbb::version::BbbServerVersion::parse_api_response(txt);
        let _ = conflux_livekit::url::LiveKitMeetingUrl::parse(txt);
        let _ = conflux_matrix::url::MatrixCallUrl::parse(txt);
    }
}
