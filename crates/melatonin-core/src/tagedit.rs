//! Staged tag edits and their pure semantics (docs/TAGGING_PLAN.md T3.2, T5.1).
//!
//! The editor never writes while the user edits (TAGGING_SPEC §7.2): it collects [`EditOp`]s per
//! file. At save time `melatonin-tagedit` re-reads the file (the *latest* tags, TAGGING_SPEC §7.4),
//! writes the ops onto a temp copy, re-reads that copy and checks it equals [`apply`]`(latest, ops)`.
//! So [`apply`] is the single definition of what an edit means, shared by the preview, the writers'
//! tests and the post-write check.
//!
//! Semantics:
//! - Ops address an identifier inside a tag block. `SetValues` replaces **all** values of that
//!   identifier; untouched identifiers keep whatever the latest file has (external edits survive).
//! - Vorbis/APE ids match case-insensitively and an existing spelling is reused (decision D18).
//!   With several spellings of one key ("Artist", "ARTIST"), `SetValues` collapses them into the
//!   first spelling. ID3v2 and MP4 ids are exact.
//! - Pictures are addressed by content ([`PictureRef`]: SHA-256 + occurrence), not by index, so ops
//!   stay valid if another program reordered the pictures. A missing picture is an error.
//! - A block that does not exist yet is created by `SetValues`/`AddPicture` (e.g. the first ID3v2
//!   tag of an MP3), except ID3v1, which the editor never writes.
//!
//! STATUS: ops, apply, touched, diff, shared-value states done and tested. External-artwork ops are
//! defined here and executed by melatonin-tagedit::save.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::tagmodel::{FileTags, NativeEntry, NativePicture, NativeValue, TagBlock, TagKind};

/// An image staged for embedding or for an external file. Everything about it is known when it is
/// staged (TAGGING_SPEC §9.7 step 1-2); the writer reads the bytes again and refuses if their hash
/// no longer matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedImage {
    pub source: ImageSource,
    pub sha256: String,
    pub len: usize,
    pub mime: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageSource {
    /// An image file chosen by the user (or an external artwork file).
    File(PathBuf),
    /// A picture embedded in an audio file (copying artwork between tracks).
    Embedded { file: PathBuf, picture: PictureRef },
}

/// A picture identified by content: the `occurrence`-th (0-based) picture with this hash in the block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PictureRef {
    pub sha256: String,
    pub occurrence: usize,
}

/// One staged change to one file's tags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EditOp {
    /// Replace every value of `id` with `values` (as text; the writer converts, e.g. MP4 `trkn`
    /// "3/12" → number pair). An empty list removes the identifier.
    SetValues {
        block: TagKind,
        id: String,
        values: Vec<String>,
    },
    /// Remove the identifier and all its values.
    RemoveId {
        block: TagKind,
        id: String,
    },
    AddPicture {
        block: TagKind,
        pic_type: u8,
        description: String,
        image: StagedImage,
    },
    /// Change one picture: its bytes (`image: Some`), and/or its type and description.
    ReplacePicture {
        block: TagKind,
        target: PictureRef,
        pic_type: u8,
        description: String,
        image: Option<StagedImage>,
    },
    RemovePicture {
        block: TagKind,
        target: PictureRef,
    },
}

impl EditOp {
    pub fn block(&self) -> TagKind {
        match self {
            Self::SetValues { block, .. }
            | Self::RemoveId { block, .. }
            | Self::AddPicture { block, .. }
            | Self::ReplacePicture { block, .. }
            | Self::RemovePicture { block, .. } => *block,
        }
    }
}

