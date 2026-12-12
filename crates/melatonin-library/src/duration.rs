//! Accurate track length for MP3 (plan 10.1.11).
//!
//! lofty estimates the length of an MP3 without a VBR header as `size ÷ first frame's bitrate`,
//! which is badly wrong for variable-bitrate files, and it trusts any Xing/Info/VBRI header, even a
//! wrong or truncated one. This module reads the real length:
//!
//! 1. A valid Xing/Info/VBRI header gives the frame count, and the LAME tag the encoder delay and
//!    padding to subtract (the gapless length). A header is "valid" only if it agrees with the file:
//!    its byte count is close to the real audio size, or (without a byte count) its implied bitrate
//!    is plausible.
//! 2. Otherwise (no header, or one that disagrees with the file) every frame is walked and counted.
//!
//! Only Layer III is handled; anything else returns `None` and keeps lofty's value. Everything
//! here only reads files.

use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use melatonin_core::model::DurationSource;

/// The length of an MP3 and how it was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mp3Duration {
    pub ms: u64,
    pub source: DurationSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    mpeg1: bool,
    mono: bool,
    sample_rate: u32,
    samples: u32,
    len: usize,
}

const BITRATES_V1: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const BITRATES_V2: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// Parse a Layer III frame header. `None` for anything that is not one (or has no fixed size).
fn parse_header(h: [u8; 4]) -> Option<Frame> {
    if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (h[1] >> 3) & 3; // 0 = 2.5, 1 = reserved, 2 = MPEG-2, 3 = MPEG-1
    let layer = (h[1] >> 1) & 3; // 1 = Layer III
    if version == 1 || layer != 1 {
        return None;
    }
    let (bitrate_idx, rate_idx) = (usize::from(h[2] >> 4), usize::from((h[2] >> 2) & 3));
    if bitrate_idx == 0 || bitrate_idx == 15 || rate_idx == 3 {
        return None; // free-format or invalid
    }
    let mpeg1 = version == 3;
    let bitrate = if mpeg1 { BITRATES_V1 } else { BITRATES_V2 }[bitrate_idx] * 1000;
    let base_rate = [44_100, 48_000, 32_000][rate_idx];
    let sample_rate = match version {
        3 => base_rate,
        2 => base_rate / 2,
        _ => base_rate / 4,
    };
    let samples = if mpeg1 { 1152 } else { 576 };
    let padding = u32::from((h[2] >> 1) & 1);
    let len = (samples / 8 * bitrate / sample_rate + padding) as usize;
    Some(Frame {
        mpeg1,
        mono: h[3] >> 6 == 3,
        sample_rate,
        samples,
        len,
    })
}

