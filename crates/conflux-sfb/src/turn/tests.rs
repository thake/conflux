use super::*;
use tokio::net::TcpListener;

#[test]
fn stun_message_integrity_and_xor_address_roundtrip() {
    let tx = [7u8; 12];
    let peer: SocketAddr = "203.0.113.42:50004".parse().unwrap();
    let encoded = encode_xor_address(peer);
    assert_eq!(decode_xor_address(&encoded), Some(peer));

    let key = turn_long_term_key("user", "communicationsserver", "secret");
    let pkt = build_stun_message(
        MSG_ALLOCATE_REQUEST,
        tx,
        &[(ATTR_XOR_RELAYED_ADDRESS, encoded)],
        Some((&key, false)),
    );
    let parsed = parse_stun_message(&pkt).unwrap();
    assert_eq!(parsed.msg_type, MSG_ALLOCATE_REQUEST);
    assert_eq!(extract_relayed_addr(&parsed).unwrap(), peer);
    assert!(
        parsed
            .attrs
            .iter()
            .any(|(t, _)| *t == ATTR_MESSAGE_INTEGRITY)
    );
    assert!(parsed.attrs.iter().any(|(t, _)| *t == ATTR_FINGERPRINT));
}

#[tokio::test]
async fn allocate_turn_pseudo_tls_succeeds_against_local_mock() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let (rt, _) = read_tls_record(&mut sock).await.unwrap();
        assert_eq!(rt, 0x16); // ClientHello
        // Send minimal ServerHello record
        sock.write_all(&[0x16, 0x03, 0x01, 0x00, 0x04, 0x0E, 0x00, 0x00, 0x00])
            .await
            .unwrap();

        let (rt1, b1) = read_ms_turn_tcp_frame(&mut sock).await.unwrap();
        assert_eq!(rt1, 0x02);
        let req1 = parse_ms_turn_message(&b1).unwrap();
        let mut tx1 = [0u8; 16];
        tx1[4..16].copy_from_slice(&req1.tx_id);
        let resp1 = build_ms_turn_message(
            MSG_ALLOCATE_ERROR,
            tx1,
            &[
                (ATTR_ERROR_CODE, vec![0, 0, 4, 1]),
                (ATTR_REALM, b"communicationsserver".to_vec()),
                (ATTR_NONCE, b"nonce-ptls".to_vec()),
            ],
            None,
        );
        write_ms_turn_tcp_frame(&mut sock, 0x02, &resp1)
            .await
            .unwrap();

        let (rt2, b2) = read_ms_turn_tcp_frame(&mut sock).await.unwrap();
        assert_eq!(rt2, 0x02);
        let req2 = parse_ms_turn_message(&b2).unwrap();
        assert!(req2.attrs.iter().any(|(t, _)| *t == ATTR_MESSAGE_INTEGRITY));
        let mut tx2 = [0u8; 16];
        tx2[4..16].copy_from_slice(&req2.tx_id);
        let relayed: SocketAddr = "198.51.100.44:50443".parse().unwrap();
        let resp2 = build_ms_turn_message(
            MSG_ALLOCATE_SUCCESS,
            tx2,
            &[(ATTR_XOR_RELAYED_ADDRESS, encode_xor_address(relayed))],
            None,
        );
        write_ms_turn_tcp_frame(&mut sock, 0x02, &resp2)
            .await
            .unwrap();
    });

    let alloc = allocate_turn_pseudo_tls(&addr.to_string(), "guest", "pass")
        .await
        .unwrap();
    assert_eq!(alloc.transport, TurnTransport::PseudoTlsTcp);
    assert_eq!(alloc.relayed_addr, "198.51.100.44:50443".parse().unwrap());
    server.await.unwrap();
}

#[tokio::test]
async fn allocate_turn_udp_and_bridge_forwards_srtp_packets() {
    let server_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_addr = server_sock.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        let (n1, src1) = server_sock.recv_from(&mut buf).await.unwrap();
        let req1 = parse_stun_message(&buf[..n1]).unwrap();
        let err_attr = vec![0, 0, 4, 1, b'U', b'n', b'a', b'u', b't', b'h'];
        let resp1 = build_stun_message(
            MSG_ALLOCATE_ERROR,
            req1.tx_id,
            &[
                (ATTR_ERROR_CODE, err_attr),
                (ATTR_REALM, b"communicationsserver".to_vec()),
                (ATTR_NONCE, b"nonce-123".to_vec()),
            ],
            None,
        );
        server_sock.send_to(&resp1, src1).await.unwrap();

        let (n2, src2) = server_sock.recv_from(&mut buf).await.unwrap();
        let req2 = parse_stun_message(&buf[..n2]).unwrap();
        assert!(req2.attrs.iter().any(|(t, _)| *t == ATTR_MESSAGE_INTEGRITY));
        let relayed: SocketAddr = "198.51.100.10:55000".parse().unwrap();
        let key = turn_long_term_key("guest", "communicationsserver", "pass");
        let resp2 = build_stun_message(
            MSG_ALLOCATE_SUCCESS,
            req2.tx_id,
            &[(ATTR_XOR_RELAYED_ADDRESS, encode_xor_address(relayed))],
            Some((&key, false)),
        );
        server_sock.send_to(&resp2, src2).await.unwrap();

        let (n3, src3) = server_sock.recv_from(&mut buf).await.unwrap();
        let send_ind = parse_stun_message(&buf[..n3]).unwrap();
        assert_eq!(send_ind.msg_type, MSG_SEND_INDICATION);
        let data_ind =
            build_stun_message(MSG_DATA_INDICATION, send_ind.tx_id, &send_ind.attrs, None);
        server_sock.send_to(&data_ind, src3).await.unwrap();
    });

    let alloc = allocate_turn_udp(&server_addr.to_string(), "guest", "pass")
        .await
        .unwrap();
    assert_eq!(alloc.relayed_addr, "198.51.100.10:55000".parse().unwrap());
    assert_eq!(alloc.to_relay_candidate().cand_type, "relay");

    let gst_rx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gst_rx_addr = gst_rx.local_addr().unwrap();
    let peer: SocketAddr = "203.0.113.9:50000".parse().unwrap();
    let bridge = spawn_turn_udp_bridge(alloc, peer, gst_rx_addr)
        .await
        .unwrap();

    let gst_tx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    gst_tx
        .send_to(b"mock-srtp-frame", bridge.local_gst_addr)
        .await
        .unwrap();

    let mut recv_buf = [0u8; 64];
    let (rn, _) = tokio::time::timeout(Duration::from_secs(2), gst_rx.recv_from(&mut recv_buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&recv_buf[..rn], b"mock-srtp-frame");

    bridge.stop();
    server_task.await.unwrap();
}
