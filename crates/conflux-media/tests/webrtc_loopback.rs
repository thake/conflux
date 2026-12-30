pub use conflux_media::synthetic::packetize_vp8_extended;
pub use conflux_media::webrtc::*;
pub use conflux_media::*;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use str0m::change::SdpOffer;
use str0m::{Candidate, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

#[path = "webrtc_loopback/e2ee_sctp.rs"]
mod e2ee_sctp;
#[path = "webrtc_loopback/loopback.rs"]
mod loopback;
#[path = "webrtc_loopback/simulcast_codecs.rs"]
mod simulcast_codecs;
#[path = "webrtc_loopback/turn_audio.rs"]
mod turn_audio;
