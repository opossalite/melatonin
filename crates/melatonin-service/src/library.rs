//! Library worker thread: initial scan, watcher-driven incremental updates, periodic
//! availability checks and polling of network roots, and regrouping (debounced).
//!
//! Scanning runs here, never on the player or UI thread, so it cannot interrupt playback
//! (spec §5). TODO(phase 3): lower this thread's I/O priority to "idle" (ioprio_set
//! via the `ioprio` crate) so a scan on the same HDD never starves the decoder.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select, tick};
use melatonin_core::config::Config;
use melatonin_core::config::SplitRules;
use melatonin_core::fs_safety::AppFs;
use melatonin_core::paths::AppPaths;
use melatonin_library::regroup::regroup_library_with_profiles;
use melatonin_library::scanner::{ScanEvent, ScanOptions, rescan_paths, rescan_paths_forced, scan_root};
use melatonin_library::watch::{FsChange, FsWatcher, WatchError};
use melatonin_storage::{Db, RootRow};

use crate::{Event, EventSink, PlaylistCommand, ServiceError};

#[derive(Debug, Clone)]
pub enum LibraryCommand {
    /// Full incremental rescan of every root.
    RescanAll,
    /// These files were changed by the tag editor: re-read them now, even when their size and
    /// modification time look unchanged (`preserve_mtime`).
    RescanPaths(Vec<PathBuf>),
    /// Config changed (roots, exclusions …).
    ConfigChanged(Box<Config>),
    /// A drive was mounted or unmounted (from the desktop's volume monitor): re-check the
    /// library roots now instead of waiting for the periodic check.
    CheckAvailability,
    /// Remember a piece of UI state (sort order, layout, navigation history) under one of
    /// `state_keys`. The UI thread must not write to the database, so it asks us to.
    SetUiState { key: String, value: serde_json::Value },
    /// Use `image` as the cover of an album (`kind` "album", key = album id) or playlist
    /// (`kind` "playlist", key = path). The image is COPIED into Melatonin's own folder; the
    /// original is only read. `None` goes back to the automatic cover.
    SetArtwork {
        kind: String,
        key: String,
        image: Option<PathBuf>,
    },
}

const REGROUP_DEBOUNCE: Duration = Duration::from_millis(800);
const AVAILABILITY_CHECK: Duration = Duration::from_secs(30);

/// Scanning a large library must not make the desktop sluggish: put this thread in the kernel's
/// idle I/O class (only effective with the BFQ/CFQ-style schedulers; harmless elsewhere).
fn lower_io_priority() {
    use ioprio::{Class, Pid, Priority, Target};
    if let Err(e) = ioprio::set_priority(Target::Process(Pid::from_raw(0)), Priority::new(Class::Idle)) {
        tracing::debug!("could not lower the library thread's I/O priority: {e}");
    }
}

pub fn spawn(
    paths: AppPaths,
    config: Config,
    fs: AppFs,
    sink: EventSink,
    playlists: Sender<PlaylistCommand>,
    shutdown: Receiver<()>,
) -> Result<Sender<LibraryCommand>, ServiceError> {
    spawn_with(
        paths,
        config,
        fs,
        sink,
        playlists,
        shutdown,
        Arc::new(AtomicBool::new(false)),
    )
}

/// [`spawn`], with a flag that is true while a scan runs (the background verifier waits for it).
pub fn spawn_with(
    paths: AppPaths,
    config: Config,
    fs: AppFs,
    sink: EventSink,
    playlists: Sender<PlaylistCommand>,
    shutdown: Receiver<()>,
    scanning: Arc<AtomicBool>,
) -> Result<Sender<LibraryCommand>, ServiceError> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let db = Db::open(&paths.database_file())?;
    std::thread::Builder::new()
        .name("melatonin-library".into())
        .spawn(move || {
            lower_io_priority();
            let mut w = Worker::new(db, config, sink, playlists);
            w.artwork = Some((fs, paths.artwork_overrides_dir()));
            w.scanning = scanning;
            w.run(&rx, &shutdown);
        })
        .map_err(|e| ServiceError::Other(e.to_string()))?;
    let _ = tx.send(LibraryCommand::RescanAll);
    Ok(tx)
}

