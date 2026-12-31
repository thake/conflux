//! Pure-Rust RFC 8851/8853 simulcast layer ladder specifications and SFU spatial subscription bitmask.

/// Bitmask flags representing LiveKit `SubscribedQualityUpdate` spatial layers requested by
/// the SFU for our outbound camera track. Used lock-free inside `WebRtcVideoSender` and
/// `WebRtcPeer` BWE probing to pause unsubscribed encoder branches (`valve drop=true`) at 0% CPU.
pub const SIMULCAST_MASK_Q: u8 = 0b001;
pub const SIMULCAST_MASK_H: u8 = 0b010;
pub const SIMULCAST_MASK_F: u8 = 0b100;
pub const SIMULCAST_MASK_ALL: u8 = SIMULCAST_MASK_Q | SIMULCAST_MASK_H | SIMULCAST_MASK_F;

pub fn sfu_mask_allows_layer(mask: u8, rid: &str, layer_count: usize) -> bool {
    match rid {
        "q" => true,
        "h" => (mask & SIMULCAST_MASK_H) != 0,
        "f" => {
            if layer_count <= 2 {
                // On 2-layer SD ladders (`q` + `f`), either Medium or High SFU demand maps to `f`.
                (mask & (SIMULCAST_MASK_F | SIMULCAST_MASK_H)) != 0
            } else {
                (mask & SIMULCAST_MASK_F) != 0
            }
        }
        _ => mask != 0,
    }
}

/// Spatial and bitrate specification for one outbound RFC 8851/8853 simulcast video layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulcastLayerSpec {
    pub rid: String,
    pub width: i32,
    pub height: i32,
    pub max_bitrate_bps: u32,
    pub max_fps: i32,
}

impl SimulcastLayerSpec {
    /// Resolution-adaptive SFU webcam simulcast ladder matching LiveKit's official JS/Chrome SDK:
    /// - **360p / 480p SD (`< 1100w && < 640h`):** **2 layers** (`"q"` thumbnail + `"f"` full) —
    ///   eliminates the redundant middle encoder branch for ~20% lower encode CPU & bitrate.
    /// - **720p HD (`1280×720`) & 1080p Full HD (`1920×1080`):** **3 layers** (`"q"` / `"h"` / `"f"`:
    ///   `320×180`/`640×360`/`1280×720` at 720p; `480×270`/`960×540`/`1920×1080` at 1080p).
    pub fn default_webcam_layers(width: i32, height: i32, fps: i32) -> Vec<Self> {
        let even = |v: i32| ((v.max(64)) / 2) * 2;
        let fw = even(width);
        let fh = even(height);
        let top_fps = fps.max(15);

        // 720p HD & 1080p Full HD: full 3-layer spatial ladder (`q` / `h` / `f`)
        if fw >= 1100 || fh >= 640 {
            let hw = even((fw / 2).max(240));
            let hh = even((fh / 2).max(180));
            // Keep quarter-layer >= 176x132 so hardware encoders (VA-API min 128x128, NVENC min 145x49) link cleanly.
            let qw = even((fw / 4).max(176));
            let qh = even((fh / 4).max(132));
            let (q_bps, h_bps, f_bps) = if fw >= 1600 || fh >= 900 {
                // 1080p Full HD ladder (480x270 / 960x540 / 1920x1080)
                (250_000, 900_000, 3_200_000)
            } else {
                // 720p HD ladder (320x180 / 640x360 / 1280x720)
                (150_000, 500_000, 1_700_000)
            };
            return vec![
                Self {
                    rid: "q".to_string(),
                    width: qw,
                    height: qh,
                    max_bitrate_bps: q_bps,
                    max_fps: top_fps.min(15),
                },
                Self {
                    rid: "h".to_string(),
                    width: hw,
                    height: hh,
                    max_bitrate_bps: h_bps,
                    max_fps: top_fps.min(24),
                },
                Self {
                    rid: "f".to_string(),
                    width: fw,
                    height: fh,
                    max_bitrate_bps: f_bps,
                    max_fps: top_fps,
                },
            ];
        }

        // 360p / 480p SD: 2-layer ladder (`q` half-scale thumbnail + `f` full), matching Chrome & LiveKit JS SDK
        let qw = even((fw / 2).max(176));
        let qh = even((fh / 2).max(132));
        let (q_bps, f_bps) = if fh >= 440 {
            // 480p ladder (320x240 / 640x480)
            (150_000, 750_000)
        } else {
            // 360p ladder (320x180 / 640x360)
            (140_000, 650_000)
        };
        vec![
            Self {
                rid: "q".to_string(),
                width: qw,
                height: qh,
                max_bitrate_bps: q_bps,
                max_fps: top_fps.min(15),
            },
            Self {
                rid: "f".to_string(),
                width: fw,
                height: fh,
                max_bitrate_bps: f_bps,
                max_fps: top_fps,
            },
        ]
    }

