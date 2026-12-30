use gstreamer::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaDeviceInfo {
    pub display_name: String,
    pub device_class: String,
    /// PipeWire `object.serial` / `node.name` or V4L2 `/dev/videoX` path for targeting
    /// this device in `pipewiresrc` / `pipewiresink` / `v4l2src`.
    pub target_object: Option<String>,
}

/// Categorized snapshot of all audio input, audio output, and camera devices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceSnapshot {
    pub mics: Vec<MediaDeviceInfo>,
    pub speakers: Vec<MediaDeviceInfo>,
    pub cameras: Vec<MediaDeviceInfo>,
}

impl DeviceSnapshot {
    /// Splits a raw `list_devices()` vector into categorized microphones, speakers, and cameras.
    pub fn from_devices(all: Vec<MediaDeviceInfo>) -> Self {
        let mut snap = Self::default();
        for d in all {
            if d.device_class.contains("Audio/Source") {
                snap.mics.push(d);
            } else if d.device_class.contains("Audio/Sink") {
                snap.speakers.push(d);
            } else if d.device_class.contains("Video/Source") {
                snap.cameras.push(d);
            }
        }
        snap
    }

    /// Captures a fresh snapshot of all currently connected audio/video devices.
    pub fn capture_now() -> Self {
        Self::from_devices(list_devices())
    }
}

/// Result of reconciling a refreshed device list against the user's current selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceReconcileResult {
    /// Target object list for the dropdown (`targets[0] == None` represents "System Default").
    pub targets: Vec<Option<String>>,
    /// Index to select in the dropdown (`0` = System Default, `1..` = matching device).
    pub selected_index: usize,
    /// Active target after reconciliation (`None` = System Default).
    pub resolved_target: Option<String>,
    /// `true` when the previously selected non-default device disappeared (unplugged).
    pub fell_back_to_default: bool,
}

/// Pure-core reconciler: builds the updated dropdown target vector (`[None, dev0, dev1, ...]`)
/// and preserves `current_target` when still present, or falls back to `System Default` (`0`)
/// with `fell_back_to_default = true` when the active device was unplugged.
pub fn reconcile_device_selection(
    devices: &[MediaDeviceInfo],
    current_target: Option<&str>,
) -> DeviceReconcileResult {
    let mut targets = Vec::with_capacity(devices.len() + 1);
    targets.push(None);
    for d in devices {
        targets.push(d.target_object.clone());
    }
    match current_target {
        None => DeviceReconcileResult {
            targets,
            selected_index: 0,
            resolved_target: None,
            fell_back_to_default: false,
        },
        Some(wanted) => {
            if let Some(pos) = devices
                .iter()
                .position(|d| d.target_object.as_deref() == Some(wanted))
            {
                DeviceReconcileResult {
                    targets,
                    selected_index: pos + 1,
                    resolved_target: Some(wanted.to_string()),
                    fell_back_to_default: false,
                }
            } else {
                DeviceReconcileResult {
                    targets,
                    selected_index: 0,
                    resolved_target: None,
                    fell_back_to_default: true,
                }
            }
        }
    }
}

fn extract_target(d: &gstreamer::Device) -> Option<String> {
    let props = d.properties()?;
    let alsa_template_dev = if props
        .get::<String>("device.api")
        .ok()
        .is_some_and(|a| a.eq_ignore_ascii_case("alsa"))
        && let Ok(el) = d.create_element(None)
        && el.find_property("device").is_some()
    {
        el.property::<Option<String>>("device")
    } else {
        None
    };
    extract_target_from_props(
        &d.device_class(),
        props.as_ref(),
        alsa_template_dev.as_deref(),
    )
}

