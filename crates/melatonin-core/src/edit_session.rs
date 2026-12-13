//! The tag editor's in-memory session (docs/TAGGING_PLAN.md T5.1, TAGGING_SPEC §6).
//!
//! Plain data and pure functions: the UI holds an [`EditSession`], stages [`EditOp`]s into it and shows
//! previews from it; nothing touches a file until the user saves (the service does that).
//!
//! STATUS: done and tested.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::numbering::{self, DiscLayout};
use crate::profile::Profile;
use crate::tagedit::{self, ApplyError, Change, EditOp, ExternalArtOp, FieldState, PictureRef, StagedImage};
use crate::tagmodel::{FileTags, TagKind};

/// The block edits go to: the first editable block that is not ID3v1.
pub fn primary_block(tags: &FileTags) -> Option<TagKind> {
    tags.blocks
        .iter()
        .find(|b| b.editable && b.kind != TagKind::Id3v1)
        .map(|b| b.kind)
}

/// Where `field` lives in this file: the block and the id spelling to use. An id already stored
/// under another case keeps that spelling (so `Title` is not duplicated as `TITLE`).
pub fn locate(profile: &Profile, tags: &FileTags, field: &str) -> Option<(TagKind, String)> {
    let kind = primary_block(tags)?;
    let id = profile.native_id(field, kind)?;
    let spelled = tags
        .block(kind)
        .and_then(|b| b.entries.iter().find(|e| e.id.eq_ignore_ascii_case(&id)))
        .map_or(id, |e| e.id.clone());
    Some((kind, spelled))
}

/// How `field` looks across `files` (TAGGING_SPEC §6.3).
pub fn field_state<'a>(profile: &Profile, files: impl IntoIterator<Item = &'a FileTags>, field: &str) -> FieldState {
    tagedit::shared_values(files, |t| locate(profile, t, field))
}

/// The op that sets `field` to `values` in one file; `None` if the file's format cannot hold the field.
/// Several values are written as they are; see [`set_field_ops`] for the profile's per-format style.
pub fn set_field_op(profile: &Profile, tags: &FileTags, field: &str, values: &[String]) -> Option<EditOp> {
    let (block, id) = locate(profile, tags, field)?;
    Some(EditOp::SetValues {
        block,
        id,
        values: values.to_vec(),
    })
}

/// The profile field that holds the real list of a field's values next to its joined display string
/// (the MusicBrainz Picard convention); only artist and album artist have one.
fn list_field_of(field: &str) -> Option<&'static str> {
    match field {
        "artist" => Some("artists"),
        "albumartist" => Some("albumartists"),
        _ => None,
    }
}

/// The ID3v2 minor version of the file's tag, if it has one.
fn id3v2_version(tags: &FileTags) -> Option<u8> {
    tags.block(TagKind::Id3v2).and_then(|b| b.version)
}

/// Whether this is an MP3 with an ID3v2.3 (or older, which Melatonin reads as 2.3) tag: it cannot store several
/// values in one field, and ID3v2.4 is the current version.
pub fn is_id3v23(tags: &FileTags) -> bool {
    tags.format == crate::tagmodel::AudioFormat::Mp3 && id3v2_version(tags).is_some_and(|v| v <= 3)
}

/// The ops that set `field` to `values` in one file, WRITING several values the way the profile says for this
/// file's format (`multi_value`): separate entries, one joined entry, or a joined entry plus an `ARTISTS` list.
/// A format that cannot store separate values (ID3v2.3) is written joined. One value, or none, is written as is.
pub fn set_field_ops(profile: &Profile, tags: &FileTags, field: &str, values: &[String]) -> Vec<EditOp> {
    use crate::profile::MultiValueStyle;
    let Some((block, id)) = locate(profile, tags, field) else {
        return vec![];
    };
    let mv = &profile.multi_value;
    let resolved = mv.style_for(tags.format, id3v2_version(tags));
    let style = resolved.style;
    // The file is saved as ID3v2.3 only when the profile does not upgrade it; v2.3 cannot hold separate values.
    let stays_v23 = id3v2_version(tags) == Some(3) && !resolved.upgrade_to_id3v24;
    let list = list_field_of(field).and_then(|l| locate(profile, tags, l));
    let list_exists = list.as_ref().is_some_and(|(lb, lid)| {
        tags.block(*lb)
            .is_some_and(|b| b.entries.iter().any(|e| e.id.eq_ignore_ascii_case(lid)))
    });
    let set = |block, id, values: Vec<String>| EditOp::SetValues { block, id, values };
    if values.len() <= 1 {
        // The list only makes sense for several values: drop one the file already has, whatever the style,
        // so it does not keep naming the old artists.
        let mut ops = vec![set(block, id, values.to_vec())];
        if let Some((lb, lid)) = list
            && list_exists
        {
            ops.push(EditOp::RemoveId { block: lb, id: lid });
        }
        return ops;
    }
    let joined = || vec![mv.join(values)];
    let mut ops = match style {
        MultiValueStyle::Separate if block == TagKind::Id3v2 && stays_v23 => vec![set(block, id, joined())],
        MultiValueStyle::Separate => vec![set(block, id, values.to_vec())],
        MultiValueStyle::Joined | MultiValueStyle::JoinedWithList => vec![set(block, id, joined())],
    };
    // The list is written for the "joined with list" style, and kept up to date when the file already has one
    // (written by Picard, say), so it never contradicts the artist tag.
    if let Some((lb, lid)) = list
        && (style == MultiValueStyle::JoinedWithList || list_exists)
    {
        // ID3v2.3 cannot hold separate values even in the list: it gets the joined string too.
        let v = if lb == TagKind::Id3v2 && stays_v23 {
            joined()
        } else {
            values.to_vec()
        };
        ops.push(set(lb, lid, v));
    }
    ops
}

