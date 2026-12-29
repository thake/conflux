use super::*;

pub(super) fn xml_escape(s: &str) -> String {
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
                    video_type: None,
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
