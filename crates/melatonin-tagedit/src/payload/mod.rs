//! Audio payload extraction (TAGGING_PLAN T2.1): the bytes of a file that are audio, as opposed
//! to tags. A tag write must leave them byte-identical; the save pipeline compares the payload of
//! the original and the written temp copy (TAGGING_SPEC §8.1), and the verifier stores a payload
//! digest as a baseline to notice later changes.
//!
//! | Format  | Audio                                            | `setup` (must also match)          |
//! |---------|--------------------------------------------------|------------------------------------|
//! | FLAC    | everything after the last metadata block          | STREAMINFO body                    |
//! | MP3     | after leading ID3v2 tags, before APE/Lyrics3/ID3v1 | —                                  |
//! | WavPack | every `wvpk` block                               | —                                  |
//! | Ogg     | every packet after the 3 (Vorbis) / 2 (Opus) headers | the non-comment headers, granules, serials |
//! | MP4     | every sample (via `stsz`/`stsc`/`stco`)            | `stbl` minus the chunk offsets, `mdhd` |
//!
//! STATUS: all six formats. Hashes are SHA-256, streamed (files are not loaded whole, except Ogg
//! packets, which are read page by page).

mod mp4;

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use melatonin_core::tagmodel::AudioFormat;
use sha2::{Digest, Sha256};

use crate::{Result, TagEditError, io_err};

/// The audio of a file, as digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    /// SHA-256 (hex) of the audio bytes.
    pub audio: String,
    /// Number of audio bytes.
    pub audio_len: u64,
    /// SHA-256 (hex) of the codec set-up and framing that must not change either.
    pub setup: String,
}

/// The result of comparing two payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadCheck {
    Same,
    /// What differs, in plain words.
    Differs(String),
}

/// Extract the payload of `path`.
pub fn extract(path: &Path, format: AudioFormat) -> Result<Payload> {
    let mut f = File::open(path).map_err(io_err(path))?;
    extract_from(&mut f, format).map_err(|e| match e {
        PayloadError::Io(source) => TagEditError::Io {
            path: path.to_owned(),
            source,
        },
        PayloadError::Structure(why) => TagEditError::Read(format!("{}: {why}", path.display())),
    })
}

/// Compare the payloads of two files of the same format.
pub fn compare(original: &Path, written: &Path, format: AudioFormat) -> Result<PayloadCheck> {
    let a = extract(original, format)?;
    let b = extract(written, format)?;
    Ok(if a.audio_len != b.audio_len {
        PayloadCheck::Differs(format!(
            "the audio is {} bytes, it was {} bytes",
            b.audio_len, a.audio_len
        ))
    } else if a.audio != b.audio {
        PayloadCheck::Differs("the audio bytes changed".into())
    } else if a.setup != b.setup {
        PayloadCheck::Differs("the codec set-up or framing changed".into())
    } else {
        PayloadCheck::Same
    })
}

#[derive(Debug)]
pub(crate) enum PayloadError {
    Io(std::io::Error),
    Structure(String),
}

impl From<std::io::Error> for PayloadError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub(crate) type PResult<T> = std::result::Result<T, PayloadError>;

pub(crate) fn bad<T>(why: impl Into<String>) -> PResult<T> {
    Err(PayloadError::Structure(why.into()))
}

