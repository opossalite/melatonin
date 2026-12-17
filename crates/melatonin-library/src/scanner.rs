//! Incremental library scanning (spec §5 "Library scanning").
//!
//! Safety rules (enforced here, covered by tests):
//! * An unavailable root (missing, unmounted, empty while the DB has tracks) is marked
//!   unavailable. Its tracks are never deleted.
//! * Tracks under a directory that could not be read during the walk are kept, so a
//!   transient I/O or permission error never deletes library entries.
//! * Files are only ever opened for reading.
//! * Directories named like playlist dirs are not scanned for albums but reported, so
//!   the playlist subsystem can register them as external playlist roots.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use melatonin_core::model::TrackMeta;
use melatonin_storage::{Db, DbError, RootRow, ScannedTrack};
use walkdir::WalkDir;

use crate::metadata::{is_audio_file, read_track_meta};

const BATCH: usize = 256;

#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub exclude_names: Vec<String>,
    pub exclude_paths: Vec<PathBuf>,
    pub exclude_hidden: bool,
    pub playlist_dir_names: Vec<String>,
    /// The separators that split one tag value into several, per folder (from the profiles).
    pub split: melatonin_core::config::SplitRules,
    /// Read every file again, whatever its size and modification time say (a setting that changes how tags are
    /// read, like the split separators, changed).
    pub force_all: bool,
    /// Like `force_all`, but only for files under these folders (profiles whose reading settings changed).
    pub force_under: Vec<PathBuf>,
    /// Other configured roots. Nested roots are skipped so each file belongs to exactly one root.
    pub other_roots: Vec<PathBuf>,
    /// Threads reading tags; 0 means [`READ_THREADS`]. Only the benchmark changes it.
    pub read_threads: usize,
}

impl ScanOptions {
    pub fn from_config(cfg: &melatonin_core::config::LibraryConfig, all_roots: &[PathBuf], this_root: &Path) -> Self {
        Self {
            exclude_names: cfg.exclude_names.clone(),
            exclude_paths: cfg
                .exclude_paths
                .iter()
                .map(|p| melatonin_core::config::expand_tilde(p))
                .collect(),
            exclude_hidden: !cfg.show_hidden,
            playlist_dir_names: cfg.playlist_dir_names.clone(),
            split: melatonin_core::config::SplitRules {
                default: cfg.artist_split_separators.clone(),
                folders: Vec::new(),
            },
            force_all: false,
            force_under: Vec::new(),
            other_roots: all_roots.iter().filter(|p| *p != this_root).cloned().collect(),
            read_threads: 0,
        }
    }
}

impl ScanOptions {
    /// Use the profiles' split separators (`Config::split_rules`) instead of the legacy global list.
    pub fn with_split_rules(mut self, rules: melatonin_core::config::SplitRules) -> Self {
        self.split = rules;
        self
    }

    /// Read every file again, ignoring the size/modification-time shortcut.
    pub fn forcing_all(mut self) -> Self {
        self.force_all = true;
        self
    }

    /// Read the files under `folders` again, ignoring the size/modification-time shortcut.
    pub fn forcing_under(mut self, folders: Vec<PathBuf>) -> Self {
        self.force_under = folders;
        self
    }

