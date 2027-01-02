#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = conflux_sfb::turn::TurnAllocation::parse_data_indication(data);
    let _ = conflux_media::quality::parse_rtcp_video_feedback(data);
    let _ = conflux_sfb_media::srtp_transport::inject_ms_h264pf_pacsi_into_rtp(data);

    if let Ok(text) = std::str::from_utf8(data) {
        let _ = conflux_sfb::meeting_url::MeetingUrl::parse(text);
        let _ = conflux_sfb::launcher::decode_sfb_escaped(text);
        let _ = conflux_sfb::launcher::parse_join_launcher_html(
            "https://meet.example.org/organizer/FUZZ1234",
            200,
            Some("sfb.example.org".into()),
            None,
            text,
        );
        let _ = conflux_sfb::media_negotiation::parse_sdp_sections(text);
        let _ = conflux_sfb::media_negotiation::parse_sdp_answer(text);
    }
});
