//! Audio verification (TAGGING_PLAN T2.2, T2.3).
//!
//! - [`embedded_check`]: a file's own checksum. FLAC stores the MD5 of its decoded samples in
//!   STREAMINFO; it is checked by decoding. Other formats have no whole-file checksum here
//!   (`NotApplicable`). WavPack's MD5 block is a TODO (T2.3).
//! - [`decoded_digest`] / [`compare_decoded`]: decode two files with the same GStreamer decoder,
//!   without conversion, and compare the samples. Used when the payload bytes changed in a way
//!   the payload extractor cannot rule harmless, and by `verify_model::verdict` when there is no
//!   embedded checksum.
//!
//! All functions block: call them from a worker thread, never the UI thread.
//!
//! STATUS: FLAC MD5 and decoded comparison done. WavPack MD5, cancellation and low-priority
//! scheduling belong to the verifier service (T2.5).

use std::path::Path;

use gstreamer as gst;
use gstreamer::prelude::*;
use md5::{Digest as _, Md5};
use melatonin_core::tagmodel::AudioFormat;
use melatonin_core::verify_model::EmbeddedCheck;
use sha2::Sha256;

use crate::{Result, TagEditError};

/// The decoded audio of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    /// The negotiated raw caps (format, rate, channels, layout).
    pub caps: String,
    /// SHA-256 (hex) of every decoded sample byte.
    pub sha256: String,
    pub bytes: u64,
}

/// Decode `path` and hand every buffer to `each(caps, bytes)`.
fn decode(path: &Path, mut each: impl FnMut(&gst::CapsRef, &[u8])) -> Result<()> {
    let err = |e: &dyn std::fmt::Display| TagEditError::Decode(e.to_string());
    gst::init().map_err(|e| err(&e))?;
    let pipeline = gst::Pipeline::new();
    let src = gst::ElementFactory::make("filesrc")
        .property("location", path.to_string_lossy().as_ref())
        .build()
        .map_err(|e| err(&e))?;
    let decodebin = gst::ElementFactory::make("decodebin").build().map_err(|e| err(&e))?;
    let sink = gstreamer_app::AppSink::builder()
        .caps(&gst::Caps::builder("audio/x-raw").build())
        .sync(false)
        .max_buffers(64)
        .build();
    pipeline
        .add_many([&src, &decodebin, sink.upcast_ref()])
        .map_err(|e| err(&e))?;
    src.link(&decodebin).map_err(|e| err(&e))?;
    let sink_pad = sink
        .static_pad("sink")
        .ok_or_else(|| TagEditError::Decode("no sink pad".into()))?;
    decodebin.connect_pad_added(move |_, pad| {
        let is_audio = pad
            .current_caps()
            .and_then(|c| c.structure(0).map(|s| s.name().starts_with("audio/")))
            .unwrap_or(false);
        if is_audio && !sink_pad.is_linked() {
            let _ = pad.link(&sink_pad);
        }
    });

    struct Stop(gst::Pipeline);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.set_state(gst::State::Null);
        }
    }
    let _stop = Stop(pipeline.clone());
    pipeline.set_state(gst::State::Playing).map_err(|e| err(&e))?;
    let bus = pipeline.bus().ok_or_else(|| TagEditError::Decode("no bus".into()))?;
    loop {
        if let Some(msg) = bus.pop_filtered(&[gst::MessageType::Error])
            && let gst::MessageView::Error(e) = msg.view()
        {
            return Err(TagEditError::Decode(e.error().to_string()));
        }
        let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(500)) else {
            if sink.is_eos() {
                return Ok(());
            }
            continue;
        };
        let (Some(caps), Some(buffer)) = (sample.caps(), sample.buffer()) else {
            continue;
        };
        let map = buffer.map_readable().map_err(|e| err(&e))?;
        each(caps, map.as_slice());
    }
}

/// Decode `path` without conversion and hash the samples.
pub fn decoded_digest(path: &Path) -> Result<Decoded> {
    let mut h = Sha256::new();
    let mut caps = String::new();
    let mut bytes = 0u64;
    decode(path, |c, data| {
        if caps.is_empty() {
            caps = c.to_string();
        }
        sha2::Digest::update(&mut h, data);
        bytes += data.len() as u64;
    })?;
    if bytes == 0 {
        return Err(TagEditError::Decode("no audio was decoded".into()));
    }
    Ok(Decoded {
        caps,
        sha256: crate::payload::hex(h),
        bytes,
    })
}

