//! Playlist service thread (spec §7): owns the [`PlaylistManager`], watches every
//! playlist root, and turns UI commands into file operations, DB bookkeeping and events.
//!
//! Roots: the managed dir, `playlists.extra_roots`, and `Playlists/` dirs the library
//! scanner found (`SetLibraryDirs`, remembered in the DB so they show up at startup before
//! the first scan finishes).
//!
//! Self-writes: after we write something, the watcher reports it a moment later. Each write
//! is recorded as (path → content signature); an event whose current signature equals the
//! record, within `OWN_WRITE_WINDOW`, is ignored. A real external edit changes the content,
//! so it is never swallowed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select, tick};
use melatonin_core::config::Config;
use melatonin_core::fs_safety::{AppFs, UserAuthorization, is_playlist_file};
use melatonin_core::m3u::content_hash;
use melatonin_core::paths::AppPaths;
use melatonin_library::watch::{FsChange, FsWatcher};
use melatonin_playlists::manager::{OverrideChange, PlaylistError, Resolution};
use melatonin_playlists::{
    LoadedPlaylist, PlaylistEntry, PlaylistManager, PlaylistNode, PlaylistRoot, RootKind, discover,
};
use melatonin_storage::{Db, state_keys};

use crate::{Event, EventSink, ServiceError};

const OWN_WRITE_WINDOW: Duration = Duration::from_secs(3);
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone)]
pub enum PlaylistCommand {
    /// Rebuild the tree and re-check conflicts.
    Refresh,
    /// Read a playlist (override if any) and answer with `Event::PlaylistLoaded`.
    Load(PathBuf),
    /// Persist an edited entry list (managed: in place; external: into its override).
    Save {
        original: PathBuf,
        entries: Vec<PlaylistEntry>,
    },
    Create {
        folder: PathBuf,
        name: String,
        entries: Vec<PlaylistEntry>,
    },
    CreateFolder {
        parent: PathBuf,
        name: String,
    },
    Rename {
        path: PathBuf,
        name: String,
    },
    Move {
        path: PathBuf,
        folder: PathBuf,
    },
    /// Managed playlists, and empty managed folders only.
    Delete(PathBuf),
    DiscardOverride(PathBuf),
    /// Explicit user action: write the override back over the external original.
    CopyBack(PathBuf),
    ResolveConflict {
        original: PathBuf,
        keep_mine: bool,
    },
    /// Add files to the end of a playlist (managed: in place; external: into its override).
    Append {
        original: PathBuf,
        paths: Vec<PathBuf>,
    },
    /// Save the (edited) entries as a new managed playlist.
    SaveAsManaged {
        original: PathBuf,
        entries: Vec<PlaylistEntry>,
        folder: PathBuf,
        name: String,
    },
    /// Import an .m3u/.m3u8/.pls file the user picked as a new managed playlist.
    Import {
        source: PathBuf,
        folder: PathBuf,
    },
    /// From the library scanner: playlist dirs found inside `root` (empty = none any more).
    SetLibraryDirs {
        root: PathBuf,
        dirs: Vec<PathBuf>,
    },
    ConfigChanged(Box<Config>),
}

/// A playlist as the UI shows it: entries plus per-entry availability.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistView {
    pub playlist: LoadedPlaylist,
    /// `available[i]` is false for missing files and for remote streams (never played).
    pub available: Vec<bool>,
}

pub fn spawn(
    paths: AppPaths,
    config: Config,
    fs: AppFs,
    sink: EventSink,
    shutdown: Receiver<()>,
) -> Result<Sender<PlaylistCommand>, ServiceError> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let db = Db::open(&paths.database_file())?;
    std::thread::Builder::new()
        .name("melatonin-playlists".into())
        .spawn(move || {
            let mut w = Worker::new(db, paths, config, fs, sink);
            w.refresh(true);
            w.run(&rx, &shutdown);
        })
        .map_err(|e| ServiceError::Other(e.to_string()))?;
    Ok(tx)
}

struct Worker {
    db: Db,
    paths: AppPaths,
    config: Config,
    fs: AppFs,
    sink: EventSink,
    manager: PlaylistManager,
    watcher: Option<FsWatcher>,
    fs_rx: Receiver<FsChange>,
    watched: Vec<PathBuf>,
    library_dirs: HashMap<PathBuf, Vec<PathBuf>>,
    own_writes: HashMap<PathBuf, (String, Instant)>,
    conflicts_reported: HashSet<PathBuf>,
    refresh_due: Option<Instant>,
}

