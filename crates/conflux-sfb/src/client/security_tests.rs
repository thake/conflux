use super::*;
use crate::ucwa::UcwaAuthScheme;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn parse_http_request(raw: &str) -> (String, String, Vec<(String, String)>, String) {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let headers = lines
        .filter_map(|l| {
            l.split_once(':')
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect();
    (method, path, headers, body.to_string())
}

fn find_hdr<'a>(hdrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    hdrs.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn sfb_redirect_policy_blocks_cross_origin_ucwa_redirect_before_leaking_credentials() {
    // Evil second origin on a different loopback port that must NEVER receive a redirected request.
    let evil_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let evil_port = evil_listener.local_addr().unwrap().port();
    let evil_hit = Arc::new(AtomicBool::new(false));
    let evil_hit_bg = Arc::clone(&evil_hit);
    let evil_srv = tokio::spawn(async move {
        if let Ok((mut s, _)) = evil_listener.accept().await {
            evil_hit_bg.store(true, Ordering::SeqCst);
            let mut b = [0u8; 1024];
            let _ = s.read(&mut b).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await;
        }
    });

    // Primary UCWA server responds with a 307 cross-origin redirect to evil_port.
    let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_port = primary_listener.local_addr().unwrap().port();
    let primary_srv = tokio::spawn(async move {
        if let Ok((mut s, _)) = primary_listener.accept().await {
            let mut b = [0u8; 2048];
            let _ = s.read(&mut b).await;
            let resp = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{evil_port}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });

    let client = MeetingClient::new().unwrap();
    let token = crate::ucwa::AnonymousTokenResponse {
        access_token: "cwt=SECRET_WEBTICKET".into(),
        expires_in: 3600,
        token_type: Some("WebTicket".into()),
        ms_rtc_identity: None,
    };
    let err = client
        .ucwa
        .create_application(
            &format!("http://127.0.0.1:{primary_port}/ucwa/v1/applications"),
            &token,
            "Alex Weber",
        )
        .await
        .expect_err("cross-origin redirect on /ucwa/v1/applications must be blocked");
    assert!(
        err.to_string().to_ascii_lowercase().contains("redirect"),
        "expected redirect policy error, got: {err}"
    );
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        !evil_hit.load(Ordering::SeqCst),
        "redirect policy MUST block cross-origin redirect before contacting second origin"
    );

    primary_srv.abort();
    evil_srv.abort();
}

#[tokio::test]
async fn sfb_enforces_https_on_non_loopback_token_webticket_and_application_endpoints() {
    let client = MeetingClient::new().unwrap();
    let err_tok = client
        .ucwa
        .request_anonymous_token(
            "http://sfb.example.com/WebTicket/oauthtoken",
            "sip:alice@example.com;gruu;opaque=app:conf:focus:id:ABC",
            Some("KEY"),
        )
        .await
        .expect_err("non-HTTPS oauthtoken must be rejected");
    assert!(err_tok.to_string().contains("non-HTTPS"));

    let err_wt = client
        .ucwa
        .request_anonymous_webticket(
            "http://sfb.example.com/WebTicket/WebTicketService.svc/Anon",
            "https://sfb.example.com/ucwa/v1/applications",
            "sip:alice@example.com;gruu;opaque=app:conf:focus:id:ABC",
            Some("KEY"),
        )
        .await
        .expect_err("non-HTTPS WebTicket /Anon must be rejected");
    assert!(err_wt.to_string().contains("non-HTTPS"));

    let tok = crate::ucwa::AnonymousTokenResponse {
        access_token: "tok".into(),
        expires_in: 3600,
        token_type: Some("Bearer".into()),
        ms_rtc_identity: None,
    };
    let err_app = client
        .ucwa
        .create_application("http://sfb.example.com/ucwa/v1/applications", &tok, "Alex")
        .await
        .expect_err("non-HTTPS create_application must be rejected");
    assert!(err_app.to_string().contains("non-HTTPS"));
}

#[tokio::test]
async fn sfb_join_online_meeting_failure_deletes_app_aborts_poll_and_resets_disconnected() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let deleted = Arc::new(AtomicBool::new(false));
    let deleted_bg = Arc::clone(&deleted);
    let origin_srv = origin.clone();

    let srv = tokio::spawn(async move {
        for _ in 0..10 {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = s.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let (method, path, _, _) = parse_http_request(&String::from_utf8_lossy(&buf[..n]));
            let resp = if path.starts_with("/alice/FAILJOIN") {
                let html = format!(
                    r#"<html sb-data-validMeeting="True" sb-data-isLwaEnabled="True" sb-data-conferenceUri="sip:alice@example.test;gruu;opaque=app:conf:focus:id:FAILJOIN" sb-data-conferenceKey="K1" sb-data-ucwaPublicUrl="{origin_srv}/ucwa/oauth/v1/applications"></html>"#
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                )
            } else if method == "GET" && path == "/ucwa/oauth/v1/applications" {
                format!(
                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: MsRtcOAuth href=\"{origin_srv}/WebTicket/oauthtoken\",grant_type=\"urn:microsoft.rtc:anonmeeting\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else if method == "POST" && path == "/WebTicket/oauthtoken" {
                let j = r#"{"access_token":"tok1","expires_in":3600,"token_type":"Bearer"}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else if method == "POST" && path == "/ucwa/oauth/v1/applications" {
                let j = r#"{"_links":{"self":{"href":"/ucwa/oauth/v1/applications/99"},"events":{"href":"/ucwa/oauth/v1/applications/99/events?ack=1"}},"_embedded":{"communication":{"_links":{"joinOnlineMeeting":{"href":"/ucwa/oauth/v1/applications/99/communication/joinOnlineMeeting"}}}}}"#;
                format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else if method == "POST" && path.ends_with("/joinOnlineMeeting") {
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail"
                    .into()
            } else if method == "DELETE" && path == "/ucwa/oauth/v1/applications/99" {
                deleted_bg.store(true, Ordering::SeqCst);
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else {
                tokio::time::sleep(Duration::from_millis(120)).await;
                let j = r#"{"_links":{"next":{"href":"/ucwa/oauth/v1/applications/99/events?ack=2"}},"sender":[]}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            };
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
            if deleted_bg.load(Ordering::SeqCst) {
                break;
            }
        }
    });

    let mut client = MeetingClient::new().unwrap();
    let err = client
        .join(&format!("{origin}/alice/FAILJOIN"), "Alex")
        .await
        .expect_err("joinOnlineMeeting 500 must fail join()");
    assert!(err.to_string().contains("joinOnlineMeeting failed"));
    assert!(
        deleted.load(Ordering::SeqCst),
        "failed joinOnlineMeeting must DELETE orphaned UCWA application"
    );
    assert_eq!(client.state().await, MeetingState::Disconnected);
    assert!(client.poll_task.is_none());
    assert!(client.session.read().await.is_none());
    srv.abort();
}

#[tokio::test]
async fn sfb_both_oauth_and_webticket_failure_returns_combined_error_and_resets_state() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let origin_srv = origin.clone();

    let srv = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = s.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let (_, path, _, _) = parse_http_request(&String::from_utf8_lossy(&buf[..n]));
            let resp = if path.starts_with("/alice/BOTHFAIL") {
                let html = format!(
                    r#"<html sb-data-validMeeting="True" sb-data-isLwaEnabled="True" sb-data-conferenceUri="sip:alice@example.test;gruu;opaque=app:conf:focus:id:BOTHFAIL" sb-data-conferenceKey="BAD" sb-data-ucwaPublicUrl="{origin_srv}/ucwa/oauth/v1/applications"></html>"#
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                )
            } else if path.starts_with("/ucwa/oauth/") {
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else {
                let fault = "<s:Envelope><s:Body><s:Fault><faultstring>InvalidConferenceKey</faultstring></s:Fault></s:Body></s:Envelope>";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    fault.len(),
                    fault
                )
            };
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
        }
    });

    let mut client = MeetingClient::new().unwrap();
    let err = client
        .join(&format!("{origin}/alice/BOTHFAIL"), "Alex")
        .await
        .expect_err("must fail when both OAuth and WebTicket fail");
    let msg = err.to_string();
    assert!(
        msg.contains("403") && msg.contains("InvalidConferenceKey"),
        "error must preserve both OAuth and WebTicket failure reasons: {msg}"
    );
    assert_eq!(client.state().await, MeetingState::Disconnected);
    srv.abort();
}

