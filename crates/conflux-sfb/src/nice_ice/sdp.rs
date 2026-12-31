use super::*;

impl NiceIceSession {
    /// Returns the random 32-bit audio RTP SSRC advertised in `m=audio` `a=x-ssrc-range`.
    pub fn audio_ssrc(&self) -> u32 {
        self.audio_ssrc_base
    }

    /// Returns the random 32-bit primary video RTP SSRC advertised in `m=video` `a=x-ssrc-range`.
    pub fn video_ssrc(&self) -> u32 {
        self.video_ssrc_base
    }

    /// Generates a standalone VbSS (`applicationsharing-video`) `[MS-SDPEXT]` + SDES-SRTP SDP offer
    /// for UCWA `addScreenSharing` (`POST .../applicationSharingInvitations?conversation=...`).
    ///
    /// Real SfB Server SE `RTCASMCU` (`AppSharingSdpMediaSession.ValidateVideoMediaDescription`)
    /// requires unidirectional direction: `a=sendonly` for [`AppSharingRole::Sharer`] and
    /// `a=recvonly` for [`AppSharingRole::Viewer`] (`sendrecv` and `inactive` are rejected with 488).
    pub fn build_vbss_sdp_offer(
        &self,
        session_id: &str,
        video_key_b64: &str,
        role: crate::media_negotiation::AppSharingRole,
    ) -> Result<String> {
        let vid_sid = self.video_stream_id.ok_or_else(|| {
            SfbError::MediaNegotiation("NiceIceSession has no video stream for VbSS".into())
        })?;
        let video = self.extract_stream_candidates(vid_sid)?;
        let v_base = self.video_ssrc_base;
        let v_end = v_base + 99;
        let dir_line = match role {
            crate::media_negotiation::AppSharingRole::Sharer => "a=sendonly",
            crate::media_negotiation::AppSharingRole::Viewer => "a=recvonly",
        };
        let ip_ver = if video.origin_ip.contains(':') {
            "IP6"
        } else {
            "IP4"
        };
        let mut offer = format!(
            "v=0\r\n\
             o=- {session_id} 0 IN {ip_ver} {}\r\n\
             s=session\r\n\
             c=IN {ip_ver} {}\r\n\
             b=CT:99980\r\n\
             t=0 0\r\n\
             a=x-mediabw:applicationsharing-video send=4000;recv=8100\r\n\
             m=video {} RTP/SAVP 122\r\n\
             a=x-ssrc-range:{v_base}-{v_end}\r\n\
             a=rtcp-fb:* x-message app send:src,x-pli recv:src,x-pli\r\n\
             a=rtcp-rsize\r\n\
             a=rtcp:{}\r\n\
             a=label:applicationsharing-video\r\n\
             a=x-source:applicationsharing-video\r\n\
             a=content:applicationsharing-video\r\n\
             {}\r\n\
             {}\r\n",
            video.origin_ip,
            video.origin_ip,
            video.rtp_port,
            video.rtcp_port,
            video.ufrag_line,
            video.pwd_line,
        );
        for l in &video.cand_lines {
            offer.push_str(l);
            offer.push_str("\r\n");
        }
        offer.push_str(&format!(
            "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{video_key_b64}|2^31|1:1\r\n\
             a=rtpmap:122 X-H264UC/90000\r\n\
             a=fmtp:122 packetization-mode=1;mst-mode=NI-TC\r\n\
             {dir_line}\r\n"
        ));
        Ok(offer)
    }

    /// Generates an `[MS-SDPEXT]` + SDES-SRTP SDP offer with explicit `a=recvonly` vs `a=sendrecv` on `m=video`.
    pub fn build_av_sdp_offer_with_dir(
        &self,
        session_id: &str,
        audio_key_b64: &str,
        video_key_b64: Option<&str>,
        vbss: bool,
        video_recvonly: bool,
    ) -> Result<String> {
        self.build_av_sdp_offer_versioned(
            session_id,
            0,
            audio_key_b64,
            video_key_b64,
            vbss,
            video_recvonly,
        )
    }

