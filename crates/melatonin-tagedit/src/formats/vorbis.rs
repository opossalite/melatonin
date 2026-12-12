//! Vorbis comments (FLAC, Ogg Vorbis, Opus).

use lofty::ogg::OggPictureStorage;
use lofty::ogg::tag::VorbisComments;
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use melatonin_core::tagedit::{EditOp, StagedImage, touches_pictures};
use melatonin_core::tagmodel::{NativeValue, TagBlock, TagKind};

use crate::pictures::{Pic, apply_picture_ops};
use crate::{Result, TagEditError};

pub(super) fn block(c: &VorbisComments, pictures: &[(Picture, PictureInformation)]) -> TagBlock {
    let mut b = TagBlock::new(TagKind::Vorbis);
    for (k, v) in c.items() {
        b.push_value(k, NativeValue::Text(v.to_owned()), true);
    }
    b.pictures = pics(pictures).iter().map(Pic::native).collect();
    b
}

pub(super) fn pics(pictures: &[(Picture, PictureInformation)]) -> Vec<Pic> {
    pictures.iter().map(|(p, _)| from_lofty(p)).collect()
}

pub(super) fn from_lofty(p: &Picture) -> Pic {
    Pic {
        pic_type: p.pic_type().as_u8(),
        mime: p.mime_type().map(|m| m.as_str().to_owned()).unwrap_or_default(),
        description: p.description().unwrap_or_default().to_owned(),
        data: p.data().to_vec(),
    }
}

pub(super) fn to_lofty(p: Pic) -> Picture {
    let mut b = Picture::unchecked(p.data).pic_type(PictureType::from_u8(p.pic_type));
    if !p.mime.is_empty() {
        b = b.mime_type(MimeType::from_str(&p.mime));
    }
    if !p.description.is_empty() {
        b = b.description(p.description);
    }
    b.build()
}

/// Add a picture, with its dimensions read from the bytes when lofty can (PNG/JPEG/GIF/BMP).
pub(super) fn insert(store: &mut impl OggPictureStorage, p: Pic) -> Result<()> {
    let pic = to_lofty(p);
    let info = PictureInformation::from_picture(&pic).unwrap_or_default();
    store
        .insert_picture(pic, Some(info))
        .map(|_| ())
        .map_err(|e| TagEditError::Write(e.to_string()))
}

/// Entry ops, keeping the order of every other field (the comments are taken out and pushed back
/// in their original order with the changed keys in place).
pub(super) fn apply_entries(c: &mut VorbisComments, ops: &[EditOp]) -> Result<()> {
    let mut items: Vec<(String, String)> = c.take_items().collect();
    for op in ops {
        match op {
            EditOp::SetValues {
                block: TagKind::Vorbis,
                id,
                values,
            } => {
                let first = items.iter().position(|(k, _)| k.eq_ignore_ascii_case(id));
                let key = first.map_or_else(|| id.clone(), |i| items[i].0.clone());
                let at = first.unwrap_or(items.len());
                items.retain(|(k, _)| !k.eq_ignore_ascii_case(id));
                let new = values.iter().map(|v| (key.clone(), v.clone()));
                items.splice(at.min(items.len())..at.min(items.len()), new);
            }
            EditOp::RemoveId {
                block: TagKind::Vorbis,
                id,
            } => items.retain(|(k, _)| !k.eq_ignore_ascii_case(id)),
            _ => {}
        }
    }
    for (k, v) in items {
        if !valid_key(&k) {
            return Err(TagEditError::Unsupported {
                what: format!("the field name \"{k}\" (Vorbis names are ASCII without '=')"),
            });
        }
        c.push(k, v);
    }
    Ok(())
}

/// Vorbis comment field names: printable ASCII 0x20..=0x7D except '='.
fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.bytes().all(|b| (0x20..=0x7D).contains(&b) && b != b'=')
}

/// Ogg Vorbis / Opus: entries and pictures both live in the comment block.
pub(super) fn apply_all(
    c: &mut VorbisComments,
    ops: &[EditOp],
    images: &dyn Fn(&StagedImage) -> Result<Vec<u8>>,
) -> Result<()> {
    apply_entries(c, ops)?;
    if touches_pictures(ops, TagKind::Vorbis) {
        let mut list = pics(c.pictures());
        apply_picture_ops(&mut list, TagKind::Vorbis, ops, images)?;
        c.remove_pictures();
        for p in list {
            insert(c, p)?;
        }
    }
    Ok(())
}
