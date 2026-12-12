//! Musical spectrum analysis: a Rust port of the maths in DeaDBeeF Musical Spectrum
//! (ddb_musical_spectrum by Christian Boxdörfer, GPL-2.0-or-later). Original sources:
//! `render.c` (`do_fft`, `spectrum_get_value`, `spectrum_band_set`), `utils.c`
//! (`window_table_fill`, `create_frequency_table`, `update_gravity`).
//!
//! Pure DSP, no GStreamer and no drawing. The UI feeds it sample windows from
//! [`crate::tap::SpectrumTap`] every `refresh_ms`, then draws `bars()` and `peaks()`
//! (normalised 0..=1) with theme colours.
//!
//! Deviations from the original are documented inline (search "DEVIATION").

use std::sync::Arc;

use melatonin_core::config::{SpectrumConfig, SpectrumStyle, SpectrumWindow};
use rustfft::{Fft, FftPlanner, num_complex::Complex};

/// A4 index in the original's note table (C0 = 0).
const A4_INDEX: f64 = 57.0;

pub struct SpectrumAnalyzer {
    cfg: SpectrumConfig,
    sample_rate: u32,
    n: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    /// dBFS per bin, 0..n/2.
    spectrum: Vec<f64>,
    /// FFT bin per band.
    keys: Vec<usize>,
    /// Centre frequency per band (hover tooltips, grid lines).
    pub frequencies: Vec<f64>,
    /// Current band level in dB above `amp_min` (0 = floor).
    bars_db: Vec<f64>,
    peaks_db: Vec<f64>,
    peak_delay: Vec<u32>,
    peak_velocity: Vec<f64>,
    bar_delay: Vec<u32>,
    bar_velocity: Vec<f64>,
}

impl SpectrumAnalyzer {
    /// `solid_bands`: number of bands for the solid style (usually the widget width).
    pub fn new(cfg: &SpectrumConfig, sample_rate: u32, solid_bands: usize) -> Self {
        let n = (cfg.fft_size as usize).clamp(512, 32768).next_power_of_two();
        let fft = FftPlanner::new().plan_fft_forward(n);
        let scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
        let window = window_table(cfg.window, n);
        let (frequencies, keys) = frequency_table(cfg, sample_rate.max(1), n, solid_bands);
        let bands = keys.len();
        Self {
            cfg: cfg.clone(),
            sample_rate,
            n,
            fft,
            window,
            buf: vec![Complex::default(); n],
            scratch,
            spectrum: vec![f64::MIN; n / 2],
            keys,
            frequencies,
            bars_db: vec![0.0; bands],
            peaks_db: vec![0.0; bands],
            peak_delay: vec![0; bands],
            peak_velocity: vec![0.0; bands],
            bar_delay: vec![0; bands],
            bar_velocity: vec![0.0; bands],
        }
    }

    pub fn fft_size(&self) -> usize {
        self.n
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn band_count(&self) -> usize {
        self.keys.len()
    }
    fn range_db(&self) -> f64 {
        (self.cfg.amp_max_db - self.cfg.amp_min_db).max(1.0)
    }

    /// Feed one analysis frame: one slice per channel, each `fft_size()` samples long
    /// (shorter slices are zero-padded at the front). Then apply one tick of gravity.
    pub fn process(&mut self, channels: &[&[f32]]) {
        self.spectrum.iter_mut().for_each(|v| *v = f64::MIN);
        let n = self.n;
        let norm = (n as f64) * (n as f64);
        for ch in channels {
            // Newest n samples; zero-pad at the front if fewer are available.
            let src = &ch[ch.len().saturating_sub(n)..];
            let offset = n - src.len();
            for i in 0..n {
                let s = if i >= offset { src[i - offset] } else { 0.0 };
                self.buf[i] = Complex::new(s * self.window[i], 0.0);
            }
            self.fft.process_with_scratch(&mut self.buf, &mut self.scratch);
            for (i, out) in self.spectrum.iter_mut().enumerate() {
                let c = self.buf[i];
                let power = (c.re as f64).powi(2) + (c.im as f64).powi(2);
                let mag = 10.0 * (4.0 * power / norm).max(1e-30).log10();
                if mag > *out {
                    *out = mag;
                }
            }
        }
        let range = self.range_db();
        for b in 0..self.keys.len() {
            let amp = self.band_value(b);
            let level = (amp - self.cfg.amp_min_db).clamp(0.0, range);
            self.set_band(b, level);
        }
    }

    /// Feed silence (paused, stopped, no data): bars fall with gravity.
    pub fn decay(&mut self) {
        for b in 0..self.keys.len() {
            self.set_band(b, 0.0);
        }
    }

    pub fn is_silent(&self) -> bool {
        self.bars_db.iter().chain(&self.peaks_db).all(|v| *v <= 0.0)
    }

    /// Normalised 0..=1 bar heights.
    pub fn bars(&self) -> impl Iterator<Item = f64> + '_ {
        let r = self.range_db();
        self.bars_db.iter().map(move |v| (v / r).clamp(0.0, 1.0))
    }