/// A change to an external artwork file (per directory, not per audio file; TAGGING_SPEC §9.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExternalArtOp {
    /// Create `dir/file_name` (never overwrites).
    Add {
        dir: PathBuf,
        file_name: String,
        image: StagedImage,
    },
    /// Replace the bytes of an existing file; `expect_sha256` is its content when staged.
    Replace {
        path: PathBuf,
        expect_sha256: String,
        image: StagedImage,
    },
    /// Move to the desktop Trash (decision D4).
    Remove { path: PathBuf, expect_sha256: String },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplyError {
    #[error("the {0:?} tag cannot be edited")]
    ReadOnlyBlock(TagKind),
    #[error("\"{id}\" holds data that cannot be edited")]
    ReadOnlyEntry { id: String },
    #[error("this file cannot be edited: {0}")]
    ReadOnlyFile(String),
    #[error("a picture was changed by another program since the editor opened; reopen the editor")]
    PictureChanged,
    #[error("\"{value}\" is not valid for {id}: {why}")]
    InvalidValue { id: String, value: String, why: String },
}

/// The tags `ops` turn `tags` into. Pure: no I/O.
pub fn apply(tags: &FileTags, ops: &[EditOp]) -> Result<FileTags, ApplyError> {
    let mut out = tags.clone();
    for op in ops {
        let kind = op.block();
        if kind == TagKind::Id3v1 {
            return Err(ApplyError::ReadOnlyBlock(kind));
        }
        if out.block(kind).is_none() {
            match op {
                Self_::SetValues { values, .. } if values.is_empty() => continue,
                Self_::SetValues { .. } | Self_::AddPicture { .. } => out.blocks.push(TagBlock::new(kind)),
                // Removing from a block that does not exist: nothing to do. Changing a picture in
                // it: the picture is gone.
                Self_::RemoveId { .. } => continue,
                Self_::ReplacePicture { .. } | Self_::RemovePicture { .. } => return Err(ApplyError::PictureChanged),
            }
        }
        if let Some(why) = &out.read_only_reason {
            return Err(ApplyError::ReadOnlyFile(why.clone()));
        }
        let block = out.block_mut(kind).expect("ensured above");
        if !block.editable {
            return Err(ApplyError::ReadOnlyBlock(kind));
        }
        match op {
            Self_::SetValues { id, values, .. } => set_values(block, id, values)?,
            Self_::RemoveId { id, .. } => remove_id(block, id)?,
            Self_::AddPicture {
                pic_type,
                description,
                image,
                ..
            } => {
                check_picture(kind, *pic_type, description)?;
                block.pictures.push(picture_from(*pic_type, description, image));
            }
            Self_::ReplacePicture {
                target,
                pic_type,
                description,
                image,
                ..
            } => {
                check_picture(kind, *pic_type, description)?;
                let i = find_picture(block, target)?;
                let p = &mut block.pictures[i];
                if let Some(img) = image {
                    *p = picture_from(*pic_type, description, img);
                } else {
                    p.pic_type = *pic_type;
                    p.description.clone_from(description);
                }
            }
            Self_::RemovePicture { target, .. } => {
                let i = find_picture(block, target)?;
                block.pictures.remove(i);
            }
        }
    }
    Ok(out)
}

use EditOp as Self_;

fn picture_from(pic_type: u8, description: &str, img: &StagedImage) -> NativePicture {
    NativePicture {
        pic_type,
        mime: img.mime.clone(),
        description: description.to_owned(),
        width: img.width,
        height: img.height,
        len: img.len,
        sha256: img.sha256.clone(),
    }
}

/// Index of the picture `r` points at.
pub fn find_picture(block: &TagBlock, r: &PictureRef) -> Result<usize, ApplyError> {
    block
        .pictures
        .iter()
        .enumerate()
        .filter(|(_, p)| p.sha256 == r.sha256)
        .nth(r.occurrence)
        .map(|(i, _)| i)
        .ok_or(ApplyError::PictureChanged)
}

/// The `PictureRef` of the picture at `index` in `block`.
pub fn picture_ref(block: &TagBlock, index: usize) -> Option<PictureRef> {
    let sha = &block.pictures.get(index)?.sha256;
    let occurrence = block.pictures[..index].iter().filter(|p| &p.sha256 == sha).count();
    Some(PictureRef {
        sha256: sha.clone(),
        occurrence,
    })
}