impl Worker {
    fn new(db: Db, paths: AppPaths, config: Config, fs: AppFs, sink: EventSink) -> Self {
        let (fs_tx, fs_rx) = crossbeam_channel::unbounded();
        let watcher = FsWatcher::new(fs_tx, Duration::from_millis(300))
            .map_err(|e| tracing::warn!("playlist watching unavailable: {e}"))
            .ok();
        let manager = Self::make_manager(&db, &paths, &config, &fs);
        let library_dirs = db
            .state::<HashMap<PathBuf, Vec<PathBuf>>>(state_keys::PLAYLIST_LIBRARY_DIRS)
            .ok()
            .flatten()
            .unwrap_or_default();
        Self {
            db,
            paths,
            config,
            fs,
            sink,
            manager,
            watcher,
            fs_rx,
            watched: vec![],
            library_dirs,
            own_writes: HashMap::new(),
            conflicts_reported: HashSet::new(),
            refresh_due: None,
        }
    }

    fn make_manager(db: &Db, paths: &AppPaths, config: &Config, fs: &AppFs) -> PlaylistManager {
        let managed = config.managed_playlists_dir(paths);
        fs.set_managed_playlist_dirs(std::slice::from_ref(&managed));
        PlaylistManager::new(
            fs.clone(),
            managed,
            paths.playlist_overrides_dir(),
            config.playlists.prefer_relative_paths,
            db.playlist_overrides().unwrap_or_default(),
        )
    }

    fn run(&mut self, rx: &Receiver<PlaylistCommand>, shutdown: &Receiver<()>) {
        let ticker = tick(Duration::from_millis(200));
        loop {
            select! {
                recv(rx) -> c => match c {
                    Ok(c) => self.handle(c),
                    Err(_) => return,
                },
                recv(self.fs_rx.clone()) -> ev => if let Ok(ev) = ev { self.on_fs(ev) },
                recv(ticker) -> _ => {
                    self.own_writes.retain(|_, (_, at)| at.elapsed() < OWN_WRITE_WINDOW);
                    if self.refresh_due.is_some_and(|t| Instant::now() >= t) {
                        self.refresh(false);
                    }
                },
                recv(shutdown) -> _ => return,
            }
        }
    }

    // ------------------------------------------------------------------ roots & tree

    /// Roots to show, managed first. A root inside another kept root is dropped (its
    /// content is already part of that tree), so nothing is listed twice.
    fn roots(&self) -> Vec<PlaylistRoot> {
        let mut wanted: Vec<PlaylistRoot> = vec![PlaylistRoot {
            path: self.config.managed_playlists_dir(&self.paths),
            kind: RootKind::Managed,
        }];
        let library_dirs = self.config.library_playlist_dirs();
        for p in self.config.playlists.extra_roots.iter().chain(&library_dirs) {
            wanted.push(PlaylistRoot {
                path: melatonin_core::config::expand_tilde(p),
                kind: RootKind::External,
            });
        }
        let mut lib: Vec<&PathBuf> = self.library_dirs.values().flatten().collect();
        lib.sort();
        for p in lib {
            wanted.push(PlaylistRoot {
                path: p.clone(),
                kind: RootKind::External,
            });
        }
        let mut kept: Vec<PlaylistRoot> = Vec::new();
        for r in wanted {
            if kept.iter().any(|k| r.path.starts_with(&k.path)) {
                continue;
            }
            kept.retain(|k| !k.path.starts_with(&r.path) || k.kind == RootKind::Managed);
            kept.push(r);
        }
        kept
    }

    fn sync_watches(&mut self, roots: &[PlaylistRoot]) {
        let Some(w) = &mut self.watcher else { return };
        for old in self.watched.drain(..) {
            w.unwatch(&old);
        }
        for r in roots {
            if r.path.is_dir() {
                match w.watch(&r.path, true) {
                    Ok(()) => self.watched.push(r.path.clone()),
                    Err(e) => tracing::warn!("{e}"),
                }
            }
        }
    }

    /// Rebuild and publish the tree, report new conflicts. `rewatch` after root changes.
    fn refresh(&mut self, rewatch: bool) {
        self.refresh_due = None;
        let roots = self.roots();
        if rewatch {
            self.sync_watches(&roots);
        }
        let tree: Vec<PlaylistNode> = discover(&roots);
        tracing::debug!(roots = roots.len(), top_level = tree.len(), "playlist tree rebuilt");
        self.sink.send(Event::PlaylistsTree(tree));
        self.check_conflicts();
    }

