//! End-to-end engine test against a clock-synced fakesink (no speakers needed):
//! two generated WAV files must play back to back, emitting TrackStarted for each,
//! then EndOfStream. The spectrum tap must receive samples.
#![allow(clippy::disallowed_methods)] // test fixtures

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use melatonin_audio::{Engine, EngineEvent, EngineSettings};
use melatonin_core::config::PlaybackConfig;

fn write_wav(path: &Path, freq: f32, secs: f32, rate: u32) {
    let frames = (secs * rate as f32) as u32;
    let mut data = Vec::with_capacity(frames as usize * 4);
    for i in 0..frames {
        let v = ((i as f32 / rate as f32 * freq * std::f32::consts::TAU).sin() * 12000.0) as i16;
        data.extend_from_slice(&v.to_le_bytes());
        data.extend_from_slice(&v.to_le_bytes());
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    std::fs::write(path, out).unwrap();
}

#[test]
fn gapless_transition_and_tap() {
    let dir = tempfile::tempdir().unwrap();
    let a: PathBuf = dir.path().join("a.wav");
    let b: PathBuf = dir.path().join("b.wav");
    write_wav(&a, 440.0, 1.0, 44100);
    write_wav(&b, 880.0, 1.0, 44100);

    let (tx, rx) = crossbeam_channel::unbounded();
    let engine = Engine::with_sink_override(
        EngineSettings::from(&PlaybackConfig::default()),
        "default",
        tx,
        Some("fakesink".into()),
    )
    .unwrap();
    engine.load(&a, true, 0).unwrap();
    engine.set_next(Some(b.clone()));

    let mut started = Vec::new();
    let mut tap_had_data = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "timeout; started = {started:?}");
        if let Some(t) = engine.audible_running_time() {
            tap_had_data |= engine.spectrum_tap().window(t, 1024).is_some();
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(EngineEvent::TrackStarted(p)) => started.push(p),
            Ok(EngineEvent::EndOfStream) => break,
            Ok(EngineEvent::Error { message, .. }) => panic!("engine error: {message}"),
            _ => {}
        }
    }
    assert_eq!(started, vec![a, b]);
    assert!(tap_had_data, "spectrum tap never received samples");
}

/// A stereo PCM WAV with `bits` per sample (16 or 24), a quiet sine.
fn write_wav_bits(path: &Path, freq: f32, secs: f32, rate: u32, bits: u16) {
    let frames = (secs * rate as f32) as u32;
    let bytes = (bits / 8) as usize;
    let mut data = Vec::with_capacity(frames as usize * 2 * bytes);
    for i in 0..frames {
        let v = (i as f32 / rate as f32 * freq * std::f32::consts::TAU).sin() * 0.3;
        let int = (v * (1i64 << (bits - 1)) as f32) as i32;
        for _ in 0..2 {
            data.extend_from_slice(&int.to_le_bytes()[..bytes]);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2 * bytes as u32).to_le_bytes());
    out.extend_from_slice(&(2 * bytes as u16).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    std::fs::write(path, out).unwrap();
}

/// A gapless change from a 24-bit file to a 16-bit one must not change the format the sink receives: a sink
/// that kept reading the old format played the new samples as noise (the "white noise on the left" report).
#[test]
fn gapless_between_bit_depths_keeps_one_output_format() {
    let dir = tempfile::tempdir().unwrap();
    let a: PathBuf = dir.path().join("a24.wav");
    let b: PathBuf = dir.path().join("b16.wav");
    write_wav_bits(&a, 440.0, 1.0, 44100, 24);
    write_wav_bits(&b, 880.0, 1.0, 44100, 16);

    let (tx, rx) = crossbeam_channel::unbounded();
    let engine = Engine::with_sink_override(
        EngineSettings::from(&PlaybackConfig::default()),
        "default",
        tx,
        Some("fakesink".into()),
    )
    .unwrap();
    engine.load(&a, true, 0).unwrap();
    engine.set_next(Some(b.clone()));

    let mut started = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "timeout; started = {started:?}");
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(EngineEvent::TrackStarted(p)) => started.push(p),
            Ok(EngineEvent::EndOfStream) => break,
            Ok(EngineEvent::Error { message, .. }) => panic!("engine error: {message}"),
            _ => {}
        }
    }
    assert_eq!(started, vec![a, b]);
    assert_eq!(
        engine.output_formats(),
        ["F32LE 44100 Hz 2 ch"],
        "the sink must see one format for both bit depths"
    );
}