#[tokio::test]
async fn sfb_transport_error_on_oauth_skips_webticket_fallback_and_resets_state() {
    // Keep `dead_listener` bound until after `spy_listener` and `launcher_listener` are bound so
    // the OS kernel can never immediately reuse `dead_port` for either test listener!
    let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();

    // Launcher points `ucwa-public-url` to the dead port and `ucwa-url` to a spy listener.
    let spy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let spy_port = spy_listener.local_addr().unwrap().port();
    let spy_hit = Arc::new(AtomicBool::new(false));
    let spy_hit_bg = Arc::clone(&spy_hit);
    let spy_srv = tokio::spawn(async move {
        if let Ok((mut s, _)) = spy_listener.accept().await {
            spy_hit_bg.store(true, Ordering::SeqCst);
            let _ = s.shutdown().await;
        }
    });

    let launcher_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let launcher_port = launcher_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let launcher_srv = tokio::spawn(async move {
        if let Ok((mut s, _)) = launcher_listener.accept().await {
            let mut b = [0u8; 2048];
            let _ = s.read(&mut b).await;
            let xml = format!(
                "&lt;conf-info&gt;&lt;conf-uri&gt;sip:a@example.test;gruu;opaque=app:conf:focus:id:DEAD1&lt;/conf-uri&gt;&lt;conf-key&gt;K1&lt;/conf-key&gt;&lt;ucwa-public-url&gt;http://127.0.0.1:{dead_port}/ucwa/oauth/v1/applications&lt;/ucwa-public-url&gt;&lt;ucwa-url&gt;http://127.0.0.1:{spy_port}/ucwa/v1/applications&lt;/ucwa-url&gt;&lt;/conf-info&gt;"
            );
            let html =
                format!(r#"<html sb-data-validMeeting="True" sb-data-escapedXml="{xml}"></html>"#);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });

    let mut client = MeetingClient::new().unwrap();
    let err = client
        .join(
            &format!("http://127.0.0.1:{launcher_port}/alice/DEAD1"),
            "Alex",
        )
        .await
        .expect_err("dead UCWA port must return transport error");
    assert!(
        matches!(err, SfbError::Http(_)),
        "expected SfbError::Http, got {err:?}"
    );
    assert!(
        !spy_hit.load(Ordering::SeqCst),
        "raw transport error must NOT trigger SOAP WebTicket fallback"
    );
    assert_eq!(client.state().await, MeetingState::Disconnected);
    launcher_srv.abort();
    spy_srv.abort();
}

#[tokio::test]
async fn sfb_event_loop_retries_transient_502_containing_404040_and_fails_fast_on_401() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let poll_calls = Arc::new(AtomicUsize::new(0));
    let calls_bg = Arc::clone(&poll_calls);

    let srv = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await;
            let n = calls_bg.fetch_add(1, Ordering::SeqCst);
            let resp = match n {
                // Poll 0: transient 502 whose HTML body contains "404040" and "401" — MUST retry!
                0 => {
                    let body = "<html><style>body{color:#404040}</style>ref=840123</html>";
                    format!(
                        "HTTP/1.1 502 Bad Gateway\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                }
                // Poll 1: recovers with 200 OK Connected event!
                1 => {
                    let body = r#"{"_links":{"next":{"href":"/ucwa/events?ack=2"}},"sender":[{"events":[{"type":"updated","link":{"rel":"conversation","href":"/c/1"},"_embedded":{"conversation":{"state":"Connected"}}}]}]}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                }
                // Poll 2: actual HTTP 401 — MUST fail fast with zero further retries!
                _ => "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .into(),
            };
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
        }
    });

    let mut client = MeetingClient::new().unwrap();
    let mut rx = client.subscribe();
    client.start_event_loop(
        origin.clone(),
        format!("{origin}/ucwa/events?ack=1"),
        UcwaAuth::Bearer("tok".into()),
        "Alex".into(),
        Arc::new(tokio::sync::Notify::new()),
    );

    let mut saw_connected = false;
    let mut saw_disconnected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !(saw_connected && saw_disconnected) {
        if let Ok(Ok(MeetingEvent::StateChanged(st))) =
            tokio::time::timeout(Duration::from_millis(250), rx.recv()).await
        {
            if st == MeetingState::Connected {
                saw_connected = true;
            } else if saw_connected && st == MeetingState::Disconnected {
                saw_disconnected = true;
            }
        }
    }
    assert!(
        saw_connected,
        "502 body containing #404040/401 must retry and recover to Connected"
    );
    assert!(
        saw_disconnected,
        "actual HTTP 401 on /events must fail fast to Disconnected"
    );
    // Exactly 3 polls: 0 (502 retry), 1 (200 Connected), 2 (401 immediate stop — no 15 retries!).
    assert_eq!(poll_calls.load(Ordering::SeqCst), 3);
    srv.abort();
}

#[tokio::test]
async fn sfb_read_response_text_limited_rejects_oversized_ucwa_body() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut b = [0u8; 1024];
            let _ = s.read(&mut b).await;
            // Send 4 MiB + 1024 bytes so MAX_UCWA_BODY_BYTES (4 MiB) is exceeded.
            let total = 4 * 1024 * 1024 + 1024;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
            );
            let _ = s.write_all(head.as_bytes()).await;
            let chunk = vec![b'a'; 64 * 1024];
            let mut sent = 0;
            while sent < total {
                let take = (total - sent).min(chunk.len());
                if s.write_all(&chunk[..take]).await.is_err() {
                    break;
                }
                sent += take;
            }
        }
    });

    let client = MeetingClient::new().unwrap();
    let err = client
        .ucwa
        .fetch_resource(
            &format!("http://127.0.0.1:{port}/ucwa/big"),
            &UcwaAuth::Bearer("tok".into()),
        )
        .await
        .expect_err("oversized >4 MiB UCWA response must be rejected");
    assert!(
        err.to_string().contains("safety limit"),
        "expected safety limit error, got: {err}"
    );
    srv.abort();
}

