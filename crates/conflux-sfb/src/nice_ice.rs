use crate::error::{Result, SfbError};
use crate::media_negotiation::MediaRelayAccessToken;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UdpSocket;
use tracing::{info, warn};

// Opaque GLib / libnice types
#[repr(C)]
struct GMainContext {
    _private: [u8; 0],
}
#[repr(C)]
struct GMainLoop {
    _private: [u8; 0],
}
#[repr(C)]
struct NiceAgent {
    _private: [u8; 0],
}
#[repr(C)]
struct NiceCandidate {
    _private: [u8; 0],
}
#[repr(C)]
struct GSList {
    _private: [u8; 0],
}

const NICE_COMPATIBILITY_OC2007R2: c_int = 5;
const NICE_RELAY_TYPE_TURN_UDP: c_int = 0;
const NICE_RELAY_TYPE_TURN_TLS: c_int = 2;
const NICE_COMPONENT_STATE_CONNECTED: c_uint = 3;
const NICE_COMPONENT_STATE_READY: c_uint = 4;

type NiceAgentRecvFunc = extern "C" fn(
    agent: *mut NiceAgent,
    stream_id: c_uint,
    component_id: c_uint,
    len: c_uint,
    buf: *mut c_char,
    user_data: *mut c_void,
);

unsafe extern "C" {
    fn g_main_context_new() -> *mut GMainContext;
    fn g_main_context_wakeup(ctx: *mut GMainContext);
    fn g_main_context_unref(ctx: *mut GMainContext);
    fn g_main_loop_new(ctx: *mut GMainContext, is_running: c_int) -> *mut GMainLoop;
    fn g_main_loop_run(loop_: *mut GMainLoop);
    fn g_main_loop_quit(loop_: *mut GMainLoop);
    fn g_main_loop_unref(loop_: *mut GMainLoop);
    fn g_free(mem: *mut c_void);
    fn g_object_ref(object: *mut c_void) -> *mut c_void;
    fn g_object_unref(object: *mut c_void);
    fn g_slist_append(list: *mut GSList, data: *mut c_void) -> *mut GSList;
    fn g_slist_free(list: *mut GSList);
    fn g_signal_connect_data(
        instance: *mut c_void,
        detailed_signal: *const c_char,
        c_handler: *const c_void,
        data: *mut c_void,
        destroy_data: *const c_void,
        connect_flags: c_int,
    ) -> c_ulong;
    fn g_signal_handlers_disconnect_matched(
        instance: *mut c_void,
        mask: c_uint,
        signal_id: c_uint,
        detail: u32,
        closure: *mut c_void,
        func: *mut c_void,
        data: *mut c_void,
    ) -> c_uint;

    fn nice_agent_new(ctx: *mut GMainContext, compat: c_int) -> *mut NiceAgent;
    fn nice_agent_add_stream(agent: *mut NiceAgent, n_components: c_uint) -> c_uint;
    fn nice_agent_set_stream_name(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        name: *const c_char,
    ) -> c_int;
    fn nice_agent_set_local_credentials(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        ufrag: *const c_char,
        pwd: *const c_char,
    ) -> c_int;
    fn nice_agent_set_relay_info(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        component_id: c_uint,
        server_ip: *const c_char,
        server_port: c_uint,
        username: *const c_char,
        password: *const c_char,
        relay_type: c_int,
    ) -> c_int;
    fn nice_agent_gather_candidates(agent: *mut NiceAgent, stream_id: c_uint) -> c_int;
    fn nice_agent_generate_local_stream_sdp(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        include_non_ice: c_int,
    ) -> *mut c_char;
    fn nice_agent_set_remote_credentials(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        ufrag: *const c_char,
        pwd: *const c_char,
    ) -> c_int;
    fn nice_agent_parse_remote_candidate_sdp(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        sdp: *const c_char,
    ) -> *mut NiceCandidate;
    fn nice_agent_set_remote_candidates(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        component_id: c_uint,
        candidates: *const GSList,
    ) -> c_int;
    fn nice_candidate_free(candidate: *mut NiceCandidate);
    fn nice_agent_attach_recv(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        component_id: c_uint,
        ctx: *mut GMainContext,
        func: NiceAgentRecvFunc,
        data: *mut c_void,
    ) -> c_int;
    fn nice_agent_send(
        agent: *mut NiceAgent,
        stream_id: c_uint,
        component_id: c_uint,
        len: c_uint,
        buf: *const c_char,
    ) -> c_int;
}