fn set_values(block: &mut TagBlock, id: &str, values: &[String]) -> Result<(), ApplyError> {
    let kind = block.kind;
    if block.entries_for(id).any(|e| !e.editable) {
        return Err(ApplyError::ReadOnlyEntry { id: id.to_owned() });
    }
    if values.len() > 1 && !multi_value_allowed(block, id) {
        return Err(ApplyError::InvalidValue {
            id: id.to_owned(),
            value: values.join(", "),
            why: "this tag can hold only one value here".into(),
        });
    }
    let parsed = values
        .iter()
        .map(|v| parse_value(kind, id, v))
        .collect::<Result<Vec<_>, _>>()?;
    let first = block.entries.iter().position(|e| kind.same_id(&e.id, id));
    match first {
        None if parsed.is_empty() => {}
        None => block.entries.push(NativeEntry {
            id: id.to_owned(),
            values: parsed,
            editable: true,
        }),
        Some(i) => {
            // Keep the first spelling at its position; drop the other spellings.
            let spelling = block.entries[i].id.clone();
            let mut k = 0;
            block.entries.retain(|e| {
                let keep = k == i || !kind.same_id(&e.id, id);
                k += 1;
                keep
            });
            let pos = block.entries.iter().position(|e| e.id == spelling).expect("kept");
            if parsed.is_empty() {
                block.entries.remove(pos);
            } else {
                block.entries[pos].values = parsed;
            }
        }
    }
    Ok(())
}

fn remove_id(block: &mut TagBlock, id: &str) -> Result<(), ApplyError> {
    if block.entries_for(id).any(|e| !e.editable) {
        return Err(ApplyError::ReadOnlyEntry { id: id.to_owned() });
    }
    let kind = block.kind;
    block.entries.retain(|e| !kind.same_id(&e.id, id));
    Ok(())
}

/// Whether `id` may hold several values in this block. ID3v2.3 has no multi-value text frames,
/// and ID3v2 comment/lyrics/URL frames and MP4 number/flag atoms hold one value in every version.
pub fn multi_value_allowed(block: &TagBlock, id: &str) -> bool {
    match block.kind {
        TagKind::Vorbis | TagKind::Ape => true,
        TagKind::Id3v1 => false,
        TagKind::Id3v2 => {
            block.version == Some(4)
                && (id.starts_with('T') && !id.starts_with("TDR") && !id.starts_with("TDO") && !id.starts_with("TDE"))
        }
        TagKind::Mp4 => !(id == "trkn" || id == "disk" || MP4_BOOL_ATOMS.contains(&id) || MP4_INT_ATOMS.contains(&id)),
    }
}

/// What a block can store about a picture: MP4 has neither types nor descriptions.
pub fn check_picture(kind: TagKind, pic_type: u8, description: &str) -> Result<(), ApplyError> {
    let invalid = |why: &str| ApplyError::InvalidValue {
        id: "picture".into(),
        value: format!("type {pic_type}, \"{description}\""),
        why: why.into(),
    };
    if usize::from(pic_type) >= crate::tagmodel::PICTURE_TYPES.len() {
        return Err(invalid("unknown picture type"));
    }
    match kind {
        TagKind::Mp4 if pic_type != 3 || !description.is_empty() => Err(invalid(
            "MP4 pictures have no type or description (they are all front covers)",
        )),
        TagKind::Id3v1 => Err(ApplyError::ReadOnlyBlock(kind)),
        _ => Ok(()),
    }
}

/// MP4 atoms stored as booleans / integers rather than text.
pub const MP4_BOOL_ATOMS: [&str; 4] = ["cpil", "pgap", "pcst", "shwm"];
pub const MP4_INT_ATOMS: [&str; 8] = ["tmpo", "rtng", "stik", "tvsn", "tves", "hdvd", "akID", "sfID"];

