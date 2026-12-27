use super::*;

#[test]
fn parses_real_msrtcoauth_header() {
    let hdr = r#"MsRtcOAuth href="https://webext.example.com/WebTicket/oauthtoken",grant_type="urn:microsoft.rtc:anonmeeting""#;
    let parsed = parse_msrtcoauth_header(hdr).unwrap();
    assert_eq!(
        parsed.token_url,
        "https://webext.example.com/WebTicket/oauthtoken"
    );
    assert_eq!(parsed.grant_type, "urn:microsoft.rtc:anonmeeting");

    // Multi-challenge RFC 7235 header: must ignore href from an earlier scheme
    let multi = r#"Bearer href="https://wrong.example.com/bad", MsRtcOAuth href="https://webext.example.com/WebTicket/oauthtoken",grant_type="urn:microsoft.rtc:anonmeeting""#;
    let parsed_multi = parse_msrtcoauth_header(multi).unwrap();
    assert_eq!(
        parsed_multi.token_url,
        "https://webext.example.com/WebTicket/oauthtoken"
    );
}

#[test]
fn decodes_ucwa_plain_message_data_uri() {
    let uri = "data:text/plain;charset=utf-8,Hello%20from%20SfB%202019%21%201+1%20%F0%9F%9A%80";
    assert_eq!(
        decode_data_uri_text(uri).as_deref(),
        Some("Hello from SfB 2019! 1+1 🚀")
    );

    // Real SfB 2019 / SE UCWA uses .NET HttpUtility.UrlEncode (`+` for spaces, `%2b` for `+`)
    let sfb_se_uri = "data:text/plain;charset=utf-8,Hallo+Bob+1%2b1+Gr%c3%bc%c3%9fe+%f0%9f%9a%80";
    assert_eq!(
        decode_data_uri_text(sfb_se_uri).as_deref(),
        Some("Hallo Bob 1+1 Grüße 🚀")
    );
}

#[test]
fn decodes_ucwa_base64_utf8_and_sdp_data_uris() {
    // Base64 UTF-8 with umlauts & emoji + trailing newline
    let msg = "Grüße aus München 🎉👍";
    let b64_msg = B64.encode(msg.as_bytes());
    let uri = format!("data:text/plain;charset=utf-8;base64,{b64_msg}\n");
    assert_eq!(decode_data_uri_text(&uri).as_deref(), Some(msg));

    // Base64 SDP with '+' and '=' in inline SRTP key
    let sdp = "v=0\r\nm=audio 50004 RTP/SAVP 9\r\na=crypto:2 AES_CM_128_HMAC_SHA1_80 inline:abc+def/ghi=123|2^31|1:1\r\n";
    let b64_sdp = B64.encode(sdp.as_bytes());
    let sdp_uri = format!("data:application/sdp;charset=utf-8;base64,{b64_sdp}");
    assert_eq!(decode_data_uri_sdp(&sdp_uri).as_deref(), Some(sdp));

    // Plain percent-encoded SDP preserving literal '+' and '=' in crypto key
    let plain_sdp_uri = "data:application/sdp;charset=utf-8,v=0%0D%0Aa=crypto:2%20inline:a+b=c";
    assert_eq!(
        decode_data_uri_sdp(plain_sdp_uri).as_deref(),
        Some("v=0\r\na=crypto:2 inline:a+b=c")
    );

    // Empty payload and malformed non-data URI
    assert_eq!(
        decode_data_uri_text("data:text/plain;charset=utf-8,").as_deref(),
        Some("")
    );
    assert_eq!(decode_data_uri_text("not-a-data-uri"), None);
}

