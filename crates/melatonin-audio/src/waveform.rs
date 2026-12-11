//! Waveform seekbar data (spec §9): decoded in the background with a separate GStreamer
//! pipeline (as fast as possible, not clock-synced) and cached by the service layer at
//! `~/.cache/melatonin/waveforms/<key>.bin`. Never regenerated on every playback.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

pub const DEFAULT_BUCKETS: usize = 1200;
const MAGIC: &[u8; 4] = b"MWF1";

/// Peak amplitude per bucket, 0..=255 (max |sample| across channels).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waveform {
    pub peaks: Vec<u8>,
}

impl Waveform {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(8 + self.peaks.len());
        v.extend_from_slice(MAGIC);
        v.extend_from_slice(&(self.peaks.len() as u32).to_le_bytes());
        v.extend_from_slice(&self.peaks);
        v
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < 8 || &b[..4] != MAGIC {
            return None;
        }
        let n = u32::from_le_bytes(b[4..8].try_into().ok()?) as usize;
        (b.len() == 8 + n).then(|| Waveform { peaks: b[8..].to_vec() })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WaveformError {
    #[error("cancelled")]
    Cancelled,
    #[error("GStreamer: {0}")]
    Gst(String),
}

/// Decode `path` and compute `buckets` peaks. `duration_ms` (from the library) sizes the
/// buckets. If it is unknown, the pipeline's duration query is used.
/// Blocking: run it on a low-priority worker thread.
pub fn generate(
    path: &Path,
    duration_ms: Option<u64>,
    buckets: usize,
    cancel: &AtomicBool,
) -> Result<Waveform, WaveformError> {
    let err = |e: &dyn std::fmt::Display| WaveformError::Gst(e.to_string());
    gst::init().map_err(|e| err(&e))?; // idempotent: do not rely on the engine having started first
    let uri = gst::glib::filename_to_uri(path, None).map_err(|e| err(&e))?;
    let pipeline = gst::parse::launch(&format!(
        "uridecodebin uri=\"{}\" ! audioconvert ! audio/x-raw,format=F32LE,layout=interleaved ! appsink name=sink sync=false max-buffers=64",
        uri.replace('"', "%22")
    ))
    .map_err(|e| err(&e))?
    .downcast::<gst::Pipeline>()
    .map_err(|_| WaveformError::Gst("not a pipeline".into()))?;
    let sink = pipeline
        .by_name("sink")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or_else(|| WaveformError::Gst("no appsink".into()))?;

    let guard = PipelineGuard(pipeline.clone());
    pipeline.set_state(gst::State::Playing).map_err(|e| err(&e))?;

    let mut total_ns: Option<u64> = duration_ms.map(|d| d * 1_000_000);
    let mut peaks = vec![0f32; buckets.max(1)];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(WaveformError::Cancelled);
        }
        let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(500)) else {
            if sink.is_eos() {
                break;
            }
            if let Some(msg) = pipeline.bus().and_then(|b| b.pop_filtered(&[gst::MessageType::Error])) {
                return Err(WaveformError::Gst(format!("{msg:?}")));
            }
            continue;
        };
        if total_ns.is_none() {
            total_ns = pipeline
                .query_duration::<gst::ClockTime>()
                .map(|d| d.nseconds())
                .filter(|d| *d > 0);
        }
        let Some(total) = total_ns else { continue };
        let Some(buffer) = sample.buffer() else { continue };
        let Some(caps) = sample.caps() else { continue };
        let Ok(info) = gstreamer_audio::AudioInfo::from_caps(caps) else {
            continue;
        };
        let ch = info.channels().max(1) as usize;
        let rate = info.rate().max(1) as u64;
        let Some(pts) = buffer.pts() else { continue };
        let Ok(map) = buffer.map_readable() else { continue };
        let samples = map
            .as_slice()
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        let start = pts.nseconds();
        let n_buckets = peaks.len() as u64;
        for (i, s) in samples.enumerate() {
            let frame = (i / ch) as u64;
            let t = start + frame * 1_000_000_000 / rate;
            let b = ((t as u128 * n_buckets as u128) / total as u128).min(n_buckets as u128 - 1) as usize;
            let a = s.abs();
            if a > peaks[b] {
                peaks[b] = a;
            }
        }
    }
    drop(guard);
    Ok(Waveform {
        peaks: peaks
            .iter()
            .map(|p| (p.clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect(),
    })
}

/// Always return the pipeline to NULL (otherwise it leaks threads).
struct PipelineGuard(gst::Pipeline);
impl Drop for PipelineGuard {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialisation_round_trip() {
        let w = Waveform {
            peaks: vec![0, 10, 255],
        };
        assert_eq!(Waveform::from_bytes(&w.to_bytes()), Some(w));
        assert_eq!(Waveform::from_bytes(b"junk"), None);
    }
}
