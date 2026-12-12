//! Artwork thumbnail service (spec §6, plan 3.7, and the playlist art of 4.6).
//!
//! The UI asks for `(target, size)` and later receives `Event::Artwork { target, size, path }`.
//! `path` is a cached PNG, or `None` when the target has no art (draw the placeholder).
//! Nothing here runs on the UI thread: two worker threads resolve the source image, scale it and
//! write the thumbnail into `~/.cache/melatonin/artwork/` through `AppFs`. Source images are only
//! read.
//!
//! Scheduling: **newest request first.** A grid being scrolled asks for the cards now on screen
//! last, so those are served before the ones that scrolled past. Asking for something already
//! queued is a no-op, so the UI may re-request freely. There is no cancel: a stale thumbnail is
//! cheap, it just lands in the cache.
//!
//! Resolution:
//! * `Album`: DB override → cover file next to the tracks → embedded art of the first track that
//!   has any → none.
//! * `Track`: the track's own embedded art → the album's art. (The now-playing precedence.)
//! * `Playlist`: DB override (`artwork_override("playlist", <playlist path>)`) → 2×2 mosaic of the
//!   first four distinct album covers in playlist order → none. The caller passes the track paths
//!   because only the playlists service reads playlist files.
//!
//! TODO: lower the worker threads' CPU priority (their disk access keeps normal I/O priority:
//! the user is waiting for these thumbnails).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender, select};
use melatonin_core::artwork::ArtworkSource;
use melatonin_core::config::LibraryConfig;
use melatonin_core::fs_safety::AppFs;
use melatonin_core::model::AlbumId;
use melatonin_core::paths::AppPaths;
use melatonin_library::artwork::{playlist_mosaic, resolve_album_artwork, resolve_track_artwork, thumbnail};
use melatonin_storage::Db;
use parking_lot::Mutex;

use crate::{Event, EventSink, ServiceError};

/// Threads generating thumbnails.
pub const ARTWORK_THREADS: usize = 2;

/// What the art is for. Cheap to clone and hash: it is the key of the UI's texture cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ArtworkTarget {
    Album(AlbumId),
    /// A track (now-playing, queue rows): its embedded art, else its album's.
    Track(PathBuf),
    /// A playlist, identified by its file path.
    Playlist(PathBuf),
}

struct Job {
    target: ArtworkTarget,
    size: u32,
    /// Playlist tracks in order (empty for the other targets).
    tracks: Vec<PathBuf>,
}

struct Shared {
    /// Pending jobs; the newest is served first.
    queue: Mutex<Vec<Job>>,
    /// `(target, size)` of every queued or running job, to drop duplicates.
    pending: Mutex<HashSet<(ArtworkTarget, u32)>>,
    config: Mutex<LibraryConfig>,
}

/// Cheap to clone; safe to call from any thread.
#[derive(Clone)]
pub struct ArtworkClient {
    shared: Arc<Shared>,
    wake: Sender<()>,
}

impl ArtworkClient {
    /// Ask for a thumbnail of `size` px (one of `melatonin_library::artwork::THUMB_SIZES`).
    pub fn request(&self, target: ArtworkTarget, size: u32) {
        self.push(Job {
            target,
            size,
            tracks: Vec::new(),
        });
    }

    /// Ask for a playlist's art; `tracks` are its track paths in playlist order.
    pub fn request_playlist(&self, playlist: PathBuf, tracks: Vec<PathBuf>, size: u32) {
        self.push(Job {
            target: ArtworkTarget::Playlist(playlist),
            size,
            tracks,
        });
    }

    /// Cover-file names and precedence come from the config.
    pub fn set_library_config(&self, cfg: &LibraryConfig) {
        *self.shared.config.lock() = cfg.clone();
    }