#[tokio::test]
async fn polls_real_sfb_event_batch_for_video_msi_typing_participants_screenshare_and_lobby_denied()
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");

    let sdp_b64 = B64.encode(b"v=0\r\nm=applicationsharing 50443 TCP/RTP/SAVP 127\r\n");
    let events_json = serde_json::json!({
            "_links": { "next": { "href": "/ucwa/events?ack=2" } },
            "sender": [{
                "events": [
                    {
                        "type": "updated",
                        "link": { "rel": "messaging", "href": "/ucwa/messaging" },
                        "_embedded": {
                            "messaging": {
                                "_links": {
                                    "sendMessage": { "href": "/ucwa/messaging/sendMessage" },
                                    "setIsTyping": { "href": "/ucwa/messaging/setIsTyping" }
                                }
                            }
                        }
                    },
                    {
                        "type": "added",
                        "link": { "rel": "participantIsTyping", "href": "/ucwa/typing/1", "title": "Anna Weber" },
                        "_embedded": {
                            "participantIsTyping": {
                                "_embedded": { "participant": { "name": "Anna Weber" } }
                            }
                        }
                    },
                    {
                        "type": "deleted",
                        "link": { "rel": "participantIsTyping", "href": "/ucwa/typing/2", "title": "Lukas Becker" }
                    },
                    {
                        "type": "updated",
                        "link": { "rel": "participantVideo", "href": "/ucwa/participants/p1/video" },
                        "_embedded": {
                            "participantVideo": {
                                "videoSourceId": 4828,
                                "videoDirection": "SendReceive",
                                "_links": {
                                    "participant": { "title": "Anna Weber", "href": "/ucwa/participants/p1" }
                                }
                            }
                        }
                    },
                    {
                        "type": "deleted",
                        "link": { "rel": "participantVideo", "href": "/ucwa/participants/p3/video" }
                    },
                    {
                        "type": "deleted",
                        "link": { "rel": "participant", "href": "/ucwa/participants/p2" }
                    },
                    {
                        "type": "updated",
                        "link": { "rel": "applicationSharing", "href": "/ucwa/as" },
                        "_embedded": {
                            "applicationSharing": {
                                "state": "Connected",
                                "presenterName": "Anna Weber",
                                "_links": {
                                    "addApplicationSharing": { "href": "/ucwa/as/add" },
                                    "stopApplicationSharing": { "href": "/ucwa/as/stop" },
                                    "applicationSharingSession": { "href": "/ucwa/as/session" },
                                    "mediaAnswer": { "href": format!("data:application/sdp;charset=utf-8;base64,{sdp_b64}") }
                                }
                            }
                        }
                    },
                    {
                        "type": "updated",
                        "link": { "rel": "applicationSharing", "href": "/ucwa/as" },
                        "_embedded": {
                            "applicationSharing": {
                                "state": "Disconnected",
                                "presenterName": "Anna Weber"
                            }
                        }
                    },
                    {
                        "type": "completed",
                        "link": { "rel": "onlineMeetingInvitation", "href": "/ucwa/inv" },
                        "_embedded": {
                            "onlineMeetingInvitation": {
                                "state": "Failed",
                                "reason": "DeniedByOrganizer"
                            }
                        }
                    }
                ]
            }]
        })
        .to_string();

    let captured_paths = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let cap_srv = std::sync::Arc::clone(&captured_paths);
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            if let Some(first_line) = req.lines().next() {
                cap_srv.lock().await.push(first_line.to_string());
            }
            let body = if req.starts_with("GET /ucwa/events") {
                events_json.as_str()
            } else {
                "{}"
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let ucwa = UcwaClient::new(reqwest::Client::new());
    let auth = UcwaAuth::Bearer("tok".into());
    let batch = ucwa
        .poll_events(
            &origin,
            &format!("{origin}/ucwa/events?ack=1"),
            &auth,
            "Felix Wagner",
        )
        .await
        .unwrap();

    assert_eq!(batch.next_events_url, format!("{origin}/ucwa/events?ack=2"));
    assert_eq!(
        batch.discovered_send_message_url.as_deref(),
        Some(format!("{origin}/ucwa/messaging/sendMessage").as_str())
    );
    assert_eq!(
        batch.discovered_set_is_typing_url.as_deref(),
        Some(format!("{origin}/ucwa/messaging/setIsTyping").as_str())
    );
    assert!(batch.discovered_add_application_sharing_url.is_some());
    assert!(batch.discovered_stop_application_sharing_url.is_some());
    assert!(batch.discovered_application_sharing_session_url.is_some());

    assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::TypingStatus { participant_name, is_typing: true } if participant_name == "Anna Weber"
        )));
    assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::TypingStatus { participant_name, is_typing: false } if participant_name == "Lukas Becker"
        )));
    assert!(batch.events.iter().any(|e| matches!(
        e,
        MeetingEvent::ParticipantVideoChanged {
            video_msi: Some(4828),
            active: true,
            ..
        }
    )));
    assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::ParticipantVideoChanged { participant_id, active: false, .. } if participant_id.contains("p3")
        )));
    assert!(batch.events.iter().any(|e| matches!(
        e,
        MeetingEvent::ParticipantLeft { participant_id } if participant_id.contains("p2")
    )));
    assert!(batch.events.iter().any(|e| matches!(
        e,
        MeetingEvent::ScreenShareStarted { presenter_name, .. } if presenter_name == "Anna Weber"
    )));
    assert!(
        batch
            .events
            .iter()
            .any(|e| matches!(e, MeetingEvent::ScreenShareStopped { .. }))
    );
    assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::ApplicationSharingNegotiated { sdp_answer } if sdp_answer.contains("m=applicationsharing")
        )));
    assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::StateChanged(MeetingState::Denied { reason }) if reason.contains("DeniedByOrganizer")
        )));

    // Also exercise send_is_typing POST against the mock server
    ucwa.send_is_typing(&format!("{origin}/ucwa/messaging/setIsTyping"), &auth)
        .await
        .unwrap();
    let _ = server.await;
    let req_lines = captured_paths.lock().await;
    assert!(
        req_lines[0].contains("/ucwa/events?ack=1&low=5&medium=5&timeout=180"),
        "expected /events long-poll params on initial poll, got: {}",
        req_lines[0]
    );
}

