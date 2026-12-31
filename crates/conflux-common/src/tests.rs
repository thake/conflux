use super::*;

#[test]
fn user_agent_and_accept_language_have_no_conflux_brand_leak() {
    for ua in [BROWSER_USER_AGENT, BROWSER_USER_AGENT_WINDOWS] {
        assert!(
            ua.contains("Chrome/136.0.0.0"),
            "missing Chrome version: {ua}"
        );
        let low = ua.to_ascii_lowercase();
        assert!(!low.contains("conflux"));
        assert!(!low.contains("reqwest"));
        assert!(!low.contains("headless"));
    }
    assert_eq!(BROWSER_ACCEPT_LANGUAGE, "en-US,en;q=0.9");
    assert_eq!(BROWSER_ACCEPT_ENCODING, "gzip, deflate, br");
    assert!(BROWSER_SEC_CH_UA.contains("136"));
    assert!(BROWSER_ACCEPT_HTML.starts_with("text/html,"));
}

#[test]
fn derive_http_origin_maps_ws_and_preserves_explicit_port() {
    assert_eq!(
        derive_http_origin("wss://meet.example.org/xmpp-websocket?room=demo").as_deref(),
        Some("https://meet.example.org")
    );
    assert_eq!(
        derive_http_origin("ws://127.0.0.1:7880/rtc?access_token=secret").as_deref(),
        Some("http://127.0.0.1:7880")
    );
    assert_eq!(
        derive_http_origin("https://bbb.example.org:8443/bigbluebutton/api/join").as_deref(),
        Some("https://bbb.example.org:8443")
    );
    assert_eq!(
        derive_http_origin("http://localhost:8008/_matrix/client/v3/sync").as_deref(),
        Some("http://localhost:8008")
    );
    assert_eq!(derive_http_origin("not-a-url"), None);
}

#[test]
fn redact_url_query_strips_query_and_fragment() {
    assert_eq!(
        redact_url_query("https://meet.example.org/room?jwt=secret#config.startSilent=true"),
        "https://meet.example.org/room"
    );
    assert_eq!(
        redact_url_query("https://meet.example.org/room#fragment"),
        "https://meet.example.org/room"
    );
    assert_eq!(
        redact_url_query("https://meet.example.org/room"),
        "https://meet.example.org/room"
    );
}

#[test]
fn validate_derived_endpoint_blocks_ssrf_and_downgrades() {
    // Remote HTTPS -> remote HTTPS/WSS allowed
    assert!(
        validate_derived_endpoint_url(
            "https://matrix.example.org/room",
            "https://jwt.example.org",
            false
        )
        .is_ok()
    );
    assert!(
        validate_derived_endpoint_url(
            "https://bbb.example.org/b/abc",
            "wss://sfu.example.org/livekit",
            true
        )
        .is_ok()
    );
    // Remote HTTPS -> loopback / metadata / plaintext HTTP/WS blocked
    assert!(
        validate_derived_endpoint_url(
            "https://matrix.example.org/room",
            "http://127.0.0.1:8080/sfu/get",
            false
        )
        .is_err()
    );
    assert!(
        validate_derived_endpoint_url(
            "https://matrix.example.org/room",
            "https://127.0.0.1:8443/sfu/get",
            false
        )
        .is_err()
    );
    assert!(
        validate_derived_endpoint_url(
            "https://matrix.example.org/room",
            "https://169.254.169.254/latest/meta-data/",
            false
        )
        .is_err()
    );
    assert!(
        validate_derived_endpoint_url(
            "https://bbb.example.org/b/abc",
            "ws://sfu.example.org/livekit",
            true
        )
        .is_err()
    );
    assert!(
        validate_derived_endpoint_url(
            "https://localhost:8443/b/abc",
            "http://localhost:8080/api",
            false
        )
        .is_err()
    );
    // Local loopback HTTP -> loopback HTTP/WS allowed (for local mocks & Docker Matrix)
    assert!(
        validate_derived_endpoint_url("http://127.0.0.1:8008/room", "http://127.0.0.1:8080", false)
            .is_ok()
    );
    assert!(
        validate_derived_endpoint_url("http://127.0.0.1:8008/room", "ws://127.0.0.1:7880", true)
            .is_ok()
    );
    assert!(is_same_origin(
        "https://bbb.example.org:8443/a",
        "https://bbb.example.org:8443/b"
    ));
    assert!(!is_same_origin(
        "https://bbb.example.org/a",
        "https://evil.example.org/a"
    ));
    assert!(is_safe_room_slug("team-alpha_1"));
    assert!(!is_safe_room_slug("../admin"));
    assert!(!is_safe_room_slug("room?jwt=evil"));
    assert!(!is_safe_room_slug("room#frag"));
}

