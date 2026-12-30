//! Portable proxy-aware TCP and WebSocket connector honoring standard `HTTPS_PROXY`,
//! `HTTP_PROXY`, `ALL_PROXY`, and `NO_PROXY` environment variables (HTTP `CONNECT` with optional
//! Basic authentication and SOCKS5 / SOCKS5h with optional RFC 1929 username/password auth) plus
//! bounded connection timeouts.

use std::io;
use std::time::Duration;

/// Default bounded TCP/TLS/WebSocket connect timeout (prevents ~127s Linux SYN hangs on
/// packet-dropping corporate firewalls or blackholed IPv6 routes).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Checks whether `host` matches the `NO_PROXY` / `no_proxy` bypass list.
pub fn is_no_proxy_match(host: &str, port: u16, no_proxy_raw: &str) -> bool {
    let target_host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if crate::is_loopback_host(&target_host) {
        return true;
    }
    for raw_entry in no_proxy_raw.split(',') {
        let entry = raw_entry.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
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
        .or_else(|_| std::env::var("no_proxy"))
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

/// Connects a TCP stream to `(host, port)`, transparently tunneling via HTTP `CONNECT` or
/// SOCKS5/SOCKS5h if configured in environment proxy variables, bounded by `timeout`.
#[cfg(feature = "net-proxy")]
pub async fn connect_tcp_with_proxy(
    scheme: &str,
    host: &str,
    port: u16,
    timeout: Duration,
) -> io::Result<tokio::net::TcpStream> {
    let clean_host = host.trim().trim_matches(['[', ']']).to_string();
    let proxy = resolve_proxy_url(scheme, &clean_host, port);
    tokio::time::timeout(timeout, async move {
        let stream = match proxy {
            None => tokio::net::TcpStream::connect((clean_host.as_str(), port)).await?,
            Some(proxy_url) => match proxy_url.scheme() {
                "socks5" | "socks5h" => connect_via_socks5(&proxy_url, &clean_host, port).await?,
                "http" | "https" => connect_via_http_connect(&proxy_url, &clean_host, port).await?,
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("unsupported proxy scheme '{other}'"),
                    ));
                }
            },
        };
        let _ = stream.set_nodelay(true);
        Ok(stream)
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
async fn connect_via_http_connect(
    proxy_url: &url::Url,
    target_host: &str,
    target_port: u16,
) -> io::Result<tokio::net::TcpStream> {
    use base64::Engine as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let proxy_host = proxy_url
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "proxy URL missing host"))?;
    let proxy_port = proxy_url.port_or_known_default().unwrap_or(8080);
    let mut stream = tokio::net::TcpStream::connect((proxy_host, proxy_port)).await?;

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
    Ok(stream)
}

#[cfg(feature = "net-proxy")]
async fn connect_via_socks5(
    proxy_url: &url::Url,
    target_host: &str,
    target_port: u16,
) -> io::Result<tokio::net::TcpStream> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let proxy_host = proxy_url
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "SOCKS5 URL missing host"))?;
    let proxy_port = proxy_url.port().unwrap_or(1080);
    let mut stream = tokio::net::TcpStream::connect((proxy_host, proxy_port)).await?;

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
    if let Ok(ip) = target_host.parse::<std::net::IpAddr>() {
        match ip {
            std::net::IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            std::net::IpAddr::V6(v6) => {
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
/// and enforcing a bounded `timeout` over TCP dial, proxy tunnel, TLS handshake, and WS upgrade.
#[cfg(feature = "ws-proxy")]
pub async fn connect_ws_with_proxy(
    req: tokio_tungstenite::tungstenite::http::Request<()>,
    ws_cfg: Option<tokio_tungstenite::tungstenite::protocol::WebSocketConfig>,
    timeout: Duration,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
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
        tokio_tungstenite::client_async_tls_with_config(req, tcp, ws_cfg, None).await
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
    fn no_proxy_matching_handles_loopback_wildcards_ports_and_ipv6() {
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
    }
}
