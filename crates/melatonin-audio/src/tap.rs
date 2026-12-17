//! Sample tap for the spectrum: a ring buffer filled from an `appsink` in the playback
//! pipeline's analysis branch, timestamped in pipeline RUNNING TIME.
//!
//! The analysis branch runs ahead of the speakers (it is not clock-synced). The UI asks
//! for the window ending at the *audible* running time
//! (`Engine::audible_running_time()`), so bars line up with what is heard, regardless of
//! sink buffering or Bluetooth latency.

use std::collections::VecDeque;

use parking_lot::Mutex;

/// ~1.5 s at 48 kHz: enough for the largest FFT (32768) plus latency slack.
const CAP_FRAMES: usize = 1 << 17;

#[derive(Default)]
struct Inner {
    channels: usize,
    rate: u32,
    /// Interleaved f32.
    samples: VecDeque<f32>,
    /// Running time (ns) just after the newest sample.
    end_ns: Option<u64>,
    /// Set by [`SpectrumTap::continue_after`]: the cut point while waiting for the stream to restart after a pause.
    continue_after_ns: Option<u64>,
}

#[derive(Default)]
pub struct SpectrumTap {
    inner: Mutex<Inner>,
}

pub struct TapWindow {
    pub rate: u32,
    /// One Vec per channel, `frames` long.
    pub channels: Vec<Vec<f32>>,
}

