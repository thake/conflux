mod proxy;
mod sdp;
#[cfg(test)]
mod tests;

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
struct NiceAddress {
    _private: [u8; 0],
}
#[repr(C)]
struct GSList {
    _private: [u8; 0],
}

const NICE_COMPATIBILITY_RFC5245: c_int = 0;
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
    fn nice_address_new() -> *mut NiceAddress;
    fn nice_address_set_from_string(addr: *mut NiceAddress, str_: *const c_char) -> c_int;
    fn nice_address_free(addr: *mut NiceAddress);
    fn nice_agent_add_local_address(agent: *mut NiceAgent, addr: *mut NiceAddress) -> c_int;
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

/// Native `libnice` (`NICE_COMPATIBILITY_RFC5245`) multi-stream ICE + `[MS-TURN]` session
/// supporting full-duplex Audio (`m=audio`) and Video / VbSS Screen Sharing (`m=video`).
pub struct NiceIceSession {
    agent: usize,     // *mut NiceAgent
    main_loop: usize, // *mut GMainLoop
    main_ctx: usize,  // *mut GMainContext
    stream_id: c_uint,
    video_stream_id: Option<c_uint>,
    audio_ssrc_base: u32,
    video_ssrc_base: u32,
    remote_audio_candidates: Mutex<Option<(String, String, String)>>,
    remote_video_candidates: Mutex<Option<(String, String, String)>>,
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

    /// Gathers a standalone VbSS (`applicationsharing-video`) ICE + Edge relay session
    /// with a single 2-component (`RTP` + `RTCP`) video stream for `RTCASMCU`.
    pub async fn gather_vbss(mras: Option<&MediaRelayAccessToken>) -> Result<Self> {
        Self::gather_inner(mras, false, true).await
    }

    /// Creates a `libnice` `OC2007R2` ICE agent for Audio (`m=audio`) and optionally Video / VbSS (`m=video`),
    /// registers MRAS Edge relays (UDP 3478 + Pseudo-TLS TCP 443), and gathers all candidates.
    pub async fn gather_av(
        mras: Option<&MediaRelayAccessToken>,
        include_video: bool,
    ) -> Result<Self> {
        Self::gather_inner(mras, true, include_video).await
    }

    async fn gather_inner(
        mras: Option<&MediaRelayAccessToken>,
        include_audio: bool,
        include_video: bool,
    ) -> Result<Self> {
        type ResolvedRelay = (String, Option<u16>, Option<u16>, String, String);
        let mut resolved_relays: Vec<ResolvedRelay> = Vec::new();
        let mut first_relay_target: Option<(String, u16)> = None;
        if let Some(tok) = mras {
            for r in &tok.relays {
                let port = r.tcp_port.unwrap_or(443);
                if first_relay_target.is_none() {
                    first_relay_target = Some((r.host_name.clone(), port));
                }
                if let Ok(Ok(addrs)) = tokio::time::timeout(
                    Duration::from_secs(3),
                    tokio::net::lookup_host((r.host_name.as_str(), port)),
                )
                .await
                {
                    let addrs: Vec<SocketAddr> = addrs.collect();
                    let chosen_v4 = addrs.iter().copied().find(SocketAddr::is_ipv4);
                    let chosen_v6 = addrs.iter().copied().find(SocketAddr::is_ipv6);
                    for chosen in [chosen_v4, chosen_v6].into_iter().flatten() {
                        let ip_str = chosen.ip().to_string();
                        if !resolved_relays.iter().any(|(existing, up, tp, _, _)| {
                            existing == &ip_str && *up == r.udp_port && *tp == r.tcp_port
                        }) {
                            resolved_relays.push((
                                ip_str,
                                r.udp_port,
                                r.tcp_port,
                                tok.username.clone(),
                                tok.password.clone(),
                            ));
                        }
                    }
                }
            }
        }

        let nice_proxy = proxy::resolve_nice_proxy(first_relay_target.as_ref()).await;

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
            let agent = nice_agent_new(ctx, NICE_COMPATIBILITY_RFC5245);
            if agent.is_null() {
                g_main_loop_unref(main_loop);
                g_main_context_unref(ctx);
                return Err(SfbError::MediaNegotiation(
                    "nice_agent_new returned NULL".into(),
                ));
            }
            if let Some(ref pcfg) = nice_proxy {
                proxy::apply_nice_proxy(agent as *mut c_void, pcfg);
            }
            if let Ok(local_ip) = std::env::var("CONFLUX_SFB_LOCAL_IP")
                && let Ok(c_ip) = CString::new(local_ip.trim())
            {
                let addr = nice_address_new();
                if !addr.is_null() {
                    if nice_address_set_from_string(addr, c_ip.as_ptr()) != 0 {
                        let ok = nice_agent_add_local_address(agent, addr);
                        info!(local_ip = %local_ip.trim(), ok, "Added explicit libnice local address");
                    }
                    nice_address_free(addr);
                }
            }

            let audio_stream_id = if include_audio {
                let sid = nice_agent_add_stream(agent, 2);
                let audio_name = CString::new("audio").unwrap();
                nice_agent_set_stream_name(agent, sid, audio_name.as_ptr());
                let c_ufrag = CString::new(sdp::random_ice_ufrag()).unwrap();
                let c_pwd = CString::new(sdp::random_ice_pwd()).unwrap();
                nice_agent_set_local_credentials(agent, sid, c_ufrag.as_ptr(), c_pwd.as_ptr());
                Some(sid)
            } else {
                None
            };

            let video_stream_id = if include_video {
                let vid_id = nice_agent_add_stream(agent, 2);
                let vid_name = CString::new("video").unwrap();
                nice_agent_set_stream_name(agent, vid_id, vid_name.as_ptr());
                let v_ufrag = CString::new(sdp::random_ice_ufrag()).unwrap();
                let v_pwd = CString::new(sdp::random_ice_pwd()).unwrap();
                nice_agent_set_local_credentials(agent, vid_id, v_ufrag.as_ptr(), v_pwd.as_ptr());
                Some(vid_id)
            } else {
                None
            };

            let stream_id = audio_stream_id
                .or(video_stream_id)
                .ok_or_else(|| SfbError::MediaNegotiation("no ICE streams configured".into()))?;
            let expected_streams = usize::from(include_audio) + usize::from(include_video);

            let cb_box = Box::new(CallbackState {
                expected_streams,
                gathered_streams: AtomicUsize::new(0),
                gathering_done: Mutex::new(Some(gather_tx)),
                audio_stream_id: audio_stream_id.unwrap_or(0),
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

            let mut all_streams = Vec::with_capacity(2);
            if let Some(aid) = audio_stream_id {
                all_streams.push(aid);
            }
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
        let audio_ssrc_base = sdp::random_ssrc_base();
        let mut video_ssrc_base = sdp::random_ssrc_base();
        while video_ssrc_base.abs_diff(audio_ssrc_base) < 10_000 {
            video_ssrc_base = sdp::random_ssrc_base();
        }
        let session = Self {
            agent,
            main_loop,
            main_ctx: ctx,
            stream_id,
            video_stream_id,
            audio_ssrc_base,
            video_ssrc_base,
            remote_audio_candidates: Mutex::new(None),
            remote_video_candidates: Mutex::new(None),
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
