use super::*;

#[test]
fn deduplicates_and_caps_recent_meetings() {
    let mut s = UserSettings::default();
    for i in 0..10 {
        s.record_recent_meeting(&format!("https://meet.example.com/alice/M{i}"));
    }
    assert_eq!(s.recent_meetings.len(), MAX_RECENT_MEETINGS);
    assert_eq!(s.recent_meetings[0], "https://meet.example.com/alice/M9");

    s.record_recent_meeting("https://meet.example.com/alice/M5");
    assert_eq!(s.recent_meetings.len(), MAX_RECENT_MEETINGS);
    assert_eq!(s.recent_meetings[0], "https://meet.example.com/alice/M5");
}

#[test]
fn roundtrips_settings_json() {
    let mut s = UserSettings {
        display_name: "Anna Weber".into(),
        join_muted: true,
        default_layout: "top_strip".into(),
        pinned_layout: "side_by_side".into(),
        breakout_default_rooms: 8,
        breakout_default_minutes: 25,
        video_codec_preference: "vp9".into(),
        ..Default::default()
    };
    s.record_recent_meeting("https://meet.example.com/bob/1234");
    let json = serde_json::to_string(&s).unwrap();
    let parsed: UserSettings = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, s);
    assert_eq!(
        parsed.pinned_layout_mode(),
        crate::state::LayoutMode::SideBySide
    );
}

#[test]
fn breakout_templates_upsert_normalize_persist_and_delete() {
    let mut s = UserSettings::default();
    assert!(s.save_breakout_template("   ", 3, &[]).is_none());

    let t1 = s
        .save_breakout_template(
            " Sprint Teams ",
            3,
            &[
                " Design ".into(),
                "".into(),
                "Backend".into(),
                "Ignored4".into(),
            ],
        )
        .expect("save template");
    assert_eq!(t1.name, "Sprint Teams");
    assert_eq!(t1.room_count, 3);
    assert_eq!(t1.room_names, vec!["Design", "", "Backend"]);

    // Updating by case-insensitive name preserves id and replaces count/names.
    let t1_upd = s
        .save_breakout_template("sprint teams", 99, &["Alpha".into(), "Beta".into()])
        .expect("update template");
    assert_eq!(t1_upd.id, t1.id);
    assert_eq!(t1_upd.room_count, 24);
    assert_eq!(t1_upd.room_names.len(), 24);
    assert_eq!(t1_upd.room_names[0], "Alpha");
    assert_eq!(t1_upd.room_names[1], "Beta");
    assert_eq!(s.breakout_templates.len(), 1);

    // JSON roundtrip + delete
    let raw = serde_json::to_string(&s).unwrap();
    let mut parsed: UserSettings = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.breakout_templates, s.breakout_templates);
    assert!(parsed.delete_breakout_template(&t1.id));
    assert!(parsed.breakout_templates.is_empty());
    assert!(!parsed.delete_breakout_template(&t1.id));
}

