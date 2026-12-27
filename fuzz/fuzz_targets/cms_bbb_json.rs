#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = conflux_cms::url::CmsMeetingUrl::parse(text);
    let _ = conflux_cms::types::CmsJwtClaims::decode_unverified(text);
    let _ = conflux_bbb::url::BbbMeetingUrl::parse(text);
    let _ = conflux_bbb::version::BbbServerVersion::parse_api_response(text);
    let _ = conflux_bbb::version::BbbServerVersion::parse_api_xml(text);
    let _ = conflux_livekit::url::LiveKitMeetingUrl::parse(text);
    let _ = conflux_matrix::url::MatrixCallUrl::parse(text);

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
        let _ = conflux_bbb::whiteboard::parse_tldraw_annotation("fuzz-ann", &val, 1280.0, 720.0);
        let _ = conflux_matrix::client::parse_matrix_poll_start("$fuzz-evt", &val);
    }
});