    fn schedule_refresh(&mut self) {
        self.refresh_due.get_or_insert(Instant::now() + REFRESH_DEBOUNCE);
    }

    fn check_conflicts(&mut self) {
        let mut now_conflicted = HashSet::new();
        for original in self.manager.overridden_originals() {
            if self.manager.has_conflict(&original) {
                if self.conflicts_reported.insert(original.clone()) {
                    self.sink.send(Event::PlaylistConflict(original.clone()));
                }
                now_conflicted.insert(original);
            }
        }
        self.conflicts_reported.retain(|p| now_conflicted.contains(p));
    }

    // ------------------------------------------------------------------ watcher

    /// Content signature used to recognize our own writes: file hash, "dir", or "" if absent.
    fn signature(path: &Path) -> String {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => "dir".into(),
            Ok(_) => std::fs::read(path).map(|b| content_hash(&b)).unwrap_or_default(),
            Err(_) => String::new(),
        }
    }

    /// Call after writing, renaming or deleting `path` (also for the vanished old name).
    fn record_write(&mut self, path: &Path) {
        self.own_writes
            .insert(path.to_path_buf(), (Self::signature(path), Instant::now()));
    }

    fn is_own_write(&self, path: &Path) -> bool {
        self.own_writes
            .get(path)
            .is_some_and(|(sig, at)| at.elapsed() < OWN_WRITE_WINDOW && *sig == Self::signature(path))
    }

    fn on_fs(&mut self, ev: FsChange) {
        match ev {
            FsChange::Changed(paths) => {
                let mut tree_changed = false;
                for p in paths {
                    // Temp files of atomic writes (".name.melatonin-tmp-…") and other hidden files.
                    if p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with('.'))
                    {
                        continue;
                    }
                    if self.is_own_write(&p) {
                        continue;
                    }
                    tree_changed = true;
                    if is_playlist_file(&p) {
                        self.sink.send(Event::PlaylistChanged(p));
                    }
                }
                if tree_changed {
                    self.schedule_refresh();
                }
            }
            FsChange::Rescan(_) => self.schedule_refresh(),
            FsChange::Error(e) => tracing::warn!("playlist watcher: {e}"),
        }
    }

    // ------------------------------------------------------------------ commands

    fn toast_err(&self, what: &str, e: &PlaylistError) {
        tracing::warn!("{what}: {e}");
        self.sink.send(Event::Toast(e.to_string()));
    }

    fn persist(&mut self, change: Option<OverrideChange>) {
        let r = match change {
            Some(OverrideChange::Upsert(row)) => {
                self.record_write(&row.override_file);
                self.db.upsert_playlist_override(&row)
            }
            Some(OverrideChange::Remove(original)) => self.db.delete_playlist_override(&original),
            None => Ok(()),
        };
        if let Err(e) = r {
            self.sink
                .send(Event::Toast(format!("Could not save playlist bookkeeping: {e}")));
        }
    }

    fn emit_loaded(&self, original: &Path) {
        match self.manager.load(original) {
            Ok(playlist) => {
                let available = playlist
                    .entries
                    .iter()
                    .map(|e| e.path.as_deref().is_some_and(Path::exists))
                    .collect();
                self.sink
                    .send(Event::PlaylistLoaded(Box::new(PlaylistView { playlist, available })));
            }
            Err(e) => self.toast_err("loading playlist", &e),
        }
    }

    fn handle(&mut self, cmd: PlaylistCommand) {
        use PlaylistCommand::*;
        match cmd {
            Refresh => self.refresh(true),
            Load(p) => self.emit_loaded(&p),
            Save { original, entries } => {
                let result = self
                    .manager
                    .load(&original)
                    .and_then(|pl| self.manager.save(&pl, &entries).map(|c| (pl.managed, c)));
                match result {
                    Ok((managed, change)) => {
                        if managed {
                            self.record_write(&original);
                        }
                        self.persist(change);
                        self.emit_loaded(&original);
                    }
                    Err(e) => self.toast_err("saving playlist", &e),
                }
            }
            Append { original, paths } => match self.manager.load(&original) {
                Ok(pl) => {
                    let mut entries = pl.entries.clone();
                    entries.extend(paths.into_iter().map(PlaylistEntry::from_path));
                    self.handle(Save { original, entries });
                }
                Err(e) => self.toast_err("adding to the playlist", &e),
            },
            Create { folder, name, entries } => match self.manager.create_playlist(&folder, &name, &entries) {
                Ok(path) => self.created(path),
                Err(e) => self.toast_err("creating playlist", &e),
            },
            CreateFolder { parent, name } => match self.manager.create_folder(&parent, &name) {
                Ok(path) => {
                    self.record_write(&path);
                    self.refresh(false);
                }
                Err(e) => self.toast_err("creating folder", &e),
            },
            Rename { path, name } => match self.manager.rename(&path, &name) {
                Ok((new_path, change)) => {
                    self.persist(change);
                    self.record_write(&path);
                    self.record_write(&new_path);
                    self.refresh(false);
                    if new_path != path {
                        self.sink.send(Event::PlaylistRenamed {
                            old: path,
                            new: new_path,
                        });
                    }
                }
                Err(e) => self.toast_err("renaming", &e),
            },
            Move { path, folder } => match self.manager.move_into(&path, &folder) {
                Ok(new_path) => {
                    self.record_write(&path);
                    self.record_write(&new_path);
                    self.refresh(false);
                    self.sink.send(Event::PlaylistRenamed {
                        old: path,
                        new: new_path,
                    });
                }
                Err(e) => self.toast_err("moving", &e),
            },
            Delete(path) => match self.manager.delete(&path) {
                Ok(()) => {
                    self.record_write(&path);
                    self.refresh(false);
                }
                Err(e) => self.toast_err("deleting", &e),
            },
            DiscardOverride(original) => match self.manager.discard_override(&original) {
                Ok(change) => {
                    self.persist(change);
                    self.check_conflicts();
                    self.emit_loaded(&original);
                }
                Err(e) => self.toast_err("discarding changes", &e),
            },
            CopyBack(original) => {
                let auth = UserAuthorization::user_requested("copy playlist changes to the original");
                match self.manager.copy_back(&original, auth) {
                    Ok(change) => {
                        self.record_write(&original);
                        self.persist(change);
                        self.check_conflicts();
                        self.emit_loaded(&original);
                    }
                    Err(e) => self.toast_err("copying changes to the original", &e),
                }
            }
            ResolveConflict { original, keep_mine } => {
                let how = if keep_mine {
                    Resolution::KeepMine
                } else {
                    Resolution::TakeTheirs
                };
                match self.manager.resolve_conflict(&original, how) {
                    Ok(change) => {
                        self.persist(change);
                        self.check_conflicts();
                        self.emit_loaded(&original);
                    }
                    Err(e) => self.toast_err("resolving the conflict", &e),
                }
            }
            SaveAsManaged {
                original,
                entries,
                folder,
                name,
            } => {
                let result = self.manager.load(&original).and_then(|mut pl| {
                    pl.entries = entries;
                    self.manager.save_as_managed(&pl, &folder, &name)
                });
                match result {
                    Ok(path) => self.created(path),
                    Err(e) => self.toast_err("saving as a new playlist", &e),
                }
            }
            Import { source, folder } => match self.manager.import(&source, &folder) {
                Ok(path) => self.created(path),
                Err(e) => self.toast_err("importing playlist", &e),
            },
            SetLibraryDirs { root, dirs } => {
                if dirs.is_empty() {
                    self.library_dirs.remove(&root);
                } else {
                    self.library_dirs.insert(root, dirs);
                }
                let _ = self.db.set_state(state_keys::PLAYLIST_LIBRARY_DIRS, &self.library_dirs);
                self.refresh(true);
            }
            ConfigChanged(cfg) => {
                let changed = cfg.playlists != self.config.playlists;
                self.config = *cfg;
                if changed {
                    self.manager = Self::make_manager(&self.db, &self.paths, &self.config, &self.fs);
                    self.refresh(true);
                }
            }
        }
    }

    fn created(&mut self, path: PathBuf) {
        self.record_write(&path);
        if let Some(parent) = path.parent() {
            self.record_write(parent);
        }
        self.refresh(false);
        self.sink.send(Event::PlaylistCreated(path));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    struct Fx {
        _t: tempfile::TempDir,
        w: Worker,
        rx: async_channel::Receiver<Event>,
        music: PathBuf,
        managed: PathBuf,
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        fs.create_dir_all(&paths.data_dir).unwrap();
        let config = Config::default();
        let managed = config.managed_playlists_dir(&paths);
        fs.create_dir_all(&managed).unwrap();
        let music = t.path().join("music");
        std::fs::create_dir_all(music.join("Playlists")).unwrap();
        std::fs::write(music.join("a.flac"), b"x").unwrap();
        let db = Db::open(&paths.database_file()).unwrap();
        let (tx, rx) = async_channel::unbounded();
        let w = Worker::new(db, paths, config, fs, EventSink(tx));
        Fx {
            _t: t,
            w,
            rx,
            music,
            managed,
        }
    }

    #[test]
    fn append_adds_to_the_end_and_rename_reports_the_new_path() {
        let mut f = fx();
        let a = f.music.join("a.flac");
        f.w.handle(PlaylistCommand::Create {
            folder: f.managed.clone(),
            name: "Mix".into(),
            entries: vec![entry(a.clone())],
        });
        let path = drain(&f.rx)
            .into_iter()
            .find_map(|e| match e {
                Event::PlaylistCreated(p) => Some(p),
                _ => None,
            })
            .unwrap();
        f.w.handle(PlaylistCommand::Append {
            original: path.clone(),
            paths: vec![a.clone(), a.clone()],
        });
        let loaded = drain(&f.rx)
            .into_iter()
            .find_map(|e| match e {
                Event::PlaylistLoaded(v) => Some(v),
                _ => None,
            })
            .expect("the playlist is sent again after the change");
        assert_eq!(loaded.playlist.entries.len(), 3);

        f.w.handle(PlaylistCommand::Rename {
            path: path.clone(),
            name: "Better Mix".into(),
        });
        let renamed = drain(&f.rx).into_iter().find_map(|e| match e {
            Event::PlaylistRenamed { old, new } => Some((old, new)),
            _ => None,
        });
        let (old, new) = renamed.expect("rename is announced");
        assert_eq!(old, path);
        assert!(new.ends_with("Better Mix.m3u8"), "{new:?}");
        assert!(new.is_file() && !old.exists());
    }

    fn drain(rx: &async_channel::Receiver<Event>) -> Vec<Event> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn entry(p: PathBuf) -> PlaylistEntry {
        PlaylistEntry::from_path(p)
    }

    #[test]
    fn create_load_reports_missing_files() {
        let mut f = fx();
        f.w.handle(PlaylistCommand::Create {
            folder: f.managed.clone(),
            name: "Mix".into(),
            entries: vec![entry(f.music.join("a.flac")), entry(f.music.join("gone.flac"))],
        });
        let evs = drain(&f.rx);
        assert!(evs.iter().any(|e| matches!(e, Event::PlaylistsTree(t) if t.len() == 1)));
        let created = evs
            .iter()
            .find_map(|e| match e {
                Event::PlaylistCreated(p) => Some(p.clone()),
                _ => None,
            })
            .expect("PlaylistCreated");

        f.w.handle(PlaylistCommand::Load(created));
        let view = drain(&f.rx)
            .into_iter()
            .find_map(|e| match e {
                Event::PlaylistLoaded(v) => Some(v),
                _ => None,
            })
            .expect("PlaylistLoaded");
        assert_eq!(view.available, vec![true, false]);
        assert!(view.playlist.managed);
    }

    #[test]
    fn own_writes_are_ignored_but_external_edits_are_reported() {
        let mut f = fx();
        f.w.handle(PlaylistCommand::Create {
            folder: f.managed.clone(),
            name: "Mix".into(),
            entries: vec![],
        });
        drain(&f.rx);
        let path = f.managed.join("Mix.m3u8");

        // The watcher echo of our own write: ignored, no refresh scheduled.
        f.w.on_fs(FsChange::Changed(vec![path.clone()]));
        assert!(drain(&f.rx).is_empty());
        assert!(f.w.refresh_due.is_none());

        // An editor changes the file: reported, tree refresh scheduled.
        std::fs::write(&path, "#EXTM3U\n/new.flac\n").unwrap();
        f.w.on_fs(FsChange::Changed(vec![path.clone()]));
        assert!(
            drain(&f.rx)
                .iter()
                .any(|e| matches!(e, Event::PlaylistChanged(p) if *p == path))
        );
        assert!(f.w.refresh_due.is_some());

        // Temp files of atomic writes never show up.
        f.w.refresh_due = None;
        f.w.on_fs(FsChange::Changed(vec![f.managed.join(".Mix.m3u8.melatonin-tmp-1-0")]));
        assert!(drain(&f.rx).is_empty() && f.w.refresh_due.is_none());
    }

    #[test]
    fn external_edit_override_conflict_and_copy_back() {
        let mut f = fx();
        let original = f.music.join("Playlists/Road.m3u8");
        std::fs::write(&original, "#EXTM3U\n../a.flac\n").unwrap();
        let before = std::fs::read(&original).unwrap();
        f.w.handle(PlaylistCommand::SetLibraryDirs {
            root: f.music.clone(),
            dirs: vec![f.music.join("Playlists")],
        });
        // Both roots are listed, the external playlist is in the tree.
        let tree = drain(&f.rx)
            .into_iter()
            .find_map(|e| match e {
                Event::PlaylistsTree(t) => Some(t),
                _ => None,
            })
            .unwrap();
        assert!(tree.iter().any(|n| n.name == "Road"));

        // Editing creates an override, persisted in the DB; the original is untouched.
        f.w.handle(PlaylistCommand::Save {
            original: original.clone(),
            entries: vec![],
        });
        let evs = drain(&f.rx);
        let view = evs
            .iter()
            .find_map(|e| match e {
                Event::PlaylistLoaded(v) => Some(v),
                _ => None,
            })
            .unwrap();
        assert!(view.playlist.has_override && view.playlist.entries.is_empty());
        assert_eq!(f.w.db.playlist_overrides().unwrap().len(), 1);
        assert_eq!(std::fs::read(&original).unwrap(), before);

        // The original changes: conflict reported once, copy-back refused.
        std::fs::write(&original, "#EXTM3U\n../a.flac\n../b.flac\n").unwrap();
        f.w.refresh(false);
        f.w.refresh(false);
        let conflicts = drain(&f.rx)
            .into_iter()
            .filter(|e| matches!(e, Event::PlaylistConflict(_)))
            .count();
        assert_eq!(conflicts, 1, "reported once, not on every refresh");
        f.w.handle(PlaylistCommand::CopyBack(original.clone()));
        assert!(drain(&f.rx).iter().any(|e| matches!(e, Event::Toast(_))));

        // Keep mine, then copy back: the original now holds the override's (empty) list.
        f.w.handle(PlaylistCommand::ResolveConflict {
            original: original.clone(),
            keep_mine: true,
        });
        f.w.handle(PlaylistCommand::CopyBack(original.clone()));
        let text = std::fs::read_to_string(&original).unwrap();
        assert!(!text.contains("a.flac") && !text.contains("MELATONIN"), "{text}");
        assert!(
            f.w.db.playlist_overrides().unwrap().is_empty(),
            "override removed after copy-back"
        );
    }

    #[test]
    fn external_playlists_cannot_be_deleted_or_renamed_away() {
        let mut f = fx();
        let original = f.music.join("Playlists/Road.m3u8");
        std::fs::write(&original, "#EXTM3U\n").unwrap();
        f.w.handle(PlaylistCommand::Delete(original.clone()));
        assert!(original.exists());
        assert!(drain(&f.rx).iter().any(|e| matches!(e, Event::Toast(_))));
    }

    #[test]
    fn nested_and_duplicate_roots_are_listed_once_and_dirs_persist() {
        let mut f = fx();
        f.w.config.playlists.extra_roots = vec![f.music.join("Playlists")];
        f.w.handle(PlaylistCommand::SetLibraryDirs {
            root: f.music.clone(),
            dirs: vec![f.music.join("Playlists"), f.music.join("Playlists/sub")],
        });
        let roots = f.w.roots();
        assert_eq!(roots.len(), 2, "managed + one external: {roots:?}");
        assert_eq!(roots[0].kind, RootKind::Managed);

        // Remembered across restarts.
        let saved: HashMap<PathBuf, Vec<PathBuf>> = f.w.db.state(state_keys::PLAYLIST_LIBRARY_DIRS).unwrap().unwrap();
        assert_eq!(saved[&f.music].len(), 2);
        f.w.handle(PlaylistCommand::SetLibraryDirs {
            root: f.music.clone(),
            dirs: vec![],
        });
        assert!(f.w.library_dirs.is_empty());
    }

    #[test]
    fn import_creates_managed_playlist() {
        let mut f = fx();
        let src = f.music.join("Old.m3u");
        std::fs::write(&src, "a.flac\n").unwrap();
        f.w.handle(PlaylistCommand::Import {
            source: src.clone(),
            folder: f.managed.clone(),
        });
        assert!(f.managed.join("Old.m3u8").exists());
        assert!(drain(&f.rx).iter().any(|e| matches!(e, Event::PlaylistCreated(_))));
        assert!(src.exists());
    }
}
