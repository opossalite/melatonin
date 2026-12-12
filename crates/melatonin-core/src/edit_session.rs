//! The tag editor's in-memory session (docs/TAGGING_PLAN.md T5.1, TAGGING_SPEC §6).
//!
//! Plain data and pure functions: the UI holds an [`EditSession`], stages [`EditOp`]s into it and shows
//! previews from it; nothing touches a file until the user saves (the service does that).
//!
//! STATUS: done and tested.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::profile::Profile;
use crate::tagedit::{self, ApplyError, Change, EditOp, ExternalArtOp, FieldState};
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
pub fn set_field_op(profile: &Profile, tags: &FileTags, field: &str, values: &[String]) -> Option<EditOp> {
    let (block, id) = locate(profile, tags, field)?;
    Some(EditOp::SetValues {
        block,
        id,
        values: values.to_vec(),
    })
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
            if let Some(op) = set_field_op(profile, tags, field, values) {
                self.stage(path, op);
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
pub fn preview(files: &BTreeMap<PathBuf, FileTags>, session: &EditSession) -> Vec<FilePreview> {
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
        match tagedit::apply(tags, ops) {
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
        let prev = preview(&files, &s);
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
        assert!(preview(&files, &s).is_empty());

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
        assert!(preview(&files, &s)[0].error.is_some());
    }

    #[test]
    fn an_id3v22_file_warns_about_the_upgrade() {
        let p = Profile::default();
        let (t, path) = (mp3(&[("TT2", "a")], 2), PathBuf::from("/a.mp3"));
        let files = BTreeMap::from([(path.clone(), t.clone())]);
        let mut s = EditSession::default();
        s.stage_field(&p, &[(&path, &t)], "title", &["b".into()]);
        let prev = preview(&files, &s);
        assert!(prev[0].warnings.iter().any(|w| w.contains("ID3v2.2")), "{prev:?}");
    }
}
