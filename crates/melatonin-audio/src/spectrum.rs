//! Musical spectrum analysis: a Rust port of the maths in DeaDBeeF Musical Spectrum
//! (ddb_musical_spectrum by Christian Boxdörfer, GPL-2.0-or-later). Original sources:
//! `render.c` (`do_fft`, `spectrum_get_value`, `spectrum_band_set`), `utils.c`
//! (`window_table_fill`, `create_frequency_table`, `update_gravity`).
//!
//! Pure DSP, no GStreamer and no drawing. The UI feeds it sample windows from
//! [`crate::tap::SpectrumTap`] every `refresh_ms`, then draws `bars()` and `peaks()`
//! (normalized 0..=1) with theme colors.
//!
//! Behaves like the original in every step that matters for the picture: the FFT, the window (Hann ×2,
//! Blackman-Harris ×2.7), the level `10·log10(4·|X|²/N²)`, the band frequency table, the maximum over the bins between
//! the midpoints to the neighbor keys (`spectrum_get_value`, where band 0 takes band 1's value), the Hermite
//! interpolation (tension 0.35) over the low-frequency bands that share an FFT bin (`spectrum_bands_fill`,
//! `create_frequency_table`'s `low_res_indices`), and the gravity of bars and peaks in the original's order.
//!
//! Deviations are documented inline (search "DEVIATION"): the bins array has N/2 entries (indexes are clamped to
//! it), and the interpolation's last control point repeats the final value where the original reads one past its array.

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
    /// Center frequency per band (hover tooltips, grid lines).
    pub frequencies: Vec<f64>,
    /// Current band level in dB above `amp_min` (0 = floor).
    bars_db: Vec<f64>,
    peaks_db: Vec<f64>,
    peak_delay: Vec<i32>,
    peak_velocity: Vec<f64>,
    bar_delay: Vec<i32>,
    bar_velocity: Vec<f64>,
    /// `low_res_indices`: the bands where the FFT bin changes in the low-frequency part (plus three after it), which
    /// are the control points of the interpolation.
    low_res: Vec<usize>,
}

impl SpectrumAnalyzer {
    /// `width`: the widget's width in pixels. It is the number of bands of the solid style, and decides between one and
    /// two bars per note for the musical style with `density = "auto"` (0: one).
    pub fn new(cfg: &SpectrumConfig, sample_rate: u32, width: usize) -> Self {
        let n = (cfg.fft_size as usize).clamp(512, 32768).next_power_of_two();
        let fft = FftPlanner::new().plan_fft_forward(n);
        let scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
        let window = window_table(cfg.window, n);
        let (frequencies, keys) = frequency_table(cfg, sample_rate.max(1), n, width);
        let bands = keys.len();
        let low_res = low_res_indices(&keys);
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
            low_res,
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
        let amps = self.band_amplitudes();
        for (b, amp) in amps.into_iter().enumerate() {
            // A band without data (NaN, -inf) reads as the floor.
            let amp = if amp.is_finite() { amp } else { self.cfg.amp_min_db };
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

    /// Normalized 0..=1 bar heights.
    pub fn bars(&self) -> impl Iterator<Item = f64> + '_ {
        let r = self.range_db();
        self.bars_db.iter().map(move |v| (v / r).clamp(0.0, 1.0))
    }

    /// Normalized 0..=1 peak positions (empty iterator when peaks are disabled).
    pub fn peaks(&self) -> impl Iterator<Item = f64> + '_ {
        let r = self.range_db();
        let on = self.cfg.peaks;
        self.peaks_db
            .iter()
            .filter(move |_| on)
            .map(move |v| (v / r).clamp(0.0, 1.0))
    }

