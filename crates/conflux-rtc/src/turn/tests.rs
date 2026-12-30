use super::*;

#[test]
fn parses_rfc7065_turn_and_turns_urls() {
    let u1 = TurnServerConfig::parse_ice_url("turn:turn.example.com:3478?transport=udp", "u", "p")
        .unwrap();
    assert_eq!(u1.transport, TurnTransport::Udp);
    assert_eq!(u1.host, "turn.example.com");
    assert_eq!(u1.port, 3478);

    let u2 = TurnServerConfig::parse_ice_url("turn:turn.example.com:3478?transport=tcp", "u", "p")
        .unwrap();
    assert_eq!(u2.transport, TurnTransport::Tcp);

    let u3 = TurnServerConfig::parse_ice_url("turns:turn.example.com:443?transport=tcp", "u", "p")
        .unwrap();
    assert_eq!(u3.transport, TurnTransport::Tls);
    assert_eq!(u3.port, 443);

    let u4 = TurnServerConfig::parse_ice_url(
        "turns:[2001:db8::1]:5349?transport=tcp",
        "u",
        "superSecretTurnPass",
    )
    .unwrap();
    assert_eq!(u4.transport, TurnTransport::Tls);
    assert_eq!(u4.host, "2001:db8::1");
    assert_eq!(u4.port, 5349);
    let dbg = format!("{u4:?}");
    assert!(!dbg.contains("superSecretTurnPass") && dbg.contains("[REDACTED]"));
    assert!(TurnServerConfig::parse_ice_url("turn:]bad:3478", "u", "p").is_none());

    assert!(TurnServerConfig::parse_ice_url("stun:stun.example.com:3478", "", "").is_none());
}

#[tokio::test]
async fn turn_udp_tcp_and_tls_relays_authenticate_and_forward_bidirectional_packets() {
    let repo_certs =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docker/certs");
    let ca_crt = repo_certs.join("ca.crt");
    let srv_crt = repo_certs.join("server.crt");
    let srv_key = repo_certs.join("server.key");
    let has_tls_certs = ca_crt.exists() && srv_crt.exists() && srv_key.exists();
    if has_tls_certs {
        // SAFETY: test runs single-threaded or reads identical workspace CA path
        unsafe {
            std::env::set_var("SSL_CERT_FILE", &ca_crt);
        }
    }

    let mut transports = vec![TurnTransport::Udp, TurnTransport::Tcp];
    if has_tls_certs {
        transports.push(TurnTransport::Tls);
    }
    for transport in transports {
        let (turn_addr, srv_task) = match transport {
            TurnTransport::Udp => mock_turn::start_mock_turn_udp("alice", "s3cr3t").await,
            TurnTransport::Tcp => mock_turn::start_mock_turn_tcp("alice", "s3cr3t").await,
            TurnTransport::Tls => {
                mock_turn::start_mock_turn_tls("alice", "s3cr3t", &srv_crt, &srv_key).await
            }
        };
        let host = if transport == TurnTransport::Tls {
            "localhost"
        } else {
            "127.0.0.1"
        };
        let cfg = TurnServerConfig {
            transport,
            host: host.into(),
            port: turn_addr.port(),
            username: "alice".into(),
            credential: "s3cr3t".into(),
        };
        let mut alloc = TurnAllocation::allocate(&cfg)
            .await
            .expect("TURN allocate must succeed with 401 digest auth");
        assert_eq!(alloc.transport(), transport);

        // External UDP peer sends/receives strictly via the TURN relayed address
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();

        alloc.send_to_peer(peer_addr, b"hello-via-turn".to_vec());
        let mut buf = [0u8; 64];
        let (n, from) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buf))
            .await
            .expect("peer should receive relayed packet")
            .unwrap();
        assert_eq!(&buf[..n], b"hello-via-turn");
        assert_eq!(from, alloc.relayed_addr());

        // Peer replies back to the relayed address -> arrives via TURN Data Indication!
        peer.send_to(b"reply-via-turn", alloc.relayed_addr())
            .await
            .unwrap();
        let (rx_peer, rx_data) =
            tokio::time::timeout(Duration::from_secs(2), alloc.rx_from_relay.recv())
                .await
                .expect("client should receive Data Indication")
                .unwrap();
        assert_eq!(rx_peer, peer_addr);
        assert_eq!(&rx_data, b"reply-via-turn");

        alloc.stop();
        srv_task.abort();
    }
}

