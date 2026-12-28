use super::*;

#[test]
fn roundtrips_vp8_h264_vp9_av1_and_opus_frames_with_sframe_headers() {
    let alice = FrameCryptor::from_passphrase("super-secret-room-key", LIVEKIT_E2EE_SALT);
    let bob = FrameCryptor::from_passphrase("super-secret-room-key", LIVEKIT_E2EE_SALT);
    let eve = FrameCryptor::from_passphrase("wrong-passphrase", LIVEKIT_E2EE_SALT);

    // 1. VP8 keyframe (P=0) preserves 10-byte cleartext header for SFU keyframe detection
    let mut vp8_kf = vec![0x10u8; 256];
    vp8_kf[0] = 0x30; // keyframe
    vp8_kf[3..6].copy_from_slice(&[0x9D, 0x01, 0x2A]); // VP8 sync code
    let enc_kf = alice
        .encrypt_frame(E2eeMediaCodec::Vp8, 9000, &vp8_kf)
        .unwrap();
    assert_eq!(
        &enc_kf[..10],
        &vp8_kf[..10],
        "VP8 10B keyframe header must stay clear"
    );
    assert_ne!(
        &enc_kf[10..40],
        &vp8_kf[10..40],
        "VP8 payload must be encrypted"
    );
    assert_eq!(
        bob.decrypt_frame(E2eeMediaCodec::Vp8, &enc_kf).unwrap(),
        vp8_kf
    );
    assert!(eve.decrypt_frame(E2eeMediaCodec::Vp8, &enc_kf).is_none());

    // Tampering with the cleartext VP8 header must fail AAD authentication!
    let mut tampered = enc_kf.clone();
    tampered[2] ^= 0xFF;
    assert!(bob.decrypt_frame(E2eeMediaCodec::Vp8, &tampered).is_none());

    // 2. H.264 Annex-B with SPS + PPS + IDR slice keeps SPS/PPS/IDR header intact and escapes start codes
    let mut h264 = Vec::new();
    h264.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x1F]); // SPS
    h264.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]); // PPS
    h264.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x00, 0x00, 0x01, 0xAA, 0xBB, 0xCC]); // IDR
    let enc_h264 = alice
        .encrypt_frame(E2eeMediaCodec::H264, 18000, &h264)
        .unwrap();
    assert!(enc_h264.starts_with(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x1F]));
    // Ensure encrypted tail contains zero accidental 00 00 01 start codes!
    let enc_tail = &enc_h264[22..];
    assert!(
        !enc_tail
            .windows(3)
            .any(|w| w == [0, 0, 1] || w == [0, 0, 0]),
        "H.264 E2EE body must not contain raw Annex-B start codes"
    );
    assert_eq!(
        bob.decrypt_frame(E2eeMediaCodec::H264, &enc_h264).unwrap(),
        h264
    );

    // 3. Opus, VP9 & AV1 roundtrips
    let opus = vec![0xFC, 0xFF, 0xFE, 0x11, 0x22, 0x33, 0x44];
    let enc_opus = alice
        .encrypt_frame(E2eeMediaCodec::Opus, 480, &opus)
        .unwrap();
    assert_eq!(
        bob.decrypt_frame(E2eeMediaCodec::Opus, &enc_opus).unwrap(),
        opus
    );

    let vp9 = vec![0x82, 0x49, 0x83, 0x42, 0x55, 0x66, 0x77];
    let enc_vp9 = alice
        .encrypt_frame(E2eeMediaCodec::Vp9, 27000, &vp9)
        .unwrap();
    assert_eq!(enc_vp9[0], vp9[0]);
    assert_eq!(
        bob.decrypt_frame(E2eeMediaCodec::Vp9, &enc_vp9).unwrap(),
        vp9
    );

    let av1 = vec![0x12, 0x00, 0x0A, 0x0B, 0x0C, 0x0D];
    let enc_av1 = alice
        .encrypt_frame(E2eeMediaCodec::Av1, 36000, &av1)
        .unwrap();
    assert_eq!(
        bob.decrypt_frame(E2eeMediaCodec::Av1, &enc_av1).unwrap(),
        av1
    );
}