    /// `spectrum_bands_fill`: the level of every band in dB. With `interpolate`, the bands from the first to the last
    /// control point of `low_res` follow a Hermite curve through the bins' levels (this smooths the bass, where several
    /// notes fall on the same bin or on neighboring ones); the others take the maximum over their bins.
    fn band_amplitudes(&self) -> Vec<f64> {
        let bands = self.keys.len();
        let mut out = vec![f64::MIN; bands];
        let mut next = 0;
        let idx = &self.low_res;
        if self.cfg.interpolate && idx.len() >= 2 {
            let y: Vec<f64> = idx
                .iter()
                .map(|&b| self.spectrum[self.keys[b].min(self.spectrum.len() - 1)])
                .collect();
            for i in 0..idx.len() - 1 {
                let (x0, x1) = (idx[i], idx[i + 1]);
                for (band, slot) in out.iter_mut().enumerate().take(x1).skip(x0) {
                    let mu = (band - x0) as f64 / (x1 - x0) as f64;
                    *slot = hermite(&y, mu, i as isize - 1, 0.35, 0.0);
                }
            }
            next = idx[idx.len() - 1];
        }
        for (band, slot) in out.iter_mut().enumerate().skip(next) {
            *slot = self.band_value(band);
        }
        out
    }

    /// `spectrum_get_value`: max over the bins between the midpoints to the neighbor keys. Band 0 uses band 1's range.
    fn band_value(&self, band: usize) -> f64 {
        let last = self.keys.len() - 1;
        let band = band.max(1).min(last);
        let k0 = self.keys[band.saturating_sub(1)] as f64;
        let k1 = self.keys[band] as f64;
        let k2 = self.keys[(band + 1).min(last)] as f64;
        let half = self.n / 2;
        let start = (((k1 - k0) / 2.0 + k0).ceil() as usize).min(half - 1);
        let end = (((k2 - k1) / 2.0 + k1).ceil() as usize).min(half - 1);
        if start >= end {
            return self.spectrum[end];
        }
        self.spectrum[start..end].iter().copied().fold(f64::MIN, f64::max)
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
                (self.cfg.bar_delay_ms / self.cfg.refresh_ms.max(1)) as i32,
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
                (self.cfg.peak_delay_ms / self.cfg.refresh_ms.max(1)) as i32,
                self.cfg.peak_falloff / 1e6 * refresh,
                refresh,
            );
        } else {
            self.peaks_db[b] = self.peaks_db[b].max(bar);
        }
    }
}

/// `spectrum_band_gravity`, in the original's order: while the value is above the target it first holds (the delay
/// counts down through 0 to -1, so `delay_ticks + 1` ticks), then falls: it moves by the current velocity and only
/// afterwards speeds up. Reaching the target resets the hold and the velocity.
fn gravity(
    value: &mut f64,
    target: f64,
    delay: &mut i32,
    velocity: &mut f64,
    delay_ticks: i32,
    accel: f64,
    refresh: f64,
) {
    if *value > target {
        if *delay < 0 {
            *value -= *velocity * refresh;
            *velocity += accel;
        } else {
            *delay -= 1;
        }
    }
    if *value <= target {
        *value = target;
        *delay = delay_ticks;
        *velocity = 0.0;
    }
}

/// `low_res_indices` of `create_frequency_table`: up to the last band that shares its FFT bin with the one before it,
/// the bands where the bin changes; then the next three bands.
fn low_res_indices(keys: &[usize]) -> Vec<usize> {
    if keys.is_empty() {
        return vec![];
    }
    let mut low_res_end = 0;
    for i in 1..keys.len() {
        if keys[i] > 0 && keys[i - 1] == keys[i] {
            low_res_end = i;
        }
    }
    let mut out = Vec::new();
    let mut last_key = 0;
    for (i, &key) in keys.iter().enumerate().take(low_res_end + 1) {
        if key != last_key {
            out.push(i);
        }
        last_key = key;
    }
    out.extend(low_res_end + 1..(low_res_end + 4).min(keys.len()));
    out
}

