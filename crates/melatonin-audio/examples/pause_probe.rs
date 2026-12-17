//! TEMPORARY measurement tool for docs/UI_FEEDBACK_2026-12-13.md A4 (delete once the default is chosen).
//!
//! Plays a 200 Hz tone through the real output (the default device, the same path as Melatonin), records what the
//! sound server sends to that device (`parec` on its monitor) and measures, for several output buffer sizes:
//! - how long `pause()` blocks the player (the old button lag) and when the output is really silent;
//! - how long until sound comes back after `play()`;
//! - the largest sample-to-sample jump around pause, resume, seek and stop (a pop; a clean 200 Hz tone stays
//!   below ~0.01, the target is below 0.05);
//! - glitches while the tone plays steadily (gaps or jumps = the buffer is too small).
//!
//! Run with nothing else playing and the volume down: `cargo run --release -p melatonin-audio --example pause_probe`
//! Optional: buffer sizes to try as arguments, e.g. `-- 200 80 50 30` (0 = the sink's default).

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use melatonin_audio::{Engine, EngineSettings};
use melatonin_core::config::PlaybackConfig;

const RATE: u32 = 48_000;
const FREQ: f32 = 200.0;
const AMP: f32 = 0.3;
/// Below this the output counts as silent.
const SILENT: f32 = 0.002;
/// A jump larger than this between two samples is a pop.
const POP: f32 = 0.05;
/// Length of the tone's opening volume ramp.
const RAMP_S: f32 = 2.0;

/// Everything the recorder got: mono samples, and for each chunk (index after its last sample, arrival time).
#[derive(Default)]
struct Recording {
    samples: Vec<f32>,
    stamps: Vec<(usize, Instant)>,
}

impl Recording {
    /// Index of the sample that was being output at `t` (arrival time of its chunk, minus what came after it).
    fn index_at(&self, t: Instant) -> usize {
        let Some(&(end, at)) = self.stamps.iter().find(|(_, at)| *at >= t) else {
            return self.samples.len();
        };
        let back = at.duration_since(t).as_secs_f64() * f64::from(RATE);
        end.saturating_sub(back as usize)
    }

    fn ms(n: usize) -> f64 {
        n as f64 * 1000.0 / f64::from(RATE)
    }

    /// From `from`, how many ms until `pred` holds for 10 ms in a row (None = never within `within_ms`).
    fn ms_until(&self, from: usize, within_ms: f64, pred: impl Fn(f32) -> bool) -> Option<f64> {
        let need = (RATE / 100) as usize;
        let end = (from + (within_ms / 1000.0 * f64::from(RATE)) as usize).min(self.samples.len());
        let mut run = 0;
        for (i, &x) in self.samples.iter().enumerate().take(end).skip(from) {
            if pred(x) {
                run += 1;
                if run == need {
                    return Some(Self::ms(i + 1 - need - from));
                }
            } else {
                run = 0;
            }
        }
        None
    }

    /// ms from `from` to the first sample louder than `level`.
    fn first_above(&self, from: usize, level: f32) -> Option<f64> {
        self.samples[from.min(self.samples.len())..]
            .iter()
            .position(|x| x.abs() > level)
            .map(Self::ms)
    }

    /// Where the largest jump in `from..to` is, and the samples around it.
    fn describe_jump(&self, from: usize, to: usize, mark: usize) -> String {
        let to = to.min(self.samples.len());
        let Some(i) = (from.max(1)..to).max_by(|&a, &b| {
            let ja = (self.samples[a] - self.samples[a - 1]).abs();
            let jb = (self.samples[b] - self.samples[b - 1]).abs();
            ja.total_cmp(&jb)
        }) else {
            return String::new();
        };
        let around: Vec<String> = self.samples[i.saturating_sub(6)..(i + 6).min(self.samples.len())]
            .iter()
            .map(|x| format!("{x:+.3}"))
            .collect();
        // Loudness just before and after (max |x| over 5 ms).
        let win = (RATE / 200) as usize;
        let level = |a: usize, b: usize| {
            self.samples[a..b.min(self.samples.len())]
                .iter()
                .fold(0.0f32, |m, x| m.max(x.abs()))
        };
        format!(
            "      jump at {:+.1} ms from the call; level 5 ms before {:.3}, after {:.3}; samples: {}",
            (i as f64 - mark as f64) * 1000.0 / f64::from(RATE),
            level(i.saturating_sub(win), i),
            level(i, i + win),
            around.join(" ")
        )
    }