/// Whether two files decode to the same samples.
pub fn compare_decoded(a: &Path, b: &Path) -> Result<bool> {
    Ok(decoded_digest(a)? == decoded_digest(b)?)
}

/// The file's own checksum, checked.
pub fn embedded_check(path: &Path, format: AudioFormat) -> EmbeddedCheck {
    match format {
        AudioFormat::Flac => flac_md5(path).unwrap_or_else(|e| EmbeddedCheck::Unreadable(e.to_string())),
        _ => EmbeddedCheck::NotApplicable,
    }
}

/// STREAMINFO: (bits per sample, MD5).
fn flac_streaminfo(path: &Path) -> Result<(u32, [u8; 16])> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).map_err(crate::io_err(path))?;
    let mut head = [0u8; 10];
    f.read_exact(&mut head).map_err(crate::io_err(path))?;
    let mut at = 0u64;
    if &head[..3] == b"ID3" {
        let size = head[6..10].iter().fold(0u64, |n, b| (n << 7) | u64::from(b & 0x7F));
        at = 10 + size + if head[5] & 0x10 != 0 { 10 } else { 0 };
    }
    let mut buf = [0u8; 4 + 4 + 34];
    f.seek(SeekFrom::Start(at)).map_err(crate::io_err(path))?;
    f.read_exact(&mut buf).map_err(crate::io_err(path))?;
    if &buf[..4] != b"fLaC" || buf[4] & 0x7F != 0 {
        return Err(TagEditError::Read("no FLAC STREAMINFO".into()));
    }
    let si = &buf[8..];
    let bps = u32::from(((si[12] & 0x01) << 4) | (si[13] >> 4)) + 1;
    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&si[18..34]);
    Ok((bps, md5))
}

/// FLAC's MD5 is over the samples, interleaved, little-endian, in `ceil(bps / 8)` bytes each.
fn flac_md5(path: &Path) -> Result<EmbeddedCheck> {
    let (bps, expected) = flac_streaminfo(path)?;
    if expected == [0; 16] {
        return Ok(EmbeddedCheck::Missing);
    }
    let width = bps.div_ceil(8) as usize;
    let mut md5 = Md5::new();
    let mut bad_caps = None;
    decode(path, |caps, data| {
        let format = caps
            .structure(0)
            .and_then(|s| s.get::<String>("format").ok())
            .unwrap_or_default();
        let container = match format.as_str() {
            "S8" | "U8" => 1,
            "S16LE" => 2,
            "S24LE" => 3,
            "S24_32LE" | "S32LE" => 4,
            other => {
                bad_caps.get_or_insert_with(|| other.to_owned());
                return;
            }
        };
        if container == width {
            md5.update(data);
        } else {
            for s in data.chunks_exact(container) {
                md5.update(&s[..width.min(container)]);
            }
        }
    })?;
    if let Some(f) = bad_caps {
        return Err(TagEditError::Decode(format!("unexpected decoded format {f}")));
    }
    Ok(if md5.finalize().as_slice() == expected {
        EmbeddedCheck::Pass
    } else {
        EmbeddedCheck::Fail
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)] // test fixtures in temporary folders
    use melatonin_testkit::Encoded;

    use super::*;

    #[test]
    fn a_flac_from_flacenc_passes_its_md5_and_a_damaged_one_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.flac");
        if !Encoded::Flac.write(&path, 2.0, &[]).unwrap() {
            eprintln!("skipped: no flacenc");
            return;
        }
        assert_eq!(embedded_check(&path, AudioFormat::Flac), EmbeddedCheck::Pass);

        // Corrupt the MD5 itself (the audio still decodes): the check must fail.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[8 + 18] ^= 0xFF;
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(embedded_check(&path, AudioFormat::Flac), EmbeddedCheck::Fail);

        // No MD5 recorded.
        bytes[8 + 18..8 + 34].fill(0);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(embedded_check(&path, AudioFormat::Flac), EmbeddedCheck::Missing);
    }

    #[test]
    fn decoded_comparison_sees_tags_as_equal_and_other_audio_as_different() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.ogg");
        let b = dir.path().join("b.ogg");
        let c = dir.path().join("c.ogg");
        if !Encoded::Vorbis.write(&a, 1.0, &[("title", "one")]).unwrap() {
            eprintln!("skipped: no vorbisenc");
            return;
        }
        Encoded::Vorbis.write(&b, 1.0, &[("title", "two")]).unwrap();
        Encoded::Vorbis.write(&c, 1.5, &[("title", "one")]).unwrap();
        assert!(compare_decoded(&a, &b).unwrap());
        assert!(!compare_decoded(&a, &c).unwrap());
    }
}
