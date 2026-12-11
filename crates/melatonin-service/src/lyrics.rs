//! Lyrics service (spec §10). Two threads:
//!
//! * `melatonin-lyrics`: commands and the cheap, local part of the lookup (override file,
//!   embedded lyrics, `.lrc`/`.txt` next to the track). Answers immediately.
//! * `melatonin-lyrics-online`: blocking network lookups (providers, cache). It handles
//!   requests in order and skips any whose track is no longer current, and it drops results
//!   that arrive after the track changed, so skipping through the queue never piles up
//!   network work or shows lyrics of the previous song.
//!
//! Fetching happens only when a track starts (no prefetch). The player thread sends
//! `TrackChanged`. Resolution order is in `melatonin_lyrics` (override → embedded → local
//! file → cache → providers). Local sources and overrides always win over online ones.
//! Nothing here ever writes next to the user's music: overrides live in `lyric-overrides/`,
//! downloaded lyrics in the cache dir.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::{Receiver, Sender, select};
use melatonin_core::config::{Config, LyricsConfig};
use melatonin_core::fs_safety::AppFs;
use melatonin_core::m3u::content_hash;
use melatonin_core::paths::AppPaths;
use melatonin_lyrics::{
    Candidate, FoundLyrics, LyricsCache, LyricsProvider, LyricsQuery, LyricsSource, providers_from_config,
    resolve_local, resolve_online,
};
use melatonin_storage::Db;

use crate::{Event, EventSink, ServiceError};

/// Largest lyrics override we accept (guards against pasting a whole book).
const MAX_OVERRIDE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub enum LyricsCommand {
    /// A track started playing (sent by the player thread).
    TrackChanged(PathBuf),
    /// Re-resolve the current track from scratch (re-read local files, bypass the online cache).
    Refresh,
    /// Ask all providers for candidates (ignores local sources and the cache). Answers with
    /// `Event::LyricsCandidates`; nothing changes until the user picks one with `Choose`.
    FindOnline,
    /// Use this candidate for the current track: cached, so it is used on later plays too.
    /// An override or local lyrics file still takes precedence on the next play.
    Choose(Candidate),
    /// Store the user's own lyrics for a track (plain or LRC text). Empty text clears it.
    SetOverride {
        track: PathBuf,
        text: String,
    },
    ClearOverride(PathBuf),
    ConfigChanged(Box<Config>),
}

/// What the UI should show for the current track's lyrics.
#[derive(Debug, Clone, PartialEq)]
pub enum LyricsState {
    /// `lyrics.enabled = false`.
    Disabled,
    /// An online lookup is running.
    Searching,
    Found(FoundLyrics),
    NotFound,
}

enum Mode {
    /// Normal resolution through the cache. `force` bypasses the cached entry.
    Resolve { force: bool },
    /// Collect candidates from every provider.
    Candidates,
}

struct OnlineRequest {
    track: PathBuf,
    query: LyricsQuery,
    generation: u64,
    mode: Mode,
    config: LyricsConfig,
}

pub fn spawn(
    paths: AppPaths,
    config: Config,
    fs: AppFs,
    sink: EventSink,
    shutdown: Receiver<()>,
) -> Result<Sender<LyricsCommand>, ServiceError> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let (online_tx, online_rx) = crossbeam_channel::unbounded::<OnlineRequest>();
    let generation = Arc::new(AtomicU64::new(0));
    let db = Db::open(&paths.database_file())?;

    {
        let (sink, fs, paths, generation) = (sink.clone(), fs.clone(), paths.clone(), generation.clone());
        std::thread::Builder::new()
            .name("melatonin-lyrics-online".into())
            .spawn(move || {
                let cache = LyricsCache::new(paths.lyrics_cache_dir(), fs);
                // Ends when the main lyrics thread drops its sender.
                while let Ok(req) = online_rx.recv() {
                    let providers = providers_from_config(&req.config);
                    run_online(&req, &providers, &cache, &sink, &generation);
                }
            })
            .map_err(|e| ServiceError::Other(e.to_string()))?;
    }

    std::thread::Builder::new()
        .name("melatonin-lyrics".into())
        .spawn(move || {
            let mut w = Worker::new(db, paths, config, fs, sink, generation, online_tx);
            loop {
                select! {
                    recv(rx) -> c => match c {
                        Ok(c) => w.handle(c),
                        Err(_) => return,
                    },
                    recv(shutdown) -> _ => return,
                }
            }
        })
        .map_err(|e| ServiceError::Other(e.to_string()))?;
    Ok(tx)
}