/// `hermite_interpolate` (tension, bias as in the original): the curve between `y[start + 1]` and `y[start + 2]` at
/// `mu` in 0..1. Before the first point the line through the first two is extended. DEVIATION: past the last point
/// the last value repeats (the original reads one element beyond its array).
fn hermite(y: &[f64], mu: f64, start: isize, tension: f64, bias: f64) -> f64 {
    let at = |k: isize| y[(k.max(0) as usize).min(y.len() - 1)];
    let (y0, start) = if start < 0 {
        (y[0] - (at(1) - y[0]), -1)
    } else {
        (at(start), start)
    };
    let (y1, y2, y3) = (at(start + 1), at(start + 2), at(start + 3));
    let (mu2, mu3) = (mu * mu, mu * mu * mu);
    let mut m0 = (y1 - y0) * (1.0 + bias) * (1.0 - tension) / 2.0;
    m0 += (y2 - y1) * (1.0 - bias) * (1.0 - tension) / 2.0;
    let mut m1 = (y2 - y1) * (1.0 + bias) * (1.0 - tension) / 2.0;
    m1 += (y3 - y2) * (1.0 - bias) * (1.0 - tension) / 2.0;
    let a0 = 2.0 * mu3 - 3.0 * mu2 + 1.0;
    let a1 = mu3 - 2.0 * mu2 + mu;
    let a2 = mu3 - mu2;
    let a3 = -2.0 * mu3 + 3.0 * mu2;
    a0 * y1 + a1 * m0 + a2 * m1 + a3 * y2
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

/// Above this many pixels per bar (one bar per note), `density = "auto"` draws two bars per note. The user liked
/// ~10 px bars (a 1280 px window) and found ~13 px (1697 px) too sparse.
pub const DOUBLE_ABOVE_PX: f64 = 12.0;

/// Number of notes (semitones) the musical style shows.
pub fn note_count(cfg: &SpectrumConfig) -> usize {
    let note_min = cfg.note_min.clamp(0, 143);
    (cfg.note_max.clamp(note_min, 143) - note_min + 1) as usize
}

/// Bars per note for a spectrum `width` px wide (musical style; the solid style has no notes and gets 1).
pub fn bands_per_note(cfg: &SpectrumConfig, width: usize) -> usize {
    use melatonin_core::config::SpectrumDensity;
    if cfg.style != SpectrumStyle::Musical {
        return 1;
    }
    match cfg.density {
        SpectrumDensity::Single => 1,
        SpectrumDensity::Double => 2,
        SpectrumDensity::Auto => {
            if width as f64 / note_count(cfg) as f64 > DOUBLE_ABOVE_PX {
                2
            } else {
                1
            }
        }
    }
}

/// Number of bands for a spectrum `width` px wide: notes × bars per note (musical), or one per pixel (solid).
pub fn band_count_for(cfg: &SpectrumConfig, width: usize) -> usize {
    match cfg.style {
        SpectrumStyle::Musical => note_count(cfg) * bands_per_note(cfg, width),
        SpectrumStyle::Solid => width.clamp(1, 4096),
    }
}

/// `create_frequency_table`: center frequency and FFT bin of every band. `width` as for [`SpectrumAnalyzer::new`].
///
/// With two bars per note they sit a quarter of a semitone below and above the note, so the pair is centered on it
/// (and in its key column).
pub fn frequency_table(cfg: &SpectrumConfig, sample_rate: u32, n: usize, width: usize) -> (Vec<f64>, Vec<usize>) {
    let note_min = cfg.note_min.clamp(0, 143);
    let notes = note_count(cfg);
    let per_note = bands_per_note(cfg, width);
    let bands = band_count_for(cfg, width);
    let note_size = bands as f64 / notes as f64;
    // Semitones from `note_min` to band `i`'s center.
    let position = |i: usize| match cfg.style {
        SpectrumStyle::Musical => (i as f64 + 0.5) / per_note as f64 - 0.5,
        SpectrumStyle::Solid => i as f64 / note_size,
    };
    let a4 = A4_INDEX + cfg.transpose as f64 - note_min as f64;
    let nyquist_bin = n / 2 - 1;
    let freqs: Vec<f64> = (0..bands)
        .map(|i| cfg.pitch_hz * 2f64.powf((position(i) - a4) / 12.0))
        .collect();
    let keys = freqs
        .iter()
        .map(|f| ((f * n as f64 / sample_rate as f64).round() as usize).min(nyquist_bin))
        .collect();
    (freqs, keys)
}

/// Where the bars go horizontally: the same numbers for drawing and for finding the bar under the pointer.
///
/// Every edge is a whole pixel: bars drawn at fractional positions with antialiasing off land on different pixels and
/// leave hairline gaps. With `bar_width_percent = 100` each bar ends exactly where the next one starts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// Number of bars.
    pub bands: usize,
    /// Bars per note (1 or 2; always 1 for the solid style).
    pub per_note: usize,
    /// Distance from one bar's slot to the next (fractional).
    pub pitch: f64,
    /// Width of a bar as a percentage of its slot.
    pub percent: f64,
}