struct CallbackState {
    expected_streams: usize,
    gathered_streams: AtomicUsize,
    gathering_done: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    audio_stream_id: c_uint,
    video_stream_id: Option<c_uint>,
    ice_connected: Arc<AtomicBool>,
    video_ice_connected: Arc<AtomicBool>,
    srtp_rx_packets: Arc<AtomicU64>,
    video_srtp_rx_packets: Arc<AtomicU64>,
    video_rtcp_rx_packets: Arc<AtomicU64>,
    /// Loopback destination ports (`127.0.0.1:<port>`, `0` = unset) for lock-free per-packet RX forwarding.
    gst_rx_port: AtomicU16,
    video_gst_rx_port: AtomicU16,
    video_rtcp_gst_rx_port: AtomicU16,
    fwd_sock: StdUdpSocket,
}

extern "C" fn on_candidate_gathering_done(
    _agent: *mut NiceAgent,
    stream_id: c_uint,
    user_data: *mut c_void,
) {
    let state = unsafe { &*(user_data as *const CallbackState) };
    let done = state.gathered_streams.fetch_add(1, Ordering::SeqCst) + 1;
    info!(
        stream_id,
        done,
        expected = state.expected_streams,
        "libnice OC2007R2 candidate gathering complete"
    );
    if done >= state.expected_streams
        && let Ok(mut guard) = state.gathering_done.lock()
        && let Some(tx) = guard.take()
    {
        let _ = tx.send(());
    }
}

extern "C" fn on_component_state_changed(
    _agent: *mut NiceAgent,
    stream_id: c_uint,
    component_id: c_uint,
    state_val: c_uint,
    user_data: *mut c_void,
) {
    let state_name = match state_val {
        0 => "DISCONNECTED",
        1 => "GATHERING",
        2 => "CONNECTING",
        3 => "CONNECTED",
        4 => "READY",
        5 => "FAILED",
        _ => "UNKNOWN",
    };
    info!(
        stream_id,
        component_id,
        state = state_name,
        "libnice component state changed"
    );
    if component_id == 1
        && (state_val == NICE_COMPONENT_STATE_CONNECTED || state_val == NICE_COMPONENT_STATE_READY)
    {
        let cb = unsafe { &*(user_data as *const CallbackState) };
        if stream_id == cb.audio_stream_id {
            cb.ice_connected.store(true, Ordering::Relaxed);
        } else if Some(stream_id) == cb.video_stream_id {
            cb.video_ice_connected.store(true, Ordering::Relaxed);
        }
    }
}

extern "C" fn on_nice_recv(
    _agent: *mut NiceAgent,
    stream_id: c_uint,
    component_id: c_uint,
    len: c_uint,
    buf: *mut c_char,
    user_data: *mut c_void,
) {
    if len == 0 || buf.is_null() {
        return;
    }
    let cb = unsafe { &*(user_data as *const CallbackState) };
    let data = unsafe { std::slice::from_raw_parts(buf as *const u8, len as usize) };

    if component_id == 2 {
        if Some(stream_id) == cb.video_stream_id {
            let n = cb.video_rtcp_rx_packets.fetch_add(1, Ordering::Relaxed);
            if n < 5 && data.len() >= 8 {
                let pt = data[1];
                info!(
                    pkt_idx = n,
                    len = data.len(),
                    rtcp_pt = pt,
                    "libnice inbound VIDEO SRTCP packet"
                );
            }
            let port = cb.video_rtcp_gst_rx_port.load(Ordering::Acquire);
            if port != 0 {
                let target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
                let _ = cb.fwd_sock.send_to(data, target);
            }
        }
        return;
    }
    if component_id != 1 {
        return;
    }

    if Some(stream_id) == cb.video_stream_id {
        let n = cb.video_srtp_rx_packets.fetch_add(1, Ordering::Relaxed);
        if n < 3 && data.len() >= 12 {
            let pt = data[1] & 0x7F;
            let seq = u16::from_be_bytes([data[2], data[3]]);
            info!(
                pkt_idx = n,
                len = data.len(),
                pt,
                seq,
                "libnice inbound VIDEO SRTP packet"
            );
        }
        let port = cb.video_gst_rx_port.load(Ordering::Acquire);
        if port != 0 {
            let target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
            let _ = cb.fwd_sock.send_to(data, target);
        }
    } else {
        let n = cb.srtp_rx_packets.fetch_add(1, Ordering::Relaxed);
        if n < 3 && data.len() >= 12 {
            let pt = data[1] & 0x7F;
            let seq = u16::from_be_bytes([data[2], data[3]]);
            info!(
                pkt_idx = n,
                len = data.len(),
                pt,
                seq,
                "libnice inbound AUDIO SRTP packet"
            );
        }
        let port = cb.gst_rx_port.load(Ordering::Acquire);
        if port != 0 {
            let target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
            let _ = cb.fwd_sock.send_to(data, target);
        }
    }
}

