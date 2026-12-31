use super::*;

#[tokio::test]
async fn parses_sfb_remote_sdp_candidates_into_libnice() {
    let mut session = NiceIceSession::gather_av(None, true).await.unwrap();
    let offer = session
        .build_av_sdp_offer(
            "0",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
            false,
        )
        .unwrap();
    assert!(offer.contains("o=- 0 0 IN IP4 ") || offer.contains("o=- 0 0 IN IP6 "));
    assert!(offer.contains("m=audio "));
    assert!(offer.contains("m=video "));
    assert!(
        !offer.contains("a=ice-ufrag:sfb4"),
        "must randomize audio ice-ufrag"
    );
    assert!(
        !offer.contains("a=ice-ufrag:sfbv"),
        "must randomize video ice-ufrag"
    );
    assert!(offer.contains("a=fmtp:101 0-16"));
    assert!(offer.contains("a=maxptime:200"));
    assert!(
        offer.contains("2130706431"),
        "must use RFC 5245 host priority type_pref=126"
    );
    let a_ssrc = session.audio_ssrc();
    assert!(
        a_ssrc >= 100_000_000,
        "audio SSRC must be random 32-bit, got {a_ssrc}"
    );
    assert!(offer.contains(&format!("a=x-ssrc-range:{a_ssrc}-{a_ssrc}")));
    assert!(offer.contains("a=rtpmap:96 H264/90000"));

    let remote_sdp = "v=0\r\n\
            o=- 1 0 IN IP4 10.0.0.5\r\n\
            s=session\r\n\
            c=IN IP4 10.0.0.5\r\n\
            t=0 0\r\n\
            m=audio 53062 RTP/SAVP 9 0 8 101\r\n\
            a=rtcp:53063\r\n\
            a=ice-ufrag:VNEq\r\n\
            a=ice-pwd:dBKUvPGugGJaYOiK+54PwQ0c\r\n\
            a=candidate:1 1 UDP 2130706431 10.0.0.5 53062 typ host\r\n\
            a=candidate:1 2 UDP 2130705918 10.0.0.5 53063 typ host\r\n\
            a=candidate:3 1 UDP 184548351 198.51.100.10 53309 typ relay raddr 10.0.0.5 rport 56586\r\n\
            a=candidate:3 2 UDP 184547838 198.51.100.10 53967 typ relay raddr 10.0.0.5 rport 56587\r\n\
            m=video 54062 RTP/SAVP 96 122\r\n\
            a=rtcp:54063\r\n\
            a=ice-ufrag:VIDu\r\n\
            a=ice-pwd:VideoIcePassword12345678\r\n\
            a=candidate:1 1 UDP 2130706431 10.0.0.5 54062 typ host\r\n\
            a=candidate:1 2 UDP 2130705918 10.0.0.5 54063 typ host\r\n\
            a=candidate:3 1 UDP 184548351 198.51.100.10 54309 typ relay raddr 10.0.0.5 rport 57586\r\n\
            a=candidate:3 2 UDP 184547838 198.51.100.10 54967 typ relay raddr 10.0.0.5 rport 57587\r\n";

    let audio_rx: SocketAddr = "127.0.0.1:54398".parse().unwrap();
    let video_rx: SocketAddr = "127.0.0.1:54399".parse().unwrap();
    let audio_tx = session
        .start_media_bridge(remote_sdp, audio_rx)
        .await
        .unwrap();
    let video_tx = session
        .start_video_bridge(remote_sdp, video_rx)
        .await
        .unwrap();
    assert_eq!(audio_tx.ip().to_string(), "127.0.0.1");
    assert_eq!(video_tx.ip().to_string(), "127.0.0.1");

    // Post-ICE renegotiation offer must include a=remote-candidates for nominated remote host
    let reneg = session
        .build_av_sdp_offer_versioned(
            "0",
            1,
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
            false,
            true,
        )
        .unwrap();
    assert!(reneg.contains("o=- 0 1 IN IP4 ") || reneg.contains("o=- 0 1 IN IP6 "));
    assert!(reneg.contains("a=remote-candidates:1 10.0.0.5 53062 2 10.0.0.5 53063"));
    assert!(reneg.contains("a=remote-candidates:1 10.0.0.5 54062 2 10.0.0.5 54063"));
}

#[tokio::test]
async fn sfb_sdp_offer_never_emits_link_local_or_mismatched_ip_family_candidates() {
    let session = NiceIceSession::gather_av(None, true).await.unwrap();
    let offer = session
        .build_av_sdp_offer(
            "0",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
            false,
        )
        .unwrap();
    let is_ipv4_offer = offer.contains("c=IN IP4 ");
    for line in offer.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("a=candidate:") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            let ip = parts.get(4).copied().unwrap_or("");
            assert!(
                !ip.to_ascii_lowercase().starts_with("fe80:"),
                "must never emit IPv6 link-local candidate in SfB SDP: {line}"
            );
            assert!(
                !ip.starts_with("169.254."),
                "must never emit IPv4 link-local candidate in SfB SDP: {line}"
            );
            if is_ipv4_offer {
                assert!(
                    !ip.contains(':'),
                    "must not mix IPv6 candidate into IN IP4 [MS-ICE2] SDP offer: {line}"
                );
            }
        }
    }
}

