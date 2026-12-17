//! Short fades around manual transport changes (pause, stop, seek, starting a track by hand).
//!
//! Cutting audio mid-waveform makes the speaker jump to zero: an audible pop. So does a file that starts
//! loud at its first sample. The engine runs every buffer of the normal (non-exclusive) output through a
//! [`Fade`], which ramps the gain over `ramp_ms` with a raised-cosine curve. Gapless transitions never fade.
//!
//! Fading out is only half the job: the sink holds up to a few hundred ms of audio, so the engine waits until
//! the moment the ramp reached silence is actually audible ([`Fade::silent_from_ns`], stream time) before it
//! pauses, and seeks back to that moment so resuming loses nothing.
//!
//! Fading in after a flush has the opposite problem: the sink drops the first few ms of the new stream as late
//! (measured on a USB DAC, 2026-12-16: sound came back 1-5 ms after resume, mid-waveform, with no ramp), and those
//! ms held the ramp. So after the flush of a pause or a seek, the fade first holds silence for [`Fade::set_hold_ms`]
//! (about the output's buffer), then ramps, and the engine seeks back by the same amount ([`Fade::held_seek`]): the
//! silence covers audio already heard, nothing new is skipped. A track started from its beginning gets no hold
//! (measured: nothing is dropped there once the device is awake, see `keepawake.rs`), so no song loses its opening.
//!
//! STATUS: done and tested (pure part). Engine wiring: `engine.rs` `fade_out_and_wait`.

use parking_lot::Mutex;

#[derive(Debug, Clone, Copy, PartialEq)]
struct State {
    /// Ramp position 0..=1 (0 = silent). The applied factor is `shape(pos)`.
    pos: f32,
    target: f32,
    ramp_ms: u32,
    /// Stream time (ns) of the first silent frame after a fade-out.
    silent_from_ns: Option<u64>,
    /// Stay silent until the next segment (the stream after a flush or a new file), then fade in.
    fade_in_pending: bool,
    /// Silence held after such a segment before the ramp starts (ns).
    hold_ns: u64,
    /// What is left of that hold (ns of stream).
    hold_left_ns: u64,
    /// The hold the next segment starts with (set by [`Fade::fade_in_after_flush_held`]).
    pending_hold_ns: u64,
}

#[derive(Debug)]
pub struct Fade {
    state: Mutex<State>,
}

impl Default for Fade {
    fn default() -> Self {
        Self::new(0)
    }
}

/// Raised cosine: starts and ends with zero slope, so the ramp itself adds no click.
fn shape(pos: f32) -> f32 {
    0.5 - 0.5 * (std::f32::consts::PI * pos).cos()
}

impl Fade {
    pub fn new(ramp_ms: u32) -> Self {
        Self {
            state: Mutex::new(State {
                pos: 1.0,
                target: 1.0,
                ramp_ms,
                silent_from_ns: None,
                fade_in_pending: false,
                hold_ns: 0,
                hold_left_ns: 0,
                pending_hold_ns: 0,
            }),
        }
    }

    pub fn set_ramp_ms(&self, ms: u32) {
        self.state.lock().ramp_ms = ms;
    }

    pub fn ramp_ms(&self) -> u32 {
        self.state.lock().ramp_ms
    }

    /// Silence held before the fade-in that follows a flush (see the module docs).
    pub fn set_hold_ms(&self, ms: u32) {
        self.state.lock().hold_ns = u64::from(ms) * 1_000_000;
    }

    pub fn hold_ms(&self) -> u32 {
        (self.state.lock().hold_ns / 1_000_000) as u32
    }

    /// The next buffers start silent and ramp up.
    pub fn fade_in(&self) {
        let mut s = self.state.lock();
        s.hold_left_ns = 0;
        s.pos = 0.0;
        s.target = 1.0;
        s.silent_from_ns = None;
        s.fade_in_pending = false;
    }

    /// Before a flush (seek, new file, stop): stay silent, and fade in once the new stream's first segment arrives
    /// ([`Fade::on_segment`]). Arming the fade-in right away would fade the old stream's last buffers back up.
    pub fn fade_in_after_flush(&self) {
        self.fade_in_after_flush_held(0);
    }

    /// [`Fade::fade_in_after_flush`], holding `hold_ns` of silence before the ramp. Only with a seek back by as much
    /// (see [`Fade::held_seek`]), or the hold would cover music that was never heard.
    pub fn fade_in_after_flush_held(&self, hold_ns: u64) {
        let mut s = self.state.lock();
        s.hold_left_ns = 0;
        s.pending_hold_ns = hold_ns;
        s.pos = 0.0;
        s.target = 0.0;
        s.fade_in_pending = true;
    }