impl SpectrumTap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called from the GStreamer streaming thread. Keep it cheap.
    pub fn push(&self, interleaved: &[f32], channels: usize, rate: u32, start_running_ns: u64) {
        if channels == 0 || rate == 0 {
            return;
        }
        let mut g = self.inner.lock();
        Self::push_locked(&mut g, interleaved, channels, rate, start_running_ns);
    }

    /// [`SpectrumTap::push`] for a real-time thread (the PipeWire output): never waits for the lock. When the UI holds
    /// it, these samples are skipped (the window is drawn a few ms short; nothing is heard differently).
    pub fn try_push(&self, interleaved: &[f32], channels: usize, rate: u32, start_running_ns: u64) {
        if channels == 0 || rate == 0 || interleaved.is_empty() {
            return;
        }
        if let Some(mut g) = self.inner.try_lock() {
            Self::push_locked(&mut g, interleaved, channels, rate, start_running_ns);
        }
    }

    fn push_locked(g: &mut Inner, interleaved: &[f32], channels: usize, rate: u32, start_running_ns: u64) {
        let frames = interleaved.len() / channels;
        let expected_start = g.end_ns;
        // Format change or discontinuity (seek, new segment): start over.
        let mut discont = expected_start.is_some_and(|e| e.abs_diff(start_running_ns) > 50_000_000);
        if let Some(cut) = g.continue_after_ns {
            if start_running_ns >= cut {
                // Still the old timeline (data decoded before the pause's flush): it is replayed after resuming.
                return;
            }
            // The restarted timeline: it continues right after the kept history.
            g.continue_after_ns = None;
            discont = false;
        }
        if g.channels != channels || g.rate != rate || discont {
            g.samples.clear();
            g.channels = channels;
            g.rate = rate;
        }
        g.samples.extend(&interleaved[..frames * channels]);
        let excess = g.samples.len().saturating_sub(CAP_FRAMES * channels);
        g.samples.drain(..excess);
        g.end_ns = Some(start_running_ns + frames as u64 * 1_000_000_000 / rate as u64);
    }

    pub fn clear(&self) {
        let mut g = self.inner.lock();
        g.samples.clear();
        g.end_ns = None;
        g.continue_after_ns = None;
    }

    /// Pausing fades out, then seeks back to running time `cut_ns` (where the silence started). That seek restarts
    /// running time near 0, which would look like a discontinuity and drop the history, so the spectrum would start
    /// over on resume. Instead: drop the samples from `cut_ns` on (they are decoded again) and treat the restarted
    /// timeline as their continuation. While paused, the spectrum then shows the moment of the pause, as before the fades.
    pub fn continue_after(&self, cut_ns: u64) {
        let mut g = self.inner.lock();
        let (Some(end), ch) = (g.end_ns, g.channels) else {
            return;
        };
        if ch == 0 || g.rate == 0 {
            return;
        }
        let drop = (end.saturating_sub(cut_ns) as u128 * g.rate as u128 / 1_000_000_000) as usize * ch;
        let keep = g.samples.len().saturating_sub(drop);
        g.samples.truncate(keep);
        g.end_ns = Some(cut_ns.min(end));
        g.continue_after_ns = Some(cut_ns.min(end));
    }

    /// The seek after [`SpectrumTap::continue_after`] did not happen: back to normal discontinuity handling.
    pub fn cancel_continue(&self) {
        self.inner.lock().continue_after_ns = None;
    }

    /// The `frames`-long window that ends at running time `at_ns`.
    /// None when there is no data near that time (paused, stopped, stale).
    pub fn window(&self, at_ns: u64, frames: usize) -> Option<TapWindow> {
        let g = self.inner.lock();
        let end_ns = g.end_ns?;
        let ch = g.channels;
        if ch == 0 || g.rate == 0 {
            return None;
        }
        let total = g.samples.len() / ch;
        // Frames between the requested time and the newest sample.
        let behind = if g.continue_after_ns.is_some() {
            // Paused, the restarted timeline has not delivered yet: hold the frame at the pause point.
            0
        } else if at_ns >= end_ns {
            // The UI is ahead of the data (a short stall): use the newest data, unless stale.
            if at_ns - end_ns > 300_000_000 {
                return None;
            }
            0
        } else {
            ((end_ns - at_ns) as u128 * g.rate as u128 / 1_000_000_000) as usize
        };
        if behind >= total {
            return None;
        }
        let end = total - behind;
        let start = end.saturating_sub(frames);
        let mut out = vec![Vec::with_capacity(frames); ch];
        for f in start..end {
            for (c, v) in out.iter_mut().enumerate() {
                v.push(g.samples[f * ch + c]);
            }
        }
        Some(TapWindow {
            rate: g.rate,
            channels: out,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_aligns_to_running_time() {
        let tap = SpectrumTap::new();
        // 1 s of mono at 1000 Hz, values = frame index.
        let data: Vec<f32> = (0..1000).map(|i| i as f32).collect();
        tap.push(&data, 1, 1000, 0);
        let w = tap.window(500_000_000, 10).unwrap();
        assert_eq!(w.channels[0], (490..500).map(|i| i as f32).collect::<Vec<_>>());
        assert!(tap.window(5_000_000_000, 10).is_none());
        // A big jump (seek) resets the buffer.
        tap.push(&data[..10], 1, 1000, 60_000_000_000);
        assert_eq!(tap.window(60_010_000_000, 100).unwrap().channels[0].len(), 10);
    }

    /// Regression (user, 2026-12-13): after the fades, pause/resume made the spectrum start over. The history before
    /// the pause point must survive the pause's seek-back, and the restarted timeline continues it.
    #[test]
    fn history_survives_the_pause_seek_back() {
        let tap = SpectrumTap::new();
        // 2 s of mono at 1000 Hz from running time 10 s; values = frame index.
        let data: Vec<f32> = (0..2000).map(|i| i as f32).collect();
        tap.push(&data, 1, 1000, 10_000_000_000);
        // Paused where the silence starts: 11 s (frame 1000).
        tap.continue_after(11_000_000_000);
        // Old-timeline data still arriving before the flush is ignored.
        tap.push(&[-1.0; 10], 1, 1000, 12_000_000_000);
        // While paused at running time 0 (after the flush): the window ends at the pause point.
        let paused = tap.window(0, 5);
        // No new data yet: the newest is frame 999.
        assert_eq!(paused.unwrap().channels[0], vec![995.0, 996.0, 997.0, 998.0, 999.0]);
        // The stream restarts at running time 0 and continues the history.
        let new: Vec<f32> = (0..100).map(|i| 5000.0 + i as f32).collect();
        tap.push(&new, 1, 1000, 0);
        let w = tap.window(3_000_000, 6).unwrap();
        assert_eq!(w.channels[0], vec![997.0, 998.0, 999.0, 5000.0, 5001.0, 5002.0]);
    }
}
