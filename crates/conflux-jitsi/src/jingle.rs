//! Pure-Rust XEP-0166 Jingle XML <-> Unified Plan SDP translator for Jitsi Meet (Jicofo/JVB).
//!
//! Translates Jicofo's `session-initiate`, `source-add`, and `source-remove` stanzas into
//! standard RFC 8829 Unified Plan SDP offers for `str0m`, and translates `str0m`'s SDP answers
//! back into Jingle `session-accept` / `source-add` IQ stanzas.

use roxmltree::{Document, Node};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JinglePayloadType {
    pub id: String,
    pub name: String,
    pub clockrate: String,
    pub channels: Option<String>,
    pub params: Vec<(String, String)>,
    pub rtcp_fbs: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JingleHdrExt {
    pub id: String,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JingleCandidate {
    pub foundation: String,
    pub component: String,
    pub protocol: String,
    pub priority: String,
    pub ip: String,
    pub port: String,
    pub cand_type: String,
    pub generation: Option<String>,
    pub rel_addr: Option<String>,
    pub rel_port: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JingleSsrc {
    pub ssrc: String,
    pub cname: Option<String>,
    pub msid: Option<String>,
    pub label: Option<String>,
    pub mslabel: Option<String>,
    pub owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JingleSsrcGroup {
    pub semantics: String,
    pub ssrcs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JingleContent {
    pub name: String,
    pub creator: String,
    pub senders: String,
    pub media: String, // "audio" | "video" | "application"
    pub payload_types: Vec<JinglePayloadType>,
    pub hdrexts: Vec<JingleHdrExt>,
    pub rtcp_mux: bool,
    pub ssrcs: Vec<JingleSsrc>,
    pub ssrc_groups: Vec<JingleSsrcGroup>,
    pub ice_ufrag: String,
    pub ice_pwd: String,
    pub fingerprint_hash: String,
    pub fingerprint_val: String,
    pub fingerprint_setup: String,
    pub candidates: Vec<JingleCandidate>,
    pub sctp_port: Option<u16>,
    pub sctp_max_msg_size: Option<u32>,
    pub colibri_ws_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JingleStanza {
    pub iq_id: String,
    pub from: String,
    pub to: String,
    pub action: String,
    pub sid: String,
    pub initiator: String,
    pub bundle_mids: Vec<String>,
    pub contents: Vec<JingleContent>,
}

/// Parses an incoming XMPP `<iq><jingle ...>` XML stanza.
pub fn parse_jingle_iq(xml: &str) -> Option<JingleStanza> {
    let doc = Document::parse(xml).ok()?;
    let iq = doc.root_element();
    if iq.tag_name().name() != "iq" {
        return None;
    }
    let jingle = iq
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "jingle")?;
    let iq_id = iq.attribute("id").unwrap_or("").to_string();
    let from = iq.attribute("from").unwrap_or("").to_string();
    let to = iq.attribute("to").unwrap_or("").to_string();
    let action = jingle.attribute("action").unwrap_or("").to_string();
    let sid = jingle.attribute("sid").unwrap_or("").to_string();
    let initiator = jingle.attribute("initiator").unwrap_or(&from).to_string();

    let mut bundle_mids = Vec::new();
    for g in jingle
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "group")
    {
        if g.attribute("semantics") == Some("BUNDLE") {
            for c in g
                .children()
                .filter(|n| n.is_element() && n.tag_name().name() == "content")
            {
                if let Some(name) = c.attribute("name") {
                    bundle_mids.push(name.to_string());
                }
            }
        }
    }

    let mut contents = Vec::new();
    for c in jingle
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "content")
    {
        if let Some(parsed) = parse_jingle_content(c) {
            contents.push(parsed);
        }
    }

    // Decode Jicofo `http://jitsi.org/json-encoded-sources` `<json-message>` payloads
    // (`{"sources": { "<owner>": [videoSources, videoGroups, audioSources, audioGroups?] }}`).
    for jm in jingle
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "json-message")
    {
        if let Some(raw_json) = jm.text() {
            merge_json_encoded_sources(raw_json, &mut contents);
        }
    }

    Some(JingleStanza {
        iq_id,
        from,
        to,
        action,
        sid,
        initiator,
        bundle_mids,
        contents,
    })
}

fn ensure_media_content<'a>(
    contents: &'a mut Vec<JingleContent>,
    media: &str,
) -> &'a mut JingleContent {
    if let Some(pos) = contents.iter().position(|c| c.media == media) {
        return &mut contents[pos];
    }
    contents.push(JingleContent {
        name: media.to_string(),
        creator: "initiator".to_string(),
        senders: "both".to_string(),
        media: media.to_string(),
        payload_types: Vec::new(),
        hdrexts: Vec::new(),
        rtcp_mux: true,
        ssrcs: Vec::new(),
        ssrc_groups: Vec::new(),
        ice_ufrag: String::new(),
        ice_pwd: String::new(),
        fingerprint_hash: String::new(),
        fingerprint_val: String::new(),
        fingerprint_setup: "actpass".to_string(),
        candidates: Vec::new(),
        sctp_port: None,
        sctp_max_msg_size: None,
        colibri_ws_url: None,
    });
    contents.last_mut().unwrap()
}

fn merge_json_encoded_sources(raw_json: &str, contents: &mut Vec<JingleContent>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json.trim()) else {
        return;
    };
    let Some(sources_obj) = val.get("sources").and_then(|v| v.as_object()) else {
        return;
    };

    let parse_src_list = |arr: &[serde_json::Value], owner: &str| -> Vec<JingleSsrc> {
        let mut out = Vec::new();
        for item in arr {
            let Some(ssrc_val) = item.get("s") else {
                continue;
            };
            let ssrc = match ssrc_val {
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::String(s) if !s.is_empty() => s.clone(),
                _ => continue,
            };
            let msid = item.get("m").and_then(|v| v.as_str()).map(str::to_string);
            let label = item.get("n").and_then(|v| v.as_str()).map(str::to_string);
            out.push(JingleSsrc {
                ssrc,
                cname: None,
                msid,
                label,
                mslabel: None,
                owner: Some(owner.to_string()),
            });
        }
        out
    };

    let parse_grp_list = |arr: &[serde_json::Value]| -> Vec<JingleSsrcGroup> {
        let mut out = Vec::new();
        for item in arr {
            let Some(parts) = item.as_array() else {
                continue;
            };
            if parts.len() < 2 {
                continue;
            }
            let Some(tag) = parts[0].as_str() else {
                continue;
            };
            let semantics = match tag {
                "f" | "F" => "FID".to_string(),
                "s" | "S" => "SIM".to_string(),
                other => other.to_ascii_uppercase(),
            };
            let ssrcs: Vec<String> = parts[1..]
                .iter()
                .filter_map(|v| match v {
                    serde_json::Value::Number(n) => Some(n.to_string()),
                    serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
                    _ => None,
                })
                .collect();
            if !ssrcs.is_empty() {
                out.push(JingleSsrcGroup { semantics, ssrcs });
            }
        }
        out
    };

    for (owner, tuple_val) in sources_obj {
        let Some(tuple) = tuple_val.as_array() else {
            continue;
        };
        if let Some(v_srcs) = tuple.first().and_then(|v| v.as_array())
            && !v_srcs.is_empty()
        {
            let parsed = parse_src_list(v_srcs, owner);
            if !parsed.is_empty() {
                ensure_media_content(contents, "video").ssrcs.extend(parsed);
            }
        }
        if let Some(v_grps) = tuple.get(1).and_then(|v| v.as_array())
            && !v_grps.is_empty()
        {
            let parsed = parse_grp_list(v_grps);
            if !parsed.is_empty() {
                ensure_media_content(contents, "video")
                    .ssrc_groups
                    .extend(parsed);
            }
        }
        if let Some(a_srcs) = tuple.get(2).and_then(|v| v.as_array())
            && !a_srcs.is_empty()
        {
            let parsed = parse_src_list(a_srcs, owner);
            if !parsed.is_empty() {
                ensure_media_content(contents, "audio").ssrcs.extend(parsed);
            }
        }
        if let Some(a_grps) = tuple.get(3).and_then(|v| v.as_array())
            && !a_grps.is_empty()
        {
            let parsed = parse_grp_list(a_grps);
            if !parsed.is_empty() {
                ensure_media_content(contents, "audio")
                    .ssrc_groups
                    .extend(parsed);
            }
        }
    }
}

