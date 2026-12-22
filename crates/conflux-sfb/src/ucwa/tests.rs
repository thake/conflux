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
}

#[test]
fn decodes_ucwa_plain_message_data_uri() {
    let uri = "data:text/plain;charset=utf-8,Hello%20from%20SfB%202019%21%201+1%20%F0%9F%9A%80";
    assert_eq!(
        decode_data_uri_text(uri).as_deref(),
        Some("Hello from SfB 2019! 1+1 🚀")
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

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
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
    let batch = ucwa
        .poll_events(
            &origin,
            &format!("{origin}/ucwa/events?ack=1"),
            "tok",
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
    ucwa.send_is_typing(&format!("{origin}/ucwa/messaging/setIsTyping"), "tok")
        .await
        .unwrap();
    let _ = server.await;
}