    /// Normalised 0..=1 peak positions (empty iterator when peaks are disabled).
    pub fn peaks(&self) -> impl Iterator<Item = f64> + '_ {
        let r = self.range_db();
        let on = self.cfg.peaks;
        self.peaks_db
            .iter()
            .filter(move |_| on)
            .map(move |v| (v / r).clamp(0.0, 1.0))
    }

    /// `spectrum_get_value`: max over the bins between the midpoints to the neighbour keys.
    fn band_value(&self, b: usize) -> f64 {
        let k1 = self.keys[b] as f64;
        let k0 = if b > 0 { self.keys[b - 1] as f64 } else { k1 };
        let k2 = if b + 1 < self.keys.len() {
            self.keys[b + 1] as f64
        } else {
            k1
        };
        let half = self.n / 2;
        let start = (((k1 - k0) / 2.0 + k0).ceil() as usize).min(half - 1);
        let end = (((k2 - k1) / 2.0 + k1).ceil() as usize).min(half - 1);
        if start >= end {
            if self.cfg.interpolate {
                return self.interpolated(b);
            }
            return self.spectrum[end];
        }
        self.spectrum[start..end].iter().copied().fold(f64::MIN, f64::max)
    }

    /// DEVIATION: the original uses Hermite interpolation over `low_res_indices`.
    /// Here, low bands that share a bin interpolate linearly in the fractional-bin domain,
    /// which looks almost the same and is simpler to verify.
    fn interpolated(&self, b: usize) -> f64 {
        let exact = self.frequencies[b] * self.n as f64 / self.sample_rate as f64;
        let i = exact.floor() as usize;
        let t = exact - i as f64;
        let half = self.n / 2;
        let a = self.spectrum[i.min(half - 1)];
        let c = self.spectrum[(i + 1).min(half - 1)];
        a + (c - a) * t
    }

    /// `spectrum_band_set` + `update_gravity` for bars and peaks.
    fn set_band(&mut self, b: usize, level: f64) {
        let refresh = self.cfg.refresh_ms.max(1) as f64;
        // Bars.
        if self.cfg.bar_gravity && self.cfg.bar_falloff >= 0.0 {
            gravity(
                &mut self.bars_db[b],
                level,
                &mut self.bar_delay[b],
                &mut self.bar_velocity[b],
                (self.cfg.bar_delay_ms as f64 / refresh).ceil() as u32,
                self.cfg.bar_falloff / 1e6 * refresh,
                refresh,
            );
        } else {
            self.bars_db[b] = level;
        }
        // Peaks follow the raw level, as in the original (not the gravity-smoothed bar).
        let bar = level;
        if self.cfg.peak_falloff >= 0.0 {
            gravity(
                &mut self.peaks_db[b],
                bar,
                &mut self.peak_delay[b],
                &mut self.peak_velocity[b],
                (self.cfg.peak_delay_ms as f64 / refresh).ceil() as u32,
                self.cfg.peak_falloff / 1e6 * refresh,
                refresh,
            );
        } else {
            self.peaks_db[b] = self.peaks_db[b].max(bar);
        }
    }
}

/// One gravity step: hold for `delay_ticks`, then fall with increasing velocity.
fn gravity(
    value: &mut f64,
    target: f64,
    delay: &mut u32,
    velocity: &mut f64,
    delay_ticks: u32,
    accel: f64,
    refresh: f64,
) {
    if target >= *value {
        *value = target;
        *delay = delay_ticks;
        *velocity = 0.0;
    } else if *delay > 0 {
        *delay -= 1;
    } else {
        *velocity += accel;
        *value = (*value - *velocity * refresh).max(target);
    }
}

/// `window_table_fill`.
pub fn window_table(kind: SpectrumWindow, n: usize) -> Vec<f32> {
    use std::f64::consts::PI;
    (0..n)
        .map(|i| {
            let x = i as f64 / n as f64;
            (match kind {
                SpectrumWindow::Hann => 0.5 * (1.0 - (2.0 * PI * x).cos()) * 2.0,
                SpectrumWindow::BlackmanHarris => {
                    (0.35875 - 0.48829 * (2.0 * PI * x).cos() + 0.14128 * (4.0 * PI * x).cos()
                        - 0.01168 * (6.0 * PI * x).cos())
                        * 2.7
                }
                SpectrumWindow::None => 1.0,
            }) as f32
        })
        .collect()
}