#[test]
fn handles_partial_unknown_and_corrupted_json_gracefully() {
    // Backward compatibility: missing fields fall back to Default
    let partial: UserSettings =
        serde_json::from_str(r#"{"display_name":"Clara Neumann"}"#).unwrap();
    assert_eq!(partial.display_name, "Clara Neumann");
    assert_eq!(partial.default_layout, "gallery");
    assert_eq!(partial.pinned_layout, "speaker");
    assert_eq!(
        partial.pinned_layout_mode(),
        crate::state::LayoutMode::Speaker
    );
    assert!(!partial.join_muted);
    assert_eq!(partial.breakout_default_rooms, 15);
    assert_eq!(partial.breakout_default_minutes, 0);

    // Forward compatibility: unknown future fields do not break deserialization
    let future: UserSettings =
        serde_json::from_str(r#"{"display_name":"Jonas","future_flag":true,"nested":{"a":1}}"#)
            .unwrap();
    assert_eq!(future.display_name, "Jonas");

    // Case-insensitive deduplication & empty URL rejection
    let mut s = UserSettings::default();
    s.record_recent_meeting("   ");
    assert!(s.recent_meetings.is_empty());
    s.record_recent_meeting("https://meet.example.com/Alice/1234");
    s.record_recent_meeting("https://meet.example.com/alice/1234");
    assert_eq!(s.recent_meetings.len(), 1);
}

#[test]
fn saves_and_loads_settings_in_temp_xdg_dir() {
    let tmp = std::env::temp_dir().join(format!("conflux-ui-config-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let path = tmp.join("conflux").join("settings.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    let mut s = UserSettings {
        display_name: "Marie Hoffmann".into(),
        join_muted: true,
        ..Default::default()
    };
    s.record_recent_meeting("https://meet.example.com/org/ROOM1");
    std::fs::write(&path, serde_json::to_string_pretty(&s).unwrap()).unwrap();

    let loaded: UserSettings =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(loaded, s);

    // Corrupted JSON falls back cleanly
    std::fs::write(&path, "{not valid json").unwrap();
    let fallback: UserSettings =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap_or_default();
    assert_eq!(fallback, UserSettings::default());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn redacts_secret_query_params_on_recent_meetings() {
    let raw = "https://bbb.example.com/html5client/join?sessionToken=abc123&room=main&access_token=jwt.secret.sig&checksum=deadbeef#top";
    let clean = redact_url_secrets(raw);
    assert_eq!(
        clean,
        "https://bbb.example.com/html5client/join?room=main#top"
    );
    assert!(!clean.contains("abc123"));
    assert!(!clean.contains("jwt.secret.sig"));
    assert!(!clean.contains("deadbeef"));

    let mut s = UserSettings::default();
    s.record_recent_meeting("livekit://lk.example.com/room?access_token=supersecret");
    assert_eq!(s.recent_meetings[0], "livekit://lk.example.com/room");

    s.record_recent_meeting("https://example.com/en-US/meeting/5543327?passcode=9850559056");
    assert_eq!(
        s.recent_meetings[0],
        "https://example.com/en-US/meeting/5543327"
    );
    s.record_recent_meeting("https://cms.example.com/invited.sf?id=10091500&secret=MySecret");
    assert_eq!(
        s.recent_meetings[0],
        "https://cms.example.com/invited.sf?id=10091500"
    );
    // Jitsi JWT, E2EE fragment secrets, and userinfo passwords must all be stripped
    assert_eq!(
        redact_url_secrets(
            "https://meet.jit.si/TeamRoom?jwt=eyJhbGciOiJIUzI1NiJ9.sig#e2ee=topsecret"
        ),
        "https://meet.jit.si/TeamRoom"
    );
    assert_eq!(
        redact_url_secrets(
            "https://alice:hunter2@matrix.example.org/room/dev#?roomId=!abc:ex&access_token=syt_secret"
        ),
        "https://alice@matrix.example.org/room/dev#?roomId=!abc:ex"
    );
}

#[test]
fn saved_rooms_tags_quick_search_and_per_host_display_names_work() {
    assert_eq!(
        extract_host_key("https://BBB.Example.com:443/b/abc-123"),
        Some("bbb.example.com".to_string())
    );
    assert_eq!(
        extract_host_key("matrix://localhost:8445/room-a"),
        Some("localhost:8445".to_string())
    );
    assert_eq!(
        extract_host_key("lync15:https://meet.contoso.example/alice/ROOM1"),
        Some("meet.contoso.example".to_string())
    );

    let mut s = UserSettings::default();
    s.record_host_display_name("https://bbb.example.com/b/standup", "Dr. Felix Wagner");
    s.record_host_display_name("https://meet.jit.si/friday-coffee", "Felix");
    assert_eq!(
        s.display_name_for_url("https://bbb.example.com/rooms/another-room"),
        Some("Dr. Felix Wagner")
    );
    assert_eq!(
        s.display_name_for_url("https://meet.jit.si/other-room"),
        Some("Felix")
    );
    assert_eq!(
        s.display_name_for_url("https://unknown.example.org/room"),
        None
    );

    let saved = s
        .save_room(
            None,
            "Daily Architecture Standup",
            "https://bbb.example.com/b/arch?passcode=1234",
            parse_tags("#Engineering, Daily, engineering"),
        )
        .expect("saved room");
    assert_eq!(saved.url, "https://bbb.example.com/b/arch");
    assert_eq!(saved.tags, vec!["engineering", "daily"]);
    assert!(matches_room_query(
        "#engineering arch",
        &saved.name,
        &saved.url,
        &saved.tags
    ));
    assert!(matches_room_query(
        "bbb.example.com",
        &saved.name,
        &saved.url,
        &saved.tags
    ));
    assert!(!matches_room_query(
        "marketing",
        &saved.name,
        &saved.url,
        &saved.tags
    ));

    // Round-trip through JSON & delete
    let json = serde_json::to_string(&s).unwrap();
    let loaded: UserSettings = serde_json::from_str(&json).unwrap();
    assert_eq!(loaded.saved_rooms.len(), 1);
    assert_eq!(
        loaded.display_name_for_url("https://bbb.example.com/any"),
        Some("Dr. Felix Wagner")
    );
    assert!(s.delete_saved_room(&saved.id));
    assert!(s.saved_rooms.is_empty());
}

#[test]
fn redacts_access_code_percent_encoded_keys_and_nested_lync15_urls() {
    assert_eq!(
        redact_url_secrets("https://bbb.example.org/b/room?access_code=9999&keep=1"),
        "https://bbb.example.org/b/room?keep=1"
    );
    assert_eq!(
        redact_url_secrets("https://bbb.example.org/b/room?%70asscode=1234&keep=1"),
        "https://bbb.example.org/b/room?keep=1"
    );
    let nested =
        "lync15:confjoin?url=https%3A%2F%2Fmeet.example.org%2Froom%3Fpasscode%3Dsecret%26x%3D1";
    assert_eq!(
        extract_host_key(nested).as_deref(),
        Some("meet.example.org")
    );
    let cleaned = redact_url_secrets(nested);
    assert!(
        !cleaned.contains("secret"),
        "nested secret leaked: {cleaned}"
    );
}

#[test]
fn desktop_notifications_are_disabled_by_default() {
    let n = NotificationSettings::default();
    assert!(!n.desktop_enabled);
    assert!(n.sound_enabled);
    assert!(n.only_when_unfocused);
    let parsed: UserSettings = serde_json::from_str("{}").expect("empty settings JSON parses");
    assert!(!parsed.notifications.desktop_enabled);
}