impl Layout {
    pub fn new(cfg: &SpectrumConfig, bands: usize, width: f64) -> Self {
        let bands = bands.max(1);
        let per_note = match cfg.style {
            SpectrumStyle::Musical => (bands / note_count(cfg)).max(1),
            SpectrumStyle::Solid => 1,
        };
        Self {
            bands,
            per_note,
            pitch: width / bands as f64,
            percent: f64::from(cfg.bar_width_percent.clamp(1, 100)),
        }
    }

    /// Left edge of band `i`'s slot (not snapped).
    pub fn slot_x(&self, i: usize) -> f64 {
        i as f64 * self.pitch
    }

    /// The slot of band `i` between whole pixels: (left, right).
    pub fn slot_edges(&self, i: usize) -> (f64, f64) {
        let left = (i as f64 * self.pitch).round();
        let right = ((i + 1) as f64 * self.pitch).round();
        (left, right.max(left + 1.0))
    }

    /// The visible bar of band `i`, centered in its slot: (left, right) in whole pixels, at least 1 px wide.
    pub fn bar_edges(&self, i: usize) -> (f64, f64) {
        let (left, right) = self.slot_edges(i);
        if self.percent >= 100.0 {
            return (left, right);
        }
        let slot = right - left;
        let bar = (slot * self.percent / 100.0).round().clamp(1.0, slot);
        let x = left + ((slot - bar) / 2.0).floor();
        (x, x + bar)
    }

    /// The note of band `i`, in semitones from the first note shown.
    pub fn note_of(&self, i: usize) -> usize {
        i / self.per_note
    }

    /// Whether band `i` is the first (leftmost) bar of its note: key columns, C lines and note names go there.
    pub fn starts_note(&self, i: usize) -> bool {
        i.is_multiple_of(self.per_note)
    }

    /// The column of the note that band `i` starts, across all its bars: (left, right) in whole pixels.
    pub fn note_edges(&self, i: usize) -> (f64, f64) {
        let first = i - i % self.per_note;
        let last = (first + self.per_note - 1).min(self.bands - 1);
        (self.slot_edges(first).0, self.slot_edges(last).1)
    }

    /// The band whose slot contains `x`.
    pub fn band_at(&self, x: f64) -> Option<usize> {
        let i = (x / self.pitch).floor();
        (i >= 0.0 && (i as usize) < self.bands).then_some(i as usize)
    }
}

/// Whether the note `index` (semitones from C0) is a black piano key.
pub fn is_black_key(index: i32) -> bool {
    matches!(index.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

/// Whether the note `index` is a C.
pub fn is_c(index: i32) -> bool {
    index.rem_euclid(12) == 0
}

/// Name of note `index` counted from C0 ("C#4").
pub fn index_name(index: i32) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    let index = index.max(0);
    format!("{}{}", NAMES[(index % 12) as usize], index / 12)
}

/// Bands at which the octave lines go for a hover over band `band`: every 12 notes (`12 × per_note` bands), in
/// both directions. Only for the musical style.
pub fn octave_bands(band: usize, bands: usize, per_note: usize) -> Vec<usize> {
    let octave = 12 * per_note.max(1);
    (0..bands).filter(|b| b % octave == band % octave).collect()
}

/// What is under the mouse pointer on the spectrum.
#[derive(Debug, Clone, PartialEq)]
pub struct Hover {
    /// Index of the bar under the pointer.
    pub band: usize,
    /// That bar's center frequency in Hz.
    pub frequency: f64,
    /// Nearest note, e.g. "G5".
    pub note: String,
    /// Level at the pointer's height, in dBFS.
    pub db: f64,
}

impl Hover {
    /// "784 Hz (G5) / -47.51 dB", the readout of the original plugin.
    pub fn readout(&self) -> String {
        let hz = if self.frequency >= 100.0 {
            format!("{:.0}", self.frequency)
        } else {
            format!("{:.1}", self.frequency)
        };
        format!("{hz} Hz ({}) / {:.2} dB", self.note, self.db)
    }
}

/// Name of the note nearest to `frequency` ("A4" for `pitch_hz`), counted in semitones from C0 like the
/// analyzer's note table. `transpose` shifts the table as the analyzer does.
pub fn note_name(frequency: f64, pitch_hz: f64, transpose: i32) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    if frequency <= 0.0 || pitch_hz <= 0.0 {
        return String::new();
    }
    let index = (12.0 * (frequency / pitch_hz).log2()).round() as i64 + A4_INDEX as i64 + i64::from(transpose);
    let index = index.max(0);
    format!("{}{}", NAMES[(index % 12) as usize], index / 12)
}