fn extract_target_from_props(
    device_class: &str,
    props: &gstreamer::StructureRef,
    alsa_template_dev: Option<&str>,
) -> Option<String> {
    // For Linux video cameras, prefer the direct V4L2 device path (e.g. `/dev/video4`) over
    // PipeWire's numeric `object.serial`: targeted `pipewiresrc` can fail caps negotiation with
    // `-22 (Invalid argument)` on DMABuf-first USB webcams when downstream requests scaled RGBA/I420.
    if device_class.contains("Video/Source") {
        if let Ok(path) = props.get::<String>("api.v4l2.path")
            && path.starts_with("/dev/video")
        {
            return Some(path);
        }
        if let Ok(path) = props.get::<String>("object.path")
            && let Some(dev) = path.strip_prefix("v4l2:")
            && dev.starts_with("/dev/video")
        {
            return Some(dev.to_string());
        }
        if let Ok(path) = props.get::<String>("device.path")
            && path.starts_with("/dev/video")
        {
            return Some(path);
        }
    }
    // Prefer stable PipeWire `node.name` ahead of ephemeral numeric `object.serial` (which changes
    // across reboots / PipeWire restarts / USB replugs).
    if let Ok(name) = props.get::<String>("node.name")
        && !name.is_empty()
    {
        return Some(name);
    }
    // PulseAudio provider targets (`pulsesrc` / `pulsesink` `device=<name>`)
    if let Ok(internal) = props.get::<String>("internal-name")
        && !internal.is_empty()
    {
        return Some(format!("pulse:{internal}"));
    }
    let is_pulse_api = props
        .get::<String>("device.api")
        .ok()
        .is_some_and(|a| a.eq_ignore_ascii_case("pulse"));
    if is_pulse_api
        && let Ok(pa_name) = props.get::<String>("device.name")
        && !pa_name.is_empty()
    {
        return Some(format!("pulse:{pa_name}"));
    }
    // ALSA provider targets (`alsasrc` / `alsasink`): `gstalsadeviceprovider` only exposes
    // `alsa.card` and `alsa.id` (PCM stream name) in device properties, NOT `alsa.device`, so
    // non-zero PCMs (e.g. HDMI `hw:0,8`, headset `hw:1,1`) must be read from the NULL-state
    // template element's `device` property (never opens hardware) and rewritten `hw:` -> `plughw:`.
    if let Some(raw_dev) = alsa_template_dev
        && !raw_dev.is_empty()
    {
        let normalized = if let Some(rest) = raw_dev.strip_prefix("hw:") {
            format!("plughw:{rest}")
        } else {
            raw_dev.to_string()
        };
        return Some(format!("alsa:{normalized}"));
    }
    if let Ok(path) = props.get::<String>("device.path")
        && (path.starts_with("plughw:")
            || path.starts_with("hw:")
            || path.starts_with("default:")
            || path.starts_with("sysdefault:")
            || path.starts_with("front:"))
    {
        let normalized = if let Some(rest) = path.strip_prefix("hw:") {
            format!("plughw:{rest}")
        } else {
            path
        };
        return Some(format!("alsa:{normalized}"));
    }
    let alsa_dev_idx = props
        .get::<i32>("alsa.device")
        .ok()
        .or_else(|| {
            props
                .get::<String>("alsa.device")
                .ok()
                .and_then(|s| s.parse::<i32>().ok())
        })
        .unwrap_or(0)
        .max(0);
    if let Ok(card_id) = props.get::<String>("alsa.card_id")
        && !card_id.is_empty()
    {
        return Some(format!("alsa:plughw:CARD={card_id},DEV={alsa_dev_idx}"));
    }
    if let Some(card_num) = props
        .get::<i32>("alsa.card")
        .ok()
        .or_else(|| {
            props
                .get::<String>("alsa.card")
                .ok()
                .and_then(|s| s.parse::<i32>().ok())
        })
        .filter(|&c| c >= 0)
    {
        return Some(format!("alsa:plughw:{card_num},{alsa_dev_idx}"));
    }
    if let Ok(path) = props.get::<String>("device.path")
        && !path.is_empty()
        && !path.starts_with("/dev/snd/")
    {
        return Some(path);
    }
    // Last resort: numeric `object.serial`
    if let Ok(serial) = props.get::<u64>("object.serial") {
        return Some(serial.to_string());
    }
    if let Ok(serial) = props.get::<i64>("object.serial") {
        return Some(serial.to_string());
    }
    if let Ok(serial) = props.get::<u32>("object.serial") {
        return Some(serial.to_string());
    }
    if let Ok(serial) = props.get::<String>("object.serial")
        && !serial.is_empty()
    {
        return Some(serial);
    }
    None
}

fn is_pulse_monitor_props(props: &gstreamer::StructureRef, display_name: &str) -> bool {
    props
        .get::<String>("device.class")
        .ok()
        .is_some_and(|c| c.eq_ignore_ascii_case("monitor"))
        || props
            .get::<String>("internal-name")
            .ok()
            .is_some_and(|n| n.ends_with(".monitor"))
        || display_name.to_ascii_lowercase().contains("monitor of ")
}