    fn forces(&self, path: &Path) -> bool {
        self.force_all || self.force_under.iter().any(|f| path.starts_with(f))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScanEvent {
    Progress { root: PathBuf, seen: usize, changed: usize },
    PlaylistDir(PathBuf),
    Warning(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanSummary {
    pub available: bool,
    pub added_or_updated: usize,
    pub removed: usize,
    pub unchanged: usize,
    pub cancelled: bool,
}

impl ScanSummary {
    pub fn changed(&self) -> bool {
        self.added_or_updated > 0 || self.removed > 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootStatus {
    pub available: bool,
    pub device_id: Option<u64>,
    pub is_network: bool,
}

/// How many known track paths `check_root` probes when the device id changed.
pub const ROOT_PROBE_TRACKS: usize = 16;

/// Decide whether a root is usable right now. `recorded_device` is the `st_dev` from the
/// last time it was available, and `known_tracks` is a sample of the track paths the DB
/// holds for it (empty when it holds none; see [`ROOT_PROBE_TRACKS`]).
///
/// May block on a hung network mount: call only from a worker thread.
pub fn check_root(path: &Path, recorded_device: Option<u64>, known_tracks: &[PathBuf]) -> RootStatus {
    let unavailable = RootStatus {
        available: false,
        device_id: None,
        is_network: false,
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return unavailable;
    };
    if !meta.is_dir() {
        return unavailable;
    }
    let dev = meta.dev();
    let parent_dev = path.parent().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.dev());
    // A mount point whose drive is not mounted shows the parent's device. But st_dev alone is
    // not proof: btrfs subvolumes (and some other filesystems) get a new anonymous device id
    // at every boot. So a changed id only counts when none of the known tracks are there.
    if let Some(rec) = recorded_device
        && rec != dev
        && Some(dev) == parent_dev
        && !known_tracks.is_empty()
        && !known_tracks.iter().any(|t| t.exists())
    {
        return unavailable;
    }
    let empty = std::fs::read_dir(path).map(|mut d| d.next().is_none()).unwrap_or(true);
    if empty && !known_tracks.is_empty() {
        return unavailable;
    }
    RootStatus {
        available: true,
        device_id: Some(dev),
        is_network: is_network_fs(path),
    }
}

/// Network/FUSE filesystems: inotify does not see remote changes, so they are polled.
pub fn is_network_fs(path: &Path) -> bool {
    use rustix::fs::{NFS_SUPER_MAGIC, statfs};
    const SMB: i64 = 0x517B;
    const SMB2: i64 = 0xFE53_4D42;
    const CIFS: i64 = 0xFF53_4D42;
    const FUSE: i64 = 0x6573_5546;
    const CEPH: i64 = 0x00C3_6400;
    const V9FS: i64 = 0x0102_1997;
    const AFS: i64 = 0x5346_414F;
    match statfs(path) {
        Ok(s) => {
            let t = s.f_type;
            t == NFS_SUPER_MAGIC || [SMB, SMB2, CIFS, FUSE, CEPH, V9FS, AFS].contains(&t)
        }
        Err(_) => false,
    }
}

fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec())
}

fn is_excluded_dir(path: &Path, name: &str, opts: &ScanOptions) -> bool {
    (opts.exclude_hidden && name.starts_with('.'))
        || opts.exclude_names.iter().any(|n| n == name)
        || opts.exclude_paths.iter().any(|p| path.starts_with(p))
        || opts.other_roots.iter().any(|r| r == path)
}

/// Full incremental scan of one root. Returns quickly when nothing changed (stat only).
pub fn scan_root(
    db: &mut Db,
    root: &RootRow,
    opts: &ScanOptions,
    cancel: &AtomicBool,
    mut on_event: impl FnMut(ScanEvent),
) -> Result<ScanSummary, DbError> {
    let stamps = db.scan_stamps(root.id)?;
    let probe: Vec<PathBuf> = stamps.keys().take(ROOT_PROBE_TRACKS).cloned().collect();
    let status = check_root(&root.path, root.device_id, &probe);
    db.set_root_available(root.id, status.available, status.device_id, status.is_network)?;
    if !status.available {
        on_event(ScanEvent::Warning(format!(
            "library folder {} is unavailable",
            root.path.display()
        )));
        return Ok(ScanSummary::default());
    }

    let mut summary = ScanSummary {
        available: true,
        ..Default::default()
    };
    let mut seen: HashSet<PathBuf> = HashSet::with_capacity(stamps.len());
    let mut failed_dirs: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<(PathBuf, u64, i64)> = Vec::with_capacity(BATCH);
    let mut visited = 0usize;

    let walker = WalkDir::new(&root.path)
        .follow_links(true)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 || !e.file_type().is_dir() {
                if e.depth() > 0 && opts.exclude_hidden && e.file_name().as_encoded_bytes().starts_with(b".") {
                    return false;
                }
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !is_excluded_dir(e.path(), &name, opts) && !opts.playlist_dir_names.iter().any(|n| n == name.as_ref())
        });

    // Playlist directories are pruned by filter_entry; find them with a cheap separate pass
    // at the end, so the main walk stays simple.
    for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                // Unreadable dir or symlink loop: keep everything below it.
                if let Some(p) = e.path() {
                    failed_dirs.push(p.to_path_buf());
                }
                on_event(ScanEvent::Warning(e.to_string()));
                continue;
            }
        };
        if !entry.file_type().is_file() || !is_audio_file(entry.path()) {
            continue;
        }
        visited += 1;
        let path = entry.path().to_path_buf();
        let Ok(meta) = entry.metadata() else {
            failed_dirs.push(path.clone());
            continue;
        };
        let (size, mtime) = (meta.len(), mtime_ns(&meta));
        seen.insert(path.clone());
        if let Some(s) = stamps.get(&path)
            && s.size == size
            && s.mtime_ns == mtime
            && !s.outdated
            && !opts.forces(&path)
        {
            summary.unchanged += 1;
            continue;
        }
        pending.push((path, size, mtime));
        if pending.len() >= BATCH {
            flush_pending(db, root, opts, &mut pending, &mut summary, &mut on_event)?;
            on_event(ScanEvent::Progress {
                root: root.path.clone(),
                seen: visited,
                changed: summary.added_or_updated,
            });
        }
    }
    flush_pending(db, root, opts, &mut pending, &mut summary, &mut on_event)?;

    for dir in find_playlist_dirs(&root.path, opts) {
        on_event(ScanEvent::PlaylistDir(dir));
    }

    if !summary.cancelled {
        let removed: Vec<i64> = stamps
            .iter()
            .filter(|(p, _)| !seen.contains(*p) && !failed_dirs.iter().any(|d| p.starts_with(d)))
            .map(|(_, s)| s.id)
            .collect();
        summary.removed = removed.len();
        db.delete_tracks(&removed)?;
        db.mark_root_scanned(root.id)?;
    }
    Ok(summary)
}

