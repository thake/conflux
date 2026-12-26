use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn organizer_moderation_handle_posts_expected_ucwa_actions() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen_paths = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let seen_bg = Arc::clone(&seen_paths);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let seen = Arc::clone(&seen_bg);
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if let Some(first) = req.lines().next() {
                    seen.lock().await.push(first.to_string());
                }
                let resp =
                    "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = MeetingClient::new().unwrap();
    *client.session.write().await = Some(AnonymousSession {
        origin: format!("http://127.0.0.1:{port}"),
        app_self_url: format!("http://127.0.0.1:{port}/ucwa/oauth/v1/applications/1"),
        events_url: format!("http://127.0.0.1:{port}/ucwa/events"),
        join_online_meeting_url: None,
        send_message_url: None,
        set_is_typing_url: None,
        media_url: None,
        conversation_url: None,
        enable_audience_mute_lock_url: None,
        local_participant_href: None,
        media_relay_token_url: None,
        media_policies_url: None,
        renegotiations_url: None,
        add_application_sharing_url: None,
        app_sharing_renegotiations_url: None,
        stop_application_sharing_url: None,
        add_audio_video_url: None,
        expires_in_secs: 3600,
        self_identity: None,
        access_token: "test-bearer".into(),
        auth_scheme: crate::ucwa::UcwaAuthScheme::Bearer,
        display_name: "Organizer".into(),
        vbss_enabled: false,
    });

    let handle = client.moderation_handle();
    handle.mute_participant("p1", true).await.unwrap();
    handle.mute_participant("p1", false).await.unwrap();
    handle.mute_all().await.unwrap();
    handle.admit_lobby_guest("g2", true).await.unwrap();
    handle.admit_lobby_guest("g3", false).await.unwrap();
    handle.eject_participant("p4").await.unwrap();
    handle.promote_participant("p5").await.unwrap();
    // Root-relative participant href must resolve cleanly against origin (no double prefix!)
    handle
        .mute_participant("/ucwa/oauth/v1/applications/1/participants/rel9", true)
        .await
        .unwrap();
    // Cross-origin participant href MUST be rejected (prevents SSRF + credential exfiltration!)
    assert!(
        handle
            .mute_participant("https://evil.example.test/steal", true)
            .await
            .is_err()
    );

    let paths = seen_paths.lock().await.clone();
    assert_eq!(paths.len(), 8);
    assert!(
        paths
            .iter()
            .any(|p| p.contains("participants/p1/audio/mute ")),
        "real SfB Server SE mutes participantAudio via .../audio/mute, got {paths:?}"
    );
    assert!(
        paths
            .iter()
            .any(|p| p.contains("participants/p1/audio/unmute ")),
        "real SfB Server SE unmutes participantAudio via .../audio/unmute, got {paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.contains("enableAudienceMuteLock ")),
        "real SfB Server SE mutes audience via enableAudienceMuteLock, got {paths:?}"
    );
    assert!(paths.iter().any(|p| p.contains("participants/g2/admit ")));
    assert!(paths.iter().any(|p| p.contains("participants/g3/reject ")));
    assert!(paths.iter().any(|p| p.contains("participants/p4/eject ")));
    assert!(paths.iter().any(|p| p.contains("participants/p5/promote ")));
    assert!(
        paths
            .iter()
            .any(|p| p
                .starts_with("POST /ucwa/oauth/v1/applications/1/participants/rel9/audio/mute ")),
        "root-relative participant href must resolve to .../audio/mute, got {paths:?}"
    );
    server.abort();
}