#[test]
fn generic_e2ee_passcode_and_room_identity_helpers_work() {
    assert!(has_generic_e2ee_url_flag("https://example.org/r#e2ee"));
    assert!(has_generic_e2ee_url_flag("https://example.org/r?e2ee=true"));
    assert!(!has_generic_e2ee_url_flag("https://example.org/r"));
    assert_eq!(
        extract_url_e2ee_secret("https://example.org/r#e2ee=my-secret").as_deref(),
        Some("my-secret")
    );
    assert_eq!(
        extract_url_e2ee_secret("https://example.org/r#e2ee=true"),
        None
    );
    assert_eq!(
        append_passcode_query_param("https://example.org/m?id=1&secret=old#top", "12 34"),
        "https://example.org/m?id=1&passcode=12%2034#top"
    );
    assert_eq!(
        meeting_room_identity_key("https://example.org/m?id=1&passcode=999#frag"),
        meeting_room_identity_key("https://example.org/m?id=1")
    );
    assert_ne!(
        meeting_room_identity_key("https://example.org/m?id=1"),
        meeting_room_identity_key("https://example.org/m?id=2")
    );
}

#[test]
fn redact_url_secrets_strips_userinfo_on_unparseable_urls() {
    let raw = "https://alice:supersecret99@bad host:99999/room?token=tok123#e2ee=key456";
    let redacted = redact_url_secrets(raw);
    assert!(
        !redacted.contains("supersecret99"),
        "userinfo password leaked in unparseable URL: {redacted}"
    );
    assert!(!redacted.contains("tok123"));
    assert!(!redacted.contains("key456"));
}

#[test]
fn redact_url_secrets_recurses_nested_url_and_percent_encoded_keys() {
    let nested =
        "lync15:confjoin?url=https%3A%2F%2Fmeet.example.org%2Froom%3Fpasscode%3Dsecret%26x%3D1";
    let redacted = redact_url_secrets(nested);
    assert!(
        !redacted.contains("secret"),
        "nested url= secret leaked: {redacted}"
    );
    assert!(
        redacted.contains("REDACTED"),
        "expected [REDACTED] marker in nested url=: {redacted}"
    );
    assert!(
        redacted.contains("x%3D1") || redacted.contains("x=1"),
        "non-sensitive nested param lost: {redacted}"
    );

    let pct = "https://bbb.example.org/b/room?%70asscode=1234&keep=1";
    let redacted_pct = redact_url_secrets(pct);
    assert!(
        !redacted_pct.contains("1234"),
        "percent-encoded passcode leaked: {redacted_pct}"
    );
    assert!(redacted_pct.contains("REDACTED") && redacted_pct.contains("keep=1"));

    let frag_nested = "https://example.org/join#?%70asscode=s3cr3t&url=https%3A%2F%2Fh.example.org%2Fr%3Ftoken%3Dtok9";
    let redacted_frag = redact_url_secrets(frag_nested);
    assert!(!redacted_frag.contains("s3cr3t"));
    assert!(!redacted_frag.contains("tok9"));
    assert!(redacted_frag.contains("REDACTED"));
}

#[test]
fn strip_url_secrets_strips_params_passwords_and_nested_urls() {
    assert_eq!(
        strip_url_secrets(
            "https://bbb.example.com/html5client/join?sessionToken=abc123&room=main&access_token=jwt.sig&checksum=deadbeef#top"
        ),
        "https://bbb.example.com/html5client/join?room=main#top"
    );
    assert_eq!(
        strip_url_secrets(
            "https://alice:hunter2@matrix.example.org/room/dev#?roomId=!abc:ex&access_token=syt_secret"
        ),
        "https://alice@matrix.example.org/room/dev#?roomId=!abc:ex"
    );
    assert_eq!(
        strip_url_secrets("https://bbb.example.org/b/room?%70asscode=1234&keep=1"),
        "https://bbb.example.org/b/room?keep=1"
    );
    let nested = "lync15:confjoin?url=https%3A%2F%2Fmeet.example.org%2Froom%3Fa%3D1%26passcode%3Dsecret%26b%3D2";
    let stripped = strip_url_secrets(nested);
    assert!(!stripped.contains("secret"));
    assert!(!stripped.contains("REDACTED"));
    let reparsed = url::Url::parse(&stripped).expect("stripped nested URL must remain valid");
    let nested_val = reparsed
        .query_pairs()
        .find(|(k, _)| k == "url")
        .map(|(_, v)| v.into_owned())
        .expect("url param preserved");
    assert_eq!(nested_val, "https://meet.example.org/room?a=1&b=2");
}