    /// Generates a versioned `[MS-SDPEXT]` + SDES-SRTP SDP offer for initial invite (`sdp_version=0`)
    /// or mid-call UCWA `renegotiations` (`sdp_version >= 1`) toggling `a=sendrecv` / `a=recvonly`.
    pub fn build_av_sdp_offer_versioned(
        &self,
        session_id: &str,
        sdp_version: u32,
        audio_key_b64: &str,
        video_key_b64: Option<&str>,
        vbss: bool,
        video_recvonly: bool,
    ) -> Result<String> {
        let audio = self.extract_stream_candidates(self.stream_id)?;
        let a_ssrc = self.audio_ssrc_base;
        let a_remote_cands = if sdp_version >= 1 {
            self.remote_audio_candidates
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .map(|(ip, rtp_p, rtcp_p)| {
                    format!("a=remote-candidates:1 {ip} {rtp_p} 2 {ip} {rtcp_p}\r\n")
                })
                .unwrap_or_default()
        } else {
            String::new()
        };

        let mediabw_line = if self.video_stream_id.is_some() && video_key_b64.is_some() {
            "a=x-mediabw:main-video send=8100;recv=4000\r\n"
        } else {
            ""
        };
        let ip_ver = if audio.origin_ip.contains(':') {
            "IP6"
        } else {
            "IP4"
        };
        let mut offer = format!(
            "v=0\r\n\
             o=- {session_id} {sdp_version} IN {ip_ver} {}\r\n\
             s=session\r\n\
             c=IN {ip_ver} {}\r\n\
             b=CT:99980\r\n\
             t=0 0\r\n\
             {mediabw_line}\
             m=audio {} RTP/SAVP 9 0 8 101\r\n\
             a=x-ssrc-range:{a_ssrc}-{a_ssrc}\r\n\
             a=rtcp-fb:* x-message app send:dsh recv:dsh\r\n\
             a=rtcp-rsize\r\n\
             a=rtcp:{}\r\n\
             a=label:main-audio\r\n\
             a=x-source:main-audio\r\n\
             {}\r\n\
             {}\r\n",
            audio.origin_ip,
            audio.origin_ip,
            audio.rtp_port,
            audio.rtcp_port,
            audio.ufrag_line,
            audio.pwd_line
        );
        for l in &audio.cand_lines {
            offer.push_str(l);
            offer.push_str("\r\n");
        }
        offer.push_str(&format!(
            "{a_remote_cands}\
             a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{audio_key_b64}|2^31|1:1\r\n\
             a=rtpmap:9 G722/8000\r\n\
             a=rtpmap:0 PCMU/8000\r\n\
             a=rtpmap:8 PCMA/8000\r\n\
             a=rtpmap:101 telephone-event/8000\r\n\
             a=fmtp:101 0-16\r\n\
             a=ptime:20\r\n\
             a=maxptime:200\r\n\
             a=sendrecv\r\n"
        ));

        if let (Some(vid_sid), Some(vid_key)) = (self.video_stream_id, video_key_b64) {
            let video = self.extract_stream_candidates(vid_sid)?;
            let v_base = self.video_ssrc_base;
            let v_end = v_base + 99;
            let v_remote_cands = if sdp_version >= 1 {
                self.remote_video_candidates
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .map(|(ip, rtp_p, rtcp_p)| {
                        format!("a=remote-candidates:1 {ip} {rtp_p} 2 {ip} {rtcp_p}\r\n")
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let (label, content_line) = if vbss {
                ("applicationsharing", "a=content:applicationsharing\r\n")
            } else {
                ("main-video", "")
            };
            offer.push_str(&format!(
                "m=video {} RTP/SAVP 122 96\r\n\
                 a=x-ssrc-range:{v_base}-{v_end}\r\n\
                 a=rtcp-fb:* x-message app send:src,x-pli recv:src,x-pli\r\n\
                 a=rtcp-rsize\r\n\
                 a=rtcp:{}\r\n\
                 a=label:{label}\r\n\
                 a=x-source:{label}\r\n\
                 {content_line}\
                 {}\r\n\
                 {}\r\n",
                video.rtp_port, video.rtcp_port, video.ufrag_line, video.pwd_line
            ));
            for l in &video.cand_lines {
                offer.push_str(l);
                offer.push_str("\r\n");
            }
            let dir_line = if video_recvonly {
                "a=recvonly"
            } else {
                "a=sendrecv"
            };
            offer.push_str(&format!(
                "{v_remote_cands}\
                 a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{vid_key}|2^31|1:1\r\n\
                 a=rtpmap:122 X-H264UC/90000\r\n\
                 a=fmtp:122 packetization-mode=1;mst-mode=NI-TC\r\n\
                 a=rtpmap:96 H264/90000\r\n\
                 a=fmtp:96 profile-level-id=42e01f;packetization-mode=1\r\n\
                 {dir_line}\r\n"
            ));

            // [MS-SDPEXT] §3.1.5.34.1 Multi-Channel Main-Video (Gallery View):
            // Offer 3 additional multiplexed recvonly m=video channels sharing the same
            // RTP/RTCP ports, matching ice-ufrag/ice-pwd, OMITTING a=candidate lines,
            // matching a=label:main-video, and non-overlapping 100-SSRC ranges.
            if !vbss {
                for extra in 1u32..=3 {
                    let ssrc_start = v_base + extra * 100;
                    let ssrc_end = ssrc_start + 99;
                    offer.push_str(&format!(
                        "m=video {} RTP/SAVP 122 96\r\n\
                         a=x-ssrc-range:{ssrc_start}-{ssrc_end}\r\n\
                         a=rtcp-fb:* x-message app send:src,x-pli recv:src,x-pli\r\n\
                         a=rtcp-rsize\r\n\
                         a=rtcp:{}\r\n\
                         a=label:main-video\r\n\
                         {}\r\n\
                         {}\r\n\
                         a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{vid_key}|2^31|1:1\r\n\
                         a=rtpmap:122 X-H264UC/90000\r\n\
                         a=fmtp:122 packetization-mode=1;mst-mode=NI-TC\r\n\
                         a=rtpmap:96 H264/90000\r\n\
                         a=fmtp:96 profile-level-id=42e01f;packetization-mode=1\r\n\
                         a=recvonly\r\n",
                        video.rtp_port, video.rtcp_port, video.ufrag_line, video.pwd_line
                    ));
                }
            }
        }

        Ok(offer)
    }

    fn extract_stream_candidates(&self, sid: c_uint) -> Result<GatheredStreamSdp> {
        let stream_sdp = unsafe {
            let ptr = nice_agent_generate_local_stream_sdp(self.agent as *mut NiceAgent, sid, 1);
            if ptr.is_null() {
                return Err(SfbError::MediaNegotiation(
                    "nice_agent_generate_local_stream_sdp returned NULL".into(),
                ));
            }
            let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
            g_free(ptr as *mut c_void);
            s
        };

        let mut ufrag_line = String::new();
        let mut pwd_line = String::new();
        let mut udp_hosts: Vec<(u8, String, String, String)> = Vec::new();
        let mut udp_relays: Vec<(u8, String, String, String, String, String)> = Vec::new();

        for raw_line in stream_sdp.lines() {
            let line = raw_line.trim();
            if line.starts_with("a=ice-ufrag:") {
                ufrag_line = line.to_string();
            } else if line.starts_with("a=ice-pwd:") {
                pwd_line = line.to_string();
            } else if let Some(rest) = line.strip_prefix("a=candidate:") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts.len() < 8 || !parts[2].eq_ignore_ascii_case("UDP") {
                    continue;
                }
                let Ok(comp) = parts[1].parse::<u8>() else {
                    continue;
                };
                let prio = parts[3].to_string();
                let ip = parts[4].to_string();
                let port = parts[5].to_string();
                match parts[7] {
                    "host" => udp_hosts.push((comp, prio, ip, port)),
                    "relay" => {
                        let raddr = parts.get(9).copied().unwrap_or(&ip).to_string();
                        let rport = parts.get(11).copied().unwrap_or(&port).to_string();
                        udp_relays.push((comp, prio, ip, port, raddr, rport));
                    }
                    _ => {}
                }
            }
        }

        // Filter out link-local (169.254.0.0/16, fe80::/10) and loopback (127.0.0.0/8, ::1)
        // host candidates whenever any usable address exists — Microsoft [MS-ICE2] rejects or
        // stalls ICE when link-local or mixed-family IPv6 candidates appear inside `c=IN IP4`.
        let usable_hosts: Vec<(u8, String, String, String)> = udp_hosts
            .iter()
            .filter(|(_, _, ip, _)| {
                !conflux_common::is_link_local_or_unspecified_host(ip)
                    && !conflux_common::is_loopback_host(ip)
            })
            .cloned()
            .collect();
        let host_pool = if usable_hosts.is_empty() {
            &udp_hosts
        } else {
            &usable_hosts
        };

        let primary_local = conflux_common::discover_primary_ipv4()
            .map(|ip| ip.to_string())
            .or_else(|| {
                conflux_common::discover_local_ips()
                    .into_iter()
                    .find(std::net::IpAddr::is_ipv6)
                    .map(|ip| ip.to_string())
            });
        let preferred_host_ip = udp_relays
            .iter()
            .find(|r| !r.4.contains(':'))
            .or_else(|| udp_relays.first())
            .map(|r| r.4.clone())
            .or_else(|| {
                primary_local
                    .as_ref()
                    .and_then(|p| host_pool.iter().find(|h| h.2 == *p).map(|h| h.2.clone()))
            })
            .or_else(|| {
                host_pool
                    .iter()
                    .find(|h| !h.2.contains(':'))
                    .map(|h| h.2.clone())
            })
            .or_else(|| host_pool.first().map(|h| h.2.clone()))
            .unwrap_or_else(|| "127.0.0.1".into());
        let host_rtp = host_pool
            .iter()
            .find(|h| h.0 == 1 && h.2 == preferred_host_ip)
            .or_else(|| host_pool.iter().find(|h| h.0 == 1));
        let host_rtcp = host_pool
            .iter()
            .find(|h| h.0 == 2 && h.2 == preferred_host_ip)
            .or_else(|| host_pool.iter().find(|h| h.0 == 2));

        let origin_ip = host_rtp.map(|h| h.2.clone()).unwrap_or(preferred_host_ip);
        let origin_is_ipv6 = origin_ip.contains(':');
        let rtp_port = host_rtp
            .map(|h| h.3.clone())
            .unwrap_or_else(|| "50004".into());
        let rtcp_port = host_rtcp
            .map(|h| h.3.clone())
            .unwrap_or_else(|| "50005".into());

        // Emit standard RFC 5245 / [MS-ICE2] host candidates matching `origin_ip`'s address
        // family: preferred NIC first, followed by additional same-family local NICs (e.g. VPN /
        // secondary LAN / VM bridge) without mixing IPv6 into `c=IN IP4` offers.
        let mut cand_lines: Vec<String> = Vec::new();
        let mut seen_host_ips: Vec<String> = Vec::new();
        if let Some((_, _prio, ip, port)) = host_rtp {
            seen_host_ips.push(ip.clone());
            cand_lines.push(format!(
                "a=candidate:1 1 UDP 2130706431 {ip} {port} typ host"
            ));
        }
        if let Some((_, _prio, ip, port)) = host_rtcp {
            cand_lines.push(format!(
                "a=candidate:1 2 UDP 2130705918 {ip} {port} typ host"
            ));
        }
        let mut foundation: u32 = 10;
        for (comp, _prio, ip, port) in host_pool {
            if ip.contains(':') != origin_is_ipv6 || seen_host_ips.contains(ip) {
                continue;
            }
            if *comp == 1 {
                seen_host_ips.push(ip.clone());
                let prio_rtp = 2130706431u32.saturating_sub(foundation * 256);
                cand_lines.push(format!(
                    "a=candidate:{foundation} 1 UDP {prio_rtp} {ip} {port} typ host"
                ));
                if let Some((_, _, _, rtcp_p)) = host_pool.iter().find(|h| h.0 == 2 && h.2 == *ip) {
                    let prio_rtcp = prio_rtp.saturating_sub(513);
                    cand_lines.push(format!(
                        "a=candidate:{foundation} 2 UDP {prio_rtcp} {ip} {rtcp_p} typ host"
                    ));
                }
                foundation += 1;
            }
        }
        let mut relay_foundations: Vec<String> = Vec::new();
        for (comp, prio, ip, port, raddr, rport) in &udp_relays {
            if ip.contains(':') != origin_is_ipv6 {
                continue;
            }
            let rf = match relay_foundations.iter().position(|existing| existing == ip) {
                Some(idx) => 2 + idx,
                None => {
                    relay_foundations.push(ip.clone());
                    2 + relay_foundations.len() - 1
                }
            };
            cand_lines.push(format!(
                "a=candidate:{rf} {comp} UDP {prio} {ip} {port} typ relay raddr {raddr} rport {rport}"
            ));
        }

        Ok(GatheredStreamSdp {
            origin_ip,
            rtp_port,
            rtcp_port,
            ufrag_line,
            pwd_line,
            cand_lines,
        })
    }

    pub(super) fn apply_remote_section(
        &self,
        sid: c_uint,
        remote_sdp: &str,
        target_media: &str,
    ) -> Result<()> {
        let mut current_media: Option<&str> = None;
        let mut remote_ufrag = None;
        let mut remote_pwd = None;
        let mut comp1_lines: Vec<String> = Vec::new();
        let mut comp2_lines: Vec<String> = Vec::new();
        let mut first_remote_rtp: Option<(String, String)> = None;
        let mut first_remote_rtcp: Option<(String, String)> = None;

        for raw_line in remote_sdp.lines() {
            let line = raw_line.trim();
            if line.starts_with("m=audio ") {
                current_media = Some("audio");
                continue;
            } else if line.starts_with("m=video ") {
                current_media = Some("video");
                continue;
            } else if line.starts_with("m=") {
                current_media = Some("other");
                continue;
            }
            if current_media != Some(target_media) {
                continue;
            }

            if let Some(u) = line.strip_prefix("a=ice-ufrag:") {
                remote_ufrag = Some(u.trim().to_string());
            } else if let Some(p) = line.strip_prefix("a=ice-pwd:") {
                remote_pwd = Some(p.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("a=candidate:") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts.len() < 8 {
                    continue;
                }
                let comp = parts[1];
                if parts[2].eq_ignore_ascii_case("UDP") {
                    let is_v4 = !parts[4].contains(':');
                    if comp == "1"
                        && (first_remote_rtp.is_none()
                            || (is_v4
                                && first_remote_rtp
                                    .as_ref()
                                    .is_some_and(|(ip, _)| ip.contains(':'))))
                    {
                        first_remote_rtp = Some((parts[4].to_string(), parts[5].to_string()));
                    } else if comp == "2"
                        && (first_remote_rtcp.is_none()
                            || (is_v4
                                && first_remote_rtcp
                                    .as_ref()
                                    .is_some_and(|(ip, _)| ip.contains(':'))))
                    {
                        first_remote_rtcp = Some((parts[4].to_string(), parts[5].to_string()));
                    }
                }
                let normalized = if parts[2].eq_ignore_ascii_case("tcp-act") {
                    let mut out = parts.clone();
                    out[2] = "TCP";
                    format!("a=candidate:{} tcptype active", out.join(" "))
                } else if parts[2].eq_ignore_ascii_case("tcp-pass") {
                    let mut out = parts.clone();
                    out[2] = "TCP";
                    format!("a=candidate:{} tcptype passive", out.join(" "))
                } else {
                    line.to_string()
                };
                if comp == "1" {
                    comp1_lines.push(normalized);
                } else if comp == "2" {
                    comp2_lines.push(normalized);
                }
            }
        }
        if let (Some((rip, rtp_p)), Some((_, rtcp_p))) = (first_remote_rtp, first_remote_rtcp) {
            let slot = if target_media == "video" {
                &self.remote_video_candidates
            } else {
                &self.remote_audio_candidates
            };
            if let Ok(mut g) = slot.lock() {
                *g = Some((rip, rtp_p, rtcp_p));
            }
        }

        if let (Some(u), Some(p)) = (remote_ufrag, remote_pwd) {
            let c_u = CString::new(u).map_err(|_| {
                SfbError::MediaNegotiation("remote ICE ufrag contains NUL byte".into())
            })?;
            let c_p = CString::new(p).map_err(|_| {
                SfbError::MediaNegotiation("remote ICE pwd contains NUL byte".into())
            })?;
            let ok = unsafe {
                nice_agent_set_remote_credentials(
                    self.agent as *mut NiceAgent,
                    sid,
                    c_u.as_ptr(),
                    c_p.as_ptr(),
                )
            };
            info!(sid, target_media, ok, "libnice set remote ICE credentials");
        }

        let mut total_added = 0i32;
        for (comp_id, lines) in [(1u32, comp1_lines), (2u32, comp2_lines)] {
            if lines.is_empty() {
                continue;
            }
            unsafe {
                let mut list: *mut GSList = std::ptr::null_mut();
                let mut parsed_ptrs: Vec<*mut NiceCandidate> = Vec::new();
                for l in &lines {
                    if let Ok(c_line) = CString::new(l.as_str()) {
                        let cand = nice_agent_parse_remote_candidate_sdp(
                            self.agent as *mut NiceAgent,
                            sid,
                            c_line.as_ptr(),
                        );
                        if !cand.is_null() {
                            parsed_ptrs.push(cand);
                            list = g_slist_append(list, cand as *mut c_void);
                        }
                    }
                }
                if !list.is_null() {
                    let added = nice_agent_set_remote_candidates(
                        self.agent as *mut NiceAgent,
                        sid,
                        comp_id,
                        list,
                    );
                    if added > 0 {
                        total_added += added;
                    }
                    g_slist_free(list);
                }
                for cand in parsed_ptrs {
                    nice_candidate_free(cand);
                }
            }
        }
        info!(
            sid,
            target_media,
            candidates_added = total_added,
            "libnice set remote A/V MCU candidates"
        );
        if total_added <= 0 {
            return Err(SfbError::MediaNegotiation(format!(
                "libnice failed to add any remote {target_media} candidates from SDP answer"
            )));
        }
        Ok(())
    }
}

struct GatheredStreamSdp {
    origin_ip: String,
    rtp_port: String,
    rtcp_port: String,
    ufrag_line: String,
    pwd_line: String,
    cand_lines: Vec<String>,
}

pub(super) fn random_ice_ufrag() -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    (0..4)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

pub(super) fn random_ice_pwd() -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    (0..24)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

/// Generates a random 32-bit SSRC base (`100_000_000..=3_500_000_000`, 256-aligned like MS RTMediaStack)
/// so `a=x-ssrc-range` matches official SfB clients without sequential toy or decimal `...000` patterns.
pub(super) fn random_ssrc_base() -> u32 {
    use rand::Rng;
    let mut rng = rand::rng();
    rng.random_range(100_000_000u32..=3_500_000_000u32) & !0xFF
}