#[tokio::test]
async fn sfb_client_aligns_launcher_and_ucwa_headers_caches_probe_and_avoids_brand_leaks() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let captured = Arc::new(tokio::sync::Mutex::new(Vec::<(
        String,
        String,
        Vec<(String, String)>,
        String,
    )>::new()));
    let cap_srv = Arc::clone(&captured);
    let origin_srv = origin.clone();

    let srv = tokio::spawn(async move {
        let mut event_poll_num = 0_u32;
        for _ in 0..12 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
            let mut lines = head.lines();
            let first = lines.next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let headers: Vec<(String, String)> = lines
                .filter_map(|l| {
                    l.split_once(':')
                        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                })
                .collect();
            cap_srv.lock().await.push((
                method.clone(),
                path.clone(),
                headers.clone(),
                body.to_string(),
            ));

            let resp = if path.starts_with("/alice/MOCK1") {
                let html = format!(
                    r#"<html sb-data-validMeeting="True" sb-data-isLwaEnabled="True" sb-data-conferenceUri="sip:alice@example.test;gruu;opaque=app:conf:focus:id:MOCK1" sb-data-conferenceKey="KEY1" sb-data-ucwaPublicUrl="{origin_srv}/ucwa/oauth/v1/applications"></html>"#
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
                // Real SfB 2019 returns OAuth Bearer tokens whose value ALSO starts with `cwt=`!
                let j = r#"{"access_token":"cwt=OAUTH_BEARER_1","expires_in":3600,"token_type":"Bearer"}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else if method == "POST" && path == "/ucwa/oauth/v1/applications" {
                let j = r#"{"_links":{"self":{"href":"/ucwa/oauth/v1/applications/1"},"events":{"href":"/ucwa/oauth/v1/applications/1/events?ack=1&key=evk1"}},"_embedded":{"communication":{"_links":{"joinOnlineMeeting":{"href":"/ucwa/oauth/v1/applications/1/communication/joinOnlineMeeting"}}}}}"#;
                format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else if method == "DELETE" {
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else if path.contains("/events") {
                event_poll_num += 1;
                if event_poll_num >= 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                }
                let next_ack = event_poll_num + 1;
                let j = format!(
                    r#"{{"_links":{{"next":{{"href":"/ucwa/oauth/v1/applications/1/events?ack={next_ack}&key=evk1"}}}},"sender":[]}}"#
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else {
                let j = r#"{}"#;
                format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            };
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
            if method == "DELETE" {
                break;
            }
        }
    });

    let url = format!("{origin}/alice/MOCK1");
    let mut client = MeetingClient::new().unwrap();
    let report = client.probe(&url).await.expect("probe");
    assert!(report.launcher.valid_meeting);
    client.join(&url, "Alex Weber").await.expect("join");
    // Wait briefly so both initial (timeout=180) and steady-state (timeout=900) /events polls fire.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let count = captured
            .lock()
            .await
            .iter()
            .filter(|(_, p, _, _)| p.contains("/events"))
            .count();
        if count >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    client.leave().await.expect("leave");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), srv).await;

    let reqs = captured.lock().await;
    let launcher_hits = reqs
        .iter()
        .filter(|(_, p, _, _)| p.starts_with("/alice/MOCK1"))
        .count();
    let challenge_hits = reqs
        .iter()
        .filter(|(m, p, _, _)| m == "GET" && p == "/ucwa/oauth/v1/applications")
        .count();
    assert_eq!(
        launcher_hits, 1,
        "probe + join must not double-fetch Join Launcher"
    );
    assert_eq!(
        challenge_hits, 1,
        "probe + join must not double-fetch OAuth 401 challenge"
    );

    let launcher_req = reqs
        .iter()
        .find(|(_, p, _, _)| p.starts_with("/alice/MOCK1"))
        .unwrap();
    fn find_hdr<'a>(hdrs: &'a [(String, String)], k: &str) -> Option<&'a str> {
        hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    assert!(
        find_hdr(&launcher_req.2, "accept")
            .unwrap_or("")
            .starts_with("text/html,")
    );
    assert_eq!(
        find_hdr(&launcher_req.2, "sec-fetch-mode"),
        Some("navigate")
    );
    assert_eq!(
        find_hdr(&launcher_req.2, "sec-ch-ua-platform"),
        Some("\"Windows\"")
    );

    for (m, p, hdrs, _) in reqs
        .iter()
        .filter(|(_, p, _, _)| !p.starts_with("/alice/MOCK1"))
    {
        assert_eq!(
            find_hdr(hdrs, "user-agent"),
            Some(crate::launcher::WINDOWS_BROWSER_UA),
            "missing User-Agent on {m} {p}"
        );
        assert_eq!(
            find_hdr(hdrs, "accept"),
            Some("application/json"),
            "missing Accept: application/json on {m} {p}"
        );
        if find_hdr(hdrs, "authorization").is_some() {
            assert_eq!(
                find_hdr(hdrs, "x-ms-namespace"),
                Some("internal"),
                "X-MS-Namespace: internal is required on authenticated SfB 2019/SE UCWA {m} {p} to unlock VbSS addScreenSharing"
            );
        } else {
            assert_eq!(
                find_hdr(hdrs, "x-ms-namespace"),
                None,
                "X-MS-Namespace should not be sent on unauthenticated discovery {m} {p}"
            );
        }
        assert_eq!(
            find_hdr(hdrs, "x-ms-origin"),
            None,
            "X-Ms-Origin must NOT be sent on direct UCWA {m} {p} (triggers SfB 2019 403 CrossDomainAuthorizationList)"
        );
        assert_eq!(
            find_hdr(hdrs, "origin"),
            None,
            "Origin must NOT be sent on direct UCWA {m} {p}"
        );
        assert_eq!(
            find_hdr(hdrs, "sec-fetch-mode"),
            None,
            "Sec-Fetch-* browser CORS headers must not be mixed onto direct UCWA {m} {p}"
        );
    }

    let app_req = reqs
        .iter()
        .find(|(m, p, _, _)| m == "POST" && p == "/ucwa/oauth/v1/applications")
        .unwrap();
    assert_eq!(
        find_hdr(&app_req.2, "authorization"),
        Some("Bearer cwt=OAUTH_BEARER_1"),
        "OAuth Bearer token starting with cwt= must still use Authorization: Bearer!"
    );
    assert_eq!(
        find_hdr(&app_req.2, "x-ms-webticket"),
        None,
        "OAuth Bearer flow must never send X-MS-WebTicket"
    );
    assert!(
        app_req.3.contains(r#""userAgent":"LyncWebApp/"#),
        "got {}",
        app_req.3
    );
    assert!(app_req.3.contains(r#""endpointId":"#));
    assert!(app_req.3.contains(r#""culture":"en-US""#));
    assert!(!app_req.3.contains("SkypeForBusinessLinux"));
    assert!(!app_req.3.to_ascii_lowercase().contains("conflux"));

    // Verify /events long-poll query parameters: low=5&medium=5&timeout=180 on poll #1 -> timeout=900 on poll #2
    let event_paths: Vec<&str> = reqs
        .iter()
        .filter(|(m, p, _, _)| m == "GET" && p.contains("/events"))
        .map(|(_, p, _, _)| p.as_str())
        .collect();
    assert!(
        event_paths.len() >= 2,
        "expected >= 2 event polls, got {event_paths:?}"
    );
    assert_eq!(
        event_paths[0],
        "/ucwa/oauth/v1/applications/1/events?ack=1&key=evk1&low=5&medium=5&timeout=180"
    );
    assert_eq!(
        event_paths[1],
        "/ucwa/oauth/v1/applications/1/events?ack=2&key=evk1&low=5&medium=5&timeout=900"
    );
}

#[tokio::test]
async fn sfb_client_falls_back_to_soap_webticket_ucwa_v1_when_oauth_is_blocked_with_403() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let captured = Arc::new(tokio::sync::Mutex::new(Vec::<(
        String,
        String,
        Vec<(String, String)>,
        String,
    )>::new()));
    let cap_srv = Arc::clone(&captured);
    let origin_srv = origin.clone();

    let srv = tokio::spawn(async move {
        for _ in 0..12 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
            let mut lines = head.lines();
            let first = lines.next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let headers: Vec<(String, String)> = lines
                .filter_map(|l| {
                    l.split_once(':')
                        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                })
                .collect();
            cap_srv.lock().await.push((
                method.clone(),
                path.clone(),
                headers.clone(),
                body.to_string(),
            ));

            let resp = if path.starts_with("/alice/HARDENED1") {
                let escaped_xml = format!(
                    "&lt;conf-info&gt;&lt;conf-uri&gt;sip:alice@example.test;gruu;opaque=app:conf:focus:id:HARDENED1&lt;/conf-uri&gt;&lt;conf-key&gt;HARDKEY1&lt;/conf-key&gt;&lt;ucwa-url&gt;{origin_srv}/ucwa/v1/applications&lt;/ucwa-url&gt;&lt;ucwa-public-url&gt;{origin_srv}/ucwa/oauth/v1/applications&lt;/ucwa-public-url&gt;&lt;/conf-info&gt;"
                );
                let html = format!(
                    r#"<html sb-data-validMeeting="True" sb-data-isLwaEnabled="True" sb-data-escapedXml="{escaped_xml}"></html>"#
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                )
            } else if path.starts_with("/ucwa/oauth/") {
                // Hardened reverse proxy blocks `/ucwa/oauth/*` externally with 403 Forbidden.
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else if method == "POST" && path == "/WebTicket/WebTicketService.svc/Anon" {
                let soap_resp = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><RequestSecurityTokenResponseCollection><RequestSecurityTokenResponse><RequestedSecurityToken><UserToken>cwt=FALLBACK_TICKET_99</UserToken></RequestedSecurityToken></RequestSecurityTokenResponse></RequestSecurityTokenResponseCollection></s:Body></s:Envelope>"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    soap_resp.len(),
                    soap_resp
                )
            } else if method == "POST" && path == "/ucwa/v1/applications" {
                let j = r#"{"_links":{"self":{"href":"/ucwa/v1/applications/77"},"events":{"href":"/ucwa/v1/applications/77/events?ack=1&key=wtk1"}},"_embedded":{"communication":{"_links":{"joinOnlineMeeting":{"href":"/ucwa/v1/applications/77/communication/joinOnlineMeeting"}}}}}"#;
                format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else if method == "DELETE" {
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else if path.contains("/events") {
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                let j = r#"{"_links":{"next":{"href":"/ucwa/v1/applications/77/events?ack=2&key=wtk1"}},"sender":[]}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else {
                let j = r#"{}"#;
                format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            };
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
            if method == "DELETE" {
                break;
            }
        }
    });

    let url = format!("{origin}/alice/HARDENED1");
    let mut client = MeetingClient::new().unwrap();
    // Probe first (hits 403 on /ucwa/oauth/v1/applications) — join() must NOT double-hit 403!
    let probe = client.probe(&url).await.expect("probe");
    assert!(probe.oauth_challenge.is_none());
    let sess = client
        .join(&url, "Alex Weber")
        .await
        .expect("WebTicket fallback join must succeed when /ucwa/oauth/* returns 403");
    assert_eq!(sess.access_token, "cwt=FALLBACK_TICKET_99");
    assert_eq!(sess.auth_scheme, crate::ucwa::UcwaAuthScheme::WebTicket);
    assert!(sess.app_self_url.ends_with("/ucwa/v1/applications/77"));
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    client.leave().await.expect("leave");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), srv).await;

    fn find_hdr<'a>(hdrs: &'a [(String, String)], k: &str) -> Option<&'a str> {
        hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    let reqs = captured.lock().await;
    let oauth_hits = reqs
        .iter()
        .filter(|(m, p, _, _)| m == "GET" && p == "/ucwa/oauth/v1/applications")
        .count();
    assert_eq!(
        oauth_hits, 1,
        "probe() + join() must NOT double-hit blocked /ucwa/oauth/v1/applications"
    );
    let wt_req = reqs
        .iter()
        .find(|(m, p, _, _)| m == "POST" && p == "/WebTicket/WebTicketService.svc/Anon")
        .expect("must invoke SOAP /WebTicket/WebTicketService.svc/Anon on OAuth 403");
    assert_eq!(
        find_hdr(&wt_req.2, "soapaction"),
        Some("\"http://docs.oasis-open.org/ws-sx/ws-trust/200512/RST/Issue\"")
    );
    assert_eq!(
        find_hdr(&wt_req.2, "content-type"),
        Some("text/xml; charset=utf-8")
    );
    assert!(
        wt_req
            .3
            .contains("urn:component:Microsoft.Rtc.WebAuthentication.2010:user-cwt-1")
    );

    // Every /ucwa/v1/* call must carry X-MS-WebTicket + X-MS-Namespace: internal and NO Bearer auth
    let v1_reqs: Vec<_> = reqs
        .iter()
        .filter(|(_, p, _, _)| p.starts_with("/ucwa/v1/"))
        .collect();
    assert!(
        v1_reqs.len() >= 3,
        "expected POST app, joinOnlineMeeting, events, DELETE on /ucwa/v1/*"
    );
    for (m, p, hdrs, _) in &v1_reqs {
        assert_eq!(
            find_hdr(hdrs, "x-ms-webticket"),
            Some("cwt=FALLBACK_TICKET_99"),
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
            "WebTicket mode must not send Authorization: Bearer on {m} {p}"
        );
    }
    assert!(
        v1_reqs
            .iter()
            .any(|(m, p, _, _)| m == "GET" && p.contains("low=5&medium=5&timeout=180")),
        "WebTicket /ucwa/v1 events must also send long-poll query parameters"
    );
    assert!(
        v1_reqs
            .iter()
            .any(|(m, p, _, _)| m == "DELETE" && p == "/ucwa/v1/applications/77"),
        "leave() must cleanly DELETE /ucwa/v1 application"
    );
}

#[tokio::test]
async fn sfb_discovers_conversation_mute_lock_and_emits_local_audio_muted_from_participant_audio() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let seen_posts = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let seen_bg = Arc::clone(&seen_posts);

    let srv = tokio::spawn(async move {
        let mut poll = 0u32;
        for _ in 0..8 {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("").to_string();
            let resp = if first.starts_with("POST ") {
                seen_bg.lock().await.push(first);
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else {
                poll += 1;
                let body = if poll == 1 {
                    serde_json::json!({
                        "_links": { "next": { "href": "/ucwa/events?ack=2" } },
                        "sender": [{
                            "events": [
                                {
                                    "type": "updated",
                                    "link": { "rel": "conversation", "href": "/ucwa/oauth/v1/applications/1/communication/conversations/conv42" },
                                    "_embedded": {
                                        "conversation": {
                                            "state": "Connected",
                                            "_links": {
                                                "self": { "href": "/ucwa/oauth/v1/applications/1/communication/conversations/conv42" },
                                                "enableAudienceMuteLock": { "href": "/ucwa/oauth/v1/applications/1/communication/conversations/conv42/enableAudienceMuteLock" },
                                                "localParticipant": { "href": "/ucwa/oauth/v1/applications/1/communication/conversations/conv42/participants/me1" }
                                            }
                                        }
                                    }
                                },
                                {
                                    "type": "updated",
                                    "link": { "rel": "participantAudio", "href": "/ucwa/oauth/v1/applications/1/communication/conversations/conv42/participants/me1/audio" },
                                    "_embedded": {
                                        "participantAudio": {
                                            "audioMuted": true,
                                            "_links": {
                                                "participant": { "href": "/ucwa/oauth/v1/applications/1/communication/conversations/conv42/participants/me1" }
                                            }
                                        }
                                    }
                                }
                            ]
                        }]
                    })
                    .to_string()
                } else {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    r#"{"_links":{"next":{"href":"/ucwa/events?ack=3"}},"sender":[]}"#.to_string()
                };
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            };
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
        }
    });

    let mut client = MeetingClient::new().unwrap();
    *client.session.write().await = Some(AnonymousSession {
        origin: origin.clone(),
        app_self_url: format!("{origin}/ucwa/oauth/v1/applications/1"),
        events_url: format!("{origin}/ucwa/events?ack=1"),
        join_online_meeting_url: None,
        send_message_url: None,
        set_is_typing_url: None,
        media_url: None,
        conversation_url: None,
        enable_audience_mute_lock_url: None,
        local_participant_href: None,
        media_relay_token_url: None,
        media_policies_url: None,
        renegotiations_url: None,
        add_application_sharing_url: None,
        app_sharing_renegotiations_url: None,
        stop_application_sharing_url: None,
        add_audio_video_url: None,
        expires_in_secs: 3600,
        self_identity: None,
        access_token: "tok".into(),
        auth_scheme: crate::ucwa::UcwaAuthScheme::Bearer,
        display_name: "Guest".into(),
        vbss_enabled: false,
    });
    let mut rx = client.subscribe();
    client.start_event_loop(
        origin.clone(),
        format!("{origin}/ucwa/events?ack=1"),
        crate::ucwa::UcwaAuth::Bearer("tok".into()),
        "Guest".into(),
        Arc::new(tokio::sync::Notify::new()),
    );

    let mut saw_local_muted = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(MeetingEvent::LocalAudioMuted(true))) =
            tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
        {
            saw_local_muted = true;
            break;
        }
    }
    assert!(
        saw_local_muted,
        "participantAudio audioMuted=true for localParticipant must emit LocalAudioMuted(true)"
    );

    client.mute_all().await.unwrap();
    // Passing a participantAudio href ending in /audio must NOT produce /audio/audio/mute
    client
        .mute_participant(
            "/ucwa/oauth/v1/applications/1/communication/conversations/conv42/participants/p7/audio",
            true,
        )
        .await
        .unwrap();

    let posts = seen_posts.lock().await.clone();
    assert!(
        posts.iter().any(|p| p.starts_with(
            "POST /ucwa/oauth/v1/applications/1/communication/conversations/conv42/enableAudienceMuteLock "
        )),
        "mute_all must use discovered conversation enableAudienceMuteLock href, got {posts:?}"
    );
    assert!(
        posts.iter().any(|p| p.starts_with(
            "POST /ucwa/oauth/v1/applications/1/communication/conversations/conv42/participants/p7/audio/mute "
        )),
        "mute_participant must normalize /audio suffix without doubling, got {posts:?}"
    );
    srv.abort();
}

