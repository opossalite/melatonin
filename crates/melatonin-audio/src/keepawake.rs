//! Keep the output device awake while paused (docs/UI_FEEDBACK_2026-12-13.md A4, option 2).
//!
//! PipeWire suspends a device a few seconds after its last stream goes idle, and a USB DAC that wakes up drops the
//! start of the next stream: measured on the user's DAC (2026-12-16), resuming after an 8 s pause came back
//! ~110 ms late and mid-waveform, a pop no fade can hide. Tauon (no pops) keeps its output stream running with
//! silence while paused and lets go after 60 s. Here a separate silent stream to the same device runs from launch
//! and after every pause or stop, for `playback.keep_device_awake_secs`, so the device is never asleep when
//! playback starts again (unless it was idle longer than that).
//!
//! Only for shared outputs through the Pulse protocol: an exclusive (bit-perfect) device cannot be shared.
//!
//! STATUS: done; measured with `examples/pause_probe.rs`. Deadline logic tested; the stream needs a sound server.

use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use parking_lot::Mutex;

#[derive(Default)]
struct State {
    pipeline: Option<gst::Element>,
    /// The Pulse device name the stream plays to (`None` = the default output).
    device: Option<String>,
    until: Option<Instant>,
}

#[derive(Default)]
pub struct KeepAwake {
    state: Mutex<State>,
}

/// Whether a stream that should run until `until` is still due at `now`.
fn due(until: Option<Instant>, now: Instant) -> bool {
    until.is_some_and(|u| now < u)
}

impl KeepAwake {
    /// Keep `device` awake for `secs` from now (0 = do nothing). A different device replaces the stream.
    pub fn hold(&self, device: Option<&str>, secs: u32) {
        if secs == 0 {
            return;
        }
        let mut s = self.state.lock();
        s.until = Some(Instant::now() + Duration::from_secs(u64::from(secs)));
        if s.pipeline.is_some() && s.device.as_deref() == device {
            return;
        }
        if let Some(p) = s.pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
        match silent_stream(device) {
            Ok(p) => {
                tracing::debug!(?device, secs, "keeping the output device awake");
                s.pipeline = Some(p);
                s.device = device.map(str::to_string);
            }
            Err(e) => tracing::debug!("keep-awake stream unavailable: {e}"),
        }
    }

    /// Stop the stream once its time is up. Call regularly (the engine's bus thread does, every 100 ms).
    pub fn tick(&self) {
        let mut s = self.state.lock();
        if s.pipeline.is_some() && !due(s.until, Instant::now()) {
            tracing::debug!("letting the output device sleep");
            if let Some(p) = s.pipeline.take() {
                let _ = p.set_state(gst::State::Null);
            }
            s.until = None;
        }
    }

    pub fn stop(&self) {
        let mut s = self.state.lock();
        s.until = None;
        if let Some(p) = s.pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.stop();
    }
}

fn silent_stream(device: Option<&str>) -> Result<gst::Element, String> {
    let device = device
        .map(|d| format!(" device=\"{}\"", d.replace('"', "")))
        .unwrap_or_default();
    let desc = format!(
        "audiotestsrc wave=silence is-live=true samplesperbuffer=480 ! audio/x-raw,rate=48000,channels=2 ! \
         pulsesink name=keepawake client-name=Melatonin buffer-time=100000 latency-time=10000{device}"
    );
    let p = gst::parse::launch(&desc).map_err(|e| e.to_string())?;
    if let Some(bin) = p.downcast_ref::<gst::Bin>()
        && let Some(sink) = bin.by_name("keepawake")
        && let Ok(props) = "props,media.role=Music,application.name=Melatonin,media.name=Keep the device awake"
            .parse::<gst::Structure>()
    {
        sink.set_property("stream-properties", &props);
    }
    p.set_state(gst::State::Playing).map_err(|e| e.to_string())?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_until_the_deadline() {
        let now = Instant::now();
        assert!(due(Some(now + Duration::from_secs(1)), now));
        assert!(!due(Some(now), now));
        assert!(!due(None, now));
    }

    #[test]
    fn zero_seconds_starts_nothing() {
        let k = KeepAwake::default();
        k.hold(None, 0);
        assert!(k.state.lock().pipeline.is_none());
    }
}
