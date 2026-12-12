//! EBU R128 loudness analysis for ReplayGain 2.0 (docs/TAGGING_PLAN.md T6.1, a port of mersik's
//! `replaygain`). Decodes with GStreamer to interleaved F32 at the file's own rate and channel
//! count, measures integrated loudness and true peak with the `ebur128` crate.
//!
//! - ReplayGain 2.0 reference: −18 LUFS. Gain = −18 − loudness.
//! - Opus `R128_*_GAIN`: Q7.8, relative to −23 LUFS: round((−23 − loudness) × 256).
//! - Album loudness is gated over all tracks together (not an average of track values).
//!
//! Blocking: run it on a worker thread. It stops early when `cancel` is set.
//!
//! STATUS: track and album analysis done and tested on synthetic files. Staging the results as tag
//! edits is `melatonin_core::replaygain` (T6.2, not built yet).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use ebur128::{EbuR128, Mode};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

/// ReplayGain 2.0 reference loudness.
pub const REFERENCE_LUFS: f64 = -18.0;
/// EBU R128 reference loudness (Opus `R128_*` tags are relative to it).
pub const R128_REFERENCE_LUFS: f64 = -23.0;
/// Shorter audio can't fill a 400 ms gating block.
const MIN_SECONDS: f64 = 0.4;
/// At or below this, the audio is silence and has no meaningful loudness.
const SILENCE_LUFS: f64 = -70.0;

#[derive(Debug, thiserror::Error)]
pub enum LoudnessError {
    #[error("cancelled")]
    Cancelled,
    #[error("the track is silent, so it has no loudness")]
    Silent,
    #[error("the track is shorter than 0.4 seconds")]
    TooShort,
    #[error("tracks have different channel layouts, so there is no album loudness")]
    MixedChannels,
    #[error("could not analyse the audio: {0}")]
    Failed(String),
}

/// The analysis of one track. Keeps the measuring state so an album can be gated over it.
pub struct TrackLoudness {
    pub integrated_lufs: f64,
    /// Highest true peak over all channels (linear, 1.0 = full scale).
    pub true_peak: f64,
    pub rate: u32,
    pub channels: u32,
    ebu: EbuR128,
}

impl std::fmt::Debug for TrackLoudness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackLoudness")
            .field("integrated_lufs", &self.integrated_lufs)
            .field("true_peak", &self.true_peak)
            .field("rate", &self.rate)
            .field("channels", &self.channels)
            .finish()
    }
}

impl TrackLoudness {
    /// ReplayGain 2.0 track gain in dB.
    pub fn gain_db(&self) -> f64 {
        REFERENCE_LUFS - self.integrated_lufs
    }
    /// Opus `R128_TRACK_GAIN` value (Q7.8).
    pub fn r128_q78(&self) -> i32 {
        r128_q78(self.integrated_lufs)
    }
}

/// The loudness of all tracks of an album taken together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlbumLoudness {
    pub integrated_lufs: f64,
    /// The highest true peak of any track.
    pub true_peak: f64,
}

impl AlbumLoudness {
    pub fn gain_db(&self) -> f64 {
        REFERENCE_LUFS - self.integrated_lufs
    }
    pub fn r128_q78(&self) -> i32 {
        r128_q78(self.integrated_lufs)
    }
}

/// Opus gain tag value for a loudness: Q7.8, relative to −23 LUFS.
pub fn r128_q78(lufs: f64) -> i32 {
    ((R128_REFERENCE_LUFS - lufs) * 256.0).round() as i32
}

struct Guard(gst::Pipeline);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// Measure one file.
pub fn analyze_track(path: &Path, cancel: &AtomicBool) -> Result<TrackLoudness, LoudnessError> {
    let err = |e: &dyn std::fmt::Display| LoudnessError::Failed(e.to_string());
    gst::init().map_err(|e| err(&e))?;
    let uri = gst::glib::filename_to_uri(path, None).map_err(|e| err(&e))?;
    let pipeline = gst::parse::launch(&format!(
        "uridecodebin uri=\"{}\" ! audioconvert ! audio/x-raw,format=F32LE,layout=interleaved ! appsink name=sink sync=false max-buffers=32",
        uri.replace('"', "%22")
    ))
    .map_err(|e| err(&e))?
    .downcast::<gst::Pipeline>()
    .map_err(|_| LoudnessError::Failed("not a pipeline".into()))?;
    let sink = pipeline
        .by_name("sink")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or_else(|| LoudnessError::Failed("no appsink".into()))?;
    let _guard = Guard(pipeline.clone());
    pipeline.set_state(gst::State::Playing).map_err(|e| err(&e))?;
    let bus = pipeline.bus();

    let mut state: Option<EbuR128> = None;
    let mut frames: u64 = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(LoudnessError::Cancelled);
        }
        let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(500)) else {
            if sink.is_eos() {
                break;
            }
            if let Some(msg) = bus.as_ref().and_then(|b| b.pop_filtered(&[gst::MessageType::Error]))
                && let gst::MessageView::Error(e) = msg.view()
            {
                return Err(LoudnessError::Failed(e.error().to_string()));
            }
            continue;
        };
        let (Some(caps), Some(buffer)) = (sample.caps(), sample.buffer()) else {
            continue;
        };
        let Ok(info) = gstreamer_audio::AudioInfo::from_caps(caps) else {
            continue;
        };
        let (channels, rate) = (info.channels(), info.rate());
        let ebu = match &mut state {
            Some(s) => s,
            None => state.insert(EbuR128::new(channels, rate, Mode::I | Mode::TRUE_PEAK).map_err(|e| err(&e))?),
        };
        let map = buffer.map_readable().map_err(|e| err(&e))?;
        let floats: Vec<f32> = map
            .as_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        frames += (floats.len() / channels.max(1) as usize) as u64;
        ebu.add_frames_f32(&floats).map_err(|e| err(&e))?;
    }
    let ebu = state.ok_or_else(|| LoudnessError::Failed("no audio was decoded".into()))?;
    let (rate, channels) = (ebu.rate(), ebu.channels());
    if (frames as f64) / f64::from(rate) < MIN_SECONDS {
        return Err(LoudnessError::TooShort);
    }
    let lufs = ebu.loudness_global().map_err(|e| err(&e))?;
    if !lufs.is_finite() || lufs <= SILENCE_LUFS {
        return Err(LoudnessError::Silent);
    }
    let mut peak = 0f64;
    for c in 0..channels {
        peak = peak.max(ebu.true_peak(c).map_err(|e| err(&e))?);
    }
    Ok(TrackLoudness {
        integrated_lufs: lufs,
        true_peak: peak,
        rate,
        channels,
        ebu,
    })
}

