//! Optimized linear screen-share capture, DMA-BUF/`vapostproc` GPU acceleration, and RTCP PLI
//! keyframe rate-limiting helpers for [`super::WebRtcVideoSender`].

use crate::error::{MediaError, Result};
use crate::hwaccel::BuiltVideoEncoder;
use gstreamer as gst;
use gstreamer::prelude::*;
use std::time::{Duration, Instant};

/// Minimum interval between RTCP PLI/FIR forced keyframes on outbound screen shares (RFC 4585).
/// Prevents viewer-join bursts or transient loss from forcing back-to-back full 1440p I-frames
/// into CPU `vp8enc`.
pub(super) const SCREENSHARE_PLI_COOLDOWN: Duration = Duration::from_millis(2500);

/// Returns `true` if a pending PLI/FIR keyframe request should be dispatched right now.
///
/// Camera streams honor PLI immediately (small resolutions / fast GOP recovery); screenshares
/// enforce [`SCREENSHARE_PLI_COOLDOWN`] so the flag stays armed until the cooldown elapses and
/// coalesces bursts into at most one full keyframe per second.
pub(super) fn should_emit_pli_keyframe(
    is_screenshare: bool,
    last_pli: Option<Instant>,
    now: Instant,
) -> bool {
    if !is_screenshare {
        return true;
    }
    last_pli.is_none_or(|prev| now.saturating_duration_since(prev) >= SCREENSHARE_PLI_COOLDOWN)
}

/// Attaches a pre-encode PLI/FIR probe onto the encoder's sink pad so keyframe requests arriving
/// during a static screen (`keepalive-time=1000ms`) fire on the next entering buffer rather than
/// waiting an extra keepalive interval after `appsink` finishes a P-frame.
pub(super) fn attach_pre_encode_pli_probe(
    enc: &BuiltVideoEncoder,
    is_screenshare: bool,
    keyframe_flag: std::sync::Arc<
        std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    >,
    last_pli_kf: std::sync::Arc<std::sync::Mutex<Option<Instant>>>,
) {
    let Some(enc_sink_pad) = enc.element.static_pad("sink") else {
        return;
    };
    let enc_weak = enc.downgrade();
    enc_sink_pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        if let Ok(guard) = keyframe_flag.try_lock()
            && let Some(ref flag) = *guard
            && flag.load(std::sync::atomic::Ordering::Relaxed)
        {
            let now = Instant::now();
            let can_emit = last_pli_kf
                .try_lock()
                .ok()
                .is_some_and(|g| should_emit_pli_keyframe(is_screenshare, *g, now));
            if can_emit && flag.swap(false, std::sync::atomic::Ordering::Relaxed) {
                if let Ok(mut lp) = last_pli_kf.try_lock() {
                    *lp = Some(now);
                }
                let _ = enc_weak.force_keyframe();
            }
        }
        gst::PadProbeReturn::Ok
    });
}