/// Convert the editor's text for `id` into the value the block stores.
pub fn parse_value(kind: TagKind, id: &str, text: &str) -> Result<NativeValue, ApplyError> {
    let invalid = |why: &str| ApplyError::InvalidValue {
        id: id.to_owned(),
        value: text.to_owned(),
        why: why.to_owned(),
    };
    if kind != TagKind::Mp4 {
        return Ok(NativeValue::Text(text.to_owned()));
    }
    match id {
        "trkn" | "disk" => {
            let (n, total) = match text.split_once('/') {
                Some((n, t)) => (n.trim(), Some(t.trim())),
                None => (text.trim(), None),
            };
            let n = n
                .parse::<u32>()
                .map_err(|_| invalid("MP4 stores only whole numbers here (\"3\" or \"3/12\")"))?;
            let total = match total {
                Some(t) => Some(
                    t.parse::<u32>()
                        .map_err(|_| invalid("the total must be a whole number"))?,
                ),
                None => None,
            };
            Ok(NativeValue::Pair { n, total })
        }
        b if MP4_BOOL_ATOMS.contains(&b) => match text.trim() {
            "1" | "true" | "yes" => Ok(NativeValue::Bool(true)),
            "0" | "false" | "no" | "" => Ok(NativeValue::Bool(false)),
            _ => Err(invalid("expected 1 or 0")),
        },
        i if MP4_INT_ATOMS.contains(&i) => text
            .trim()
            .parse::<i64>()
            .map(NativeValue::Int)
            .map_err(|_| invalid("expected a whole number")),
        _ => Ok(NativeValue::Text(text.to_owned())),
    }
}

/// The identifiers the ops touch, as (block, id key). Everything else must come out of a save
/// exactly as the latest file had it.
pub fn touched(ops: &[EditOp]) -> BTreeSet<(TagKind, String)> {
    ops.iter()
        .filter_map(|op| match op {
            EditOp::SetValues { block, id, .. } | EditOp::RemoveId { block, id } => Some((*block, block.id_key(id))),
            _ => None,
        })
        .collect()
}

/// Whether the ops change any picture of the block.
pub fn touches_pictures(ops: &[EditOp], block: TagKind) -> bool {
    ops.iter().any(|op| {
        op.block() == block
            && matches!(
                op,
                EditOp::AddPicture { .. } | EditOp::ReplacePicture { .. } | EditOp::RemovePicture { .. }
            )
    })
}

/// One line of a save preview (TAGGING_SPEC §6.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Change {
    Entry {
        block: TagKind,
        id: String,
        old: Vec<String>,
        new: Vec<String>,
    },
    PictureAdded {
        block: TagKind,
        picture: NativePicture,
    },
    PictureRemoved {
        block: TagKind,
        picture: NativePicture,
    },
    PictureChanged {
        block: TagKind,
        old: NativePicture,
        new: NativePicture,
    },
}

