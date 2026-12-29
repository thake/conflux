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
                video_type: None,
            },
            JingleSsrc {
                ssrc: "1002".into(),
                cname: Some("c1".into()),
                msid: Some("s1 t1".into()),
                label: None,
                mslabel: None,
                owner: Some("peer1".into()),
                video_type: None,
            },
            JingleSsrc {
                ssrc: "1003".into(),
                cname: Some("c1".into()),
                msid: Some("s1 t1".into()),
                label: None,
                mslabel: None,
                owner: Some("peer1".into()),
                video_type: None,
            },
            JingleSsrc {
                ssrc: "2001".into(),
                cname: Some("c1".into()),
                msid: Some("s1 t1".into()),
                label: None,
                mslabel: None,
                owner: Some("peer1".into()),
                video_type: None,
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

    let sdp_inactive = jingle_to_unified_plan_sdp_full(&offer, &[], &["q", "h", "f"], Some(false));
    assert!(sdp_inactive.contains(&format!("a=mid:{JITSI_LOCAL_SCREEN_MID}\r\na=inactive\r\n")));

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

#[test]
fn parses_jitsi_desktop_screenshare_video_type_from_xml_and_json_sources() {
    let xml_sa = r#"<iq id='iq-ss-xml' from='room@muc.meet.jitsi/focus' to='me@meet.jitsi/r' type='set'>
  <jingle action='source-add' sid='sid-ss-1' xmlns='urn:xmpp:jingle:1'>
    <content name='video' creator='initiator'>
      <description media='video' xmlns='urn:xmpp:jingle:apps:rtp:1'>
        <source ssrc='7701' name='alice-v0' videoType='camera' xmlns='urn:xmpp:jingle:apps:rtp:ssma:0'>
          <ssrc-info owner='room@muc.meet.jitsi/alice' xmlns='http://jitsi.org/jitmeet'/>
        </source>
        <source ssrc='7702' name='alice-v1' videoType='desktop' xmlns='urn:xmpp:jingle:apps:rtp:ssma:0'>
          <ssrc-info owner='room@muc.meet.jitsi/alice' xmlns='http://jitsi.org/jitmeet'/>
        </source>
      </description>
    </content>
  </jingle>
</iq>"#;
    let parsed_xml = parse_jingle_iq(xml_sa).expect("parse xml source-add");
    let v_xml = parsed_xml
        .contents
        .iter()
        .find(|c| c.media == "video")
        .unwrap();
    assert!(!v_xml.ssrcs[0].is_desktop());
    assert!(v_xml.ssrcs[1].is_desktop());
    assert_eq!(v_xml.ssrcs[1].label.as_deref(), Some("alice-v1"));

    let json_sa = r#"<iq id='iq-ss-json' from='room@muc.meet.jitsi/focus' to='me@meet.jitsi/r' type='set'>
  <jingle action='source-add' sid='sid-ss-2' xmlns='urn:xmpp:jingle:1'>
    <json-message xmlns='http://jitsi.org/jitmeet'>{"sources":{"bob":[[{"s":8801,"n":"bob-v0","v":"c"},{"s":8802,"n":"bob-v1","v":"d"}],[],[]]}}</json-message>
  </jingle>
</iq>"#;
    let parsed_json = parse_jingle_iq(json_sa).expect("parse json source-add");
    let v_json = parsed_json
        .contents
        .iter()
        .find(|c| c.media == "video")
        .unwrap();
    assert!(!v_json.ssrcs[0].is_desktop());
    assert!(v_json.ssrcs[1].is_desktop());
    let track = UnifiedPlanRemoteTrack {
        mid: "r-v-bob-8802".into(),
        media: "video".into(),
        ssrcs: vec![v_json.ssrcs[1].clone()],
        ssrc_groups: Vec::new(),
        active: true,
    };
    assert!(track.is_screenshare());
}