/// Builds upstream `capsfilter` caps for `pipewiresrc` screen capture.
///
/// - When `allow_dmabuf` is `true` (VA-API `vapostproc` available and HW accel enabled), prefers
///   `video/x-raw(memory:DMABuf)` with variable damage-driven framing (`framerate=0/1`) and exact
///   `max-framerate={max_fps}/1`, eliminating GNOME Shell / KWin synchronous GPU→CPU framebuffer
///   readbacks (`glReadPixels`), while keeping system-RAM `video/x-raw` structures as automatic
///   fallbacks when the compositor only offers MemFd/SHM buffers.
/// - Always places exact `max-framerate={max_fps}/1` BEFORE range fallbacks so `gst_caps_fixate()`
///   negotiates exact `{max_fps}/1` instead of fixating `[1/1, max_fps/1]` down to `1/1`.
pub fn build_pipewire_screen_caps(max_fps: i32, allow_dmabuf: bool) -> gst::Caps {
    let clamped = max_fps.clamp(1, 60);
    let max_frac = gst::Fraction::new(clamped, 1);
    let one_frac = gst::Fraction::new(1, 1);
    let zero_frac = gst::Fraction::new(0, 1);

    let mut caps = gst::Caps::new_empty();
    let caps_mut = caps.make_mut();

    if allow_dmabuf {
        let dmabuf_feat = gst::CapsFeatures::new(["memory:DMABuf"]);
        caps_mut.append_structure_full(
            gst::Structure::builder("video/x-raw")
                .field("framerate", zero_frac)
                .field("max-framerate", max_frac)
                .build(),
            Some(dmabuf_feat.clone()),
        );
        caps_mut.append_structure_full(
            gst::Structure::builder("video/x-raw")
                .field("framerate", zero_frac)
                .field("max-framerate", gst::FractionRange::new(one_frac, max_frac))
                .build(),
            Some(dmabuf_feat),
        );
    }

    caps_mut.append_structure(
        gst::Structure::builder("video/x-raw")
            .field("framerate", zero_frac)
            .field("max-framerate", max_frac)
            .build(),
    );
    caps_mut.append_structure(
        gst::Structure::builder("video/x-raw")
            .field("framerate", zero_frac)
            .field("max-framerate", gst::FractionRange::new(one_frac, max_frac))
            .build(),
    );
    caps_mut.append_structure(
        gst::Structure::builder("video/x-raw")
            .field("framerate", max_frac)
            .build(),
    );
    caps_mut.append_structure(
        gst::Structure::builder("video/x-raw")
            .field("framerate", gst::FractionRange::new(one_frac, max_frac))
            .build(),
    );
    caps
}

/// Builds output caps after `vapostproc` for GPU-accelerated screen sharing:
/// - For VA-API hardware encoders (`vah264enc`, `vavp9enc`, `vaav1enc`), prefers zero-copy
///   `video/x-raw(memory:VAMemory), format=NV12` so frames stay 100% on GPU silicon, falling back
///   to system memory if needed.
/// - For software encoders (`vp8enc`, `vp9enc`, `x264enc`), converts `BGRA → I420` and scales on
///   GPU via `vapostproc` before downloading the 2.67× smaller YUV420 buffer to system RAM.
pub(super) fn build_vapostproc_output_caps(
    width: i32,
    height: i32,
    enc: &BuiltVideoEncoder,
) -> gst::Caps {
    let mut caps = gst::Caps::new_empty();
    let caps_mut = caps.make_mut();
    if enc.is_hardware && enc.element_name.starts_with("va") {
        caps_mut.append_structure_full(
            gst::Structure::builder("video/x-raw")
                .field("format", enc.input_format)
                .field("width", width)
                .field("height", height)
                .build(),
            Some(gst::CapsFeatures::new(["memory:VAMemory"])),
        );
    }
    caps_mut.append_structure(
        gst::Structure::builder("video/x-raw")
            .field("format", enc.input_format)
            .field("width", width)
            .field("height", height)
            .build(),
    );
    caps
}