    /// For a start: ms of the track's opening that never reached the output. Finds the first sound after `from`,
    /// reads the tone's loudness 30-35 ms later, and maps it back through the opening ramp.
    fn skipped_ms(&self, from: usize) -> Option<f64> {
        let first = from
            + self.samples[from.min(self.samples.len())..]
                .iter()
                .position(|x| x.abs() > SILENT)?;
        let a = first + (RATE as usize * 30 / 1000);
        let b = first + (RATE as usize * 35 / 1000);
        let level = self.samples[a.min(self.samples.len())..b.min(self.samples.len())]
            .iter()
            .fold(0.0f32, |m, x| m.max(x.abs()));
        // Track time at sample `a` = level / AMP * RAMP_S; minus the 30 ms since the first sound.
        Some(f64::from(level / AMP * RAMP_S) * 1000.0 - 30.0)
    }

    fn max_jump(&self, from: usize, to: usize) -> f32 {
        let to = to.min(self.samples.len());
        (from.max(1)..to)
            .map(|i| (self.samples[i] - self.samples[i - 1]).abs())
            .fold(0.0, f32::max)
    }

    /// Jumps and silent gaps while the tone should be playing steadily.
    fn glitches(&self, from: usize, to: usize) -> usize {
        let to = to.min(self.samples.len());
        let mut n = 0;
        let mut quiet = 0;
        for i in from.max(1)..to {
            if (self.samples[i] - self.samples[i - 1]).abs() > POP {
                n += 1;
            }
            // A 200 Hz tone crosses zero, but never stays near it for 2 ms.
            if self.samples[i].abs() < SILENT {
                quiet += 1;
                if quiet == (RATE / 500) as usize {
                    n += 1;
                }
            } else {
                quiet = 0;
            }
        }
        n
    }
}