    fn push(&self, job: Job) {
        if !self.shared.pending.lock().insert((job.target.clone(), job.size)) {
            // Already queued: a playlist's newer track list must replace the older one.
            if matches!(job.target, ArtworkTarget::Playlist(_))
                && let Some(queued) = self
                    .shared
                    .queue
                    .lock()
                    .iter_mut()
                    .find(|q| q.target == job.target && q.size == job.size)
            {
                queued.tracks = job.tracks;
            }
            return;
        }
        self.shared.queue.lock().push(job);
        let _ = self.wake.send(());
    }
}

pub fn spawn(
    paths: AppPaths,
    config: LibraryConfig,
    fs: AppFs,
    sink: EventSink,
    shutdown: Receiver<()>,
) -> Result<ArtworkClient, ServiceError> {
    let (wake_tx, wake_rx) = crossbeam_channel::unbounded::<()>();
    let shared = Arc::new(Shared {
        queue: Mutex::default(),
        pending: Mutex::default(),
        config: Mutex::new(config),
    });
    for n in 0..ARTWORK_THREADS {
        let mut worker = Worker {
            db: Db::open(&paths.database_file())?,
            cache_dir: paths.artwork_cache_dir(),
            fs: fs.clone(),
            sink: sink.clone(),
            shared: shared.clone(),
        };
        let (wake_rx, shutdown) = (wake_rx.clone(), shutdown.clone());
        std::thread::Builder::new()
            .name(format!("melatonin-artwork-{n}"))
            .spawn(move || {
                loop {
                    select! {
                        recv(wake_rx) -> w => if w.is_ok() { worker.work_one() } else { return },
                        recv(shutdown) -> _ => return,
                    }
                }
            })
            .map_err(|e| ServiceError::Other(e.to_string()))?;
    }
    Ok(ArtworkClient { shared, wake: wake_tx })
}

struct Worker {
    db: Db,
    cache_dir: PathBuf,
    fs: AppFs,
    sink: EventSink,
    shared: Arc<Shared>,
}

impl Worker {
    fn work_one(&mut self) {
        let Some(job) = self.shared.queue.lock().pop() else {
            return; // another worker took it
        };
        let cfg = self.shared.config.lock().clone();
        let path = self.generate(&job, &cfg);
        self.shared.pending.lock().remove(&(job.target.clone(), job.size));
        self.sink.send(Event::Artwork {
            target: job.target,
            size: job.size,
            path,
        });
    }

    fn generate(&self, job: &Job, cfg: &LibraryConfig) -> Option<PathBuf> {
        match &job.target {
            ArtworkTarget::Playlist(path) => self.playlist(path, &job.tracks, job.size, cfg),
            target => {
                let src = self.source(target, cfg);
                thumbnail(&self.fs, &self.cache_dir, &src, job.size)
            }
        }
    }

    fn source(&self, target: &ArtworkTarget, cfg: &LibraryConfig) -> ArtworkSource {
        match target {
            ArtworkTarget::Album(id) => self.album_source(id, cfg),
            ArtworkTarget::Track(path) => match self.db.track_by_path(path) {
                Ok(Some(track)) => resolve_track_artwork(&track, || match &track.album_id {
                    Some(id) => self.album_source(id, cfg),
                    None => ArtworkSource::Placeholder,
                }),
                _ => ArtworkSource::Placeholder,
            },
            ArtworkTarget::Playlist(_) => ArtworkSource::Placeholder,
        }
    }

    fn album_source(&self, id: &AlbumId, cfg: &LibraryConfig) -> ArtworkSource {
        let Ok(Some(album)) = self.db.album(id) else {
            return ArtworkSource::Placeholder; // regrouped or removed meanwhile
        };
        let tracks = self.db.album_tracks(id).unwrap_or_default();
        let override_image = self.db.artwork_override("album", id.as_str()).ok().flatten();
        resolve_album_artwork(override_image.as_deref(), &album.directory, &tracks, cfg)
    }