#[test]
fn appends_events_long_poll_params_preserving_query_and_upgrading_timeout() {
    let first = append_events_long_poll_params(
        "https://webext.example.com/ucwa/oauth/v1/applications/1/events?ack=1&key=abc/def==",
        INITIAL_EVENTS_TIMEOUT_SECS,
    );
    // Opaque server key encoding (slashes, `=`) must be preserved verbatim!
    assert_eq!(
        first,
        "https://webext.example.com/ucwa/oauth/v1/applications/1/events?ack=1&key=abc/def==&low=5&medium=5&timeout=180"
    );

    // Subsequent poll upgrades timeout=180 -> timeout=900 without duplicating low/medium/timeout
    let second = append_events_long_poll_params(
        &first.replace("ack=1", "ack=2"),
        STEADY_EVENTS_TIMEOUT_SECS,
    );
    assert_eq!(
        second,
        "https://webext.example.com/ucwa/oauth/v1/applications/1/events?ack=2&key=abc/def==&low=5&medium=5&timeout=900"
    );
}

#[test]
fn builds_and_parses_anon_webticket_soap_and_redacts_auth_debug() {
    let soap = build_anon_webticket_soap(
        "https://webext.example.com/ucwa/v1/applications",
        "sip:alice@example.com;gruu;opaque=app:conf:focus:id:ABCD1234",
        Some("ABCD1234"),
        "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=",
    );
    assert!(soap.contains("urn:component:Microsoft.Rtc.WebAuthentication.2010:user-cwt-1"));
    assert!(soap.contains("http://schemas.xmlsoap.org/ws/2005/02/trust/Issue"));
    assert!(soap.contains("<Address>https://webext.example.com/ucwa/v1/applications</Address>"));
    assert!(
        soap.contains(&B64.encode(b"sip:alice@example.com;gruu;opaque=app:conf:focus:id:ABCD1234"))
    );
    assert!(soap.contains(&B64.encode(b"ABCD1234")));

    // Real WCF envelope with <s:Header> 5-min Timestamp & X.509 BinarySecurityToken MUST NOT
    // confuse Lifetime or RequestedSecurityToken extraction!
    let soap_resp = concat!(
        r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">"#,
        r#"<s:Header><Security><Timestamp><Created>2026-01-01T10:00:00Z</Created><Expires>2026-01-01T10:05:00Z</Expires></Timestamp>"#,
        r#"<wsse:BinarySecurityToken ValueType="X509v3">WRONG_HEADER_CERT</wsse:BinarySecurityToken></Security></s:Header>"#,
        r#"<s:Body><RequestSecurityTokenResponseCollection><RequestSecurityTokenResponse>"#,
        r#"<Lifetime><Created>2026-01-01T10:00:00Z</Created><Expires>2026-01-01T18:00:00Z</Expires></Lifetime>"#,
        "<RequestedSecurityToken><UserToken>CWT=AAEB_\r\nTEST_TICKET</UserToken></RequestedSecurityToken>",
        r#"</RequestSecurityTokenResponse></RequestSecurityTokenResponseCollection></s:Body></s:Envelope>"#
    );
    let (cwt, ttl) = parse_anon_webticket_response(soap_resp).expect("parse UserToken");
    assert_eq!(cwt, "cwt=AAEB_TEST_TICKET");
    assert_eq!(ttl, 28800, "must read 8h Lifetime, not 5m Header Timestamp");

    // Fallback multiline base64 BinarySecurityToken inside RequestedSecurityToken
    let b64_cwt = B64.encode(b"cwt=BST_TICKET_42");
    let wrapped = format!("{}\r\n{}", &b64_cwt[..8], &b64_cwt[8..]);
    let bst_resp = format!(
        "<s:Envelope><s:Body><RequestedSecurityToken><wsse:BinarySecurityToken>{wrapped}</wsse:BinarySecurityToken></RequestedSecurityToken></s:Body></s:Envelope>"
    );
    let (cwt2, ttl2) = parse_anon_webticket_response(&bst_resp).expect("parse BST");
    assert_eq!(cwt2, "cwt=BST_TICKET_42");
    assert_eq!(ttl2, 3600);

    // SOAP Fault must surface faultstring clearly
    let fault_xml = "<s:Envelope><s:Body><s:Fault><faultstring>InvalidConferenceKey</faultstring></s:Fault></s:Body></s:Envelope>";
    let err = parse_anon_webticket_response(fault_xml)
        .unwrap_err()
        .to_string();
    assert!(err.contains("InvalidConferenceKey"), "got {err}");

    assert_eq!(
        derive_ucwa_v1_url(
            Some("https://webext.example.com/ucwa/oauth/v1/applications"),
            "https://webext.example.com/ucwa/oauth/v1/applications",
            "https://meet.example.com",
        ),
        "https://webext.example.com/ucwa/v1/applications"
    );
    assert_eq!(
        derive_ucwa_v1_url(
            Some("http://downgrade.example.com/ucwa/v1/applications"),
            "https://webext.example.com/ucwa/oauth/v1/applications",
            "https://meet.example.com",
        ),
        "https://webext.example.com/ucwa/v1/applications",
        "must refuse https -> http downgrade from ucwa_ext_url"
    );
    assert_eq!(
        derive_webticket_anon_url("https://webext.example.com/ucwa/v1/applications").unwrap(),
        "https://webext.example.com/WebTicket/WebTicketService.svc/Anon"
    );

    // Explicit auth scheme: OAuth Bearer token starting with `cwt=` MUST stay Bearer!
    let oauth_cwt = AnonymousTokenResponse {
        access_token: "cwt=AAEB_OAUTH_BEARER".into(),
        expires_in: 3600,
        token_type: Some("Bearer".into()),
        ms_rtc_identity: None,
    };
    assert_eq!(oauth_cwt.auth().scheme(), UcwaAuthScheme::Bearer);

    // UcwaAuth Debug must never leak credentials
    let dbg_wt = format!("{:?}", UcwaAuth::WebTicket("cwt=SUPER_SECRET".into()));
    let dbg_b = format!("{:?}", UcwaAuth::Bearer("eyJ_SECRET".into()));
    assert!(!dbg_wt.contains("SUPER_SECRET") && dbg_wt.contains("REDACTED"));
    assert!(!dbg_b.contains("eyJ_SECRET") && dbg_b.contains("REDACTED"));
}

