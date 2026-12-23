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
        display_name: "Organizer".into(),
    });

    let handle = client.moderation_handle();
    handle.mute_participant("p1", true).await.unwrap();
    handle.mute_participant("p1", false).await.unwrap();
    handle.mute_all().await.unwrap();
    handle.admit_lobby_guest("g2", true).await.unwrap();
    handle.admit_lobby_guest("g3", false).await.unwrap();
    handle.eject_participant("p4").await.unwrap();
    handle.promote_participant("p5").await.unwrap();

    let paths = seen_paths.lock().await.clone();
    assert_eq!(paths.len(), 7);
    assert!(paths.iter().any(|p| p.contains("participants/p1/mute ")));
    assert!(paths.iter().any(|p| p.contains("participants/p1/unmute ")));
    assert!(paths.iter().any(|p| p.contains("conversations/muteAll ")));
    assert!(paths.iter().any(|p| p.contains("participants/g2/accept ")));
    assert!(paths.iter().any(|p| p.contains("participants/g3/reject ")));
    assert!(paths.iter().any(|p| p.contains("participants/p4/eject ")));
    assert!(paths.iter().any(|p| p.contains("participants/p5/promote ")));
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
        for _ in 0..8 {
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
                let j = r#"{"access_token":"tok1","expires_in":3600,"token_type":"Bearer"}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else if method == "POST" && path == "/ucwa/oauth/v1/applications" {
                let j = r#"{"_links":{"self":{"href":"/ucwa/oauth/v1/applications/1"},"events":{"href":"/ucwa/oauth/v1/applications/1/events?ack=0"}},"_embedded":{"communication":{"_links":{"joinOnlineMeeting":{"href":"/ucwa/oauth/v1/applications/1/communication/joinOnlineMeeting"}}}}}"#;
                format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    j.len(),
                    j
                )
            } else if method == "DELETE" {
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else {
                let j = r#"{"_links":{"next":{"href":"/ucwa/oauth/v1/applications/1/events?ack=1"}},"sender":[]}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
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
        assert_eq!(
            find_hdr(hdrs, "x-ms-namespace"),
            None,
            "fabricated X-MS-Namespace must not be sent on {m} {p}"
        );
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
    assert!(
        app_req.3.contains(r#""userAgent":"LyncWebApp/"#),
        "got {}",
        app_req.3
    );
    assert!(app_req.3.contains(r#""endpointId":"#));
    assert!(app_req.3.contains(r#""culture":"en-US""#));
    assert!(!app_req.3.contains("SkypeForBusinessLinux"));
    assert!(!app_req.3.to_ascii_lowercase().contains("conflux"));
}