    fn playlist(&self, playlist: &Path, tracks: &[PathBuf], size: u32, cfg: &LibraryConfig) -> Option<PathBuf> {
        let key = playlist.to_string_lossy();
        if let Ok(Some(image)) = self.db.artwork_override("playlist", &key)
            && image.is_file()
        {
            return thumbnail(&self.fs, &self.cache_dir, &ArtworkSource::Override(image), size);
        }
        // One cover per distinct album, in playlist order (the mosaic keeps the first four).
        let mut seen: HashSet<AlbumId> = HashSet::new();
        let mut covers = Vec::new();
        for path in tracks {
            let Ok(Some(track)) = self.db.track_by_path(path) else {
                continue;
            };
            let Some(album) = track.album_id else { continue };
            if seen.insert(album.clone()) {
                covers.push(self.album_source(&album, cfg));
            }
            // Albums without art don't count towards the four covers of the mosaic.
            if covers
                .iter()
                .filter(|c| !matches!(c, ArtworkSource::Placeholder))
                .count()
                >= 4
            {
                break;
            }
        }
        playlist_mosaic(&self.fs, &self.cache_dir, &covers, size)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use std::sync::atomic::AtomicBool;

    use melatonin_core::grouping::GroupingOptions;
    use melatonin_core::model::{AlbumSort, SortDirection};
    use melatonin_library::regroup::regroup_library;
    use melatonin_library::scanner::{ScanOptions, scan_root};
    use melatonin_testkit::{TinyFlac, build_library, snapshot, solid_jpeg, write_file};

    use super::*;

    struct Fx {
        t: tempfile::TempDir,
        w: Worker,
        client: ArtworkClient,
        ui: async_channel::Receiver<Event>,
        music: PathBuf,
    }

    /// A scanned library at `<tmp>/music`, built by `fill`.
    fn fx(fill: impl FnOnce(&Path)) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        fs.create_dir_all(&paths.data_dir).unwrap();
        let music = t.path().join("music");
        fill(&music);
        let mut db = Db::open(&paths.database_file()).unwrap();
        db.upsert_root(&music).unwrap();
        let root = db.roots().unwrap().remove(0);
        scan_root(&mut db, &root, &ScanOptions::default(), &AtomicBool::new(false), |_| {}).unwrap();
        regroup_library(
            &mut db,
            &GroupingOptions {
                compilation_artist: "Various Artists".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let (utx, ui) = async_channel::unbounded();
        let (wake, _wake_rx) = crossbeam_channel::unbounded();
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            pending: Mutex::default(),
            config: Mutex::new(LibraryConfig::default()),
        });
        let w = Worker {
            db,
            cache_dir: paths.artwork_cache_dir(),
            fs,
            sink: EventSink(utx),
            shared: shared.clone(),
        };
        Fx {
            t,
            w,
            client: ArtworkClient { shared, wake },
            ui,
            music,
        }
    }

    impl Fx {
        fn album(&self, title: &str) -> AlbumId {
            let albums = self.w.db.albums(AlbumSort::Title, SortDirection::Ascending).unwrap();
            albums.into_iter().find(|a| a.title == title).unwrap().id
        }
        /// Run every queued job and return the events, in the order they completed.
        fn run(&mut self) -> Vec<(ArtworkTarget, u32, Option<PathBuf>)> {
            while !self.client.shared.queue.lock().is_empty() {
                self.w.work_one();
            }
            std::iter::from_fn(|| self.ui.try_recv().ok())
                .filter_map(|e| match e {
                    Event::Artwork { target, size, path } => Some((target, size, path)),
                    _ => None,
                })
                .collect()
        }
    }

    /// RGB of the pixel at (x, y) of a PNG.
    fn px(path: &Path, x: u32, y: u32) -> [u8; 3] {
        image::open(path).unwrap().to_rgb8().get_pixel(x, y).0
    }
    fn near(a: [u8; 3], b: [u8; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| x.abs_diff(y) < 40)
    }

