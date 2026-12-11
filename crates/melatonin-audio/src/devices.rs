//! Output device discovery (spec §9 "Output device selector").
//!
//! Uses `GstDeviceMonitor` ("Audio/Sink"). With PipeWire running, the PipeWire provider
//! hides the PulseAudio and ALSA providers, so every PipeWire node (built-in, USB DAC,
//! Bluetooth, HDMI …) appears once. ALSA hardware devices are listed separately, only
//! for exclusive mode, from the ALSA provider directly.
//!
//! Capabilities are advertised only when the backend really supports them:
//! * `exclusive`: true only for ALSA `hw:` devices.
//! * `bit_perfect`: true for ALSA hw (guaranteed), and "conditional" for PipeWire nodes
//!   (depends on the server's allowed rates and on no other stream mixing). See docs/AUDIO.md.

use gstreamer as gst;
use gstreamer::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backend {
    PipeWire,
    PulseAudio,
    Alsa,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceKind {
    Internal,
    Usb,
    Bluetooth,
    Hdmi,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BitPerfect {
    No,
    /// Possible if the sound server is configured for it (PipeWire allowed-rates, no mixing).
    Conditional,
    Yes,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputDevice {
    /// Stable id persisted as the "last used device": `<backend>:<stable name>`.
    pub id: String,
    pub name: String,
    pub backend: Backend,
    pub kind: DeviceKind,
    pub exclusive: bool,
    pub bit_perfect: BitPerfect,
}

/// Pseudo-device meaning "whatever the system default is".
pub const DEFAULT_DEVICE_ID: &str = "default";

pub fn default_device() -> OutputDevice {
    OutputDevice {
        id: DEFAULT_DEVICE_ID.into(),
        name: "System default".into(),
        backend: Backend::Other,
        kind: DeviceKind::Unknown,
        exclusive: false,
        bit_perfect: BitPerfect::Conditional,
    }
}

fn prop(s: &gst::StructureRef, key: &str) -> Option<String> {
    s.get::<String>(key)
        .ok()
        .or_else(|| s.get::<&str>(key).ok().map(str::to_string))
}

/// Describe a GStreamer device, or None if it is not usable as an output.
pub fn describe(device: &gst::Device) -> Option<OutputDevice> {
    if !device.has_classes("Audio/Sink") {
        return None;
    }
    let props = device.properties()?;
    let api = prop(&props, "device.api").unwrap_or_default();
    // PipeWire devices carry the node's properties (node.name, object.serial). Their
    // device.api names the underlying API (alsa, bluez5), not the backend.
    let backend = if props.has_field("node.name") || props.has_field("object.serial") {
        Backend::PipeWire
    } else if props.has_field("pulse.module.name") || props.has_field("device.bus_path") && api != "alsa" {
        Backend::PulseAudio
    } else if api == "alsa" || props.has_field("alsa.card") {
        Backend::Alsa
    } else {
        Backend::Other
    };
    let stable = prop(&props, "node.name")
        .or_else(|| prop(&props, "device.name"))
        .or_else(|| prop(&props, "alsa.id").map(|id| format!("hw:{id}")))
        .unwrap_or_else(|| device.display_name().to_string());
    let bus = prop(&props, "device.bus").unwrap_or_default();
    let form = prop(&props, "device.form-factor").unwrap_or_default();
    let icon = prop(&props, "device.icon-name").unwrap_or_default();
    let kind = if bus == "bluetooth" || api == "bluez5" || stable.starts_with("bluez") {
        DeviceKind::Bluetooth
    } else if bus == "usb" {
        DeviceKind::Usb
    } else if stable.contains("hdmi") || form == "tv" || icon.contains("hdmi") {
        DeviceKind::Hdmi
    } else if bus == "pci" || form == "internal" {
        DeviceKind::Internal
    } else {
        DeviceKind::Unknown
    };
    let (exclusive, bit_perfect) = match (backend, kind) {
        (Backend::Alsa, _) => (true, BitPerfect::Yes),
        // Bluetooth always re-encodes (SBC/AAC/LDAC …).
        (_, DeviceKind::Bluetooth) => (false, BitPerfect::No),
        (Backend::PipeWire, _) => (false, BitPerfect::Conditional),
        _ => (false, BitPerfect::No),
    };
    let id_prefix = match backend {
        Backend::PipeWire => "pw",
        Backend::PulseAudio => "pulse",
        Backend::Alsa => "alsa",
        Backend::Other => "other",
    };
    Some(OutputDevice {
        id: format!("{id_prefix}:{stable}"),
        name: device.display_name().to_string(),
        backend,
        kind,
        exclusive,
        bit_perfect,
    })
}

/// Long-lived device monitor. Poll [`DeviceWatcher::poll_changes`] from the engine thread.
pub struct DeviceWatcher {
    monitor: gst::DeviceMonitor,
}

impl DeviceWatcher {
    pub fn start() -> Option<Self> {
        let monitor = gst::DeviceMonitor::new();
        monitor.add_filter(Some("Audio/Sink"), None)?;
        monitor.start().ok()?;
        Some(Self { monitor })
    }

    /// Current outputs, "System default" first, sorted by name. Duplicates are removed by id.
    pub fn devices(&self) -> Vec<(OutputDevice, gst::Device)> {
        let mut out: Vec<(OutputDevice, gst::Device)> = self
            .monitor
            .devices()
            .into_iter()
            .filter_map(|d| describe(&d).map(|o| (o, d)))
            .collect();
        out.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        out.dedup_by(|a, b| a.0.id == b.0.id);
        out
    }

    /// True if devices were added or removed since the last call.
    pub fn poll_changes(&self) -> bool {
        let bus = self.monitor.bus();
        let mut changed = false;
        while let Some(msg) = bus.pop() {
            if matches!(
                msg.view(),
                gst::MessageView::DeviceAdded(_) | gst::MessageView::DeviceRemoved(_)
            ) {
                changed = true;
            }
        }
        changed
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        self.monitor.stop();
    }
}

/// ALSA hardware outputs for exclusive mode (even when PipeWire hides the ALSA provider).
pub fn alsa_hw_devices() -> Vec<(OutputDevice, gst::Device)> {
    let Some(provider) = gst::DeviceProviderFactory::by_name("alsadeviceprovider") else {
        return vec![];
    };
    provider
        .devices()
        .into_iter()
        .filter(|d| d.has_classes("Audio/Sink"))
        .map(|d| {
            let props = d.properties();
            let card = props
                .as_ref()
                .and_then(|p| prop(p, "alsa.card").or_else(|| p.get::<i32>("alsa.card").ok().map(|c| c.to_string())));
            let id = format!("alsa:hw:{}", card.unwrap_or_else(|| d.display_name().to_string()));
            (
                OutputDevice {
                    id,
                    name: format!("{} (exclusive)", d.display_name()),
                    backend: Backend::Alsa,
                    kind: DeviceKind::Unknown,
                    exclusive: true,
                    bit_perfect: BitPerfect::Yes,
                },
                d,
            )
        })
        .collect()
}
