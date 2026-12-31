//! Portable proxy-aware TCP and WebSocket connector honoring standard `HTTPS_PROXY`,
//! `HTTP_PROXY`, `ALL_PROXY`, and `NO_PROXY` environment variables (HTTP `CONNECT` over
//! plaintext `http://` or TLS `https://` proxies with optional Basic auth, SOCKS5 / SOCKS5h
//! with optional RFC 1929 auth, IPv4/IPv6 CIDR `NO_PROXY` rules, and IPv6-literal proxy hosts)
//! plus bounded connection timeouts.

#[cfg(feature = "net-proxy")]
use std::io;
use std::net::IpAddr;
use std::time::Duration;

/// Default bounded TCP/TLS/WebSocket connect timeout (prevents ~127s Linux SYN hangs on
/// packet-dropping corporate firewalls or blackholed IPv6 routes).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Checks whether `target_ip` falls inside an IPv4 or IPv6 CIDR range (`addr/prefix_len`).
fn ip_in_cidr(target_ip: IpAddr, cidr: &str) -> bool {
    let Some((net_str, prefix_str)) = cidr.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix_str.trim().parse::<u32>() else {
        return false;
    };
    let Ok(net_ip) = net_str.trim().trim_matches(['[', ']']).parse::<IpAddr>() else {
        return false;
    };
    match (target_ip, net_ip) {
        (IpAddr::V4(t), IpAddr::V4(n)) if prefix <= 32 => {
            let mask = if prefix == 0 {
                0u32
            } else {
                !0u32 << (32 - prefix)
            };
            (u32::from(t) & mask) == (u32::from(n) & mask)
        }
        (IpAddr::V6(t), IpAddr::V6(n)) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0u128
            } else {
                !0u128 << (128 - prefix)
            };
            (u128::from(t) & mask) == (u128::from(n) & mask)
        }
        _ => false,
    }
}

/// Checks whether `host` matches the `NO_PROXY` / `no_proxy` bypass list (including IPv4/IPv6
/// CIDR ranges such as `10.0.0.0/8`, `192.168.0.0/16`, `fd00::/8`, wildcards, and `:port`).
pub fn is_no_proxy_match(host: &str, port: u16, no_proxy_raw: &str) -> bool {
    let target_host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if crate::is_loopback_host(&target_host) {
        return true;
    }
    let parsed_target_ip = target_host.parse::<IpAddr>().ok();
    for raw_entry in no_proxy_raw.split(',') {
        let entry = raw_entry.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        if entry.contains('/') {
            if let Some(ip) = parsed_target_ip
                && ip_in_cidr(ip, entry)
            {
                return true;
            }
            continue;
        }
        // Optional `:port` suffix (ignoring IPv6 literals inside `[...]`)
        let (entry_host, entry_port) = if let Some(rest) = entry.strip_prefix('[') {
            if let Some((ip, tail)) = rest.split_once(']') {
                let p = tail.strip_prefix(':').and_then(|s| s.parse::<u16>().ok());
                (ip, p)
            } else {
                (entry, None)
            }
        } else if entry.matches(':').count() == 1 {
            if let Some((h, p_str)) = entry.rsplit_once(':')
                && let Ok(p) = p_str.parse::<u16>()
            {
                (h, Some(p))
            } else {
                (entry, None)
            }
        } else {
            (entry, None)
        };
        if let Some(ep) = entry_port
            && ep != port
        {
            continue;
        }
        let pattern = entry_host
            .trim()
            .trim_start_matches("*.")
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if pattern.is_empty() {
            continue;
        }
        if target_host == pattern || target_host.ends_with(&format!(".{pattern}")) {
            return true;
        }
    }
    false
}

/// Resolves the active proxy URL from standard environment variables for the target `scheme`
/// (`"https"`, `"wss"`, `"turns"`, `"http"`, `"ws"`, `"turn"`), honoring `NO_PROXY` / `no_proxy`.
pub fn resolve_proxy_url(scheme: &str, host: &str, port: u16) -> Option<url::Url> {
    let no_proxy = std::env::var("NO_PROXY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("no_proxy")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default();
    if is_no_proxy_match(host, port, &no_proxy) {
        return None;
    }
    let keys: &[&str] = match scheme {
        "http" | "ws" => &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"],
        _ => &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"],
    };
    for key in keys {
        if let Ok(raw) = std::env::var(key) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = if trimmed.contains("://") {
                trimmed.to_string()
            } else {
                format!("http://{trimmed}")
            };
            if let Ok(parsed) = url::Url::parse(&normalized)
                && parsed.host_str().is_some()
            {
                return Some(parsed);
            }
        }
    }
    None
}