/// What the first frame's header tells (Xing/Info or VBRI).
#[derive(Debug, Default, Clone, Copy)]
struct VbrHeader {
    frames: Option<u32>,
    bytes: Option<u32>,
    /// LAME encoder delay and end padding, in samples.
    delay_padding: Option<(u32, u32)>,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Look for a Xing/Info/VBRI header in the first frame (`frame` = its bytes, header included).
fn vbr_header(frame: &[u8], f: &Frame) -> Option<VbrHeader> {
    let xing_at = 4 + match (f.mpeg1, f.mono) {
        (true, false) => 32,
        (true, true) => 17,
        (false, false) => 17,
        (false, true) => 9,
    };
    if matches!(frame.get(xing_at..xing_at + 4), Some(b"Xing" | b"Info")) {
        let flags = be32(frame, xing_at + 4)?;
        let mut at = xing_at + 8;
        let mut h = VbrHeader::default();
        if flags & 1 != 0 {
            h.frames = be32(frame, at);
            at += 4;
        }
        if flags & 2 != 0 {
            h.bytes = be32(frame, at);
            at += 4;
        }
        if flags & 4 != 0 {
            at += 100;
        }
        if flags & 8 != 0 {
            at += 4;
        }
        // The LAME (or compatible) extension: 9 bytes of encoder name, then 12 bytes later the
        // 24-bit delay/padding field.
        if let Some(name) = frame.get(at..at + 9)
            && (name.starts_with(b"LAME") || name.starts_with(b"Lavf") || name.starts_with(b"Lavc"))
            && let Some(d) = frame.get(at + 21..at + 24)
        {
            let delay = (u32::from(d[0]) << 4) | (u32::from(d[1]) >> 4);
            let padding = (u32::from(d[1] & 0x0F) << 8) | u32::from(d[2]);
            h.delay_padding = Some((delay, padding));
        }
        return Some(h);
    }
    let vbri_at = 4 + 32;
    if frame.get(vbri_at..vbri_at + 4) == Some(b"VBRI") {
        return Some(VbrHeader {
            bytes: be32(frame, vbri_at + 10),
            frames: be32(frame, vbri_at + 14),
            delay_padding: None,
        });
    }
    None
}

/// Where the audio starts: after an ID3v2 tag if there is one.
fn id3v2_len(head: &[u8]) -> u64 {
    if head.len() >= 10 && &head[..3] == b"ID3" {
        let size = head[6..10].iter().fold(0u64, |a, b| (a << 7) | u64::from(b & 0x7F));
        let footer = if head[5] & 0x10 != 0 { 10 } else { 0 };
        10 + size + footer
    } else {
        0
    }
}

fn read_at<R: Read + Seek>(r: &mut R, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
    r.seek(SeekFrom::Start(pos))?;
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Position of the first real frame at or after `from`: a valid header followed by another one.
fn first_frame<R: Read + Seek>(r: &mut R, from: u64, len: u64) -> io::Result<Option<(u64, Frame)>> {
    let mut window = vec![0u8; 64 * 1024];
    let n = read_at(r, from, &mut window)?;
    for i in 0..n.saturating_sub(4) {
        let Some(f) = parse_header(window[i..i + 4].try_into().unwrap()) else {
            continue;
        };
        let pos = from + i as u64;
        let next = pos + f.len as u64;
        let mut nh = [0u8; 4];
        // The next frame must follow (or this was the last frame of the file).
        if next + 4 <= len && read_at(r, next, &mut nh)? == 4 {
            if parse_header(nh).is_none() {
                continue;
            }
        } else if next < len {
            continue;
        }
        return Ok(Some((pos, f)));
    }
    Ok(None)
}

/// Length of the MP3 file at `path`, or `None` if it is not (parseable) Layer III.
pub fn mp3_duration(path: &Path) -> Option<Mp3Duration> {
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    mp3_duration_from(&mut BufReader::with_capacity(64 * 1024, file), len)
        .ok()
        .flatten()
}

/// [`mp3_duration`] on any reader of `len` bytes (tested on synthetic streams).
pub fn mp3_duration_from<R: Read + Seek>(r: &mut R, len: u64) -> io::Result<Option<Mp3Duration>> {
    let mut head = [0u8; 10];
    let n = read_at(r, 0, &mut head)?;
    let start = id3v2_len(&head[..n]);
    let Some((pos, first)) = first_frame(r, start, len)? else {
        return Ok(None);
    };
    // A trailing ID3v1 tag is not audio.
    let mut end = len;
    let mut tag = [0u8; 3];
    if len >= 128 && read_at(r, len - 128, &mut tag)? == 3 && &tag == b"TAG" {
        end = len - 128;
    }
    let audio_len = end.saturating_sub(pos);

    let mut first_bytes = vec![0u8; first.len.clamp(4, 4096)];
    let got = read_at(r, pos, &mut first_bytes)?;
    first_bytes.truncate(got);
    let header = vbr_header(&first_bytes, &first);
    let to_ms = |samples: u64| samples * 1000 / u64::from(first.sample_rate);

    if let Some(h) = header
        && let Some(frames) = h.frames.filter(|f| *f > 0)
        && header_agrees_with_file(&h, frames, &first, audio_len)
    {
        let mut samples = u64::from(frames) * u64::from(first.samples);
        if let Some((delay, padding)) = h.delay_padding {
            samples = samples.saturating_sub(u64::from(delay) + u64::from(padding));
        }
        return Ok(Some(Mp3Duration {
            ms: to_ms(samples),
            source: DurationSource::Header,
        }));
    }

    // No usable header: count every frame. A Xing/Info/VBRI frame carries no audio.
    let mut frames = 0u64;
    let mut at = pos;
    let mut hdr = [0u8; 4];
    while at + 4 <= end {
        if read_at(r, at, &mut hdr)? < 4 {
            break;
        }
        let frame_len = match parse_header(hdr) {
            Some(f) if f.sample_rate == first.sample_rate => f.len,
            _ => {
                // Garbage or a tag: look for the next frame nearby, else stop.
                match resync(r, at, end, first.sample_rate)? {
                    Some(p) => {
                        at = p;
                        continue;
                    }
                    None => break,
                }
            }
        };
        if at + frame_len as u64 > end + 1 {
            break; // a truncated last frame is not counted
        }
        frames += 1;
        at += frame_len as u64;
    }
    if header.is_some() {
        frames = frames.saturating_sub(1);
    }
    if frames == 0 {
        return Ok(None);
    }
    Ok(Some(Mp3Duration {
        ms: to_ms(frames * u64::from(first.samples)),
        source: DurationSource::Scanned,
    }))
}

/// Next valid header within 4 KiB after `at`.
fn resync<R: Read + Seek>(r: &mut R, at: u64, end: u64, rate: u32) -> io::Result<Option<u64>> {
    let mut window = vec![0u8; 4096];
    let n = read_at(r, at + 1, &mut window)?;
    for i in 0..n.saturating_sub(4) {
        let pos = at + 1 + i as u64;
        if pos + 4 > end {
            break;
        }
        if let Some(f) = parse_header(window[i..i + 4].try_into().unwrap())
            && f.sample_rate == rate
        {
            return Ok(Some(pos));
        }
    }
    Ok(None)
}

/// Does the header's claim match the file? With a byte count it must be within 2 % (or 16 KiB) of
/// the real audio size; without one the bitrate it implies must be plausible (8–320 kbps).
fn header_agrees_with_file(h: &VbrHeader, frames: u32, f: &Frame, audio_len: u64) -> bool {
    if let Some(bytes) = h.bytes.filter(|b| *b > 0) {
        let tolerance = (audio_len / 50).max(16 * 1024);
        return u64::from(bytes).abs_diff(audio_len) <= tolerance;
    }
    let seconds = f64::from(frames) * f64::from(f.samples) / f64::from(f.sample_rate);
    let kbps = audio_len as f64 * 8.0 / seconds / 1000.0;
    (8.0..=320.0).contains(&kbps)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// MPEG-1 Layer III, 44.1 kHz, stereo; `idx` = bitrate index (9 = 128 kbps, 5 = 64 kbps).
    fn frame(idx: u8) -> Vec<u8> {
        let h = [0xFF, 0xFB, idx << 4, 0x00];
        let f = parse_header(h).unwrap();
        let mut v = h.to_vec();
        v.resize(f.len, 0);
        v
    }

    fn xing_frame(idx: u8, frames: u32, bytes: Option<u32>, delay_padding: Option<(u32, u32)>) -> Vec<u8> {
        let mut v = frame(idx);
        let at = 36;
        v[at..at + 4].copy_from_slice(b"Xing");
        let flags: u32 = 1 | if bytes.is_some() { 2 } else { 0 };
        v[at + 4..at + 8].copy_from_slice(&flags.to_be_bytes());
        v[at + 8..at + 12].copy_from_slice(&frames.to_be_bytes());
        let mut p = at + 12;
        if let Some(b) = bytes {
            v[p..p + 4].copy_from_slice(&b.to_be_bytes());
            p += 4;
        }
        if let Some((d, pad)) = delay_padding {
            v[p..p + 4].copy_from_slice(b"LAME");
            let o = p + 21;
            v[o] = (d >> 4) as u8;
            v[o + 1] = (((d & 0xF) << 4) | (pad >> 8)) as u8;
            v[o + 2] = (pad & 0xFF) as u8;
        }
        v
    }

    fn duration(bytes: Vec<u8>) -> Option<Mp3Duration> {
        let len = bytes.len() as u64;
        mp3_duration_from(&mut Cursor::new(bytes), len).unwrap()
    }

    fn ms(frames: u64) -> u64 {
        frames * 1152 * 1000 / 44_100
    }

    #[test]
    fn a_headerless_cbr_file_is_counted_frame_by_frame() {
        let data: Vec<u8> = (0..1000).flat_map(|_| frame(9)).collect();
        assert_eq!(
            duration(data),
            Some(Mp3Duration {
                ms: ms(1000),
                source: DurationSource::Scanned
            })
        );
    }

    /// Regression (the Audacious bug): without a header, a VBR file's length used to be size ÷ the first
    /// frame's bitrate.
    #[test]
    fn a_headerless_vbr_file_is_not_estimated_from_its_first_frame() {
        // Frames alternate between 128 and 64 kbps: the first frame's bitrate overstates the file.
        let data: Vec<u8> = (0..1000).flat_map(|i| frame(if i % 2 == 0 { 9 } else { 5 })).collect();
        let size = data.len() as f64;
        let estimate_ms = size * 8.0 / 128_000.0 * 1000.0;
        let d = duration(data).unwrap();
        assert_eq!(d.ms, ms(1000));
        assert!(
            (estimate_ms - d.ms as f64).abs() > 3000.0,
            "the estimate really is far off"
        );
    }

    #[test]
    fn a_valid_header_is_trusted_and_the_lame_delay_is_subtracted() {
        let audio: Vec<u8> = (0..999).flat_map(|_| frame(9)).collect();
        let first = xing_frame(9, 1000, None, Some((576, 1152)));
        let total = (first.len() + audio.len()) as u32;
        let first = xing_frame(9, 1000, Some(total), Some((576, 1152)));
        let data = [first, audio].concat();
        let d = duration(data).unwrap();
        assert_eq!(d.source, DurationSource::Header);
        assert_eq!(d.ms, (1000 * 1152 - 576 - 1152) * 1000 / 44_100);
    }

    #[test]
    fn a_header_that_claims_more_than_the_file_has_is_not_trusted() {
        // Truncated download: the header says 5000 frames and a matching size, the file has 1000.
        let audio: Vec<u8> = (0..1000).flat_map(|_| frame(9)).collect();
        let first = xing_frame(9, 5000, Some(5000 * 417), None);
        let d = duration([first, audio].concat()).unwrap();
        assert_eq!(d.source, DurationSource::Scanned);
        assert_eq!(d.ms, ms(1000), "the Xing frame itself carries no audio");
    }

    #[test]
    fn id3_tags_around_the_audio_are_skipped() {
        let mut data = b"ID3\x04\x00\x00\x00\x00\x01\x00".to_vec(); // 128-byte tag
        data.extend(vec![0u8; 128]);
        data.extend((0..200).flat_map(|_| frame(9)));
        let mut v1 = vec![0u8; 128];
        v1[..3].copy_from_slice(b"TAG");
        data.extend(v1);
        assert_eq!(duration(data).unwrap().ms, ms(200));
    }

    #[test]
    fn things_that_are_not_layer_three_are_left_alone() {
        assert_eq!(duration(vec![0u8; 5000]), None);
        assert_eq!(duration(b"RIFF....WAVE".to_vec()), None);
        // MPEG-1 Layer II header.
        assert_eq!(parse_header([0xFF, 0xFD, 0x90, 0x00]), None);
    }

    #[test]
    fn a_truncated_last_frame_is_not_counted() {
        let mut data: Vec<u8> = (0..100).flat_map(|_| frame(9)).collect();
        data.truncate(data.len() - 100);
        assert_eq!(duration(data).unwrap().ms, ms(99));
    }
}
