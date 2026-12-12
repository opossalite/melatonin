//! Service layer: wires the subsystems together on background threads, independent of
//! any UI toolkit. The GTK app (and MPRIS) talk to it only through [`ServiceHandle`]
//! (commands in) and [`Event`]s (out, via an `async_channel` the UI awaits on its main
//! loop).
//!
//! Threads:
//! * `melatonin-player`: queue + engine (+ own DB connection). Commands, engine events, 4 Hz tick.
//! * `melatonin-library`: scanning, regrouping, watcher events (own DB connection).
//! * `melatonin-playlists`: playlist tree, edits, overrides, conflicts, watcher (own DB connection).
//! * `melatonin-waveform`: seek-bar peaks for the current and next track, cached on disk.
//! * `melatonin-lyrics` (+ `-online`): lyrics lookup. The online thread does the blocking network I/O.
//! * GStreamer's own threads (engine bus thread, streaming threads).
//!
//! STATUS: player, library, playlists, lyrics, waveform and artwork are implemented. Config/theme hot
//! reload and the search index still need wiring here. See docs/IMPLEMENTATION_PLAN.md.

#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod artwork;
pub mod library;
pub mod lyrics;
pub mod player;
pub mod playlists;
pub mod tagedit;
pub mod verify;
pub mod waveform;

#[cfg(test)]
mod safety_tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, select, tick};
use melatonin_audio::devices::OutputDevice;
use melatonin_audio::tap::SpectrumTap;
use melatonin_audio::{Engine, EngineSettings};
use melatonin_core::config::Config;
use melatonin_core::fs_safety::AppFs;
use melatonin_core::paths::AppPaths;
use melatonin_core::queue::QueueEntry;
use melatonin_storage::{Db, state_keys};

pub use artwork::{ArtworkClient, ArtworkTarget};
pub use library::LibraryCommand;
pub use lyrics::{LyricsCommand, LyricsState};
pub use melatonin_lyrics::{Candidate, FoundLyrics, LyricsSource};
pub use player::{PlayerCommand, PlayerSnapshot};
pub use playlists::{PlaylistCommand, PlaylistView};
pub use tagedit::{OpenedFile, TagEditCommand, TrackAnalysis};
pub use verify::VerifyCommand;
pub use waveform::WaveformClient;