/// Native `libnice` (`NICE_COMPATIBILITY_OC2007R2`) multi-stream ICE + `[MS-TURN]` session
/// supporting full-duplex Audio (`m=audio`) and Video / VbSS Screen Sharing (`m=video`).
pub struct NiceIceSession {
    agent: usize,     // *mut NiceAgent
    main_loop: usize, // *mut GMainLoop
    main_ctx: usize,  // *mut GMainContext
    stream_id: c_uint,
    video_stream_id: Option<c_uint>,
    cb_state: *mut CallbackState,
    pub ice_connected: Arc<AtomicBool>,
    pub video_ice_connected: Arc<AtomicBool>,
    pub srtp_tx_packets: Arc<AtomicU64>,
    pub srtp_rx_packets: Arc<AtomicU64>,
    pub video_srtp_tx_packets: Arc<AtomicU64>,
    pub video_srtp_rx_packets: Arc<AtomicU64>,
    tx_task: Option<tokio::task::JoinHandle<()>>,
    video_tx_task: Option<tokio::task::JoinHandle<()>>,
    video_rtcp_tx_task: Option<tokio::task::JoinHandle<()>>,
    mainloop_thread: Option<std::thread::JoinHandle<()>>,
}

unsafe impl Send for NiceIceSession {}
unsafe impl Sync for NiceIceSession {}

impl NiceIceSession {
    /// Gathers audio-only ICE + Edge relay candidates.
    pub async fn gather(mras: Option<&MediaRelayAccessToken>) -> Result<Self> {
        Self::gather_av(mras, false).await
    }