#[tokio::test]
async fn real_sfb_typing_participants_and_empty_post_content_length_zero() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");

    let batch_json = serde_json::json!({
        "_links": { "next": { "href": "/ucwa/events?ack=2" } },
        "sender": [{
            "rel": "messaging",
            "events": [
                {
                    "type": "added",
                    "link": { "rel": "participant", "href": "/p/alice", "title": "Alice Real" },
                    "in": { "rel": "typingParticipants" }
                },
                {
                    "type": "deleted",
                    "link": { "rel": "participant", "href": "/p/alice", "title": "Alice Real" },
                    "in": { "rel": "typingParticipants" }
                },
                {
                    "type": "added",
                    "link": { "rel": "participant", "href": "/p/alice", "title": "Alice Real" },
                    "in": { "rel": "messagingParticipants" }
                },
                {
                    "type": "added",
                    "link": { "rel": "participant", "href": "/p/guest1", "title": "Lobby Guest" },
                    "in": { "rel": "lobby" }
                }
            ]
        }]
    })
    .to_string();

    let captured_headers = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let ch = captured_headers.clone();
    let server = tokio::spawn(async move {
        for i in 0..3 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            ch.lock().await.push(req);
            let resp = if i == 0 {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    batch_json.len(),
                    batch_json
                )
            } else {
                "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_string()
            };
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    let ucwa = UcwaClient::new(reqwest::Client::new());
    let auth = UcwaAuth::Bearer("tok".into());
    let batch = ucwa
        .poll_events(
            &origin,
            &format!("{origin}/ucwa/events?ack=1"),
            &auth,
            "Bob",
        )
        .await
        .unwrap();

    // Must emit TypingStatus true + false for typingParticipants, ParticipantJoined(in_lobby=true)
    // for lobby, and ignore messagingParticipants
    assert_eq!(batch.events.len(), 3, "got {:?}", batch.events);
    assert!(matches!(
        &batch.events[0],
        MeetingEvent::TypingStatus { participant_name, is_typing: true } if participant_name == "Alice Real"
    ));
    assert!(matches!(
        &batch.events[1],
        MeetingEvent::TypingStatus { participant_name, is_typing: false } if participant_name == "Alice Real"
    ));
    assert!(matches!(
        &batch.events[2],
        MeetingEvent::ParticipantJoined(p) if p.display_name == "Lobby Guest" && p.in_lobby
    ));

    // Empty POST endpoints must send explicit Content-Length: 0 so IIS never returns 411
    ucwa.send_is_typing(&format!("{origin}/ucwa/setIsTyping"), &auth)
        .await
        .unwrap();
    ucwa.stop_application_sharing(&format!("{origin}/ucwa/stopAs"), &auth)
        .await
        .unwrap();
    let _ = server.await;

    let headers = captured_headers.lock().await;
    assert!(
        headers[1]
            .to_ascii_lowercase()
            .contains("content-length: 0"),
        "setIsTyping missing Content-Length: 0:\n{}",
        headers[1]
    );
    assert!(
        headers[2]
            .to_ascii_lowercase()
            .contains("content-length: 0"),
        "stopApplicationSharing missing Content-Length: 0:\n{}",
        headers[2]
    );
}