/// Whether saving `ops` has to turn an ID3v2.3 file into ID3v2.4: the profile says `id3v23 = "upgrade"` and an op
/// writes several separate values, which v2.3 cannot store.
pub fn needs_id3v24_upgrade(profile: &Profile, tags: &FileTags, ops: &[EditOp]) -> bool {
    use crate::profile::Id3v23Policy;
    profile.multi_value.id3v23 == Id3v23Policy::Upgrade
        && id3v2_version(tags) == Some(3)
        && ops
            .iter()
            .any(|o| matches!(o, EditOp::SetValues { block: TagKind::Id3v2, values, .. } if values.len() > 1))
}

/// The values an entry holds in a block, as text.
fn stored_values(tags: &FileTags, block: TagKind, id: &str) -> Vec<String> {
    tags.block(block)
        .map(|b| {
            b.entries
                .iter()
                .filter(|e| e.id.eq_ignore_ascii_case(id))
                .flat_map(|e| e.values.iter().filter_map(|v| v.as_text()))
                .collect()
        })
        .unwrap_or_default()
}

/// The values `field` holds in this file, each split on the profile's separators (so one stored value "a; b"
/// gives two). Empty when the file does not have the field.
pub fn split_field_values(profile: &Profile, tags: &FileTags, field: &str) -> Vec<String> {
    let Some((block, id)) = locate(profile, tags, field) else {
        return vec![];
    };
    stored_values(tags, block, &id)
        .iter()
        .flat_map(|v| crate::text::split_multi(v, &profile.split_separators))
        .collect()
}

/// Stage [`restyle_field_ops`] for `fields` in every file of `files`. Returns the number of files changed.
pub fn restyle_all(
    profile: &Profile,
    files: &BTreeMap<PathBuf, FileTags>,
    session: &mut EditSession,
    fields: &[&str],
) -> usize {
    let mut n = 0;
    for (path, tags) in files {
        let mut changed = false;
        for field in fields {
            let values = split_field_values(profile, tags, field);
            for op in restyle_field_ops(profile, tags, field, &values) {
                session.stage(path, op);
                changed = true;
            }
        }
        n += usize::from(changed);
    }
    n
}

/// Ops that store `field`'s values the way the profile says for this file, when the file stores them
/// differently now (e.g. one value "a; b" in a FLAC whose style is separate). Empty when nothing differs.
/// `values` are the field's separate values (one value that holds several names, already split).
pub fn restyle_field_ops(profile: &Profile, tags: &FileTags, field: &str, values: &[String]) -> Vec<EditOp> {
    if values.len() <= 1 {
        return vec![];
    }
    let ops = set_field_ops(profile, tags, field, values);
    let already = ops.iter().all(|op| match op {
        EditOp::SetValues { block, id, values } => stored_values(tags, *block, id) == *values,
        _ => true,
    });
    if already { vec![] } else { ops }
}

