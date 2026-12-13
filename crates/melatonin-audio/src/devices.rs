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

/// Whether a PulseAudio server (on Fedora/Arch: PipeWire's `pipewire-pulse`) can be reached.
/// `pulsesink` is preferred over `pipewiresink`: with `pipewiresink` every stream start produced
/// xruns and an audible stutter on a USB DAC (pw-top ERR 3–9 per start, 0 with pulsesink;
/// docs/UI_FEEDBACK_2026-12-13.md A3). A cheap check (an env var and one `stat`).
pub fn pulse_server_available() -> bool {
    pulse_server_reachable(
        std::env::var_os("PULSE_SERVER").is_some(),
        std::env::var_os("XDG_RUNTIME_DIR").map(|d| std::path::Path::new(&d).join("pulse/native").exists()),
    )
}

/// Pure part of [`pulse_server_available`]: an explicit `PULSE_SERVER`, or the native socket in the runtime dir.
pub fn pulse_server_reachable(env_server_set: bool, runtime_socket_exists: Option<bool>) -> bool {
    env_server_set || runtime_socket_exists == Some(true)
}

/// The `pulsesink` `device` name for an output id. `pipewire-pulse` names each sink after the
/// PipeWire node, so `pw:<node.name>` maps to `<node.name>`. Other ids have no PulseAudio name.
pub fn pulse_device_name(device_id: &str) -> Option<&str> {
    device_id
        .strip_prefix("pw:")
        .or_else(|| device_id.strip_prefix("pulse:"))
        .filter(|n| !n.is_empty())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulse_server_detection() {
        assert!(pulse_server_reachable(true, None));
        assert!(pulse_server_reachable(false, Some(true)));
        assert!(!pulse_server_reachable(false, Some(false)));
        assert!(!pulse_server_reachable(false, None));
    }

    #[test]
    fn pipewire_ids_map_to_pulse_sink_names() {
        assert_eq!(
            pulse_device_name("pw:alsa_output.usb-Schiit_Audio_Schiit_Modius-00.analog-stereo"),
            Some("alsa_output.usb-Schiit_Audio_Schiit_Modius-00.analog-stereo")
        );
        assert_eq!(
            pulse_device_name("pulse:bluez_output.00_11.1"),
            Some("bluez_output.00_11.1")
        );
        assert_eq!(pulse_device_name("alsa:hw:2"), None);
        assert_eq!(pulse_device_name(DEFAULT_DEVICE_ID), None);
        assert_eq!(pulse_device_name("pw:"), None);
    }
}