fn parse_jingle_content(c: Node<'_, '_>) -> Option<JingleContent> {
    let name = c.attribute("name")?.to_string();
    let creator = c.attribute("creator").unwrap_or("initiator").to_string();
    let senders = c.attribute("senders").unwrap_or("both").to_string();

    let desc = c
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "description");
    let transport = c
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "transport");

    let mut media = desc
        .and_then(|d| d.attribute("media"))
        .map(str::to_string)
        .unwrap_or_else(|| {
            if name.eq_ignore_ascii_case("data") || name.eq_ignore_ascii_case("application") {
                "application".to_string()
            } else if name.to_ascii_lowercase().contains("video") {
                "video".to_string()
            } else {
                "audio".to_string()
            }
        });

    let mut payload_types = Vec::new();
    let mut hdrexts = Vec::new();
    let mut rtcp_mux = false;
    let mut ssrcs = Vec::new();
    let mut ssrc_groups = Vec::new();

    if let Some(d) = desc {
        if d.attribute("media").is_none()
            && d.tag_name()
                .namespace()
                .is_some_and(|ns| ns.contains("datachannel"))
        {
            media = "application".to_string();
        }
        for child in d.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "payload-type" => {
                    let Some(id) = child.attribute("id") else {
                        continue;
                    };
                    let Some(pt_name) = child.attribute("name") else {
                        continue;
                    };
                    let clockrate = child.attribute("clockrate").unwrap_or("90000").to_string();
                    let channels = child.attribute("channels").map(str::to_string);
                    let mut params = Vec::new();
                    let mut rtcp_fbs = Vec::new();
                    for sub in child.children().filter(|n| n.is_element()) {
                        match sub.tag_name().name() {
                            "parameter" => {
                                if let (Some(k), Some(v)) =
                                    (sub.attribute("name"), sub.attribute("value"))
                                {
                                    params.push((k.to_string(), v.to_string()));
                                }
                            }
                            "rtcp-fb" => {
                                if let Some(t) = sub.attribute("type") {
                                    rtcp_fbs.push((
                                        t.to_string(),
                                        sub.attribute("subtype").map(str::to_string),
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                    payload_types.push(JinglePayloadType {
                        id: id.to_string(),
                        name: pt_name.to_string(),
                        clockrate,
                        channels,
                        params,
                        rtcp_fbs,
                    });
                }
                "rtp-hdrext" => {
                    if let (Some(id), Some(uri)) = (child.attribute("id"), child.attribute("uri")) {
                        hdrexts.push(JingleHdrExt {
                            id: id.to_string(),
                            uri: uri.to_string(),
                        });
                    }
                }
                "rtcp-mux" => {
                    rtcp_mux = true;
                }
                "source" => {
                    if let Some(ssrc) = child.attribute("ssrc") {
                        let mut s = JingleSsrc {
                            ssrc: ssrc.to_string(),
                            cname: None,
                            msid: None,
                            label: None,
                            mslabel: None,
                            owner: None,
                        };
                        for sub in child.children().filter(|n| n.is_element()) {
                            match sub.tag_name().name() {
                                "parameter" => {
                                    let k = sub.attribute("name").unwrap_or("");
                                    let v = sub.attribute("value").unwrap_or("").to_string();
                                    match k {
                                        "cname" => s.cname = Some(v),
                                        "msid" => s.msid = Some(v),
                                        "label" => s.label = Some(v),
                                        "mslabel" => s.mslabel = Some(v),
                                        _ => {}
                                    }
                                }
                                "ssrc-info" => {
                                    if let Some(o) = sub.attribute("owner") {
                                        s.owner = Some(o.to_string());
                                    }
                                }
                                _ => {}
                            }
                        }
                        ssrcs.push(s);
                    }
                }
                "ssrc-group" => {
                    if let Some(sem) = child.attribute("semantics") {
                        let group_ssrcs: Vec<String> = child
                            .children()
                            .filter(|n| n.is_element() && n.tag_name().name() == "source")
                            .filter_map(|n| n.attribute("ssrc").map(str::to_string))
                            .collect();
                        if !group_ssrcs.is_empty() {
                            ssrc_groups.push(JingleSsrcGroup {
                                semantics: sem.to_string(),
                                ssrcs: group_ssrcs,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut ice_ufrag = String::new();
    let mut ice_pwd = String::new();
    let mut fingerprint_hash = String::new();
    let mut fingerprint_val = String::new();
    let mut fingerprint_setup = "actpass".to_string();
    let mut candidates = Vec::new();
    let mut sctp_port = None;
    let mut sctp_max_msg_size = None;
    let mut colibri_ws_url = None;

    if let Some(tr) = transport {
        ice_ufrag = tr.attribute("ufrag").unwrap_or("").to_string();
        ice_pwd = tr.attribute("pwd").unwrap_or("").to_string();
        for child in tr.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "fingerprint" => {
                    fingerprint_hash = child.attribute("hash").unwrap_or("sha-256").to_string();
                    fingerprint_setup = child.attribute("setup").unwrap_or("actpass").to_string();
                    fingerprint_val = child.text().unwrap_or("").trim().to_string();
                }
                "candidate" => {
                    if let (Some(ip), Some(port)) = (child.attribute("ip"), child.attribute("port"))
                    {
                        candidates.push(JingleCandidate {
                            foundation: child.attribute("foundation").unwrap_or("1").to_string(),
                            component: child.attribute("component").unwrap_or("1").to_string(),
                            protocol: child
                                .attribute("protocol")
                                .unwrap_or("udp")
                                .to_ascii_lowercase(),
                            priority: child
                                .attribute("priority")
                                .unwrap_or("2113937151")
                                .to_string(),
                            ip: ip.to_string(),
                            port: port.to_string(),
                            cand_type: child.attribute("type").unwrap_or("host").to_string(),
                            generation: child.attribute("generation").map(str::to_string),
                            rel_addr: child.attribute("rel-addr").map(str::to_string),
                            rel_port: child.attribute("rel-port").map(str::to_string),
                        });
                    }
                }
                "web-socket" => {
                    if let Some(url) = child.attribute("url")
                        && !url.trim().is_empty()
                    {
                        colibri_ws_url = Some(url.trim().to_string());
                    }
                }
                "sctpmap" | "sctp" => {
                    media = "application".to_string();
                    if let Some(num) = child
                        .attribute("number")
                        .or_else(|| child.attribute("port"))
                        .and_then(|s| s.parse::<u16>().ok())
                    {
                        sctp_port = Some(num);
                    }
                    if let Some(ms) = child
                        .attribute("max-message-size")
                        .and_then(|s| s.parse::<u32>().ok())
                    {
                        sctp_max_msg_size = Some(ms);
                    }
                }
                _ => {}
            }
        }
    }

    Some(JingleContent {
        name,
        creator,
        senders,
        media,
        payload_types,
        hdrexts,
        rtcp_mux,
        ssrcs,
        ssrc_groups,
        ice_ufrag,
        ice_pwd,
        fingerprint_hash,
        fingerprint_val,
        fingerprint_setup,
        candidates,
        sctp_port,
        sctp_max_msg_size,
        colibri_ws_url,
    })
}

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

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Converts `str0m`'s Unified Plan SDP Answer back into a Jingle `session-accept` `<iq>` stanza
/// ready to send to `jingle.from` (Jicofo).
pub fn sdp_answer_to_jingle_accept(
    answer_sdp: &str,
    iq_id: &str,
    offer: &JingleStanza,
    our_jid: &str,
) -> String {
    // Parse answer SDP per m-section
    struct AnsSection {
        media: String,
        mid: String,
        ice_ufrag: String,
        ice_pwd: String,
        fp_hash: String,
        fp_val: String,
        fp_setup: String,
        candidates: Vec<Vec<String>>,
        rtpmaps: Vec<(String, String, String, Option<String>)>,
        fmtps: Vec<(String, String)>,
        rtcp_fbs: Vec<(String, String, Option<String>)>,
        hdrexts: Vec<(String, String)>,
        ssrcs: Vec<(String, String, Option<String>)>,
        ssrc_groups: Vec<(String, Vec<String>)>,
        section_msid: Option<String>,
        sctp_port: Option<String>,
    }

    let mut sections: Vec<AnsSection> = Vec::new();
    let mut sess_ufrag = String::new();
    let mut sess_pwd = String::new();
    let mut sess_fp_hash = String::new();
    let mut sess_fp_val = String::new();
    let mut sess_fp_setup = "active".to_string();

    for raw_line in answer_sdp.lines() {
        let line = raw_line.trim();
        if let Some(m) = line.strip_prefix("m=") {
            let media = m.split_whitespace().next().unwrap_or("audio").to_string();
            sections.push(AnsSection {
                media,
                mid: String::new(),
                ice_ufrag: sess_ufrag.clone(),
                ice_pwd: sess_pwd.clone(),
                fp_hash: sess_fp_hash.clone(),
                fp_val: sess_fp_val.clone(),
                fp_setup: sess_fp_setup.clone(),
                candidates: Vec::new(),
                rtpmaps: Vec::new(),
                fmtps: Vec::new(),
                rtcp_fbs: Vec::new(),
                hdrexts: Vec::new(),
                ssrcs: Vec::new(),
                ssrc_groups: Vec::new(),
                section_msid: None,
                sctp_port: None,
            });
            continue;
        }
        let Some(cur) = sections.last_mut() else {
            if let Some(v) = line.strip_prefix("a=ice-ufrag:") {
                sess_ufrag = v.to_string();
            } else if let Some(v) = line.strip_prefix("a=ice-pwd:") {
                sess_pwd = v.to_string();
            } else if let Some(v) = line.strip_prefix("a=fingerprint:") {
                let mut sp = v.split_whitespace();
                sess_fp_hash = sp.next().unwrap_or("sha-256").to_string();
                sess_fp_val = sp.next().unwrap_or("").to_string();
            } else if let Some(v) = line.strip_prefix("a=setup:") {
                sess_fp_setup = v.to_string();
            }
            continue;
        };

        if let Some(v) = line.strip_prefix("a=mid:") {
            cur.mid = v.to_string();
        } else if let Some(v) = line.strip_prefix("a=ice-ufrag:") {
            cur.ice_ufrag = v.to_string();
        } else if let Some(v) = line.strip_prefix("a=ice-pwd:") {
            cur.ice_pwd = v.to_string();
        } else if let Some(v) = line.strip_prefix("a=fingerprint:") {
            let mut sp = v.split_whitespace();
            cur.fp_hash = sp.next().unwrap_or("sha-256").to_string();
            cur.fp_val = sp.next().unwrap_or("").to_string();
        } else if let Some(v) = line.strip_prefix("a=setup:") {
            cur.fp_setup = v.to_string();
        } else if let Some(v) = line.strip_prefix("a=sctp-port:") {
            cur.sctp_port = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("a=msid:") {
            cur.section_msid = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("a=candidate:") {
            cur.candidates
                .push(v.split_whitespace().map(str::to_string).collect());
        } else if let Some(v) = line.strip_prefix("a=rtpmap:") {
            if let Some((pt, rest)) = v.split_once(' ') {
                let parts: Vec<&str> = rest.split('/').collect();
                if parts.len() >= 2 {
                    cur.rtpmaps.push((
                        pt.to_string(),
                        parts[0].to_string(),
                        parts[1].to_string(),
                        parts.get(2).map(|s| (*s).to_string()),
                    ));
                }
            }
        } else if let Some(v) = line.strip_prefix("a=fmtp:") {
            if let Some((pt, rest)) = v.split_once(' ') {
                cur.fmtps.push((pt.to_string(), rest.to_string()));
            }
        } else if let Some(v) = line.strip_prefix("a=rtcp-fb:") {
            let parts: Vec<&str> = v.split_whitespace().collect();
            if parts.len() >= 2 {
                cur.rtcp_fbs.push((
                    parts[0].to_string(),
                    parts[1].to_string(),
                    parts.get(2).map(|s| (*s).to_string()),
                ));
            }
        } else if let Some(v) = line.strip_prefix("a=extmap:") {
            let mut sp = v.split_whitespace();
            if let (Some(id), Some(uri)) = (sp.next(), sp.next()) {
                let clean_id = id.split('/').next().unwrap_or(id);
                cur.hdrexts.push((clean_id.to_string(), uri.to_string()));
            }
        } else if let Some(v) = line.strip_prefix("a=ssrc-group:") {
            let mut parts = v.split_whitespace();
            if let Some(sem) = parts.next() {
                let ssrcs: Vec<String> = parts.map(str::to_string).collect();
                if !ssrcs.is_empty() {
                    cur.ssrc_groups.push((sem.to_string(), ssrcs));
                }
            }
        } else if let Some(v) = line.strip_prefix("a=ssrc:")
            && let Some((ssrc, attr)) = v.split_once(' ')
        {
            if let Some(cname) = attr.strip_prefix("cname:") {
                if let Some(existing) = cur.ssrcs.iter_mut().find(|(s, _, _)| s == ssrc) {
                    existing.1 = cname.to_string();
                } else {
                    cur.ssrcs.push((ssrc.to_string(), cname.to_string(), None));
                }
            } else if let Some(msid) = attr.strip_prefix("msid:") {
                if let Some(existing) = cur.ssrcs.iter_mut().find(|(s, _, _)| s == ssrc) {
                    existing.2 = Some(msid.to_string());
                } else {
                    cur.ssrcs.push((
                        ssrc.to_string(),
                        "jitsi".to_string(),
                        Some(msid.to_string()),
                    ));
                }
            }
        }
    }

    let mut xml = String::with_capacity(4096);
    xml.push_str(&format!(
        "<iq id=\"{}\" to=\"{}\" type=\"set\" xmlns=\"jabber:client\">",
        xml_escape(iq_id),
        xml_escape(&offer.from)
    ));
    xml.push_str(&format!(
        "<jingle action=\"session-accept\" initiator=\"{}\" responder=\"{}\" sid=\"{}\" xmlns=\"urn:xmpp:jingle:1\">",
        xml_escape(&offer.initiator),
        xml_escape(our_jid),
        xml_escape(&offer.sid)
    ));

    if !offer.bundle_mids.is_empty() {
        xml.push_str("<group semantics=\"BUNDLE\" xmlns=\"urn:xmpp:jingle:apps:grouping:0\">");
        for m in &offer.bundle_mids {
            xml.push_str(&format!("<content name=\"{}\"/>", xml_escape(m)));
        }
        xml.push_str("</group>");
    }

    for (idx, oc) in offer.contents.iter().enumerate() {
        let sec = sections
            .iter()
            .find(|s| !s.mid.is_empty() && s.mid == oc.name)
            .or_else(|| sections.get(idx));
        let Some(sec) = sec else {
            continue;
        };

        xml.push_str(&format!(
            "<content creator=\"{}\" name=\"{}\" senders=\"both\">",
            xml_escape(&oc.creator),
            xml_escape(&oc.name)
        ));

        if sec.media == "application" {
            xml.push_str("<description xmlns=\"urn:xmpp:jingle:apps:datachannel:0\"/>");
        } else {
            xml.push_str(&format!(
                "<description media=\"{}\" xmlns=\"urn:xmpp:jingle:apps:rtp:1\">",
                xml_escape(&sec.media)
            ));
            for (pt, name, rate, ch) in &sec.rtpmaps {
                xml.push_str(&format!(
                    "<payload-type clockrate=\"{}\" id=\"{}\" name=\"{}\"",
                    xml_escape(rate),
                    xml_escape(pt),
                    xml_escape(name)
                ));
                if let Some(c) = ch {
                    xml.push_str(&format!(" channels=\"{}\"", xml_escape(c)));
                }
                xml.push('>');
                for (fpt, fval) in &sec.fmtps {
                    if fpt == pt {
                        for kv in fval.split(';') {
                            let kv = kv.trim();
                            if let Some((k, v)) = kv.split_once('=') {
                                xml.push_str(&format!(
                                    "<parameter name=\"{}\" value=\"{}\"/>",
                                    xml_escape(k.trim()),
                                    xml_escape(v.trim())
                                ));
                            } else if !kv.is_empty() {
                                xml.push_str(&format!(
                                    "<parameter name=\"\" value=\"{}\"/>",
                                    xml_escape(kv)
                                ));
                            }
                        }
                    }
                }
                for (fb_pt, fb_t, fb_sub) in &sec.rtcp_fbs {
                    if fb_pt == pt {
                        if let Some(sub) = fb_sub {
                            xml.push_str(&format!(
                                "<rtcp-fb subtype=\"{}\" type=\"{}\" xmlns=\"urn:xmpp:jingle:apps:rtp:rtcp-fb:0\"/>",
                                xml_escape(sub),
                                xml_escape(fb_t)
                            ));
                        } else {
                            xml.push_str(&format!(
                                "<rtcp-fb type=\"{}\" xmlns=\"urn:xmpp:jingle:apps:rtp:rtcp-fb:0\"/>",
                                xml_escape(fb_t)
                            ));
                        }
                    }
                }
                xml.push_str("</payload-type>");
            }
            for (eid, uri) in &sec.hdrexts {
                xml.push_str(&format!(
                    "<rtp-hdrext id=\"{}\" uri=\"{}\" xmlns=\"urn:xmpp:jingle:apps:rtp:rtp-hdrext:0\"/>",
                    xml_escape(eid),
                    xml_escape(uri)
                ));
            }
            // Match lib-jitsi-meet source naming `<endpointId>-a0` / `<endpointId>-v0`:
            // Prosody anonymous JIDs have UUID localparts whose first 8 hex chars equal the
            // MUC endpoint ID (`ad36654a-156f-...` -> `ad36654a`), whereas the XMPP resourcepart
            // after `/` is the server-assigned resource (`esKJ8PlHr86a`), NOT the endpoint ID.
            let ep_id = offer
                .to
                .split('@')
                .next()
                .filter(|local| local.len() >= 8 && local.contains('-'))
                .and_then(|local| local.split('-').next())
                .filter(|p| !p.is_empty())
                .or_else(|| offer.to.rsplit('/').next().filter(|s| !s.is_empty()));
            let source_name_attr = match (ep_id, sec.media.as_str()) {
                (Some(ep), "audio") => format!(" name=\"{}-a0\"", xml_escape(ep)),
                (Some(ep), "video") => {
                    format!(" name=\"{}-v0\" videoType=\"camera\"", xml_escape(ep))
                }
                _ => String::new(),
            };
            for (ssrc, cname, msid) in &sec.ssrcs {
                xml.push_str(&format!(
                    "<source{source_name_attr} ssrc=\"{}\" xmlns=\"urn:xmpp:jingle:apps:rtp:ssma:0\">",
                    xml_escape(ssrc)
                ));
                xml.push_str(&format!(
                    "<parameter name=\"cname\" value=\"{}\"/>",
                    xml_escape(cname)
                ));
                if let Some(ms) = msid.as_ref().or(sec.section_msid.as_ref()) {
                    xml.push_str(&format!(
                        "<parameter name=\"msid\" value=\"{}\"/>",
                        xml_escape(ms)
                    ));
                }
                xml.push_str("</source>");
            }
            // Synthesize Jitsi's Plan-B `<ssrc-group semantics="SIM">` when `str0m` answered
            // multi-layer simulcast (`a=simulcast:send q;h;f` -> 2..3 primary video SSRCs),
            // emitting groups in Chrome/lib-jitsi-meet order `[FID[0], SIM, FID[1], FID[2]]`.
            let has_sim_group = sec
                .ssrc_groups
                .iter()
                .any(|(sem, _)| sem.eq_ignore_ascii_case("SIM"));
            let synth_sim_ssrcs: Vec<&str> = if sec.media == "video" && !has_sim_group {
                let fid_primaries: Vec<&str> = sec
                    .ssrc_groups
                    .iter()
                    .filter(|(sem, list)| sem.eq_ignore_ascii_case("FID") && !list.is_empty())
                    .map(|(_, list)| list[0].as_str())
                    .collect();
                if fid_primaries.len() >= 2 {
                    fid_primaries
                } else if sec.ssrc_groups.is_empty() && sec.ssrcs.len() >= 2 {
                    sec.ssrcs.iter().map(|(s, _, _)| s.as_str()).collect()
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            let mut emitted_synth_sim = false;
            for (g_idx, (sem, group_ssrcs)) in sec.ssrc_groups.iter().enumerate() {
                xml.push_str(&format!(
                    "<ssrc-group semantics=\"{}\" xmlns=\"urn:xmpp:jingle:apps:rtp:ssma:0\">",
                    xml_escape(sem)
                ));
                for s in group_ssrcs {
                    xml.push_str(&format!("<source ssrc=\"{}\"/>", xml_escape(s)));
                }
                xml.push_str("</ssrc-group>");
                if g_idx == 0 && synth_sim_ssrcs.len() >= 2 && !emitted_synth_sim {
                    xml.push_str(
                        "<ssrc-group semantics=\"SIM\" xmlns=\"urn:xmpp:jingle:apps:rtp:ssma:0\">",
                    );
                    for s in &synth_sim_ssrcs {
                        xml.push_str(&format!("<source ssrc=\"{}\"/>", xml_escape(s)));
                    }
                    xml.push_str("</ssrc-group>");
                    emitted_synth_sim = true;
                }
            }
            if synth_sim_ssrcs.len() >= 2 && !emitted_synth_sim {
                xml.push_str(
                    "<ssrc-group semantics=\"SIM\" xmlns=\"urn:xmpp:jingle:apps:rtp:ssma:0\">",
                );
                for s in &synth_sim_ssrcs {
                    xml.push_str(&format!("<source ssrc=\"{}\"/>", xml_escape(s)));
                }
                xml.push_str("</ssrc-group>");
            }
            xml.push_str("<rtcp-mux/>");
            xml.push_str("</description>");
        }

        xml.push_str(&format!(
            "<transport pwd=\"{}\" ufrag=\"{}\" xmlns=\"urn:xmpp:jingle:transports:ice-udp:1\">",
            xml_escape(&sec.ice_pwd),
            xml_escape(&sec.ice_ufrag)
        ));
        if !sec.fp_val.is_empty() {
            xml.push_str(&format!(
                "<fingerprint hash=\"{}\" setup=\"{}\" xmlns=\"urn:xmpp:jingle:apps:dtls:0\">{}</fingerprint>",
                xml_escape(&sec.fp_hash),
                xml_escape(&sec.fp_setup),
                xml_escape(&sec.fp_val)
            ));
        }
        if sec.media == "application" {
            let port = sec.sctp_port.as_deref().unwrap_or("5000");
            xml.push_str(&format!(
                "<sctpmap number=\"{}\" protocol=\"webrtc-datachannel\" xmlns=\"urn:xmpp:jingle:transports:dtls-sctp:1\"/>",
                xml_escape(port)
            ));
        }
        for c in &sec.candidates {
            if c.len() >= 8 {
                let foundation = &c[0];
                let component = &c[1];
                let protocol = c[2].to_ascii_lowercase();
                let priority = &c[3];
                let ip = &c[4];
                let port = &c[5];
                let cand_type = &c[7];
                let mut extra = String::new();
                let mut i = 8usize;
                while i + 1 < c.len() {
                    if c[i] == "raddr" {
                        extra.push_str(&format!(" rel-addr=\"{}\"", xml_escape(&c[i + 1])));
                        i += 2;
                    } else if c[i] == "rport" {
                        extra.push_str(&format!(" rel-port=\"{}\"", xml_escape(&c[i + 1])));
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                xml.push_str(&format!(
                    "<candidate component=\"{}\" foundation=\"{}\" generation=\"0\" ip=\"{}\" network=\"1\" port=\"{}\" priority=\"{}\" protocol=\"{}\" type=\"{}\"{extra}/>",
                    xml_escape(component),
                    xml_escape(foundation),
                    xml_escape(ip),
                    xml_escape(port),
                    xml_escape(priority),
                    xml_escape(&protocol),
                    xml_escape(cand_type),
                ));
            }
        }
        xml.push_str("</transport></content>");
    }

    xml.push_str("</jingle></iq>");
    xml
}

/// Extracts all `a=ssrc:` and `a=ssrc-group:` entries from a specific `a=mid:<target_mid>`
/// section of a Unified Plan SDP (such as `str0m`'s answer for `JITSI_LOCAL_SCREEN_MID`).
pub fn extract_sdp_section_ssrcs(
    sdp: &str,
    target_mid: &str,
) -> (Vec<JingleSsrc>, Vec<JingleSsrcGroup>) {
    let mut in_section = false;
    let mut matched = false;
    let mut sec_lines: Vec<&str> = Vec::new();
    let mut cur_lines: Vec<&str> = Vec::new();
    let mut cur_mid: Option<&str> = None;

    for raw in sdp.lines() {
        let line = raw.trim();
        if line.starts_with("m=") {
            if in_section && cur_mid == Some(target_mid) {
                sec_lines = std::mem::take(&mut cur_lines);
                matched = true;
                break;
            }
            in_section = true;
            cur_lines = vec![line];
            cur_mid = None;
        } else if in_section {
            if let Some(m) = line.strip_prefix("a=mid:") {
                cur_mid = Some(m.trim());
            }
            cur_lines.push(line);
        }
    }
    if !matched && in_section && cur_mid == Some(target_mid) {
        sec_lines = cur_lines;
    }

    let mut ssrcs: Vec<JingleSsrc> = Vec::new();
    let mut groups: Vec<JingleSsrcGroup> = Vec::new();
    let mut section_msid: Option<String> = None;

    for line in sec_lines {
        if let Some(v) = line.strip_prefix("a=msid:") {
            section_msid = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("a=ssrc-group:") {
            let mut parts = v.split_whitespace();
            if let Some(sem) = parts.next() {
                let ids: Vec<String> = parts.map(str::to_string).collect();
                if !ids.is_empty() {
                    groups.push(JingleSsrcGroup {
                        semantics: sem.to_string(),
                        ssrcs: ids,
                    });
                }
            }
        } else if let Some(v) = line.strip_prefix("a=ssrc:")
            && let Some((ssrc_id, attr)) = v.split_once(' ')
        {
            let entry = if let Some(ex) = ssrcs.iter_mut().find(|s| s.ssrc == ssrc_id) {
                ex
            } else {
                ssrcs.push(JingleSsrc {
                    ssrc: ssrc_id.to_string(),
                    cname: None,
                    msid: None,
                    label: None,
                    mslabel: None,
                    owner: None,
                });
                ssrcs.last_mut().expect("just pushed")
            };
            if let Some(cname) = attr.strip_prefix("cname:") {
                entry.cname = Some(cname.to_string());
            } else if let Some(msid) = attr.strip_prefix("msid:") {
                entry.msid = Some(msid.to_string());
            }
        }
    }

    if let Some(ref fallback_msid) = section_msid {
        for s in &mut ssrcs {
            if s.msid.is_none() {
                s.msid = Some(fallback_msid.clone());
            }
        }
    }

    (ssrcs, groups)
}

/// Builds an XEP-0339 Jingle `source-add` or `source-remove` `<iq>` stanza to advertise or
/// retract a secondary outbound video source (e.g. simultaneous screen share) to Jicofo.
#[allow(clippy::too_many_arguments)]
pub fn build_jingle_source_stanza(
    action: &str,
    iq_id: &str,
    offer: &JingleStanza,
    our_jid: &str,
    ssrcs: &[JingleSsrc],
    ssrc_groups: &[JingleSsrcGroup],
    msid_override: Option<&str>,
    source_name: Option<&str>,
    video_type: Option<&str>,
) -> String {
    let vid_content = offer.contents.iter().find(|c| c.media == "video");
    let content_name = vid_content.map(|c| c.name.as_str()).unwrap_or("video");
    let creator = vid_content
        .map(|c| c.creator.as_str())
        .unwrap_or("initiator");

    let mut xml = String::with_capacity(1024);
    xml.push_str(&format!(
        "<iq id=\"{}\" to=\"{}\" type=\"set\" xmlns=\"jabber:client\">",
        xml_escape(iq_id),
        xml_escape(&offer.from)
    ));
    xml.push_str(&format!(
        "<jingle action=\"{}\" initiator=\"{}\" responder=\"{}\" sid=\"{}\" xmlns=\"urn:xmpp:jingle:1\">",
        xml_escape(action),
        xml_escape(&offer.initiator),
        xml_escape(our_jid),
        xml_escape(&offer.sid)
    ));
    xml.push_str(&format!(
        "<content creator=\"{}\" name=\"{}\" senders=\"both\">",
        xml_escape(creator),
        xml_escape(content_name)
    ));
    xml.push_str("<description media=\"video\" xmlns=\"urn:xmpp:jingle:apps:rtp:1\">");
    let name_attr = source_name
        .map(|n| format!(" name=\"{}\"", xml_escape(n)))
        .unwrap_or_default();
    let vtype_attr = video_type
        .map(|vt| format!(" videoType=\"{}\"", xml_escape(vt)))
        .unwrap_or_default();
    for s in ssrcs {
        xml.push_str(&format!(
            "<source{name_attr} ssrc=\"{}\"{vtype_attr} xmlns=\"urn:xmpp:jingle:apps:rtp:ssma:0\">",
            xml_escape(&s.ssrc)
        ));
        let cname = s.cname.as_deref().unwrap_or("conflux");
        xml.push_str(&format!(
            "<parameter name=\"cname\" value=\"{}\"/>",
            xml_escape(cname)
        ));
        if let Some(msid) = msid_override.or(s.msid.as_deref()) {
            xml.push_str(&format!(
                "<parameter name=\"msid\" value=\"{}\"/>",
                xml_escape(msid)
            ));
        }
        xml.push_str("</source>");
    }
    for grp in ssrc_groups {
        xml.push_str(&format!(
            "<ssrc-group semantics=\"{}\" xmlns=\"urn:xmpp:jingle:apps:rtp:ssma:0\">",
            xml_escape(&grp.semantics)
        ));
        for s in &grp.ssrcs {
            xml.push_str(&format!("<source ssrc=\"{}\"/>", xml_escape(s)));
        }
        xml.push_str("</ssrc-group>");
    }
    xml.push_str("</description></content></jingle></iq>");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_jingle_session_initiate_to_unified_plan_sdp_and_back() {
        let sample_iq = r#"
<iq id="iq-1" from="room@muc.meet.jitsi/focus" to="me@meet.jitsi/res" type="set" xmlns="jabber:client">
  <jingle action="session-initiate" initiator="room@muc.meet.jitsi/focus" sid="sid-123" xmlns="urn:xmpp:jingle:1">
    <group semantics="BUNDLE" xmlns="urn:xmpp:jingle:apps:grouping:0">
      <content name="audio"/>
      <content name="video"/>
      <content name="data"/>
    </group>
    <content creator="initiator" name="audio" senders="both">
      <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
        <payload-type id="111" name="opus" clockrate="48000" channels="2">
          <parameter name="minptime" value="10"/>
          <parameter name="useinbandfec" value="1"/>
        </payload-type>
        <rtcp-mux/>
      </description>
      <transport ufrag="u123" pwd="p456789012345678901234" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB:CC</fingerprint>
        <candidate foundation="1" component="1" protocol="udp" priority="2113937151" ip="127.0.0.1" port="10000" type="host"/>
      </transport>
    </content>
    <content creator="initiator" name="video" senders="both">
      <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
        <payload-type id="100" name="VP8" clockrate="90000">
          <rtcp-fb type="nack" subtype="pli" xmlns="urn:xmpp:jingle:apps:rtp:rtcp-fb:0"/>
        </payload-type>
        <rtcp-mux/>
      </description>
      <transport ufrag="u123" pwd="p456789012345678901234" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB:CC</fingerprint>
      </transport>
    </content>
    <content creator="initiator" name="data" senders="both">
      <transport ufrag="u123" pwd="p456789012345678901234" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB:CC</fingerprint>
        <sctpmap number="5000" protocol="webrtc-datachannel" xmlns="urn:xmpp:jingle:transports:dtls-sctp:1"/>
      </transport>
    </content>
  </jingle>
</iq>"#;

        let parsed = parse_jingle_iq(sample_iq).expect("parse jingle IQ");
        assert_eq!(parsed.action, "session-initiate");
        assert_eq!(parsed.sid, "sid-123");
        assert_eq!(parsed.contents.len(), 3);

        let sdp = jingle_to_sdp_offer(&parsed);
        assert!(sdp.contains("a=group:BUNDLE audio video data"));
        assert!(sdp.contains("m=audio 9 UDP/TLS/RTP/SAVPF 111"));
        assert!(sdp.contains("a=rtpmap:111 opus/48000/2"));
        assert!(sdp.contains("m=video 9 UDP/TLS/RTP/SAVPF 100"));
        assert!(sdp.contains("m=application 9 UDP/DTLS/SCTP webrtc-datachannel"));
        assert!(sdp.contains("a=candidate:1 1 udp 2113937151 127.0.0.1 10000 typ host"));

        let accept_xml = sdp_answer_to_jingle_accept(&sdp, "acc-1", &parsed, "me@meet.jitsi/res");
        let reparsed = parse_jingle_iq(&accept_xml).expect("reparse session-accept");
        assert_eq!(reparsed.action, "session-accept");
        assert_eq!(reparsed.contents.len(), 3);
    }

    #[test]
    fn jingle_simulcast_offer_and_plan_b_sim_accept_roundtrip() {
        let sample_iq = r#"
<iq id="iq-2" from="room@muc.meet.jitsi/focus" to="me@meet.jitsi/res" type="set" xmlns="jabber:client">
  <jingle action="session-initiate" initiator="room@muc.meet.jitsi/focus" sid="sid-sim" xmlns="urn:xmpp:jingle:1">
    <group semantics="BUNDLE" xmlns="urn:xmpp:jingle:apps:grouping:0">
      <content name="audio"/>
      <content name="video"/>
    </group>
    <content creator="initiator" name="audio" senders="both">
      <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
        <payload-type id="111" name="opus" clockrate="48000" channels="2"/>
        <rtcp-mux/>
      </description>
      <transport ufrag="u1" pwd="p1234567890123456789012" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB:CC</fingerprint>
      </transport>
    </content>
    <content creator="initiator" name="video" senders="both">
      <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
        <payload-type id="100" name="VP8" clockrate="90000"/>
        <payload-type id="96" name="rtx" clockrate="90000"><parameter name="apt" value="100"/></payload-type>
        <rtcp-mux/>
      </description>
      <transport ufrag="u1" pwd="p1234567890123456789012" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB:CC</fingerprint>
      </transport>
    </content>
  </jingle>
</iq>"#;
        let offer = parse_jingle_iq(sample_iq).expect("parse offer");
        let remote_sim_track = UnifiedPlanRemoteTrack {
            mid: "rv-1".to_string(),
            media: "video".to_string(),
            ssrcs: vec![
                JingleSsrc {
                    ssrc: "1001".into(),
                    cname: Some("c1".into()),
                    msid: Some("s1 t1".into()),
                    label: None,
                    mslabel: None,
                    owner: Some("peer1".into()),
                },
                JingleSsrc {
                    ssrc: "1002".into(),
                    cname: Some("c1".into()),
                    msid: Some("s1 t1".into()),
                    label: None,
                    mslabel: None,
                    owner: Some("peer1".into()),
                },
                JingleSsrc {
                    ssrc: "1003".into(),
                    cname: Some("c1".into()),
                    msid: Some("s1 t1".into()),
                    label: None,
                    mslabel: None,
                    owner: Some("peer1".into()),
                },
                JingleSsrc {
                    ssrc: "2001".into(),
                    cname: Some("c1".into()),
                    msid: Some("s1 t1".into()),
                    label: None,
                    mslabel: None,
                    owner: Some("peer1".into()),
                },
            ],
            ssrc_groups: vec![
                JingleSsrcGroup {
                    semantics: "SIM".into(),
                    ssrcs: vec!["1001".into(), "1002".into(), "1003".into()],
                },
                JingleSsrcGroup {
                    semantics: "FID".into(),
                    ssrcs: vec!["1001".into(), "2001".into()],
                },
            ],
            active: true,
        };
        let rids = ["q", "h", "f"];
        let sdp = jingle_to_unified_plan_sdp_with_simulcast(&offer, &[remote_sim_track], &rids);
        assert!(sdp.contains("a=rid:q recv"));
        assert!(sdp.contains("a=rid:h recv"));
        assert!(sdp.contains("a=rid:f recv"));
        assert!(sdp.contains("a=simulcast:recv q;h;f"));
        assert!(sdp.contains("urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id"));
        // Remote SIM track collapses cleanly to primary SSRC 1001 + FID RTX 2001 (no SIM in Unified Plan)
        assert!(sdp.contains("a=ssrc:1001 cname:c1"));
        assert!(sdp.contains("a=ssrc-group:FID 1001 2001"));
        assert!(!sdp.contains("a=ssrc-group:SIM"));

        // Simulated str0m answer SDP containing 3 FID groups for q/h/f -> Jingle session-accept
        // must synthesize `<ssrc-group semantics="SIM">` with all 3 primary SSRCs.
        let answer_sdp = "\
v=0\r\n\
o=- 0 0 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE audio video\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 127.0.0.1\r\n\
a=mid:audio\r\n\
a=ice-ufrag:au\r\n\
a=ice-pwd:ap123456789012345678901\r\n\
a=fingerprint:sha-256 11:22:33\r\n\
a=setup:active\r\n\
a=rtpmap:111 opus/48000/2\r\n\
a=ssrc:5000 cname:conflux\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 100 96\r\n\
c=IN IP4 127.0.0.1\r\n\
a=mid:video\r\n\
a=ice-ufrag:au\r\n\
a=ice-pwd:ap123456789012345678901\r\n\
a=fingerprint:sha-256 11:22:33\r\n\
a=setup:active\r\n\
a=rtpmap:100 VP8/90000\r\n\
a=rtpmap:96 rtx/90000\r\n\
a=ssrc-group:FID 6001 7001\r\n\
a=ssrc-group:FID 6002 7002\r\n\
a=ssrc-group:FID 6003 7003\r\n\
a=ssrc:6001 cname:conflux\r\n\
a=ssrc:7001 cname:conflux\r\n\
a=ssrc:6002 cname:conflux\r\n\
a=ssrc:7002 cname:conflux\r\n\
a=ssrc:6003 cname:conflux\r\n\
a=ssrc:7003 cname:conflux\r\n";

        let accept_xml =
            sdp_answer_to_jingle_accept(answer_sdp, "acc-sim", &offer, "me@meet.jitsi/res");
        let parsed_acc = parse_jingle_iq(&accept_xml).expect("parse session-accept");
        let vid = parsed_acc
            .contents
            .iter()
            .find(|c| c.media == "video")
            .expect("video content");
        let sim_group = vid
            .ssrc_groups
            .iter()
            .find(|g| g.semantics == "SIM")
            .expect("synthesized SIM ssrc-group");
        assert_eq!(sim_group.ssrcs, vec!["6001", "6002", "6003"]);
        let fid_count = vid
            .ssrc_groups
            .iter()
            .filter(|g| g.semantics == "FID")
            .count();
        assert_eq!(fid_count, 3);
    }

    #[test]
    fn builds_secondary_local_screen_sdp_and_jingle_source_add_remove_stanzas() {
        let iq = r#"
<iq id="iq-scr" from="room@muc.meet.jitsi/focus" to="me@meet.jitsi/res" type="set" xmlns="jabber:client">
  <jingle action="session-initiate" initiator="room@muc.meet.jitsi/focus" sid="sid-scr" xmlns="urn:xmpp:jingle:1">
    <group semantics="BUNDLE" xmlns="urn:xmpp:jingle:apps:grouping:0">
      <content name="audio"/>
      <content name="video"/>
    </group>
    <content creator="initiator" name="audio" senders="both">
      <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
        <payload-type id="111" name="opus" clockrate="48000" channels="2"/>
        <rtcp-mux/>
      </description>
      <transport ufrag="u1" pwd="p123456789012345678901" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB</fingerprint>
      </transport>
    </content>
    <content creator="initiator" name="video" senders="both">
      <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
        <payload-type id="100" name="VP8" clockrate="90000"/>
        <rtcp-mux/>
      </description>
      <transport ufrag="u1" pwd="p123456789012345678901" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB</fingerprint>
      </transport>
    </content>
  </jingle>
</iq>"#;
        let offer = parse_jingle_iq(iq).expect("parse offer");
        let sdp_active = jingle_to_unified_plan_sdp_full(&offer, &[], &["q", "h", "f"], Some(true));
        assert!(sdp_active.contains(&format!(
            "a=group:BUNDLE audio video {JITSI_LOCAL_SCREEN_MID}"
        )));
        assert!(sdp_active.contains(&format!("a=mid:{JITSI_LOCAL_SCREEN_MID}\r\na=recvonly\r\n")));

        let sdp_inactive =
            jingle_to_unified_plan_sdp_full(&offer, &[], &["q", "h", "f"], Some(false));
        assert!(
            sdp_inactive.contains(&format!("a=mid:{JITSI_LOCAL_SCREEN_MID}\r\na=inactive\r\n"))
        );

        let fake_answer = format!(
            "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 100\r\na=mid:video\r\na=ssrc:1111 cname:cam\r\n\
             m=video 9 UDP/TLS/RTP/SAVPF 100\r\na=mid:{JITSI_LOCAL_SCREEN_MID}\r\n\
             a=ssrc-group:FID 8001 8002\r\na=ssrc:8001 cname:conflux\r\na=ssrc:8002 cname:conflux\r\n"
        );
        let (ssrcs, groups) = extract_sdp_section_ssrcs(&fake_answer, JITSI_LOCAL_SCREEN_MID);
        assert_eq!(ssrcs.len(), 2);
        assert_eq!(ssrcs[0].ssrc, "8001");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].semantics, "FID");

        let add_xml = build_jingle_source_stanza(
            "source-add",
            "sa-1",
            &offer,
            "me@meet.jitsi/res",
            &ssrcs,
            &groups,
            Some("conflux-screen screen0"),
            Some("res-v1"),
            Some("desktop"),
        );
        let parsed = parse_jingle_iq(&add_xml).expect("parse source-add");
        assert_eq!(parsed.action, "source-add");
        assert_eq!(parsed.contents[0].ssrcs.len(), 2);
        assert_eq!(
            parsed.contents[0].ssrcs[0].msid.as_deref(),
            Some("conflux-screen screen0")
        );
        assert_eq!(
            parsed.contents[0].ssrc_groups[0].ssrcs,
            vec!["8001", "8002"]
        );

        let rem_xml = build_jingle_source_stanza(
            "source-remove",
            "sr-1",
            &offer,
            "me@meet.jitsi/res",
            &ssrcs,
            &groups,
            Some("conflux-screen screen0"),
            Some("res-v1"),
            Some("desktop"),
        );
        let parsed_rem = parse_jingle_iq(&rem_xml).expect("parse source-remove");
        assert_eq!(parsed_rem.action, "source-remove");
        assert_eq!(parsed_rem.contents[0].ssrcs.len(), 2);
    }

    #[test]
    fn jingle_offer_forces_active_dtls_answer_and_uses_muc_endpoint_id_for_sources() {
        let iq = r#"
<iq id="iq-align" from="room@muc.meet.jitsi/focus" to="ad36654a-156f-4b2e-94b7-a831d71badbd@meet.jitsi/esKJ8PlHr86a" type="set" xmlns="jabber:client">
  <jingle action="session-initiate" initiator="room@muc.meet.jitsi/focus" sid="sid-align" xmlns="urn:xmpp:jingle:1">
    <group semantics="BUNDLE" xmlns="urn:xmpp:jingle:apps:grouping:0">
      <content name="audio"/>
      <content name="video"/>
      <content name="data"/>
    </group>
    <content creator="initiator" name="audio" senders="both">
      <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
        <payload-type id="111" name="opus" clockrate="48000" channels="2"/>
        <rtcp-mux/>
      </description>
      <transport ufrag="u1" pwd="p123456789012345678901" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB</fingerprint>
      </transport>
    </content>
    <content creator="initiator" name="video" senders="both">
      <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
        <payload-type id="100" name="VP8" clockrate="90000"/>
        <rtcp-mux/>
      </description>
      <transport ufrag="u1" pwd="p123456789012345678901" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB</fingerprint>
      </transport>
    </content>
    <content creator="initiator" name="data" senders="both">
      <description xmlns="urn:xmpp:jingle:apps:datachannel:0"/>
      <transport ufrag="u1" pwd="p123456789012345678901" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
        <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB</fingerprint>
        <sctp role="server" port="5000" xmlns="urn:xmpp:jingle:transports:dtls-sctp:1"/>
      </transport>
    </content>
  </jingle>
</iq>"#;
        let offer = parse_jingle_iq(iq).expect("parse offer");
        let data_content = offer.contents.iter().find(|c| c.name == "data").unwrap();
        assert_eq!(data_content.media, "application");
        assert_eq!(data_content.sctp_port, Some(5000));

        let sdp = jingle_to_unified_plan_sdp_full(&offer, &[], &["q", "h", "f"], None);
        assert!(
            sdp.contains("a=setup:passive") && !sdp.contains("a=setup:actpass"),
            "Offer SDP handed to str0m must rewrite actpass->passive so str0m answers setup:active (DTLS/SCTP client)"
        );

        let fake_answer = "\
v=0\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
a=mid:audio\r\n\
a=ice-ufrag:ans1\r\n\
a=ice-pwd:anspwd1234567890123456\r\n\
a=fingerprint:sha-256 11:22\r\n\
a=setup:active\r\n\
a=rtpmap:111 opus/48000/2\r\n\
a=ssrc:1001 msid:stream1 track1\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 100\r\n\
a=mid:video\r\n\
a=ice-ufrag:ans1\r\n\
a=ice-pwd:anspwd1234567890123456\r\n\
a=fingerprint:sha-256 11:22\r\n\
a=setup:active\r\n\
a=rtpmap:100 VP8/90000\r\n\
a=ssrc-group:FID 2001 2002\r\n\
a=ssrc-group:FID 2003 2004\r\n\
a=ssrc-group:FID 2005 2006\r\n\
a=ssrc:2001 cname:v1\r\n\
a=ssrc:2002 cname:v1\r\n\
a=ssrc:2003 cname:v1\r\n\
a=ssrc:2004 cname:v1\r\n\
a=ssrc:2005 cname:v1\r\n\
a=ssrc:2006 cname:v1\r\n\
m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
a=mid:data\r\n\
a=sctp-port:5000\r\n";

        let xml = sdp_answer_to_jingle_accept(
            fake_answer,
            "acc-1",
            &offer,
            "ad36654a-156f-4b2e-94b7-a831d71badbd@meet.jitsi/esKJ8PlHr86a",
        );
        assert!(
            xml.contains("name=\"ad36654a-a0\"") && xml.contains("name=\"ad36654a-v0\""),
            "Media source names must use 8-hex MUC endpoint ID (ad36654a), not XMPP resourcepart (esKJ8PlHr86a): {xml}"
        );
        assert!(
            !xml.to_lowercase().contains("conflux"),
            "session-accept must never leak 'conflux': {xml}"
        );
        // Verify Chrome/lib-jitsi-meet group ordering: FID, SIM, FID, FID
        let first_fid = xml.find("semantics=\"FID\"").unwrap();
        let sim_pos = xml.find("semantics=\"SIM\"").unwrap();
        let last_fid = xml.rfind("semantics=\"FID\"").unwrap();
        assert!(
            first_fid < sim_pos && sim_pos < last_fid,
            "Expected Chrome/Jitsi SSRC group order [FID, SIM, FID, FID], got xml: {xml}"
        );
    }

    #[test]
    fn parse_jingle_iq_decodes_jicofo_json_encoded_sources_and_data_content() {
        // 1. Live Jicofo `session-initiate` with `http://jitsi.org/json-encoded-sources`:
        //    includes `<content name='data'>` with `<sctpmap>` AND `<json-message>` sources.
        let init_iq = r#"<iq id='iq-init' from='room@muc.meet.jitsi/focus' to='ad36654a-156f-4b2e-94b7-a831d71badbd@meet.jitsi/res1' type='set'>
  <jingle action='session-initiate' sid='sid-json-1' initiator='focus@auth.meet.jitsi/focus' xmlns='urn:xmpp:jingle:1'>
    <content creator='initiator' name='audio' senders='both'>
      <description media='audio' xmlns='urn:xmpp:jingle:apps:rtp:1'>
        <payload-type id='111' name='opus' clockrate='48000' channels='2'/>
      </description>
      <transport ufrag='uf1' pwd='pwd12345678901234567890' xmlns='urn:xmpp:jingle:transports:ice-udp:1'>
        <fingerprint hash='sha-256' setup='actpass' xmlns='urn:xmpp:jingle:apps:dtls:0'>AA:BB</fingerprint>
      </transport>
    </content>
    <content creator='initiator' name='video' senders='both'>
      <description media='video' xmlns='urn:xmpp:jingle:apps:rtp:1'>
        <payload-type id='100' name='VP8' clockrate='90000'/>
      </description>
      <transport ufrag='uf1' pwd='pwd12345678901234567890' xmlns='urn:xmpp:jingle:transports:ice-udp:1'>
        <fingerprint hash='sha-256' setup='actpass' xmlns='urn:xmpp:jingle:apps:dtls:0'>AA:BB</fingerprint>
      </transport>
    </content>
    <content creator='initiator' name='data' senders='both'>
      <description media='application' xmlns='urn:xmpp:jingle:apps:rtp:1'/>
      <transport ufrag='uf1' pwd='pwd12345678901234567890' xmlns='urn:xmpp:jingle:transports:ice-udp:1'>
        <fingerprint hash='sha-256' setup='actpass' xmlns='urn:xmpp:jingle:apps:dtls:0'>AA:BB</fingerprint>
        <sctpmap number='5000' streams='1024' protocol='webrtc-datachannel' xmlns='urn:xmpp:jingle:transports:dtls-sctp:1'/>
      </transport>
    </content>
    <group semantics='BUNDLE' xmlns='urn:xmpp:jingle:apps:grouping:0'>
      <content name='audio'/><content name='video'/><content name='data'/>
    </group>
    <json-message xmlns='http://jitsi.org/jitmeet'>{"sources":{"jvb":[[{"s":3517805338,"n":"jvb-v0","m":"mixedmslabel mixedlabelvideo0"}],[],[{"s":566216546,"n":"jvb-a0","m":"mixedmslabel mixedlabelaudio0"}]]}}</json-message>
  </jingle>
</iq>"#;
        let init = parse_jingle_iq(init_iq).expect("parse session-initiate");
        assert_eq!(init.contents.len(), 3);
        let data = init.contents.iter().find(|c| c.name == "data").unwrap();
        assert_eq!(data.media, "application");
        assert_eq!(data.sctp_port, Some(5000));

        let init_audio = init.contents.iter().find(|c| c.media == "audio").unwrap();
        assert_eq!(init_audio.ssrcs.len(), 1);
        assert_eq!(init_audio.ssrcs[0].ssrc, "566216546");
        assert_eq!(init_audio.ssrcs[0].owner.as_deref(), Some("jvb"));
        assert_eq!(
            init_audio.ssrcs[0].msid.as_deref(),
            Some("mixedmslabel mixedlabelaudio0")
        );

        let init_video = init.contents.iter().find(|c| c.media == "video").unwrap();
        assert_eq!(init_video.ssrcs.len(), 1);
        assert_eq!(init_video.ssrcs[0].ssrc, "3517805338");
        assert_eq!(init_video.ssrcs[0].owner.as_deref(), Some("jvb"));

        // 2. Live Jicofo `source-add` with ONLY `<json-message>` (zero `<content>` elements!):
        let src_add_iq = r#"<iq id='iq-sa' from='room@muc.meet.jitsi/focus' to='ad36654a@meet.jitsi/res1' type='set'>
  <jingle action='source-add' sid='sid-json-1' xmlns='urn:xmpp:jingle:1'>
    <json-message xmlns='http://jitsi.org/jitmeet'>{"sources":{"5f2372f1":[[{"s":2231986306,"n":"5f2372f1-v0","m":"ms1 vtrack1"},{"s":2021074828,"n":"5f2372f1-v0"},{"s":2033403579,"n":"5f2372f1-v0"}],[["f",2231986306,2021074828],["s",2231986306,2033403579]],[{"s":1893528687,"n":"5f2372f1-a0","m":"ms1 atrack1"}]]}}</json-message>
  </jingle>
</iq>"#;
        let sa = parse_jingle_iq(src_add_iq).expect("parse json source-add");
        let sa_video = sa
            .contents
            .iter()
            .find(|c| c.media == "video")
            .expect("synthesized video content for json source-add");
        assert_eq!(sa_video.ssrcs.len(), 3);
        assert_eq!(sa_video.ssrcs[0].ssrc, "2231986306");
        assert_eq!(sa_video.ssrcs[0].owner.as_deref(), Some("5f2372f1"));
        assert_eq!(sa_video.ssrcs[0].msid.as_deref(), Some("ms1 vtrack1"));
        assert_eq!(sa_video.ssrc_groups.len(), 2);
        assert_eq!(sa_video.ssrc_groups[0].semantics, "FID");
        assert_eq!(
            sa_video.ssrc_groups[0].ssrcs,
            vec!["2231986306", "2021074828"]
        );
        assert_eq!(sa_video.ssrc_groups[1].semantics, "SIM");
        assert_eq!(
            sa_video.ssrc_groups[1].ssrcs,
            vec!["2231986306", "2033403579"]
        );

        let sa_audio = sa
            .contents
            .iter()
            .find(|c| c.media == "audio")
            .expect("synthesized audio content for json source-add");
        assert_eq!(sa_audio.ssrcs.len(), 1);
        assert_eq!(sa_audio.ssrcs[0].ssrc, "1893528687");
        assert_eq!(sa_audio.ssrcs[0].owner.as_deref(), Some("5f2372f1"));
    }
}
