#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = conflux_jitsi::url::JitsiMeetingUrl::parse(text);
    if let Some(stanza) = conflux_jitsi::jingle::parse_jingle_iq(text) {
        let _ = conflux_jitsi::jingle::jingle_to_unified_plan_sdp_full(
            &stanza,
            &[],
            &["q", "h", "f"],
            Some(true),
        );
    }
    let _ = conflux_jitsi::client::parse_colibri_dominant_speaker(text);
    let _ = conflux_jitsi::client::parse_colibri_sender_constraints(text);
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
        let _ = conflux_jitsi::client::parse_jitsi_new_poll(&val);
        let _ = conflux_jitsi::client::parse_jitsi_breakout_rooms(&val);
    }
});
