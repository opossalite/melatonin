//! ID3v2 (and read-only ID3v1).
//!
//! Native ids: the frame id, plus the part that makes a frame unique where several may exist:
//! `TXXX:<description>`, `COMM:<lang>:<description>`, `USLT:<lang>:<description>`,
//! `WXXX:<description>`, `POPM:<email>`. Frames the editor cannot represent as text (PRIV, UFID,
//! GEOB, chapters, binary, …) become read-only entries whose value is a hash of the frame, so they
//! can be shown and checked for preservation.

use std::borrow::Cow;

use lofty::TextEncoding;
use lofty::id3::v1::Id3v1Tag;
use lofty::id3::v2::{
    AttachedPictureFrame, CommentFrame, ExtendedTextFrame, ExtendedUrlFrame, Frame, FrameId, Id3v2Tag, Id3v2Version,
    TextInformationFrame, TimestampFrame, UnsynchronizedTextFrame, UrlLinkFrame,
};
use lofty::tag::items::Timestamp;
use melatonin_core::tagedit::{EditOp, StagedImage, touches_pictures};
use melatonin_core::tagmodel::{NativeValue, TagBlock, TagKind};

use super::vorbis::{from_lofty, to_lofty};
use crate::pictures::{Pic, apply_picture_ops, sha256_hex};
use crate::{Result, TagEditError};

/// Frames lofty parses as timestamps.
const TIMESTAMP_FRAMES: [&str; 5] = ["TDEN", "TDOR", "TDRC", "TDRL", "TDTG"];

fn lang(l: &[u8; 3]) -> String {
    String::from_utf8_lossy(l).into_owned()
}

/// The native id of a frame (see the module docs).
pub(super) fn native_id(f: &Frame<'_>) -> String {
    match f {
        Frame::UserText(t) => format!("TXXX:{}", t.description),
        Frame::Comment(c) => format!("COMM:{}:{}", lang(&c.language), c.description),
        Frame::UnsynchronizedText(u) => format!("USLT:{}:{}", lang(&u.language), u.description),
        Frame::UserUrl(u) => format!("WXXX:{}", u.description),
        Frame::Popularimeter(p) => format!("POPM:{}", p.email),
        other => other.id_str().to_owned(),
    }
}

/// The values of a frame, and whether the editor can edit them.
fn values(f: &Frame<'_>) -> (Vec<NativeValue>, bool) {
    let text = |s: &str| NativeValue::Text(s.to_owned());
    let split = |s: &str| s.split('\0').map(text).collect::<Vec<_>>();
    match f {
        Frame::Text(t) => (split(&t.value), true),
        Frame::UserText(t) => (split(&t.content), true),
        Frame::Comment(c) => (vec![text(&c.content)], true),
        Frame::UnsynchronizedText(u) => (vec![text(&u.content)], true),
        Frame::Url(u) => (vec![text(u.url())], true),
        Frame::UserUrl(u) => (vec![text(&u.content)], true),
        Frame::Timestamp(t) => (vec![text(&t.timestamp.to_string())], true),
        Frame::Popularimeter(p) => (
            vec![text(&format!("rating {}, play count {}", p.rating, p.counter))],
            false,
        ),
        Frame::KeyValue(kv) => (
            vec![text(
                &kv.key_value_pairs
                    .iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .collect::<Vec<_>>()
                    .join("; "),
            )],
            false,
        ),
        Frame::Binary(b) => (
            vec![NativeValue::Binary {
                len: b.data.len(),
                sha256: sha256_hex(&b.data),
            }],
            false,
        ),
        other => {
            // Structured frames the editor does not model: identify them by their parsed content.
            let repr = format!("{other:?}");
            (
                vec![NativeValue::Binary {
                    len: repr.len(),
                    sha256: sha256_hex(repr.as_bytes()),
                }],
                false,
            )
        }
    }
}

pub(super) fn block(t: &Id3v2Tag) -> TagBlock {
    let mut b = TagBlock::new(TagKind::Id3v2);
    b.version = Some(match t.original_version() {
        Id3v2Version::V2 => 2,
        Id3v2Version::V3 => 3,
        _ => 4,
    });
    for f in t {
        if matches!(f, Frame::Picture(_)) {
            continue;
        }
        let id = native_id(f);
        let (vals, editable) = values(f);
        for v in vals {
            b.push_value(&id, v, editable);
        }
    }
    b.pictures = pics(t).iter().map(Pic::native).collect();
    b
}

pub(super) fn pics(t: &Id3v2Tag) -> Vec<Pic> {
    t.into_iter()
        .filter_map(|f| match f {
            Frame::Picture(p) => Some(from_lofty(&p.picture)),
            _ => None,
        })
        .collect()
}

pub(super) fn v1_block(t: &Id3v1Tag) -> TagBlock {
    let mut b = TagBlock::new(TagKind::Id3v1);
    b.editable = false;
    let mut put = |id: &str, v: Option<String>| {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            b.push_value(id, NativeValue::Text(v), false);
        }
    };
    put("TITLE", t.title.clone());
    put("ARTIST", t.artist.clone());
    put("ALBUM", t.album.clone());
    put("YEAR", t.year.map(|y| y.to_string()));
    put("COMMENT", t.comment.clone());
    put("TRACK", t.track_number.map(|n| n.to_string()));
    put("GENRE", t.genre.map(|g| g.to_string()));
    b
}