    /// For a flushing seek to `target_ns` that resumes sound: where to seek and how much silence to hold, so the
    /// music is heard from exactly `target_ns`. Near the start the hold shrinks (it can never cover music).
    pub fn held_seek(&self, target_ns: u64) -> (u64, u64) {
        let hold = self.state.lock().hold_ns.min(target_ns);
        (target_ns - hold, hold)
    }

    /// A segment event reached the output: start a pending fade-in. Gapless transitions never set one.
    pub fn on_segment(&self) {
        let mut s = self.state.lock();
        if s.fade_in_pending {
            s.fade_in_pending = false;
            s.pos = 0.0;
            s.target = 1.0;
            s.silent_from_ns = None;
            s.hold_left_ns = s.pending_hold_ns;
        }
    }

    /// Ramp down from the next buffer on, then output silence.
    pub fn fade_out(&self) {
        let mut s = self.state.lock();
        s.hold_left_ns = 0;
        s.target = 0.0;
        s.silent_from_ns = None;
        s.fade_in_pending = false;
    }

    /// Full volume, no ramp.
    pub fn reset(&self) {
        let mut s = self.state.lock();
        s.hold_left_ns = 0;
        s.pos = 1.0;
        s.target = 1.0;
        s.silent_from_ns = None;
        s.fade_in_pending = false;
    }

    pub fn silent_from_ns(&self) -> Option<u64> {
        self.state.lock().silent_from_ns
    }

    /// Whether a buffer would be changed (cheap check before mapping it).
    pub fn is_active(&self) -> bool {
        let s = self.state.lock();
        s.pos < 1.0 || s.target < 1.0
    }

