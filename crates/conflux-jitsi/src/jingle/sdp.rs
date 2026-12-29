use super::*;

/// A remote participant's Plan-B Jingle source (`source-add`) converted into a dedicated
/// Unified Plan `a=sendonly` m-section for `str0m`.
#[derive(Debug, Clone)]
pub struct UnifiedPlanRemoteTrack {
    pub mid: String,
    pub media: String, // "audio" | "video"
    pub ssrcs: Vec<JingleSsrc>,
    pub ssrc_groups: Vec<JingleSsrcGroup>,
    pub active: bool,
}

impl UnifiedPlanRemoteTrack {
    /// Returns `true` when this remote video track was signaled by Jitsi as a desktop screen share.
    pub fn is_screenshare(&self) -> bool {
        self.media == "video" && self.ssrcs.iter().any(JingleSsrc::is_desktop)
    }
}

/// Converts a parsed Jingle `session-initiate` into an RFC 8829 Unified Plan SDP offer
/// accepted by `str0m::Rtc` (`WebRtcPeer::accept_offer`).
pub fn jingle_to_sdp_offer(jingle: &JingleStanza) -> String {
    jingle_to_unified_plan_sdp(jingle, &[])
}

/// Converts a parsed Jingle `session-initiate` plus any accumulated Jingle `source-add`
/// remote tracks into an RFC 8829 Unified Plan SDP offer/re-offer for `str0m`.
pub fn jingle_to_unified_plan_sdp(
    jingle: &JingleStanza,
    remote_tracks: &[UnifiedPlanRemoteTrack],
) -> String {
    jingle_to_unified_plan_sdp_with_simulcast(jingle, remote_tracks, &[])
}

/// Dedicated Unified Plan `mid` used for Conflux's secondary outbound Jitsi screen share
/// video track (signaled to Jicofo via XEP-0339 `source-add` / `source-remove` while the
/// primary `video` transceiver keeps streaming webcam frames uninterrupted).
pub const JITSI_LOCAL_SCREEN_MID: &str = "l_v_screen";

/// Converts a parsed Jingle `session-initiate` plus any accumulated Jingle `source-add`
/// remote tracks into an RFC 8829 Unified Plan SDP offer/re-offer for `str0m`, optionally
/// injecting `a=rid:<r> recv` + `a=simulcast:recv <rids>` on the primary video m-line so
/// `str0m` allocates matching multi-layer outbound simulcast SSRCs (`a=ssrc-group:SIM`).
pub fn jingle_to_unified_plan_sdp_with_simulcast(
    jingle: &JingleStanza,
    remote_tracks: &[UnifiedPlanRemoteTrack],
    simulcast_rids: &[&str],
) -> String {
    jingle_to_unified_plan_sdp_full(jingle, remote_tracks, simulcast_rids, None)
}

