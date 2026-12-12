//! MP4 `ilst` atoms.
//!
//! Native ids: the four-character code as Latin-1 text (`©nam`, `aART`, `trkn`), or
//! `----:<mean>:<name>` for freeform atoms. `trkn`/`disk` are number pairs; flag and integer atoms
//! are typed (see `melatonin_core::tagedit::parse_value`). MP4 pictures (`covr`) have no type and
//! no description: they are all shown as front covers.

use std::borrow::Cow;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use lofty::mp4::{Atom, AtomData, AtomIdent, DataType, Ilst};
use lofty::picture::{MimeType, Picture, PictureType};
use melatonin_core::tagedit::{EditOp, StagedImage, parse_value, touches_pictures};
use melatonin_core::tagmodel::{NativeValue, TagBlock, TagKind};

use crate::pictures::{Pic, apply_picture_ops, sha256_hex};
use crate::{Result, TagEditError};

pub(super) const TRACK_LEVEL_REASON: &str =
    "its tags are stored per track (as some encoders do), which Melatonin cannot edit safely yet";

/// Whether any `moov.trak.udta.meta.ilst` holds atoms (see the module docs of `formats`).
pub(super) fn track_level_tags(file: &mut File) -> Result<bool> {
    let io = |e: std::io::Error| TagEditError::Read(e.to_string());
    let len = file.metadata().map_err(io)?.len();
    let mut path_found = false;
    walk(
        file,
        0,
        len,
        &[*b"moov", *b"trak", *b"udta", *b"meta", *b"ilst"],
        &mut |size| {
            path_found |= size > 8;
        },
    )
    .map_err(io)?;
    file.rewind().map_err(io)?;
    Ok(path_found)
}

/// Call `found(size)` for each atom at the end of `path`, below `[start, end)`.
fn walk(f: &mut File, start: u64, end: u64, path: &[[u8; 4]], found: &mut dyn FnMut(u64)) -> std::io::Result<()> {
    let Some((want, rest)) = path.split_first() else {
        return Ok(());
    };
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
            return Ok(()); // damaged: lofty reports it
        }
        if h[4..8] == want[..] {
            if rest.is_empty() {
                found(size);
            } else {
                // `meta` is a full box (4 bytes of version/flags) in ISO files.
                let skip = if want == b"meta" { 4 } else { 0 };
                walk(f, at + header + skip, at + size, rest, found)?;
            }
        }
        at += size;
    }
    Ok(())
}

pub(super) fn native_id(ident: &AtomIdent<'_>) -> String {
    match ident {
        AtomIdent::Fourcc(b) => b.iter().map(|&c| char::from(c)).collect(),
        AtomIdent::Freeform { mean, name } => format!("----:{mean}:{name}"),
    }
}

fn ident_of(id: &str) -> Result<AtomIdent<'static>> {
    if let Some(rest) = id.strip_prefix("----:") {
        let (mean, name) = rest.split_once(':').ok_or_else(|| TagEditError::Unsupported {
            what: format!("the MP4 freeform name \"{id}\" (expected ----:mean:name)"),
        })?;
        return Ok(AtomIdent::Freeform {
            mean: Cow::Owned(mean.to_owned()),
            name: Cow::Owned(name.to_owned()),
        });
    }
    let bytes: Vec<u8> = id.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(0)).collect();
    match <[u8; 4]>::try_from(bytes) {
        Ok(b) if !b.contains(&0) => Ok(AtomIdent::Fourcc(b)),
        _ => Err(TagEditError::Unsupported {
            what: format!("the MP4 atom name \"{id}\" (four Latin-1 characters)"),
        }),
    }
}

fn value(id: &str, d: &AtomData) -> (NativeValue, bool) {
    match d {
        AtomData::UTF8(s) | AtomData::UTF16(s) => (NativeValue::Text(s.clone()), true),
        AtomData::SignedInteger(i) => (NativeValue::Int(i64::from(*i)), true),
        AtomData::UnsignedInteger(u) => (NativeValue::Int(i64::from(*u)), true),
        AtomData::Bool(b) => (NativeValue::Bool(*b), true),
        AtomData::Unknown { data, .. } if (id == "trkn" || id == "disk") && data.len() >= 6 => {
            let n = u32::from(u16::from_be_bytes([data[2], data[3]]));
            let t = u32::from(u16::from_be_bytes([data[4], data[5]]));
            (
                NativeValue::Pair {
                    n,
                    total: (t > 0).then_some(t),
                },
                true,
            )
        }
        AtomData::Unknown { data, .. } => (
            NativeValue::Binary {
                len: data.len(),
                sha256: sha256_hex(data),
            },
            false,
        ),
        AtomData::Picture(p) => (
            NativeValue::Binary {
                len: p.data().len(),
                sha256: sha256_hex(p.data()),
            },
            false,
        ),
    }
}

