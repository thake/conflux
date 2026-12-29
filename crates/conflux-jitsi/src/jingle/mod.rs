//! Pure-Rust XEP-0166 Jingle XML <-> Unified Plan SDP translator for Jitsi Meet (Jicofo/JVB).
//!
//! Translates Jicofo's `session-initiate`, `source-add`, and `source-remove` stanzas into
//! standard RFC 8829 Unified Plan SDP offers for `str0m`, and translates `str0m`'s SDP answers
//! back into Jingle `session-accept` / `source-add` IQ stanzas.

use roxmltree::{Document, Node};

mod accept;
mod sdp;
#[cfg(test)]
mod tests;

pub use accept::*;
pub use sdp::*;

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
    /// Jitsi video source type (`"camera"` / `"desktop"`), parsed from `<source videoType="…">`
    /// or Jicofo `json-encoded-sources` (`"v": "d"` / `"desktop"`).
    pub video_type: Option<String>,
}

impl JingleSsrc {
    /// Returns `true` when Jitsi signaled this SSRC as a desktop screen-share track.
    pub fn is_desktop(&self) -> bool {
        self.video_type
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("desktop") || v.eq_ignore_ascii_case("d"))
    }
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
            let video_type = item
                .get("v")
                .or_else(|| item.get("videoType"))
                .and_then(|v| v.as_str())
                .map(|s| {
                    if s.eq_ignore_ascii_case("d") {
                        "desktop".to_string()
                    } else if s.eq_ignore_ascii_case("c") {
                        "camera".to_string()
                    } else {
                        s.to_string()
                    }
                });
            out.push(JingleSsrc {
                ssrc,
                cname: None,
                msid,
                label,
                mslabel: None,
                owner: Some(owner.to_string()),
                video_type,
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
                            label: child.attribute("name").map(str::to_string),
                            mslabel: None,
                            owner: None,
                            video_type: child.attribute("videoType").map(str::to_string),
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
                                        "videoType" => s.video_type = Some(v),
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
