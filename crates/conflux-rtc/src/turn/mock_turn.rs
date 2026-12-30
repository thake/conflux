use super::*;
use tokio::net::TcpListener;

const MSG_CREATE_PERMISSION_SUCCESS: u16 = 0x0108;
const MSG_REFRESH_SUCCESS: u16 = 0x0104;

fn verify_message_integrity(raw: &[u8], auth: &TurnAuth) -> bool {
    if raw.len() < 44 {
        return false;
    }
    let msg_len = u16::from_be_bytes([raw[2], raw[3]]) as usize;
    let end = (20 + msg_len).min(raw.len());
    let mut pos = 20;
    while pos + 4 <= end {
        let at = u16::from_be_bytes([raw[pos], raw[pos + 1]]);
        let al = u16::from_be_bytes([raw[pos + 2], raw[pos + 3]]) as usize;
        if at == ATTR_MESSAGE_INTEGRITY && al == 20 && pos + 24 <= end {
            let mut check = raw[..pos].to_vec();
            let adj_len = (pos - 20 + 24) as u16;
            check[2..4].copy_from_slice(&adj_len.to_be_bytes());
            let mut mac = HmacSha1::new_from_slice(&auth.key).unwrap();
            mac.update(&check);
            return mac.verify_slice(&raw[pos + 4..pos + 24]).is_ok();
        }
        pos += 4 + ((al + 3) & !3);
    }
    false
}

fn build_401_error(txn_id: &[u8; 12], realm: &str, nonce: &str) -> Vec<u8> {
    let mut attrs = Vec::new();
    // ERROR-CODE 401 Unauthorized
    push_stun_attr(
        &mut attrs,
        ATTR_ERROR_CODE,
        &[0, 0, 4, 1, b'U', b'n', b'a', b'u', b't', b'h'],
    );
    push_stun_attr(&mut attrs, ATTR_REALM, realm.as_bytes());
    push_stun_attr(&mut attrs, ATTR_NONCE, nonce.as_bytes());
    finalize_stun_message(MSG_ALLOCATE_ERROR, txn_id, attrs, None)
}

fn build_allocate_success(
    txn_id: &[u8; 12],
    relayed: SocketAddr,
    mapped: SocketAddr,
    auth: &TurnAuth,
) -> Vec<u8> {
    let mut attrs = Vec::new();
    push_stun_attr(
        &mut attrs,
        ATTR_XOR_RELAYED_ADDRESS,
        &encode_xor_addr(relayed, txn_id),
    );
    push_stun_attr(
        &mut attrs,
        ATTR_XOR_MAPPED_ADDRESS,
        &encode_xor_addr(mapped, txn_id),
    );
    push_stun_attr(&mut attrs, ATTR_LIFETIME, &600u32.to_be_bytes());
    finalize_stun_message(MSG_ALLOCATE_SUCCESS, txn_id, attrs, Some(auth))
}

fn build_data_indication(peer: SocketAddr, data: &[u8]) -> Vec<u8> {
    let txn = gen_txn_id(99);
    let mut attrs = Vec::with_capacity(32 + data.len());
    push_stun_attr(
        &mut attrs,
        ATTR_XOR_PEER_ADDRESS,
        &encode_xor_addr(peer, &txn),
    );
    push_stun_attr(&mut attrs, ATTR_DATA, data);
    finalize_stun_message(MSG_DATA_INDICATION, &txn, attrs, None)
}

/// Starts a real RFC 5766 local UDP TURN relay server enforcing 401 digest auth & permissions.
pub async fn start_mock_turn_udp(
    username: &str,
    password: &str,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let ctrl_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = ctrl_sock.local_addr().unwrap();
    let relay_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relayed_addr = relay_sock.local_addr().unwrap();
    let realm = "conflux.test".to_string();
    let nonce = "test-nonce-12345".to_string();
    let expected_auth = TurnAuth::new(username, password, realm.clone(), nonce.clone());

    let task = tokio::spawn(async move {
        let mut ctrl_buf = vec![0u8; 2048];
        let mut relay_buf = vec![0u8; 2048];
        let mut client_addr: Option<SocketAddr> = None;
        loop {
            tokio::select! {
                Ok((n, src)) = ctrl_sock.recv_from(&mut ctrl_buf) => {
                    let Ok(parsed) = parse_stun_message(&ctrl_buf[..n]) else {
                        continue;
                    };
                    match parsed.msg_type {
                        MSG_ALLOCATE_REQ => {
                            if !verify_message_integrity(&ctrl_buf[..n], &expected_auth) {
                                let err = build_401_error(&parsed.txn_id, &realm, &nonce);
                                let _ = ctrl_sock.send_to(&err, src).await;
                            } else {
                                client_addr = Some(src);
                                let ok = build_allocate_success(&parsed.txn_id, relayed_addr, src, &expected_auth);
                                let _ = ctrl_sock.send_to(&ok, src).await;
                            }
                        }
                        MSG_CREATE_PERMISSION_REQ => {
                            let ok = finalize_stun_message(MSG_CREATE_PERMISSION_SUCCESS, &parsed.txn_id, Vec::new(), Some(&expected_auth));
                            let _ = ctrl_sock.send_to(&ok, src).await;
                        }
                        MSG_REFRESH_REQ => {
                            let mut attrs = Vec::new();
                            push_stun_attr(&mut attrs, ATTR_LIFETIME, &600u32.to_be_bytes());
                            let ok = finalize_stun_message(MSG_REFRESH_SUCCESS, &parsed.txn_id, attrs, Some(&expected_auth));
                            let _ = ctrl_sock.send_to(&ok, src).await;
                        }
                        MSG_SEND_INDICATION => {
                            if let (Some(peer), Some(data)) = (parsed.xor_peer_addr, parsed.data) {
                                let _ = relay_sock.send_to(&data, peer).await;
                            }
                        }
                        _ => {}
                    }
                }
                Ok((n, peer)) = relay_sock.recv_from(&mut relay_buf) => {
                    if let Some(caddr) = client_addr {
                        let ind = build_data_indication(peer, &relay_buf[..n]);
                        let _ = ctrl_sock.send_to(&ind, caddr).await;
                    }
                }
            }
        }
    });
    (addr, task)
}