struct Worker {
    db: Db,
    config: Config,
    sink: EventSink,
    playlists: Sender<PlaylistCommand>,
    fs_rx: Receiver<FsChange>,
    watcher: Option<FsWatcher>,
    /// Roots that cannot use inotify (network, or the watch limit was reached).
    polled_roots: Vec<PathBuf>,
    regroup_due: Option<Instant>,
    last_network_poll: Instant,
    cancel: Arc<AtomicBool>,
    /// Where cover overrides are stored (set by `spawn`).
    artwork: Option<(AppFs, PathBuf)>,
    scanning: Arc<AtomicBool>,
    /// Folders whose files are read again during the current `RescanAll` (their split rules changed).
    reread: Vec<PathBuf>,
}

/// The database key that remembers the split rules the files were last read with.
const SPLIT_RULES_KEY: &str = "split_rules_applied";

/// Whether the profiles' album-forming settings (grouping, custom fields) differ.
fn grouping_settings_changed(a: &Config, b: &Config) -> bool {
    a.profiles.len() != b.profiles.len()
        || a.profiles.iter().any(|(name, p)| {
            b.profiles
                .get(name)
                .is_none_or(|q| q.grouping != p.grouping || q.fields != p.fields)
        })
}

impl Worker {
    fn new(db: Db, config: Config, sink: EventSink, playlists: Sender<PlaylistCommand>) -> Self {
        let (fs_tx, fs_rx) = crossbeam_channel::unbounded();
        let watcher = FsWatcher::new(fs_tx, Duration::from_millis(700))
            .map_err(|e| tracing::warn!("filesystem watching unavailable: {e}"))
            .ok();
        Self {
            db,
            config,
            sink,
            playlists,
            fs_rx,
            watcher,
            polled_roots: vec![],
            regroup_due: None,
            last_network_poll: Instant::now(),
            cancel: Arc::new(AtomicBool::new(false)),
            artwork: None,
            scanning: Arc::new(AtomicBool::new(false)),
            reread: Vec::new(),
        }
    }

    fn configured_roots(&self) -> Vec<PathBuf> {
        self.config.all_roots()
    }

    fn run(&mut self, rx: &Receiver<LibraryCommand>, shutdown: &Receiver<()>) {
        let ticker = tick(Duration::from_millis(250));
        let mut last_availability = Instant::now();
        loop {
            select! {
                recv(rx) -> c => match c {
                    Ok(c) => self.handle(c),
                    Err(_) => return,
                },
                recv(self.fs_rx.clone()) -> ev => if let Ok(ev) = ev { self.on_fs(ev) },
                recv(ticker) -> _ => {
                    if self.regroup_due.is_some_and(|t| Instant::now() >= t) {
                        self.regroup();
                    }
                    if last_availability.elapsed() >= AVAILABILITY_CHECK {
                        last_availability = Instant::now();
                        self.check_availability();
                    }
                    let minutes = self.config.library.network_rescan_minutes;
                    if minutes > 0 && self.last_network_poll.elapsed() >= Duration::from_secs(minutes as u64 * 60) {
                        self.last_network_poll = Instant::now();
                        for r in self.polled_roots.clone() {
                            self.scan_one(&r);
                        }
                    }
                },
                recv(shutdown) -> _ => {
                    self.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    return;
                },
            }
        }
    }