#[test]
fn bearer_auth_attaches_internal_namespace_header() {
    let client = reqwest::Client::new();
    let req = UcwaAuth::Bearer("test-token".into())
        .apply(client.get("https://webext.example.com/ucwa/oauth/v1/applications"))
        .build()
        .expect("build bearer request");
    assert_eq!(
        req.headers()
            .get(reqwest::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok()),
        Some("Bearer test-token")
    );
    assert_eq!(
        req.headers()
            .get("X-MS-Namespace")
            .and_then(|v| v.to_str().ok()),
        Some("internal")
    );
}

#[test]
fn decode_data_uri_sdp_preserves_plus_in_srtp_key_from_dotnet_urlencode() {
    // Real RTCASMCU encodes `mediaAnswer` with .NET HttpUtility.UrlEncode:
    // spaces become `+`, literal `+` inside base64 SRTP keys becomes `%2b`.
    let uri = "data:application/sdp,v%3d0%0d%0am%3dvideo+52212+RTP%2fSAVP+122%0d%0aa%3dcrypto%3a1+AES_CM_128_HMAC_SHA1_80+inline%3aabcd%2befgh%2fijk%7c2%5e31%7c1%3a1%0d%0a";
    let decoded = decode_data_uri_sdp(uri).expect("decode RTCASMCU UrlEncode SDP");
    assert!(decoded.contains("m=video 52212 RTP/SAVP 122"));
    assert!(decoded.contains("inline:abcd+efgh/ijk|2^31|1:1"));
}