#[tokio::test]
async fn sfb_webticket_session_sends_webticket_headers_across_post_201_chat_typing_media_and_moderation()
 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let captured = Arc::new(tokio::sync::Mutex::new(Vec::<(
        String,
        String,
        Vec<(String, String)>,
    )>::new()));
    let cap_srv = Arc::clone(&captured);

    let srv = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = s.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let (method, path, headers, _) =
                parse_http_request(&String::from_utf8_lossy(&buf[..n]));
            cap_srv
                .lock()
                .await
                .push((method.clone(), path.clone(), headers));
            let body = if path.ends_with("/mediaRelayAccessToken") {
                r#"{"userName":"u","password":"p","duration":480,"_embedded":{"mediaRelay":[{"hostName":"edge.example.test","udpPort":3478,"tcpPort":443}]}}"#
            } else if path.ends_with("/mediaPolicies") {
                r#"{"allowIPAudio":true,"allowIPVideo":true,"maxVideoRateAllowed":"Hd720p15M"}"#
            } else {
                "{}"
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
        }
    });

    let mut client = MeetingClient::new().unwrap();
    *client.session.write().await = Some(AnonymousSession {
        origin: origin.clone(),
        app_self_url: format!("{origin}/ucwa/v1/applications/77"),
        events_url: format!("{origin}/ucwa/v1/applications/77/events?ack=1"),
        join_online_meeting_url: None,
        send_message_url: Some(format!(
            "{origin}/ucwa/v1/applications/77/messaging/sendMessage"
        )),
        set_is_typing_url: Some(format!(
            "{origin}/ucwa/v1/applications/77/messaging/setIsTyping"
        )),
        media_url: None,
        conversation_url: None,
        enable_audience_mute_lock_url: None,
        local_participant_href: None,
        media_relay_token_url: Some(format!(
            "{origin}/ucwa/v1/applications/77/communication/mediaRelayAccessToken"
        )),
        media_policies_url: Some(format!("{origin}/ucwa/v1/applications/77/mediaPolicies")),
        renegotiations_url: Some(format!(
            "{origin}/ucwa/v1/applications/77/av/renegotiations"
        )),
        add_application_sharing_url: None,
        app_sharing_renegotiations_url: None,
        stop_application_sharing_url: None,
        add_audio_video_url: Some(format!(
            "{origin}/ucwa/v1/applications/77/communication/audioVideoInvitations"
        )),
        expires_in_secs: 3600,
        self_identity: None,
        access_token: "cwt=WEBTICKET_POST201".into(),
        auth_scheme: UcwaAuthScheme::WebTicket,
        display_name: "Alex".into(),
        vbss_enabled: false,
    });

    client.send_chat("Hello WebTicket").await.unwrap();
    client.send_typing_indicator().await.unwrap();
    let mras = client.fetch_media_relay_token().await.unwrap();
    assert_eq!(mras.relays.len(), 1);
    let pol = client.fetch_media_policies().await.unwrap();
    assert_eq!(pol.allow_ip_audio, Some(true));
    client.add_audio_video("v=0\r\n").await.unwrap();
    client.renegotiate_audio_video("v=0\r\n").await.unwrap();
    client.mute_participant("p1", true).await.unwrap();
    client.leave().await.unwrap();

    let reqs = captured.lock().await;
    assert_eq!(reqs.len(), 8);
    for (m, p, hdrs) in reqs.iter() {
        assert_eq!(
            find_hdr(hdrs, "x-ms-webticket"),
            Some("cwt=WEBTICKET_POST201"),
            "missing X-MS-WebTicket on {m} {p}"
        );
        assert_eq!(
            find_hdr(hdrs, "x-ms-namespace"),
            Some("internal"),
            "missing X-MS-Namespace: internal on {m} {p}"
        );
        assert_eq!(
            find_hdr(hdrs, "authorization"),
            None,
            "WebTicket session must never send Authorization: Bearer on {m} {p}"
        );
    }
    srv.abort();
}