/// Discovers a PulseAudio monitor audio source (`*.monitor` or `device.class == "monitor"`)
/// for desktop/system audio capture when PipeWire is unavailable. Never returns a microphone.
pub(crate) fn find_pulse_monitor_source() -> Option<String> {
    let _ = gstreamer::init();
    let monitor = gstreamer::DeviceMonitor::new();
    let _ = monitor.start();
    let all_devices = monitor.devices();
    let default_sink_name: Option<String> = all_devices.iter().find_map(|d| {
        if !d.device_class().contains("Audio/Sink") {
            return None;
        }
        let props = d.properties()?;
        let is_default = props.get::<bool>("is-default").unwrap_or(false);
        if !is_default {
            return None;
        }
        props
            .get::<String>("internal-name")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                props
                    .get::<String>("node.name")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
    });
    let expected_default_monitor = default_sink_name.map(|s| format!("{s}.monitor"));

    let mut fallback_monitor: Option<String> = None;
    let mut preferred_monitor: Option<String> = None;
    for d in all_devices {
        if !d.device_class().contains("Audio/Source") {
            continue;
        }
        let Some(props) = d.properties() else {
            continue;
        };
        let is_monitor = is_pulse_monitor_props(props.as_ref(), &d.display_name());
        if !is_monitor {
            continue;
        }
        let name = props
            .get::<String>("internal-name")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                props
                    .get::<String>("node.name")
                    .ok()
                    .filter(|s| !s.is_empty())
            });
        let Some(name) = name else {
            continue;
        };
        if expected_default_monitor.as_deref() == Some(name.as_str()) {
            preferred_monitor = Some(name);
            break;
        }
        if fallback_monitor.is_none() {
            fallback_monitor = Some(name);
        }
    }
    monitor.stop();
    preferred_monitor.or(fallback_monitor)
}

fn is_ir_only_camera(d: &gstreamer::Device) -> bool {
    if !d.device_class().contains("Video/Source") {
        return false;
    }
    let Some(caps) = d.caps() else {
        return false;
    };
    if caps.is_empty() {
        return false;
    }
    caps.iter().all(|s| {
        let fmt = s.get::<&str>("format").ok().unwrap_or("");
        let drm = s.get::<&str>("drm-format").ok().unwrap_or("").trim();
        matches!(fmt, "GRAY8" | "GRAY16_LE" | "GRAY16_BE")
            || (fmt == "DMA_DRM" && matches!(drm, "R8" | "R16"))
    })
}

fn map_gst_devices(monitor: &gstreamer::DeviceMonitor) -> Vec<MediaDeviceInfo> {
    let mut devices: Vec<MediaDeviceInfo> = monitor
        .devices()
        .into_iter()
        .filter(|d| !is_ir_only_camera(d))
        .map(|d| MediaDeviceInfo {
            display_name: d.display_name().to_string(),
            device_class: d.device_class().to_string(),
            target_object: extract_target(&d),
        })
        .collect();
    // Disambiguate duplicate display names within the same device class (e.g. multiple HDMI
    // sinks or identical USB webcams) so Settings dropdown labels are always distinguishable.
    let mut name_counts: std::collections::HashMap<(String, String), usize> =
        std::collections::HashMap::new();
    for d in &devices {
        *name_counts
            .entry((d.device_class.clone(), d.display_name.clone()))
            .or_insert(0) += 1;
    }
    let mut seen_idx: std::collections::HashMap<(String, String), usize> =
        std::collections::HashMap::new();
    for d in &mut devices {
        let key = (d.device_class.clone(), d.display_name.clone());
        if name_counts.get(&key).copied().unwrap_or(0) > 1 {
            let n = seen_idx.entry(key).or_insert(0);
            *n += 1;
            let suffix = d
                .target_object
                .as_deref()
                .filter(|t| t.starts_with("/dev/video"))
                .map(str::to_string)
                .unwrap_or_else(|| format!("#{n}"));
            d.display_name = format!("{} ({suffix})", d.display_name);
        }
    }
    devices
}

/// Enumerates audio/video devices visible to GStreamer / PipeWire on Linux.
pub fn list_devices() -> Vec<MediaDeviceInfo> {
    let _ = gstreamer::init();
    let monitor = gstreamer::DeviceMonitor::new();
    let _ = monitor.start();
    let devices = map_gst_devices(&monitor);
    monitor.stop();
    devices
}

/// Lists available audio input (microphone) devices.
pub fn list_audio_inputs() -> Vec<MediaDeviceInfo> {
    list_devices()
        .into_iter()
        .filter(|d| d.device_class.contains("Audio/Source"))
        .collect()
}

/// Lists available audio output (speaker/headset) devices.
pub fn list_audio_outputs() -> Vec<MediaDeviceInfo> {
    list_devices()
        .into_iter()
        .filter(|d| d.device_class.contains("Audio/Sink"))
        .collect()
}

/// Lists available video input (webcam) devices.
pub fn list_cameras() -> Vec<MediaDeviceInfo> {
    list_devices()
        .into_iter()
        .filter(|d| d.device_class.contains("Video/Source"))
        .collect()
}

