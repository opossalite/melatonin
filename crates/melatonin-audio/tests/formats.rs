//! The automatable part of the manual test matrix (plan 5.7): real files in every supported
//! format, encoded here with GStreamer's own encoders, play back to back through the engine
//! (gapless across sample rates 44.1, 48 and 96 kHz and bit depths 16/24) and report a
//! duration close to the real one. Formats whose encoder is not installed are skipped with a
//! note, so the test also runs on machines without gst-libav.
#![allow(clippy::disallowed_methods)] // test fixtures are written into a temporary folder

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use melatonin_audio::{Engine, EngineEvent, EngineSettings};
use melatonin_core::config::PlaybackConfig;

const SECS: f64 = 0.6;

struct Format {
    file: &'static str,
    /// Raw caps fed to the encoder chain.
    raw: &'static str,
    rate: u32,
    chain: &'static str,
    needs: &'static [&'static str],
}

const FORMATS: &[Format] = &[
    Format {
        file: "wav16.wav",
        raw: "S16LE",
        rate: 44100,
        chain: "wavenc",
        needs: &["wavenc"],
    },
    Format {
        file: "flac16.flac",
        raw: "S16LE",
        rate: 44100,
        chain: "flacenc",
        needs: &["flacenc"],
    },
    Format {
        file: "flac24-96.flac",
        raw: "S24LE",
        rate: 96000,
        chain: "flacenc",
        needs: &["flacenc"],
    },
    Format {
        file: "mp3-cbr.mp3",
        raw: "S16LE",
        rate: 44100,
        chain: "lamemp3enc target=bitrate cbr=true bitrate=192",
        needs: &["lamemp3enc"],
    },
    Format {
        file: "mp3-vbr.mp3",
        raw: "S16LE",
        rate: 48000,
        chain: "lamemp3enc target=quality quality=2 ! xingmux",
        needs: &["lamemp3enc", "xingmux"],
    },
    Format {
        file: "vorbis.ogg",
        raw: "F32LE",
        rate: 44100,
        chain: "vorbisenc ! oggmux",
        needs: &["vorbisenc", "oggmux"],
    },
    Format {
        file: "opus.opus",
        raw: "S16LE",
        rate: 48000,
        chain: "opusenc ! oggmux",
        needs: &["opusenc", "oggmux"],
    },
    Format {
        file: "wavpack.wv",
        raw: "S16LE",
        rate: 44100,
        chain: "wavpackenc",
        needs: &["wavpackenc"],
    },
    Format {
        file: "aac.m4a",
        raw: "F32LE",
        rate: 44100,
        chain: "avenc_aac ! mp4mux",
        needs: &["avenc_aac", "mp4mux"],
    },
    Format {
        file: "alac.m4a",
        raw: "S16LE",
        rate: 44100,
        chain: "avenc_alac ! mp4mux",
        needs: &["avenc_alac", "mp4mux"],
    },
];

fn encode(f: &Format, path: &Path) -> Result<(), String> {
    let buffers = (SECS * f64::from(f.rate) / 1024.0).ceil() as u32;
    let desc = format!(
        "audiotestsrc num-buffers={buffers} samplesperbuffer=1024 wave=sine freq=440 ! \
         audio/x-raw,format={},rate={},channels=2 ! {} ! filesink location=\"{}\"",
        f.raw,
        f.rate,
        f.chain,
        path.display()
    );
    let pipeline = gst::parse::launch(&desc).map_err(|e| e.to_string())?;
    pipeline.set_state(gst::State::Playing).map_err(|e| e.to_string())?;
    let bus = pipeline.bus().unwrap();
    let result = match bus.timed_pop_filtered(
        gst::ClockTime::from_seconds(20),
        &[gst::MessageType::Eos, gst::MessageType::Error],
    ) {
        Some(m) => match m.view() {
            gst::MessageView::Eos(_) => Ok(()),
            gst::MessageView::Error(e) => Err(e.error().to_string()),
            _ => unreachable!(),
        },
        None => Err("encoding timed out".into()),
    };
    let _ = pipeline.set_state(gst::State::Null);
    result
}

#[test]
fn every_format_plays_gaplessly_with_the_right_duration() {
    gst::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut files: Vec<PathBuf> = Vec::new();
    for f in FORMATS {
        if let Some(missing) = f.needs.iter().find(|e| gst::ElementFactory::find(e).is_none()) {
            eprintln!("skipped {}: GStreamer element `{missing}` is not installed", f.file);
            continue;
        }
        let path = dir.path().join(f.file);
        encode(f, &path).unwrap_or_else(|e| panic!("encoding {}: {e}", f.file));
        files.push(path);
    }
    assert!(files.len() >= 3, "too few encoders available: {files:?}");

    // Each neighbouring pair plays gaplessly (the second file is registered before the first
    // ends, as the player does), which covers every change of format, rate and bit depth.
    let mut durations: HashMap<PathBuf, u64> = HashMap::new();
    for pair in files.windows(2) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let engine = Engine::with_sink_override(
            EngineSettings::from(&PlaybackConfig::default()),
            "default",
            tx,
            Some("fakesink".into()),
        )
        .unwrap();
        engine.load(&pair[0], true, 0).unwrap();
        engine.set_next(Some(pair[1].clone()));
        let mut started: Vec<PathBuf> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            assert!(Instant::now() < deadline, "timeout; started = {started:?}");
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(EngineEvent::TrackStarted(p)) => {
                    if p == pair[1] {
                        engine.set_next(None); // do not loop back into it
                    }
                    started.push(p);
                }
                Ok(EngineEvent::DurationChanged(Some(d))) => {
                    if let Some(p) = started.last() {
                        durations.insert(p.clone(), d);
                    }
                }
                Ok(EngineEvent::EndOfStream) => break,
                Ok(EngineEvent::Error { path, message }) => panic!("engine error on {path:?}: {message}"),
                _ => {}
            }
        }
        assert_eq!(started, pair, "gapless from one file into the next");
    }
    for (p, d) in &durations {
        // Encoders pad a little (AAC/Opus priming, whole frames); a wrong rate would be far off.
        let off = (*d as f64 / 1000.0 - SECS).abs();
        assert!(off < 0.15, "{}: duration {d} ms", p.display());
    }
    eprintln!("durations checked for {} of {} files", durations.len(), files.len());
}
