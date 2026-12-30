use std::ffi::{CString, c_char, c_uint, c_void};
use tracing::info;

const NICE_PROXY_TYPE_SOCKS5: c_uint = 1;
const NICE_PROXY_TYPE_HTTP: c_uint = 2;

unsafe extern "C" {
    fn g_object_set(object: *mut c_void, first_property_name: *const c_char, ...);
}

pub(super) struct NiceProxyCfg {
    pub(super) proxy_type: c_uint,
    pub(super) ip: String,
    pub(super) port: c_uint,
    pub(super) username: Option<String>,
    pub(super) password: Option<String>,
}

/// Resolves an optional corporate HTTP/SOCKS5 proxy from environment variables for `libnice`
/// TCP/TURN relay traversal.
pub(super) async fn resolve_nice_proxy(
    first_relay_target: Option<&(String, u16)>,
) -> Option<NiceProxyCfg> {
    let (target_host, target_port) = first_relay_target?;
    let proxy_url = conflux_common::proxy::resolve_proxy_url("turns", target_host, *target_port)?;
    let proxy_type = match proxy_url.scheme() {
        "http" => NICE_PROXY_TYPE_HTTP,
        "socks5" | "socks5h" => NICE_PROXY_TYPE_SOCKS5,
        _ => return None,
    };
    let raw_host = proxy_url.host_str()?;
    let clean_host = raw_host.trim_matches(['[', ']']);
    let pport =
        proxy_url
            .port_or_known_default()
            .unwrap_or(if proxy_type == NICE_PROXY_TYPE_SOCKS5 {
                1080
            } else {
                8080
            });
    let ip = if let Ok(ip) = clean_host.parse::<std::net::IpAddr>() {
        ip.to_string()
    } else {
        tokio::net::lookup_host((clean_host, pport))
            .await
            .ok()?
            .next()?
            .ip()
            .to_string()
    };
    Some(NiceProxyCfg {
        proxy_type,
        ip,
        port: c_uint::from(pport),
        username: (!proxy_url.username().is_empty()).then(|| proxy_url.username().to_string()),
        password: proxy_url.password().map(ToString::to_string),
    })
}

/// Applies `NiceProxyCfg` GObject properties onto a `NiceAgent*`.
///
/// # Safety
/// `agent` must be a valid non-null `NiceAgent*` GObject pointer.
pub(super) unsafe fn apply_nice_proxy(agent: *mut c_void, pcfg: &NiceProxyCfg) {
    let Ok(c_ip) = CString::new(pcfg.ip.as_str()) else {
        return;
    };
    let k_ip = CString::new("proxy-ip").unwrap();
    let k_port = CString::new("proxy-port").unwrap();
    let k_type = CString::new("proxy-type").unwrap();
    unsafe {
        g_object_set(
            agent,
            k_ip.as_ptr(),
            c_ip.as_ptr(),
            k_port.as_ptr(),
            pcfg.port,
            k_type.as_ptr(),
            pcfg.proxy_type,
            std::ptr::null::<c_char>(),
        );
        if let Some(ref u) = pcfg.username
            && let Ok(c_u) = CString::new(u.as_str())
        {
            let k_u = CString::new("proxy-username").unwrap();
            g_object_set(
                agent,
                k_u.as_ptr(),
                c_u.as_ptr(),
                std::ptr::null::<c_char>(),
            );
        }
        if let Some(ref p) = pcfg.password
            && let Ok(c_p) = CString::new(p.as_str())
        {
            let k_p = CString::new("proxy-password").unwrap();
            g_object_set(
                agent,
                k_p.as_ptr(),
                c_p.as_ptr(),
                std::ptr::null::<c_char>(),
            );
        }
    }
    info!(
        proxy_ip = %pcfg.ip,
        proxy_port = pcfg.port,
        proxy_type = pcfg.proxy_type,
        "Configured libnice agent proxy properties"
    );
}