/// The bar, frequency, note and level under pixel (`x`, `y`) of a `width` × `height` plot.
/// `frequencies` is [`SpectrumAnalyzer::frequencies`]. None outside the bars or without bars.
pub fn hover_at(cfg: &SpectrumConfig, frequencies: &[f64], x: f64, y: f64, width: f64, height: f64) -> Option<Hover> {
    if frequencies.is_empty() || width <= 0.0 || height <= 0.0 || !(0.0..=height).contains(&y) {
        return None;
    }
    let band = Layout::new(cfg, frequencies.len(), width).band_at(x)?;
    let frequency = frequencies[band];
    let db = cfg.amp_max_db - y / height * (cfg.amp_max_db - cfg.amp_min_db);
    Some(Hover {
        band,
        frequency,
        // Named like the bar's label and key column (`note_min + band`), which `transpose` shifts too.
        note: note_name(frequency, cfg.pitch_hz, cfg.transpose),
        db,
    })
}

/// Heights (0 = top, as pixels from the top) of the horizontal grid lines, one every `step_db`, for a
/// `height`-pixel spectrum showing `amp_min_db..amp_max_db`. Each is paired with its dB value.
pub fn grid_lines(cfg: &SpectrumConfig, height: f64, step_db: f64) -> Vec<(f64, f64)> {
    let range = cfg.amp_max_db - cfg.amp_min_db;
    if step_db <= 0.0 || range <= 0.0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut db = (cfg.amp_max_db / step_db).floor() * step_db;
    while db >= cfg.amp_min_db {
        out.push(((cfg.amp_max_db - db) / range * height, db));
        db -= step_db;
    }
    out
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

    /// Values worked out by hand from `hermite_interpolate` in the original (tension 0.35, bias 0).
    #[test]
    fn hermite_matches_the_original_formula() {
        // A straight line stays a line: the midpoint is the average of the two middle points.
        assert!((hermite(&[0.0, 10.0, 20.0, 30.0], 0.5, 0, 0.35, 0.0) - 15.0).abs() < 1e-12);
        // Before the first point the original extends the line through the first two (y0 = 2·y[0] − y[1]).
        let y = [0.0, 10.0, 20.0];
        assert_eq!(hermite(&y, 0.0, -1, 0.35, 0.0), 0.0);
        assert!((hermite(&y, 1.0, -1, 0.35, 0.0) - 10.0).abs() < 1e-12);
        // The curve passes through its two middle points.
        let z = [0.0, 5.0, 6.0, 20.0];
        assert_eq!(hermite(&z, 0.0, 0, 0.35, 0.0), 5.0);
        assert!((hermite(&z, 1.0, 0, 0.35, 0.0) - 6.0).abs() < 1e-12);
    }

    #[test]
    fn low_res_control_points_follow_the_original_rule() {
        // Bands 1, 2 share bin 3 and band 4 shares bin 4: the low part ends at band 4.
        let keys = [3, 3, 3, 4, 4, 5, 7, 9, 12, 15];
        assert_eq!(low_res_indices(&keys), vec![0, 3, 5, 6, 7]);
        assert_eq!(low_res_indices(&[]), Vec::<usize>::new());
    }

    /// Regression (user, 2026-12-13): the bass was blocky because notes that share an FFT bin showed the same level.
    #[test]
    fn interpolation_removes_the_bass_plateaus() {
        let plateaus = |interpolate: bool| {
            let cfg = SpectrumConfig {
                interpolate,
                bar_gravity: false,
                ..SpectrumConfig::default()
            };
            let mut a = SpectrumAnalyzer::new(&cfg, 48000, 0);
            // White noise lights every bin with a different level.
            let mut x: u32 = 12345;
            let noise: Vec<f32> = (0..a.fft_size())
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    (x as f32 / u32::MAX as f32 - 0.5) * 0.6
                })
                .collect();
            a.process(&[&noise]);
            let bars: Vec<f64> = a.bars().take(40).collect();
            bars.windows(2)
                .filter(|w| w[0] > 0.0 && (w[0] - w[1]).abs() < 1e-9)
                .count()
        };
        let (off, on) = (plateaus(false), plateaus(true));
        assert!(off >= 8, "without interpolation there are steps: {off}");
        assert!(on < off / 2, "with interpolation the bass is smooth: {on} vs {off}");
    }

    /// The original subtracts the velocity first and only then speeds up, and holds one tick longer than its delay.
    #[test]
    fn gravity_follows_the_originals_order() {
        let (mut value, mut delay, mut velocity) = (10.0, 0, 0.0);
        let mut seen = vec![];
        for _ in 0..4 {
            gravity(&mut value, 0.0, &mut delay, &mut velocity, 2, 1.0, 1.0);
            seen.push(value);
        }
        assert_eq!(seen, vec![10.0, 10.0, 9.0, 7.0]);
        // Reaching the target resets the hold and the velocity.
        gravity(&mut value, 100.0, &mut delay, &mut velocity, 2, 1.0, 1.0);
        assert_eq!((value, delay, velocity), (100.0, 2, 0.0));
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
    #[test]
    fn hover_reads_frequency_note_and_level() {
        let cfg = SpectrumConfig::default();
        let (f, _) = frequency_table(&cfg, 44100, 8192, 0);
        // The middle of the 126 bars' 70th one (index 69 = A5 = 880 Hz), halfway down a 0..-60 dB range.
        let width = 1260.0;
        let h = hover_at(&cfg, &f, 69.5 * 10.0, 50.0, width, 100.0).unwrap();
        assert_eq!(h.band, 69);
        assert!((h.frequency - 880.0).abs() < 1e-6);
        assert_eq!(h.note, "A5");
        assert!((h.db - -30.0).abs() < 1e-9);
        assert_eq!(h.readout(), "880 Hz (A5) / -30.00 dB");
        assert!(hover_at(&cfg, &f, -1.0, 10.0, width, 100.0).is_none());
        assert!(hover_at(&cfg, &f, width, 10.0, width, 100.0).is_none());
        assert!(hover_at(&cfg, &[], 1.0, 1.0, width, 100.0).is_none());
    }

    /// Regression: with `transpose`, the readout named the note of the band's frequency, not the bar's label.
    #[test]
    fn hover_names_the_bars_own_note_when_transposed() {
        let cfg = SpectrumConfig {
            transpose: 2,
            ..Default::default()
        };
        let (f, _) = frequency_table(&cfg, 44100, 8192, 0);
        let width = f.len() as f64 * 10.0;
        for band in [0, 12, 57, 69, 100] {
            let h = hover_at(&cfg, &f, band as f64 * 10.0 + 5.0, 1.0, width, 100.0).unwrap();
            assert_eq!(h.note, index_name(cfg.note_min + band), "band {band}");
        }
    }

    #[test]
    fn note_names_follow_the_tuning() {
        assert_eq!(note_name(440.0, 440.0, 0), "A4");
        assert_eq!(note_name(261.63, 440.0, 0), "C4");
        assert_eq!(note_name(784.0, 440.0, 0), "G5");
        assert_eq!(note_name(16.35, 440.0, 0), "C0");
        // A band that is exactly the 432 Hz reference is still called A4 when the reference says so.
        assert_eq!(note_name(432.0, 432.0, 0), "A4");
        assert_eq!(note_name(0.0, 440.0, 0), "");
    }

    #[test]
    fn grid_lines_every_ten_db() {
        let cfg = SpectrumConfig::default(); // 0 .. -60 dB
        let lines = grid_lines(&cfg, 120.0, 10.0);
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[0], (0.0, 0.0));
        assert_eq!(lines[3], (60.0, -30.0));
        assert_eq!(lines[6], (120.0, -60.0));
        assert!(grid_lines(&cfg, 120.0, 0.0).is_empty());
    }
    #[test]
    fn full_width_bars_touch_with_no_gap_anywhere() {
        // 126 bars (one per semitone) in an awkward width: slot edges fall between pixels.
        let cfg = SpectrumConfig {
            bar_width_percent: 100,
            ..Default::default()
        };
        for width in [1669.0, 1273.0, 900.0, 1000.0] {
            let l = Layout::new(&cfg, 126, width);
            assert_eq!(l.bar_edges(0).0, 0.0);
            for i in 0..125 {
                assert_eq!(
                    l.bar_edges(i).1,
                    l.bar_edges(i + 1).0,
                    "gap after bar {i} in {width} px"
                );
            }
            assert_eq!(
                l.bar_edges(125).1,
                width.round(),
                "reaches the right edge in {width} px"
            );
            assert!(
                (0..126).all(|i| l.bar_edges(i).0.fract() == 0.0 && l.bar_edges(i).1.fract() == 0.0),
                "whole pixels"
            );
        }
    }

    #[test]
    fn bar_width_is_a_share_of_the_slot() {
        let mut cfg = SpectrumConfig {
            bar_width_percent: 50,
            ..Default::default()
        };
        let l = Layout::new(&cfg, 100, 1000.0); // slots of 10 px
        assert_eq!(l.bar_edges(3), (32.0, 37.0), "5 px, centered in 30..40");
        assert_eq!(l.band_at(25.0), Some(2));
        assert_eq!(l.band_at(1000.0), None);
        // Whatever the percentage, a bar is at least 1 px wide and stays inside its slot.
        cfg.bar_width_percent = 1;
        let l = Layout::new(&cfg, 100, 1000.0);
        let (a, b) = l.bar_edges(7);
        assert!(b - a >= 1.0 && a >= 70.0 && b <= 80.0, "{a} {b}");
        let narrow = Layout::new(&cfg, 500, 500.0); // 1 px slots
        assert_eq!(narrow.bar_edges(10), (10.0, 11.0));
    }

    #[test]
    fn piano_keys_and_octaves() {
        let black: Vec<i32> = (0..12).filter(|i| is_black_key(*i)).collect();
        assert_eq!(black, vec![1, 3, 6, 8, 10]);
        assert!(is_c(0) && is_c(60) && !is_c(61));
        assert_eq!(index_name(57), "A4");
        assert_eq!(index_name(0), "C0");
        assert_eq!(octave_bands(2, 30, 1), vec![2, 14, 26]);
        assert_eq!(octave_bands(5, 60, 2), vec![5, 29, 53]);
    }

    #[test]
    fn wide_spectrums_get_two_bars_per_note() {
        use melatonin_core::config::SpectrumDensity;
        let mut cfg = SpectrumConfig::default(); // C0..F10: 126 notes, density auto
        assert_eq!(note_count(&cfg), 126);
        // The user's windows: ~10 px per bar is right, ~13 px and ~20 px look stretched.
        assert_eq!(bands_per_note(&cfg, 1270), 1);
        assert_eq!(bands_per_note(&cfg, 1690), 2);
        assert_eq!(bands_per_note(&cfg, 2540), 2);
        assert_eq!(bands_per_note(&cfg, 0), 1);
        cfg.density = SpectrumDensity::Single;
        assert_eq!(bands_per_note(&cfg, 2540), 1);
        cfg.density = SpectrumDensity::Double;
        assert_eq!(bands_per_note(&cfg, 800), 2);
        cfg.style = SpectrumStyle::Solid;
        assert_eq!(bands_per_note(&cfg, 2540), 1, "the solid style has no notes");
    }

    #[test]
    fn two_bars_per_note_sit_around_the_note() {
        use melatonin_core::config::SpectrumDensity;
        let cfg = SpectrumConfig {
            density: SpectrumDensity::Double,
            ..SpectrumConfig::default()
        };
        let (f, _) = frequency_table(&cfg, 48000, 8192, 2000);
        assert_eq!(f.len(), 252);
        // A4 is note 57: bars 114 and 115, a quarter semitone below and above 440 Hz.
        let quarter = 2f64.powf(0.25 / 12.0);
        assert!((f[114] - 440.0 / quarter).abs() < 1e-6, "{}", f[114]);
        assert!((f[115] - 440.0 * quarter).abs() < 1e-6, "{}", f[115]);
        let l = Layout::new(&cfg, f.len(), 2016.0);
        assert_eq!(
            (l.per_note, l.note_of(115), l.starts_note(114), l.starts_note(115)),
            (2, 57, true, false)
        );
        assert_eq!(l.note_edges(115), (l.slot_edges(114).0, l.slot_edges(115).1));
    }
}