/// A connected transport stream returned by [`connect_tcp_with_proxy`]: either a direct/tunneled
/// plaintext [`tokio::net::TcpStream`] (`http://` or `socks5://` proxy, or direct) or a
/// TLS-wrapped stream (`https://` proxy).
#[cfg(feature = "net-proxy")]
#[derive(Debug)]
pub enum ProxyStream {
    Plain(tokio::net::TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>),
}

#[cfg(feature = "net-proxy")]
impl ProxyStream {
    pub fn peer_addr(&self) -> io::Result<std::net::SocketAddr> {
        match self {
            Self::Plain(s) => s.peer_addr(),
            Self::Tls(s) => s.get_ref().0.peer_addr(),
        }
    }

    pub fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        match self {
            Self::Plain(s) => s.local_addr(),
            Self::Tls(s) => s.get_ref().0.local_addr(),
        }
    }

    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.set_nodelay(nodelay),
            Self::Tls(s) => s.get_ref().0.set_nodelay(nodelay),
        }
    }
}

#[cfg(feature = "net-proxy")]
impl tokio::io::AsyncRead for ProxyStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => std::pin::Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

#[cfg(feature = "net-proxy")]
impl tokio::io::AsyncWrite for ProxyStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => std::pin::Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => std::pin::Pin::new(s).poll_flush(cx),
            Self::Tls(s) => std::pin::Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => std::pin::Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

#[cfg(feature = "net-proxy")]
fn build_proxy_tls_config() -> rustls::ClientConfig {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = root_store.add(cert);
    }
    #[allow(deprecated)]
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| std::sync::Arc::new(rustls::crypto::ring::default_provider()));
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("rustls default versions")
        .with_root_certificates(root_store)
        .with_no_client_auth()
}

/// Connects a TCP stream to `(host, port)`, transparently tunneling via HTTP `CONNECT` (over
/// plaintext `http://` or TLS `https://` proxies) or SOCKS5/SOCKS5h if configured in environment
/// proxy variables, bounded by `timeout`.
#[cfg(feature = "net-proxy")]
pub async fn connect_tcp_with_proxy(
    scheme: &str,
    host: &str,
    port: u16,
    timeout: Duration,
) -> io::Result<ProxyStream> {
    let clean_host = host.trim().trim_matches(['[', ']']).to_string();
    let proxy = resolve_proxy_url(scheme, &clean_host, port);
    tokio::time::timeout(timeout, async move {
        match proxy {
            None => {
                let s = tokio::net::TcpStream::connect((clean_host.as_str(), port)).await?;
                let _ = s.set_nodelay(true);
                Ok(ProxyStream::Plain(s))
            }
            Some(proxy_url) => match proxy_url.scheme() {
                "socks5" | "socks5h" => {
                    let s = connect_via_socks5(&proxy_url, &clean_host, port).await?;
                    let _ = s.set_nodelay(true);
                    Ok(ProxyStream::Plain(s))
                }
                "http" => {
                    let proxy_host = clean_proxy_host(&proxy_url)?;
                    let proxy_port = proxy_url.port_or_known_default().unwrap_or(8080);
                    let mut s =
                        tokio::net::TcpStream::connect((proxy_host.as_str(), proxy_port)).await?;
                    let _ = s.set_nodelay(true);
                    perform_http_connect(&mut s, &proxy_url, &clean_host, port).await?;
                    Ok(ProxyStream::Plain(s))
                }
                "https" => {
                    let proxy_host = clean_proxy_host(&proxy_url)?;
                    let proxy_port = proxy_url.port_or_known_default().unwrap_or(443);
                    let tcp =
                        tokio::net::TcpStream::connect((proxy_host.as_str(), proxy_port)).await?;
                    let _ = tcp.set_nodelay(true);
                    let tls_cfg = build_proxy_tls_config();
                    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(tls_cfg));
                    let server_name =
                        rustls::pki_types::ServerName::try_from(proxy_host).map_err(|e| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("invalid HTTPS proxy SNI: {e}"),
                            )
                        })?;
                    let mut tls = connector.connect(server_name, tcp).await?;
                    perform_http_connect(&mut tls, &proxy_url, &clean_host, port).await?;
                    Ok(ProxyStream::Tls(Box::new(tls)))
                }
                other => Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("unsupported proxy scheme '{other}'"),
                )),
            },
        }
    })
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("TCP connect timeout ({host}:{port})"),
        )
    })?
}