#[tokio::test]
async fn parse_events_handles_real_sfb_application_sharer_without_spurious_join_stop() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");

    let batch_json = serde_json::json!({
        "_links": { "next": { "href": "/ucwa/events?ack=3" } },
        "sender": [{
            "rel": "conversation",
            "events": [
                {
                    "type": "updated",
                    "link": { "rel": "applicationSharing", "href": "/ucwa/conv/as" },
                    "_embedded": {
                        "applicationSharing": {
                            "state": "Disconnected",
                            "rel": "applicationSharing",
                            "_links": {
                                "addScreenSharing": { "href": "/ucwa/as/addScreenSharing" }
                            }
                        }
                    }
                },
                {
                    "type": "added",
                    "link": {
                        "rel": "applicationSharer",
                        "href": "/ucwa/conv/participants/alice1",
                        "title": "Alice Presenter"
                    },
                    "in": { "rel": "applicationSharing" }
                },
                {
                    "type": "deleted",
                    "link": {
                        "rel": "applicationSharer",
                        "href": "/ucwa/conv/participants/alice1"
                    },
                    "in": { "rel": "applicationSharing" }
                }
            ]
        }]
    })
    .to_string();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            batch_json.len(),
            batch_json
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let ucwa = UcwaClient::new(reqwest::Client::new());
    let batch = ucwa
        .poll_events(
            &origin,
            &format!("{origin}/ucwa/events?ack=1"),
            &UcwaAuth::Bearer("tok".into()),
            "Bob",
        )
        .await
        .unwrap();
    let _ = server.await;

    assert_eq!(
        batch.discovered_add_application_sharing_url.as_deref(),
        Some(format!("{origin}/ucwa/as/addScreenSharing").as_str())
    );
    // Must NOT emit a spurious ScreenShareStopped for the initial state="Disconnected" without presenterName
    assert_eq!(batch.events.len(), 2, "got {:?}", batch.events);
    assert!(matches!(
        &batch.events[0],
        MeetingEvent::ScreenShareStarted { presenter_id, presenter_name }
            if presenter_id == "/ucwa/conv/participants/alice1" && presenter_name == "Alice Presenter"
    ));
    assert!(matches!(
        &batch.events[1],
        MeetingEvent::ScreenShareStopped { presenter_id }
            if presenter_id == "/ucwa/conv/participants/alice1"
    ));
}

#[test]
fn empty_ad_display_name_falls_back_to_sip_address_instead_of_blank_string() {
    let part = parse_participant(
        "/ucwa/conv/participants/org1",
        &serde_json::json!({
            "uri": "sip:organizer@sfb.lab",
            "name": "",
            "role": "Leader"
        }),
    );
    assert_eq!(part.display_name, "organizer@sfb.lab");

    let msg = parse_chat_message(
        &serde_json::json!({
            "direction": "Incoming",
            "_links": {
                "participant": { "href": "/ucwa/conv/participants/org1", "title": "" },
                "plainMessage": { "href": "data:text/plain;charset=utf-8,Hello" }
            }
        }),
        "Conflux Linux",
    )
    .expect("parse chat with empty title");
    assert_eq!(msg.sender_name, "Participant");
    assert_eq!(msg.sender_id, "/ucwa/conv/participants/org1");
    assert_eq!(msg.text, "Hello");
}