/// Blocking part. Pure with respect to threads, so tests drive it with fake providers.
fn run_online(
    req: &OnlineRequest,
    providers: &[Box<dyn LyricsProvider>],
    cache: &LyricsCache,
    sink: &EventSink,
    generation: &AtomicU64,
) {
    let current = || generation.load(Ordering::SeqCst) == req.generation;
    if !current() {
        return; // the track changed while this waited in the queue
    }
    match req.mode {
        Mode::Resolve { force } => {
            let (found, all) = resolve_online(&req.query, providers, cache, req.config.prefer_synced, force);
            if !current() {
                return;
            }
            let state = found.map_or(LyricsState::NotFound, LyricsState::Found);
            sink.send(Event::Lyrics {
                track: req.track.clone(),
                state,
            });
            if !all.is_empty() {
                sink.send(Event::LyricsCandidates {
                    track: req.track.clone(),
                    candidates: all,
                });
            }
        }
        Mode::Candidates => {
            let mut all = Vec::new();
            for p in providers {
                match p.search(&req.query) {
                    Ok(c) => all.extend(c),
                    Err(e) => tracing::info!(provider = p.name(), "lyrics lookup failed: {e}"),
                }
            }
            if current() {
                sink.send(Event::LyricsCandidates {
                    track: req.track.clone(),
                    candidates: all,
                });
            }
        }
    }
}

struct Current {
    track: PathBuf,
    query: LyricsQuery,
}

struct Worker {
    db: Db,
    paths: AppPaths,
    config: Config,
    fs: AppFs,
    sink: EventSink,
    generation: Arc<AtomicU64>,
    online_tx: Sender<OnlineRequest>,
    current: Option<Current>,
}