#[test]
fn regression_fragment_without_leading_question_mark_and_doubly_encoded_keys() {
    // Bug 2: fragment containing `?` inside a subsequent param value must still redact earlier params
    let frag_url = "https://example.org/r#access_token=fragsec2&next=https://x/y?a=1";
    let r1 = redact_url_secrets(frag_url);
    assert!(!r1.contains("fragsec2"), "fragment secret leaked: {r1}");
    assert!(r1.contains("REDACTED") && r1.contains("a=1"));

    let s1 = strip_url_secrets(frag_url);
    assert!(!s1.contains("fragsec2"), "fragment secret leaked: {s1}");
    assert!(s1.contains("next=https://x/y?a=1"));

    // Bug 4: doubly percent-encoded keys (`%2570asscode` -> `%70asscode` -> `passcode`)
    let dbl_query = "https://bbb.example.org/b/room?%2570asscode=dblsecret&keep=1";
    let rq = redact_url_secrets(dbl_query);
    assert!(!rq.contains("dblsecret"), "doubly-encoded key leaked: {rq}");
    assert!(rq.contains("REDACTED") && rq.contains("keep=1"));
    let sq = strip_url_secrets(dbl_query);
    assert!(!sq.contains("dblsecret"), "doubly-encoded key leaked: {sq}");
    assert_eq!(sq, "https://bbb.example.org/b/room?keep=1");

    let dbl_frag = "https://example.org/#%2570asscode=s1&ok=1";
    let rf = redact_url_secrets(dbl_frag);
    assert!(!rf.contains("s1"), "doubly-encoded frag leaked: {rf}");
    assert!(rf.contains("REDACTED") && rf.contains("ok=1"));
    let sf = strip_url_secrets(dbl_frag);
    assert!(!sf.contains("s1"), "doubly-encoded frag leaked: {sf}");
    assert_eq!(sf, "https://example.org/#ok=1");
}

#[test]
fn regression_embedded_url_punctuation_and_space_in_host_redaction() {
    // Bug 3A: trailing sentence period
    let a = redact_embedded_url_secrets("failed at https://h/r?token=sec.");
    assert!(!a.contains("sec"), "token leaked: {a}");
    assert!(a.ends_with('.'), "trailing period lost: {a}");

    // Bug 3B: wrapping parens + period
    let b = redact_embedded_url_secrets("see (https://alice:pw@h/r?token=sec).");
    assert!(!b.contains("alice") && !b.contains("pw") && !b.contains("sec"));
    assert!(
        b.starts_with("see (") && b.ends_with(")."),
        "wrapping parens lost: {b}"
    );

    // Bug 3C: angle brackets + period
    let c = redact_embedded_url_secrets("failed at <https://alice:pw@h/r?token=sec>.");
    assert!(!c.contains("alice") && !c.contains("pw") && !c.contains("sec"));
    assert!(
        c.starts_with("failed at <") && c.ends_with(">."),
        "angle brackets lost: {c}"
    );

    // Bug 3D: space-in-host malformed URLs (both bare and wrapped)
    let d1 = redact_embedded_url_secrets("https://alice:pw@bad host/r?token=sec&keep=1");
    assert!(
        !d1.contains("alice") && !d1.contains("pw") && !d1.contains("sec"),
        "space-in-host leaked secret: {d1}"
    );
    assert!(d1.contains("keep=1"), "non-sensitive param lost: {d1}");

    let d2 = redact_embedded_url_secrets("see (https://alice:pw@bad host/r?token=sec&keep=1).");
    assert!(
        !d2.contains("alice") && !d2.contains("pw") && !d2.contains("sec"),
        "wrapped space-in-host leaked secret: {d2}"
    );
    assert!(
        d2.contains("keep=1") && d2.ends_with(")."),
        "syntax lost: {d2}"
    );
}

#[test]
fn redact_embedded_url_secrets_and_url_for_error_preserve_non_url_text() {
    assert_eq!(
        redact_url_for_error("https://alice@example.com/room?token=abc"),
        "https://[REDACTED]@example.com/room?token=%5BREDACTED%5D"
    );
    assert_eq!(
        redact_url_for_error("https://alice:pw99@bad host/rtc?token=abc"),
        "https://[REDACTED]@bad host/rtc"
    );

    let err_msg = "HTTP POST https://host/join?token=abc failed: 500";
    let redacted_msg = redact_embedded_url_secrets(err_msg);
    assert!(!redacted_msg.contains("abc"));
    assert!(redacted_msg.contains("REDACTED"));
    assert!(
        redacted_msg.ends_with("failed: 500"),
        "trailing non-URL text truncated: {redacted_msg}"
    );

    let ws_msg =
        "HTTP error for (wss://user:pwsecret@lk.example.com/rtc?access_token=jwtsecret123&sdk=js)";
    let redacted_ws = redact_embedded_url_secrets(ws_msg);
    assert!(!redacted_ws.contains("user"));
    assert!(!redacted_ws.contains("pwsecret"));
    assert!(!redacted_ws.contains("jwtsecret123"));
    assert!(redacted_ws.contains("sdk=js"));
}

#[test]
fn derive_http_origin_rejects_unknown_and_unsafe_schemes() {
    assert_eq!(
        derive_http_origin("javascript://evil.example/%0aalert(1)"),
        None
    );
    assert_eq!(derive_http_origin("file://localhost/etc/passwd"), None);
    assert_eq!(derive_http_origin("ftp://files.example.org/pub"), None);
    assert_eq!(derive_http_origin("data:text/html,hi"), None);
}