/// Background GStreamer `DeviceMonitor` watcher that invokes `on_change` with a debounced
/// [`DeviceSnapshot`] whenever an audio input, audio output, or camera is plugged in or removed.
pub struct DeviceHotplugWatcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl DeviceHotplugWatcher {
    /// Starts watching PipeWire / PulseAudio / V4L2 device hot-plug events on a dedicated thread.
    /// Dropping the returned handle stops the monitor and joins the thread cleanly.
    pub fn start<F>(on_change: F) -> Self
    where
        F: Fn(DeviceSnapshot) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("conflux-device-hotplug".into())
            .spawn(move || {
                let _ = gstreamer::init();
                let monitor = gstreamer::DeviceMonitor::new();
                monitor.add_filter(Some("Audio/Source"), None);
                monitor.add_filter(Some("Audio/Sink"), None);
                monitor.add_filter(Some("Video/Source"), None);
                if monitor.start().is_err() {
                    tracing::warn!("Failed to start GStreamer DeviceMonitor for hot-plug watch");
                    return;
                }
                let bus = monitor.bus();
                let mut last_snapshot = DeviceSnapshot::from_devices(map_gst_devices(&monitor));
                let mut pending_emit_at: Option<Instant> = None;

                while !stop_bg.load(Ordering::Relaxed) {
                    let poll_timeout = if pending_emit_at.is_some() {
                        gstreamer::ClockTime::from_mseconds(50)
                    } else {
                        gstreamer::ClockTime::from_mseconds(200)
                    };
                    if let Some(msg) = bus.timed_pop_filtered(
                        poll_timeout,
                        &[
                            gstreamer::MessageType::DeviceAdded,
                            gstreamer::MessageType::DeviceRemoved,
                        ],
                    ) {
                        match msg.view() {
                            gstreamer::MessageView::DeviceAdded(_)
                            | gstreamer::MessageView::DeviceRemoved(_) => {
                                // Coalesce bursts of PipeWire/V4L2 node updates (~180ms debounce).
                                pending_emit_at = Some(Instant::now() + Duration::from_millis(180));
                            }
                            _ => {}
                        }
                    }

                    if let Some(due) = pending_emit_at
                        && Instant::now() >= due
                    {
                        pending_emit_at = None;
                        let snap = DeviceSnapshot::from_devices(map_gst_devices(&monitor));
                        if snap != last_snapshot {
                            last_snapshot = snap.clone();
                            on_change(snap);
                        }
                    }
                }
                monitor.stop();
            })
            .ok();

        Self { stop, thread }
    }
}