/// Search parameters for a track: library metadata when known, else the file name.
/// Online lookups need both a title and an artist.
fn query_for(db: &Db, track: &Path) -> LyricsQuery {
    let meta = db.track_by_path(track).ok().flatten().map(|t| t.meta);
    let Some(m) = meta else {
        return LyricsQuery {
            title: track
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            ..Default::default()
        };
    };
    let artist = m
        .artists
        .first()
        .or_else(|| m.album_artists.first())
        .map(|a| melatonin_core::text::primary_artist(a).trim().to_string())
        .unwrap_or_default();
    LyricsQuery {
        title: m
            .title
            .clone()
            .or_else(|| track.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_default(),
        artist,
        album: m.album.clone(),
        duration_ms: m.audio.duration_ms,
    }
}

fn can_search_online(q: &LyricsQuery) -> bool {
    !q.title.trim().is_empty() && !q.artist.trim().is_empty()
}

impl Worker {
    fn new(
        db: Db,
        paths: AppPaths,
        config: Config,
        fs: AppFs,
        sink: EventSink,
        generation: Arc<AtomicU64>,
        online_tx: Sender<OnlineRequest>,
    ) -> Self {
        Self {
            db,
            paths,
            config,
            fs,
            sink,
            generation,
            online_tx,
            current: None,
        }
    }

    fn emit(&self, track: &Path, state: LyricsState) {
        self.sink.send(Event::Lyrics {
            track: track.to_path_buf(),
            state,
        });
    }

    fn override_file_for(&self, track: &Path) -> PathBuf {
        let h = &content_hash(track.as_os_str().as_encoded_bytes())[..16];
        self.paths.lyric_overrides_dir().join(format!("{h}.lrc"))
    }

    fn request(&self, cur: &Current, mode: Mode) {
        let _ = self.online_tx.send(OnlineRequest {
            track: cur.track.clone(),
            query: cur.query.clone(),
            generation: self.generation.load(Ordering::SeqCst),
            mode,
            config: self.config.lyrics.clone(),
        });
    }

    /// Resolve lyrics for `track` (new generation: older in-flight lookups become stale).
    fn resolve(&mut self, track: PathBuf, force: bool) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let query = query_for(&self.db, &track);
        self.current = Some(Current {
            track: track.clone(),
            query,
        });
        let lc = &self.config.lyrics;
        if !lc.enabled {
            return self.emit(&track, LyricsState::Disabled);
        }
        let override_file = self.db.lyric_override(&track).ok().flatten();
        if let Some(found) = resolve_local(&track, override_file.as_deref(), lc.prefer_synced) {
            return self.emit(&track, LyricsState::Found(found));
        }
        let cur = self.current.as_ref().expect("just set");
        if lc.online && can_search_online(&cur.query) {
            self.emit(&track, LyricsState::Searching);
            self.request(cur, Mode::Resolve { force });
        } else {
            self.emit(&track, LyricsState::NotFound);
        }
    }

    fn handle(&mut self, cmd: LyricsCommand) {
        use LyricsCommand::*;
        match cmd {
            TrackChanged(track) => self.resolve(track, false),
            Refresh => {
                if let Some(track) = self.current.as_ref().map(|c| c.track.clone()) {
                    self.resolve(track, true);
                }
            }
            FindOnline => {
                let Some(cur) = &self.current else { return };
                if self.config.lyrics.enabled && self.config.lyrics.online && can_search_online(&cur.query) {
                    self.request(cur, Mode::Candidates);
                } else {
                    self.sink.send(Event::LyricsCandidates {
                        track: cur.track.clone(),
                        candidates: vec![],
                    });
                }
            }
            Choose(c) => {
                let Some(cur) = &self.current else { return };
                let found = FoundLyrics {
                    lyrics: c.lyrics,
                    source: LyricsSource::Online {
                        provider: c.provider,
                        id: c.id,
                    },
                };
                LyricsCache::new(self.paths.lyrics_cache_dir(), self.fs.clone()).put(&cur.query, &found);
                self.emit(&cur.track.clone(), LyricsState::Found(found));
            }
            SetOverride { track, text } => {
                if text.trim().is_empty() {
                    return self.handle(ClearOverride(track));
                }
                if text.len() > MAX_OVERRIDE_BYTES {
                    self.sink
                        .send(Event::Toast("Those lyrics are too long to save (limit 1 MB).".into()));
                    return;
                }
                let file = self.override_file_for(&track);
                let saved = self
                    .fs
                    .create_dir_all(&self.paths.lyric_overrides_dir())
                    .and_then(|()| self.fs.write_atomic(&file, text.as_bytes()));
                match saved.map_err(|e| e.to_string()).and_then(|()| {
                    self.db
                        .set_lyric_override(&track, Some(&file))
                        .map_err(|e| e.to_string())
                }) {
                    Ok(()) => self.refresh_if_current(&track),
                    Err(e) => self.sink.send(Event::Toast(format!("Could not save the lyrics: {e}"))),
                }
            }
            ClearOverride(track) => {
                let file = self.db.lyric_override(&track).ok().flatten();
                if let Err(e) = self.db.set_lyric_override(&track, None) {
                    self.sink
                        .send(Event::Toast(format!("Could not remove the lyrics: {e}")));
                    return;
                }
                if let Some(f) = file {
                    // Only ever delete files inside our own overrides dir.
                    if f.starts_with(self.paths.lyric_overrides_dir()) {
                        let _ = self.fs.remove_file(&f);
                    }
                }
                self.refresh_if_current(&track);
            }
            ConfigChanged(cfg) => {
                let changed = cfg.lyrics != self.config.lyrics;
                self.config = *cfg;
                if changed && let Some(track) = self.current.as_ref().map(|c| c.track.clone()) {
                    self.resolve(track, false);
                }
            }
        }
    }

    fn refresh_if_current(&mut self, track: &Path) {
        if self.current.as_ref().is_some_and(|c| c.track == track) {
            self.resolve(track.to_path_buf(), false);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use melatonin_core::lyrics::Lyrics;
    use melatonin_core::model::TrackMeta;
    use melatonin_storage::ScannedTrack;

    use super::*;

    struct Fx {
        _t: tempfile::TempDir,
        w: Worker,
        ui: async_channel::Receiver<Event>,
        online: Receiver<OnlineRequest>,
        music: PathBuf,
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        fs.create_dir_all(&paths.data_dir).unwrap();
        let db = Db::open(&paths.database_file()).unwrap();
        let music = t.path().join("music");
        std::fs::create_dir_all(&music).unwrap();
        let (utx, ui) = async_channel::unbounded();
        let (otx, online) = crossbeam_channel::unbounded();
        let w = Worker::new(
            db,
            paths,
            Config::default(),
            fs,
            EventSink(utx),
            Arc::new(AtomicU64::new(0)),
            otx,
        );
        Fx {
            _t: t,
            w,
            ui,
            online,
            music,
        }
    }

    fn drain(rx: &async_channel::Receiver<Event>) -> Vec<Event> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn states(evs: &[Event]) -> Vec<LyricsState> {
        evs.iter()
            .filter_map(|e| match e {
                Event::Lyrics { state, .. } => Some(state.clone()),
                _ => None,
            })
            .collect()
    }

    /// Index a track with metadata so online lookups have title + artist.
    fn index(f: &mut Fx, name: &str, title: &str, artist: &str) -> PathBuf {
        let path = f.music.join(name);
        std::fs::write(&path, b"not audio").unwrap();
        let root = f.w.db.upsert_root(&f.music).unwrap();
        f.w.db
            .upsert_tracks(&[ScannedTrack {
                root_id: root,
                path: path.clone(),
                size: 9,
                mtime_ns: 1,
                meta: TrackMeta {
                    title: Some(title.into()),
                    artists: vec![artist.into()],
                    ..Default::default()
                },
            }])
            .unwrap();
        path
    }

    #[test]
    fn local_lrc_answers_immediately_without_going_online() {
        let mut f = fx();
        let track = index(&mut f, "a.flac", "Song", "Band feat. Guest");
        std::fs::write(track.with_extension("lrc"), "[00:01.00]hello").unwrap();
        f.w.handle(LyricsCommand::TrackChanged(track));
        let st = states(&drain(&f.ui));
        assert!(matches!(st.as_slice(), [LyricsState::Found(l)] if l.lyrics.synced));
        assert!(
            f.online.try_recv().is_err(),
            "no network request when local lyrics exist"
        );
    }

    #[test]
    fn missing_lyrics_search_online_with_the_primary_artist() {
        let mut f = fx();
        let track = index(&mut f, "a.flac", "Song", "Band feat. Guest");
        f.w.handle(LyricsCommand::TrackChanged(track.clone()));
        assert_eq!(states(&drain(&f.ui)), vec![LyricsState::Searching]);
        let req = f.online.try_recv().unwrap();
        assert_eq!((req.query.title.as_str(), req.query.artist.as_str()), ("Song", "Band"));
        assert!(matches!(req.mode, Mode::Resolve { force: false }));
        assert_eq!(req.track, track);
    }

    #[test]
    fn no_artist_disabled_and_offline_never_search() {
        let mut f = fx();
        // A file that is not in the library has no artist.
        let loose = f.music.join("loose.flac");
        std::fs::write(&loose, b"x").unwrap();
        f.w.handle(LyricsCommand::TrackChanged(loose));
        assert_eq!(states(&drain(&f.ui)), vec![LyricsState::NotFound]);

        let track = index(&mut f, "a.flac", "Song", "Band");
        f.w.config.lyrics.online = false;
        f.w.handle(LyricsCommand::TrackChanged(track.clone()));
        assert_eq!(states(&drain(&f.ui)), vec![LyricsState::NotFound]);

        f.w.config.lyrics.enabled = false;
        f.w.handle(LyricsCommand::TrackChanged(track));
        assert_eq!(states(&drain(&f.ui)), vec![LyricsState::Disabled]);
        assert!(f.online.try_recv().is_err());
    }

    #[test]
    fn override_wins_is_stored_in_our_dir_and_can_be_cleared() {
        let mut f = fx();
        let track = index(&mut f, "a.flac", "Song", "Band");
        std::fs::write(track.with_extension("lrc"), "[00:01.00]from file").unwrap();
        f.w.handle(LyricsCommand::TrackChanged(track.clone()));
        drain(&f.ui);

        f.w.handle(LyricsCommand::SetOverride {
            track: track.clone(),
            text: "my own words".into(),
        });
        let st = states(&drain(&f.ui));
        let LyricsState::Found(found) = st.last().unwrap() else {
            panic!("{st:?}")
        };
        assert_eq!(found.source, LyricsSource::Override);
        assert_eq!(found.lyrics.lines[0].text, "my own words");
        let file = f.w.db.lyric_override(&track).unwrap().unwrap();
        assert!(file.starts_with(f.w.paths.lyric_overrides_dir()));
        assert!(!file.starts_with(&f.music), "never next to the user's music");

        f.w.handle(LyricsCommand::ClearOverride(track.clone()));
        let st = states(&drain(&f.ui));
        assert!(matches!(st.last(), Some(LyricsState::Found(l)) if matches!(l.source, LyricsSource::LocalFile(_))));
        assert!(!file.exists() && f.w.db.lyric_override(&track).unwrap().is_none());

        // Empty text means "clear"; oversized text is refused with a toast.
        f.w.handle(LyricsCommand::SetOverride {
            track: track.clone(),
            text: "x".repeat(MAX_OVERRIDE_BYTES + 1),
        });
        assert!(drain(&f.ui).iter().any(|e| matches!(e, Event::Toast(_))));
        assert!(f.w.db.lyric_override(&track).unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(track.with_extension("lrc")).unwrap(),
            "[00:01.00]from file"
        );
    }

    #[test]
    fn choose_caches_the_candidate_for_later_plays() {
        let mut f = fx();
        let track = index(&mut f, "a.flac", "Song", "Band");
        f.w.handle(LyricsCommand::TrackChanged(track));
        drain(&f.ui);
        f.w.handle(LyricsCommand::Choose(Candidate {
            provider: "lrclib".into(),
            id: "7".into(),
            title: "Song".into(),
            artist: "Band".into(),
            synced: false,
            lyrics: Lyrics::from_plain("la la"),
        }));
        assert!(matches!(states(&drain(&f.ui)).as_slice(), [LyricsState::Found(_)]));
        let cache = LyricsCache::new(f.w.paths.lyrics_cache_dir(), f.w.fs.clone());
        let q = f.w.current.as_ref().unwrap().query.clone();
        assert!(cache.get(&q).is_some());
    }

    #[test]
    fn refresh_and_find_online_use_the_right_modes() {
        let mut f = fx();
        let track = index(&mut f, "a.flac", "Song", "Band");
        f.w.handle(LyricsCommand::TrackChanged(track));
        f.online.try_recv().unwrap();
        f.w.handle(LyricsCommand::Refresh);
        assert!(matches!(
            f.online.try_recv().unwrap().mode,
            Mode::Resolve { force: true }
        ));
        f.w.handle(LyricsCommand::FindOnline);
        assert!(matches!(f.online.try_recv().unwrap().mode, Mode::Candidates));
    }

    // ---- the online half, with fake providers ----

    struct Fake(Vec<Candidate>);
    impl LyricsProvider for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn search(&self, _: &LyricsQuery) -> Result<Vec<Candidate>, melatonin_lyrics::ProviderError> {
            Ok(self.0.clone())
        }
    }

    fn cand(synced: bool) -> Candidate {
        Candidate {
            provider: "fake".into(),
            id: "1".into(),
            title: "Song".into(),
            artist: "Band".into(),
            synced,
            lyrics: if synced {
                melatonin_core::lyrics::parse_lrc("[00:01.00]x")
            } else {
                Lyrics::from_plain("x")
            },
        }
    }

    #[test]
    fn online_results_are_dropped_when_the_track_changed() {
        let f = fx();
        let cache = LyricsCache::new(f.w.paths.lyrics_cache_dir(), f.w.fs.clone());
        let providers: Vec<Box<dyn LyricsProvider>> = vec![Box::new(Fake(vec![cand(true)]))];
        let generation = AtomicU64::new(5);
        let req = |g| OnlineRequest {
            track: PathBuf::from("/t.flac"),
            query: LyricsQuery {
                title: "Song".into(),
                artist: "Band".into(),
                ..Default::default()
            },
            generation: g,
            mode: Mode::Resolve { force: false },
            config: LyricsConfig::default(),
        };

        run_online(&req(4), &providers, &cache, &f.w.sink, &generation); // stale
        assert!(drain(&f.ui).is_empty());

        run_online(&req(5), &providers, &cache, &f.w.sink, &generation); // current
        let evs = drain(&f.ui);
        assert!(matches!(states(&evs).as_slice(), [LyricsState::Found(l)] if l.lyrics.synced));
        assert!(
            evs.iter()
                .any(|e| matches!(e, Event::LyricsCandidates { candidates, .. } if candidates.len() == 1))
        );

        // Nothing found is reported as such.
        let none: Vec<Box<dyn LyricsProvider>> = vec![Box::new(Fake(vec![]))];
        let mut r = req(5);
        r.query.title = "Other".into();
        run_online(&r, &none, &cache, &f.w.sink, &generation);
        assert_eq!(states(&drain(&f.ui)), vec![LyricsState::NotFound]);

        // Candidate mode collects from every provider and never touches the cache.
        let two: Vec<Box<dyn LyricsProvider>> =
            vec![Box::new(Fake(vec![cand(true)])), Box::new(Fake(vec![cand(false)]))];
        let mut r = req(5);
        r.mode = Mode::Candidates;
        r.query.title = "Third".into();
        run_online(&r, &two, &cache, &f.w.sink, &generation);
        let evs = drain(&f.ui);
        assert!(
            evs.iter()
                .any(|e| matches!(e, Event::LyricsCandidates { candidates, .. } if candidates.len() == 2))
        );
        assert!(cache.get(&r.query).is_none());
    }
}