/// The frames that store `values` under `id`.
fn make_frames(id: &str, values: &[String], v23: bool) -> Result<Vec<Frame<'static>>> {
    let enc = if v23 { TextEncoding::UTF16 } else { TextEncoding::UTF8 };
    let unsupported = || TagEditError::Unsupported {
        what: format!("writing the ID3v2 frame \"{id}\""),
    };
    // ID3v2.3 has no multi-value frames: lofty would turn the NUL into "/", making two artists look like one
    // name ("aldn/glaive", or "AC/DC"). Callers join the values (or upgrade the file) before they get here.
    if v23 && values.len() > 1 {
        return Err(TagEditError::Unsupported {
            what: format!("several values in \"{id}\" of an ID3v2.3 tag (it needs ID3v2.4, or one joined value)"),
        });
    }
    let joined = values.join("\0");
    let fid = |s: &str| FrameId::new(Cow::Owned(s.to_owned())).map_err(|_| unsupported());
    let one = |values: &[String]| -> Result<String> {
        match values {
            [v] => Ok(v.clone()),
            _ => Err(TagEditError::Unsupported {
                what: format!("several values in \"{id}\""),
            }),
        }
    };
    let lang3 = |l: &str| -> Result<[u8; 3]> { l.as_bytes().try_into().map_err(|_| unsupported()) };
    let frame = if let Some(desc) = id.strip_prefix("TXXX:") {
        Frame::UserText(ExtendedTextFrame::new(enc, desc.to_owned(), joined))
    } else if let Some(rest) = id.strip_prefix("COMM:") {
        let (l, desc) = rest.split_once(':').ok_or_else(unsupported)?;
        Frame::Comment(CommentFrame::new(enc, lang3(l)?, desc.to_owned(), one(values)?))
    } else if let Some(rest) = id.strip_prefix("USLT:") {
        let (l, desc) = rest.split_once(':').ok_or_else(unsupported)?;
        Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
            enc,
            lang3(l)?,
            desc.to_owned(),
            one(values)?,
        ))
    } else if let Some(desc) = id.strip_prefix("WXXX:") {
        Frame::UserUrl(ExtendedUrlFrame::new(enc, desc.to_owned(), one(values)?))
    } else if TIMESTAMP_FRAMES.contains(&id) {
        let v = one(values)?;
        let ts: Timestamp = v.parse().map_err(|_| TagEditError::Unsupported {
            what: format!("the date \"{v}\" in {id} (use YYYY, YYYY-MM-DD or YYYY-MM-DDTHH:MM:SS)"),
        })?;
        Frame::Timestamp(TimestampFrame::new(fid(id)?, enc, ts))
    } else if id.len() == 4 && id.starts_with('W') {
        Frame::Url(UrlLinkFrame::new(fid(id)?, one(values)?))
    } else if id.len() == 4 && id.starts_with('T') {
        Frame::Text(TextInformationFrame::new(fid(id)?, enc, joined))
    } else {
        return Err(unsupported());
    };
    Ok(vec![frame])
}

/// Apply `ops` to an ID3v2 tag. `upgrade_to_v24`: an ID3v2.3 tag is written as ID3v2.4 (UTF-8, several values).
pub(super) fn apply(
    tag: Id3v2Tag,
    ops: &[EditOp],
    images: &dyn Fn(&StagedImage) -> Result<Vec<u8>>,
    upgrade_to_v24: bool,
) -> Result<Id3v2Tag> {
    let v23 = tag.original_version() == Id3v2Version::V3 && !upgrade_to_v24;
    let flags = *tag.flags();
    let mut frames: Vec<Frame<'static>> = tag.into_iter().collect();
    for op in ops {
        match op {
            EditOp::SetValues {
                block: TagKind::Id3v2,
                id,
                values,
            } => {
                let at = frames.iter().position(|f| native_id(f) == *id).unwrap_or(frames.len());
                frames.retain(|f| native_id(f) != *id);
                if !values.is_empty() {
                    let at = at.min(frames.len());
                    frames.splice(at..at, make_frames(id, values, v23)?);
                }
            }
            EditOp::RemoveId {
                block: TagKind::Id3v2,
                id,
            } => frames.retain(|f| native_id(f) != *id),
            _ => {}
        }
    }
    if touches_pictures(ops, TagKind::Id3v2) {
        let at = frames
            .iter()
            .position(|f| matches!(f, Frame::Picture(_)))
            .unwrap_or(frames.len());
        let mut list: Vec<Pic> = frames
            .iter()
            .filter_map(|f| match f {
                Frame::Picture(p) => Some(from_lofty(&p.picture)),
                _ => None,
            })
            .collect();
        apply_picture_ops(&mut list, TagKind::Id3v2, ops, images)?;
        frames.retain(|f| !matches!(f, Frame::Picture(_)));
        let enc = if v23 { TextEncoding::UTF16 } else { TextEncoding::UTF8 };
        let new = list
            .into_iter()
            .map(|p| Frame::Picture(AttachedPictureFrame::new(enc, to_lofty(p))));
        let at = at.min(frames.len());
        frames.splice(at..at, new);
    }
    let mut out = Id3v2Tag::new();
    out.set_flags(flags);
    for f in frames {
        out.insert(f);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id3v23_refuses_several_values_instead_of_writing_a_slash() {
        let two = ["aldn".to_owned(), "glaive".to_owned()];
        assert!(make_frames("TPE1", &two, true).is_err());
        assert!(make_frames("TXXX:ARTISTS", &two, true).is_err());
        assert!(make_frames("TPE1", &two[..1], true).is_ok());
        // ID3v2.4 stores them NUL-separated.
        assert!(make_frames("TPE1", &two, false).is_ok());
    }
}