#[test]
fn h264_e2ee_survives_aud_stripping_3byte_start_codes_and_rfc6184_repacketization() {
    let alice = FrameCryptor::from_passphrase("vaapi-h264-e2ee-key", JITSI_E2EE_SALT);
    let bob = FrameCryptor::from_passphrase("vaapi-h264-e2ee-key", JITSI_E2EE_SALT);

    // Simulate VA-API `vah264enc` IDR keyframe with leading AUD (type 9) + 3-byte start codes
    let mut idr = Vec::new();
    idr.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x10]); // AUD
    idr.extend_from_slice(&[0, 0, 1, 0x67, 0x42, 0xE0, 0x1F]); // 3-byte start code SPS
    idr.extend_from_slice(&[0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]); // 3-byte start code PPS
    idr.extend_from_slice(&[0, 0, 1, 0x65, 0x00]); // 3-byte start code IDR + trailing 0x00 header byte
    idr.extend_from_slice(&[0x00, 0x01, 0xAA, 0xBB, 0xCC, 0xDD]); // body

    let mut pframe = Vec::new();
    pframe.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x30]); // AUD
    pframe.extend_from_slice(&[0, 0, 1, 0x41, 0x9A]); // 3-byte start code P-frame
    pframe.extend_from_slice(&[0x11; 2400]);

    // Emulates RFC 6184 H264Packetizer -> H264Depacketizer: split on any >=2-zero + 0x01 start
    // code, drop AUD (type 9), and re-emit every remaining NALU with 4-byte `00 00 00 01`.
    let simulate_rtp_roundtrip = |annex_b: &[u8]| -> Vec<u8> {
        let mut nalus: Vec<&[u8]> = Vec::new();
        let mut zeros = 0usize;
        let mut cur_start: Option<usize> = None;
        for (i, &b) in annex_b.iter().enumerate() {
            if b == 0 {
                zeros += 1;
            } else if b == 1 && zeros >= 2 {
                if let Some(s) = cur_start {
                    nalus.push(&annex_b[s..i - zeros]);
                }
                cur_start = Some(i + 1);
                zeros = 0;
            } else {
                zeros = 0;
            }
        }
        if let Some(s) = cur_start {
            nalus.push(&annex_b[s..]);
        }
        let mut out = Vec::with_capacity(annex_b.len());
        for n in nalus {
            if n.is_empty() || (n[0] & 0x1F) == 9 {
                continue;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(n);
        }
        out
    };

    for (ts, raw_frame, expected_nalus) in [(9000u32, idr, 3usize), (12000u32, pframe, 1usize)] {
        let encrypted = alice
            .encrypt_frame(E2eeMediaCodec::H264, ts, &raw_frame)
            .expect("encrypt VA-API H.264 frame");
        let after_rtp = simulate_rtp_roundtrip(&encrypted);
        assert_eq!(
            after_rtp, encrypted,
            "encrypted H.264 frame must be byte-for-byte invariant across RFC 6184 RTP roundtrip"
        );
        let nalu_count = after_rtp.windows(4).filter(|w| *w == [0, 0, 0, 1]).count();
        assert_eq!(
            nalu_count, expected_nalus,
            "escaped ciphertext must never introduce spurious start codes (including at header boundary)"
        );

        let decrypted = bob
            .decrypt_frame(E2eeMediaCodec::H264, &after_rtp)
            .expect("Bob must decrypt H.264 E2EE frame after RFC 6184 RTP roundtrip");
        assert!(
            decrypted.ends_with(&raw_frame[raw_frame.len() - 6..]),
            "decrypted H.264 slice body must match original encoder payload"
        );
    }
    assert_eq!(bob.stats().decrypted_frames, 2);
    assert_eq!(bob.stats().decrypt_failures, 0);
}