    /// Apply the fade to interleaved native-endian F32 samples. `stream_ns` is the stream time of the first frame.
    pub fn process_f32_bytes(&self, data: &mut [u8], channels: usize, rate: u32, stream_ns: Option<u64>) {
        let mut s = self.state.lock();
        if s.pos >= 1.0 && s.target >= 1.0 {
            return;
        }
        let channels = channels.max(1);
        let frame_bytes = 4 * channels;
        if s.pos <= 0.0 && s.target <= 0.0 {
            if s.silent_from_ns.is_none() {
                s.silent_from_ns = stream_ns;
            }
            data.fill(0);
            return;
        }
        let ramp_frames = (f64::from(rate.max(1)) * f64::from(s.ramp_ms) / 1000.0).max(1.0);
        let step = (1.0 / ramp_frames) as f32;
        let ns_per_frame = 1_000_000_000 / u64::from(rate.max(1));
        for (i, frame) in data.chunks_exact_mut(frame_bytes).enumerate() {
            if s.hold_left_ns > 0 {
                s.hold_left_ns = s.hold_left_ns.saturating_sub(ns_per_frame.max(1));
                frame.fill(0);
                continue;
            }
            if s.pos < s.target {
                s.pos = (s.pos + step).min(s.target);
            } else if s.pos > s.target {
                s.pos = (s.pos - step).max(s.target);
                if s.pos <= 0.0 && s.silent_from_ns.is_none() {
                    s.silent_from_ns = stream_ns.map(|t| t + (i as u64 + 1) * 1_000_000_000 / u64::from(rate.max(1)));
                }
            }
            let gain = shape(s.pos);
            for sample in frame.as_chunks_mut::<4>().0 {
                *sample = (f32::from_ne_bytes(*sample) * gain).to_ne_bytes();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(samples: &[f32]) -> Vec<u8> {
        samples.iter().flat_map(|v| v.to_ne_bytes()).collect()
    }

    fn floats(data: &[u8]) -> Vec<f32> {
        data.as_chunks::<4>().0.iter().map(|b| f32::from_ne_bytes(*b)).collect()
    }

    #[test]
    fn full_volume_leaves_samples_alone() {
        let f = Fade::new(10);
        let mut d = bytes(&[0.5, -0.5, 0.25, 1.0]);
        let before = d.clone();
        f.process_f32_bytes(&mut d, 2, 1000, Some(0));
        assert_eq!(d, before);
        assert!(!f.is_active());
    }

    #[test]
    fn fade_in_starts_near_zero_and_rises_smoothly_to_full() {
        // 1000 Hz, 10 ms: a 10-frame ramp. Mono, constant 1.0 input.
        let f = Fade::new(10);
        f.fade_in();
        let mut d = bytes(&[1.0; 20]);
        f.process_f32_bytes(&mut d, 1, 1000, Some(0));
        let out = floats(&d);
        assert!(out[0] < 0.05, "first frame {}", out[0]);
        assert!(out.windows(2).all(|w| w[1] >= w[0]), "monotonic: {out:?}");
        assert!(
            out[9..].iter().all(|v| (*v - 1.0).abs() < 1e-6),
            "full after the ramp: {out:?}"
        );
        assert!(!f.is_active());
    }

    #[test]
    fn fade_out_reaches_silence_and_reports_when() {
        let f = Fade::new(10);
        f.fade_out();
        // Stereo, 20 frames, stream time 2 s.
        let mut d = bytes(&[1.0; 40]);
        f.process_f32_bytes(&mut d, 2, 1000, Some(2_000_000_000));
        let out = floats(&d);
        assert!(out[0] > 0.9);
        assert!(out[20..].iter().all(|v| *v == 0.0), "{out:?}");
        // Ramp ends on frame 10 (index 9) → silent from 2 s + 10 ms.
        assert_eq!(f.silent_from_ns(), Some(2_010_000_000));
        // Later buffers are zeroed, and the time stays the first silent frame's.
        let mut d = bytes(&[0.7; 8]);
        f.process_f32_bytes(&mut d, 2, 1000, Some(2_020_000_000));
        assert!(floats(&d).iter().all(|v| *v == 0.0));
        assert_eq!(f.silent_from_ns(), Some(2_010_000_000));
    }

    #[test]
    fn fading_out_while_already_silent_reports_the_next_buffer() {
        let f = Fade::new(10);
        f.fade_in();
        f.fade_out();
        let mut d = bytes(&[0.3; 4]);
        f.process_f32_bytes(&mut d, 1, 1000, Some(5_000));
        assert_eq!(f.silent_from_ns(), Some(5_000));
    }

    /// Regression: after a fade-out, old buffers that still reach the output before the flush must stay silent
    /// (fading in at once replayed a blip of the old audio: a pop). The fade-in starts at the new segment.
    #[test]
    fn fade_in_after_flush_waits_for_the_segment() {
        let f = Fade::new(10);
        f.fade_out();
        let mut d = bytes(&[1.0; 20]);
        f.process_f32_bytes(&mut d, 1, 1000, Some(0));
        f.fade_in_after_flush();
        let mut old = bytes(&[0.9; 20]);
        f.process_f32_bytes(&mut old, 1, 1000, Some(20_000_000));
        assert!(floats(&old).iter().all(|v| *v == 0.0), "old stream stays silent");
        f.on_segment();
        let mut new = bytes(&[1.0; 20]);
        f.process_f32_bytes(&mut new, 1, 1000, Some(0));
        let out = floats(&new);
        assert!(out[0] < 0.05 && (out[19] - 1.0).abs() < 1e-6, "{out:?}");
        // A segment without a pending fade-in (gapless) changes nothing.
        f.on_segment();
        let mut more = bytes(&[0.5; 4]);
        f.process_f32_bytes(&mut more, 1, 1000, Some(20_000_000));
        assert_eq!(floats(&more), vec![0.5; 4]);
    }

    /// Regression (2026-12-16, measured): the sink dropped the start of the stream after a flush, ramp included,
    /// so resuming popped. After a flush the fade now holds silence, then ramps.
    #[test]
    fn fade_in_after_flush_holds_silence_first() {
        let f = Fade::new(10);
        f.set_hold_ms(5);
        let (to, hold) = f.held_seek(2_000_000_000);
        assert_eq!((to, hold), (1_995_000_000, 5_000_000), "seek back by the hold");
        f.fade_in_after_flush_held(hold);
        f.on_segment();
        let mut d = bytes(&[1.0; 30]);
        f.process_f32_bytes(&mut d, 1, 1000, Some(0));
        let out = floats(&d);
        assert!(out[..5].iter().all(|v| *v == 0.0), "held: {out:?}");
        assert!(out[5] < 0.05, "ramp starts low: {out:?}");
        assert!(out[5..].windows(2).all(|w| w[1] >= w[0]), "then rises: {out:?}");
        assert!((out[29] - 1.0).abs() < 1e-6);
        // Near the start the hold shrinks: it never covers music.
        assert_eq!(f.held_seek(2_000_000), (0, 2_000_000));
        // A track started from its beginning (plain flush) does not hold: its opening is never cut.
        f.fade_in_after_flush();
        f.on_segment();
        let mut d = bytes(&[1.0; 3]);
        f.process_f32_bytes(&mut d, 1, 1000, Some(0));
        assert!(floats(&d)[1] > 0.0, "no hold: {:?}", floats(&d));
        // A plain fade-in (resume without a flush) does not hold.
        f.fade_in();
        let mut d = bytes(&[1.0; 3]);
        f.process_f32_bytes(&mut d, 1, 1000, Some(0));
        assert!(floats(&d)[1] > 0.0);
    }

    #[test]
    fn shape_has_flat_ends() {
        assert_eq!(shape(0.0), 0.0);
        assert!((shape(1.0) - 1.0).abs() < 1e-6);
        assert!(shape(0.01) < 0.001);
        assert!(shape(0.99) > 0.999);
    }
}