fn target_of(op: &EditOp) -> Option<(TagKind, String)> {
    match op {
        EditOp::SetValues { block, id, .. } | EditOp::RemoveId { block, id } => Some((*block, id.to_ascii_lowercase())),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EditSession {
    /// Staged ops per file, in the order they were made.
    pub staged: BTreeMap<PathBuf, Vec<EditOp>>,
    pub external: Vec<ExternalArtOp>,
}

impl EditSession {
    /// Stage an op. A later set/remove of the same id replaces the earlier one.
    pub fn stage(&mut self, path: &Path, op: EditOp) {
        let list = self.staged.entry(path.to_path_buf()).or_default();
        if let Some(t) = target_of(&op) {
            list.retain(|o| target_of(o).as_ref() != Some(&t));
        }
        list.push(op);
    }

    /// Stage `field = values` in every file of `files` that can hold it. Returns how many were staged.
    pub fn stage_field(
        &mut self,
        profile: &Profile,
        files: &[(&Path, &FileTags)],
        field: &str,
        values: &[String],
    ) -> usize {
        let mut n = 0;
        for (path, tags) in files {
            let ops = set_field_ops(profile, tags, field, values);
            if !ops.is_empty() {
                for op in ops {
                    self.stage(path, op);
                }
                n += 1;
            }
        }
        n
    }

    /// Drop the staged change of one id (back to what the file has).
    pub fn unstage(&mut self, path: &Path, block: TagKind, id: &str) {
        let t = (block, id.to_ascii_lowercase());
        if let Some(list) = self.staged.get_mut(path) {
            list.retain(|o| target_of(o).as_ref() != Some(&t));
            if list.is_empty() {
                self.staged.remove(path);
            }
        }
    }

    pub fn clear_file(&mut self, path: &Path) {
        self.staged.remove(path);
    }

    /// Files with staged changes.
    pub fn pending_files(&self) -> usize {
        self.staged.len()
    }

    /// Staged ops plus external artwork ops (what the header shows).
    pub fn pending_count(&self) -> usize {
        self.staged.values().map(Vec::len).sum::<usize>() + self.external.len()
    }

    pub fn is_dirty(&self) -> bool {
        self.pending_count() > 0
    }
}

/// The first number of a text such as `"3"`, `"03/12"` or `"2-03"`'s first part.
fn leading_number(text: &str) -> Option<u32> {
    text.split(['/', '-']).next().and_then(|s| s.trim().parse().ok())
}

/// The disc and track numbers a file has now: `(disc, track)`, 0 when missing.
pub fn current_numbers(profile: &Profile, tags: &FileTags) -> (u32, u32) {
    let get = |f: &str| {
        locate(profile, tags, f)
            .and_then(|(k, id)| tags.texts(k, &id).into_iter().next())
            .unwrap_or_default()
    };
    let combined = profile.numbering.layout == crate::profile::NumberingLayout::Combined;
    let track_text = get("tracknumber");
    let disc = if combined {
        track_text.split_once('-').and_then(|(d, _)| d.trim().parse().ok())
    } else {
        leading_number(&get("discnumber"))
    };
    let track = if combined {
        track_text.rsplit('-').next().and_then(|s| s.trim().parse().ok())
    } else {
        leading_number(&track_text)
    };
    (disc.unwrap_or(1), track.unwrap_or(0))
}

/// Stage the track and disc numbers that follow `layout`. A file whose disc and track number already
/// match keeps its tags exactly (no reformatting) unless `force`. Staged numbers that became equal to
/// the file's are dropped, so putting a track back where it was leaves no change.
pub fn apply_numbering(
    profile: &Profile,
    files: &BTreeMap<PathBuf, FileTags>,
    layout: &DiscLayout,
    session: &mut EditSession,
    force: bool,
) {
    let slots = layout.slots();
    let values = numbering::renumber(&slots, &profile.numbering, &BTreeMap::new());
    let multi_disc = slots.iter().any(|s| s.disc > 1);
    for s in &slots {
        let (Some(v), Some(tags)) = (values.get(&s.path), files.get(&s.path)) else {
            continue;
        };
        let (old_disc, old_track) = current_numbers(profile, tags);
        let kind = primary_block(tags).unwrap_or(TagKind::Vorbis);
        let has_disc_tag = locate(profile, tags, "discnumber").is_some_and(|(k, id)| !tags.texts(k, &id).is_empty());
        let same = (old_disc, old_track) == (s.disc, v.number);
        let one = [(s.path.as_path(), tags)];
        let fields = ["tracknumber", "discnumber"];
        if same && !force {
            for f in fields {
                if let Some((k, id)) = locate(profile, tags, f) {
                    session.unstage(&s.path, k, &id);
                }
            }
            continue;
        }
        let (track, disc, _) = numbering::for_kind(kind, v, &profile.numbering, s.disc);
        session.stage_field(profile, &one, "tracknumber", &[track]);
        match disc {
            Some(d) if multi_disc || has_disc_tag => {
                session.stage_field(profile, &one, "discnumber", &[d]);
            }
            // No disc number to write: drop one an earlier layout staged (a track moved to disc 2 and back).
            _ => {
                if let Some((k, id)) = locate(profile, tags, "discnumber") {
                    session.unstage(&s.path, k, &id);
                }
            }
        }
    }
}

/// The reference of picture `index` of the block (by content and occurrence).
fn picture_target(tags: &FileTags, kind: TagKind, index: usize) -> Option<PictureRef> {
    tagedit::picture_ref(tags.block(kind)?, index)
}

/// Make `image` the front cover (type 3) of each file: replace the existing front cover, else add one.
pub fn set_front_cover(session: &mut EditSession, files: &[(&Path, &FileTags)], image: &StagedImage) -> usize {
    let mut n = 0;
    for (path, tags) in files {
        let Some(kind) = primary_block(tags) else { continue };
        let Some(block) = tags.block(kind) else { continue };
        let existing = block.pictures.iter().position(|p| p.pic_type == 3);
        let op = match existing.and_then(|i| picture_target(tags, kind, i).map(|t| (i, t))) {
            Some((i, target)) => EditOp::ReplacePicture {
                block: kind,
                target,
                pic_type: 3,
                description: block.pictures[i].description.clone(),
                image: Some(image.clone()),
            },
            None => EditOp::AddPicture {
                block: kind,
                pic_type: 3,
                description: String::new(),
                image: image.clone(),
            },
        };
        session.stage_picture(path, op);
        n += 1;
    }
    n
}

/// Add a picture of `pic_type` to a file.
pub fn add_picture(session: &mut EditSession, path: &Path, tags: &FileTags, pic_type: u8, image: &StagedImage) -> bool {
    let Some(block) = primary_block(tags) else { return false };
    session.stage_picture(
        path,
        EditOp::AddPicture {
            block,
            pic_type,
            description: String::new(),
            image: image.clone(),
        },
    );
    true
}

/// Replace the bytes of picture `index`, keeping its type and description.
pub fn replace_picture(
    session: &mut EditSession,
    path: &Path,
    tags: &FileTags,
    index: usize,
    image: &StagedImage,
) -> bool {
    let Some(kind) = primary_block(tags) else { return false };
    let (Some(target), Some(pic)) = (
        picture_target(tags, kind, index),
        tags.block(kind).and_then(|b| b.pictures.get(index)),
    ) else {
        return false;
    };
    session.stage_picture(
        path,
        EditOp::ReplacePicture {
            block: kind,
            target,
            pic_type: pic.pic_type,
            description: pic.description.clone(),
            image: Some(image.clone()),
        },
    );
    true
}

/// What is staged for picture `index` of the file as read: nothing, a replacement, or a removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureStaged {
    Untouched,
    Replaced,
    Removed,
}

pub fn picture_staged(session: &EditSession, path: &Path, tags: &FileTags, index: usize) -> PictureStaged {
    let Some(kind) = primary_block(tags) else {
        return PictureStaged::Untouched;
    };
    let Some(target) = picture_target(tags, kind, index) else {
        return PictureStaged::Untouched;
    };
    for op in session.staged.get(path).into_iter().flatten() {
        match op {
            EditOp::ReplacePicture { target: t, .. } if *t == target => return PictureStaged::Replaced,
            EditOp::RemovePicture { target: t, .. } if *t == target => return PictureStaged::Removed,
            _ => {}
        }
    }
    PictureStaged::Untouched
}

/// Drop whatever is staged for picture `index` (undo a removal or replacement).
pub fn unstage_picture(session: &mut EditSession, path: &Path, tags: &FileTags, index: usize) {
    let Some(kind) = primary_block(tags) else { return };
    let Some(target) = picture_target(tags, kind, index) else {
        return;
    };
    if let Some(list) = session.staged.get_mut(path) {
        list.retain(|o| picture_key(o).as_ref() != Some(&(kind, target.clone())));
        if list.is_empty() {
            session.staged.remove(path);
        }
    }
}

/// Remove picture `index` (of the block holding the pictures) from a file.
pub fn remove_picture(session: &mut EditSession, path: &Path, tags: &FileTags, index: usize) -> bool {
    let Some(kind) = primary_block(tags) else { return false };
    let Some(target) = picture_target(tags, kind, index) else {
        return false;
    };
    session.stage_picture(path, EditOp::RemovePicture { block: kind, target });
    true
}

fn picture_key(op: &EditOp) -> Option<(TagKind, PictureRef)> {
    match op {
        EditOp::ReplacePicture { block, target, .. } | EditOp::RemovePicture { block, target } => {
            Some((*block, target.clone()))
        }
        _ => None,
    }
}

impl EditSession {
    /// Stage a picture op. A later op on the same picture replaces the earlier one (two replaces of the
    /// same picture would otherwise find it already gone), and a new front-cover add replaces an earlier one.
    pub fn stage_picture(&mut self, path: &Path, op: EditOp) {
        let list = self.staged.entry(path.to_path_buf()).or_default();
        if let Some(k) = picture_key(&op) {
            list.retain(|o| picture_key(o).as_ref() != Some(&k));
        }
        if let EditOp::AddPicture { block, pic_type: 3, .. } = &op {
            list.retain(|o| !matches!(o, EditOp::AddPicture { block: b, pic_type: 3, .. } if b == block));
        }
        list.push(op);
    }
}

/// Remove the front cover of a file: a newly chosen one that is only staged, and the one the file has (if any).
/// Returns whether anything changed.
pub fn remove_front_cover(session: &mut EditSession, path: &Path, tags: &FileTags) -> bool {
    let mut changed = false;
    if let Some(list) = session.staged.get_mut(path) {
        let before = list.len();
        list.retain(|o| !matches!(o, EditOp::AddPicture { pic_type: 3, .. }));
        changed = list.len() != before;
        if list.is_empty() {
            session.staged.remove(path);
        }
    }
    let front = primary_block(tags)
        .and_then(|k| tags.block(k))
        .and_then(|b| b.pictures.iter().position(|x| x.pic_type == 3));
    if let Some(i) = front {
        changed |= remove_picture(session, path, tags, i);
    }
    changed
}

/// One file's part of the save preview (TAGGING_SPEC §6.5).
#[derive(Debug, Clone, PartialEq)]
pub struct FilePreview {
    pub path: PathBuf,
    pub changes: Vec<Change>,
    /// Things the user must see before saving. Not errors.
    pub warnings: Vec<String>,
    /// Why this file cannot be saved (an op does not apply). The file is left out of the save.
    pub error: Option<String>,
}

fn describe(e: &ApplyError) -> String {
    match e {
        ApplyError::ReadOnlyBlock(_) | ApplyError::ReadOnlyEntry { .. } | ApplyError::ReadOnlyFile(_) => {
            "This file's tags can't be edited.".into()
        }
        ApplyError::PictureChanged => "The picture changed since it was loaded. Reopen the editor.".into(),
        ApplyError::InvalidValue { id, value, why } => format!("'{value}' isn't valid for {id}: {why}"),
    }
}

/// The preview of everything staged: for each file with staged ops, what changes and what to warn about.
/// Files whose ops produce no change are omitted.
pub fn preview(profile: &Profile, files: &BTreeMap<PathBuf, FileTags>, session: &EditSession) -> Vec<FilePreview> {
    let mut out = Vec::new();
    for (path, ops) in &session.staged {
        let Some(tags) = files.get(path) else { continue };
        let mut warnings = Vec::new();
        if let Some(w) = &tags.preservation_warning {
            warnings.push(w.clone());
        }
        if tags.block(TagKind::Id3v2).is_some_and(|b| b.version == Some(2)) {
            warnings.push("This file's ID3v2.2 tag will be upgraded to ID3v2.4.".into());
        }
        // An ID3v2.3 file the profile upgrades is a v2.4 tag when the ops are applied.
        let upgrade = needs_id3v24_upgrade(profile, tags, ops);
        let mut base = tags.clone();
        if upgrade {
            if let Some(b) = base.blocks.iter_mut().find(|b| b.kind == TagKind::Id3v2) {
                b.version = Some(4);
            }
            warnings.push("This file's ID3v2.3 tag will be saved as ID3v2.4 to store several separate values.".into());
        }
        match tagedit::apply(&base, ops) {
            Ok(after) => {
                let changes = tagedit::diff(tags, &after);
                if !changes.is_empty() {
                    out.push(FilePreview {
                        path: path.clone(),
                        changes,
                        warnings,
                        error: None,
                    });
                }
            }
            Err(e) => out.push(FilePreview {
                path: path.clone(),
                changes: vec![],
                warnings,
                error: Some(describe(&e)),
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tagmodel::{AudioFormat, NativeEntry, NativeValue, TagBlock};

    fn flac(entries: &[(&str, &str)]) -> FileTags {
        let mut b = TagBlock::new(TagKind::Vorbis);
        for (id, v) in entries {
            b.entries.push(NativeEntry {
                id: (*id).into(),
                values: vec![NativeValue::Text((*v).into())],
                editable: true,
            });
        }
        FileTags {
            format: AudioFormat::Flac,
            blocks: vec![b],
            read_only_reason: None,
            preservation_warning: None,
        }
    }

    fn mp3(entries: &[(&str, &str)], version: u8) -> FileTags {
        let mut b = TagBlock::new(TagKind::Id3v2);
        b.version = Some(version);
        for (id, v) in entries {
            b.entries.push(NativeEntry {
                id: (*id).into(),
                values: vec![NativeValue::Text((*v).into())],
                editable: true,
            });
        }
        FileTags {
            format: AudioFormat::Mp3,
            blocks: vec![b],
            read_only_reason: None,
            preservation_warning: None,
        }
    }

    fn mp4(entries: &[(&str, &str)]) -> FileTags {
        let mut b = TagBlock::new(TagKind::Mp4);
        for (id, v) in entries {
            b.entries.push(NativeEntry {
                id: (*id).into(),
                values: vec![NativeValue::Text((*v).into())],
                editable: true,
            });
        }
        FileTags {
            format: AudioFormat::Mp4,
            blocks: vec![b],
            read_only_reason: None,
            preservation_warning: None,
        }
    }

    fn two() -> Vec<String> {
        vec!["aldn".into(), "glaive".into()]
    }

    fn set(block: TagKind, id: &str, values: &[&str]) -> EditOp {
        EditOp::SetValues {
            block,
            id: id.into(),
            values: values.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn several_artists_are_written_as_the_profile_says_for_each_format() {
        let p = Profile::default();
        // FLAC: separate entries.
        assert_eq!(
            set_field_ops(&p, &flac(&[]), "artist", &two()),
            [set(TagKind::Vorbis, "ARTIST", &["aldn", "glaive"])]
        );
        // MP3 with ID3v2.4: separate values in one frame.
        assert_eq!(
            set_field_ops(&p, &mp3(&[], 4), "artist", &two()),
            [set(TagKind::Id3v2, "TPE1", &["aldn", "glaive"])]
        );
        // M4A: a joined entry for simple players plus the ARTISTS list.
        assert_eq!(
            set_field_ops(&p, &mp4(&[]), "artist", &two()),
            [
                set(TagKind::Mp4, "©ART", &["aldn; glaive"]),
                set(TagKind::Mp4, "----:com.apple.iTunes:ARTISTS", &["aldn", "glaive"]),
            ]
        );
        // ID3v2.3 never gets separate values, and never a "/" join.
        let ops = set_field_ops(&p, &mp3(&[], 3), "artist", &two());
        assert_eq!(
            ops,
            [
                set(TagKind::Id3v2, "TPE1", &["aldn; glaive"]),
                set(TagKind::Id3v2, "TXXX:ARTISTS", &["aldn; glaive"]),
            ]
        );
    }

    #[test]
    fn joined_style_and_other_fields() {
        let mut p = Profile::default();
        p.multi_value.flac = crate::profile::MultiValueStyle::Joined;
        p.multi_value.joined_with = " / ".into();
        assert_eq!(
            set_field_ops(&p, &flac(&[]), "artist", &two()),
            [set(TagKind::Vorbis, "ARTIST", &["aldn / glaive"])]
        );
        // Genre has no list counterpart: the list style falls back to a joined entry.
        let mut q = Profile::default();
        q.multi_value.mp4 = crate::profile::MultiValueStyle::JoinedWithList;
        assert_eq!(
            set_field_ops(&q, &mp4(&[]), "genre", &two()),
            [set(TagKind::Mp4, "©gen", &["aldn; glaive"])]
        );
        // One value is written as it is, whatever the style.
        assert_eq!(
            set_field_ops(&p, &flac(&[]), "artist", &["solo".to_string()]),
            [set(TagKind::Vorbis, "ARTIST", &["solo"])]
        );
    }

    #[test]
    fn going_back_to_one_artist_drops_a_stale_artists_list() {
        let p = Profile::default();
        let tags = mp4(&[("©ART", "a; b"), ("----:com.apple.iTunes:ARTISTS", "a")]);
        let ops = set_field_ops(&p, &tags, "artist", &["a".to_string()]);
        assert_eq!(
            ops,
            [
                set(TagKind::Mp4, "©ART", &["a"]),
                EditOp::RemoveId {
                    block: TagKind::Mp4,
                    id: "----:com.apple.iTunes:ARTISTS".into()
                },
            ]
        );
    }

    /// Regression: a list the file already had (written by Picard) kept the old names when the artists were
    /// edited under the "separate" style, or cleared.
    #[test]
    fn an_existing_artists_list_follows_the_artist_under_every_style() {
        let p = Profile::default(); // FLAC: separate
        let tags = flac(&[("ARTIST", "a"), ("ARTISTS", "a")]);
        assert_eq!(
            set_field_ops(&p, &tags, "artist", &two()),
            [
                set(TagKind::Vorbis, "ARTIST", &["aldn", "glaive"]),
                set(TagKind::Vorbis, "ARTISTS", &["aldn", "glaive"]),
            ]
        );
        let remove = EditOp::RemoveId {
            block: TagKind::Vorbis,
            id: "ARTISTS".into(),
        };
        assert_eq!(
            set_field_ops(&p, &tags, "artist", &[]),
            [set(TagKind::Vorbis, "ARTIST", &[]), remove.clone()]
        );
        assert_eq!(
            set_field_ops(&p, &tags, "artist", &["c".to_string()]),
            [set(TagKind::Vorbis, "ARTIST", &["c"]), remove]
        );
        // Without a list in the file, the separate style adds none.
        assert_eq!(
            set_field_ops(&p, &flac(&[]), "artist", &two()),
            [set(TagKind::Vorbis, "ARTIST", &["aldn", "glaive"])]
        );
    }

    /// Regression: with `id3v23 = "upgrade"` and the list style, the list was joined as if the file stayed
    /// ID3v2.3, so it was never upgraded.
    #[test]
    fn an_upgraded_id3v23_file_gets_a_separate_artists_list() {
        let mut p = Profile::default();
        p.multi_value.id3v23 = crate::profile::Id3v23Policy::Upgrade;
        p.multi_value.mp3 = crate::profile::MultiValueStyle::JoinedWithList;
        let tags = mp3(&[], 3);
        let ops = set_field_ops(&p, &tags, "artist", &two());
        assert_eq!(
            ops,
            [
                set(TagKind::Id3v2, "TPE1", &["aldn; glaive"]),
                set(TagKind::Id3v2, "TXXX:ARTISTS", &["aldn", "glaive"]),
            ]
        );
        assert!(needs_id3v24_upgrade(&p, &tags, &ops));
    }

    #[test]
    fn saved_values_split_again_when_read_back_with_the_default_profile() {
        use crate::text::split_multi;
        let p = Profile::default();
        for tags in [mp3(&[], 3), mp4(&[]), flac(&[])] {
            for op in set_field_ops(&p, &tags, "artist", &two()) {
                let EditOp::SetValues { values, id, .. } = op else {
                    continue;
                };
                if id.contains("ARTISTS") {
                    continue;
                }
                let read: Vec<String> = values
                    .iter()
                    .flat_map(|v| split_multi(v, &p.split_separators))
                    .collect();
                assert_eq!(read, two(), "{id}");
            }
        }
    }

    #[test]
    fn an_id3v23_file_is_upgraded_only_when_the_profile_says_so_and_values_need_it() {
        let mut p = Profile::default();
        let tags = mp3(&[], 3);
        p.multi_value.id3v23 = crate::profile::Id3v23Policy::Upgrade;
        let ops = set_field_ops(&p, &tags, "artist", &two());
        assert_eq!(
            ops,
            [set(TagKind::Id3v2, "TPE1", &["aldn", "glaive"])],
            "upgrade uses the mp3 style"
        );
        assert!(needs_id3v24_upgrade(&p, &tags, &ops));
        // One value fits ID3v2.3: no upgrade.
        let one = set_field_ops(&p, &tags, "artist", &["x".to_string()]);
        assert!(!needs_id3v24_upgrade(&p, &tags, &one));
        // Keep (default): never.
        assert!(!needs_id3v24_upgrade(&Profile::default(), &tags, &ops));
    }

    #[test]
    fn only_mp3_files_with_id3v23_are_flagged() {
        assert!(is_id3v23(&mp3(&[], 3)));
        assert!(!is_id3v23(&mp3(&[], 4)));
        assert!(!is_id3v23(&flac(&[("ARTIST", "x")])));
    }

    #[test]
    fn restyling_one_joined_value_into_separate_entries() {
        let p = Profile::default();
        let tags = flac(&[("ARTIST", "aldn; glaive")]);
        assert_eq!(
            restyle_field_ops(&p, &tags, "artist", &two()),
            [set(TagKind::Vorbis, "ARTIST", &["aldn", "glaive"])]
        );
        // Already stored separately: nothing to do.
        let mut sep = flac(&[]);
        sep.blocks[0].entries.push(NativeEntry {
            id: "ARTIST".into(),
            values: vec![NativeValue::Text("aldn".into()), NativeValue::Text("glaive".into())],
            editable: true,
        });
        assert!(restyle_field_ops(&p, &sep, "artist", &two()).is_empty());
    }

    #[test]
    fn a_field_resolves_per_format_and_keeps_the_stored_spelling() {
        let p = Profile::default();
        assert_eq!(locate(&p, &flac(&[]), "title"), Some((TagKind::Vorbis, "TITLE".into())));
        assert_eq!(
            locate(&p, &flac(&[("Title", "x")]), "title"),
            Some((TagKind::Vorbis, "Title".into()))
        );
        assert_eq!(locate(&p, &mp3(&[], 4), "title"), Some((TagKind::Id3v2, "TIT2".into())));
        assert_eq!(locate(&p, &flac(&[]), "unknown"), None);
    }

    #[test]
    fn mixed_values_are_reported_not_picked() {
        let p = Profile::default();
        let (a, b) = (flac(&[("ALBUM", "X")]), flac(&[("ALBUM", "Y")]));
        assert_eq!(field_state(&p, [&a, &a], "album"), FieldState::Same(vec!["X".into()]));
        assert_eq!(field_state(&p, [&a, &b], "album"), FieldState::Mixed { distinct: 2 });
        assert_eq!(field_state(&p, [&flac(&[])], "album"), FieldState::Absent);
        // A mp3 and a flac with the same album are the same value.
        assert_eq!(
            field_state(&p, [&a, &mp3(&[("TALB", "X")], 4)], "album"),
            FieldState::Same(vec!["X".into()])
        );
    }

    #[test]
    fn staging_one_field_in_mixed_formats_uses_each_files_own_id() {
        let p = Profile::default();
        let (fa, ma) = (flac(&[("ALBUM", "Old")]), mp3(&[("TALB", "Old")], 4));
        let (pa, pb) = (PathBuf::from("/a.flac"), PathBuf::from("/b.mp3"));
        let mut s = EditSession::default();
        assert_eq!(
            s.stage_field(&p, &[(&pa, &fa), (&pb, &ma)], "album", &["New".into()]),
            2
        );
        assert_eq!(s.pending_count(), 2);
        let files = BTreeMap::from([(pa.clone(), fa), (pb.clone(), ma)]);
        let prev = preview(&Profile::default(), &files, &s);
        assert_eq!(prev.len(), 2);
        assert!(matches!(&prev[0].changes[0], Change::Entry { id, new, .. } if id == "ALBUM" && new == &["New"]));
        assert!(matches!(&prev[1].changes[0], Change::Entry { id, .. } if id == "TALB"));
    }

    #[test]
    fn restaging_replaces_and_unstaging_restores() {
        let p = Profile::default();
        let (t, path) = (flac(&[("TITLE", "a")]), PathBuf::from("/a.flac"));
        let mut s = EditSession::default();
        s.stage_field(&p, &[(&path, &t)], "title", &["b".into()]);
        s.stage_field(&p, &[(&path, &t)], "title", &["c".into()]);
        assert_eq!(s.pending_count(), 1);
        assert!(s.is_dirty());
        s.unstage(&path, TagKind::Vorbis, "title");
        assert!(!s.is_dirty());
    }

    #[test]
    fn a_no_op_edit_is_not_previewed_and_a_bad_one_is_an_error() {
        let p = Profile::default();
        let (t, path) = (flac(&[("TITLE", "a")]), PathBuf::from("/a.flac"));
        let files = BTreeMap::from([(path.clone(), t.clone())]);
        let mut s = EditSession::default();
        s.stage_field(&p, &[(&path, &t)], "title", &["a".into()]);
        assert!(preview(&Profile::default(), &files, &s).is_empty());

        let mut ro = t;
        ro.blocks[0].editable = false;
        let files = BTreeMap::from([(path.clone(), ro)]);
        let mut s = EditSession::default();
        s.stage(
            &path,
            EditOp::SetValues {
                block: TagKind::Vorbis,
                id: "TITLE".into(),
                values: vec!["z".into()],
            },
        );
        assert!(preview(&Profile::default(), &files, &s)[0].error.is_some());
    }

    #[test]
    fn an_id3v22_file_warns_about_the_upgrade() {
        let p = Profile::default();
        let (t, path) = (mp3(&[("TT2", "a")], 2), PathBuf::from("/a.mp3"));
        let files = BTreeMap::from([(path.clone(), t.clone())]);
        let mut s = EditSession::default();
        s.stage_field(&p, &[(&path, &t)], "title", &["b".into()]);
        let prev = preview(&Profile::default(), &files, &s);
        assert!(prev[0].warnings.iter().any(|w| w.contains("ID3v2.2")), "{prev:?}");
    }

    fn image(sha: char) -> StagedImage {
        StagedImage {
            source: crate::tagedit::ImageSource::File("/x.png".into()),
            sha256: sha.to_string().repeat(64),
            len: 4,
            mime: "image/png".into(),
            width: Some(1),
            height: Some(1),
        }
    }

    #[test]
    fn reordering_stages_only_the_files_whose_numbers_change() {
        let p = Profile::default();
        let f = |t: &str, n: &str| flac(&[("TITLE", t), ("TRACKNUMBER", n)]);
        let files = BTreeMap::from([
            (PathBuf::from("a"), f("a", "1")),
            (PathBuf::from("b"), f("b", "2")),
            (PathBuf::from("c"), f("c", "3")),
        ]);
        let mut layout = DiscLayout {
            discs: vec![vec!["a".into(), "b".into(), "c".into()]],
        };
        let mut s = EditSession::default();
        apply_numbering(&p, &files, &layout, &mut s, false);
        assert!(
            !s.is_dirty(),
            "nothing moved, nothing staged (and no 1 -> 01 reformatting)"
        );
        layout.move_by(Path::new("c"), -1);
        apply_numbering(&p, &files, &layout, &mut s, false);
        assert_eq!(s.pending_files(), 2, "only b and c changed");
        layout.move_by(Path::new("c"), 1);
        apply_numbering(&p, &files, &layout, &mut s, false);
        assert!(!s.is_dirty(), "putting it back clears the staged numbers");
    }

    /// Regression: a disc number staged while a track sat on disc 2 stayed staged after it moved back to a
    /// one-disc layout, so Save wrote disc 2.
    #[test]
    fn moving_a_track_back_to_one_disc_drops_its_staged_disc_number() {
        let p = Profile::default();
        let f = |n: &str| flac(&[("TRACKNUMBER", n)]);
        let files = BTreeMap::from([
            (PathBuf::from("a"), f("1")),
            (PathBuf::from("b"), f("2")),
            (PathBuf::from("c"), f("3")),
        ]);
        let mut s = EditSession::default();
        let two_discs = DiscLayout {
            discs: vec![vec!["a".into(), "b".into()], vec!["c".into()]],
        };
        apply_numbering(&p, &files, &two_discs, &mut s, false);
        let has_disc = |s: &EditSession| {
            s.staged.get(Path::new("c")).is_some_and(|ops| {
                ops.iter()
                    .any(|o| matches!(o, EditOp::SetValues { id, .. } if id == "DISCNUMBER"))
            })
        };
        assert!(has_disc(&s));
        let one_disc = DiscLayout {
            discs: vec![vec!["a".into(), "c".into(), "b".into()]],
        };
        apply_numbering(&p, &files, &one_disc, &mut s, false);
        assert!(!has_disc(&s), "{:?}", s.staged.get(Path::new("c")));
    }

    #[test]
    fn a_second_disc_gets_disc_numbers() {
        let p = Profile::default();
        let files = BTreeMap::from([
            (PathBuf::from("a"), flac(&[("TRACKNUMBER", "1")])),
            (PathBuf::from("b"), flac(&[("TRACKNUMBER", "2")])),
        ]);
        let layout = DiscLayout {
            discs: vec![vec!["a".into()], vec!["b".into()]],
        };
        let mut s = EditSession::default();
        apply_numbering(&p, &files, &layout, &mut s, false);
        let ops = &s.staged[Path::new("b")];
        assert!(
            ops.iter()
                .any(|o| matches!(o, EditOp::SetValues { id, values, .. } if id == "DISCNUMBER" && values == &["2"])),
            "{ops:?}"
        );
        assert!(
            ops.iter()
                .any(|o| matches!(o, EditOp::SetValues { id, values, .. } if id == "TRACKNUMBER" && values == &["01"])),
            "{ops:?}"
        );
        assert_eq!(current_numbers(&p, &files[Path::new("b")]), (1, 2));
    }

    /// Regression: "Remove cover" left a newly chosen cover staged on a file that had none, so Save embedded it.
    #[test]
    fn removing_the_cover_drops_a_newly_chosen_one() {
        let p = Path::new("/a.flac");
        let tags = flac(&[]);
        let mut s = EditSession::default();
        set_front_cover(&mut s, &[(p, &tags)], &image('a'));
        assert!(s.is_dirty());
        assert!(remove_front_cover(&mut s, p, &tags));
        assert!(!s.is_dirty(), "{:?}", s.staged);
        assert!(!remove_front_cover(&mut s, p, &tags), "nothing left to remove");
    }

    #[test]
    fn a_cover_replaces_the_front_cover_or_is_added() {
        use crate::tagmodel::NativePicture;
        let p = Path::new("/a.flac");
        let mut with = flac(&[]);
        with.blocks[0].pictures.push(NativePicture {
            pic_type: 3,
            mime: "image/png".into(),
            description: "d".into(),
            width: None,
            height: None,
            len: 10,
            sha256: "e".repeat(64),
        });
        let without = flac(&[]);
        let mut s = EditSession::default();
        set_front_cover(&mut s, &[(p, &with)], &image('a'));
        assert!(
            matches!(&s.staged[p][0], EditOp::ReplacePicture { pic_type: 3, description, .. } if description == "d")
        );
        set_front_cover(&mut s, &[(p, &with)], &image('b'));
        assert_eq!(s.staged[p].len(), 1, "a second choice replaces the first");
        let q = Path::new("/b.flac");
        set_front_cover(&mut s, &[(q, &without)], &image('a'));
        set_front_cover(&mut s, &[(q, &without)], &image('b'));
        assert!(matches!(&s.staged[q][..], [EditOp::AddPicture { image, .. }] if image.sha256.starts_with('b')));
        assert_eq!(picture_staged(&s, p, &with, 0), PictureStaged::Replaced);
        assert!(remove_picture(&mut s, p, &with, 0));
        assert_eq!(picture_staged(&s, p, &with, 0), PictureStaged::Removed);
        assert!(matches!(&s.staged[p][..], [EditOp::RemovePicture { .. }]));
        let mut s2 = s.clone();
        unstage_picture(&mut s2, p, &with, 0);
        assert_eq!(picture_staged(&s2, p, &with, 0), PictureStaged::Untouched);
        assert!(add_picture(&mut s2, p, &with, 4, &image('c')) && replace_picture(&mut s2, p, &with, 0, &image('d')));
        let files = BTreeMap::from([(p.to_path_buf(), with)]);
        // The edits apply cleanly and the preview shows the picture going away.
        let prev = preview(&Profile::default(), &files, &s);
        assert!(prev[0].error.is_none(), "{prev:?}");
    }

    #[test]
    fn restyle_all_converts_only_the_files_that_differ() {
        let p = Profile::default();
        let mut files = BTreeMap::new();
        files.insert(PathBuf::from("/a.flac"), flac(&[("ARTIST", "aldn; glaive")]));
        files.insert(PathBuf::from("/b.flac"), flac(&[("ARTIST", "solo")]));
        files.insert(PathBuf::from("/c.m4a"), mp4(&[("©ART", "aldn; glaive")]));
        let mut session = EditSession::default();
        let n = restyle_all(&p, &files, &mut session, &["artist", "albumartist"]);
        assert_eq!(n, 2, "the single-artist file is left alone");
        assert!(!session.staged.contains_key(Path::new("/b.flac")));
        assert_eq!(
            session.staged[Path::new("/a.flac")],
            [set(TagKind::Vorbis, "ARTIST", &["aldn", "glaive"])]
        );
        // M4A: the joined entry stays and the ARTISTS list is added.
        assert!(session.staged[Path::new("/c.m4a")].contains(&set(
            TagKind::Mp4,
            "----:com.apple.iTunes:ARTISTS",
            &["aldn", "glaive"]
        )));
    }
}