/// Regression (user, 2026-12-13): pausing mid-waveform popped. Pause must fade what reaches the audio output down to
/// silence before stopping, return quickly, and resume from where the silence started (nothing skipped).
#[test]
fn pause_fades_out_and_resume_continues() {
    use gstreamer as gst;
    use gstreamer::prelude::*;
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let a: PathBuf = dir.path().join("a.wav");
    write_wav(&a, 440.0, 4.0, 44100);
    let (tx, _rx) = crossbeam_channel::unbounded();
    let engine = Engine::with_sink_override(
        EngineSettings::from(&PlaybackConfig::default()),
        "default",
        tx,
        Some("fakesink".into()),
    )
    .unwrap();
    // Peak of the first and last 32 samples and of the whole buffer, for each buffer the output receives
    // while `recording` is set. Added after the engine's fade probe, so it sees faded data.
    let recording = Arc::new(Mutex::new(false));
    let seen: Arc<Mutex<Vec<(f32, f32, f32)>>> = Arc::default();
    {
        let (recording, seen) = (recording.clone(), seen.clone());
        let pad = engine.audio_sink().unwrap().static_pad("sink").unwrap();
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if *recording.lock().unwrap()
                && let Some(gst::PadProbeData::Buffer(b)) = &info.data
                && let Ok(map) = b.map_readable()
            {
                let v: Vec<f32> = map
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_ne_bytes(*b).abs())
                    .collect();
                let peak = |s: &[f32]| s.iter().copied().fold(0.0, f32::max);
                seen.lock()
                    .unwrap()
                    .push((peak(&v[..32]), peak(&v[v.len() - 32..]), peak(&v)));
            }
            gst::PadProbeReturn::Ok
        });
    }
    engine.load(&a, true, 0).unwrap();
    let w0 = Instant::now();
    std::thread::sleep(Duration::from_millis(1000));
    // Regression: the position is the output's, not the spectrum appsink's (which ran ~1 s ahead).
    let pos = engine.position_ms().unwrap();
    let wall = w0.elapsed().as_millis() as u64;
    assert!(
        pos.abs_diff(wall) < 200,
        "position {pos} ms after {wall} ms of playback"
    );

    *recording.lock().unwrap() = true;
    let t0 = Instant::now();
    engine.pause();
    let took = t0.elapsed();
    *recording.lock().unwrap() = false;
    assert!(took < Duration::from_millis(400), "pause took {took:?}");
    let got = seen.lock().unwrap().clone();
    // First the buffer with the ramp (loud start, silent end), then only silence until the pause.
    let ramp = got
        .iter()
        .position(|b| b.0 > 0.2)
        .expect("a loud buffer before the fade");
    let tail = &got[ramp..];
    assert!(tail[0].1 < 1e-4, "the ramp buffer ends silent: {got:?}");
    assert!(tail[1..].iter().all(|b| b.2 < 1e-4), "silence after the ramp: {got:?}");
    let paused_at = engine.position_ms().unwrap();
    assert!((1000..1300).contains(&paused_at), "paused at {paused_at} ms");
    // The spectrum keeps its history across the pause's seek-back: it shows the pause moment, not nothing.
    let tap = engine.spectrum_tap();
    let spectrum_rms = || {
        let w = engine.audible_running_time().and_then(|t| tap.window(t, 1024))?;
        let c = &w.channels[0];
        Some((c.iter().map(|v| v * v).sum::<f32>() / c.len().max(1) as f32).sqrt())
    };
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        spectrum_rms().is_some_and(|r| r > 0.1),
        "spectrum while paused: {:?}",
        spectrum_rms()
    );

    let loud_after = |what: &str| {
        seen.lock().unwrap().clear();
        *recording.lock().unwrap() = true;
        std::thread::sleep(Duration::from_millis(300));
        *recording.lock().unwrap() = false;
        let got = seen.lock().unwrap().clone();
        assert!(got.iter().any(|b| b.2 > 0.2), "sound again after {what}: {got:?}");
    };
    engine.play();
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        spectrum_rms().is_some_and(|r| r > 0.1),
        "spectrum right after resume: {:?}",
        spectrum_rms()
    );
    loud_after("resume");
    let pos = engine.position_ms().unwrap();
    assert!(pos >= paused_at + 250, "resumed from {paused_at}, now {pos}");
    engine.seek(500);
    loud_after("a seek");
    engine.stop();
    engine.load(&a, true, 0).unwrap();
    loud_after("stop and start");
}
