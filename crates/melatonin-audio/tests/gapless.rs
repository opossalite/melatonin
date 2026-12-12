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
