use gstreamer::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaDeviceInfo {
    pub display_name: String,
    pub device_class: String,
    /// PipeWire `object.serial` / `node.name` or V4L2 `/dev/videoX` path for targeting
    /// this device in `pipewiresrc` / `pipewiresink` / `v4l2src`.
    pub target_object: Option<String>,
}

fn extract_target(d: &gstreamer::Device) -> Option<String> {
    let props = d.properties()?;
    if let Ok(serial) = props.get::<u64>("object.serial") {
        return Some(serial.to_string());
    }
    if let Ok(serial) = props.get::<i64>("object.serial") {
        return Some(serial.to_string());
    }
    if let Ok(serial) = props.get::<u32>("object.serial") {
        return Some(serial.to_string());
    }
    if let Ok(serial) = props.get::<String>("object.serial") {
        if !serial.is_empty() {
            return Some(serial);
        }
    }
    if let Ok(name) = props.get::<String>("node.name") {
        if !name.is_empty() {
            return Some(name);
        }
    }
    if let Ok(path) = props.get::<String>("device.path") {
        if !path.is_empty() {
            return Some(path);
        }
    }
    None
}

/// Enumerates audio/video devices visible to GStreamer / PipeWire on Linux.
pub fn list_devices() -> Vec<MediaDeviceInfo> {
    let _ = gstreamer::init();
    let monitor = gstreamer::DeviceMonitor::new();
    let _ = monitor.start();
    let devices = monitor
        .devices()
        .into_iter()
        .map(|d| MediaDeviceInfo {
            display_name: d.display_name().to_string(),
            device_class: d.device_class().to_string(),
            target_object: extract_target(&d),
        })
        .collect();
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