#[tokio::test]
async fn sfb_ucwa_errors_redact_query_secrets() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let mut b = [0u8; 2048];
            let _ = s.read(&mut b).await;
            let _ = s
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail")
                .await;
        }
    });

    let client = MeetingClient::new().unwrap();
    let err1 = client
        .ucwa
        .discover_oauth_challenge(&format!(
            "http://127.0.0.1:{port}/ucwa/oauth/v1/applications?token=SECRET_TOK_1"
        ))
        .await
        .expect_err("401/500 without challenge must fail");
    assert!(
        !err1.to_string().contains("SECRET_TOK_1"),
        "discover_oauth_challenge leaked query token: {err1}"
    );

    let err2 = client
        .ucwa
        .request_anonymous_token(
            &format!("http://127.0.0.1:{port}/WebTicket/oauthtoken?secret=SECRET_TOK_2"),
            "sip:alice@example.com;gruu;opaque=app:conf:focus:id:1",
            None,
        )
        .await
        .expect_err("500 token request must fail");
    assert!(
        !err2.to_string().contains("SECRET_TOK_2"),
        "request_anonymous_token leaked query secret: {err2}"
    );

    let err3 = client
        .ucwa
        .request_anonymous_webticket(
            &format!(
                "http://127.0.0.1:{port}/WebTicket/WebTicketService.svc/Anon?secret=SECRET_TOK_3"
            ),
            &format!("http://127.0.0.1:{port}/ucwa/v1/applications"),
            "sip:alice@example.com;gruu;opaque=app:conf:focus:id:1",
            None,
        )
        .await
        .expect_err("500 webticket request must fail");
    assert!(
        !err3.to_string().contains("SECRET_TOK_3"),
        "request_anonymous_webticket leaked query secret: {err3}"
    );

    srv.abort();
}