#[tokio::test]
async fn sfb_participant_audio_ignores_name_collision_and_prunes_departed_pending_video_fetches() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let fetched_video_paths = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let fetched_bg = Arc::clone(&fetched_video_paths);

    let srv = tokio::spawn(async move {
        let mut poll = 0u32;
        for _ in 0..16 {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("").to_string();
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let body = if path.contains("/events") {
                poll += 1;
                if poll == 1 {
                    serde_json::json!({
                        "_links": { "next": { "href": "/ucwa/events?ack=2" } },
                        "sender": [{
                            "events": [
                                {
                                    "type": "updated",
                                    "link": { "rel": "conversation", "href": "/ucwa/conv/1" },
                                    "_embedded": {
                                        "conversation": {
                                            "state": "Connected",
                                            "_links": {
                                                "self": { "href": "/ucwa/conv/1" },
                                                "localParticipant": { "href": "/ucwa/conv/1/participants/me1" }
                                            }
                                        }
                                    }
                                },
                                {
                                    "type": "added",
                                    "link": { "rel": "participant", "href": "/ucwa/conv/1/participants/other2", "title": "Guest" },
                                    "in": { "rel": "attendees" }
                                },
                                {
                                    "type": "updated",
                                    "link": { "rel": "participantAudio", "href": "/ucwa/conv/1/participants/other2/audio" },
                                    "_embedded": {
                                        "participantAudio": {
                                            "audioMuted": true,
                                            "_links": {
                                                "participant": { "href": "/ucwa/conv/1/participants/other2" }
                                            }
                                        }
                                    }
                                },
                                {
                                    "type": "added",
                                    "link": { "rel": "participantVideo", "href": "/ucwa/conv/1/participants/departed9/video" },
                                    "_embedded": {
                                        "participantVideo": {
                                            "videoDirection": "SendReceive",
                                            "_links": {
                                                "participant": { "href": "/ucwa/conv/1/participants/departed9" }
                                            }
                                        }
                                    }
                                },
                                {
                                    "type": "deleted",
                                    "link": { "rel": "participant", "href": "/ucwa/conv/1/participants/departed9" },
                                    "in": { "rel": "participants" }
                                }
                            ]
                        }]
                    })
                    .to_string()
                } else if poll == 2 {
                    // Now AV becomes ready; departed9 must NOT trigger a deferred GET /video!
                    serde_json::json!({
                        "_links": { "next": { "href": "/ucwa/events?ack=3" } },
                        "sender": [{
                            "events": [{
                                "type": "updated",
                                "link": { "rel": "audioVideo", "href": "/ucwa/conv/1/av" },
                                "_embedded": {
                                    "audioVideo": {
                                        "state": "Connected",
                                        "_links": {
                                            "audioVideoSession": { "href": "/ucwa/conv/1/av/session" }
                                        }
                                    }
                                }
                            }]
                        }]
                    })
                    .to_string()
                } else {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    r#"{"_links":{"next":{"href":"/ucwa/events?ack=4"}},"sender":[]}"#.to_string()
                }
            } else if path == "/ucwa/conv/1/av/session" {
                r#"{"state":"Connected","_links":{"renegotiations":{"href":"/ucwa/conv/1/av/reneg"}}}"#.to_string()
            } else {
                if path.ends_with("/video") {
                    fetched_bg.lock().await.push(path);
                }
                "{}".to_string()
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
        app_self_url: format!("{origin}/ucwa/app/1"),
        events_url: format!("{origin}/ucwa/events?ack=1"),
        join_online_meeting_url: None,
        send_message_url: None,
        set_is_typing_url: None,
        media_url: None,
        conversation_url: None,
        enable_audience_mute_lock_url: None,
        local_participant_href: None,
        media_relay_token_url: None,
        media_policies_url: None,
        renegotiations_url: None,
        add_application_sharing_url: None,
        app_sharing_renegotiations_url: None,
        stop_application_sharing_url: None,
        add_audio_video_url: None,
        expires_in_secs: 3600,
        self_identity: None,
        access_token: "tok".into(),
        auth_scheme: crate::ucwa::UcwaAuthScheme::Bearer,
        display_name: "Guest".into(),
        vbss_enabled: false,
    });
    let mut rx = client.subscribe();
    client.start_event_loop(
        origin.clone(),
        format!("{origin}/ucwa/events?ack=1"),
        crate::ucwa::UcwaAuth::Bearer("tok".into()),
        "Guest".into(),
        Arc::new(tokio::sync::Notify::new()),
    );

    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    let mut false_local_mute = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, MeetingEvent::LocalAudioMuted(_)) {
            false_local_mute = true;
        }
    }
    let video_fetches = fetched_video_paths.lock().await.clone();
    srv.abort();

    assert!(
        !false_local_mute,
        "muting another participant named 'Guest' must NOT emit LocalAudioMuted when localParticipant href differs"
    );
    assert!(
        video_fetches.is_empty(),
        "departed participant must be pruned from pending_video_fetches before AV activates, got: {video_fetches:?}"
    );
}