    const RED: [u8; 3] = [200, 30, 30]; // embedded art of Album One, track 1
    const BLUE: [u8; 3] = [10, 120, 200]; // cover.jpg of Album One

    #[test]
    fn album_art_prefers_the_cover_file_and_lands_in_the_cache() {
        let mut f = fx(|m| {
            build_library(m);
        });
        let id = f.album("Album One");
        f.client.request(ArtworkTarget::Album(id.clone()), 64);
        let events = f.run();
        let (target, size, path) = &events[0];
        assert_eq!((target, *size), (&ArtworkTarget::Album(id), 64));
        let path = path.as_ref().expect("thumbnail");
        assert!(path.starts_with(f.t.path().join("cache")), "{path:?}");
        assert!(near(px(path, 32, 32), BLUE), "{:?}", px(path, 32, 32));
        assert_eq!(image::image_dimensions(path).unwrap(), (64, 64));
    }

    #[test]
    fn track_art_prefers_its_own_embedded_picture_then_the_album() {
        let mut f = fx(|m| {
            build_library(m);
        });
        let one = f.music.join("Artist A/Album One");
        f.client.request(ArtworkTarget::Track(one.join("01.flac")), 64);
        f.client.request(ArtworkTarget::Track(one.join("02.flac")), 64);
        let events = f.run();
        let by = |name: &str| {
            events
                .iter()
                .find(|(t, ..)| *t == ArtworkTarget::Track(one.join(name)))
                .and_then(|(.., p)| p.clone())
                .unwrap()
        };
        assert!(near(px(&by("01.flac"), 32, 32), RED));
        assert!(near(px(&by("02.flac"), 32, 32), BLUE), "falls back to the album cover");
    }