/// What differs between `before` and `after` (normally `apply(before, ops)`), in block order.
pub fn diff(before: &FileTags, after: &FileTags) -> Vec<Change> {
    let mut out = Vec::new();
    let empty = |k| TagBlock::new(k);
    let mut kinds: Vec<TagKind> = before.blocks.iter().chain(&after.blocks).map(|b| b.kind).collect();
    kinds.sort();
    kinds.dedup();
    for kind in kinds {
        let b = before.block(kind).cloned().unwrap_or_else(|| empty(kind));
        let a = after.block(kind).cloned().unwrap_or_else(|| empty(kind));
        // Entries, in the order of `after` then the removed ones.
        let mut ids: Vec<String> = Vec::new();
        for e in a.entries.iter().chain(&b.entries) {
            if !ids.iter().any(|i| kind.same_id(i, &e.id)) {
                ids.push(e.id.clone());
            }
        }
        for id in ids {
            let text = |blk: &TagBlock| -> Vec<String> {
                blk.entries_for(&id)
                    .flat_map(|e| &e.values)
                    .map(|v| v.as_text().unwrap_or_else(|| "‹binary›".into()))
                    .collect()
            };
            let (old, new) = (text(&b), text(&a));
            if old != new {
                out.push(Change::Entry {
                    block: kind,
                    id,
                    old,
                    new,
                });
            }
        }
        // Pictures: match by hash in order; leftovers are added/removed; same position with a
        // different type/description is a change.
        let mut unmatched_old: Vec<&NativePicture> = b.pictures.iter().collect();
        let mut added = Vec::new();
        for p in &a.pictures {
            if let Some(i) = unmatched_old.iter().position(|o| o.sha256 == p.sha256) {
                let o = unmatched_old.remove(i);
                if o.pic_type != p.pic_type || o.description != p.description {
                    out.push(Change::PictureChanged {
                        block: kind,
                        old: o.clone(),
                        new: p.clone(),
                    });
                }
            } else {
                added.push(p);
            }
        }
        // A removed and an added picture of the same type read as a replacement.
        for p in added {
            if let Some(i) = unmatched_old.iter().position(|o| o.pic_type == p.pic_type) {
                let o = unmatched_old.remove(i);
                out.push(Change::PictureChanged {
                    block: kind,
                    old: o.clone(),
                    new: p.clone(),
                });
            } else {
                out.push(Change::PictureAdded {
                    block: kind,
                    picture: p.clone(),
                });
            }
        }
        for o in unmatched_old {
            out.push(Change::PictureRemoved {
                block: kind,
                picture: o.clone(),
            });
        }
    }
    out
}

/// How a field looks across a multi-track selection (TAGGING_SPEC §6.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldState {
    /// Every selected file has exactly these values.
    Same(Vec<String>),
    /// The files differ; `distinct` value lists exist. Never pick one of them silently.
    Mixed { distinct: usize },
    /// No selected file has the field.
    Absent,
}