/// Full Unified Plan SDP builder supporting optional simulcast on the primary camera `video`
/// m-line AND an optional secondary local screen share m-section (`JITSI_LOCAL_SCREEN_MID`):
/// - `local_screen == None`: no screen share m-section emitted yet.
/// - `local_screen == Some(true)`: appends a bundled `m=video` (`a=recvonly` in offer → `str0m`
///   answers `a=sendonly` with fresh screen share SSRCs).
/// - `local_screen == Some(false)`: keeps `JITSI_LOCAL_SCREEN_MID` as `a=inactive` per RFC 8829.
pub fn jingle_to_unified_plan_sdp_full(
    jingle: &JingleStanza,
    remote_tracks: &[UnifiedPlanRemoteTrack],
    simulcast_rids: &[&str],
    local_screen: Option<bool>,
) -> String {
    let mut sdp = String::with_capacity(4096);
    sdp.push_str("v=0\r\n");
    sdp.push_str("o=- 4611731400430051336 2 IN IP4 127.0.0.1\r\n");
    sdp.push_str("s=-\r\n");
    sdp.push_str("t=0 0\r\n");

    let mut bundle_names: Vec<&str> = if !jingle.bundle_mids.is_empty() {
        jingle.bundle_mids.iter().map(String::as_str).collect()
    } else {
        jingle.contents.iter().map(|c| c.name.as_str()).collect()
    };
    if local_screen.is_some() {
        bundle_names.push(JITSI_LOCAL_SCREEN_MID);
    }
    for rt in remote_tracks {
        bundle_names.push(rt.mid.as_str());
    }
    if !bundle_names.is_empty() {
        sdp.push_str(&format!("a=group:BUNDLE {}\r\n", bundle_names.join(" ")));
    }
    sdp.push_str("a=msid-semantic: WMS *\r\n");

    // Inherit first content's ICE/DTLS credentials if JVB omits them on bundled secondary m-lines
    let first_ufrag = jingle
        .contents
        .iter()
        .find(|c| !c.ice_ufrag.is_empty())
        .map(|c| c.ice_ufrag.as_str())
        .unwrap_or("");
    let first_pwd = jingle
        .contents
        .iter()
        .find(|c| !c.ice_pwd.is_empty())
        .map(|c| c.ice_pwd.as_str())
        .unwrap_or("");
    let first_fp_hash = jingle
        .contents
        .iter()
        .find(|c| !c.fingerprint_val.is_empty())
        .map(|c| c.fingerprint_hash.as_str())
        .unwrap_or("sha-256");
    let first_fp_val = jingle
        .contents
        .iter()
        .find(|c| !c.fingerprint_val.is_empty())
        .map(|c| c.fingerprint_val.as_str())
        .unwrap_or("");
    let first_fp_setup = jingle
        .contents
        .iter()
        .find(|c| !c.fingerprint_val.is_empty())
        .map(|c| c.fingerprint_setup.as_str())
        .unwrap_or("actpass");

    for c in &jingle.contents {
        let ufrag = if c.ice_ufrag.is_empty() {
            first_ufrag
        } else {
            &c.ice_ufrag
        };
        let pwd = if c.ice_pwd.is_empty() {
            first_pwd
        } else {
            &c.ice_pwd
        };
        let fp_hash = if c.fingerprint_val.is_empty() {
            first_fp_hash
        } else {
            &c.fingerprint_hash
        };
        let fp_val = if c.fingerprint_val.is_empty() {
            first_fp_val
        } else {
            &c.fingerprint_val
        };
        let raw_setup = if c.fingerprint_val.is_empty() {
            first_fp_setup
        } else {
            &c.fingerprint_setup
        };
        // Per RFC 5763 & JVB `<sctp role="server"/>`, an answerer receiving `actpass` should
        // answer `setup:active` (DTLS client + SCTP client, matching Chrome/lib-jitsi-meet).
        // Presenting `a=setup:passive` in the synthetic offer causes `str0m` to answer `active`.
        let fp_setup = if raw_setup.eq_ignore_ascii_case("actpass") {
            "passive"
        } else {
            raw_setup
        };

        if c.media == "application" {
            let sctp_port = c.sctp_port.unwrap_or(5000);
            sdp.push_str("m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n");
            sdp.push_str("c=IN IP4 0.0.0.0\r\n");
            sdp.push_str(&format!("a=mid:{}\r\n", c.name));
            if !ufrag.is_empty() {
                sdp.push_str(&format!("a=ice-ufrag:{ufrag}\r\n"));
            }
            if !pwd.is_empty() {
                sdp.push_str(&format!("a=ice-pwd:{pwd}\r\n"));
            }
            if !fp_val.is_empty() {
                sdp.push_str(&format!("a=fingerprint:{fp_hash} {fp_val}\r\n"));
                sdp.push_str(&format!("a=setup:{fp_setup}\r\n"));
            }
            sdp.push_str(&format!("a=sctp-port:{sctp_port}\r\n"));
            if let Some(max_sz) = c.sctp_max_msg_size {
                sdp.push_str(&format!("a=max-message-size:{max_sz}\r\n"));
            }
        } else {
            let pt_list: Vec<&str> = c.payload_types.iter().map(|p| p.id.as_str()).collect();
            let pts = if pt_list.is_empty() {
                if c.media == "audio" { "111" } else { "100" }.to_string()
            } else {
                pt_list.join(" ")
            };
            sdp.push_str(&format!("m={} 9 UDP/TLS/RTP/SAVPF {pts}\r\n", c.media));
            sdp.push_str("c=IN IP4 0.0.0.0\r\n");
            sdp.push_str("a=rtcp:9 IN IP4 0.0.0.0\r\n");
            sdp.push_str(&format!("a=mid:{}\r\n", c.name));
            let dir = match c.senders.as_str() {
                "initiator" => "sendonly",
                "responder" => "recvonly",
                "none" => "inactive",
                _ => "sendrecv",
            };
            sdp.push_str(&format!("a={dir}\r\n"));
            sdp.push_str("a=rtcp-mux\r\n");
            if !ufrag.is_empty() {
                sdp.push_str(&format!("a=ice-ufrag:{ufrag}\r\n"));
            }
            if !pwd.is_empty() {
                sdp.push_str(&format!("a=ice-pwd:{pwd}\r\n"));
            }
            if !fp_val.is_empty() {
                sdp.push_str(&format!("a=fingerprint:{fp_hash} {fp_val}\r\n"));
                sdp.push_str(&format!("a=setup:{fp_setup}\r\n"));
            }
            let mut has_rid_ext = false;
            let mut used_ext_ids: std::collections::HashSet<u32> = std::collections::HashSet::new();
            for ext in &c.hdrexts {
                if ext.uri.contains("rtp-stream-id") {
                    has_rid_ext = true;
                }
                if let Ok(id) = ext.id.parse::<u32>() {
                    used_ext_ids.insert(id);
                }
                sdp.push_str(&format!("a=extmap:{} {}\r\n", ext.id, ext.uri));
            }
            if c.media == "video" && !simulcast_rids.is_empty() && !has_rid_ext {
                let next_id = (1u32..=14)
                    .chain(15u32..=255)
                    .find(|id| !used_ext_ids.contains(id))
                    .unwrap_or(15);
                sdp.push_str(&format!(
                    "a=extmap:{next_id} urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id\r\n"
                ));
            }
            if c.media == "video" && !simulcast_rids.is_empty() {
                for rid in simulcast_rids {
                    sdp.push_str(&format!("a=rid:{rid} recv\r\n"));
                }
                sdp.push_str(&format!(
                    "a=simulcast:recv {}\r\n",
                    simulcast_rids.join(";")
                ));
            }
            for pt in &c.payload_types {
                if let Some(ref ch) = pt.channels {
                    sdp.push_str(&format!(
                        "a=rtpmap:{} {}/{}/{ch}\r\n",
                        pt.id, pt.name, pt.clockrate
                    ));
                } else {
                    sdp.push_str(&format!(
                        "a=rtpmap:{} {}/{}\r\n",
                        pt.id, pt.name, pt.clockrate
                    ));
                }
                if !pt.params.is_empty() {
                    let kv: Vec<String> = pt
                        .params
                        .iter()
                        .map(|(k, v)| {
                            if k.is_empty() {
                                v.clone()
                            } else {
                                format!("{k}={v}")
                            }
                        })
                        .collect();
                    sdp.push_str(&format!("a=fmtp:{} {}\r\n", pt.id, kv.join(";")));
                }
                for (fb_t, fb_sub) in &pt.rtcp_fbs {
                    if let Some(sub) = fb_sub {
                        sdp.push_str(&format!("a=rtcp-fb:{} {fb_t} {sub}\r\n", pt.id));
                    } else {
                        sdp.push_str(&format!("a=rtcp-fb:{} {fb_t}\r\n", pt.id));
                    }
                }
            }
            for grp in &c.ssrc_groups {
                sdp.push_str(&format!(
                    "a=ssrc-group:{} {}\r\n",
                    grp.semantics,
                    grp.ssrcs.join(" ")
                ));
            }
            for s in &c.ssrcs {
                let cname = s.cname.as_deref().unwrap_or("jitsi");
                sdp.push_str(&format!("a=ssrc:{} cname:{cname}\r\n", s.ssrc));
                if let Some(ref msid) = s.msid {
                    sdp.push_str(&format!("a=ssrc:{} msid:{msid}\r\n", s.ssrc));
                }
            }
        }

        for cand in &c.candidates {
            let mut line = format!(
                "a=candidate:{} {} {} {} {} {} typ {}",
                cand.foundation,
                cand.component,
                cand.protocol,
                cand.priority,
                cand.ip,
                cand.port,
                cand.cand_type
            );
            if let (Some(ra), Some(rp)) = (&cand.rel_addr, &cand.rel_port) {
                line.push_str(&format!(" raddr {ra} rport {rp}"));
            }
            if let Some(ref g) = cand.generation {
                line.push_str(&format!(" generation {g}"));
            }
            line.push_str("\r\n");
            sdp.push_str(&line);
        }
    }

    // Optional secondary outbound video m-section for simultaneous Jitsi screen sharing.
    // Placed right after `jingle.contents` (before dynamic `remote_tracks`) so its m-line index
    // stays stable whenever remote participants join or leave.
    if let Some(screen_active) = local_screen
        && let Some(base) = jingle.contents.iter().find(|c| c.media == "video")
    {
        let ufrag = if base.ice_ufrag.is_empty() {
            first_ufrag
        } else {
            &base.ice_ufrag
        };
        let pwd = if base.ice_pwd.is_empty() {
            first_pwd
        } else {
            &base.ice_pwd
        };
        let fp_hash = if base.fingerprint_val.is_empty() {
            first_fp_hash
        } else {
            &base.fingerprint_hash
        };
        let fp_val = if base.fingerprint_val.is_empty() {
            first_fp_val
        } else {
            &base.fingerprint_val
        };
        let raw_setup = if base.fingerprint_val.is_empty() {
            first_fp_setup
        } else {
            &base.fingerprint_setup
        };
        let fp_setup = if raw_setup.eq_ignore_ascii_case("actpass") {
            "passive"
        } else {
            raw_setup
        };
        let pt_list: Vec<&str> = base.payload_types.iter().map(|p| p.id.as_str()).collect();
        let pts = if pt_list.is_empty() {
            "100".to_string()
        } else {
            pt_list.join(" ")
        };
        sdp.push_str(&format!("m=video 9 UDP/TLS/RTP/SAVPF {pts}\r\n"));
        sdp.push_str("c=IN IP4 0.0.0.0\r\n");
        sdp.push_str("a=rtcp:9 IN IP4 0.0.0.0\r\n");
        sdp.push_str(&format!("a=mid:{JITSI_LOCAL_SCREEN_MID}\r\n"));
        sdp.push_str(if screen_active {
            "a=recvonly\r\n"
        } else {
            "a=inactive\r\n"
        });
        sdp.push_str("a=rtcp-mux\r\n");
        if !ufrag.is_empty() {
            sdp.push_str(&format!("a=ice-ufrag:{ufrag}\r\n"));
        }
        if !pwd.is_empty() {
            sdp.push_str(&format!("a=ice-pwd:{pwd}\r\n"));
        }
        if !fp_val.is_empty() {
            sdp.push_str(&format!("a=fingerprint:{fp_hash} {fp_val}\r\n"));
            sdp.push_str(&format!("a=setup:{fp_setup}\r\n"));
        }
        for ext in &base.hdrexts {
            sdp.push_str(&format!("a=extmap:{} {}\r\n", ext.id, ext.uri));
        }
        for pt in &base.payload_types {
            if let Some(ref ch) = pt.channels {
                sdp.push_str(&format!(
                    "a=rtpmap:{} {}/{}/{ch}\r\n",
                    pt.id, pt.name, pt.clockrate
                ));
            } else {
                sdp.push_str(&format!(
                    "a=rtpmap:{} {}/{}\r\n",
                    pt.id, pt.name, pt.clockrate
                ));
            }
            if !pt.params.is_empty() {
                let kv: Vec<String> = pt
                    .params
                    .iter()
                    .map(|(k, v)| {
                        if k.is_empty() {
                            v.clone()
                        } else {
                            format!("{k}={v}")
                        }
                    })
                    .collect();
                sdp.push_str(&format!("a=fmtp:{} {}\r\n", pt.id, kv.join(";")));
            }
            for (fb_t, fb_sub) in &pt.rtcp_fbs {
                if let Some(sub) = fb_sub {
                    sdp.push_str(&format!("a=rtcp-fb:{} {fb_t} {sub}\r\n", pt.id));
                } else {
                    sdp.push_str(&format!("a=rtcp-fb:{} {fb_t}\r\n", pt.id));
                }
            }
        }
    }

    // Append each remote `source-add` track as a bundled Unified Plan `a=sendonly` m-section
    for rt in remote_tracks {
        let Some(base) = jingle.contents.iter().find(|c| c.media == rt.media) else {
            continue;
        };
        let ufrag = if base.ice_ufrag.is_empty() {
            first_ufrag
        } else {
            &base.ice_ufrag
        };
        let pwd = if base.ice_pwd.is_empty() {
            first_pwd
        } else {
            &base.ice_pwd
        };
        let fp_hash = if base.fingerprint_val.is_empty() {
            first_fp_hash
        } else {
            &base.fingerprint_hash
        };
        let fp_val = if base.fingerprint_val.is_empty() {
            first_fp_val
        } else {
            &base.fingerprint_val
        };
        let raw_setup = if base.fingerprint_val.is_empty() {
            first_fp_setup
        } else {
            &base.fingerprint_setup
        };
        let fp_setup = if raw_setup.eq_ignore_ascii_case("actpass") {
            "passive"
        } else {
            raw_setup
        };
        let pt_list: Vec<&str> = base.payload_types.iter().map(|p| p.id.as_str()).collect();
        let pts = if pt_list.is_empty() {
            if rt.media == "audio" { "111" } else { "100" }.to_string()
        } else {
            pt_list.join(" ")
        };
        sdp.push_str(&format!("m={} 9 UDP/TLS/RTP/SAVPF {pts}\r\n", rt.media));
        sdp.push_str("c=IN IP4 0.0.0.0\r\n");
        sdp.push_str("a=rtcp:9 IN IP4 0.0.0.0\r\n");
        sdp.push_str(&format!("a=mid:{}\r\n", rt.mid));
        sdp.push_str(if rt.active {
            "a=sendonly\r\n"
        } else {
            "a=inactive\r\n"
        });
        sdp.push_str("a=rtcp-mux\r\n");
        if !ufrag.is_empty() {
            sdp.push_str(&format!("a=ice-ufrag:{ufrag}\r\n"));
        }
        if !pwd.is_empty() {
            sdp.push_str(&format!("a=ice-pwd:{pwd}\r\n"));
        }
        if !fp_val.is_empty() {
            sdp.push_str(&format!("a=fingerprint:{fp_hash} {fp_val}\r\n"));
            sdp.push_str(&format!("a=setup:{fp_setup}\r\n"));
        }
        for ext in &base.hdrexts {
            sdp.push_str(&format!("a=extmap:{} {}\r\n", ext.id, ext.uri));
        }
        for pt in &base.payload_types {
            if let Some(ref ch) = pt.channels {
                sdp.push_str(&format!(
                    "a=rtpmap:{} {}/{}/{ch}\r\n",
                    pt.id, pt.name, pt.clockrate
                ));
            } else {
                sdp.push_str(&format!(
                    "a=rtpmap:{} {}/{}\r\n",
                    pt.id, pt.name, pt.clockrate
                ));
            }
            if !pt.params.is_empty() {
                let kv: Vec<String> = pt
                    .params
                    .iter()
                    .map(|(k, v)| {
                        if k.is_empty() {
                            v.clone()
                        } else {
                            format!("{k}={v}")
                        }
                    })
                    .collect();
                sdp.push_str(&format!("a=fmtp:{} {}\r\n", pt.id, kv.join(";")));
            }
            for (fb_t, fb_sub) in &pt.rtcp_fbs {
                if let Some(sub) = fb_sub {
                    sdp.push_str(&format!("a=rtcp-fb:{} {fb_t} {sub}\r\n", pt.id));
                } else {
                    sdp.push_str(&format!("a=rtcp-fb:{} {fb_t}\r\n", pt.id));
                }
            }
        }
        // When a remote Jitsi participant advertises a 3-layer `SIM` simulcast group, JVB
        // rewrites forwarded packets onto the primary SSRC (`sim[0]`), so bind only that primary
        // SSRC + its `FID` RTX companion on the Unified Plan receive m-section.
        let sim_primary: Option<&str> = rt
            .ssrc_groups
            .iter()
            .find(|g| g.semantics.eq_ignore_ascii_case("SIM"))
            .and_then(|g| g.ssrcs.first().map(String::as_str));
        let mut allowed_ssrcs: Option<std::collections::HashSet<&str>> = None;
        if let Some(primary) = sim_primary {
            let mut set = std::collections::HashSet::new();
            set.insert(primary);
            for grp in &rt.ssrc_groups {
                if grp.semantics.eq_ignore_ascii_case("FID")
                    && grp.ssrcs.first().map(String::as_str) == Some(primary)
                {
                    for s in &grp.ssrcs {
                        set.insert(s.as_str());
                    }
                }
            }
            allowed_ssrcs = Some(set);
        }
        for grp in &rt.ssrc_groups {
            if let Some(ref allow) = allowed_ssrcs {
                if grp.semantics.eq_ignore_ascii_case("SIM") {
                    continue;
                }
                if !grp.ssrcs.iter().all(|s| allow.contains(s.as_str())) {
                    continue;
                }
            }
            sdp.push_str(&format!(
                "a=ssrc-group:{} {}\r\n",
                grp.semantics,
                grp.ssrcs.join(" ")
            ));
        }
        for s in &rt.ssrcs {
            if let Some(ref allow) = allowed_ssrcs
                && !allow.contains(s.ssrc.as_str())
            {
                continue;
            }
            let cname = s.cname.as_deref().unwrap_or("jitsi");
            sdp.push_str(&format!("a=ssrc:{} cname:{cname}\r\n", s.ssrc));
            if let Some(ref msid) = s.msid {
                sdp.push_str(&format!("a=ssrc:{} msid:{msid}\r\n", s.ssrc));
            }
        }
    }

    sdp
}