pub(crate) fn hex(h: Sha256) -> String {
    use std::fmt::Write;
    h.finalize().iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Feed `[start, end)` of `f` into `h`.
pub(crate) fn hash_range(f: &mut File, start: u64, end: u64, h: &mut Sha256) -> PResult<()> {
    f.seek(SeekFrom::Start(start))?;
    let mut left = end.saturating_sub(start);
    let mut buf = vec![0u8; 1 << 16];
    while left > 0 {
        let n = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
        f.read_exact(&mut buf[..n])?;
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(())
}

fn read_at<const N: usize>(f: &mut File, at: u64) -> PResult<[u8; N]> {
    let mut b = [0u8; N];
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(&mut b)?;
    Ok(b)
}

pub(crate) fn extract_from(f: &mut File, format: AudioFormat) -> PResult<Payload> {
    match format {
        AudioFormat::Flac => flac(f),
        AudioFormat::Mp3 => mp3(f),
        AudioFormat::WavPack => wavpack(f),
        AudioFormat::OggVorbis => ogg(f, 3),
        AudioFormat::Opus => ogg(f, 2),
        AudioFormat::Mp4 => mp4::payload(f),
    }
}

fn range_payload(f: &mut File, start: u64, end: u64, setup: Sha256) -> PResult<Payload> {
    let mut h = Sha256::new();
    hash_range(f, start, end, &mut h)?;
    Ok(Payload {
        audio: hex(h),
        audio_len: end - start,
        setup: hex(setup),
    })
}

fn flac(f: &mut File) -> PResult<Payload> {
    let len = f.metadata()?.len();
    let mut at = 0;
    // A leading ID3v2 tag is tolerated (and skipped), as decoders do.
    if read_at::<3>(f, 0)? == *b"ID3" {
        at = id3v2_len(&read_at::<10>(f, 0)?);
    }
    if read_at::<4>(f, at)? != *b"fLaC" {
        return bad("no FLAC signature");
    }
    at += 4;
    let mut setup = Sha256::new();
    loop {
        let h = read_at::<4>(f, at)?;
        let size = u64::from(u32::from_be_bytes([0, h[1], h[2], h[3]]));
        if h[0] & 0x7F == 0 {
            hash_range(f, at + 4, at + 4 + size, &mut setup)?; // STREAMINFO
        }
        at += 4 + size;
        if at > len {
            return bad("a metadata block runs past the end of the file");
        }
        if h[0] & 0x80 != 0 {
            break;
        }
    }
    range_payload(f, at, len, setup)
}

/// The length of the ID3v2 tag whose 10-byte header is `h` (header and footer included).
fn id3v2_len(h: &[u8; 10]) -> u64 {
    let size = h[6..10].iter().fold(0u64, |n, b| (n << 7) | u64::from(b & 0x7F));
    let footer = if h[5] & 0x10 != 0 { 10 } else { 0 };
    10 + size + footer
}

/// MP3: the frames between the leading ID3v2 tag(s) and the trailing APE / Lyrics3 / ID3v1 tags.
fn mp3(f: &mut File) -> PResult<Payload> {
    let len = f.metadata()?.len();
    let mut start = 0;
    while start + 10 <= len && read_at::<3>(f, start)? == *b"ID3" {
        start += id3v2_len(&read_at::<10>(f, start)?);
    }
    let mut end = len;
    loop {
        let before = end;
        if end >= start + 128 && read_at::<3>(f, end - 128)? == *b"TAG" {
            end -= 128;
        }
        if end >= start + 32 && read_at::<8>(f, end - 32)? == *b"APETAGEX" {
            let footer = read_at::<32>(f, end - 32)?;
            let size = u64::from(u32::from_le_bytes([footer[12], footer[13], footer[14], footer[15]]));
            let flags = u32::from_le_bytes([footer[20], footer[21], footer[22], footer[23]]);
            let header = if flags & 0x8000_0000 != 0 { 32 } else { 0 };
            end = end
                .checked_sub(size + header)
                .filter(|e| *e >= start)
                .ok_or(PayloadError::Structure("the APE tag is larger than the file".into()))?;
        }
        if end >= start + 15 && read_at::<9>(f, end - 9)? == *b"LYRICS200" {
            let digits = read_at::<6>(f, end - 15)?;
            let size: u64 = std::str::from_utf8(&digits)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or(PayloadError::Structure("a damaged Lyrics3 tag".into()))?;
            end = end
                .checked_sub(15 + size)
                .filter(|e| *e >= start)
                .ok_or(PayloadError::Structure(
                    "the Lyrics3 tag is larger than the file".into(),
                ))?;
        }
        if end == before {
            break;
        }
    }
    range_payload(f, start, end, Sha256::new())
}

/// WavPack: every `wvpk` block, in order. Tags (APEv2, ID3v1) follow the last block.
fn wavpack(f: &mut File) -> PResult<Payload> {
    let len = f.metadata()?.len();
    let mut at = 0;
    let mut h = Sha256::new();
    let mut audio_len = 0;
    while at + 8 <= len {
        let head = read_at::<8>(f, at)?;
        if head[..4] != *b"wvpk" {
            break;
        }
        let size = 8 + u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
        if at + size > len {
            return bad("a WavPack block runs past the end of the file");
        }
        hash_range(f, at, at + size, &mut h)?;
        audio_len += size;
        at += size;
    }
    if audio_len == 0 {
        return bad("no WavPack blocks");
    }
    Ok(Payload {
        audio: hex(h),
        audio_len,
        setup: hex(Sha256::new()),
    })
}

/// Ogg: the packets after the `headers` header packets. Granule positions and stream serials
/// of the audio pages are part of the setup (page sequence numbers and CRCs may change when the
/// comment header grows, so they are not).
fn ogg(f: &mut File, headers: usize) -> PResult<Payload> {
    f.rewind()?;
    let mut r = BufReader::new(&mut *f);
    let packets = ogg_pager::Packets::read(&mut r).map_err(|e| PayloadError::Structure(e.to_string()))?;
    if packets.len() < headers {
        return bad("missing Ogg header packets");
    }
    let mut audio = Sha256::new();
    let mut audio_len = 0u64;
    let mut setup = Sha256::new();
    // Every header packet except the comment header (packet 1): identification, and for Vorbis
    // the setup header (codebooks).
    for i in (0..headers).filter(|i| *i != 1) {
        setup.update(packets.get(i).unwrap_or_default());
    }
    for (i, p) in packets.iter().enumerate().skip(headers) {
        audio.update((i as u64).to_le_bytes());
        audio.update((p.len() as u64).to_le_bytes());
        audio.update(p);
        audio_len += p.len() as u64;
    }
    drop(r);
    let len = f.metadata()?.len();
    f.rewind()?;
    let mut r = BufReader::new(&mut *f);
    while r.stream_position()? < len {
        let page = ogg_pager::Page::read(&mut r).map_err(|e| PayloadError::Structure(e.to_string()))?;
        let h = page.header();
        if h.abgp != 0 {
            setup.update(h.abgp.to_le_bytes());
            setup.update(h.stream_serial.to_le_bytes());
        }
    }
    Ok(Payload {
        audio: hex(audio),
        audio_len,
        setup: hex(setup),
    })
}

#[cfg(test)]
mod tests;