#[test]
fn key_ratchet_forward_secrecy_syncs_automatically_on_receiver() {
    let alice = FrameCryptor::from_passphrase("ratchet-pass", JITSI_E2EE_SALT);
    let bob = FrameCryptor::from_passphrase("ratchet-pass", JITSI_E2EE_SALT);

    let new_idx = alice.ratchet_active_key();
    assert_eq!(new_idx, 1);
    let new_idx2 = alice.ratchet_active_key();
    assert_eq!(new_idx2, 2);

    let frame = vec![0x11u8; 64];
    let encrypted = alice
        .encrypt_frame(E2eeMediaCodec::Vp8, 9999, &frame)
        .unwrap();
    // Bob is still at key_index=0 -> receiver automatically ratchets forward 2 steps and decrypts!
    let decrypted = bob
        .decrypt_frame(E2eeMediaCodec::Vp8, &encrypted)
        .expect("receiver ratchet lookahead must decrypt rotated key");
    assert_eq!(decrypted, frame);

    let st = bob.stats();
    assert!(st.enabled);
    assert_eq!(st.cipher, "AES-128-GCM");
    assert_eq!(st.decrypted_frames, 1);
    assert_eq!(st.decrypt_failures, 0);
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn livekit_and_jitsi_webcrypto_sframe_golden_vector_interop() {
    // Golden vectors generated directly by V8 WebCrypto (`crypto.subtle`) implementing
    // official `livekit-client` (`PBKDF2-HMAC-SHA256` 100k iterations, salt="LKFrameEncryptionKey",
    // 128-bit AES-GCM, 1B unencrypted Opus TOC + 10B unencrypted VP8 keyframe header).
    let cryptor = FrameCryptor::from_passphrase("conflux-interop-secret", LIVEKIT_E2EE_SALT);

    let opus_wire =
        hex_to_bytes("f8ade997a8870182cfd34d76a0c99584be80ae8831010102030405060708090a0b0c0c00");
    let opus_plain = cryptor
        .decrypt_frame(E2eeMediaCodec::Opus, &opus_wire)
        .expect("must decrypt official livekit-client/Jitsi WebCrypto Opus E2EE frame");
    assert_eq!(opus_plain, hex_to_bytes("f81122334455"));

    // Outbound Conflux Opus frame must preserve the 1-byte Opus TOC header in cleartext
    let enc_opus = cryptor
        .encrypt_frame(E2eeMediaCodec::Opus, 480, &opus_plain)
        .unwrap();
    assert_eq!(enc_opus[0], 0xf8, "Opus TOC byte must remain unencrypted");

    let vp8_wire = hex_to_bytes(
        "1000009d012a8002e001167068313ce56fee3e9741de09979facd7d9e20ec4d80102030405060708090a0b0c0c00",
    );
    let vp8_plain = cryptor
        .decrypt_frame(E2eeMediaCodec::Vp8, &vp8_wire)
        .expect("must decrypt official livekit-client WebCrypto VP8 keyframe E2EE frame");
    assert_eq!(vp8_plain, hex_to_bytes("1000009d012a8002e001aabbccddeeff"));
}

#[test]
fn ratchet_active_key_bounds_keyring_and_survives_256_wraparound() {
    let alice = FrameCryptor::from_passphrase("wrap-secret", LIVEKIT_E2EE_SALT);
    for step in 1..=260 {
        let idx = alice.ratchet_active_key();
        assert_eq!(idx, (step % 256) as u8);
        assert!(
            alice.keys.read().unwrap().len() <= 8,
            "key ring exceeded 8 keys at ratchet step {step}"
        );
        let enc = alice.encrypt_frame(E2eeMediaCodec::Opus, step as u32, &[0xF8, 1, 2, 3]);
        assert!(
            enc.is_some(),
            "encrypt_frame failed after ratchet step {step} (idx={idx})"
        );
    }
}

#[test]
fn receiver_ratchet_lookahead_continues_past_10_rotations_and_stays_bounded() {
    let alice = FrameCryptor::from_passphrase("long-call-secret", LIVEKIT_E2EE_SALT);
    let bob = FrameCryptor::from_passphrase("long-call-secret", LIVEKIT_E2EE_SALT);
    let payload = vec![0xF8, 0x11, 0x22, 0x33, 0x44];
    for step in 1..=15u32 {
        alice.ratchet_active_key();
        let enc = alice
            .encrypt_frame(E2eeMediaCodec::Opus, step * 960, &payload)
            .unwrap();
        let dec = bob.decrypt_frame(E2eeMediaCodec::Opus, &enc);
        assert_eq!(
            dec.as_deref(),
            Some(payload.as_slice()),
            "failed to decrypt at ratchet step {step}"
        );
        assert!(
            bob.keys.read().unwrap().len() <= 8,
            "receiver key ring exceeded 8 keys at ratchet step {step}"
        );
    }
}

#[test]
fn disabled_then_set_key_uses_random_stream_salt_to_prevent_nonce_reuse() {
    let key = E2eeKeyMaterial::from_passphrase("shared-room", LIVEKIT_E2EE_SALT);
    let a = FrameCryptor::disabled();
    let b = FrameCryptor::disabled();
    a.set_key(0, key.clone());
    b.set_key(0, key);
    let plain = [0xF8, 1, 2, 3, 4, 5];
    let enc_a = a.encrypt_frame(E2eeMediaCodec::Opus, 960, &plain).unwrap();
    let enc_b = b.encrypt_frame(E2eeMediaCodec::Opus, 960, &plain).unwrap();
    let iv_a = &enc_a[enc_a.len() - 14..enc_a.len() - 2];
    let iv_b = &enc_b[enc_b.len() - 14..enc_b.len() - 2];
    assert_ne!(
        iv_a, iv_b,
        "two peers activated via disabled()+set_key() must not reuse AES-GCM IV"
    );
}

#[test]
fn forged_key_index_trailer_cannot_evict_sender_tx_key_and_replays_are_rejected() {
    let alice = FrameCryptor::from_passphrase("sec-02-pass", LIVEKIT_E2EE_SALT);
    let bob = FrameCryptor::from_passphrase("sec-02-pass", LIVEKIT_E2EE_SALT);
    alice.ratchet_active_key();
    let valid = alice
        .encrypt_frame(E2eeMediaCodec::Opus, 960, &[0xF8, 1, 2, 3, 4])
        .unwrap();

    // Tamper unauthenticated key_index trailer from 1 -> 200: must be rejected and NEVER evict bob's TX key
    let mut forged = valid.clone();
    *forged.last_mut().unwrap() = 200;
    assert!(bob.decrypt_frame(E2eeMediaCodec::Opus, &forged).is_none());
    assert!(
        bob.encrypt_frame(E2eeMediaCodec::Opus, 960, &[0xF8, 9, 8, 7])
            .is_some(),
        "inbound forged key_index must never evict local sender TX key"
    );

    // Even if Alice ratchets 10 times (evicting idx 0 from bob's RX ring), Bob's TX key still works
    for step in 2..=12u32 {
        alice.ratchet_active_key();
        let enc = alice
            .encrypt_frame(E2eeMediaCodec::Opus, step * 960, &[0xF8, 1, 2, 3])
            .unwrap();
        assert!(bob.decrypt_frame(E2eeMediaCodec::Opus, &enc).is_some());
        // Replaying the exact same frame must be rejected (SFrame replay protection)
        assert!(bob.decrypt_frame(E2eeMediaCodec::Opus, &enc).is_none());
    }
    assert!(
        bob.encrypt_frame(E2eeMediaCodec::Opus, 1234, &[0xF8, 5, 6, 7])
            .is_some(),
        "remote key rotations must never evict local sender TX key"
    );

    // Counter exhaustion auto-ratchets instead of wrapping nonce under the same key
    let prev_idx = bob.stats().key_index;
    bob.tx_counter.store(u32::MAX - 1, Ordering::Relaxed);
    assert!(
        bob.encrypt_frame(E2eeMediaCodec::Opus, 2000, &[0xF8, 7, 8, 9])
            .is_some()
    );
    assert_eq!(bob.stats().key_index, prev_idx.wrapping_add(1));
}