/// Builds and links a collapsed, zero-redundancy single-chain screen-share front-end directly into
/// `q_enc` (eliminating the unused `tee` and duplicate `videoconvert` from the webcam/simulcast
/// topology):
///
/// - **GPU VA-API path (`use_va_postproc == true`):**
///   `src -> [pw_filter (DMABuf preferred)] -> videorate -> vapostproc -> out_filter -> q_enc`
/// - **CPU fallback (`--no-hw-accel` or no `vapostproc`):**
///   `src -> [pw_filter] -> videorate -> videoscale -> videoconvert (n-threads) -> out_filter -> q_enc`
#[allow(clippy::too_many_arguments)]
pub(super) fn link_linear_screenshare_frontend(
    pipeline: &gst::Pipeline,
    src: &gst::Element,
    rate: &gst::Element,
    q_enc: &gst::Element,
    is_pipewire_screen: bool,
    use_va_postproc: bool,
    max_fps: i32,
    width: i32,
    height: i32,
    csc_threads: u32,
    built_enc: &BuiltVideoEncoder,
) -> Result<()> {
    let pw_filter = if is_pipewire_screen {
        let pw_caps = build_pipewire_screen_caps(max_fps, use_va_postproc);
        Some(
            gst::ElementFactory::make("capsfilter")
                .property("caps", &pw_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("capsfilter".into()))?,
        )
    } else {
        None
    };

    if use_va_postproc {
        let vpp = gst::ElementFactory::make("vapostproc")
            .build()
            .map_err(|_| MediaError::MissingElement("vapostproc".into()))?;
        let out_caps = build_vapostproc_output_caps(width, height, built_enc);
        let out_filter = gst::ElementFactory::make("capsfilter")
            .property("caps", &out_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        if let Some(ref pwf) = pw_filter {
            pipeline
                .add_many([src, pwf, rate, &vpp, &out_filter, q_enc])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([src, pwf, rate, &vpp, &out_filter, q_enc])
        } else {
            pipeline
                .add_many([src, rate, &vpp, &out_filter, q_enc])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([src, rate, &vpp, &out_filter, q_enc])
        }
        .map_err(|e| MediaError::Pipeline(format!("WebRTC VA-API screenshare link failed: {e}")))?;
        tracing::info!(
            encoder = %built_enc.element_name,
            hw_encoder = built_enc.is_hardware,
            dmabuf = is_pipewire_screen,
            width,
            height,
            max_fps,
            "Linked GPU vapostproc linear screenshare pipeline"
        );
        return Ok(());
    }

    let scale = gst::ElementFactory::make("videoscale")
        .property("add-borders", true)
        .build()
        .map_err(|_| MediaError::MissingElement("videoscale".into()))?;
    let conv = gst::ElementFactory::make("videoconvert")
        .property("n-threads", csc_threads)
        .build()
        .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
    let out_caps = gst::Caps::builder("video/x-raw")
        .field("format", built_enc.input_format)
        .field("width", width)
        .field("height", height)
        .build();
    let out_filter = gst::ElementFactory::make("capsfilter")
        .property("caps", &out_caps)
        .build()
        .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;

    if let Some(ref pwf) = pw_filter {
        pipeline
            .add_many([src, pwf, rate, &scale, &conv, &out_filter, q_enc])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([src, pwf, rate, &scale, &conv, &out_filter, q_enc])
    } else {
        pipeline
            .add_many([src, rate, &scale, &conv, &out_filter, q_enc])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([src, rate, &scale, &conv, &out_filter, q_enc])
    }
    .map_err(|e| MediaError::Pipeline(format!("WebRTC CPU screenshare link failed: {e}")))
}

impl super::WebRtcVideoSender {
    pub fn encoder_name(&self) -> &str {
        &self.encoder.element_name
    }

    pub fn is_hardware_encoder(&self) -> bool {
        self.encoder.is_hardware
    }

    pub fn encoder_label(&self) -> String {
        self.encoder.display_label()
    }

    pub fn set_keyframe_flag(&self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        if let Ok(mut guard) = self.keyframe_flag.lock() {
            *guard = Some(flag);
        }
    }

    pub fn set_quality_controller(&self, q: std::sync::Arc<crate::AdaptiveVideoQuality>) {
        if let Ok(mut guard) = self.quality.lock() {
            *guard = Some(q);
        }
    }

    /// Attaches a lock-free SFU subscribed-layer bitmask (driven by LiveKit
    /// `SubscribedQualityUpdate`) so unsubscribed spatial layers pause at 0% encode CPU.
    pub fn set_sfu_subscribed_mask(&self, mask: std::sync::Arc<std::sync::atomic::AtomicU8>) {
        if let Ok(mut guard) = self.sfu_subscribed_mask.lock() {
            *guard = Some(mask);
        }
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.applied_bitrate_bps
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn force_keyframe(&self) {
        if self.layer_states.is_empty() {
            let _ = self.encoder.force_keyframe();
        } else {
            for l in &self.layer_states {
                l.force_kf.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = l.encoder.force_keyframe();
            }
        }
    }

    pub fn preview_sink_element(&self) -> Option<&gst::Element> {
        self.preview_sink.as_ref()
    }

    pub fn sent_frame_count(&self) -> u64 {
        self.sent_frames.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl std::fmt::Debug for super::WebRtcVideoSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebRtcVideoSender")
            .field("encoder", &self.encoder.element_name)
            .field("codec", &self.encoder.codec)
            .finish_non_exhaustive()
    }
}

impl Drop for super::WebRtcVideoSender {
    fn drop(&mut self) {
        crate::pipeline::clear_stream_ended_callback(&self.on_stream_ended);
        for sink in &self.appsinks {
            sink.set_callbacks(gstreamer_app::AppSinkCallbacks::builder().build());
        }
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipewire_screen_caps_fixate_to_exact_protocol_fps_on_dmabuf_and_shm() {
        let _ = gst::init();
        let gnome_shell_dmabuf = {
            let mut c = gst::Caps::new_empty();
            let cm = c.make_mut();
            cm.append_structure_full(
                gst::Structure::builder("video/x-raw")
                    .field("format", "DMA_DRM")
                    .field("drm-format", "AR24:0x0200000000000901")
                    .field("width", 2560i32)
                    .field("height", 1440i32)
                    .field("framerate", gst::Fraction::new(0, 1))
                    .field(
                        "max-framerate",
                        gst::FractionRange::new(
                            gst::Fraction::new(1, 1),
                            gst::Fraction::new(60, 1),
                        ),
                    )
                    .build(),
                Some(gst::CapsFeatures::new(["memory:DMABuf"])),
            );
            cm.append_structure(
                gst::Structure::builder("video/x-raw")
                    .field("format", "BGRA")
                    .field("width", 2560i32)
                    .field("height", 1440i32)
                    .field("framerate", gst::Fraction::new(0, 1))
                    .field(
                        "max-framerate",
                        gst::FractionRange::new(
                            gst::Fraction::new(1, 1),
                            gst::Fraction::new(60, 1),
                        ),
                    )
                    .build(),
            );
            c
        };

        for target_fps in [5, 10, 15, 30] {
            // 1. DMA-BUF enabled -> selects zero-copy memory:DMABuf at exact target_fps/1
            let pw_dmabuf = build_pipewire_screen_caps(target_fps, true);
            let mut inter_dma =
                gnome_shell_dmabuf.intersect_with_mode(&pw_dmabuf, gst::CapsIntersectMode::First);
            inter_dma.fixate();
            let feat = inter_dma.features(0).expect("dmabuf features");
            assert!(
                feat.contains("memory:DMABuf"),
                "DMA-BUF-capable path must prefer memory:DMABuf"
            );
            let s_dma = inter_dma.structure(0).expect("dmabuf structure");
            assert_eq!(
                s_dma.get::<gst::Fraction>("framerate").unwrap(),
                gst::Fraction::new(0, 1)
            );
            assert_eq!(
                s_dma.get::<gst::Fraction>("max-framerate").unwrap(),
                gst::Fraction::new(target_fps, 1),
                "DMA-BUF max-framerate must fixate to exact {target_fps}/1, NOT 1/1"
            );

            // 2. CPU-only (--no-hw-accel) -> selects system RAM video/x-raw at exact target_fps/1
            let pw_cpu = build_pipewire_screen_caps(target_fps, false);
            let mut inter_cpu =
                gnome_shell_dmabuf.intersect_with_mode(&pw_cpu, gst::CapsIntersectMode::First);
            inter_cpu.fixate();
            let s_cpu = inter_cpu.structure(0).expect("cpu structure");
            assert_eq!(
                s_cpu.get::<gst::Fraction>("framerate").unwrap(),
                gst::Fraction::new(0, 1)
            );
            assert_eq!(
                s_cpu.get::<gst::Fraction>("max-framerate").unwrap(),
                gst::Fraction::new(target_fps, 1),
                "CPU max-framerate must fixate to exact {target_fps}/1, NOT 1/1"
            );
        }
    }

    #[test]
    fn screenshare_pli_cooldown_coalesces_bursts_without_delaying_cameras() {
        let t0 = Instant::now();
        assert!(should_emit_pli_keyframe(true, None, t0));
        assert!(!should_emit_pli_keyframe(
            true,
            Some(t0),
            t0 + Duration::from_millis(250)
        ));
        assert!(!should_emit_pli_keyframe(
            true,
            Some(t0),
            t0 + Duration::from_millis(2499)
        ));
        assert!(should_emit_pli_keyframe(
            true,
            Some(t0),
            t0 + Duration::from_millis(2500)
        ));
        // Webcam streams never throttle PLI
        assert!(should_emit_pli_keyframe(
            false,
            Some(t0),
            t0 + Duration::from_millis(50)
        ));
    }
}
