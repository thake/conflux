//! Pure-core WebRTC video codec selection planner shared across offerers, answering peers
//! (e.g. Jitsi Meet), and LiveKit / BBB 4.0 / MatrixRTC simulcast publishers.

use crate::codec::VideoCodec;
use crate::webrtc::WebRtcVideoCodecPolicy;
use str0m::RtcConfig;

/// Resolves the effective SDP offer codec policy for an offering WebRTC peer.
///
/// Precedence:
/// 1. Explicit non-`Auto` policy requested by the caller.
/// 2. Legacy `opus_vp8_only` compatibility flag (`Vp8Only`).
/// 3. `CONFLUX_VIDEO_CODEC` environment override (when set).
/// 4. Verified hardware-encodable codec (`H264` > `Vp9` > `Vp8` > `Av1`), or `Vp8` on CPU /
///    `--no-hw-accel`.
pub fn resolve_offer_codec_policy(
    requested: WebRtcVideoCodecPolicy,
    opus_vp8_only: bool,
    env_override: Option<WebRtcVideoCodecPolicy>,
    hw_auto_codec: VideoCodec,
) -> WebRtcVideoCodecPolicy {
    if requested != WebRtcVideoCodecPolicy::Auto {
        requested
    } else if opus_vp8_only {
        WebRtcVideoCodecPolicy::Vp8Only
    } else if let Some(override_policy) = env_override {
        override_policy
    } else {
        WebRtcVideoCodecPolicy::from_preferred_codec(hw_auto_codec)
    }
}

/// Returns `true` when the remote SDP offer contains at least one active `m=video` section where
/// the **local answering peer** will transmit video (`sendrecv`, `recvonly`, or RFC 3264 implicit
/// `sendrecv`).
///
/// Receive-only offers from an SFU/sender (`a=sendonly` or `a=inactive` in the remote offer)
/// return `false` so answering subscribers never override the remote sender's codec preference.
pub fn offer_requests_local_video_send(offer_sdp: &str) -> bool {
    let mut in_active_video = false;
    let mut section_dir: Option<&str> = None;

    let finalize_section = |active: bool, dir: Option<&str>| -> bool {
        if !active {
            return false;
        }
        // RFC 3264: remote `sendrecv`, remote `recvonly` (meaning local answers `sendonly`),
        // or omitted direction attribute (defaults to `sendrecv`) all authorize local send.
        matches!(dir, None | Some("sendrecv") | Some("recvonly"))
    };

    for raw in offer_sdp.lines() {
        let line = raw.trim();
        if let Some(m_rest) = line.strip_prefix("m=") {
            if finalize_section(in_active_video, section_dir) {
                return true;
            }
            let mut parts = m_rest.split_whitespace();
            let kind = parts.next().unwrap_or("");
            let port = parts.next().unwrap_or("0");
            in_active_video = kind.eq_ignore_ascii_case("video") && port != "0";
            section_dir = None;
            continue;
        }
        if !in_active_video {
            continue;
        }
        match line {
            "a=sendrecv" => section_dir = Some("sendrecv"),
            "a=sendonly" => section_dir = Some("sendonly"),
            "a=recvonly" => section_dir = Some("recvonly"),
            "a=inactive" => section_dir = Some("inactive"),
            _ => {}
        }
    }

    finalize_section(in_active_video, section_dir)
}

/// Resolves the optional codec priority policy for an answering WebRTC peer (e.g. Jitsi Meet).
///
/// Returns `None` when the remote offer does not request local video transmission (e.g. LiveKit
/// subscriber or BBB 3.0 viewer `a=sendonly` offers) so the remote sender's codec order is
/// preserved untouched.
pub fn resolve_answer_codec_policy(
    offer_sdp: &str,
    env_override: Option<WebRtcVideoCodecPolicy>,
    hw_auto_codec: VideoCodec,
) -> Option<WebRtcVideoCodecPolicy> {
    if !offer_requests_local_video_send(offer_sdp) {
        return None;
    }
    Some(
        env_override.unwrap_or_else(|| WebRtcVideoCodecPolicy::from_preferred_codec(hw_auto_codec)),
    )
}

