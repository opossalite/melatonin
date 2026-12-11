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
        let frames = interleaved.len() / channels;
        let expected_start = g.end_ns;
        // Format change or discontinuity (seek, new segment): start over.
        let discont = expected_start.is_some_and(|e| e.abs_diff(start_running_ns) > 50_000_000);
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
        let behind = if at_ns >= end_ns {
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
}