/// Threads reading tags at once. Tag reading is mostly waiting on the disk, so a few threads
/// overlap I/O latency (a clear win on SSD/network shares); more only adds seeks on an HDD.
const READ_THREADS: usize = 4;

/// Read the tags of `paths` with up to `threads` threads, keeping the order.
fn read_many(
    paths: &[&Path],
    rules: &melatonin_core::config::SplitRules,
    threads: usize,
) -> Vec<Result<TrackMeta, String>> {
    let threads = if threads == 0 { READ_THREADS } else { threads };
    let one = |p: &Path| read_track_meta(p, rules.for_path(p)).map_err(|e| e.to_string());
    if paths.len() < 8 {
        return paths.iter().map(|p| one(p)).collect();
    }
    let chunk = paths.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let workers: Vec<_> = paths
            .chunks(chunk)
            .map(|part| scope.spawn(move || part.iter().map(|p| one(p)).collect::<Vec<_>>()))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().expect("tag reader thread panicked"))
            .collect()
    })
}

/// Read the pending files' tags (in parallel) and write them to the DB in one batch. Files whose
/// tags cannot be read are still indexed: they may be playable and the folder fallback names them.
fn flush_pending(
    db: &mut Db,
    root: &RootRow,
    opts: &ScanOptions,
    pending: &mut Vec<(PathBuf, u64, i64)>,
    summary: &mut ScanSummary,
    on_event: &mut impl FnMut(ScanEvent),
) -> Result<(), DbError> {
    if pending.is_empty() {
        return Ok(());
    }
    let paths: Vec<&Path> = pending.iter().map(|(p, ..)| p.as_path()).collect();
    let metas = read_many(&paths, &opts.split, opts.read_threads);
    let mut batch = Vec::with_capacity(pending.len());
    for ((path, size, mtime_ns), meta) in pending.drain(..).zip(metas) {
        let meta = meta.unwrap_or_else(|e| {
            on_event(ScanEvent::Warning(e));
            // Marked as read, so an unreadable file is not retried on every scan.
            let mut m = TrackMeta::default();
            m.audio.duration_source = Some(melatonin_core::model::DurationSource::Reader);
            m
        });
        batch.push(ScannedTrack {
            root_id: root.id,
            path,
            size,
            mtime_ns,
            meta,
        });
    }
    summary.added_or_updated += batch.len();
    db.upsert_tracks(&batch)
}

/// Directories named like playlist dirs anywhere below the root (not inside excluded dirs).
pub fn find_playlist_dirs(root: &Path, opts: &ScanOptions) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let walker = WalkDir::new(root).follow_links(true).into_iter().filter_entry(|e| {
        e.depth() == 0 || (e.file_type().is_dir() && !is_excluded_dir(e.path(), &e.file_name().to_string_lossy(), opts))
    });
    for e in walker.flatten() {
        if e.depth() > 0
            && opts
                .playlist_dir_names
                .iter()
                .any(|n| e.file_name().to_str() == Some(n.as_str()))
        {
            out.push(e.path().to_path_buf());
        }
    }
    out
}