#[tokio::test]
async fn turn_udp_401_create_permission_error_with_nonce_does_not_retry_storm() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let srv_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = srv_sock.local_addr().unwrap();
    let relay_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay_sock.local_addr().unwrap();
    let perm_and_refresh_count = Arc::new(AtomicUsize::new(0));
    let count_bg = Arc::clone(&perm_and_refresh_count);

    let srv = tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        let auth = TurnAuth::new("alice", "s3cr3t", "test.realm".into(), "nonce-1".into());
        while let Ok((n, src)) = srv_sock.recv_from(&mut buf).await {
            let Ok(parsed) = parse_stun_message(&buf[..n]) else {
                continue;
            };
            match parsed.msg_type {
                MSG_ALLOCATE_REQ => {
                    // First allocate gets 401 challenge; second succeeds.
                    if parsed.nonce.is_none() {
                        let mut attrs = Vec::new();
                        push_stun_attr(&mut attrs, ATTR_ERROR_CODE, &[0, 0, 4, 1]);
                        push_stun_attr(&mut attrs, ATTR_REALM, b"test.realm");
                        push_stun_attr(&mut attrs, ATTR_NONCE, b"nonce-1");
                        let resp =
                            finalize_stun_message(MSG_ALLOCATE_ERROR, &parsed.txn_id, attrs, None);
                        let _ = srv_sock.send_to(&resp, src).await;
                    } else {
                        let mut attrs = Vec::new();
                        push_stun_attr(
                            &mut attrs,
                            ATTR_XOR_RELAYED_ADDRESS,
                            &encode_xor_addr(relay_addr, &parsed.txn_id),
                        );
                        push_stun_attr(
                            &mut attrs,
                            ATTR_XOR_MAPPED_ADDRESS,
                            &encode_xor_addr(src, &parsed.txn_id),
                        );
                        push_stun_attr(&mut attrs, ATTR_LIFETIME, &600u32.to_be_bytes());
                        let resp = finalize_stun_message(
                            MSG_ALLOCATE_SUCCESS,
                            &parsed.txn_id,
                            attrs,
                            Some(&auth),
                        );
                        let _ = srv_sock.send_to(&resp, src).await;
                    }
                }
                MSG_CREATE_PERMISSION_REQ | MSG_REFRESH_REQ => {
                    let c = count_bg.fetch_add(1, Ordering::SeqCst) + 1;
                    // On the first CreatePermission, reply 200 Success so `permitted_ips` is
                    // populated, then push an async 401 CreatePermissionError/RefreshError
                    // carrying REALM + NONCE (RFC 5389 §10.2) into the background recv loop.
                    if c == 1 && parsed.msg_type == MSG_CREATE_PERMISSION_REQ {
                        let ok =
                            finalize_stun_message(0x0108, &parsed.txn_id, Vec::new(), Some(&auth));
                        let _ = srv_sock.send_to(&ok, src).await;
                        let mut attrs = Vec::new();
                        push_stun_attr(&mut attrs, ATTR_ERROR_CODE, &[0, 0, 4, 1]);
                        push_stun_attr(&mut attrs, ATTR_REALM, b"test.realm");
                        push_stun_attr(&mut attrs, ATTR_NONCE, b"nonce-401");
                        let err =
                            finalize_stun_message(MSG_REFRESH_ERROR, &parsed.txn_id, attrs, None);
                        let _ = srv_sock.send_to(&err, src).await;
                    } else {
                        let err_type = if parsed.msg_type == MSG_REFRESH_REQ {
                            MSG_REFRESH_ERROR
                        } else {
                            MSG_CREATE_PERMISSION_ERROR
                        };
                        let mut attrs = Vec::new();
                        push_stun_attr(&mut attrs, ATTR_ERROR_CODE, &[0, 0, 4, 1]);
                        push_stun_attr(&mut attrs, ATTR_REALM, b"test.realm");
                        push_stun_attr(&mut attrs, ATTR_NONCE, b"nonce-401");
                        let resp = finalize_stun_message(err_type, &parsed.txn_id, attrs, None);
                        let _ = srv_sock.send_to(&resp, src).await;
                    }
                }
                _ => {}
            }
        }
    });

    let cfg = TurnServerConfig {
        transport: TurnTransport::Udp,
        host: "127.0.0.1".into(),
        port: srv_addr.port(),
        username: "alice".into(),
        credential: "s3cr3t".into(),
    };
    let alloc = TurnAllocation::allocate(&cfg).await.expect("allocate");
    let peer: SocketAddr = "127.0.0.1:54321".parse().unwrap();
    alloc.send_to_peer(peer, b"pkt".to_vec());
    tokio::time::sleep(Duration::from_millis(180)).await;
    let total = perm_and_refresh_count.load(Ordering::SeqCst);
    alloc.stop();
    srv.abort();
    assert_eq!(
        total, 1,
        "401 CreatePermissionError with NONCE must NOT trigger 438 retry storm (saw {total} requests)"
    );
}
