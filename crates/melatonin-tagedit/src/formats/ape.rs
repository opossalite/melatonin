//! APEv2 (WavPack; sometimes on MP3).
//!
//! Text items hold several values separated by NUL. Pictures are binary items named
//! `Cover Art (<Type>)` whose value is `<file name>\0<image bytes>`; the file name is shown as the
//! picture's description. APE keys are unique, so there can be only one picture of each type.

use lofty::ape::{ApeItem, ApeTag};
use lofty::tag::ItemValue;
use melatonin_core::tagedit::{EditOp, StagedImage, touches_pictures};
use melatonin_core::tagmodel::{NativeValue, TagBlock, TagKind};

use crate::pictures::{Pic, apply_picture_ops, sha256_hex};
use crate::{Result, TagEditError};

/// APEv2 picture key names, indexed like ID3 picture types.
const APE_PICTURE_NAMES: [&str; 21] = [
    "Other",
    "Icon",
    "Other Icon",
    "Front",
    "Back",
    "Leaflet",
    "Media",
    "Lead Artist",
    "Artist",
    "Conductor",
    "Band",
    "Composer",
    "Lyricist",
    "Recording Location",
    "During Recording",
    "During Performance",
    "Video Capture",
    "Fish",
    "Illustration",
    "Band Logotype",
    "Publisher Logotype",
];

fn picture_type(key: &str) -> Option<u8> {
    let name = key.strip_prefix("Cover Art (")?.strip_suffix(')')?;
    APE_PICTURE_NAMES
        .iter()
        .position(|n| n.eq_ignore_ascii_case(name))
        .and_then(|i| u8::try_from(i).ok())
}

fn split_picture(data: &[u8]) -> (String, Vec<u8>) {
    match data.iter().position(|b| *b == 0) {
        Some(i) => (String::from_utf8_lossy(&data[..i]).into_owned(), data[i + 1..].to_vec()),
        None => (String::new(), data.to_vec()),
    }
}

pub(super) fn block(t: &ApeTag) -> TagBlock {
    let mut b = TagBlock::new(TagKind::Ape);
    for item in t {
        if picture_type(item.key()).is_some() {
            continue;
        }
        match item.value() {
            ItemValue::Text(s) => {
                for v in s.split('\0') {
                    b.push_value(item.key(), NativeValue::Text(v.to_owned()), !item.read_only);
                }
            }
            ItemValue::Locator(s) => b.push_value(item.key(), NativeValue::Text(s.clone()), false),
            ItemValue::Binary(d) => b.push_value(
                item.key(),
                NativeValue::Binary {
                    len: d.len(),
                    sha256: sha256_hex(d),
                },
                false,
            ),
        }
    }
    b.pictures = pics(t).iter().map(Pic::native).collect();
    b
}

pub(super) fn pics(t: &ApeTag) -> Vec<Pic> {
    t.into_iter()
        .filter_map(|item| {
            let ty = picture_type(item.key())?;
            let ItemValue::Binary(d) = item.value() else {
                return None;
            };
            let (name, data) = split_picture(d);
            Some(Pic {
                pic_type: ty,
                mime: String::new(),
                description: name,
                data,
            })
        })
        .collect()
}

fn item(key: &str, value: ItemValue) -> Result<ApeItem> {
    ApeItem::new(key.to_owned(), value).map_err(|e| TagEditError::Unsupported {
        what: format!("the APE item \"{key}\" ({e})"),
    })
}

pub(super) fn apply(tag: ApeTag, ops: &[EditOp], images: &dyn Fn(&StagedImage) -> Result<Vec<u8>>) -> Result<ApeTag> {
    let read_only = tag.read_only;
    let mut items: Vec<ApeItem> = tag.into_iter().collect();
    for op in ops {
        match op {
            EditOp::SetValues {
                block: TagKind::Ape,
                id,
                values,
            } => {
                let first = items.iter().position(|i| i.key().eq_ignore_ascii_case(id));
                let key = first.map_or_else(|| id.clone(), |i| items[i].key().to_owned());
                let at = first.unwrap_or(items.len());
                items.retain(|i| !i.key().eq_ignore_ascii_case(id));
                if !values.is_empty() {
                    items.insert(at.min(items.len()), item(&key, ItemValue::Text(values.join("\0")))?);
                }
            }
            EditOp::RemoveId {
                block: TagKind::Ape,
                id,
            } => items.retain(|i| !i.key().eq_ignore_ascii_case(id)),
            _ => {}
        }
    }
    if touches_pictures(ops, TagKind::Ape) {
        let mut list: Vec<Pic> = {
            let mut t = ApeTag::default();
            for i in &items {
                t.insert(i.clone());
            }
            pics(&t)
        };
        apply_picture_ops(&mut list, TagKind::Ape, ops, images)?;
        let at = items
            .iter()
            .position(|i| picture_type(i.key()).is_some())
            .unwrap_or(items.len());
        items.retain(|i| picture_type(i.key()).is_none());
        let mut new = Vec::new();
        for p in list {
            let name = APE_PICTURE_NAMES[usize::from(p.pic_type).min(20)];
            let key = format!("Cover Art ({name})");
            if new.iter().any(|i: &ApeItem| i.key() == key) {
                return Err(TagEditError::Unsupported {
                    what: format!("two \"{name}\" pictures in an APE tag"),
                });
            }
            let mut data = p.description.into_bytes();
            data.push(0);
            data.extend(p.data);
            new.push(item(&key, ItemValue::Binary(data))?);
        }
        let at = at.min(items.len());
        items.splice(at..at, new);
    }
    let mut out = ApeTag::default();
    out.read_only = read_only;
    for i in items {
        out.insert(i);
    }
    Ok(out)
}