/// Resolves the aligned `(WebRtcVideoCodecPolicy, simulcast_codec_name)` pair for LiveKit /
/// BBB 4.0 / MatrixRTC `AddTrackRequest` + SDP offer so signaling and SDP always agree on the
/// preferred hardware-encodable simulcast codec while keeping VP8/VP9 fallbacks in the SDP.
pub fn livekit_simulcast_codec_plan(
    env_override: Option<WebRtcVideoCodecPolicy>,
    hw_auto_codec: VideoCodec,
    av1_ok: bool,
    h264_ok: bool,
) -> (WebRtcVideoCodecPolicy, &'static str) {
    let raw_policy =
        env_override.unwrap_or_else(|| WebRtcVideoCodecPolicy::from_preferred_codec(hw_auto_codec));
    match raw_policy {
        WebRtcVideoCodecPolicy::PreferH264 if h264_ok => {
            (WebRtcVideoCodecPolicy::PreferH264, "h264")
        }
        WebRtcVideoCodecPolicy::PreferH264 => (WebRtcVideoCodecPolicy::PreferVp8, "vp8"),
        WebRtcVideoCodecPolicy::PreferVp9 => (WebRtcVideoCodecPolicy::PreferVp9, "vp9"),
        WebRtcVideoCodecPolicy::PreferAv1 if av1_ok => (WebRtcVideoCodecPolicy::PreferAv1, "av1"),
        WebRtcVideoCodecPolicy::PreferAv1 => (WebRtcVideoCodecPolicy::PreferVp9, "vp9"),
        WebRtcVideoCodecPolicy::Vp8Only => (WebRtcVideoCodecPolicy::Vp8Only, "vp8"),
        WebRtcVideoCodecPolicy::PreferVp8 | WebRtcVideoCodecPolicy::Auto => {
            (WebRtcVideoCodecPolicy::PreferVp8, "vp8")
        }
    }
}

/// Maps an effective [`WebRtcVideoCodecPolicy`] and `av1_ok`/`h264_ok` flags to its initial
/// expected [`VideoCodec`] before the remote SDP answer arrives.
pub(crate) fn initial_codec_for_policy(
    policy: WebRtcVideoCodecPolicy,
    av1_ok: bool,
    h264_ok: bool,
) -> VideoCodec {
    match policy {
        WebRtcVideoCodecPolicy::PreferH264 if h264_ok => VideoCodec::H264,
        WebRtcVideoCodecPolicy::PreferH264 => VideoCodec::Vp8,
        WebRtcVideoCodecPolicy::PreferVp9 => VideoCodec::Vp9,
        WebRtcVideoCodecPolicy::PreferAv1 if av1_ok => VideoCodec::Av1,
        WebRtcVideoCodecPolicy::PreferAv1 => VideoCodec::Vp9,
        WebRtcVideoCodecPolicy::PreferVp8
        | WebRtcVideoCodecPolicy::Vp8Only
        | WebRtcVideoCodecPolicy::Auto => VideoCodec::Vp8,
    }
}

fn register_h264_profiles(builder: &mut RtcConfig, include_extended_profiles: bool) {
    // Constrained Baseline H.264 (packetization-mode=1) first for GPU encode + CMS/LiveKit/JVB interop.
    builder
        .codec_config()
        .add_h264(108.into(), Some(109.into()), true, 0x42e01f);
    builder
        .codec_config()
        .add_h264(127.into(), Some(121.into()), true, 0x42001f);
    if include_extended_profiles {
        // Additional standard Chrome/Jicofo H.264 profiles so answering peers match any remote
        // offer profile (Main / High / packetization-mode=0) while keeping 42e01f highest priority.
        builder
            .codec_config()
            .add_h264(125.into(), Some(107.into()), false, 0x42001f);
        builder
            .codec_config()
            .add_h264(124.into(), Some(120.into()), false, 0x42e01f);
        builder
            .codec_config()
            .add_h264(123.into(), Some(119.into()), true, 0x4d001f);
        builder
            .codec_config()
            .add_h264(35.into(), Some(36.into()), false, 0x4d001f);
        builder
            .codec_config()
            .add_h264(114.into(), Some(115.into()), true, 0x64001f);
    }
}