/// `create_frequency_table`: centre frequency and FFT bin of every band.
pub fn frequency_table(cfg: &SpectrumConfig, sample_rate: u32, n: usize, solid_bands: usize) -> (Vec<f64>, Vec<usize>) {
    let note_min = cfg.note_min.clamp(0, 143);
    let note_max = cfg.note_max.clamp(note_min, 143);
    let notes = (note_max - note_min + 1) as f64;
    let bands = match cfg.style {
        SpectrumStyle::Musical => notes as usize,
        SpectrumStyle::Solid => solid_bands.clamp(1, 4096),
    };
    let note_size = bands as f64 / notes;
    let a4pos = (A4_INDEX + cfg.transpose as f64 - note_min as f64) * note_size;
    let octave = 12.0 * note_size;
    let nyquist_bin = n / 2 - 1;
    let freqs: Vec<f64> = (0..bands)
        .map(|i| cfg.pitch_hz * 2f64.powf((i as f64 - a4pos) / octave))
        .collect();
    let keys = freqs
        .iter()
        .map(|f| ((f * n as f64 / sample_rate as f64).round() as usize).min(nyquist_bin))
        .collect();
    (freqs, keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, sr: u32, n: usize, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * std::f64::consts::PI * freq * i as f64 / sr as f64).sin() as f32)
            .collect()
    }

    #[test]
    fn a4_band_is_440() {
        let cfg = SpectrumConfig::default();
        let (f, _) = frequency_table(&cfg, 44100, 8192, 0);
        assert_eq!(f.len(), 126);
        assert!((f[57] - 440.0).abs() < 1e-9);
        assert!((f[69] - 880.0).abs() < 1e-9);
    }

    #[test]
    fn sine_lights_up_its_note() {
        let cfg = SpectrumConfig {
            bar_falloff: -1.0,
            ..Default::default()
        };
        let mut a = SpectrumAnalyzer::new(&cfg, 48000, 0);
        let s = sine(440.0, 48000, a.fft_size(), 0.5);
        a.process(&[&s]);
        let bars: Vec<f64> = a.bars().collect();
        let (max_i, max_v) = bars
            .iter()
            .enumerate()
            .fold((0, 0.0), |m, (i, v)| if *v > m.1 { (i, *v) } else { m });
        assert_eq!(max_i, 57, "A4 band should be loudest");
        // 0.5 amplitude sine ≈ -6 dBFS → ~0.9 of a 60 dB range.
        assert!(max_v > 0.8 && max_v <= 1.0, "{max_v}");
        assert!(bars[30] < 0.2);
    }

    #[test]
    fn silence_and_gravity() {
        let cfg = SpectrumConfig::default();
        let mut a = SpectrumAnalyzer::new(&cfg, 44100, 0);
        let s = sine(1000.0, 44100, a.fft_size(), 0.9);
        a.process(&[&s]);
        assert!(!a.is_silent());
        for _ in 0..400 {
            a.decay();
        }
        assert!(a.is_silent());
    }

    /// Regression: bars used to fall with gravity by default, which made the spectrum look sluggish.
    /// By default bars follow the music every frame and only the peaks hold.
    #[test]
    fn bars_snap_down_by_default_but_peaks_hold() {
        let cfg = SpectrumConfig::default();
        assert!(!cfg.bar_gravity);
        let mut a = SpectrumAnalyzer::new(&cfg, 44100, 0);
        let s = sine(1000.0, 44100, a.fft_size(), 0.9);
        a.process(&[&s]);
        assert!(a.bars().any(|b| b > 0.5));
        a.decay();
        assert!(a.bars().all(|b| b == 0.0), "bars follow the (silent) input at once");
        assert!(a.peaks().any(|p| p > 0.5), "peaks are still held");
    }

    #[test]
    fn bars_fall_slowly_with_bar_gravity_on() {
        let cfg = SpectrumConfig {
            bar_gravity: true,
            ..Default::default()
        };
        let mut a = SpectrumAnalyzer::new(&cfg, 44100, 0);
        let s = sine(1000.0, 44100, a.fft_size(), 0.9);
        a.process(&[&s]);
        a.decay();
        assert!(a.bars().any(|b| b > 0.5), "the bar is held for the delay");
    }

    #[test]
    fn solid_style_uses_requested_band_count() {
        let cfg = SpectrumConfig {
            style: SpectrumStyle::Solid,
            ..Default::default()
        };
        let a = SpectrumAnalyzer::new(&cfg, 44100, 300);
        assert_eq!(a.band_count(), 300);
    }
}