/// The state of a field across `files`. `locate` says where the field lives in each file (block and
/// native id), or `None` if the file's format cannot hold it.
pub fn shared_values<'a>(
    files: impl IntoIterator<Item = &'a FileTags>,
    locate: impl Fn(&FileTags) -> Option<(TagKind, String)>,
) -> FieldState {
    let mut seen: Vec<Vec<String>> = Vec::new();
    for f in files {
        let vals = locate(f).map(|(k, id)| f.texts(k, &id)).unwrap_or_default();
        if !seen.contains(&vals) {
            seen.push(vals);
        }
    }
    match seen.as_slice() {
        [] => FieldState::Absent,
        [only] if only.is_empty() => FieldState::Absent,
        [only] => FieldState::Same(only.clone()),
        many => FieldState::Mixed { distinct: many.len() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tagmodel::AudioFormat;

    fn text(s: &str) -> NativeValue {
        NativeValue::Text(s.into())
    }

    fn pic(sha: char, pic_type: u8) -> NativePicture {
        NativePicture {
            pic_type,
            mime: "image/png".into(),
            description: String::new(),
            width: None,
            height: None,
            len: 10,
            sha256: sha.to_string().repeat(64),
        }
    }

    fn staged(sha: char) -> StagedImage {
        StagedImage {
            source: ImageSource::File("/tmp/x.png".into()),
            sha256: sha.to_string().repeat(64),
            len: 10,
            mime: "image/png".into(),
            width: Some(1),
            height: Some(1),
        }
    }

    fn flac(entries: &[(&str, &[&str])]) -> FileTags {
        let mut b = TagBlock::new(TagKind::Vorbis);
        for (id, vs) in entries {
            for v in *vs {
                b.push_value(id, text(v), true);
            }
        }
        FileTags {
            format: AudioFormat::Flac,
            blocks: vec![b],
            read_only_reason: None,
            preservation_warning: None,
        }
    }

    fn set(block: TagKind, id: &str, values: &[&str]) -> EditOp {
        EditOp::SetValues {
            block,
            id: id.into(),
            values: values.iter().map(|s| (*s).into()).collect(),
        }
    }

    #[test]
    fn set_keeps_the_existing_spelling_and_position() {
        let t = flac(&[("title", &["Old"]), ("Artist", &["A"]), ("DATE", &["1999"])]);
        let out = apply(&t, &[set(TagKind::Vorbis, "ARTIST", &["B", "C", "C"])]).unwrap();
        let b = out.block(TagKind::Vorbis).unwrap();
        assert_eq!(b.entries[1].id, "Artist", "spelling reused (D18)");
        assert_eq!(out.texts(TagKind::Vorbis, "artist"), ["B", "C", "C"], "duplicates kept");
        assert_eq!(b.entries[0].id, "title");
        assert_eq!(b.entries[2].id, "DATE");
    }

    #[test]
    fn several_spellings_collapse_into_the_first() {
        let t = flac(&[("Artist", &["A"]), ("x", &["1"]), ("ARTIST", &["B"])]);
        let out = apply(&t, &[set(TagKind::Vorbis, "artist", &["C"])]).unwrap();
        let ids: Vec<_> = out
            .block(TagKind::Vorbis)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(ids, ["Artist", "x"]);
        assert_eq!(out.texts(TagKind::Vorbis, "ARTIST"), ["C"]);
    }

    #[test]
    fn new_ids_are_appended_and_empty_sets_remove() {
        let t = flac(&[("TITLE", &["T"])]);
        let out = apply(
            &t,
            &[
                set(TagKind::Vorbis, "ERA", &["Late"]),
                set(TagKind::Vorbis, "title", &[]),
            ],
        )
        .unwrap();
        let ids: Vec<_> = out
            .block(TagKind::Vorbis)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(ids, ["ERA"]);
        let removed = apply(
            &t,
            &[EditOp::RemoveId {
                block: TagKind::Vorbis,
                id: "Title".into(),
            }],
        )
        .unwrap();
        assert!(removed.block(TagKind::Vorbis).unwrap().entries.is_empty());
    }

    #[test]
    fn id3_ids_are_exact_and_blocks_are_created_on_demand() {
        let t = FileTags {
            format: AudioFormat::Mp3,
            blocks: vec![],
            read_only_reason: None,
            preservation_warning: None,
        };
        let out = apply(&t, &[set(TagKind::Id3v2, "TXXX:Mood", &["calm"])]).unwrap();
        let b = out.block(TagKind::Id3v2).unwrap();
        assert_eq!(b.version, Some(4));
        let out = apply(&out, &[set(TagKind::Id3v2, "TXXX:MOOD", &["loud"])]).unwrap();
        assert_eq!(
            out.block(TagKind::Id3v2).unwrap().entries.len(),
            2,
            "different case = different frame"
        );
        assert_eq!(
            apply(&t, &[set(TagKind::Id3v1, "TITLE", &["x"])]),
            Err(ApplyError::ReadOnlyBlock(TagKind::Id3v1))
        );
    }

    #[test]
    fn single_value_tags_refuse_several_values() {
        let mut t = FileTags {
            format: AudioFormat::Mp3,
            blocks: vec![TagBlock::new(TagKind::Id3v2)],
            read_only_reason: None,
            preservation_warning: None,
        };
        assert!(
            apply(&t, &[set(TagKind::Id3v2, "TPE1", &["A", "B"])]).is_ok(),
            "v2.4 multi-value"
        );
        t.blocks[0].version = Some(3);
        assert!(matches!(
            apply(&t, &[set(TagKind::Id3v2, "TPE1", &["A", "B"])]),
            Err(ApplyError::InvalidValue { .. })
        ));
        assert!(apply(&t, &[set(TagKind::Id3v2, "TPE1", &["A/B"])]).is_ok());
        let mp4 = FileTags {
            format: AudioFormat::Mp4,
            blocks: vec![TagBlock::new(TagKind::Mp4)],
            read_only_reason: None,
            preservation_warning: None,
        };
        assert!(apply(&mp4, &[set(TagKind::Mp4, "trkn", &["1", "2"])]).is_err());
        assert!(apply(&mp4, &[set(TagKind::Mp4, "©ART", &["A", "B"])]).is_ok());
        let add = |t: u8, d: &str| EditOp::AddPicture {
            block: TagKind::Mp4,
            pic_type: t,
            description: d.into(),
            image: staged('a'),
        };
        assert!(apply(&mp4, &[add(3, "")]).is_ok());
        assert!(apply(&mp4, &[add(4, "")]).is_err(), "MP4 has no picture types");
        assert!(apply(&mp4, &[add(3, "x")]).is_err(), "MP4 has no descriptions");
        let mut ro = mp4.clone();
        ro.read_only_reason = Some("damaged tags".into());
        assert!(matches!(apply(&ro, &[add(3, "")]), Err(ApplyError::ReadOnlyFile(_))));
    }

    #[test]
    fn read_only_entries_and_blocks_are_refused() {
        let mut t = flac(&[]);
        t.blocks[0].push_value(
            "BIN",
            NativeValue::Binary {
                len: 1,
                sha256: "0".repeat(64),
            },
            false,
        );
        assert!(matches!(
            apply(&t, &[set(TagKind::Vorbis, "bin", &["x"])]),
            Err(ApplyError::ReadOnlyEntry { .. })
        ));
        t.blocks[0].editable = false;
        assert_eq!(
            apply(&t, &[set(TagKind::Vorbis, "OTHER", &["x"])]),
            Err(ApplyError::ReadOnlyBlock(TagKind::Vorbis))
        );
    }

    /// TAGGING_SPEC §7.4: ops are applied to the latest tags, so an external change to an untouched
    /// id survives and a touched id gets the staged value.
    #[test]
    fn external_changes_survive_unless_touched() {
        let ops = [set(TagKind::Vorbis, "TITLE", &["Mine"])];
        let latest = flac(&[("TITLE", &["Theirs"]), ("GENRE", &["Changed outside"])]);
        let out = apply(&latest, &ops).unwrap();
        assert_eq!(out.texts(TagKind::Vorbis, "TITLE"), ["Mine"]);
        assert_eq!(out.texts(TagKind::Vorbis, "GENRE"), ["Changed outside"]);
        assert_eq!(touched(&ops), BTreeSet::from([(TagKind::Vorbis, "TITLE".to_string())]));
    }

    #[test]
    fn pictures_are_found_by_content_even_after_reordering() {
        let mut t = flac(&[]);
        t.blocks[0].pictures = vec![pic('a', 3), pic('b', 4), pic('a', 0)];
        let second_a = picture_ref(&t.blocks[0], 2).unwrap();
        assert_eq!(second_a.occurrence, 1);
        // Another program moved the back cover to the front.
        let mut reordered = t.clone();
        reordered.blocks[0].pictures = vec![pic('b', 4), pic('a', 3), pic('a', 0)];
        let out = apply(
            &reordered,
            &[EditOp::RemovePicture {
                block: TagKind::Vorbis,
                target: second_a.clone(),
            }],
        )
        .unwrap();
        let types: Vec<u8> = out.blocks[0].pictures.iter().map(|p| p.pic_type).collect();
        assert_eq!(
            types,
            [4, 3],
            "the second 'a' (type 0) was removed, not the front cover"
        );
        // Gone entirely → error.
        let mut gone = t.clone();
        gone.blocks[0].pictures = vec![pic('b', 4)];
        assert_eq!(
            apply(
                &gone,
                &[EditOp::RemovePicture {
                    block: TagKind::Vorbis,
                    target: second_a
                }]
            ),
            Err(ApplyError::PictureChanged)
        );
    }

    #[test]
    fn replace_changes_only_the_chosen_picture() {
        let mut t = flac(&[]);
        t.blocks[0].pictures = vec![pic('a', 3), pic('b', 4)];
        let out = apply(
            &t,
            &[EditOp::ReplacePicture {
                block: TagKind::Vorbis,
                target: picture_ref(&t.blocks[0], 0).unwrap(),
                pic_type: 3,
                description: "new".into(),
                image: Some(staged('c')),
            }],
        )
        .unwrap();
        assert_eq!(out.blocks[0].pictures[0].sha256, "c".repeat(64));
        assert_eq!(out.blocks[0].pictures[1], pic('b', 4), "unrelated picture untouched");
        let changes = diff(&t, &out);
        assert!(
            matches!(changes.as_slice(), [Change::PictureChanged { .. }]),
            "{changes:?}"
        );
    }

    #[test]
    fn mp4_values_are_typed() {
        assert_eq!(
            parse_value(TagKind::Mp4, "trkn", "3/12").unwrap(),
            NativeValue::Pair { n: 3, total: Some(12) }
        );
        assert_eq!(
            parse_value(TagKind::Mp4, "disk", "2").unwrap(),
            NativeValue::Pair { n: 2, total: None }
        );
        assert!(
            parse_value(TagKind::Mp4, "trkn", "02-03").is_err(),
            "MP4 cannot store 02-03"
        );
        assert_eq!(parse_value(TagKind::Mp4, "cpil", "1").unwrap(), NativeValue::Bool(true));
        assert_eq!(parse_value(TagKind::Mp4, "tmpo", "120").unwrap(), NativeValue::Int(120));
        assert_eq!(
            parse_value(TagKind::Vorbis, "TRACKNUMBER", "02-03").unwrap(),
            NativeValue::Text("02-03".into())
        );
    }

    #[test]
    fn diff_lists_entry_and_picture_changes() {
        let mut before = flac(&[("TITLE", &["a"]), ("GONE", &["x"])]);
        before.blocks[0].pictures = vec![pic('a', 3)];
        let after = apply(
            &before,
            &[
                set(TagKind::Vorbis, "title", &["b"]),
                EditOp::RemoveId {
                    block: TagKind::Vorbis,
                    id: "GONE".into(),
                },
                EditOp::AddPicture {
                    block: TagKind::Vorbis,
                    pic_type: 4,
                    description: String::new(),
                    image: staged('z'),
                },
            ],
        )
        .unwrap();
        let d = diff(&before, &after);
        assert_eq!(d.len(), 3, "{d:?}");
        assert!(d.contains(&Change::Entry {
            block: TagKind::Vorbis,
            id: "TITLE".into(),
            old: vec!["a".into()],
            new: vec!["b".into()]
        }));
        assert!(
            d.iter()
                .any(|c| matches!(c, Change::PictureAdded { picture, .. } if picture.pic_type == 4))
        );
        assert!(diff(&before, &before).is_empty());
    }

    #[test]
    fn shared_values_report_mixed_instead_of_picking_one() {
        let a = flac(&[("GENRE", &["Jazz"])]);
        let b = flac(&[("genre", &["Jazz"])]);
        let c = flac(&[("GENRE", &["Rock"])]);
        let loc = |_: &FileTags| Some((TagKind::Vorbis, "GENRE".to_string()));
        assert_eq!(shared_values([&a, &b], loc), FieldState::Same(vec!["Jazz".into()]));
        assert_eq!(shared_values([&a, &c], loc), FieldState::Mixed { distinct: 2 });
        let none = flac(&[]);
        assert_eq!(shared_values([&none], loc), FieldState::Absent);
        assert_eq!(shared_values([&a, &none], loc), FieldState::Mixed { distinct: 2 });
    }
}