#[cfg(feature = "net-proxy")]
fn clean_proxy_host(proxy_url: &url::Url) -> io::Result<String> {
    let raw = proxy_url
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "proxy URL missing host"))?;
    Ok(raw.trim().trim_matches(['[', ']']).to_string())
}

#[cfg(feature = "net-proxy")]
async fn perform_http_connect<S>(
    stream: &mut S,
    proxy_url: &url::Url,
    target_host: &str,
    target_port: u16,
) -> io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use base64::Engine as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let authority = if target_host.contains(':') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    let mut req = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if !proxy_url.username().is_empty() || proxy_url.password().is_some() {
        let user = percent_decode(proxy_url.username());
        let pass = percent_decode(proxy_url.password().unwrap_or(""));
        let b64 = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        req.push_str(&format!("Proxy-Authorization: Basic {b64}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;

    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while buf.len() < 16_384 {
        let n = stream.read(&mut byte).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "proxy closed connection during HTTP CONNECT",
            ));
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if !buf.ends_with(b"\r\n\r\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "HTTP CONNECT proxy response headers exceeded 16 KiB limit",
        ));
    }
    let header_str = String::from_utf8_lossy(&buf);
    let status_line = header_str.lines().next().unwrap_or("");
    let ok = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code));
    if !ok {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("HTTP CONNECT proxy rejected tunnel: {status_line}"),
        ));
    }
    Ok(())
}

#[cfg(feature = "net-proxy")]
async fn connect_via_socks5(
    proxy_url: &url::Url,
    target_host: &str,
    target_port: u16,
) -> io::Result<tokio::net::TcpStream> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let proxy_host = clean_proxy_host(proxy_url)?;
    let proxy_port = proxy_url.port().unwrap_or(1080);
    let mut stream = tokio::net::TcpStream::connect((proxy_host.as_str(), proxy_port)).await?;

    let has_auth = !proxy_url.username().is_empty() || proxy_url.password().is_some();
    if has_auth {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02]).await?;
    } else {
        stream.write_all(&[0x05, 0x01, 0x00]).await?;
    }
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting).await?;
    if greeting[0] != 0x05 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid SOCKS5 server version",
        ));
    }
    match greeting[1] {
        0x00 => {}
        0x02 => {
            let user = percent_decode(proxy_url.username());
            let pass = percent_decode(proxy_url.password().unwrap_or(""));
            if user.len() > 255 || pass.len() > 255 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SOCKS5 credentials exceed 255 bytes",
                ));
            }
            let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
            auth.push(0x01);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user.as_bytes());
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass.as_bytes());
            stream.write_all(&auth).await?;
            let mut auth_resp = [0u8; 2];
            stream.read_exact(&mut auth_resp).await?;
            if auth_resp[1] != 0x00 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "SOCKS5 username/password authentication failed",
                ));
            }
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("SOCKS5 proxy selected unsupported auth method 0x{other:02x}"),
            ));
        }
    }

    let mut req = Vec::with_capacity(10 + target_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]); // VER=5, CMD=CONNECT, RSV=0
    if let Ok(ip) = target_host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else {
        if target_host.len() > 255 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SOCKS5 target hostname exceeds 255 bytes",
            ));
        }
        req.push(0x03);
        req.push(target_host.len() as u8);
        req.extend_from_slice(target_host.as_bytes());
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&req).await?;

    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr).await?;
    if hdr[0] != 0x05 || hdr[1] != 0x00 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("SOCKS5 CONNECT failed with reply code 0x{:02x}", hdr[1]),
        ));
    }
    match hdr[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip).await?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut skip = vec![0u8; usize::from(len[0]) + 2];
            stream.read_exact(&mut skip).await?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip).await?;
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid SOCKS5 address type in reply",
            ));
        }
    }
    Ok(stream)
}