    /// Creates a `libnice` `OC2007R2` ICE agent for Audio (`m=audio`) and optionally Video / VbSS (`m=video`),
    /// registers MRAS Edge relays (UDP 3478 + Pseudo-TLS TCP 443), and gathers all candidates.
    pub async fn gather_av(
        mras: Option<&MediaRelayAccessToken>,
        include_video: bool,
    ) -> Result<Self> {
        type ResolvedRelay = (String, Option<u16>, Option<u16>, String, String);
        let mut resolved_relays: Vec<ResolvedRelay> = Vec::new();
        if let Some(tok) = mras {
            for r in &tok.relays {
                let target = format!("{}:{}", r.host_name, r.tcp_port.unwrap_or(443));
                if let Ok(mut addrs) = tokio::net::lookup_host(&target).await
                    && let Some(v4) = addrs.find(|a| a.is_ipv4())
                {
                    resolved_relays.push((
                        v4.ip().to_string(),
                        r.udp_port,
                        r.tcp_port,
                        tok.username.clone(),
                        tok.password.clone(),
                    ));
                }
            }
        }

        let (gather_tx, gather_rx) = tokio::sync::oneshot::channel::<()>();
        let ice_connected = Arc::new(AtomicBool::new(false));
        let video_ice_connected = Arc::new(AtomicBool::new(false));
        let srtp_tx_packets = Arc::new(AtomicU64::new(0));
        let srtp_rx_packets = Arc::new(AtomicU64::new(0));
        let video_srtp_tx_packets = Arc::new(AtomicU64::new(0));
        let video_srtp_rx_packets = Arc::new(AtomicU64::new(0));
        let video_rtcp_rx_packets = Arc::new(AtomicU64::new(0));
        let fwd_sock = StdUdpSocket::bind("127.0.0.1:0")
            .map_err(|e| SfbError::MediaNegotiation(format!("nice fwd udp bind failed: {e}")))?;

        let (ctx, main_loop, agent, stream_id, video_stream_id, cb_addr, mainloop_thread) = unsafe {
            let ctx = g_main_context_new();
            // Pass is_running = 1 so g_main_loop_quit() always terminates even if Drop
            // races ahead of g_main_loop_run() entering its first poll on the worker thread.
            let main_loop = g_main_loop_new(ctx, 1);
            let agent = nice_agent_new(ctx, NICE_COMPATIBILITY_OC2007R2);
            if agent.is_null() {
                g_main_loop_unref(main_loop);
                g_main_context_unref(ctx);
                return Err(SfbError::MediaNegotiation(
                    "nice_agent_new returned NULL".into(),
                ));
            }

            let stream_id = nice_agent_add_stream(agent, 2);
            let audio_name = CString::new("audio").unwrap();
            nice_agent_set_stream_name(agent, stream_id, audio_name.as_ptr());
            let c_ufrag = CString::new("sfb4").unwrap();
            let c_pwd = CString::new(random_ice_pwd()).unwrap();
            nice_agent_set_local_credentials(agent, stream_id, c_ufrag.as_ptr(), c_pwd.as_ptr());

            let video_stream_id = if include_video {
                let vid_id = nice_agent_add_stream(agent, 2);
                let vid_name = CString::new("video").unwrap();
                nice_agent_set_stream_name(agent, vid_id, vid_name.as_ptr());
                let v_ufrag = CString::new("sfbv").unwrap();
                let v_pwd = CString::new(random_ice_pwd()).unwrap();
                nice_agent_set_local_credentials(agent, vid_id, v_ufrag.as_ptr(), v_pwd.as_ptr());
                Some(vid_id)
            } else {
                None
            };

            let cb_box = Box::new(CallbackState {
                expected_streams: if include_video { 2 } else { 1 },
                gathered_streams: AtomicUsize::new(0),
                gathering_done: Mutex::new(Some(gather_tx)),
                audio_stream_id: stream_id,
                video_stream_id,
                ice_connected: Arc::clone(&ice_connected),
                video_ice_connected: Arc::clone(&video_ice_connected),
                srtp_rx_packets: Arc::clone(&srtp_rx_packets),
                video_srtp_rx_packets: Arc::clone(&video_srtp_rx_packets),
                video_rtcp_rx_packets: Arc::clone(&video_rtcp_rx_packets),
                gst_rx_port: AtomicU16::new(0),
                video_gst_rx_port: AtomicU16::new(0),
                video_rtcp_gst_rx_port: AtomicU16::new(0),
                fwd_sock,
            });
            let cb_addr = Box::into_raw(cb_box) as usize;
            let cb_ptr = cb_addr as *mut CallbackState;

            let sig_gather = CString::new("candidate-gathering-done").unwrap();
            g_signal_connect_data(
                agent as *mut c_void,
                sig_gather.as_ptr(),
                on_candidate_gathering_done as *const c_void,
                cb_ptr as *mut c_void,
                std::ptr::null(),
                0,
            );
            let sig_state = CString::new("component-state-changed").unwrap();
            g_signal_connect_data(
                agent as *mut c_void,
                sig_state.as_ptr(),
                on_component_state_changed as *const c_void,
                cb_ptr as *mut c_void,
                std::ptr::null(),
                0,
            );

            let mut all_streams = vec![stream_id];
            if let Some(vid_id) = video_stream_id {
                all_streams.push(vid_id);
            }

            for &sid in &all_streams {
                nice_agent_attach_recv(agent, sid, 1, ctx, on_nice_recv, cb_ptr as *mut c_void);
                nice_agent_attach_recv(agent, sid, 2, ctx, on_nice_recv, cb_ptr as *mut c_void);

                for (ip, udp_port, tcp_port, user, pass) in &resolved_relays {
                    let (Ok(c_ip), Ok(c_user), Ok(c_pass)) = (
                        CString::new(ip.as_str()),
                        CString::new(user.as_str()),
                        CString::new(pass.as_str()),
                    ) else {
                        warn!(%ip, "Skipping MRAS relay entry containing NUL byte");
                        continue;
                    };
                    for comp in [1u32, 2u32] {
                        if let Some(tp) = tcp_port {
                            let ok = nice_agent_set_relay_info(
                                agent,
                                sid,
                                comp,
                                c_ip.as_ptr(),
                                c_uint::from(*tp),
                                c_user.as_ptr(),
                                c_pass.as_ptr(),
                                NICE_RELAY_TYPE_TURN_TLS,
                            );
                            info!(
                                sid,
                                %ip,
                                port = tp,
                                comp,
                                ok,
                                "Registered libnice TURN-TLS (Pseudo-TLS) relay"
                            );
                        }
                        if let Some(up) = udp_port {
                            let _ = nice_agent_set_relay_info(
                                agent,
                                sid,
                                comp,
                                c_ip.as_ptr(),
                                c_uint::from(*up),
                                c_user.as_ptr(),
                                c_pass.as_ptr(),
                                NICE_RELAY_TYPE_TURN_UDP,
                            );
                        }
                    }
                }
            }

            let loop_addr = main_loop as usize;
            let mainloop_thread = match std::thread::Builder::new()
                .name("libnice-mainloop".into())
                .spawn(move || {
                    g_main_loop_run(loop_addr as *mut GMainLoop);
                }) {
                Ok(t) => t,
                Err(e) => {
                    g_object_unref(agent as *mut c_void);
                    g_main_loop_unref(main_loop);
                    g_main_context_unref(ctx);
                    drop(Box::from_raw(cb_ptr));
                    return Err(SfbError::MediaNegotiation(format!(
                        "spawn libnice thread failed: {e}"
                    )));
                }
            };

            for &sid in &all_streams {
                let ok = nice_agent_gather_candidates(agent, sid);
                if ok == 0 {
                    warn!(sid, "nice_agent_gather_candidates returned FALSE");
                }
            }

            (
                ctx as usize,
                main_loop as usize,
                agent as usize,
                stream_id,
                video_stream_id,
                cb_addr,
                mainloop_thread,
            )
        };

        // Construct Self BEFORE awaiting gather_rx so async cancellation drops and frees all GLib resources.
        let session = Self {
            agent,
            main_loop,
            main_ctx: ctx,
            stream_id,
            video_stream_id,
            cb_state: cb_addr as *mut CallbackState,
            ice_connected,
            video_ice_connected,
            srtp_tx_packets,
            srtp_rx_packets,
            video_srtp_tx_packets,
            video_srtp_rx_packets,
            tx_task: None,
            video_tx_task: None,
            video_rtcp_tx_task: None,
            mainloop_thread: Some(mainloop_thread),
        };

        let _ = tokio::time::timeout(Duration::from_secs(6), gather_rx).await;

        Ok(session)
    }