/// Loudness of the tracks taken together (gated over all their blocks, as mersik does).
pub fn analyze_album(tracks: &[&TrackLoudness]) -> Result<AlbumLoudness, LoudnessError> {
    let first = tracks.first().ok_or(LoudnessError::TooShort)?;
    if tracks.iter().any(|t| t.channels != first.channels) {
        return Err(LoudnessError::MixedChannels);
    }
    let lufs = EbuR128::loudness_global_multiple(tracks.iter().map(|t| &t.ebu))
        .map_err(|e| LoudnessError::Failed(e.to_string()))?;
    if !lufs.is_finite() || lufs <= SILENCE_LUFS {
        return Err(LoudnessError::Silent);
    }
    Ok(AlbumLoudness {
        integrated_lufs: lufs,
        true_peak: tracks.iter().map(|t| t.true_peak).fold(0.0, f64::max),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 16-bit stereo WAV with a 1 kHz sine of this peak level (dBFS).
    fn sine_wav(path: &Path, secs: f64, peak_dbfs: f64, rate: u32) {
        let frames = (secs * f64::from(rate)) as u32;
        let amp = 10f64.powf(peak_dbfs / 20.0);
        let mut data = Vec::new();
        for i in 0..frames {
            let v = (f64::from(i) / f64::from(rate) * 1000.0 * std::f64::consts::TAU).sin() * amp;
            let s = (v * 32767.0).round() as i16;
            data.extend(s.to_le_bytes());
            data.extend(s.to_le_bytes());
        }
        let mut out = b"RIFF".to_vec();
        out.extend((36 + data.len() as u32).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend(rate.to_le_bytes());
        out.extend((rate * 4).to_le_bytes());
        out.extend(4u16.to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        std::fs::write(path, out).unwrap();
    }

    fn no_cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn ebu_3341_a_sine_at_minus_23_dbfs_is_minus_23_lufs() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.wav");
        sine_wav(&p, 20.0, -23.0, 48000);
        let t = analyze_track(&p, &no_cancel()).unwrap();
        assert!((t.integrated_lufs + 23.0).abs() < 0.1, "{t:?}");
        assert!((t.gain_db() - 5.0).abs() < 0.1, "−18 − (−23) = +5 dB: {t:?}");
        assert!(t.r128_q78().abs() <= 26, "R128 gain near 0: {}", t.r128_q78());
    }

    #[test]
    fn a_full_scale_sine_has_a_true_peak_of_about_one() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.wav");
        sine_wav(&p, 5.0, -0.01, 44100);
        let t = analyze_track(&p, &no_cancel()).unwrap();
        assert!((t.true_peak - 1.0).abs() < 0.02, "{t:?}");
    }

    #[test]
    fn the_album_loudness_lies_between_its_tracks() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a.wav"), d.path().join("b.wav"));
        sine_wav(&a, 20.0, -20.0, 48000);
        sine_wav(&b, 20.0, -30.0, 48000);
        let (ta, tb) = (
            analyze_track(&a, &no_cancel()).unwrap(),
            analyze_track(&b, &no_cancel()).unwrap(),
        );
        let album = analyze_album(&[&ta, &tb]).unwrap();
        assert!(album.integrated_lufs < ta.integrated_lufs && album.integrated_lufs > tb.integrated_lufs);
        // Gated over both tracks, the quiet one falls below the relative gate: the album follows
        // the loud track closely, which is why it is not the mean of the two.
        assert!(album.integrated_lufs > (ta.integrated_lufs + tb.integrated_lufs) / 2.0 - 0.01);
        assert!((album.true_peak - ta.true_peak.max(tb.true_peak)).abs() < 1e-9);
    }

    #[test]
    fn silence_and_short_tracks_have_no_loudness() {
        let d = tempfile::tempdir().unwrap();
        let (s, short) = (d.path().join("s.wav"), d.path().join("short.wav"));
        sine_wav(&s, 3.0, -200.0, 44100);
        sine_wav(&short, 0.2, -20.0, 44100);
        assert!(matches!(analyze_track(&s, &no_cancel()), Err(LoudnessError::Silent)));
        assert!(matches!(
            analyze_track(&short, &no_cancel()),
            Err(LoudnessError::TooShort)
        ));
    }

    #[test]
    fn it_can_be_cancelled() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.wav");
        sine_wav(&p, 5.0, -20.0, 44100);
        assert!(matches!(
            analyze_track(&p, &AtomicBool::new(true)),
            Err(LoudnessError::Cancelled)
        ));
    }

    #[test]
    fn r128_values_match_the_opus_convention() {
        assert_eq!(r128_q78(-23.0), 0);
        assert_eq!(r128_q78(-18.0), -1280);
        assert_eq!(r128_q78(-28.0), 1280);
    }
}