/// Everything the UI needs to hear about.
#[derive(Debug, Clone)]
pub enum Event {
    Player(Box<PlayerSnapshot>),
    Queue {
        entries: Vec<QueueEntry>,
        current: Option<usize>,
    },
    TrackChanged(QueueEntry),
    Devices(Vec<OutputDevice>),
    /// Albums or tracks changed. The UI re-queries the DB (cheap) and refreshes views.
    LibraryChanged,
    ScanProgress {
        root: PathBuf,
        seen: usize,
        changed: usize,
    },
    ScanFinished,
    /// External playlist directories found inside library roots.
    PlaylistDirsFound(Vec<PathBuf>),
    /// The playlist tree (managed + external roots) was rebuilt.
    PlaylistsTree(Vec<melatonin_playlists::PlaylistNode>),
    /// Answer to `PlaylistCommand::Load`, and sent again after a playlist was changed by a command.
    PlaylistLoaded(Box<PlaylistView>),
    /// A new managed playlist was created (create, import, save-as). The UI may navigate to it.
    PlaylistCreated(PathBuf),
    /// A managed playlist or folder was renamed or moved: views showing `old` must follow it.
    PlaylistRenamed {
        old: PathBuf,
        new: PathBuf,
    },
    /// A playlist file changed on disk behind our back (not one of our own writes).
    PlaylistChanged(PathBuf),
    /// The original of an edited external playlist changed: the user must resolve it.
    PlaylistConflict(PathBuf),
    /// Lyrics state of a track (see [`LyricsState`]). Only sent for the track that is current.
    Lyrics {
        track: PathBuf,
        state: LyricsState,
    },
    /// Peak data (0..=255 per bucket, 1200 buckets) for the CURRENT track's seek bar. Not sent
    /// when the track cannot be decoded: clear the old waveform on `TrackChanged`.
    Waveform {
        path: PathBuf,
        peaks: Vec<u8>,
    },
    /// A thumbnail requested through `ServiceHandle::artwork`. `path` is a cached PNG, or `None`
    /// when the target has no artwork (draw the placeholder).
    Artwork {
        target: ArtworkTarget,
        size: u32,
        path: Option<PathBuf>,
    },
    /// Alternatives from the online providers, for the lyrics source popover. `requested` is true
    /// only when the user asked to search (the UI must never open anything for an unrequested one).
    LyricsCandidates {
        track: PathBuf,
        candidates: Vec<Candidate>,
        requested: bool,
    },
    /// Every local lyrics source of the current track (embedded tag, `.lrc`, `.txt`), the one in
    /// use first. Sent after a lookup that found local lyrics.
    LyricsLocal {
        track: PathBuf,
        sources: Vec<FoundLyrics>,
    },
    /// Answer to `TagEditCommand::Open`.
    TagEditOpened {
        request: u64,
        files: Vec<OpenedFile>,
    },
    /// One file of a save finished (successfully or not).
    TagSaveProgress {
        done: usize,
        total: usize,
        current: PathBuf,
    },
    /// A save finished: one report per file, and one per external artwork operation.
    TagSaveFinished {
        request: u64,
        reports: Vec<melatonin_tagedit::save::FileReport>,
        art: Vec<melatonin_tagedit::save::ArtReport>,
    },
    /// Progress of a ReplayGain analysis (`done` of `total` tracks measured).
    ReplayGainProgress {
        done: usize,
        total: usize,
    },
    /// Answer to `TagEditCommand::AnalyzeReplayGain`. Feed the values to
    /// `melatonin_core::replaygain::rg_ops` to stage them as tag edits.
    ReplayGainAnalyzed {
        request: u64,
        tracks: Vec<TrackAnalysis>,
        /// Present when an album result was asked for.
        album: Option<Result<melatonin_core::replaygain::RgValues, String>>,
        cancelled: bool,
    },
    /// Progress of a manual audio check.
    VerifyProgress {
        done: usize,
        total: usize,
    },
    /// A run of audio checks ended. `problems` files failed.
    VerifyFinished {
        checked: usize,
        problems: usize,
        manual: bool,
    },
    /// Short user-facing message.
    Toast(String),
}

/// Cloneable event sender. Sending never blocks, and a closed UI is not an error.
#[derive(Clone)]
pub struct EventSink(async_channel::Sender<Event>);