pub(super) fn block(ilst: &Ilst) -> TagBlock {
    let mut b = TagBlock::new(TagKind::Mp4);
    for atom in ilst {
        let id = native_id(atom.ident());
        if id == "covr" {
            continue;
        }
        for d in atom.data() {
            let (v, editable) = value(&id, d);
            b.push_value(&id, v, editable);
        }
    }
    b.pictures = pics(ilst).iter().map(Pic::native).collect();
    b
}

pub(super) fn pics(ilst: &Ilst) -> Vec<Pic> {
    ilst.pictures()
        .map(|it| {
            it.map(|p| Pic {
                pic_type: 3,
                mime: p.mime_type().map(|m| m.as_str().to_owned()).unwrap_or_default(),
                description: String::new(),
                data: p.data().to_vec(),
            })
            .collect()
        })
        .unwrap_or_default()
}

fn data_of(id: &str, v: &str) -> Result<AtomData> {
    Ok(match parse_value(TagKind::Mp4, id, v)? {
        NativeValue::Text(s) => AtomData::UTF8(s),
        NativeValue::Pair { n, total } => {
            let n = u16::try_from(n).map_err(|_| TagEditError::Unsupported {
                what: format!("the number {n} in MP4 (at most 65535)"),
            })?;
            let t = u16::try_from(total.unwrap_or(0)).unwrap_or(u16::MAX);
            let mut data = vec![0, 0];
            data.extend(n.to_be_bytes());
            data.extend(t.to_be_bytes());
            if id == "trkn" {
                data.extend([0, 0]);
            }
            AtomData::Unknown {
                code: DataType::Reserved,
                data,
            }
        }
        NativeValue::Bool(b) => AtomData::Bool(b),
        NativeValue::Int(i) => AtomData::SignedInteger(i32::try_from(i).map_err(|_| TagEditError::Unsupported {
            what: format!("the number {i} in MP4"),
        })?),
        NativeValue::Binary { .. } => unreachable!("parse_value never returns binary"),
    })
}

pub(super) fn apply(ilst: Ilst, ops: &[EditOp], images: &dyn Fn(&StagedImage) -> Result<Vec<u8>>) -> Result<Ilst> {
    let mut atoms: Vec<Atom<'static>> = ilst.into_iter().collect();
    for op in ops {
        match op {
            EditOp::SetValues {
                block: TagKind::Mp4,
                id,
                values,
            } => {
                let at = atoms
                    .iter()
                    .position(|a| native_id(a.ident()) == *id)
                    .unwrap_or(atoms.len());
                atoms.retain(|a| native_id(a.ident()) != *id);
                if !values.is_empty() {
                    let data = values.iter().map(|v| data_of(id, v)).collect::<Result<Vec<_>>>()?;
                    let atom =
                        Atom::from_collection(ident_of(id)?, data).ok_or_else(|| TagEditError::Write(id.clone()))?;
                    atoms.insert(at.min(atoms.len()), atom);
                }
            }
            EditOp::RemoveId {
                block: TagKind::Mp4,
                id,
            } => atoms.retain(|a| native_id(a.ident()) != *id),
            _ => {}
        }
    }
    let mut out = Ilst::default();
    let rewrite_pictures = touches_pictures(ops, TagKind::Mp4);
    let mut list = Vec::new();
    if rewrite_pictures {
        list = atoms
            .iter()
            .filter(|a| native_id(a.ident()) == "covr")
            .flat_map(|a| a.data())
            .filter_map(|d| match d {
                AtomData::Picture(p) => Some(Pic {
                    pic_type: 3,
                    mime: p.mime_type().map(|m| m.as_str().to_owned()).unwrap_or_default(),
                    description: String::new(),
                    data: p.data().to_vec(),
                }),
                _ => None,
            })
            .collect();
        apply_picture_ops(&mut list, TagKind::Mp4, ops, images)?;
        atoms.retain(|a| native_id(a.ident()) != "covr");
    }
    for a in atoms {
        out.insert(a);
    }
    for p in list {
        let mime = match p.mime.as_str() {
            "image/png" => MimeType::Png,
            "image/jpeg" => MimeType::Jpeg,
            "image/bmp" => MimeType::Bmp,
            "image/gif" => MimeType::Gif,
            other => {
                return Err(TagEditError::Unsupported {
                    what: format!("a {other} picture in MP4 (only JPEG, PNG, BMP and GIF)"),
                });
            }
        };
        let pic = Picture::unchecked(p.data)
            .pic_type(PictureType::CoverFront)
            .mime_type(mime)
            .build();
        out.insert_picture(pic);
    }
    Ok(out)
}