    fn handle(&mut self, cmd: LibraryCommand) {
        match cmd {
            LibraryCommand::RescanAll => {
                self.sync_roots();
                // Files are only read again when their size or time changed. A change of the split separators
                // changes how the SAME file is read, so the folders whose rules changed since the last scan are
                // read again (the rules used last time are kept in the database).
                let current = self.config.split_rules();
                let before = self
                    .db
                    .state::<SplitRules>(SPLIT_RULES_KEY)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| {
                        // A database from before profiles had split rules: read with the global list.
                        SplitRules {
                            default: self.config.library.artist_split_separators.clone(),
                            folders: Vec::new(),
                        }
                    });
                self.reread = before.changed_folders(&current);
                let mut not_scanned = Vec::new();
                for r in self.configured_roots() {
                    if !self.scan_one(&r) {
                        not_scanned.push(r);
                    }
                }
                self.reread.clear();
                if !self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    // Roots that were not read (unplugged, failed) keep their old rules, so they are read
                    // again once they are back.
                    let _ = self
                        .db
                        .set_state(SPLIT_RULES_KEY, &current.applied_after_scan(&before, &not_scanned));
                }
                self.regroup();
                self.sink.send(Event::ScanFinished);
            }
            LibraryCommand::ConfigChanged(cfg) => {
                // Only settings that change what is read from the files or how albums form need a scan.
                // Numbering, artwork, editor fields and saving styles only matter when the editor opens.
                let roots_changed = cfg.library != self.config.library
                    || cfg.libraries != self.config.libraries
                    || grouping_settings_changed(&self.config, &cfg)
                    || self.config.split_rules() != cfg.split_rules();
                self.config = *cfg;
                if roots_changed {
                    self.handle(LibraryCommand::RescanAll);
                }
            }
            LibraryCommand::RescanPaths(paths) => {
                for row in self.db.roots().unwrap_or_default() {
                    let mine: Vec<PathBuf> = paths.iter().filter(|p| p.starts_with(&row.path)).cloned().collect();
                    if mine.is_empty() {
                        continue;
                    }
                    let opts = self.scan_opts(&row.path);
                    match rescan_paths_forced(&mut self.db, &row, &mine, &opts, true) {
                        Ok(_) => self.schedule_regroup(),
                        Err(e) => tracing::error!("updating saved files failed: {e}"),
                    }
                }
            }
            LibraryCommand::CheckAvailability => self.check_availability(),
            LibraryCommand::SetUiState { key, value } => {
                if let Err(e) = self.db.set_state(&key, &value) {
                    tracing::warn!(key, "saving UI state failed: {e}");
                }
            }
            LibraryCommand::SetArtwork { kind, key, image } => match self.set_artwork(&kind, &key, image.as_deref()) {
                Ok(()) => self.sink.send(Event::LibraryChanged),
                Err(e) => self.sink.send(Event::Toast(format!("Could not change the cover: {e}"))),
            },
        }
    }

    fn set_artwork(&mut self, kind: &str, key: &str, image: Option<&Path>) -> Result<(), String> {
        if !["album", "playlist"].contains(&kind) {
            return Err(format!("unknown cover target `{kind}`"));
        }
        let stored = match image {
            None => None,
            Some(src) => {
                const MAX_BYTES: u64 = 50 * 1024 * 1024;
                if std::fs::metadata(src).map_err(|e| e.to_string())?.len() > MAX_BYTES {
                    return Err("the image is larger than 50 MB".into());
                }
                let ext = src
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .filter(|e| ["png", "jpg", "jpeg", "webp"].contains(&e.as_str()))
                    .ok_or("only PNG, JPEG and WebP images can be used")?;
                let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
                let (fs, dir) = self.artwork.as_ref().ok_or("covers cannot be stored right now")?;
                let dst = dir.join(format!(
                    "{kind}-{}.{ext}",
                    &melatonin_core::m3u::content_hash(&bytes)[..16]
                ));
                fs.create_dir_all(dir).map_err(|e| e.to_string())?;
                fs.write_atomic(&dst, &bytes).map_err(|e| e.to_string())?;
                Some(dst)
            }
        };
        self.db
            .set_artwork_override(kind, key, stored.as_deref())
            .map_err(|e| e.to_string())
    }

    /// Register configured roots in the DB, drop removed ones, (re)establish watches.
    fn sync_roots(&mut self) {
        let wanted = self.configured_roots();
        for r in &wanted {
            if let Err(e) = self.db.upsert_root(r) {
                tracing::error!("registering root {}: {e}", r.display());
            }
        }
        for row in self.db.roots().unwrap_or_default() {
            if !wanted.contains(&row.path) {
                let _ = self.db.remove_root(row.id);
                if let Some(w) = &mut self.watcher {
                    w.unwatch(&row.path);
                }
            }
        }
        self.polled_roots.clear();
        for r in wanted {
            let network = melatonin_library::scanner::is_network_fs(&r);
            if network || !self.config.library.watch || self.watcher.is_none() {
                self.polled_roots.push(r);
                continue;
            }
            if let Some(w) = &mut self.watcher
                && let Err(e) = w.watch(&r, true)
            {
                if let WatchError::LimitReached(_) = e {
                    self.sink.send(Event::Toast(
                        "Too many folders to monitor. Changes will be picked up by periodic rescans. Raise fs.inotify.max_user_watches to fix this.".into(),
                    ));
                }
                tracing::warn!("{e}");
                self.polled_roots.push(r);
            }
        }
    }

    /// The scan options for `root`: exclusions from `[library]`, split separators from the profiles.
    fn scan_opts(&self, root: &Path) -> ScanOptions {
        ScanOptions::from_config(&self.config.library, &self.config.all_roots(), root)
            .with_split_rules(self.config.split_rules())
            .forcing_under(self.reread.clone())
    }

    fn root_row(&self, path: &PathBuf) -> Option<RootRow> {
        self.db.roots().ok()?.into_iter().find(|r| &r.path == path)
    }

    /// Scan one root. Returns whether it was read (false: unavailable, failed or unknown).
    fn scan_one(&mut self, root: &PathBuf) -> bool {
        self.scanning.store(true, std::sync::atomic::Ordering::Relaxed);
        let scanned = self.scan_root_inner(root);
        self.scanning.store(false, std::sync::atomic::Ordering::Relaxed);
        scanned
    }

    fn scan_root_inner(&mut self, root: &PathBuf) -> bool {
        let Some(row) = self.root_row(root) else { return false };
        let opts = self.scan_opts(root);
        let sink = self.sink.clone();
        let mut playlist_dirs = Vec::new();
        let res = scan_root(&mut self.db, &row, &opts, &self.cancel, |ev| match ev {
            ScanEvent::Progress { root, seen, changed } => sink.send(Event::ScanProgress { root, seen, changed }),
            ScanEvent::PlaylistDir(d) => playlist_dirs.push(d),
            ScanEvent::Warning(w) => tracing::warn!("{w}"),
        });
        let scanned = match res {
            Ok(s) => {
                if s.changed() || !s.available {
                    self.schedule_regroup();
                }
                s.available
            }
            Err(e) => {
                self.sink.send(Event::Toast(format!("Library scan failed: {e}")));
                false
            }
        };
        // An unavailable root (drive unplugged) keeps the playlist dirs we already know.
        if scanned {
            if !playlist_dirs.is_empty() {
                self.sink.send(Event::PlaylistDirsFound(playlist_dirs.clone()));
            }
            let _ = self.playlists.send(PlaylistCommand::SetLibraryDirs {
                root: root.clone(),
                dirs: playlist_dirs,
            });
        }
        scanned
    }

    fn on_fs(&mut self, ev: FsChange) {
        match ev {
            FsChange::Changed(paths) => {
                for row in self.db.roots().unwrap_or_default() {
                    let mine: Vec<PathBuf> = paths.iter().filter(|p| p.starts_with(&row.path)).cloned().collect();
                    if mine.is_empty() {
                        continue;
                    }
                    let opts = self.scan_opts(&row.path);
                    match rescan_paths(&mut self.db, &row, &mine, &opts) {
                        Ok(s) if s.changed() => self.schedule_regroup(),
                        Ok(_) => {}
                        Err(e) => tracing::error!("incremental update failed: {e}"),
                    }
                }
            }
            FsChange::Rescan(p) => {
                if let Some(root) = self.configured_roots().into_iter().find(|r| p.starts_with(r)) {
                    self.scan_one(&root);
                }
            }
            FsChange::Error(e) => tracing::warn!("watcher: {e}"),
        }
    }

    /// Detect drives coming and going. A root that came back is rescanned.
    fn check_availability(&mut self) {
        for row in self.db.roots().unwrap_or_default() {
            let probe: Vec<std::path::PathBuf> = self
                .db
                .scan_stamps(row.id)
                .map(|s| {
                    s.into_keys()
                        .take(melatonin_library::scanner::ROOT_PROBE_TRACKS)
                        .collect()
                })
                .unwrap_or_default();
            let status = melatonin_library::scanner::check_root(&row.path, row.device_id, &probe);
            if status.available != row.available {
                tracing::info!(root = %row.path.display(), available = status.available, "library root availability changed");
                if status.available {
                    self.scan_one(&row.path.clone());
                    if let Some(w) = &mut self.watcher
                        && !status.is_network
                    {
                        let _ = w.watch(&row.path, true);
                    }
                } else {
                    let _ = self.db.set_root_available(row.id, false, None, row.is_network);
                    self.schedule_regroup();
                }
            }
        }
    }

    fn schedule_regroup(&mut self) {
        self.regroup_due = Some(Instant::now() + REGROUP_DEBOUNCE);
    }

    fn regroup(&mut self) {
        self.regroup_due = None;
        match regroup_library_with_profiles(&mut self.db, &self.config) {
            Ok(n) => {
                tracing::info!(albums = n, "library regrouped");
                self.sink.send(Event::LibraryChanged);
            }
            Err(e) => self.sink.send(Event::Toast(format!("Grouping albums failed: {e}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_testkit::TinyFlac;

    fn worker(root: &std::path::Path) -> (Worker, async_channel::Receiver<Event>) {
        let (tx, rx) = async_channel::unbounded();
        let (ptx, _prx) = crossbeam_channel::unbounded();
        let mut config = Config::default();
        config.library.roots = vec![root.to_path_buf()];
        config.library.watch = false;
        (
            Worker::new(Db::open_in_memory().unwrap(), config, EventSink(tx), ptx),
            rx,
        )
    }

    fn root_state(w: &Worker) -> (bool, usize) {
        let row = w.db.roots().unwrap().remove(0);
        let tracks = w.db.scan_stamps(row.id).unwrap().len();
        (row.available, tracks)
    }

    /// A chosen cover is copied into the app's folder (the original is untouched) and can be
    /// reset; other image types and missing files are refused with a message.
    #[test]
    fn a_chosen_cover_is_copied_and_can_be_reset() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("music");
        TinyFlac::new().tag("TITLE", "a").write(&root.join("a.flac"));
        let (mut w, events) = worker(&root);
        let paths = AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        w.artwork = Some((fs, paths.artwork_overrides_dir()));
        let picked = t.path().join("my cover.png");
        melatonin_testkit::write_file(&picked, &melatonin_testkit::solid_png(300, 300, [9, 9, 9]));
        let before = std::fs::read(&picked).unwrap();

        w.handle(LibraryCommand::SetArtwork {
            kind: "album".into(),
            key: "x".into(),
            image: Some(picked.clone()),
        });
        let stored = w.db.artwork_override("album", "x").unwrap().unwrap();
        assert!(stored.starts_with(paths.artwork_overrides_dir()) && stored.is_file());
        assert_eq!(std::fs::read(&picked).unwrap(), before, "the chosen file is only read");

        w.handle(LibraryCommand::SetArtwork {
            kind: "album".into(),
            key: "x".into(),
            image: None,
        });
        assert!(w.db.artwork_override("album", "x").unwrap().is_none());

        let text = t.path().join("notes.txt");
        melatonin_testkit::write_file(&text, b"hi");
        w.handle(LibraryCommand::SetArtwork {
            kind: "album".into(),
            key: "x".into(),
            image: Some(text),
        });
        assert!(w.db.artwork_override("album", "x").unwrap().is_none());
        assert!(
            std::iter::from_fn(|| events.try_recv().ok()).any(|e| matches!(e, Event::Toast(m) if m.contains("PNG")))
        );
    }

    /// Unplugging a drive marks its root unavailable without deleting tracks; plugging it back
    /// (CheckAvailability, no 30 s wait) makes it available again.
    #[test]
    fn check_availability_follows_the_drive() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("usb");
        TinyFlac::new().tag("TITLE", "a").write(&root.join("a.flac"));
        let (mut w, _events) = worker(&root);
        w.handle(LibraryCommand::RescanAll);
        assert_eq!(root_state(&w), (true, 1));

        let away = t.path().join("usb-unplugged");
        std::fs::rename(&root, &away).unwrap();
        w.handle(LibraryCommand::CheckAvailability);
        assert_eq!(
            root_state(&w),
            (false, 1),
            "tracks must be kept while the drive is away"
        );

        std::fs::rename(&away, &root).unwrap();
        w.handle(LibraryCommand::CheckAvailability);
        assert_eq!(root_state(&w), (true, 1));
    }

    #[test]
    fn io_priority_becomes_idle_for_the_calling_thread() {
        std::thread::spawn(|| {
            lower_io_priority();
            let p = ioprio::get_priority(ioprio::Target::Process(ioprio::Pid::from_raw(0))).unwrap();
            assert_eq!(p.class(), Some(ioprio::Class::Idle));
        })
        .join()
        .unwrap();
    }
}