impl EventSink {
    pub fn send(&self, ev: Event) {
        let _ = self.0.try_send(ev);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error(transparent)]
    Db(#[from] melatonin_storage::DbError),
    #[error(transparent)]
    Audio(#[from] melatonin_audio::EngineError),
    #[error(transparent)]
    Fs(#[from] melatonin_core::fs_safety::SafetyError),
    #[error("{0}")]
    Other(String),
}

/// Threads that listen on the shutdown channel (player, library, playlists, lyrics, waveform).
const SERVICE_THREADS: usize = 7 + artwork::ARTWORK_THREADS;

/// Handle used by the UI. Cheap to clone.
#[derive(Clone)]
pub struct ServiceHandle {
    player_tx: Sender<PlayerCommand>,
    library_tx: Sender<LibraryCommand>,
    playlists_tx: Sender<PlaylistCommand>,
    lyrics_tx: Sender<LyricsCommand>,
    verify_tx: Sender<VerifyCommand>,
    tagedit_tx: Sender<TagEditCommand>,
    tagedit_cancel: Arc<std::sync::atomic::AtomicBool>,
    fs: AppFs,
    artwork: ArtworkClient,
    shutdown_tx: Sender<()>,
    /// For the spectrum widget (read on the UI thread every frame; lock-light).
    pub spectrum_tap: Arc<SpectrumTap>,
    /// Query position / audible running time without a round-trip through the player thread.
    pub clock: Arc<dyn PlaybackClock>,
    pub paths: AppPaths,
}

/// Lock-free-ish reads the UI does every frame.
pub trait PlaybackClock: Send + Sync {
    fn position_ms(&self) -> Option<u64>;
    fn audible_running_time(&self) -> Option<u64>;
}

impl ServiceHandle {
    pub fn player(&self, cmd: PlayerCommand) {
        let _ = self.player_tx.send(cmd);
    }
    pub fn library(&self, cmd: LibraryCommand) {
        let _ = self.library_tx.send(cmd);
    }
    pub fn playlists(&self, cmd: PlaylistCommand) {
        let _ = self.playlists_tx.send(cmd);
    }
    pub fn lyrics(&self, cmd: LyricsCommand) {
        let _ = self.lyrics_tx.send(cmd);
    }
    /// Background and manual audio checks (docs/TAGGING_PLAN.md T2.5).
    pub fn verify(&self, cmd: VerifyCommand) {
        let _ = self.verify_tx.send(cmd);
    }
    /// Open files in the tag editor and save them.
    pub fn tagedit(&self, cmd: TagEditCommand) {
        let _ = self.tagedit_tx.send(cmd);
    }
    /// Stop a running save after the file it is working on (never in the middle of one).
    pub fn cancel_tag_save(&self) {
        self.tagedit_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    /// Remember UI state (see `melatonin_storage::state_keys`); written on the library thread.
    pub fn save_ui_state<T: serde::Serialize>(&self, key: &str, value: &T) {
        if let Ok(value) = serde_json::to_value(value) {
            self.library(LibraryCommand::SetUiState {
                key: key.to_string(),
                value,
            });
        }
    }
    /// Request thumbnails; the answers arrive as `Event::Artwork`.
    pub fn artwork(&self) -> &ArtworkClient {
        &self.artwork
    }
    /// Tell every service about a new configuration (after a reload or a settings change).
    /// Each one applies what concerns it and ignores the rest. Theme and interface settings
    /// are UI business and are not handled here.
    pub fn config_changed(&self, config: &Config) {
        self.player(PlayerCommand::ConfigChanged(Box::new(config.playback.clone())));
        self.library(LibraryCommand::ConfigChanged(Box::new(config.clone())));
        self.playlists(PlaylistCommand::ConfigChanged(Box::new(config.clone())));
        self.lyrics(LyricsCommand::ConfigChanged(Box::new(config.clone())));
        self.artwork.set_library_config(&config.library);
        self.verify(VerifyCommand::ConfigChanged(Box::new(config.clone())));
        self.tagedit(TagEditCommand::ConfigChanged(Box::new(config.clone())));
        self.fs.set_library_roots(&library_roots(config));
    }
    /// Open a read connection for UI queries (albums list, album tracks).
    /// Each caller keeps its own: connections are not shared between threads.
    pub fn open_reader(&self) -> Result<Db, melatonin_storage::DbError> {
        Db::open(&self.paths.database_file())
    }
    /// Stop every service thread (each consumes one message from the shared channel).
    pub fn shutdown(&self) {
        for _ in 0..SERVICE_THREADS {
            let _ = self.shutdown_tx.try_send(());
        }
    }
}

/// The music folders the tag editor may write in (and nothing else).
fn library_roots(config: &Config) -> Vec<PathBuf> {
    config
        .library
        .roots
        .iter()
        .map(|p| melatonin_core::config::expand_tilde(p))
        .collect()
}

/// GStreamer queries are thread-safe, so the UI reads the engine directly.
impl PlaybackClock for Engine {
    fn position_ms(&self) -> Option<u64> {
        Engine::position_ms(self)
    }
    fn audible_running_time(&self) -> Option<u64> {
        Engine::audible_running_time(self)
    }
}

/// Start all background services. Returns the handle and the event stream.
pub fn start(paths: AppPaths, config: Config) -> Result<(ServiceHandle, async_channel::Receiver<Event>), ServiceError> {
    let fs = AppFs::new(&paths);
    fs.create_dir_all(&paths.data_dir)?;
    fs.create_dir_all(&paths.cache_dir)?;
    let managed = config.managed_playlists_dir(&paths);
    fs.create_dir_all(&managed)?;
    fs.set_managed_playlist_dirs(std::slice::from_ref(&managed));
    fs.set_library_roots(&library_roots(&config));

    let (ev_tx, ev_rx) = async_channel::unbounded();
    let sink = EventSink(ev_tx);

    let (shutdown_tx, shutdown_rx) = crossbeam_channel::bounded::<()>(SERVICE_THREADS);

    // ---- lyrics thread (before the player, which notifies it of track changes) ----
    let lyrics_tx = lyrics::spawn(
        paths.clone(),
        config.clone(),
        fs.clone(),
        sink.clone(),
        shutdown_rx.clone(),
    )?;

    // ---- artwork threads ----
    let artwork = artwork::spawn(
        paths.clone(),
        config.library.clone(),
        fs.clone(),
        sink.clone(),
        shutdown_rx.clone(),
    )?;

    // ---- waveform thread ----
    let waveforms = waveform::spawn(paths.clone(), fs.clone(), sink.clone(), shutdown_rx.clone())?;

    // ---- player thread ----
    let player_db = Db::open(&paths.database_file())?;
    let device: String = player_db
        .state(state_keys::OUTPUT_DEVICE)?
        .unwrap_or_else(|| melatonin_audio::devices::DEFAULT_DEVICE_ID.to_string());
    let (eng_tx, eng_rx) = crossbeam_channel::unbounded();
    let engine = Arc::new(Engine::new(EngineSettings::from(&config.playback), &device, eng_tx)?);
    let clock: Arc<dyn PlaybackClock> = engine.clone();
    let spectrum_tap = engine.spectrum_tap();
    let (player_tx, player_rx) = crossbeam_channel::unbounded::<PlayerCommand>();
    let resume = config.playback.resume_on_launch;
    let restart_secs = config.playback.previous_restarts_after_secs;
    let player_sink = sink.clone();
    let player_lyrics = lyrics_tx.clone();
    let player_waveforms = waveforms.clone();
    let player_shutdown = shutdown_rx.clone();
    std::thread::Builder::new()
        .name("melatonin-player".into())
        .spawn(move || {
            let mut player = player::Player::new(engine, player_db, player_sink, restart_secs);
            player.set_lyrics(player_lyrics);
            player.set_waveforms(player_waveforms);
            if resume {
                player.resume_on_launch();
            }
            player_loop(&mut player, &player_rx, &eng_rx, &player_shutdown);
            player.shutdown();
        })
        .map_err(|e| ServiceError::Other(e.to_string()))?;

    // ---- library thread ----
    // ---- playlists thread ----
    let playlists_tx = playlists::spawn(
        paths.clone(),
        config.clone(),
        fs.clone(),
        sink.clone(),
        shutdown_rx.clone(),
    )?;

    // ---- library thread ----
    let scanning = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let library_tx = library::spawn_with(
        paths.clone(),
        config.clone(),
        fs.clone(),
        sink.clone(),
        playlists_tx.clone(),
        shutdown_rx.clone(),
        scanning.clone(),
    )?;

    // ---- audio verification and tag editor threads ----
    let verify_tx = verify::spawn(
        paths.clone(),
        config.clone(),
        sink.clone(),
        scanning,
        shutdown_rx.clone(),
    )?;
    let tagedit_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tagedit_tx = tagedit::spawn(
        paths.clone(),
        config.clone(),
        fs.clone(),
        sink.clone(),
        library_tx.clone(),
        tagedit_cancel.clone(),
        shutdown_rx,
    )?;

    Ok((
        ServiceHandle {
            player_tx,
            library_tx,
            playlists_tx,
            lyrics_tx,
            verify_tx,
            tagedit_tx,
            tagedit_cancel,
            fs,
            artwork,
            shutdown_tx,
            spectrum_tap,
            clock,
            paths,
        },
        ev_rx,
    ))
}

fn player_loop(
    player: &mut player::Player,
    cmds: &Receiver<PlayerCommand>,
    engine_events: &Receiver<melatonin_audio::EngineEvent>,
    shutdown: &Receiver<()>,
) {
    let ticker = tick(Duration::from_millis(250));
    loop {
        select! {
            recv(cmds) -> c => match c {
                Ok(c) => player.handle(c),
                Err(_) => return,
            },
            recv(engine_events) -> e => if let Ok(e) = e { player.handle_engine(e) },
            recv(ticker) -> _ => player.tick(),
            recv(shutdown) -> _ => return,
        }
    }
}
