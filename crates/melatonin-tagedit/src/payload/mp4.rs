//! MP4 payload: the bytes of every sample of every track, located through the sample tables.
//! A tag write may move `mdat` (when `moov` comes first and grows) and then rewrites the chunk
//! offsets (`stco`/`co64`), so those two boxes are not part of the setup; every other `stbl` box
//! and `mdhd` is.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use sha2::{Digest, Sha256};

use super::{PResult, Payload, PayloadError, bad, hash_range, hex};

/// A box: type, start of its body, end.
#[derive(Debug, Clone, Copy)]
struct Bx {
    kind: [u8; 4],
    body: u64,
    end: u64,
}

fn children(f: &mut File, start: u64, end: u64) -> PResult<Vec<Bx>> {
    let mut out = Vec::new();
    let mut at = start;
    while at + 8 <= end {
        f.seek(SeekFrom::Start(at))?;
        let mut h = [0u8; 8];
        f.read_exact(&mut h)?;
        let mut size = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let mut header = 8;
        if size == 1 {
            let mut big = [0u8; 8];
            f.read_exact(&mut big)?;
            size = u64::from_be_bytes(big);
            header = 16;
        } else if size == 0 {
            size = end - at;
        }
        if size < header || at + size > end {
            return bad(format!("a damaged '{}' box", String::from_utf8_lossy(&h[4..8])));
        }
        out.push(Bx {
            kind: [h[4], h[5], h[6], h[7]],
            body: at + header,
            end: at + size,
        });
        at += size;
    }
    Ok(out)
}

fn find(list: &[Bx], kind: &[u8; 4]) -> Option<Bx> {
    list.iter().copied().find(|b| &b.kind == kind)
}

fn body(f: &mut File, b: Bx) -> PResult<Vec<u8>> {
    let len = usize::try_from(b.end - b.body).map_err(|_| PayloadError::Structure("a huge box".into()))?;
    if len > 256 << 20 {
        return bad("a sample table larger than 256 MiB");
    }
    let mut v = vec![0u8; len];
    f.seek(SeekFrom::Start(b.body))?;
    f.read_exact(&mut v)?;
    Ok(v)
}

fn u32_at(v: &[u8], at: usize) -> PResult<u32> {
    v.get(at..at + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(PayloadError::Structure("a short sample table".into()))
}

fn u64_at(v: &[u8], at: usize) -> PResult<u64> {
    v.get(at..at + 8)
        .map(|b| u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
        .ok_or(PayloadError::Structure("a short sample table".into()))
}

pub(super) fn payload(f: &mut File) -> PResult<Payload> {
    let len = f.metadata()?.len();
    let top = children(f, 0, len)?;
    let Some(moov) = find(&top, b"moov") else {
        return bad("no 'moov' box");
    };
    let mut audio = Sha256::new();
    let mut setup = Sha256::new();
    let mut audio_len = 0u64;
    let mut tracks = 0;
    for trak in children(f, moov.body, moov.end)?
        .into_iter()
        .filter(|b| &b.kind == b"trak")
    {
        let t = children(f, trak.body, trak.end)?;
        let Some(mdia) = find(&t, b"mdia") else { continue };
        let m = children(f, mdia.body, mdia.end)?;
        if let Some(mdhd) = find(&m, b"mdhd") {
            setup.update(body(f, mdhd)?);
        }
        let Some(minf) = find(&m, b"minf") else { continue };
        let mi = children(f, minf.body, minf.end)?;
        let Some(stbl) = find(&mi, b"stbl") else { continue };
        let st = children(f, stbl.body, stbl.end)?;
        for b in &st {
            if &b.kind != b"stco" && &b.kind != b"co64" {
                setup.update(b.kind);
                setup.update(body(f, *b)?);
            }
        }
        tracks += 1;
        audio_len += track_samples(f, &st, &mut audio)?;
    }
    if tracks == 0 {
        return bad("no tracks with sample tables");
    }
    Ok(Payload {
        audio: hex(audio),
        audio_len,
        setup: hex(setup),
    })
}

/// Hash the samples of one track, chunk by chunk.
fn track_samples(f: &mut File, stbl: &[Bx], h: &mut Sha256) -> PResult<u64> {
    let (Some(stsz), Some(stsc)) = (find(stbl, b"stsz"), find(stbl, b"stsc")) else {
        return bad("a track without 'stsz'/'stsc'");
    };
    let stsz = body(f, stsz)?;
    let stsc = body(f, stsc)?;
    let offsets: Vec<u64> = if let Some(b) = find(stbl, b"stco") {
        let v = body(f, b)?;
        (0..u32_at(&v, 4)? as usize)
            .map(|i| u32_at(&v, 8 + 4 * i).map(u64::from))
            .collect::<PResult<_>>()?
    } else if let Some(b) = find(stbl, b"co64") {
        let v = body(f, b)?;
        (0..u32_at(&v, 4)? as usize)
            .map(|i| u64_at(&v, 8 + 8 * i))
            .collect::<PResult<_>>()?
    } else {
        return bad("a track without chunk offsets");
    };
    let fixed = u32_at(&stsz, 4)?;
    let count = u32_at(&stsz, 8)? as usize;
    let size_of = |i: usize| -> PResult<u64> {
        if fixed != 0 {
            Ok(u64::from(fixed))
        } else {
            u32_at(&stsz, 12 + 4 * i).map(u64::from)
        }
    };
    // stsc: (first_chunk (1-based), samples_per_chunk, description index)
    let entries = u32_at(&stsc, 4)? as usize;
    let mut runs = Vec::with_capacity(entries);
    for i in 0..entries {
        runs.push((
            u32_at(&stsc, 8 + 12 * i)? as usize,
            u32_at(&stsc, 12 + 12 * i)? as usize,
        ));
    }
    let mut sample = 0usize;
    let mut total = 0u64;
    for (chunk, &offset) in offsets.iter().enumerate() {
        let per_chunk = runs
            .iter()
            .rev()
            .find(|(first, _)| *first <= chunk + 1)
            .map_or(0, |(_, n)| *n);
        // The samples of a chunk are contiguous.
        let mut chunk_len = 0;
        for _ in 0..per_chunk {
            if sample >= count {
                break;
            }
            chunk_len += size_of(sample)?;
            sample += 1;
        }
        hash_range(f, offset, offset + chunk_len, h)?;
        total += chunk_len;
    }
    if sample != count {
        return bad(format!("the sample tables list {count} samples but locate {sample}"));
    }
    Ok(total)
}
