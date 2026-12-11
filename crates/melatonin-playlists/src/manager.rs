//! Playlist editing with managed files and external-playlist overrides.
//!
//! The manager keeps an in-memory copy of the override bookkeeping. Every mutating
//! call returns the [`OverrideChange`]s the caller must persist to the DB (the manager
//! has no DB handle, which keeps it testable).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use melatonin_core::fs_safety::{AppFs, SafetyError, UserAuthorization, is_playlist_file};
use melatonin_core::m3u::{
    self, ExtInf, M3uEntry, M3uPlaylist, content_hash, is_remote, make_location, resolve_location,
};
use melatonin_storage::PlaylistOverrideRow;

use crate::io::{read_m3u, sanitize_name};

const ORIGIN: &str = "#MELATONIN-ORIGIN:";
const BASE: &str = "#MELATONIN-BASE:";

static NEXT_UID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, thiserror::Error)]
pub enum PlaylistError {
    #[error("{0}")]
    InvalidName(&'static str),
    #[error("a playlist or folder named “{0}” already exists here")]
    NameTaken(String),
    #[error("this operation is only possible for playlists in the managed folder")]
    NotManaged,
    #[error("the original playlist changed since you started editing it; resolve the conflict first")]
    Conflict,
    #[error("the original playlist no longer exists")]
    OriginalMissing,
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Write(#[from] SafetyError),
}

/// One playlist row. `uid` is an in-memory identity for drag-and-drop and removal
/// (the same file may appear several times in a playlist).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistEntry {
    pub uid: u64,
    /// Resolved absolute path. None for remote streams.
    pub path: Option<PathBuf>,
    /// Location as written in the file (kept for round-tripping).
    pub location: String,
    pub extinf: Option<ExtInf>,
    pub extra_lines: Vec<String>,
}

impl PlaylistEntry {
    pub fn from_path(path: PathBuf) -> Self {
        Self {
            uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
            location: path.to_string_lossy().into_owned(),
            path: Some(path),
            extinf: None,
            extra_lines: vec![],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadedPlaylist {
    /// Identity: the original file.
    pub original: PathBuf,
    /// The file actually read (override or original).
    pub backing: PathBuf,
    pub name: String,
    pub managed: bool,
    pub has_override: bool,
    pub conflict: bool,
    /// Header lines (`#PLAYLIST:` …) excluding Melatonin directives.
    pub header: Vec<String>,
    pub entries: Vec<PlaylistEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OverrideChange {
    Upsert(PlaylistOverrideRow),
    Remove(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Keep the override and accept the new original as its base.
    KeepMine,
    /// Discard the override and use the changed original.
    TakeTheirs,
}

pub struct PlaylistManager {
    fs: AppFs,
    managed_dir: PathBuf,
    overrides_dir: PathBuf,
    prefer_relative: bool,
    overrides: HashMap<PathBuf, PlaylistOverrideRow>,
}

impl PlaylistManager {
    pub fn new(
        fs: AppFs,
        managed_dir: PathBuf,
        overrides_dir: PathBuf,
        prefer_relative: bool,
        rows: Vec<PlaylistOverrideRow>,
    ) -> Self {
        Self {
            fs,
            managed_dir,
            overrides_dir,
            prefer_relative,
            overrides: rows.into_iter().map(|r| (r.original.clone(), r)).collect(),
        }
    }

    pub fn managed_dir(&self) -> &Path {
        &self.managed_dir
    }

    /// Originals that currently have an override (edited external playlists).
    pub fn overridden_originals(&self) -> Vec<PathBuf> {
        self.overrides.keys().cloned().collect()
    }

    pub fn is_managed(&self, path: &Path) -> bool {
        path.starts_with(&self.managed_dir)
    }

    pub fn override_for(&self, original: &Path) -> Option<&PlaylistOverrideRow> {
        self.overrides.get(original)
    }

    /// The file to show in "Open file location": managed file, override if any, else original.
    pub fn backing_file(&self, original: &Path) -> PathBuf {
        self.overrides
            .get(original)
            .map(|r| r.override_file.clone())
            .unwrap_or_else(|| original.to_path_buf())
    }

    /// True if the original changed since the override was made (or vanished).
    pub fn has_conflict(&self, original: &Path) -> bool {
        match self.overrides.get(original) {
            None => false,
            Some(row) => match std::fs::read(original) {
                Ok(bytes) => content_hash(&bytes) != row.base_hash,
                Err(_) => true,
            },
        }
    }

    pub fn load(&self, original: &Path) -> Result<LoadedPlaylist, PlaylistError> {
        let managed = self.is_managed(original);
        let ov = if managed { None } else { self.overrides.get(original) };
        let backing = ov
            .map(|r| r.override_file.clone())
            .unwrap_or_else(|| original.to_path_buf());
        let (doc, _) = read_m3u(&backing).map_err(|source| PlaylistError::Read {
            path: backing.clone(),
            source,
        })?;
        // Relative locations resolve against the ORIGINAL's dir. Override files only hold
        // absolute paths, but older or hand-edited ones might not.
        let base_dir = original.parent().unwrap_or(Path::new("/"));
        let entries = doc
            .entries
            .iter()
            .map(|e| PlaylistEntry {
                uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
                path: resolve_location(&e.location, base_dir),
                location: e.location.clone(),
                extinf: e.extinf.clone(),
                extra_lines: e.extra_lines.clone(),
            })
            .collect();
        let playlist_name = doc
            .header
            .iter()
            .find_map(|h| h.strip_prefix("#PLAYLIST:").map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty() && ov.is_some());
        Ok(LoadedPlaylist {
            original: original.to_path_buf(),
            name: playlist_name.unwrap_or_else(|| file_stem(original)),
            managed,
            has_override: ov.is_some(),
            conflict: ov.is_some() && self.has_conflict(original),
            header: doc
                .header
                .into_iter()
                .filter(|h| !h.starts_with("#MELATONIN-"))
                .collect(),
            entries,
            backing,
        })
    }

    /// Persist an edited entry list. Managed playlists are rewritten in place. External
    /// ones go to their override, which is created on the first edit.
    pub fn save(
        &mut self,
        pl: &LoadedPlaylist,
        entries: &[PlaylistEntry],
    ) -> Result<Option<OverrideChange>, PlaylistError> {
        if pl.managed {
            let dir = pl.original.parent().unwrap_or(Path::new("/"));
            let doc = self.build_doc(&pl.header, entries, |p| make_location(p, dir, self.prefer_relative));
            self.fs.write_atomic(&pl.original, m3u::serialize(&doc).as_bytes())?;
            return Ok(None);
        }
        self.write_override(&pl.original, &pl.header, entries)
    }

    fn write_override(
        &mut self,
        original: &Path,
        header: &[String],
        entries: &[PlaylistEntry],
    ) -> Result<Option<OverrideChange>, PlaylistError> {
        let (row, change) = match self.overrides.get(original) {
            Some(r) => (r.clone(), None),
            None => {
                let bytes = std::fs::read(original).map_err(|source| PlaylistError::Read {
                    path: original.to_path_buf(),
                    source,
                })?;
                let row = PlaylistOverrideRow {
                    original: original.to_path_buf(),
                    override_file: self.override_path_for(original),
                    base_hash: content_hash(&bytes),
                };
                (row.clone(), Some(OverrideChange::Upsert(row)))
            }
        };
        let mut hdr = vec![
            format!("{ORIGIN}{}", m3u::make_location(original, Path::new("/"), false)),
            format!("{BASE}{}", row.base_hash),
        ];
        hdr.extend(header.iter().cloned());
        // Absolute paths: the override must work from its own location and in other players.
        let doc = self.build_doc(&hdr, entries, |p| make_location(p, Path::new("/"), false));
        self.fs.create_dir_all(&self.overrides_dir)?;
        self.fs
            .write_atomic(&row.override_file, m3u::serialize(&doc).as_bytes())?;
        self.overrides.insert(original.to_path_buf(), row);
        Ok(change)
    }

    fn build_doc(&self, header: &[String], entries: &[PlaylistEntry], loc: impl Fn(&Path) -> String) -> M3uPlaylist {
        M3uPlaylist {
            header: header.to_vec(),
            entries: entries
                .iter()
                .map(|e| M3uEntry {
                    location: match &e.path {
                        Some(p) if !is_remote(&e.location) => loc(p),
                        _ => e.location.clone(),
                    },
                    extinf: e.extinf.clone(),
                    extra_lines: e.extra_lines.clone(),
                })
                .collect(),
            trailer: vec![],
        }
    }

    fn override_path_for(&self, original: &Path) -> PathBuf {
        let stem = file_stem(original);
        let safe: String = stem
            .chars()
            .map(|c| if c == '/' || c.is_control() { '_' } else { c })
            .take(80)
            .collect();
        let h = &content_hash(original.as_os_str().as_encoded_bytes())[..12];
        self.overrides_dir.join(format!("{safe}-{h}.m3u8"))
    }

    /// Drop the override and return to the original (spec: "Can be discarded").
    pub fn discard_override(&mut self, original: &Path) -> Result<Option<OverrideChange>, PlaylistError> {
        let Some(row) = self.overrides.remove(original) else {
            return Ok(None);
        };
        if row.override_file.exists() {
            self.fs.remove_file(&row.override_file)?;
        }
        Ok(Some(OverrideChange::Remove(original.to_path_buf())))
    }

    /// Explicit user action: write the override's contents to the original file, then
    /// drop the override. Refuses when the original changed meanwhile (resolve first).
    pub fn copy_back(
        &mut self,
        original: &Path,
        auth: UserAuthorization,
    ) -> Result<Option<OverrideChange>, PlaylistError> {
        if self.has_conflict(original) {
            return Err(if original.exists() {
                PlaylistError::Conflict
            } else {
                PlaylistError::OriginalMissing
            });
        }
        let pl = self.load(original)?;
        let (orig_doc, _) = read_m3u(original).map_err(|source| PlaylistError::Read {
            path: original.to_path_buf(),
            source,
        })?;
        // Keep the original's path style: relative if most of its local entries were relative.
        let local: Vec<_> = orig_doc.entries.iter().filter(|e| !is_remote(&e.location)).collect();
        let relative = local
            .iter()
            .filter(|e| !e.location.starts_with('/') && !e.location.starts_with("file:"))
            .count()
            * 2
            >= local.len();
        let dir = original.parent().unwrap_or(Path::new("/"));
        let doc = self.build_doc(&pl.header, &pl.entries, |p| make_location(p, dir, relative));
        self.fs
            .overwrite_external_playlist(original, m3u::serialize(&doc).as_bytes(), auth)?;
        self.discard_override(original)
    }

    /// Resolve a conflict between an override and a changed original.
    pub fn resolve_conflict(
        &mut self,
        original: &Path,
        how: Resolution,
    ) -> Result<Option<OverrideChange>, PlaylistError> {
        match how {
            Resolution::TakeTheirs => self.discard_override(original),
            Resolution::KeepMine => {
                let bytes = std::fs::read(original).map_err(|source| PlaylistError::Read {
                    path: original.to_path_buf(),
                    source,
                })?;
                let Some(row) = self.overrides.get_mut(original) else {
                    return Ok(None);
                };
                row.base_hash = content_hash(&bytes);
                let row = row.clone();
                // Rewrite the override so its #MELATONIN-BASE matches.
                let pl = self.load(original)?;
                self.write_override(original, &pl.header, &pl.entries)?;
                Ok(Some(OverrideChange::Upsert(row)))
            }
        }
    }

    // ---------------------------------------------------------------- managed tree ops

    fn ensure_managed_dir(&self, dir: &Path) -> Result<(), PlaylistError> {
        if !self.is_managed(dir) && dir != self.managed_dir {
            return Err(PlaylistError::NotManaged);
        }
        Ok(())
    }

    pub fn create_playlist(
        &self,
        folder: &Path,
        name: &str,
        entries: &[PlaylistEntry],
    ) -> Result<PathBuf, PlaylistError> {
        self.ensure_managed_dir(folder)?;
        let name = sanitize_name(name).map_err(PlaylistError::InvalidName)?;
        self.fs.create_dir_all(folder)?;
        let path = folder.join(format!("{name}.m3u8"));
        if path.exists() {
            return Err(PlaylistError::NameTaken(name));
        }
        let doc = self.build_doc(&[], entries, |p| make_location(p, folder, self.prefer_relative));
        self.fs
            .create_new(&path, m3u::serialize(&doc).as_bytes())
            .map_err(|e| match e {
                SafetyError::Io { ref source, .. } if source.kind() == std::io::ErrorKind::AlreadyExists => {
                    PlaylistError::NameTaken(name.clone())
                }
                e => e.into(),
            })?;
        Ok(path)
    }

    pub fn create_folder(&self, parent: &Path, name: &str) -> Result<PathBuf, PlaylistError> {
        self.ensure_managed_dir(parent)?;
        let name = sanitize_name(name).map_err(PlaylistError::InvalidName)?;
        let path = parent.join(&name);
        if path.exists() {
            return Err(PlaylistError::NameTaken(name));
        }
        self.fs.create_dir_all(&path)?;
        Ok(path)
    }

    /// Rename. Managed: renames the file or folder. External: sets `#PLAYLIST:` in the
    /// override (the original file is never renamed).
    pub fn rename(&mut self, path: &Path, new_name: &str) -> Result<(PathBuf, Option<OverrideChange>), PlaylistError> {
        let name = sanitize_name(new_name).map_err(PlaylistError::InvalidName)?;
        if self.is_managed(path) {
            let parent = path.parent().unwrap_or(&self.managed_dir);
            let target = if is_playlist_file(path) {
                parent.join(format!("{name}.m3u8"))
            } else {
                parent.join(&name)
            };
            if target == path {
                return Ok((target, None));
            }
            if target.exists() {
                return Err(PlaylistError::NameTaken(name));
            }
            self.fs.rename_no_clobber(path, &target)?;
            return Ok((target, None));
        }
        let pl = self.load(path)?;
        let mut header: Vec<String> = pl.header.into_iter().filter(|h| !h.starts_with("#PLAYLIST:")).collect();
        header.insert(0, format!("#PLAYLIST:{name}"));
        let change = self.write_override(path, &header, &pl.entries)?;
        Ok((path.to_path_buf(), change))
    }

    /// Move a managed playlist or folder into another managed folder.
    pub fn move_into(&self, path: &Path, folder: &Path) -> Result<PathBuf, PlaylistError> {
        if !self.is_managed(path) {
            return Err(PlaylistError::NotManaged);
        }
        self.ensure_managed_dir(folder)?;
        let target = folder.join(path.file_name().unwrap_or_default());
        if target.exists() {
            return Err(PlaylistError::NameTaken(file_stem(path)));
        }
        if folder.starts_with(path) {
            return Err(PlaylistError::InvalidName("cannot move a folder into itself"));
        }
        self.fs.rename_no_clobber(path, &target)?;
        Ok(target)
    }

    /// Save any playlist (e.g. an external one with its override) as a new managed playlist.
    pub fn save_as_managed(&self, pl: &LoadedPlaylist, folder: &Path, name: &str) -> Result<PathBuf, PlaylistError> {
        self.create_playlist(folder, name, &pl.entries)
    }

    /// Import an `.m3u`/`.m3u8`/`.pls` file chosen by the user as a NEW managed playlist in
    /// `folder` (the source is only read). Relative entries resolve against the source's
    /// directory. The name is the source's file stem, made unique with " (2)", " (3)" …
    pub fn import(&self, source: &Path, folder: &Path) -> Result<PathBuf, PlaylistError> {
        let is_pls = source
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pls"));
        let doc = if is_pls {
            let bytes = std::fs::read(source).map_err(|source_err| PlaylistError::Read {
                path: source.to_path_buf(),
                source: source_err,
            })?;
            crate::io::parse_pls(&crate::io::decode(&bytes, source))
        } else {
            read_m3u(source)
                .map_err(|source_err| PlaylistError::Read {
                    path: source.to_path_buf(),
                    source: source_err,
                })?
                .0
        };
        let base_dir = source.parent().unwrap_or(Path::new("/"));
        let entries: Vec<PlaylistEntry> = doc
            .entries
            .iter()
            .map(|e| PlaylistEntry {
                uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
                path: resolve_location(&e.location, base_dir),
                location: e.location.clone(),
                extinf: e.extinf.clone(),
                extra_lines: e.extra_lines.clone(),
            })
            .collect();
        let stem = sanitize_name(&file_stem(source)).unwrap_or_else(|_| "Imported playlist".into());
        for n in 1..=999 {
            let name = if n == 1 { stem.clone() } else { format!("{stem} ({n})") };
            match self.create_playlist(folder, &name, &entries) {
                Err(PlaylistError::NameTaken(_)) => continue,
                other => return other,
            }
        }
        Err(PlaylistError::NameTaken(stem))
    }

    /// Delete a managed playlist, or an EMPTY managed folder. External playlists cannot
    /// be deleted, only their override discarded.
    pub fn delete(&self, path: &Path) -> Result<(), PlaylistError> {
        if !self.is_managed(path) || path == self.managed_dir {
            return Err(PlaylistError::NotManaged);
        }
        if path.is_dir() {
            self.fs.remove_empty_dir(path)?;
        } else {
            self.fs.remove_file(path)?;
        }
        Ok(())
    }
}

fn file_stem(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_core::paths::AppPaths;

    struct Fx {
        _t: tempfile::TempDir,
        mgr: PlaylistManager,
        music: PathBuf,
        managed: PathBuf,
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        let managed = paths.default_managed_playlists_dir();
        fs.create_dir_all(&managed).unwrap();
        fs.set_managed_playlist_dirs(std::slice::from_ref(&managed));
        let music = t.path().join("music");
        std::fs::create_dir_all(music.join("Playlists")).unwrap();
        std::fs::create_dir_all(music.join("A")).unwrap();
        let mgr = PlaylistManager::new(fs, managed.clone(), paths.playlist_overrides_dir(), true, vec![]);
        Fx {
            _t: t,
            mgr,
            music,
            managed,
        }
    }

    #[test]
    fn managed_create_edit_rename_move_delete() {
        let mut f = fx();
        let track = f.music.join("A/01.flac");
        let p = f
            .mgr
            .create_playlist(&f.managed, "Mix", &[PlaylistEntry::from_path(track.clone())])
            .unwrap();
        assert!(matches!(
            f.mgr.create_playlist(&f.managed, "Mix", &[]),
            Err(PlaylistError::NameTaken(_))
        ));
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("../../music/A/01.flac"), "{text}");

        let pl = f.mgr.load(&p).unwrap();
        assert_eq!(pl.entries[0].path.as_deref(), Some(track.as_path()));
        let mut entries = pl.entries.clone();
        entries.push(PlaylistEntry::from_path(f.music.join("A/02.flac")));
        assert_eq!(f.mgr.save(&pl, &entries).unwrap(), None);
        assert_eq!(f.mgr.load(&p).unwrap().entries.len(), 2);

        let (p2, _) = f.mgr.rename(&p, "Road Mix").unwrap();
        assert!(p2.ends_with("Road Mix.m3u8") && p2.exists() && !p.exists());
        let folder = f.mgr.create_folder(&f.managed, "Rock").unwrap();
        let moved = f.mgr.move_into(&p2, &folder).unwrap();
        assert!(moved.exists());
        assert!(f.mgr.delete(&folder).is_err(), "non-empty folder must not be deleted");
        f.mgr.delete(&moved).unwrap();
        f.mgr.delete(&folder).unwrap();
    }

    #[test]
    fn external_edits_go_to_override_and_original_is_untouched() {
        let mut f = fx();
        let orig = f.music.join("Playlists/Ext.m3u");
        std::fs::write(&orig, "#EXTM3U\n../A/01.flac\n../A/02.flac\n").unwrap();
        let before = std::fs::read(&orig).unwrap();

        let pl = f.mgr.load(&orig).unwrap();
        assert!(!pl.managed && !pl.has_override);
        let mut entries = pl.entries.clone();
        entries.reverse();
        let change = f.mgr.save(&pl, &entries).unwrap();
        assert!(matches!(change, Some(OverrideChange::Upsert(_))));
        assert_eq!(std::fs::read(&orig).unwrap(), before, "original must not change");

        let pl2 = f.mgr.load(&orig).unwrap();
        assert!(pl2.has_override && !pl2.conflict);
        assert_eq!(pl2.entries[0].path, Some(f.music.join("A/02.flac")));
        let ov = std::fs::read_to_string(&pl2.backing).unwrap();
        assert!(ov.contains(ORIGIN) && ov.contains(BASE));

        // Rename sets #PLAYLIST in the override only.
        f.mgr.rename(&orig, "Renamed").unwrap();
        assert_eq!(f.mgr.load(&orig).unwrap().name, "Renamed");
        assert!(orig.exists());

        // Copy back (explicit) keeps relative style, then the override disappears.
        f.mgr
            .copy_back(&orig, UserAuthorization::user_requested("test"))
            .unwrap();
        let text = std::fs::read_to_string(&orig).unwrap();
        assert!(
            text.find("../A/02.flac").unwrap() < text.find("../A/01.flac").unwrap(),
            "{text}"
        );
        assert!(f.mgr.override_for(&orig).is_none());
    }

    #[test]
    fn conflicts_are_detected_and_resolved() {
        let mut f = fx();
        let orig = f.music.join("Playlists/C.m3u8");
        std::fs::write(&orig, "a.flac\n").unwrap();
        let pl = f.mgr.load(&orig).unwrap();
        f.mgr.save(&pl, &[]).unwrap();
        assert!(!f.mgr.has_conflict(&orig));

        std::fs::write(&orig, "a.flac\nb.flac\n").unwrap();
        assert!(f.mgr.load(&orig).unwrap().conflict);
        assert!(matches!(
            f.mgr.copy_back(&orig, UserAuthorization::user_requested("t")),
            Err(PlaylistError::Conflict)
        ));
        f.mgr.resolve_conflict(&orig, Resolution::KeepMine).unwrap();
        assert!(!f.mgr.has_conflict(&orig));
        assert_eq!(f.mgr.load(&orig).unwrap().entries.len(), 0, "override content kept");

        std::fs::write(&orig, "c.flac\n").unwrap();
        f.mgr.resolve_conflict(&orig, Resolution::TakeTheirs).unwrap();
        assert_eq!(f.mgr.load(&orig).unwrap().entries.len(), 1);
    }

    #[test]
    fn external_cannot_be_deleted_or_moved() {
        let f = fx();
        let orig = f.music.join("Playlists/X.m3u8");
        std::fs::write(&orig, "").unwrap();
        assert!(matches!(f.mgr.delete(&orig), Err(PlaylistError::NotManaged)));
        assert!(matches!(
            f.mgr.move_into(&orig, &f.managed),
            Err(PlaylistError::NotManaged)
        ));
        assert!(orig.exists());
    }

    #[test]
    fn import_m3u_and_pls_keeps_entries_and_uniquifies_names() {
        let f = fx();
        let src = f.music.join("Imported.m3u");
        std::fs::write(
            &src,
            "#EXTM3U\n#EXTINF:100,A - One\nA/01.flac\nhttp://example.com/stream\n",
        )
        .unwrap();
        let p1 = f.mgr.import(&src, &f.managed).unwrap();
        let p2 = f.mgr.import(&src, &f.managed).unwrap();
        assert_eq!(p1.file_name().unwrap(), "Imported.m3u8");
        assert_eq!(p2.file_name().unwrap(), "Imported (2).m3u8");
        let pl = f.mgr.load(&p1).unwrap();
        assert_eq!(pl.entries.len(), 2);
        assert_eq!(pl.entries[0].path.as_deref(), Some(f.music.join("A/01.flac").as_path()));
        assert_eq!(pl.entries[0].extinf.as_ref().unwrap().title, "A - One");
        assert!(pl.entries[1].path.is_none(), "remote stream stays a stream");

        let pls = f.music.join("Old.pls");
        std::fs::write(&pls, "[playlist]\nFile1=A/02.flac\nTitle1=Two\nNumberOfEntries=1\n").unwrap();
        let p3 = f.mgr.import(&pls, &f.managed).unwrap();
        assert_eq!(f.mgr.load(&p3).unwrap().entries.len(), 1);
        // Sources are untouched.
        assert!(std::fs::read_to_string(&src).unwrap().starts_with("#EXTM3U"));
        // Imports only go to managed folders.
        assert!(matches!(
            f.mgr.import(&src, &f.music.join("Playlists")),
            Err(PlaylistError::NotManaged)
        ));
    }

    /// Malformed playlist files must neither break discovery nor crash loading: binary junk,
    /// invalid UTF-8 / Latin-1, an empty file, a directory named like a playlist, a NUL-filled
    /// line, a broken `.pls`.
    #[test]
    fn malformed_files_never_break_discovery_or_loading() {
        let f = fx();
        let dir = f.music.join("Playlists");
        std::fs::write(dir.join("good.m3u8"), "#EXTM3U\n../A/01.flac\n").unwrap();
        std::fs::write(
            dir.join("junk.m3u8"),
            [0u8, 159, 146, 150, 0, 0xFF, 0xFE, b'\n', 0, 1, 2],
        )
        .unwrap();
        std::fs::write(dir.join("latin1.m3u"), b"#EXTM3U\nCaf\xe9/01.flac\n").unwrap();
        std::fs::write(dir.join("empty.m3u8"), "").unwrap();
        std::fs::write(
            dir.join("broken.pls"),
            "[playlist]\nFile1=\nNumberOfEntries=banana\nFile=\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("long.m3u8"),
            format!("#EXTINF:{}\n{}\n", "9".repeat(5000), "x/".repeat(5000)),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("folder.m3u8")).unwrap();

        let nodes = crate::discovery::discover(&[crate::discovery::PlaylistRoot {
            path: dir.clone(),
            kind: crate::discovery::RootKind::External,
        }]);
        assert!(
            crate::discovery::find(&nodes, &dir.join("good.m3u8")).is_some(),
            "the good playlist must still be listed"
        );
        for name in [
            "good.m3u8",
            "junk.m3u8",
            "latin1.m3u",
            "empty.m3u8",
            "broken.pls",
            "long.m3u8",
        ] {
            // Ok with whatever could be read, or a plain error: never a panic.
            let _ = f.mgr.load(&dir.join(name));
        }
        assert_eq!(f.mgr.load(&dir.join("good.m3u8")).unwrap().entries.len(), 1);
        assert_eq!(f.mgr.load(&dir.join("empty.m3u8")).unwrap().entries.len(), 0);
        let latin = f.mgr.load(&dir.join("latin1.m3u")).unwrap();
        assert!(
            latin.entries[0]
                .path
                .as_ref()
                .unwrap()
                .to_string_lossy()
                .contains("Caf\u{e9}")
        );
    }
}