/// Apply watcher events: re-read changed files, drop deleted ones. Directory deletions
/// remove every track below them. Paths outside `root` are ignored.
pub fn rescan_paths(
    db: &mut Db,
    root: &RootRow,
    paths: &[PathBuf],
    opts: &ScanOptions,
) -> Result<ScanSummary, DbError> {
    rescan_paths_forced(db, root, paths, opts, false)
}

/// [`rescan_paths`], optionally re-reading files whose size and mtime match the stored stamp
/// (after a tag save that kept the old mtime, the stamp can't tell the file changed).
pub fn rescan_paths_forced(
    db: &mut Db,
    root: &RootRow,
    paths: &[PathBuf],
    opts: &ScanOptions,
    force: bool,
) -> Result<ScanSummary, DbError> {
    let mut summary = ScanSummary {
        available: true,
        ..Default::default()
    };
    let mut batch = Vec::new();
    let mut removed = Vec::new();
    let stamps = db.scan_stamps(root.id)?;
    for p in paths.iter().filter(|p| p.starts_with(&root.path)) {
        let rel_parts_excluded = p
            .strip_prefix(&root.path)
            .map(|rel| {
                rel.components().any(|c| {
                    let n = c.as_os_str().to_string_lossy();
                    (opts.exclude_hidden && n.starts_with('.'))
                        || opts.exclude_names.iter().any(|x| *x == n)
                        || opts.playlist_dir_names.iter().any(|x| *x == n)
                })
            })
            .unwrap_or(true);
        if rel_parts_excluded || opts.exclude_paths.iter().any(|x| p.starts_with(x)) {
            continue;
        }
        match std::fs::metadata(p) {
            Ok(m) if m.is_file() && is_audio_file(p) => {
                let mtime = mtime_ns(&m);
                if !force && !opts.forces(p) && stamps.get(p).is_some_and(|s| s.size == m.len() && s.mtime_ns == mtime)
                {
                    continue;
                }
                let meta = read_track_meta(p, opts.split.for_path(p)).unwrap_or_default();
                batch.push(ScannedTrack {
                    root_id: root.id,
                    path: p.clone(),
                    size: m.len(),
                    mtime_ns: mtime,
                    meta,
                });
            }
            Ok(m) if m.is_dir() => {
                // A directory appeared (moved in): walk just that subtree.
                for e in WalkDir::new(p).follow_links(true).into_iter().flatten() {
                    if e.file_type().is_file() && is_audio_file(e.path()) {
                        let Ok(md) = e.metadata() else { continue };
                        batch.push(ScannedTrack {
                            root_id: root.id,
                            path: e.path().to_path_buf(),
                            size: md.len(),
                            mtime_ns: mtime_ns(&md),
                            meta: read_track_meta(e.path(), opts.split.for_path(e.path())).unwrap_or_default(),
                        });
                    }
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // File or directory gone. Only trust this if the root itself is still there.
                if root.path.exists() {
                    removed.extend(stamps.iter().filter(|(sp, _)| sp.starts_with(p)).map(|(_, s)| s.id));
                }
            }
            Err(_) => {}
        }
    }
    summary.added_or_updated = batch.len();
    summary.removed = removed.len();
    db.upsert_tracks(&batch)?;
    db.delete_tracks(&removed)?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> ScanOptions {
        ScanOptions {
            exclude_hidden: true,
            exclude_names: vec!["lost+found".into()],
            playlist_dir_names: vec!["Playlists".into()],
            ..Default::default()
        }
    }

    #[test]
    fn scan_add_update_remove_and_playlist_dirs() {
        let t = tempfile::tempdir().unwrap();
        let root_path = t.path().join("music");
        std::fs::create_dir_all(root_path.join("A")).unwrap();
        std::fs::create_dir_all(root_path.join(".hidden")).unwrap();
        std::fs::create_dir_all(root_path.join("Playlists")).unwrap();
        // Not real audio: metadata reading fails, the file is still indexed.
        std::fs::write(root_path.join("A/01.flac"), b"not really flac").unwrap();
        std::fs::write(root_path.join("A/cover.jpg"), b"img").unwrap();
        std::fs::write(root_path.join(".hidden/x.mp3"), b"x").unwrap();
        std::fs::write(root_path.join("Playlists/p.mp3"), b"x").unwrap();

        let mut db = Db::open_in_memory().unwrap();
        db.upsert_root(&root_path).unwrap();
        let root = db.roots().unwrap().remove(0);
        let cancel = AtomicBool::new(false);
        let mut events = vec![];
        let s = scan_root(&mut db, &root, &opts(), &cancel, |e| events.push(e)).unwrap();
        assert_eq!(s.added_or_updated, 1);
        assert!(events.contains(&ScanEvent::PlaylistDir(root_path.join("Playlists"))));

        // Unchanged rescan.
        let root = db.roots().unwrap().remove(0);
        let s = scan_root(&mut db, &root, &opts(), &cancel, |_| {}).unwrap();
        assert_eq!((s.added_or_updated, s.unchanged, s.removed), (0, 1, 0));

        // Removal.
        std::fs::remove_file(root_path.join("A/01.flac")).unwrap();
        std::fs::write(root_path.join("A/keep.mp3"), b"y").unwrap();
        let s = scan_root(&mut db, &root, &opts(), &cancel, |_| {}).unwrap();
        assert_eq!((s.added_or_updated, s.removed), (1, 1));
    }

    #[test]
    fn missing_or_emptied_root_keeps_tracks() {
        let t = tempfile::tempdir().unwrap();
        let root_path = t.path().join("usb");
        std::fs::create_dir_all(&root_path).unwrap();
        std::fs::write(root_path.join("a.mp3"), b"x").unwrap();
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_root(&root_path).unwrap();
        let cancel = AtomicBool::new(false);
        let root = db.roots().unwrap().remove(0);
        scan_root(&mut db, &root, &opts(), &cancel, |_| {}).unwrap();

        // Drive "unmounted": mount point exists but is empty.
        std::fs::remove_file(root_path.join("a.mp3")).unwrap();
        let root = db.roots().unwrap().remove(0);
        let s = scan_root(&mut db, &root, &opts(), &cancel, |_| {}).unwrap();
        assert!(!s.available);
        let tracks = db.all_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert!(!tracks[0].available);

        // Root gone entirely.
        std::fs::remove_dir(&root_path).unwrap();
        let s = scan_root(&mut db, &root, &opts(), &cancel, |_| {}).unwrap();
        assert!(!s.available);
        assert_eq!(db.all_tracks().unwrap().len(), 1);
    }

    #[test]
    fn changed_device_id_with_tracks_present_is_available() {
        // btrfs hands out a new st_dev at every boot: a stale id must not hide the library.
        let t = tempfile::tempdir().unwrap();
        let root_path = t.path().join("music");
        std::fs::create_dir_all(&root_path).unwrap();
        let track = root_path.join("a.mp3");
        std::fs::write(&track, b"x").unwrap();
        let dev = std::fs::metadata(&root_path).unwrap().dev();
        let stale = dev.wrapping_add(1);
        assert!(check_root(&root_path, Some(stale), std::slice::from_ref(&track)).available);

        // Same stale id, but the known tracks are gone (non-empty unmounted mount point).
        std::fs::remove_file(&track).unwrap();
        std::fs::write(root_path.join("stray.txt"), b"y").unwrap();
        assert!(!check_root(&root_path, Some(stale), std::slice::from_ref(&track)).available);
    }

    #[test]
    fn rescan_paths_handles_create_and_delete() {
        let t = tempfile::tempdir().unwrap();
        let root_path = t.path().join("m");
        std::fs::create_dir_all(root_path.join("B")).unwrap();
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_root(&root_path).unwrap();
        let root = db.roots().unwrap().remove(0);
        std::fs::write(root_path.join("B/1.mp3"), b"x").unwrap();
        let s = rescan_paths(&mut db, &root, &[root_path.join("B")], &opts()).unwrap();
        assert_eq!(s.added_or_updated, 1);
        std::fs::remove_dir_all(root_path.join("B")).unwrap();
        let s = rescan_paths(&mut db, &root, &[root_path.join("B")], &opts()).unwrap();
        assert_eq!(s.removed, 1);
    }
}

#[cfg(test)]
mod parallel_tests {
    use super::*;

    /// More files than one batch and one thread: every file is indexed exactly once, with its own
    /// metadata (order preserved by `read_many`), and an unreadable file is indexed anyway.
    #[test]
    fn parallel_read_keeps_each_files_own_tags() {
        let t = tempfile::tempdir().unwrap();
        let root_path = t.path().join("m");
        for i in 0..(BATCH + 40) {
            melatonin_testkit::TinyFlac::new()
                .tag("TITLE", &format!("T{i}"))
                .tag("ALBUM", "Big")
                .tag("TRACKNUMBER", &(i + 1).to_string())
                .write(&root_path.join(format!("{i:04}.flac")));
        }
        melatonin_testkit::write_file(&root_path.join("broken.flac"), b"junk");
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_root(&root_path).unwrap();
        let root = db.roots().unwrap().remove(0);
        let mut warnings = 0;
        let s = scan_root(&mut db, &root, &ScanOptions::default(), &AtomicBool::new(false), |e| {
            if matches!(e, ScanEvent::Warning(_)) {
                warnings += 1;
            }
        })
        .unwrap();
        assert_eq!(s.added_or_updated, BATCH + 41);
        assert_eq!(warnings, 1);
        let all = db.all_tracks().unwrap();
        assert_eq!(all.len(), BATCH + 41);
        for i in [0, 7, BATCH - 1, BATCH, BATCH + 39] {
            let tr = db
                .track_by_path(&root_path.join(format!("{i:04}.flac")))
                .unwrap()
                .unwrap();
            assert_eq!(tr.meta.title.as_deref(), Some(format!("T{i}").as_str()));
        }
    }

    /// A FLAC with no audio frames and the given comments (hand-built, as in metadata.rs).
    fn flac_with(comments: &[&str]) -> Vec<u8> {
        let mut out = b"fLaC".to_vec();
        out.extend([0x00, 0, 0, 34, 0x10, 0x00, 0x10, 0x00]);
        out.extend([0; 6]);
        out.extend(((44100u64 << 44) | (1 << 41) | (15 << 36)).to_be_bytes());
        out.extend([0; 16]);
        let mut vc = Vec::new();
        vc.extend(4u32.to_le_bytes());
        vc.extend(b"test");
        vc.extend((comments.len() as u32).to_le_bytes());
        for c in comments {
            vc.extend((c.len() as u32).to_le_bytes());
            vc.extend(c.as_bytes());
        }
        out.push(0x80 | 4);
        out.extend(&(vc.len() as u32).to_be_bytes()[1..]);
        out.extend(vc);
        out
    }

    #[test]
    fn changed_split_separators_read_unchanged_files_again() {
        use melatonin_core::config::SplitRules;
        let t = tempfile::tempdir().unwrap();
        let root_path = t.path().join("music");
        std::fs::create_dir_all(&root_path).unwrap();
        std::fs::write(root_path.join("1.flac"), flac_with(&["TITLE=x", "ARTIST=a; b"])).unwrap();
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_root(&root_path).unwrap();
        let root = db.roots().unwrap().remove(0);
        let cancel = AtomicBool::new(false);
        let artists = |db: &Db| db.all_tracks().unwrap()[0].meta.artists.clone();

        let none = ScanOptions::default();
        scan_root(&mut db, &root, &none, &cancel, |_| {}).unwrap();
        assert_eq!(artists(&db), ["a; b"]);
        // The file did not change, so a plain rescan keeps what it read.
        let rules = SplitRules {
            default: vec![";".into()],
            folders: vec![],
        };
        let split = ScanOptions::default().with_split_rules(rules);
        let s = scan_root(&mut db, &root, &split, &cancel, |_| {}).unwrap();
        assert_eq!(s.added_or_updated, 0);
        assert_eq!(artists(&db), ["a; b"]);
        // Forcing a folder reads it again with the new rules; the file itself is untouched.
        let before = std::fs::read(root_path.join("1.flac")).unwrap();
        let forced = split.clone().forcing_under(vec![root_path.clone()]);
        let s = scan_root(&mut db, &root, &forced, &cancel, |_| {}).unwrap();
        assert_eq!(s.added_or_updated, 1);
        assert_eq!(artists(&db), ["a", "b"]);
        assert_eq!(std::fs::read(root_path.join("1.flac")).unwrap(), before);
    }
}