fn apply_audio_codecs(mut builder: RtcConfig, legacy_audio_codecs: bool) -> RtcConfig {
    builder = builder.clear_codecs().enable_opus(true, false);
    if legacy_audio_codecs {
        builder = builder
            .enable_g722(true, false)
            .enable_pcmu(true, false)
            .enable_pcma(true, false)
            .enable_comfort_noise(true);
    }
    builder
}

/// Applies a resolved [`WebRtcVideoCodecPolicy`] onto a `str0m` [`RtcConfig`] builder.
///
/// Because `str0m` orders both generated SDP answers and `Writer::payload_params()` strictly by
/// `CodecConfig` insertion order, registering the preferred codec first ensures both offering
/// and answering peers negotiate the hardware-accelerated codec first while preserving all
/// software/hardware fallback codecs.
pub(crate) fn configure_rtc_codecs(
    mut builder: RtcConfig,
    policy: WebRtcVideoCodecPolicy,
    av1_ok: bool,
    h264_ok: bool,
    include_extended_h264_profiles: bool,
    legacy_audio_codecs: bool,
) -> RtcConfig {
    builder = apply_audio_codecs(builder, legacy_audio_codecs);
    match policy {
        WebRtcVideoCodecPolicy::Vp8Only => {
            builder = builder.enable_vp8(true);
        }
        WebRtcVideoCodecPolicy::PreferH264 => {
            if h264_ok {
                register_h264_profiles(&mut builder, include_extended_h264_profiles);
            }
            builder = builder.enable_vp8(true).enable_vp9(true);
            if av1_ok {
                builder = builder.enable_av1(true);
            }
        }
        WebRtcVideoCodecPolicy::PreferVp9 => {
            builder = builder.enable_vp9(true);
            if h264_ok {
                register_h264_profiles(&mut builder, include_extended_h264_profiles);
            }
            builder = builder.enable_vp8(true);
            if av1_ok {
                builder = builder.enable_av1(true);
            }
        }
        WebRtcVideoCodecPolicy::PreferAv1 => {
            if av1_ok {
                builder = builder.enable_av1(true);
            }
            builder = builder.enable_vp9(true);
            if h264_ok {
                register_h264_profiles(&mut builder, include_extended_h264_profiles);
            }
            builder = builder.enable_vp8(true);
        }
        WebRtcVideoCodecPolicy::PreferVp8 | WebRtcVideoCodecPolicy::Auto => {
            builder = builder.enable_vp8(true);
            if h264_ok {
                register_h264_profiles(&mut builder, include_extended_h264_profiles);
            }
            builder = builder.enable_vp9(true);
            if av1_ok {
                builder = builder.enable_av1(true);
            }
        }
    }
    builder
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{HwAccelCapabilities, preferred_hw_encode_codec};

    #[test]
    fn preferred_hw_encode_codec_covers_all_gpu_combinations_and_no_hw_accel() {
        let none = HwAccelCapabilities::default();
        assert_eq!(preferred_hw_encode_codec(&none, true), VideoCodec::Vp8);

        let h264_and_vp9 = HwAccelCapabilities {
            h264_enc: Some("vah264enc".into()),
            vp9_enc: Some("vavp9enc".into()),
            av1_enc: Some("vaav1enc".into()),
            ..Default::default()
        };
        assert_eq!(
            preferred_hw_encode_codec(&h264_and_vp9, true),
            VideoCodec::H264
        );
        // `--no-hw-accel` / Settings toggle MUST force software VP8 even on capable GPUs.
        assert_eq!(
            preferred_hw_encode_codec(&h264_and_vp9, false),
            VideoCodec::Vp8
        );

        let vp9_only = HwAccelCapabilities {
            vp9_enc: Some("vavp9enc".into()),
            vp8_enc: Some("vavp8enc".into()),
            ..Default::default()
        };
        assert_eq!(preferred_hw_encode_codec(&vp9_only, true), VideoCodec::Vp9);

        let vp8_only = HwAccelCapabilities {
            vp8_enc: Some("vavp8enc".into()),
            av1_enc: Some("vaav1enc".into()),
            ..Default::default()
        };
        assert_eq!(preferred_hw_encode_codec(&vp8_only, true), VideoCodec::Vp8);

        let av1_only = HwAccelCapabilities {
            av1_enc: Some("vaav1enc".into()),
            ..Default::default()
        };
        assert_eq!(preferred_hw_encode_codec(&av1_only, true), VideoCodec::Av1);

        // Decode-only GPU (e.g. vavp9dec without any HW encoder) falls back to CPU VP8.
        let decode_only = HwAccelCapabilities {
            h264_dec: Some("vah264dec".into()),
            vp9_dec: Some("vavp9dec".into()),
            ..Default::default()
        };
        assert_eq!(
            preferred_hw_encode_codec(&decode_only, true),
            VideoCodec::Vp8
        );
    }

    #[test]
    fn offer_codec_policy_precedence_respects_explicit_env_and_hw_auto() {
        assert_eq!(
            resolve_offer_codec_policy(
                WebRtcVideoCodecPolicy::PreferVp9,
                true,
                Some(WebRtcVideoCodecPolicy::PreferH264),
                VideoCodec::Vp8,
            ),
            WebRtcVideoCodecPolicy::PreferVp9
        );
        assert_eq!(
            resolve_offer_codec_policy(
                WebRtcVideoCodecPolicy::Auto,
                true,
                Some(WebRtcVideoCodecPolicy::PreferH264),
                VideoCodec::H264,
            ),
            WebRtcVideoCodecPolicy::Vp8Only
        );
        assert_eq!(
            resolve_offer_codec_policy(
                WebRtcVideoCodecPolicy::Auto,
                false,
                Some(WebRtcVideoCodecPolicy::PreferAv1),
                VideoCodec::H264,
            ),
            WebRtcVideoCodecPolicy::PreferAv1
        );
        assert_eq!(
            resolve_offer_codec_policy(WebRtcVideoCodecPolicy::Auto, false, None, VideoCodec::Vp9,),
            WebRtcVideoCodecPolicy::PreferVp9
        );
        assert_eq!(
            resolve_offer_codec_policy(WebRtcVideoCodecPolicy::Auto, false, None, VideoCodec::Av1,),
            WebRtcVideoCodecPolicy::PreferAv1
        );
    }

    #[test]
    fn answer_codec_policy_applies_only_when_offer_allows_local_video_send() {
        let jitsi_sendrecv = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=sendrecv\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 108\r\na=sendrecv\r\n";
        assert!(offer_requests_local_video_send(jitsi_sendrecv));
        assert_eq!(
            resolve_answer_codec_policy(jitsi_sendrecv, None, VideoCodec::H264),
            Some(WebRtcVideoCodecPolicy::PreferH264)
        );
        assert_eq!(
            resolve_answer_codec_policy(
                jitsi_sendrecv,
                Some(WebRtcVideoCodecPolicy::PreferVp9),
                VideoCodec::H264
            ),
            Some(WebRtcVideoCodecPolicy::PreferVp9)
        );

        let remote_recvonly = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 108\r\na=recvonly\r\n";
        assert!(offer_requests_local_video_send(remote_recvonly));

        let implicit_sendrecv = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 108\r\n";
        assert!(offer_requests_local_video_send(implicit_sendrecv));

        // LiveKit subscriber / BBB 3.0 viewer / SendOnly offerer: local peer is recvonly!
        let remote_sendonly = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 98 96\r\na=sendonly\r\n";
        assert!(!offer_requests_local_video_send(remote_sendonly));
        assert_eq!(
            resolve_answer_codec_policy(remote_sendonly, None, VideoCodec::H264),
            None
        );

        let inactive_and_audio_only = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=sendrecv\r\nm=video 0 UDP/TLS/RTP/SAVPF 96\r\na=inactive\r\n";
        assert!(!offer_requests_local_video_send(inactive_and_audio_only));
    }

    #[test]
    fn livekit_simulcast_plan_aligns_policy_and_codec_name_with_hw_and_env() {
        assert_eq!(
            livekit_simulcast_codec_plan(None, VideoCodec::H264, false, true),
            (WebRtcVideoCodecPolicy::PreferH264, "h264")
        );
        assert_eq!(
            livekit_simulcast_codec_plan(None, VideoCodec::H264, false, false),
            (WebRtcVideoCodecPolicy::PreferVp8, "vp8")
        );
        assert_eq!(
            livekit_simulcast_codec_plan(None, VideoCodec::Vp9, false, true),
            (WebRtcVideoCodecPolicy::PreferVp9, "vp9")
        );
        assert_eq!(
            livekit_simulcast_codec_plan(None, VideoCodec::Vp8, false, true),
            (WebRtcVideoCodecPolicy::PreferVp8, "vp8")
        );
        assert_eq!(
            livekit_simulcast_codec_plan(None, VideoCodec::Av1, true, true),
            (WebRtcVideoCodecPolicy::PreferAv1, "av1")
        );
        assert_eq!(
            livekit_simulcast_codec_plan(None, VideoCodec::Av1, false, true),
            (WebRtcVideoCodecPolicy::PreferVp9, "vp9")
        );
        assert_eq!(
            livekit_simulcast_codec_plan(
                Some(WebRtcVideoCodecPolicy::PreferVp8),
                VideoCodec::H264,
                true,
                true,
            ),
            (WebRtcVideoCodecPolicy::PreferVp8, "vp8")
        );
    }

    #[test]
    fn configure_rtc_codecs_omits_h264_when_unavailable_and_falls_back_to_vp8() {
        assert_eq!(
            initial_codec_for_policy(WebRtcVideoCodecPolicy::PreferH264, false, false),
            VideoCodec::Vp8
        );
        assert_eq!(
            initial_codec_for_policy(WebRtcVideoCodecPolicy::PreferH264, false, true),
            VideoCodec::H264
        );
        let mut cfg = configure_rtc_codecs(
            RtcConfig::new(),
            WebRtcVideoCodecPolicy::PreferH264,
            false,
            false,
            true,
            false,
        );
        let codecs: Vec<str0m::format::Codec> = cfg
            .codec_config()
            .params()
            .iter()
            .map(|p| p.spec().codec)
            .collect();
        assert!(!codecs.contains(&str0m::format::Codec::H264));
        assert!(!codecs.contains(&str0m::format::Codec::H265));
        assert!(!codecs.contains(&str0m::format::Codec::H266));
        assert!(codecs.contains(&str0m::format::Codec::Vp8));
    }

    #[test]
    fn configure_rtc_codecs_omits_av1_when_unavailable_and_falls_back_to_vp9() {
        assert_eq!(
            initial_codec_for_policy(WebRtcVideoCodecPolicy::PreferAv1, false, true),
            VideoCodec::Vp9
        );
        assert_eq!(
            initial_codec_for_policy(WebRtcVideoCodecPolicy::PreferAv1, true, true),
            VideoCodec::Av1
        );
        let mut cfg = configure_rtc_codecs(
            RtcConfig::new(),
            WebRtcVideoCodecPolicy::PreferAv1,
            false,
            true,
            true,
            false,
        );
        let codecs: Vec<str0m::format::Codec> = cfg
            .codec_config()
            .params()
            .iter()
            .map(|p| p.spec().codec)
            .collect();
        assert!(!codecs.contains(&str0m::format::Codec::Av1));
        assert_eq!(codecs.get(1), Some(&str0m::format::Codec::Vp9));
    }

    #[test]
    fn video_codec_setting_keys_roundtrip_all_dropdown_policies() {
        for policy in WebRtcVideoCodecPolicy::ALL_SETTING_POLICIES {
            let key = policy.as_setting_key();
            assert_eq!(WebRtcVideoCodecPolicy::from_setting_key(key), policy);
        }
        assert_eq!(
            WebRtcVideoCodecPolicy::from_setting_key("H.264"),
            WebRtcVideoCodecPolicy::PreferH264
        );
        assert_eq!(
            WebRtcVideoCodecPolicy::from_setting_key("vp9-svc"),
            WebRtcVideoCodecPolicy::PreferVp9
        );
        assert_eq!(
            WebRtcVideoCodecPolicy::from_setting_key("unknown"),
            WebRtcVideoCodecPolicy::Auto
        );
    }

    #[test]
    fn answerer_with_prefer_h264_negotiates_h264_first_against_vp8_first_sendrecv_offer() {
        use std::time::Instant;
        use str0m::change::SdpOffer;
        use str0m::media::{Direction, MediaKind};
        use str0m::{Candidate, Rtc};

        let mut offerer = configure_rtc_codecs(
            Rtc::builder(),
            WebRtcVideoCodecPolicy::PreferVp8,
            false,
            true,
            false,
            false,
        )
        .build(Instant::now());
        offerer.add_local_candidate(
            Candidate::host("127.0.0.1:20001".parse().unwrap(), "udp").unwrap(),
        );
        let mut ch = offerer.sdp_api();
        ch.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let video_mid = ch.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
        let (offer, _pending) = ch.apply().expect("offer");
        let offer_sdp = offer.to_sdp_string();

        // Confirm the offer lists VP8 before H264 in the m=video line.
        let offer_m_video = offer_sdp
            .lines()
            .find(|l| l.starts_with("m=video "))
            .expect("m=video line in offer");
        let vp8_pt = offer_sdp
            .lines()
            .find_map(|l| {
                l.strip_prefix("a=rtpmap:")
                    .and_then(|r| r.split_once(' '))
                    .filter(|(_, codec)| codec.starts_with("VP8/"))
                    .map(|(pt, _)| pt)
            })
            .expect("VP8 pt in offer");
        let h264_pt = offer_sdp
            .lines()
            .find_map(|l| {
                l.strip_prefix("a=rtpmap:")
                    .and_then(|r| r.split_once(' '))
                    .filter(|(_, codec)| codec.starts_with("H264/"))
                    .map(|(pt, _)| pt)
            })
            .expect("H264 pt in offer");
        assert!(
            offer_m_video.find(vp8_pt).unwrap() < offer_m_video.find(h264_pt).unwrap(),
            "Offer must list VP8 before H264: {offer_m_video}"
        );

        let mut answerer = configure_rtc_codecs(
            Rtc::builder(),
            WebRtcVideoCodecPolicy::PreferH264,
            false,
            true,
            true,
            false,
        )
        .build(Instant::now());
        answerer.add_local_candidate(
            Candidate::host("127.0.0.1:20002".parse().unwrap(), "udp").unwrap(),
        );
        let parsed_offer = SdpOffer::from_sdp_string(&offer_sdp).unwrap();
        let answer = answerer.sdp_api().accept_offer(parsed_offer).unwrap();
        let answer_sdp = answer.to_sdp_string();

        let answer_m_video = answer_sdp
            .lines()
            .find(|l| l.starts_with("m=video "))
            .expect("m=video line in answer");
        assert!(
            answer_m_video.find(h264_pt).unwrap() < answer_m_video.find(vp8_pt).unwrap(),
            "PreferH264 answer must prioritize H264 before VP8: {answer_m_video}"
        );

        let first_writer_codec = answerer
            .writer(video_mid)
            .expect("video writer")
            .payload_params()
            .next()
            .map(|p| p.spec().codec);
        assert_eq!(first_writer_codec, Some(str0m::format::Codec::H264));
    }

    #[test]
    fn configure_rtc_codecs_with_legacy_audio_registers_opus_then_g722_pcmu_pcma_cn() {
        let mut cfg = configure_rtc_codecs(
            RtcConfig::new(),
            WebRtcVideoCodecPolicy::PreferVp8,
            true,
            true,
            false,
            true,
        );
        let codecs: Vec<str0m::format::Codec> = cfg
            .codec_config()
            .params()
            .iter()
            .map(|p| p.spec().codec)
            .collect();
        let opus_pos = codecs
            .iter()
            .position(|c| *c == str0m::format::Codec::Opus)
            .expect("Opus present");
        let g722_pos = codecs
            .iter()
            .position(|c| *c == str0m::format::Codec::G722)
            .expect("G722 present");
        let pcmu_pos = codecs
            .iter()
            .position(|c| *c == str0m::format::Codec::PCMU)
            .expect("PCMU present");
        let pcma_pos = codecs
            .iter()
            .position(|c| *c == str0m::format::Codec::PCMA)
            .expect("PCMA present");
        let cn_pos = codecs
            .iter()
            .position(|c| *c == str0m::format::Codec::CN)
            .expect("CN present");
        assert!(opus_pos < g722_pos);
        assert!(g722_pos < pcmu_pos);
        assert!(pcmu_pos < pcma_pos);
        assert!(pcma_pos < cn_pos);
    }

    #[tokio::test]
    async fn new_offerer_with_options_legacy_audio_and_prefer_vp8_orders_codecs() {
        use crate::webrtc::{WebRtcOfferOptions, WebRtcPeer, WebRtcSessionConfig};
        let (peer, offer_sdp) = WebRtcPeer::new_offerer_with_options(
            WebRtcSessionConfig {
                audio: true,
                video: true,
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                video_codec_policy: WebRtcVideoCodecPolicy::PreferVp8,
                ..Default::default()
            },
            WebRtcOfferOptions {
                legacy_audio_codecs: true,
            },
        )
        .await
        .expect("new_offerer_with_options");
        drop(peer);

        let pt_map: std::collections::HashMap<String, String> = offer_sdp
            .lines()
            .filter_map(|l| l.trim().strip_prefix("a=rtpmap:"))
            .filter_map(|rest| {
                let (pt, codec) = rest.split_once(' ')?;
                let name = codec.split('/').next()?.to_ascii_uppercase();
                Some((pt.to_string(), name))
            })
            .collect();

        let audio_codecs: Vec<&str> = offer_sdp
            .lines()
            .find(|l| l.starts_with("m=audio "))
            .expect("m=audio line")
            .split_whitespace()
            .skip(3)
            .filter_map(|pt| pt_map.get(pt).map(String::as_str))
            .collect();
        for required in ["OPUS", "G722", "PCMU", "PCMA", "CN"] {
            assert!(
                audio_codecs.contains(&required),
                "expected {required} in m=audio codecs: {audio_codecs:?}"
            );
        }
        assert_eq!(
            audio_codecs.first().copied(),
            Some("OPUS"),
            "Opus must remain highest priority in m=audio: {audio_codecs:?}"
        );

        let video_codecs: Vec<&str> = offer_sdp
            .lines()
            .find(|l| l.starts_with("m=video "))
            .expect("m=video line")
            .split_whitespace()
            .skip(3)
            .filter_map(|pt| pt_map.get(pt).map(String::as_str))
            .collect();
        assert_eq!(
            video_codecs.first().copied(),
            Some("VP8"),
            "PreferVp8 must put VP8 first in m=video: {video_codecs:?}"
        );
    }
}