async fn run_turn_stream_session<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    peer_src: SocketAddr,
    expected_auth: TurnAuth,
    realm: String,
    nonce: String,
) {
    let relay_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relayed_addr = relay_sock.local_addr().unwrap();
    let mut relay_buf = vec![0u8; 2048];
    let (mut reader, mut writer) = tokio::io::split(&mut stream);
    loop {
        tokio::select! {
            frame_res = read_turn_stream_frame(&mut reader) => {
                let Ok(frame) = frame_res else {
                    break;
                };
                let Ok(parsed) = parse_stun_message(&frame) else {
                    continue;
                };
                match parsed.msg_type {
                    MSG_ALLOCATE_REQ => {
                        if !verify_message_integrity(&frame, &expected_auth) {
                            let err = build_401_error(&parsed.txn_id, &realm, &nonce);
                            let _ = writer.write_all(&err).await;
                        } else {
                            let ok = build_allocate_success(&parsed.txn_id, relayed_addr, peer_src, &expected_auth);
                            let _ = writer.write_all(&ok).await;
                        }
                    }
                    MSG_CREATE_PERMISSION_REQ => {
                        let ok = finalize_stun_message(MSG_CREATE_PERMISSION_SUCCESS, &parsed.txn_id, Vec::new(), Some(&expected_auth));
                        let _ = writer.write_all(&ok).await;
                    }
                    MSG_REFRESH_REQ => {
                        let lt = parsed.lifetime.unwrap_or(600);
                        let mut attrs = Vec::new();
                        push_stun_attr(&mut attrs, ATTR_LIFETIME, &lt.to_be_bytes());
                        let ok = finalize_stun_message(MSG_REFRESH_SUCCESS, &parsed.txn_id, attrs, Some(&expected_auth));
                        let _ = writer.write_all(&ok).await;
                        if lt == 0 {
                            break;
                        }
                    }
                    MSG_SEND_INDICATION => {
                        if let (Some(peer), Some(data)) = (parsed.xor_peer_addr, parsed.data) {
                            let _ = relay_sock.send_to(&data, peer).await;
                        }
                    }
                    _ => {}
                }
            }
            Ok((n, peer)) = relay_sock.recv_from(&mut relay_buf) => {
                let ind = build_data_indication(peer, &relay_buf[..n]);
                if writer.write_all(&ind).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// Starts a real RFC 5766 local TCP TURN relay server (simulating corporate firewall TCP traversal).
pub async fn start_mock_turn_tcp(
    username: &str,
    password: &str,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let realm = "conflux.test".to_string();
    let nonce = "tcp-nonce-67890".to_string();
    let expected_auth = TurnAuth::new(username, password, realm.clone(), nonce.clone());

    let task = tokio::spawn(async move {
        while let Ok((stream, peer_src)) = listener.accept().await {
            let auth_c = expected_auth.clone();
            let realm_c = realm.clone();
            let nonce_c = nonce.clone();
            tokio::spawn(async move {
                run_turn_stream_session(stream, peer_src, auth_c, realm_c, nonce_c).await;
            });
        }
    });
    (addr, task)
}

/// Starts a real RFC 5766 / RFC 7065 `turns:` TLS-over-TCP TURN relay server using the given
/// server certificate PEM and private key PEM (for corporate firewall TLS-443 traversal tests).
pub async fn start_mock_turn_tls(
    username: &str,
    password: &str,
    cert_pem_path: &std::path::Path,
    key_pem_path: &std::path::Path,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    use rustls::pki_types::pem::PemObject;
    let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
        rustls::pki_types::CertificateDer::pem_file_iter(cert_pem_path)
            .expect("read TURN TLS cert PEM")
            .map(|c| c.expect("valid cert DER"))
            .collect();
    let key = rustls::pki_types::PrivateKeyDer::from_pem_file(key_pem_path)
        .expect("read TURN TLS private key PEM");
    #[allow(deprecated)]
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
    let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("rustls default versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("valid TURN TLS cert+key");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let realm = "conflux.test".to_string();
    let nonce = "tls-nonce-44300".to_string();
    let expected_auth = TurnAuth::new(username, password, realm.clone(), nonce.clone());

    let task = tokio::spawn(async move {
        while let Ok((tcp, peer_src)) = listener.accept().await {
            let acc = acceptor.clone();
            let auth_c = expected_auth.clone();
            let realm_c = realm.clone();
            let nonce_c = nonce.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acc.accept(tcp).await {
                    run_turn_stream_session(tls, peer_src, auth_c, realm_c, nonce_c).await;
                }
            });
        }
    });
    (addr, task)
}