    /// Generates an audio-only `[MS-SDPEXT]` + RFC 3711 SDES-SRTP SDP offer.
    pub fn build_audio_sdp_offer(&self, session_id: &str, srtp_key_b64: &str) -> Result<String> {
        self.build_av_sdp_offer(session_id, srtp_key_b64, None, false)
    }

    /// Generates a full `[MS-SDPEXT]` + RFC 3711 SDES-SRTP SDP offer for Audio (`m=audio`)
    /// and optionally Video (`m=video` H.264 / `X-H264UC`) or VbSS (`a=content:applicationsharing`).
    pub fn build_av_sdp_offer(
        &self,
        session_id: &str,
        audio_key_b64: &str,
        video_key_b64: Option<&str>,
        vbss: bool,
    ) -> Result<String> {
        self.build_av_sdp_offer_with_dir(session_id, audio_key_b64, video_key_b64, vbss, false)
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
            1,
            audio_key_b64,
            video_key_b64,
            vbss,
            video_recvonly,
        )
    }

    /// Generates a versioned `[MS-SDPEXT]` + SDES-SRTP SDP offer for initial invite (`sdp_version=1`)
    /// or mid-call UCWA `renegotiations` (`sdp_version >= 2`) toggling `a=sendrecv` / `a=recvonly`.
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

        let mediabw_line = if self.video_stream_id.is_some() && video_key_b64.is_some() {
            "a=x-mediabw:main-video send=8100;recv=4000\r\n"
        } else {
            ""
        };
        let mut offer = format!(
            "v=0\r\n\
             o=- {session_id} {sdp_version} IN IP4 {}\r\n\
             s=session\r\n\
             c=IN IP4 {}\r\n\
             b=CT:99980\r\n\
             t=0 0\r\n\
             {mediabw_line}\
             m=audio {} RTP/SAVP 9 0 8 101\r\n\
             a=x-ssrc-range:1000-1000\r\n\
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
            "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{audio_key_b64}|2^31|1:1\r\n\
             a=rtpmap:9 G722/8000\r\n\
             a=rtpmap:0 PCMU/8000\r\n\
             a=rtpmap:8 PCMA/8000\r\n\
             a=rtpmap:101 telephone-event/8000\r\n\
             a=ptime:20\r\n\
             a=sendrecv\r\n"
        ));

        if let (Some(vid_sid), Some(vid_key)) = (self.video_stream_id, video_key_b64) {
            let video = self.extract_stream_candidates(vid_sid)?;
            let (label, content_line) = if vbss {
                ("applicationsharing", "a=content:applicationsharing\r\n")
            } else {
                ("main-video", "")
            };
            offer.push_str(&format!(
                "m=video {} RTP/SAVP 122 96\r\n\
                 a=x-ssrc-range:1001-1100\r\n\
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
                "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{vid_key}|2^31|1:1\r\n\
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
                    let ssrc_start = 1001 + extra * 100;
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
                if parts.len() < 8
                    || parts[4].contains(':')
                    || !parts[2].eq_ignore_ascii_case("UDP")
                {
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

        let preferred_host_ip = udp_relays
            .first()
            .map(|r| r.4.clone())
            .or_else(|| udp_hosts.first().map(|h| h.2.clone()))
            .unwrap_or_else(|| "127.0.0.1".into());
        let host_rtp = udp_hosts
            .iter()
            .find(|h| h.0 == 1 && h.2 == preferred_host_ip)
            .or_else(|| udp_hosts.iter().find(|h| h.0 == 1));
        let host_rtcp = udp_hosts
            .iter()
            .find(|h| h.0 == 2 && h.2 == preferred_host_ip)
            .or_else(|| udp_hosts.iter().find(|h| h.0 == 2));

        let origin_ip = host_rtp.map(|h| h.2.clone()).unwrap_or(preferred_host_ip);
        let rtp_port = host_rtp
            .map(|h| h.3.clone())
            .unwrap_or_else(|| "50004".into());
        let rtcp_port = host_rtcp
            .map(|h| h.3.clone())
            .unwrap_or_else(|| "50005".into());

        let mut cand_lines: Vec<String> = Vec::new();
        if let Some((_, prio, ip, port)) = host_rtp {
            cand_lines.push(format!("a=candidate:1 1 UDP {prio} {ip} {port} typ host"));
        }
        if let Some((_, prio, ip, port)) = host_rtcp {
            cand_lines.push(format!("a=candidate:1 2 UDP {prio} {ip} {port} typ host"));
        }
        for (comp, prio, ip, port, raddr, rport) in &udp_relays {
            cand_lines.push(format!(
                "a=candidate:2 {comp} UDP {prio} {ip} {port} typ relay raddr {raddr} rport {rport}"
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

    /// Feeds the remote `m=audio` section from `remote_sdp` into `libnice` and spawns
    /// a local UDP loopback socket for GStreamer audio SRTP TX/RX.
    pub async fn start_media_bridge(
        &mut self,
        remote_sdp: &str,
        gst_rx_addr: SocketAddr,
    ) -> Result<SocketAddr> {
        unsafe {
            let cb = &*self.cb_state;
            cb.gst_rx_port.store(gst_rx_addr.port(), Ordering::Release);
        }
        self.apply_remote_section(self.stream_id, remote_sdp, "audio")?;

        let gst_bridge_sock = UdpSocket::bind("127.0.0.1:0")
            .await
            .map_err(|e| SfbError::MediaNegotiation(format!("nice gst bridge bind failed: {e}")))?;
        let gst_tx_target = gst_bridge_sock
            .local_addr()
            .map_err(|e| SfbError::MediaNegotiation(e.to_string()))?;

        if let Some(prev) = self.tx_task.take() {
            prev.abort();
        }
        let agent_ref = NiceAgentRef::from_raw(self.agent as *mut NiceAgent);
        let stream_id = self.stream_id;
        let tx_cnt = Arc::clone(&self.srtp_tx_packets);
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                match gst_bridge_sock.recv_from(&mut buf).await {
                    Ok((n, _)) if n > 0 => {
                        let sent = unsafe {
                            nice_agent_send(
                                agent_ref.as_ptr(),
                                stream_id,
                                1,
                                n as c_uint,
                                buf.as_ptr() as *const c_char,
                            )
                        };
                        if sent > 0 {
                            tx_cnt.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
        self.tx_task = Some(task);

        Ok(gst_tx_target)
    }

    /// Feeds the remote `m=video` section from `remote_sdp` into `libnice`'s video stream and spawns
    /// a local UDP loopback socket for GStreamer H.264 / VbSS SRTP TX/RX.
    pub async fn start_video_bridge(
        &mut self,
        remote_sdp: &str,
        video_gst_rx_addr: SocketAddr,
    ) -> Result<SocketAddr> {
        let Some(vid_sid) = self.video_stream_id else {
            return Err(SfbError::MediaNegotiation(
                "NiceIceSession was created without video stream".into(),
            ));
        };
        unsafe {
            let cb = &*self.cb_state;
            cb.video_gst_rx_port
                .store(video_gst_rx_addr.port(), Ordering::Release);
        }
        self.apply_remote_section(vid_sid, remote_sdp, "video")?;

        let gst_bridge_sock = UdpSocket::bind("127.0.0.1:0").await.map_err(|e| {
            SfbError::MediaNegotiation(format!("nice video gst bridge bind failed: {e}"))
        })?;
        let gst_tx_target = gst_bridge_sock
            .local_addr()
            .map_err(|e| SfbError::MediaNegotiation(e.to_string()))?;

        if let Some(prev) = self.video_tx_task.take() {
            prev.abort();
        }
        let agent_ref = NiceAgentRef::from_raw(self.agent as *mut NiceAgent);
        let tx_cnt = Arc::clone(&self.video_srtp_tx_packets);
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match gst_bridge_sock.recv_from(&mut buf).await {
                    Ok((n, _)) if n > 0 => {
                        let sent = unsafe {
                            nice_agent_send(
                                agent_ref.as_ptr(),
                                vid_sid,
                                1,
                                n as c_uint,
                                buf.as_ptr() as *const c_char,
                            )
                        };
                        if sent > 0 {
                            tx_cnt.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
        self.video_tx_task = Some(task);

        Ok(gst_tx_target)
    }

    /// Starts a local UDP loopback bridge for Video RTCP (`component_id = 2`) SRTCP packets
    /// (used for `[MS-RTP]` VSR Video Source Requests and inbound RTCP feedback decryption).
    pub async fn start_video_rtcp_bridge(
        &mut self,
        video_rtcp_gst_rx_addr: SocketAddr,
    ) -> Result<SocketAddr> {
        let Some(vid_sid) = self.video_stream_id else {
            return Err(SfbError::MediaNegotiation(
                "NiceIceSession was created without video stream".into(),
            ));
        };
        unsafe {
            let cb = &*self.cb_state;
            cb.video_rtcp_gst_rx_port
                .store(video_rtcp_gst_rx_addr.port(), Ordering::Release);
        }
        let rtcp_bridge_sock = UdpSocket::bind("127.0.0.1:0").await.map_err(|e| {
            SfbError::MediaNegotiation(format!("nice video rtcp bridge bind failed: {e}"))
        })?;
        let rtcp_tx_target = rtcp_bridge_sock
            .local_addr()
            .map_err(|e| SfbError::MediaNegotiation(e.to_string()))?;

        if let Some(prev) = self.video_rtcp_tx_task.take() {
            prev.abort();
        }
        let agent_ref = NiceAgentRef::from_raw(self.agent as *mut NiceAgent);
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match rtcp_bridge_sock.recv_from(&mut buf).await {
                    Ok((n, _)) if n > 0 => {
                        let sent = unsafe {
                            nice_agent_send(
                                agent_ref.as_ptr(),
                                vid_sid,
                                2,
                                n as c_uint,
                                buf.as_ptr() as *const c_char,
                            )
                        };
                        if sent > 0 {
                            info!(
                                len = n,
                                "Sent outbound VIDEO SRTCP packet via libnice component 2"
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
        self.video_rtcp_tx_task = Some(task);

        Ok(rtcp_tx_target)
    }

    fn apply_remote_section(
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

    pub fn is_ice_connected(&self) -> bool {
        self.ice_connected.load(Ordering::Relaxed)
    }

    pub fn is_video_ice_connected(&self) -> bool {
        self.video_ice_connected.load(Ordering::Relaxed)
    }

    pub fn srtp_tx_count(&self) -> u64 {
        self.srtp_tx_packets.load(Ordering::Relaxed)
    }

    pub fn srtp_rx_count(&self) -> u64 {
        self.srtp_rx_packets.load(Ordering::Relaxed)
    }

    pub fn video_srtp_tx_count(&self) -> u64 {
        self.video_srtp_tx_packets.load(Ordering::Relaxed)
    }

    pub fn video_srtp_rx_count(&self) -> u64 {
        self.video_srtp_rx_packets.load(Ordering::Relaxed)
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

fn random_ice_pwd() -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    (0..24)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

/// RAII GLib strong reference to `NiceAgent` so spawned TX tasks can never dereference
/// a freed agent during concurrent `NiceIceSession::drop`.
struct NiceAgentRef(usize);

impl NiceAgentRef {
    fn from_raw(ptr: *mut NiceAgent) -> Self {
        unsafe {
            g_object_ref(ptr as *mut c_void);
        }
        Self(ptr as usize)
    }

    fn as_ptr(&self) -> *mut NiceAgent {
        self.0 as *mut NiceAgent
    }
}

impl Drop for NiceAgentRef {
    fn drop(&mut self) {
        unsafe {
            g_object_unref(self.0 as *mut c_void);
        }
    }
}

impl Drop for NiceIceSession {
    fn drop(&mut self) {
        if let Some(t) = self.tx_task.take() {
            t.abort();
        }
        if let Some(t) = self.video_tx_task.take() {
            t.abort();
        }
        if let Some(t) = self.video_rtcp_tx_task.take() {
            t.abort();
        }
        unsafe {
            g_main_loop_quit(self.main_loop as *mut GMainLoop);
            g_main_context_wakeup(self.main_ctx as *mut GMainContext);
        }
        // Wait for the GLib main loop thread to exit completely before unreffing
        // NiceAgent or freeing CallbackState, preventing any callback UAF.
        if let Some(handle) = self.mainloop_thread.take() {
            let _ = handle.join();
        }
        unsafe {
            // Disconnect all GLib signal handlers referencing `self.cb_state` before releasing
            // `NiceAgent` and freeing `cb_state` (G_SIGNAL_MATCH_DATA = 1 << 4 = 16).
            g_signal_handlers_disconnect_matched(
                self.agent as *mut c_void,
                16,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                self.cb_state as *mut c_void,
            );
            g_object_unref(self.agent as *mut c_void);
            g_main_loop_unref(self.main_loop as *mut GMainLoop);
            g_main_context_unref(self.main_ctx as *mut GMainContext);
            drop(Box::from_raw(self.cb_state));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn parses_sfb_remote_sdp_candidates_into_libnice() {
        let mut session = NiceIceSession::gather_av(None, true).await.unwrap();
        let offer = session
            .build_av_sdp_offer(
                "1001",
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
                false,
            )
            .unwrap();
        assert!(offer.contains("m=audio "));
        assert!(offer.contains("m=video "));
        assert!(offer.contains("a=ice-ufrag:sfb4"));
        assert!(offer.contains("a=ice-ufrag:sfbv"));
        assert!(offer.contains("a=rtpmap:96 H264/90000"));

        let remote_sdp = "v=0\r\n\
            o=- 1 0 IN IP4 10.0.0.5\r\n\
            s=session\r\n\
            c=IN IP4 10.0.0.5\r\n\
            t=0 0\r\n\
            m=audio 53062 RTP/SAVP 9 0 8 101\r\n\
            a=rtcp:53063\r\n\
            a=ice-ufrag:VNEq\r\n\
            a=ice-pwd:dBKUvPGugGJaYOiK+54PwQ0c\r\n\
            a=candidate:1 1 UDP 2130706431 10.0.0.5 53062 typ host\r\n\
            a=candidate:1 2 UDP 2130705918 10.0.0.5 53063 typ host\r\n\
            a=candidate:3 1 UDP 184548351 198.51.100.10 53309 typ relay raddr 10.0.0.5 rport 56586\r\n\
            a=candidate:3 2 UDP 184547838 198.51.100.10 53967 typ relay raddr 10.0.0.5 rport 56587\r\n\
            m=video 54062 RTP/SAVP 96 122\r\n\
            a=rtcp:54063\r\n\
            a=ice-ufrag:VIDu\r\n\
            a=ice-pwd:VideoIcePassword12345678\r\n\
            a=candidate:1 1 UDP 2130706431 10.0.0.5 54062 typ host\r\n\
            a=candidate:1 2 UDP 2130705918 10.0.0.5 54063 typ host\r\n\
            a=candidate:3 1 UDP 184548351 198.51.100.10 54309 typ relay raddr 10.0.0.5 rport 57586\r\n\
            a=candidate:3 2 UDP 184547838 198.51.100.10 54967 typ relay raddr 10.0.0.5 rport 57587\r\n";

        let audio_rx: SocketAddr = "127.0.0.1:54398".parse().unwrap();
        let video_rx: SocketAddr = "127.0.0.1:54399".parse().unwrap();
        let audio_tx = session
            .start_media_bridge(remote_sdp, audio_rx)
            .await
            .unwrap();
        let video_tx = session
            .start_video_bridge(remote_sdp, video_rx)
            .await
            .unwrap();
        assert_eq!(audio_tx.ip().to_string(), "127.0.0.1");
        assert_eq!(video_tx.ip().to_string(), "127.0.0.1");
    }

    #[tokio::test]
    async fn enforces_sfb_2019_multiplexed_gallery_sdp_and_recvonly_invariants() {
        let session = NiceIceSession::gather_av(None, true).await.unwrap();
        let offer = session
            .build_av_sdp_offer_versioned(
                "1001",
                2,
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
                false,
                true, // camera off -> a=recvonly on primary video channel
            )
            .unwrap();

        assert!(offer.contains("o=- 1001 2 IN IP4 "));

        // Split into m= sections to verify [MS-SDPEXT] §3.1.5.34.1 invariants verbatim
        let video_blocks: Vec<&str> = offer
            .split("\r\nm=")
            .skip(1)
            .filter(|b| b.starts_with("video "))
            .collect();
        assert_eq!(
            video_blocks.len(),
            4,
            "expected 4 multiplexed m=video gallery channels"
        );

        let expected_ranges = ["1001-1100", "1101-1200", "1201-1300", "1301-1400"];
        for (idx, block) in video_blocks.iter().enumerate() {
            assert!(
                block.contains("a=label:main-video"),
                "channel {idx} missing a=label:main-video"
            );
            assert!(
                block.contains(&format!("a=x-ssrc-range:{}", expected_ranges[idx])),
                "channel {idx} missing expected ssrc range {}",
                expected_ranges[idx]
            );
            assert!(
                block.contains("a=ice-ufrag:sfbv"),
                "channel {idx} must share matching a=ice-ufrag"
            );
            assert!(
                block.contains("a=ice-pwd:"),
                "channel {idx} must share matching a=ice-pwd"
            );
            if idx == 0 {
                assert!(
                    block.contains("a=candidate:"),
                    "primary m=video channel must carry a=candidate lines"
                );
                assert!(
                    block.contains("a=recvonly"),
                    "video_recvonly=true must emit a=recvonly on primary channel"
                );
            } else {
                assert!(
                    !block.contains("a=candidate:"),
                    "multiplexed m=video channel {idx} MUST omit a=candidate lines (SfB 2019 rejects duplicates)"
                );
                assert!(
                    block.contains("a=recvonly"),
                    "multiplexed m=video channel {idx} must be a=recvonly"
                );
            }
        }

        // Camera back on -> version incremented and primary channel returns to a=sendrecv
        let offer_on = session
            .build_av_sdp_offer_versioned(
                "1001",
                3,
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
                false,
                false,
            )
            .unwrap();
        let primary_on = offer_on
            .split("\r\nm=")
            .skip(1)
            .find(|b| b.starts_with("video "))
            .unwrap();
        assert!(primary_on.contains("a=sendrecv"));
        assert!(!primary_on.contains("a=recvonly"));
    }
}