fn tone_wav(secs: u32) -> tempfile::NamedTempFile {
    let frames = secs * RATE;
    let mut data = Vec::with_capacity(frames as usize * 4);
    for i in 0..frames {
        // The first RAMP_S seconds rise linearly from silence: the loudness where sound first appears says how much
        // of the track's start was skipped.
        let t = i as f32 / RATE as f32;
        let env = (t / RAMP_S).min(1.0);
        let v = ((t * FREQ * std::f32::consts::TAU).sin() * AMP * env * 32767.0) as i16;
        data.extend_from_slice(&v.to_le_bytes());
        data.extend_from_slice(&v.to_le_bytes());
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    let mut f = tempfile::Builder::new().suffix(".wav").tempfile().expect("temp file");
    f.write_all(&out).expect("write tone");
    f
}

fn default_sink() -> String {
    let out = Command::new("pactl").arg("get-default-sink").output().expect("pactl");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One timed action: what, when it was called, how long the call blocked.
struct Mark {
    what: &'static str,
    at: Instant,
    blocked: Duration,
}

fn timed(marks: &mut Vec<Mark>, what: &'static str, f: impl FnOnce()) {
    let at = Instant::now();
    f();
    marks.push(Mark {
        what,
        at,
        blocked: at.elapsed(),
    });
}

fn main() {
    let sizes: Vec<u32> = {
        let args: Vec<u32> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
        if args.is_empty() { vec![0, 100, 60, 40] } else { args }
    };
    let sink = default_sink();
    println!("Output: {sink}");
    println!("Recording its monitor. Keep the volume down; nothing else should be playing.\n");

    let rec = Arc::new(Mutex::new(Recording::default()));
    let mut parec = Command::new("parec")
        .args([
            "-d",
            &format!("{sink}.monitor"),
            "--format=float32le",
            &format!("--rate={RATE}"),
            "--channels=1",
            "--latency-msec=5",
            "--raw",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("parec (from pulseaudio-utils / pipewire-pulse)");
    {
        let mut out = parec.stdout.take().unwrap();
        let rec = rec.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 4096];
            let mut carry: Vec<u8> = Vec::new();
            while let Ok(n) = out.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let now = Instant::now();
                carry.extend_from_slice(&buf[..n]);
                let whole = carry.len() / 4 * 4;
                let mut r = rec.lock().unwrap();
                for c in carry[..whole].as_chunks::<4>().0 {
                    r.samples.push(f32::from_le_bytes(*c));
                }
                let end = r.samples.len();
                r.stamps.push((end, now));
                carry.drain(..whole);
            }
        });
    }
    std::thread::sleep(Duration::from_millis(500));

    let tone = tone_wav(60);
    let mut results = Vec::new();
    for &buffer_ms in &sizes {
        let label = if buffer_ms == 0 {
            "default (200)".to_string()
        } else {
            buffer_ms.to_string()
        };
        println!("Buffer {label} ms…");
        let mut settings = EngineSettings::from(&PlaybackConfig::default());
        settings.output_buffer_ms = buffer_ms;
        let (tx, _rx) = crossbeam_channel::unbounded();
        let engine = Engine::new(settings, "default", tx).expect("engine");
        engine.set_volume(1.0);
        let mut marks = Vec::new();
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        // In the app the engine (and its keep-awake stream) exists long before the first Play.
        wait(1500);

        timed(&mut marks, "start", || engine.load(tone.path(), true, 0).expect("load"));
        wait(1500);
        let steady_a = Instant::now();
        wait(1000);
        let steady_b = Instant::now();
        timed(&mut marks, "pause", || engine.pause());
        wait(1000);
        timed(&mut marks, "resume", || engine.play());
        wait(1000);
        timed(&mut marks, "seek", || engine.seek(20_000));
        wait(1000);
        timed(&mut marks, "pause", || engine.pause());
        wait(800);
        timed(&mut marks, "resume", || engine.play());
        wait(1000);
        // A long pause: PipeWire may suspend the idle device (5 s by default), and waking it can drop audio.
        timed(&mut marks, "pause", || engine.pause());
        wait(8000);
        timed(&mut marks, "resume", || engine.play());
        wait(1000);
        timed(&mut marks, "stop", || engine.stop());
        wait(800);
        timed(&mut marks, "start", || engine.load(tone.path(), true, 0).expect("load"));
        wait(1000);
        timed(&mut marks, "stop", || engine.stop());
        wait(800);
        drop(engine);
        wait(300);
        results.push((label, marks, steady_a, steady_b));
    }
    std::thread::sleep(Duration::from_millis(300));
    let _ = parec.kill();
    let _ = parec.wait();

    let r = rec.lock().unwrap();
    println!();
    println!(
        "{:<14} {:<7} {:>9} {:>11} {:>10} {:>9}",
        "buffer ms", "action", "blocked", "audible in", "max jump", "pop?"
    );
    let mut summary = Vec::new();
    for (label, marks, a, b) in &results {
        let glitches = r.glitches(r.index_at(*a), r.index_at(*b));
        let mut worst_pause: f64 = 0.0;
        let mut worst_jump: f32 = 0.0;
        for m in marks {
            let i = r.index_at(m.at);
            // When the change is heard: silence for pause/stop, sound for start/resume, n/a for seek.
            let audible = match m.what {
                "pause" | "stop" => r.ms_until(i, 1500.0, |x| x.abs() < SILENT),
                "start" | "resume" => r.first_above(i, AMP * 0.5),
                _ => None,
            };
            let jump = r.max_jump(i.saturating_sub((RATE / 20) as usize), i + RATE as usize / 2);
            if m.what == "pause" {
                worst_pause = worst_pause.max(audible.unwrap_or(f64::INFINITY));
            }
            worst_jump = worst_jump.max(jump);
            println!(
                "{:<14} {:<7} {:>7.0}ms {:>11} {:>10.3} {:>9}",
                label,
                m.what,
                m.blocked.as_secs_f64() * 1000.0,
                audible.map(|v| format!("{v:.0}ms")).unwrap_or_else(|| "-".into()),
                jump,
                if jump > POP { "POP" } else { "" }
            );
            if m.what == "start" {
                match r.skipped_ms(i) {
                    Some(ms) => println!("      track opening not heard: {ms:.0} ms"),
                    None => println!("      track opening not heard: (no sound found)"),
                }
            }
            if jump > 0.015 {
                println!(
                    "{}",
                    r.describe_jump(i.saturating_sub((RATE / 20) as usize), i + RATE as usize / 2, i)
                );
            }
        }
        summary.push((label.clone(), worst_pause, worst_jump, glitches));
        println!();
    }
    println!("Summary (target: pause silent within ~60 ms, no pops, no glitches)");
    for (label, pause, jump, glitches) in summary {
        println!(
            "  buffer {label:<14} pause silent after {:>5}  worst jump {jump:.3}{}  glitches while playing: {glitches}",
            if pause.is_finite() {
                format!("{pause:.0}ms")
            } else {
                "never".into()
            },
            if jump > POP { " (POP)" } else { "" },
        );
    }
    if r.samples.is_empty() {
        println!("\nThe recorder got nothing: is parec working? Try `parec -d {sink}.monitor | head -c 100 | xxd`.");
    }
}