    #[test]
    fn targets_without_art_answer_none() {
        let mut f = fx(|m| {
            build_library(m);
        });
        let mixtape = f.album("Mixtape");
        f.client.request(ArtworkTarget::Album(mixtape), 64);
        f.client.request(ArtworkTarget::Album(AlbumId::from_key("gone")), 64);
        f.client.request(ArtworkTarget::Track(f.music.join("nope.flac")), 64);
        let events = f.run();
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|(.., p)| p.is_none()), "{events:?}");
    }

    #[test]
    fn duplicate_requests_are_dropped_and_the_newest_is_served_first() {
        let mut f = fx(|m| {
            build_library(m);
        });
        let (a, b) = (f.album("Album One"), f.album("Album Two"));
        f.client.request(ArtworkTarget::Album(a.clone()), 64);
        f.client.request(ArtworkTarget::Album(b.clone()), 64);
        f.client.request(ArtworkTarget::Album(a.clone()), 64); // duplicate of the first
        f.client.request(ArtworkTarget::Album(a.clone()), 192); // a different size is a different job
        assert_eq!(f.client.shared.queue.lock().len(), 3);
        let order: Vec<_> = f.run().into_iter().map(|(t, s, _)| (t, s)).collect();
        assert_eq!(
            order,
            [
                (ArtworkTarget::Album(a.clone()), 192),
                (ArtworkTarget::Album(b), 64),
                (ArtworkTarget::Album(a.clone()), 64)
            ]
        );
        // Finished jobs can be asked for again (e.g. after the UI cache evicted them).
        f.client.request(ArtworkTarget::Album(a), 64);
        assert_eq!(f.client.shared.queue.lock().len(), 1);
    }

    fn four_albums(m: &Path) {
        for (i, rgb) in [[250, 0, 0], [0, 250, 0], [0, 0, 250], [250, 250, 0]]
            .into_iter()
            .enumerate()
        {
            let dir = m.join(format!("Album{i}"));
            TinyFlac::new()
                .tags(&[
                    ("ALBUM", &format!("A{i}")),
                    ("ARTIST", "X"),
                    ("TITLE", &format!("t{i}")),
                ])
                .write(&dir.join("01.flac"));
            write_file(&dir.join("cover.jpg"), &solid_jpeg(300, 300, rgb));
        }
    }

    #[test]
    fn playlist_art_is_a_mosaic_of_the_first_four_distinct_covers() {
        let mut f = fx(four_albums);
        let m = f.music.clone();
        // Track order decides tile order; a repeated album does not take a second tile.
        let tracks: Vec<PathBuf> = [2, 0, 2, 3, 1]
            .iter()
            .map(|i| m.join(format!("Album{i}/01.flac")))
            .collect();
        let playlist = f.t.path().join("list.m3u8");
        f.client.request_playlist(playlist.clone(), tracks, 64);
        let (target, _, path) = f.run().remove(0);
        assert_eq!(target, ArtworkTarget::Playlist(playlist));
        let p = path.expect("mosaic");
        assert!(near(px(&p, 8, 8), [0, 0, 250]), "top-left = album 2");
        assert!(near(px(&p, 56, 8), [250, 0, 0]), "top-right = album 0");
        assert!(near(px(&p, 8, 56), [250, 250, 0]), "bottom-left = album 3");
        assert!(near(px(&p, 56, 56), [0, 250, 0]), "bottom-right = album 1");
    }

    /// Regression: three distinct covers give the first cover alone, the fourth one makes the mosaic.
    #[test]
    fn the_fourth_distinct_cover_makes_the_mosaic() {
        let mut f = fx(four_albums);
        let m = f.music.clone();
        let track = |i: usize| m.join(format!("Album{i}/01.flac"));
        let playlist = f.t.path().join("grow.m3u8");
        f.client
            .request_playlist(playlist.clone(), vec![track(0), track(1), track(2), track(2)], 64);
        let p = f.run().remove(0).2.unwrap();
        assert!(!p.file_name().unwrap().to_string_lossy().starts_with("mosaic-"));
        f.client
            .request_playlist(playlist, vec![track(0), track(1), track(2), track(2), track(3)], 64);
        let p = f.run().remove(0).2.unwrap();
        assert!(p.file_name().unwrap().to_string_lossy().starts_with("mosaic-"));
    }

    #[test]
    fn playlist_override_wins_and_few_covers_use_the_first() {
        let mut f = fx(four_albums);
        let m = f.music.clone();
        let playlist = f.t.path().join("p.m3u8");
        // Two distinct covers: no mosaic, the first cover alone.
        f.client.request_playlist(
            playlist.clone(),
            vec![m.join("Album1/01.flac"), m.join("Album3/01.flac")],
            64,
        );
        let p = f.run().remove(0).2.unwrap();
        assert!(near(px(&p, 32, 32), [0, 250, 0]));
        assert!(!p.file_name().unwrap().to_string_lossy().starts_with("mosaic-"));

        // A user-chosen image replaces it.
        let custom = f.t.path().join("custom.jpg");
        write_file(&custom, &solid_jpeg(300, 300, [120, 0, 120]));
        f.w.db
            .set_artwork_override("playlist", &playlist.to_string_lossy(), Some(&custom))
            .unwrap();
        f.client.request_playlist(playlist, vec![m.join("Album1/01.flac")], 192);
        let p = f.run().remove(0).2.unwrap();
        assert!(near(px(&p, 96, 96), [120, 0, 120]));
    }

    #[test]
    fn generating_thumbnails_never_touches_the_music_folder() {
        let mut f = fx(|m| {
            build_library(m);
        });
        let before = snapshot(&f.music);
        let id = f.album("Album One");
        for size in [64, 192, 384, 768] {
            f.client.request(ArtworkTarget::Album(id.clone()), size);
            f.client
                .request(ArtworkTarget::Track(f.music.join("Artist A/Album One/01.flac")), size);
        }
        assert_eq!(f.run().len(), 8);
        assert_eq!(snapshot(&f.music), before);
    }
}