#[tokio::test]
async fn parse_events_emits_screen_share_failed_on_rejected_invitation() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");

    let batch_json = serde_json::json!({
        "_links": { "next": { "href": "/ucwa/events?ack=4" } },
        "sender": [{
            "rel": "conversation",
            "events": [
                {
                    "type": "completed",
                    "link": { "rel": "applicationSharingInvitation", "href": "/ucwa/inv/1" },
                    "_embedded": {
                        "applicationSharingInvitation": {
                            "state": "Failed"
                        }
                    }
                },
                {
                    "type": "completed",
                    "link": { "rel": "applicationSharingInvitation", "href": "/ucwa/inv/2" },
                    "_embedded": {
                        "applicationSharingInvitation": {
                            "state": "Failed",
                            "reason": { "code": "Forbidden", "message": "Presenter role required" }
                        }
                    }
                }
            ]
        }]
    })
    .to_string();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            batch_json.len(),
            batch_json
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let ucwa = UcwaClient::new(reqwest::Client::new());
    let batch = ucwa
        .poll_events(
            &origin,
            &format!("{origin}/ucwa/events?ack=3"),
            &UcwaAuth::Bearer("tok".into()),
            "Guest",
        )
        .await
        .unwrap();
    let _ = server.await;

    assert_eq!(batch.events.len(), 2, "got {:?}", batch.events);
    assert!(matches!(
        &batch.events[0],
        MeetingEvent::ScreenShareFailed { reason } if reason.contains("rejected by the server")
    ));
    assert!(matches!(
        &batch.events[1],
        MeetingEvent::ScreenShareFailed { reason } if reason == "Presenter role required"
    ));
}

#[tokio::test]
async fn participant_video_added_without_embedded_marks_active_for_msi_fetch() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");

    let batch_json = serde_json::json!({
        "_links": { "next": { "href": "/ucwa/events?ack=5" } },
        "sender": [{
            "rel": "conversation",
            "events": [
                {
                    "type": "added",
                    "link": { "rel": "participantVideo", "href": "/ucwa/participants/remote-1/video" }
                },
                {
                    "type": "updated",
                    "link": { "rel": "participantVideo", "href": "/ucwa/participants/remote-2/video" },
                    "_embedded": {
                        "participantVideo": { "videoDirection": "ReceiveOnly" }
                    }
                },
                {
                    "type": "deleted",
                    "link": { "rel": "participantVideo", "href": "/ucwa/participants/remote-3/video" }
                }
            ]
        }]
    })
    .to_string();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            batch_json.len(),
            batch_json
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let ucwa = UcwaClient::new(reqwest::Client::new());
    let batch = ucwa
        .poll_events(
            &origin,
            &format!("{origin}/ucwa/events?ack=4"),
            &UcwaAuth::Bearer("tok".into()),
            "Guest",
        )
        .await
        .unwrap();
    let _ = server.await;

    assert_eq!(batch.events.len(), 3, "got {:?}", batch.events);
    assert!(matches!(
        &batch.events[0],
        MeetingEvent::ParticipantVideoChanged {
            participant_id,
            video_msi: None,
            active: true,
            ..
        } if participant_id == "/ucwa/participants/remote-1"
    ));
    assert!(matches!(
        &batch.events[1],
        MeetingEvent::ParticipantVideoChanged {
            participant_id,
            active: false,
            ..
        } if participant_id == "/ucwa/participants/remote-2"
    ));
    assert!(matches!(
        &batch.events[2],
        MeetingEvent::ParticipantVideoChanged {
            participant_id,
            active: false,
            ..
        } if participant_id == "/ucwa/participants/remote-3"
    ));
}