    /// Adapts a webcam simulcast ladder to host CPU count and hardware-encode availability so
    /// 2–4 core CPU-only laptops or single-session ARM64 V4L2-M2M encoders are never oversubscribed.
    pub fn adapt_for_host_hardware(layers: Vec<Self>, hw_multi_session: bool) -> Vec<Self> {
        let cpus = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(2);
        Self::adapt_for_cpu_count(layers, hw_multi_session, cpus)
    }

    /// Pure deterministic core of [`Self::adapt_for_host_hardware`] parameterized by CPU count.
    pub fn adapt_for_cpu_count(
        mut layers: Vec<Self>,
        hw_multi_session: bool,
        cpus: usize,
    ) -> Vec<Self> {
        if hw_multi_session || layers.len() <= 1 {
            return layers;
        }
        if cpus <= 2 {
            // 1–2 core CPU-only machine: keep single top layer only (no parallel encoders)
            if let Some(top) = layers.pop() {
                return vec![top];
            }
        } else if cpus <= 4 && layers.len() >= 3 {
            // 3–4 core CPU-only machine: drop middle `h` layer -> 2 encoders (`q` + `f`)
            layers.retain(|l| l.rid != "h");
        }
        layers
    }

    /// Returns the expected negotiated simulcast RIDs for a webcam stream on the current host
    /// (`["q", "h", "f"]` on >=5-core or multi-session HW hosts, `["q", "f"]` on 3–4 core CPU-only
    /// hosts, or `[]` when single-layer / disabled via `CONFLUX_SIMULCAST=0`).
    pub fn negotiated_rids_for_host(
        width: i32,
        height: i32,
        fps: i32,
        hw_multi_session: bool,
    ) -> Vec<String> {
        if is_simulcast_env_disabled() {
            return Vec::new();
        }
        let adapted = Self::adapt_for_host_hardware(
            Self::default_webcam_layers(width.max(320), height.max(240), fps),
            hw_multi_session,
        );
        if adapted.len() <= 1 {
            Vec::new()
        } else {
            adapted.into_iter().map(|s| s.rid).collect()
        }
    }
}

/// Returns `true` when `CONFLUX_SIMULCAST=0` explicitly disables multi-layer simulcast encoding.
pub fn is_simulcast_env_disabled() -> bool {
    matches!(
        std::env::var("CONFLUX_SIMULCAST").ok().as_deref(),
        Some("0" | "false" | "off")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapt_for_cpu_count_scales_hd_simulcast_layers_deterministically() {
        let hd = SimulcastLayerSpec::default_webcam_layers(1280, 720, 20);
        let rids =
            |v: Vec<SimulcastLayerSpec>| -> Vec<String> { v.into_iter().map(|s| s.rid).collect() };
        assert_eq!(
            rids(SimulcastLayerSpec::adapt_for_cpu_count(
                hd.clone(),
                false,
                2
            )),
            vec!["f"]
        );
        assert_eq!(
            rids(SimulcastLayerSpec::adapt_for_cpu_count(
                hd.clone(),
                false,
                4
            )),
            vec!["q", "f"]
        );
        assert_eq!(
            rids(SimulcastLayerSpec::adapt_for_cpu_count(
                hd.clone(),
                false,
                8
            )),
            vec!["q", "h", "f"]
        );
        assert_eq!(
            rids(SimulcastLayerSpec::adapt_for_cpu_count(hd, true, 2)),
            vec!["q", "h", "f"]
        );
    }
}
