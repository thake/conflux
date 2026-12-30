//! Portable local network interface enumeration (IPv4 + IPv6) without probing external IPs
//! such as `8.8.8.8:80`, so air-gapped intranets, IPv6-only networks, and split-tunnel VPNs
//! advertise reachable local ICE host candidates cleanly.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Returns `true` if the interface name looks like a local container or VM bridge
/// (`docker0`, `br-*`, `virbr*`, `veth*`, etc.) that should be ranked below primary/VPN NICs.
pub fn is_virtual_bridge_interface(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.starts_with("docker")
        || low.starts_with("br-")
        || low.starts_with("virbr")
        || low.starts_with("veth")
        || low.starts_with("cni")
        || low.starts_with("flannel")
        || low.starts_with("podman")
        || low.starts_with("lxc")
        || low.starts_with("vboxnet")
        || low.starts_with("vmnet")
}

fn is_usable_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() && !ip.is_multicast()
}

fn is_usable_ipv6(ip: Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && !is_link_local
}

/// Discovers active local non-loopback IPv4 and IPv6 addresses across all UP interfaces.
///
/// Primary physical and VPN/tunnel interfaces are ordered ahead of container/VM virtual bridges,
/// and bridge addresses are only appended if no primary address exists for that address family.
#[cfg(unix)]
pub fn discover_local_ips() -> Vec<IpAddr> {
    let mut primary_v4 = Vec::new();
    let mut primary_v6 = Vec::new();
    let mut bridge_v4 = Vec::new();
    let mut bridge_v6 = Vec::new();

    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&raw mut ifap) == 0 && !ifap.is_null() {
            let mut cur = ifap;
            while !cur.is_null() {
                let ifa = &*cur;
                cur = ifa.ifa_next;

                let flags = ifa.ifa_flags as i32;
                if (flags & libc::IFF_UP) == 0
                    || (flags & libc::IFF_RUNNING) == 0
                    || (flags & libc::IFF_LOOPBACK) != 0
                    || ifa.ifa_addr.is_null()
                {
                    continue;
                }
                let name = if ifa.ifa_name.is_null() {
                    String::new()
                } else {
                    std::ffi::CStr::from_ptr(ifa.ifa_name)
                        .to_string_lossy()
                        .into_owned()
                };
                let is_bridge = is_virtual_bridge_interface(&name);
                let family = i32::from((*ifa.ifa_addr).sa_family);
                if family == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    if is_usable_ipv4(ip) {
                        let dst = if is_bridge {
                            &mut bridge_v4
                        } else {
                            &mut primary_v4
                        };
                        let addr = IpAddr::V4(ip);
                        if !dst.contains(&addr) {
                            dst.push(addr);
                        }
                    }
                } else if family == libc::AF_INET6 {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                    if is_usable_ipv6(ip) {
                        let dst = if is_bridge {
                            &mut bridge_v6
                        } else {
                            &mut primary_v6
                        };
                        let addr = IpAddr::V6(ip);
                        if !dst.contains(&addr) {
                            dst.push(addr);
                        }
                    }
                }
            }
            libc::freeifaddrs(ifap);
        }
    }

    // Rank IPv6 Global Unicast (`2000::/3`) ahead of ULA (`fc00::/7`) so Internet-routable IPv6
    // addresses are always bound first on dual-stack hosts with local FRITZ!Box/Tailscale ULAs.
    let rank_v6 = |list: &mut Vec<IpAddr>| {
        list.sort_by_key(|ip| match ip {
            IpAddr::V6(v6) if (v6.segments()[0] & 0xe000) == 0x2000 => 0u8,
            _ => 1u8,
        });
    };
    rank_v6(&mut primary_v6);
    rank_v6(&mut bridge_v6);

    let mut out = Vec::new();
    if !primary_v4.is_empty() {
        out.extend(primary_v4);
    } else {
        out.extend(bridge_v4);
    }
    if !primary_v6.is_empty() {
        out.extend(primary_v6);
    } else {
        out.extend(bridge_v6);
    }
    out
}

#[cfg(not(unix))]
pub fn discover_local_ips() -> Vec<IpAddr> {
    Vec::new()
}

/// Returns the best primary local IPv4 address if one is available on any active interface.
pub fn discover_primary_ipv4() -> Option<Ipv4Addr> {
    discover_local_ips().into_iter().find_map(|ip| match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(_) => None,
    })
}

/// Returns the best primary local IP (IPv4 preferred when dual-stacked, else IPv6, else loopback).
pub fn discover_primary_ip() -> IpAddr {
    discover_local_ips()
        .into_iter()
        .next()
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_bridge_classifier_keeps_vpn_nics_and_deprioritizes_bridges() {
        assert!(is_virtual_bridge_interface("docker0"));
        assert!(is_virtual_bridge_interface("virbr0"));
        assert!(is_virtual_bridge_interface("br-123456"));
        assert!(is_virtual_bridge_interface("veth9a8b7c"));
        assert!(!is_virtual_bridge_interface("eth0"));
        assert!(!is_virtual_bridge_interface("wlp2s0"));
        assert!(!is_virtual_bridge_interface("wg0"));
        assert!(!is_virtual_bridge_interface("tailscale0"));
        assert!(!is_virtual_bridge_interface("tun0"));
    }

    #[test]
    fn usable_ip_filters_loopback_and_link_local() {
        assert!(!is_usable_ipv4(Ipv4Addr::LOCALHOST));
        assert!(!is_usable_ipv4(Ipv4Addr::new(169, 254, 1, 1)));
        assert!(is_usable_ipv4(Ipv4Addr::new(10, 0, 0, 5)));
        assert!(is_usable_ipv4(Ipv4Addr::new(192, 168, 1, 20)));
        assert!(!is_usable_ipv6(Ipv6Addr::LOCALHOST));
        assert!(!is_usable_ipv6("fe80::1".parse().unwrap()));
        assert!(is_usable_ipv6("2001:db8::1".parse().unwrap()));
        assert!(is_usable_ipv6("fd00::1".parse().unwrap()));
    }
}