#[tokio::test]
async fn enforces_sfb_2019_multiplexed_gallery_sdp_and_recvonly_invariants() {
    let session = NiceIceSession::gather_av(None, true).await.unwrap();
    let offer = session
        .build_av_sdp_offer_versioned(
            "0",
            1,
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
            false,
            true, // camera off -> a=recvonly on primary video channel
        )
        .unwrap();

    assert!(offer.contains("o=- 0 1 IN IP4 ") || offer.contains("o=- 0 1 IN IP6 "));

    // Split into m= sections to verify [MS-SDPEXT] §3.1.5.34.1 invariants verbatim
    let video_blocks: Vec<&str> = offer
        .split("\r\nm=")
        .skip(1)
        .filter(|b| b.starts_with("video "))
        .collect();
    assert_eq!(
        video_blocks.len(),
        4,
        "expected 4 multiplexed m=video gallery channels"
    );

    let v_base = session.video_ssrc();
    assert!(
        v_base >= 100_000_000,
        "video SSRC must be random 32-bit, got {v_base}"
    );
    let expected_ranges = [
        format!("{}-{}", v_base, v_base + 99),
        format!("{}-{}", v_base + 100, v_base + 199),
        format!("{}-{}", v_base + 200, v_base + 299),
        format!("{}-{}", v_base + 300, v_base + 399),
    ];
    let primary_ufrag = video_blocks[0]
        .lines()
        .find(|l| l.starts_with("a=ice-ufrag:"))
        .expect("primary m=video missing a=ice-ufrag");
    assert_ne!(primary_ufrag, "a=ice-ufrag:sfbv");
    for (idx, block) in video_blocks.iter().enumerate() {
        assert!(
            block.contains("a=label:main-video"),
            "channel {idx} missing a=label:main-video"
        );
        assert!(
            block.contains(&format!("a=x-ssrc-range:{}", expected_ranges[idx])),
            "channel {idx} missing expected ssrc range {}",
            expected_ranges[idx]
        );
        assert!(
            block.contains(primary_ufrag),
            "channel {idx} must share matching a=ice-ufrag"
        );
        assert!(
            block.contains("a=ice-pwd:"),
            "channel {idx} must share matching a=ice-pwd"
        );
        if idx == 0 {
            assert!(
                block.contains("a=candidate:"),
                "primary m=video channel must carry a=candidate lines"
            );
            assert!(
                block.contains("a=recvonly"),
                "video_recvonly=true must emit a=recvonly on primary channel"
            );
        } else {
            assert!(
                !block.contains("a=candidate:"),
                "multiplexed m=video channel {idx} MUST omit a=candidate lines (SfB 2019 rejects duplicates)"
            );
            assert!(
                block.contains("a=recvonly"),
                "multiplexed m=video channel {idx} must be a=recvonly"
            );
        }
    }

    // Camera back on -> version incremented and primary channel returns to a=sendrecv
    let offer_on = session
        .build_av_sdp_offer_versioned(
            "1001",
            3,
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
            false,
            false,
        )
        .unwrap();
    let primary_on = offer_on
        .split("\r\nm=")
        .skip(1)
        .find(|b| b.starts_with("video "))
        .unwrap();
    assert!(primary_on.contains("a=sendrecv"));
    assert!(!primary_on.contains("a=recvonly"));
}

#[tokio::test]
async fn vbss_sdp_offer_uses_unidirectional_direction_and_applicationsharing_video_label() {
    let session = NiceIceSession::gather_vbss(None).await.unwrap();
    let sharer = session
        .build_vbss_sdp_offer(
            "0",
            "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
            crate::media_negotiation::AppSharingRole::Sharer,
        )
        .unwrap();
    let viewer = session
        .build_vbss_sdp_offer(
            "0",
            "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC",
            crate::media_negotiation::AppSharingRole::Viewer,
        )
        .unwrap();

    for (label, sdp, expected_dir) in [
        ("sharer", &sharer, "a=sendonly"),
        ("viewer", &viewer, "a=recvonly"),
    ] {
        assert!(
            !sdp.contains("m=audio "),
            "{label} VbSS must not include m=audio"
        );
        assert!(sdp.contains("m=video "), "{label} VbSS missing m=video");
        assert!(
            sdp.contains("a=x-mediabw:applicationsharing-video send=4000;recv=8100"),
            "{label} VbSS missing x-mediabw"
        );
        assert!(
            sdp.contains("a=label:applicationsharing-video")
                && sdp.contains("a=x-source:applicationsharing-video")
                && sdp.contains("a=content:applicationsharing-video"),
            "{label} VbSS missing applicationsharing-video labels"
        );
        assert!(sdp.contains("a=rtpmap:122 X-H264UC/90000"));
        assert!(
            sdp.contains(expected_dir),
            "{label} VbSS missing {expected_dir}"
        );
        assert!(
            !sdp.contains("a=sendrecv"),
            "{label} VbSS must NOT use sendrecv"
        );
        assert!(
            sdp.contains(&format!(
                "a=x-ssrc-range:{}-{}",
                session.video_ssrc(),
                session.video_ssrc() + 99
            )),
            "{label} VbSS missing matching x-ssrc-range"
        );
    }
}