impl Drop for DeviceHotplugWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, class: &str, target: &str) -> MediaDeviceInfo {
        MediaDeviceInfo {
            display_name: name.to_string(),
            device_class: class.to_string(),
            target_object: Some(target.to_string()),
        }
    }

    #[test]
    fn device_snapshot_categorizes_mics_speakers_and_cameras() {
        let snap = DeviceSnapshot::from_devices(vec![
            dev("Built-in Mic", "Audio/Source", "mic-1"),
            dev("USB Headset Mic", "Audio/Source/Virtual", "mic-2"),
            dev("Speakers", "Audio/Sink", "spk-1"),
            dev("Webcam HD", "Video/Source", "/dev/video0"),
            dev("Ignored MIDI", "Audio/Midi", "midi-1"),
        ]);
        assert_eq!(snap.mics.len(), 2);
        assert_eq!(snap.speakers.len(), 1);
        assert_eq!(snap.cameras.len(), 1);
        assert_eq!(snap.cameras[0].display_name, "Webcam HD");
    }

    #[test]
    fn reconcile_preserves_selection_across_hotplug_add_and_unrelated_remove() {
        let initial = vec![
            dev("Built-in Mic", "Audio/Source", "42"),
            dev("USB Headset", "Audio/Source", "99"),
        ];
        let r1 = reconcile_device_selection(&initial, Some("99"));
        assert_eq!(r1.selected_index, 2);
        assert_eq!(r1.resolved_target.as_deref(), Some("99"));
        assert!(!r1.fell_back_to_default);

        // New Bluetooth headset plugged in at index 0; active USB headset shifts to index 3
        let after_add = vec![
            dev("BT Buds", "Audio/Source", "105"),
            dev("Built-in Mic", "Audio/Source", "42"),
            dev("USB Headset", "Audio/Source", "99"),
        ];
        let r2 = reconcile_device_selection(&after_add, Some("99"));
        assert_eq!(r2.selected_index, 3);
        assert_eq!(r2.resolved_target.as_deref(), Some("99"));
        assert!(!r2.fell_back_to_default);

        // Unrelated Built-in Mic disappears; USB Headset shifts back to index 2
        let after_unrelated_remove = vec![
            dev("BT Buds", "Audio/Source", "105"),
            dev("USB Headset", "Audio/Source", "99"),
        ];
        let r3 = reconcile_device_selection(&after_unrelated_remove, Some("99"));
        assert_eq!(r3.selected_index, 2);
        assert!(!r3.fell_back_to_default);
    }

    #[test]
    fn reconcile_falls_back_to_default_when_active_device_unplugged() {
        let remaining = vec![dev("Built-in Mic", "Audio/Source", "42")];
        let res = reconcile_device_selection(&remaining, Some("99"));
        assert_eq!(res.selected_index, 0);
        assert_eq!(res.resolved_target, None);
        assert!(res.fell_back_to_default);
        assert_eq!(res.targets, vec![None, Some("42".to_string())]);

        // System Default stays at 0 without marking fallback
        let def = reconcile_device_selection(&remaining, None);
        assert_eq!(def.selected_index, 0);
        assert!(!def.fell_back_to_default);
    }

    #[test]
    fn extract_target_normalizes_alsa_plughw_pulse_pipewire_and_v4l2() {
        let _ = gstreamer::init();
        // ALSA template element `hw:0,8` -> `alsa:plughw:0,8`
        let alsa_props = gstreamer::Structure::builder("props")
            .field("device.api", "alsa")
            .build();
        assert_eq!(
            extract_target_from_props("Audio/Sink", &alsa_props, Some("hw:0,8")).as_deref(),
            Some("alsa:plughw:0,8")
        );
        // ALSA card_id + device index fallback
        let alsa_card_props = gstreamer::Structure::builder("props")
            .field("alsa.card_id", "PCH")
            .field("alsa.device", 1i32)
            .build();
        assert_eq!(
            extract_target_from_props("Audio/Source", &alsa_card_props, None).as_deref(),
            Some("alsa:plughw:CARD=PCH,DEV=1")
        );
        // Never leak raw `/dev/snd/pcmC0D0p`
        let raw_snd_props = gstreamer::Structure::builder("props")
            .field("device.path", "/dev/snd/pcmC0D0p")
            .build();
        assert_eq!(
            extract_target_from_props("Audio/Sink", &raw_snd_props, None),
            None
        );
        // PulseAudio internal-name prefixing
        let pa_props = gstreamer::Structure::builder("props")
            .field("internal-name", "alsa_input.usb-headset.mono")
            .build();
        assert_eq!(
            extract_target_from_props("Audio/Source", &pa_props, None).as_deref(),
            Some("pulse:alsa_input.usb-headset.mono")
        );
        // PipeWire prefers stable `node.name` over ephemeral `object.serial`
        let pw_props = gstreamer::Structure::builder("props")
            .field("node.name", "alsa_input.pci-0000_00_1f.3")
            .field("object.serial", 12345u64)
            .build();
        assert_eq!(
            extract_target_from_props("Audio/Source", &pw_props, None).as_deref(),
            Some("alsa_input.pci-0000_00_1f.3")
        );
        // Video/Source prefers direct V4L2 path over PipeWire node name
        let cam_props = gstreamer::Structure::builder("props")
            .field("api.v4l2.path", "/dev/video4")
            .field("node.name", "v4l2_input.pci")
            .build();
        assert_eq!(
            extract_target_from_props("Video/Source", &cam_props, None).as_deref(),
            Some("/dev/video4")
        );
    }

    #[test]
    fn pulse_monitor_classifier_never_matches_microphones() {
        let _ = gstreamer::init();
        let mic = gstreamer::Structure::builder("props")
            .field("device.class", "sound")
            .field("internal-name", "alsa_input.pci-0000.analog-stereo")
            .build();
        assert!(!is_pulse_monitor_props(
            &mic,
            "Built-in Audio Analog Stereo"
        ));

        let mon_suffix = gstreamer::Structure::builder("props")
            .field(
                "internal-name",
                "alsa_output.pci-0000.analog-stereo.monitor",
            )
            .build();
        assert!(is_pulse_monitor_props(&mon_suffix, "Built-in Audio"));

        let mon_class = gstreamer::Structure::builder("props")
            .field("device.class", "monitor")
            .build();
        assert!(is_pulse_monitor_props(&mon_class, "HDMI Output"));

        let mon_name = gstreamer::Structure::builder("props").build();
        assert!(is_pulse_monitor_props(
            &mon_name,
            "Monitor of Built-in Audio Analog Stereo"
        ));
    }
}