#[cfg(feature = "net-proxy")]
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Connects a WebSocket client stream honoring `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY`
/// (including `https://` TLS proxies, `http://` CONNECT proxies, and `socks5://`/`socks5h://`)
/// and enforcing a bounded `timeout` over TCP dial, proxy tunnel, TLS handshake, and WS upgrade.
#[cfg(feature = "ws-proxy")]
pub async fn connect_ws_with_proxy(
    req: tokio_tungstenite::tungstenite::http::Request<()>,
    ws_cfg: Option<tokio_tungstenite::tungstenite::protocol::WebSocketConfig>,
    timeout: Duration,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<ProxyStream>>,
        tokio_tungstenite::tungstenite::handshake::client::Response,
    ),
    tokio_tungstenite::tungstenite::Error,
> {
    let (scheme, host, port) = {
        let uri = req.uri();
        let scheme = uri.scheme_str().unwrap_or("wss").to_string();
        let host = uri
            .host()
            .ok_or_else(|| {
                tokio_tungstenite::tungstenite::Error::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "WebSocket URI missing host",
                ))
            })?
            .to_string();
        let port = uri
            .port_u16()
            .unwrap_or(if matches!(scheme.as_str(), "wss" | "https") {
                443
            } else {
                80
            });
        (scheme, host, port)
    };
    tokio::time::timeout(timeout, async move {
        let tcp = connect_tcp_with_proxy(&scheme, &host, port, timeout)
            .await
            .map_err(tokio_tungstenite::tungstenite::Error::Io)?;
        let connector =
            tokio_tungstenite::Connector::Rustls(std::sync::Arc::new(build_proxy_tls_config()));
        tokio_tungstenite::client_async_tls_with_config(req, tcp, ws_cfg, Some(connector)).await
    })
    .await
    .map_err(|_| {
        tokio_tungstenite::tungstenite::Error::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            "WebSocket connect/handshake timeout",
        ))
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_proxy_matching_handles_loopback_wildcards_ports_cidrs_and_ipv6() {
        assert!(is_no_proxy_match("127.0.0.1", 8080, ""));
        assert!(is_no_proxy_match("localhost", 443, ""));
        assert!(is_no_proxy_match("::1", 443, ""));
        assert!(is_no_proxy_match(
            "meet.corp.example",
            443,
            ".corp.example,10.0.0.1"
        ));
        assert!(is_no_proxy_match("corp.example", 443, "*.corp.example"));
        assert!(!is_no_proxy_match("evilcorp.example", 443, ".corp.example"));
        assert!(is_no_proxy_match(
            "intranet.local",
            8443,
            "intranet.local:8443"
        ));
        assert!(!is_no_proxy_match(
            "intranet.local",
            443,
            "intranet.local:8443"
        ));
        assert!(is_no_proxy_match("2001:db8::1", 443, "[2001:db8::1]:443"));
        // IPv4 & IPv6 CIDR matching
        assert!(is_no_proxy_match(
            "10.42.8.9",
            443,
            "10.0.0.0/8,192.168.0.0/16"
        ));
        assert!(!is_no_proxy_match("11.0.0.1", 443, "10.0.0.0/8"));
        assert!(is_no_proxy_match("192.168.178.10", 443, "192.168.0.0/16"));
        assert!(is_no_proxy_match("fd12:3456::1", 443, "fd00::/8"));
        assert!(!is_no_proxy_match("2001:db8::1", 443, "fd00::/8"));
    }

    #[cfg(feature = "net-proxy")]
    #[tokio::test]
    async fn http_connect_tunnel_sends_basic_auth_and_rejects_407() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            // Connection 1: expect Basic auth and return 200 Connection Established
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(
                req.starts_with("CONNECT meet.example.org:443 HTTP/1.1\r\n"),
                "unexpected CONNECT request: {req}"
            );
            // "alice:p@ss" -> base64 "YWxpY2U6cEBzcw=="
            assert!(
                req.contains("Proxy-Authorization: Basic YWxpY2U6cEBzcw==\r\n"),
                "missing or wrong Basic auth header: {req}"
            );
            sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            sock.read_exact(&mut payload).await.unwrap();
            assert_eq!(&payload, b"ping");
            sock.write_all(b"pong").await.unwrap();

            // Connection 2: IPv6 target authority bracketed + HTTP 407 rejection
            let (mut sock2, _) = listener.accept().await.unwrap();
            let n2 = sock2.read(&mut buf).await.unwrap();
            let req2 = String::from_utf8_lossy(&buf[..n2]).to_string();
            assert!(
                req2.starts_with("CONNECT [2001:db8::1]:8443 HTTP/1.1\r\n"),
                "IPv6 target must be bracketed: {req2}"
            );
            sock2
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await
                .unwrap();
        });

        let proxy_url = url::Url::parse(&format!("http://alice:p%40ss@{addr}")).unwrap();
        let mut s = TcpStream::connect(addr).await.unwrap();
        perform_http_connect(&mut s, &proxy_url, "meet.example.org", 443)
            .await
            .expect("HTTP CONNECT 200 should succeed");
        s.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        s.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong");

        let mut s2 = TcpStream::connect(addr).await.unwrap();
        let err = perform_http_connect(&mut s2, &proxy_url, "2001:db8::1", 8443)
            .await
            .expect_err("HTTP 407 must reject tunnel");
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
        srv.await.unwrap();
    }

    #[cfg(feature = "net-proxy")]
    #[tokio::test]
    async fn socks5_connect_handshake_handles_auth_and_domain_tunnel() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 4];
            sock.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [0x05, 0x02, 0x00, 0x02]);
            // Select username/password auth (0x02)
            sock.write_all(&[0x05, 0x02]).await.unwrap();

            let mut hdr = [0u8; 2];
            sock.read_exact(&mut hdr).await.unwrap();
            assert_eq!(hdr[0], 0x01);
            let mut user = vec![0u8; usize::from(hdr[1])];
            sock.read_exact(&mut user).await.unwrap();
            let mut plen = [0u8; 1];
            sock.read_exact(&mut plen).await.unwrap();
            let mut pass = vec![0u8; usize::from(plen[0])];
            sock.read_exact(&mut pass).await.unwrap();
            assert_eq!(user, b"bob");
            assert_eq!(pass, b"s3cr:t");
            sock.write_all(&[0x01, 0x00]).await.unwrap();

            // Read CONNECT domain request (ATYP=0x03)
            let mut req_hdr = [0u8; 5];
            sock.read_exact(&mut req_hdr).await.unwrap();
            assert_eq!(&req_hdr[..4], &[0x05, 0x01, 0x00, 0x03]);
            let mut host = vec![0u8; usize::from(req_hdr[4])];
            sock.read_exact(&mut host).await.unwrap();
            let mut port_b = [0u8; 2];
            sock.read_exact(&mut port_b).await.unwrap();
            assert_eq!(host, b"rtc.example.net");
            assert_eq!(u16::from_be_bytes(port_b), 443);

            // Success reply with IPv4 BND.ADDR 0.0.0.0:0
            sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            let mut msg = [0u8; 5];
            sock.read_exact(&mut msg).await.unwrap();
            assert_eq!(&msg, b"hello");
            sock.write_all(b"world").await.unwrap();
        });

        let proxy_url = url::Url::parse(&format!("socks5h://bob:s3cr%3At@{addr}")).unwrap();
        let mut s = connect_via_socks5(&proxy_url, "rtc.example.net", 443)
            .await
            .expect("SOCKS5h handshake should succeed");
        s.write_all(b"hello").await.unwrap();
        let mut resp = [0u8; 5];
        s.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"world");
        srv.await.unwrap();
    }

    #[cfg(feature = "ws-proxy")]
    #[tokio::test]
    async fn ws_proxy_connector_builds_rustls_config_and_connects_plain_ws() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        // Verify build_proxy_tls_config succeeds cleanly even with dual rustls crypto providers.
        let _cfg = build_proxy_tls_config();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let _ws = tokio_tungstenite::accept_async(sock).await.unwrap();
        });

        let req = format!("ws://{addr}/websockify/")
            .into_client_request()
            .unwrap();
        let (_ws, resp) = connect_ws_with_proxy(req, None, Duration::from_secs(5))
            .await
            .expect("plain ws:// over Connector::Rustls should connect cleanly");
        assert_eq!(resp.status().as_u16(), 101);
        srv.await.unwrap();
    }
}
