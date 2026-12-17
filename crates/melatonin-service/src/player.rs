//! Player controller: owns the [`Queue`] and drives the audio [`Engine`] from it.
//! Runs on its own thread (see `lib.rs`). All queue semantics are in
//! `melatonin_core::queue`. This module reconciles them with the engine's gapless
//! transitions and persists state.
//!
//! Gapless protocol:
//! 1. After every queue change and every track start, `sync_next()` registers the entry
//!    `queue.peek_next(Automatic)` with the engine and remembers its id (`pending_next`).
//! 2. The engine switches files on its own at end of track and emits `TrackStarted(path)`.
//! 3. `on_track_started` advances the queue to `pending_next`. If the queue changed in the
//!    ~2 s race window, it advances to the first entry after the current one with that
//!    path, or reloads the correct entry when the started file is no longer wanted.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use melatonin_audio::{Engine, EngineEvent, PlayState};
use melatonin_core::model::{PlaybackSource, RepeatMode};
use melatonin_core::queue::{Advance, EntryId, Queue, QueueEntry, RemoveOutcome};
use melatonin_storage::{Db, state_keys};

use crate::{Event, EventSink};

/// Consecutive failing tracks before playback gives up (prevents a skip storm when, say,
/// a whole drive disappears).
const MAX_ERROR_STREAK: u32 = 5;
const SAVE_POSITION_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerCommand {
    /// Replace the queue and start at `start` ("Play" on a collection or a track in it).
    Play {
        items: Vec<(PathBuf, PlaybackSource)>,
        start: usize,
    },
    PlayNext(Vec<(PathBuf, PlaybackSource)>),
    AddToQueue(Vec<(PathBuf, PlaybackSource)>),
    TogglePlayPause,
    Resume,
    Pause,
    Stop,
    Next,
    Previous,
    Seek(u64),
    SetVolume(f64),
    SetRepeat(RepeatMode),
    SetShuffle(bool),
    Remove(EntryId),
    Move {
        id: EntryId,
        to: usize,
    },
    JumpTo(EntryId),
    Clear,
    SetOutputDevice(String),
    SetPreviousRestartSecs(f64),
    /// Stop when the current track ends instead of continuing (true), or cancel that (false).
    /// It applies to the entry playing now only: moving to another track cancels it.
    StopAfterCurrent(bool),
    /// Playback settings changed (ReplayGain, bit-perfect, exclusive, restart threshold).
    /// Applied live: the engine rebuilds its chain and resumes at the same position.
    ConfigChanged(Box<melatonin_core::config::PlaybackConfig>),
}

/// Snapshot sent to the UI and MPRIS after every change.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSnapshot {
    pub state: PlayState,
    pub current: Option<QueueEntry>,
    pub current_index: Option<usize>,
    pub duration_ms: Option<u64>,
    pub volume: f64,
    pub volume_locked: bool,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub output_device: String,
    /// "Stop after this track" is set for the current entry.
    pub stop_after_current: bool,
}

pub struct Player {
    engine: std::sync::Arc<Engine>,
    db: Db,
    queue: Queue,
    events: EventSink,
    state: PlayState,
    duration_ms: Option<u64>,
    /// Entry registered with the engine for gapless continuation.
    pending_next: Option<EntryId>,
    /// "Stop after this track": the entry after which playback stops.
    stop_after: Option<EntryId>,
    /// Set by `load_current`; the next TrackStarted for this path is that load, not a transition.
    awaiting_load: Option<PathBuf>,
    /// Restored position to apply on the first play after launch.
    restore_position_ms: Option<u64>,
    /// Whether the current entry is loaded in the engine.
    loaded: bool,
    error_streak: u32,
    /// Told when a track starts, so lyrics can be looked up (set by `start`).
    lyrics: Option<crossbeam_channel::Sender<crate::LyricsCommand>>,
    /// Asked to prepare seek-bar waveforms for the current and next track.
    waveforms: Option<crate::WaveformClient>,
    previous_restart_secs: f64,
    last_position_save: Instant,
    seed: u64,
}

impl Player {
    pub fn new(engine: std::sync::Arc<Engine>, db: Db, events: EventSink, previous_restart_secs: f64) -> Self {
        let mut queue: Queue = db.state(state_keys::QUEUE).ok().flatten().unwrap_or_default();
        queue.validate();
        let restore_position_ms = db.state::<u64>(state_keys::PLAYBACK_POSITION_MS).ok().flatten();
        if let Some(v) = db.state::<f64>(state_keys::VOLUME).ok().flatten() {
            engine.set_volume(v);
        }
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        Self {
            engine,
            db,
            queue,
            events,
            state: PlayState::Stopped,
            duration_ms: None,
            pending_next: None,
            stop_after: None,
            awaiting_load: None,
            restore_position_ms,
            loaded: false,
            error_streak: 0,
            lyrics: None,
            waveforms: None,
            previous_restart_secs,
            last_position_save: Instant::now(),
            seed,
        }
    }

    pub fn set_lyrics(&mut self, tx: crossbeam_channel::Sender<crate::LyricsCommand>) {
        self.lyrics = Some(tx);
    }

    pub fn set_waveforms(&mut self, client: crate::WaveformClient) {
        self.waveforms = Some(client);
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    fn next_seed(&mut self) -> u64 {
        self.seed = self
            .seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.seed
    }

    /// Start playback at launch if the user enabled it.
    pub fn resume_on_launch(&mut self) {
        if self.queue.current().is_some() {
            let pos = self.restore_position_ms.take().unwrap_or(0);
            self.load_current(true, pos);
        }
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        PlayerSnapshot {
            state: self.state,
            current: self.queue.current().cloned(),
            current_index: self.queue.current_index(),
            duration_ms: self.duration_ms,
            volume: self.engine.volume(),
            volume_locked: self.engine.volume_locked(),
            repeat: self.queue.repeat(),
            shuffle: self.queue.is_shuffled(),
            output_device: self.engine.current_device(),
            stop_after_current: self.stops_after_current(),
        }
    }

    /// Tell the UI the starting state (volume, queue) once at launch. Without it the playbar showed the volume
    /// slider at 0 until the first track played (user, 2026-12-17). A restored track that is not playing yet still
    /// gets its length and seek-bar waveform, so the bar is ready before Play (user, 2026-12-17).
    pub fn announce(&mut self) {
        if !self.loaded && self.queue.current().is_some() {
            self.duration_ms = self.library_duration();
            if let Some(w) = &self.waveforms {
                let next = self
                    .queue
                    .peek_next(Advance::Automatic)
                    .and_then(|i| self.queue.entries().get(i))
                    .map(|e| e.path.clone());
                w.prepare(self.queue.current().map(|e| e.path.clone()), next);
            }
        }
        self.emit_player();
        self.events.send(Event::Queue {
            entries: self.queue.entries().to_vec(),
            current: self.queue.current_index(),
        });
    }

    fn emit_player(&self) {
        self.events.send(Event::Player(Box::new(self.snapshot())));
    }

    fn emit_queue(&self) {
        self.events.send(Event::Queue {
            entries: self.queue.entries().to_vec(),
            current: self.queue.current_index(),
        });
        if let Err(e) = self.db.set_state(state_keys::QUEUE, &self.queue) {
            tracing::error!("saving queue: {e}");
        }
    }

    /// Duration of the current entry according to the library (scan-time metadata).
    fn library_duration(&self) -> Option<u64> {
        let path = &self.queue.current()?.path;
        self.db
            .track_by_path(path)
            .ok()
            .flatten()
            .and_then(|t| t.meta.audio.duration_ms)
    }

    fn stops_after_current(&self) -> bool {
        self.stop_after.is_some() && self.stop_after == self.queue.current().map(|e| e.id)
    }

    fn sync_next(&mut self) {
        let next = if self.stops_after_current() {
            None // nothing is queued in the engine, so it reaches the end of stream and stops
        } else {
            self.queue
                .peek_next(Advance::Automatic)
                .and_then(|i| self.queue.entries().get(i))
        };
        self.pending_next = next.map(|e| e.id);
        self.engine.set_next(next.map(|e| e.path.clone()));
        if let Some(w) = &self.waveforms {
            w.prepare(
                self.queue.current().map(|e| e.path.clone()),
                next.map(|e| e.path.clone()),
            );
        }
    }

    fn load_current(&mut self, play: bool, position_ms: u64) {
        let Some(entry) = self.queue.current().cloned() else {
            self.engine.stop();
            self.loaded = false;
            return;
        };
        self.awaiting_load = Some(entry.path.clone());
        self.duration_ms = self.library_duration();
        match self.engine.load(&entry.path, play, position_ms) {
            Ok(()) => self.loaded = true,
            Err(e) => {
                self.loaded = false;
                self.on_error(Some(entry.path), e.to_string());
                return;
            }
        }
        self.sync_next();
    }

    pub fn handle(&mut self, cmd: PlayerCommand) {
        use PlayerCommand::*;
        match cmd {
            Play { items, start } => {
                let seed = self.next_seed();
                self.queue.replace(items, start, seed);
                self.restore_position_ms = None;
                self.load_current(true, 0);
                self.emit_queue();
            }
            PlayNext(items) => {
                self.queue.play_next(items);
                self.sync_next();
                self.emit_queue();
            }
            AddToQueue(items) => {
                let was_empty = self.queue.current().is_none();
                self.queue.append(items);
                if was_empty && self.state == PlayState::Stopped {
                    // Adding to an empty queue selects the first entry but does not autoplay.
                    let first = self.queue.entries().first().map(|e| e.id);
                    if let Some(id) = first {
                        self.queue.jump_to(id);
                    }
                }
                self.sync_next();
                self.emit_queue();
            }
            TogglePlayPause => match self.state {
                PlayState::Playing => self.engine.pause(),
                _ => self.handle(Resume),
            },
            Resume => {
                if self.loaded {
                    self.engine.play();
                } else {
                    let pos = self.restore_position_ms.take().unwrap_or(0);
                    self.load_current(true, pos);
                }
            }
            Pause => self.engine.pause(),
            StopAfterCurrent(on) => {
                self.stop_after = if on { self.queue.current().map(|e| e.id) } else { None };
                self.sync_next();
                self.emit_player();
            }
            Stop => {
                self.engine.stop();
                self.loaded = false;
                self.save_position(0);
            }
            Next => {
                if self.queue.advance(Advance::Manual).is_some() {
                    let play = self.state != PlayState::Stopped || self.loaded;
                    self.load_current(play, 0);
                } else {
                    self.engine.stop();
                    self.loaded = false;
                }
                self.emit_queue();
            }
            Previous => {
                let pos = self.engine.position_ms().unwrap_or(0);
                if self.loaded && pos as f64 > self.previous_restart_secs * 1000.0 {
                    self.engine.seek(0);
                } else if self.queue.previous().is_some() {
                    let play = self.state == PlayState::Playing;
                    self.load_current(play, 0);
                    self.emit_queue();
                }
            }
            Seek(ms) => {
                if self.loaded {
                    self.engine.seek(ms);
                } else {
                    self.restore_position_ms = Some(ms);
                }
            }
            SetVolume(v) => {
                self.engine.set_volume(v);
                let _ = self.db.set_state(state_keys::VOLUME, &v);
                self.emit_player();
            }
            SetRepeat(r) => {
                self.queue.set_repeat(r);
                self.sync_next();
                self.emit_queue();
                self.emit_player();
            }
            SetShuffle(on) => {
                let seed = self.next_seed();
                self.queue.set_shuffle(on, seed);
                self.sync_next();
                self.emit_queue();
                self.emit_player();
            }
            Remove(id) => {
                if self.queue.remove(id) == RemoveOutcome::RemovedCurrent {
                    if self.state == PlayState::Playing {
                        self.load_current(true, 0);
                    } else {
                        self.engine.stop();
                        self.loaded = false;
                    }
                }
                self.sync_next();
                self.emit_queue();
            }
            Move { id, to } => {
                self.queue.move_entry(id, to);
                self.sync_next();
                self.emit_queue();
            }
            JumpTo(id) => {
                if self.queue.jump_to(id).is_some() {
                    self.load_current(true, 0);
                    self.emit_queue();
                }
            }
            Clear => {
                self.engine.stop();
                self.loaded = false;
                self.queue.clear();
                self.sync_next();
                self.emit_queue();
            }
            SetOutputDevice(id) => {
                if let Err(e) = self.engine.set_device(&id) {
                    self.events.send(Event::Toast(format!("Could not switch output: {e}")));
                }
                let _ = self
                    .db
                    .set_state(state_keys::OUTPUT_DEVICE, &self.engine.current_device());
                self.emit_player();
            }
            SetPreviousRestartSecs(s) => self.previous_restart_secs = s,
            ConfigChanged(cfg) => {
                self.previous_restart_secs = cfg.previous_restarts_after_secs;
                if let Err(e) = self.engine.set_settings(melatonin_audio::EngineSettings::from(&*cfg)) {
                    self.events
                        .send(Event::Toast(format!("Could not apply the playback settings: {e}")));
                }
            }
        }
        self.emit_player();
    }

    pub fn handle_engine(&mut self, ev: EngineEvent) {
        match ev {
            EngineEvent::StateChanged(s) => {
                self.state = s;
                if s != PlayState::Playing
                    && let Some(p) = self.engine.position_ms()
                {
                    self.save_position(p);
                }
                self.emit_player();
            }
            EngineEvent::TrackStarted(path) => self.on_track_started(path),
            EngineEvent::EndOfStream => {
                self.loaded = false;
                self.save_position(0);
                if self.stops_after_current() {
                    // Stop here, with the next entry ready for the next Play.
                    self.stop_after = None;
                    self.engine.stop();
                    if self.queue.advance(Advance::Automatic).is_some() {
                        self.emit_queue();
                    }
                    self.emit_player();
                    return;
                }
                // Normally the engine continues gaplessly into `pending_next` and never
                // reaches EOS while the queue has more. It does when `about-to-finish` fired
                // before the next file was registered (very short tracks, or a queue edit
                // right at the end). Fall back to a (gapped) manual continue, not silence.
                if self.state != PlayState::Stopped && self.queue.advance(Advance::Automatic).is_some() {
                    tracing::info!("engine reached EOS with entries left: continuing without gapless");
                    self.load_current(true, 0);
                    self.emit_queue();
                }
                self.emit_player();
            }
            EngineEvent::Error { path, message } => self.on_error(path, message),
            EngineEvent::DurationChanged(d) => {
                // Some files (VBR MP3 without a Xing header …) have no duration for GStreamer.
                self.duration_ms = d.or_else(|| self.library_duration());
                self.emit_player();
            }
            EngineEvent::DevicesChanged(list) => self.events.send(Event::Devices(list)),
            EngineEvent::DeviceFallback { requested, reason } => {
                self.events.send(Event::Toast(format!(
                    "Output “{requested}” unavailable ({reason}). Using the default output."
                )));
                self.emit_player();
            }
        }
    }

    fn on_track_started(&mut self, path: PathBuf) {
        self.error_streak = 0;
        if self.awaiting_load.as_ref() == Some(&path) {
            self.awaiting_load = None;
        } else {
            // Gapless transition.
            let target = self
                .pending_next
                .filter(|id| self.queue.entries().iter().any(|e| e.id == *id && e.path == path))
                .or_else(|| {
                    let start = self.queue.current_index().map(|c| c + 1).unwrap_or(0);
                    self.queue
                        .entries()
                        .iter()
                        .skip(start)
                        .find(|e| e.path == path)
                        .map(|e| e.id)
                });
            match target {
                Some(id) => {
                    self.queue.jump_to(id);
                }
                None => {
                    // The queue changed and this file is not wanted any more: play the right one.
                    tracing::info!(path = %path.display(), "gapless race: reloading the intended entry");
                    if self.queue.advance(Advance::Automatic).is_some() {
                        self.load_current(true, 0);
                    } else {
                        self.engine.stop();
                        self.loaded = false;
                    }
                }
            }
            // Until the engine reports the new track's duration, show the library's.
            self.duration_ms = self.library_duration();
            self.emit_queue();
        }
        self.sync_next();
        self.emit_player();
        if let Some(cur) = self.queue.current() {
            self.events.send(Event::TrackChanged(cur.clone()));
            if let Some(tx) = &self.lyrics {
                let _ = tx.send(crate::LyricsCommand::TrackChanged(cur.path.clone()));
            }
        }
    }

    fn on_error(&mut self, path: Option<PathBuf>, message: String) {
        self.error_streak += 1;
        tracing::warn!(path = ?path, "cannot play: {message}");
        self.events
            .send(Event::Toast(cannot_play_message(path.as_deref(), &message)));
        if self.error_streak >= MAX_ERROR_STREAK {
            self.engine.stop();
            self.loaded = false;
            self.events
                .send(Event::Toast("Playback stopped after repeated errors.".into()));
            return;
        }
        if self.queue.advance(Advance::Manual).is_some() {
            self.load_current(true, 0);
            self.emit_queue();
        } else {
            self.engine.stop();
            self.loaded = false;
        }
    }

    fn save_position(&mut self, ms: u64) {
        self.last_position_save = Instant::now();
        let _ = self.db.set_state(state_keys::PLAYBACK_POSITION_MS, &ms);
    }

    /// Called periodically (~4 Hz) by the player thread.
    pub fn tick(&mut self) {
        if self.state == PlayState::Playing && self.last_position_save.elapsed() >= SAVE_POSITION_EVERY {
            let p = self.engine.position_ms().unwrap_or(0);
            self.save_position(p);
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(p) = self.engine.position_ms() {
            self.save_position(p);
        }
        let _ = self.db.set_state(state_keys::QUEUE, &self.queue);
        self.engine.stop();
    }
}

/// What the user reads when a file cannot be played: its name (not the whole path) and the reason in plain words.
/// GStreamer's own message (long, technical, with source file paths) goes to the log only.
fn cannot_play_message(path: Option<&std::path::Path>, gst_message: &str) -> String {
    let name = path
        .and_then(|p| p.file_name())
        .map(|n| format!("\u{201c}{}\u{201d}", n.to_string_lossy()))
        .unwrap_or_else(|| "this file".into());
    let m = gst_message.to_lowercase();
    let reason = if (m.contains("missing") && (m.contains("plugin") || m.contains("decoder")))
        || m.contains("no suitable plugin")
        || m.contains("no decoder")
    {
        "no decoder for its format is installed (gst-libav or gst-plugins-good may be missing)"
    } else if m.contains("not found") || m.contains("could not open") || m.contains("no such file") {
        "the file could not be opened (it may have been moved or deleted)"
    } else if m.contains("permission") {
        "Melatonin is not allowed to read it"
    } else {
        "it looks damaged, or it is not an audio format Melatonin can read"
    };
    format!("Cannot play {name}: {reason}.")
}

#[cfg(test)]
mod tests {
    //! Controller tests against the real engine with a clock-synced `fakesink` (no speakers).
    //! Fixtures are short generated WAV files. Time-bound: each test finishes in a few seconds.
    #![allow(clippy::disallowed_methods)]

    use std::path::Path;
    use std::sync::Arc;

    use crossbeam_channel::Receiver;
    use melatonin_audio::EngineSettings;
    use melatonin_core::config::PlaybackConfig;

    use super::*;

    fn write_wav(path: &Path, secs: f32) {
        let rate = 22050u32;
        let frames = (secs * rate as f32) as u32;
        let mut data = Vec::new();
        for i in 0..frames {
            let v = ((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            data.extend_from_slice(&v.to_le_bytes());
        }
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        std::fs::write(path, out).unwrap();
    }

    struct Harness {
        player: Player,
        engine_rx: Receiver<EngineEvent>,
        ui_rx: async_channel::Receiver<Event>,
        dir: tempfile::TempDir,
        titles: Vec<String>,
        toasts: Vec<String>,
    }

    impl Harness {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (player, engine_rx, ui_rx) = Self::make_player(&dir);
            Self {
                player,
                engine_rx,
                ui_rx,
                dir,
                titles: vec![],
                toasts: vec![],
            }
        }

        fn make_player(dir: &tempfile::TempDir) -> (Player, Receiver<EngineEvent>, async_channel::Receiver<Event>) {
            let (etx, engine_rx) = crossbeam_channel::unbounded();
            let engine = Engine::with_sink_override(
                EngineSettings::from(&PlaybackConfig::default()),
                "default",
                etx,
                Some("fakesink".into()),
            )
            .unwrap();
            let (utx, ui_rx) = async_channel::unbounded();
            let db = Db::open(&dir.path().join("t.sqlite3")).unwrap();
            (Player::new(Arc::new(engine), db, EventSink(utx), 3.0), engine_rx, ui_rx)
        }

        /// Create a track file `name` of `secs` seconds and return its queue item.
        fn track(&self, name: &str, secs: f32) -> (PathBuf, PlaybackSource) {
            let p = self.dir.path().join(format!("{name}.wav"));
            write_wav(&p, secs);
            (p, PlaybackSource::Loose)
        }

        fn drain_ui(&mut self) {
            while let Ok(ev) = self.ui_rx.try_recv() {
                match ev {
                    Event::TrackChanged(e) => self.titles.push(e.path.file_stem().unwrap().to_string_lossy().into()),
                    Event::Toast(t) => self.toasts.push(t),
                    _ => {}
                }
            }
        }

        /// Feed engine events to the player until `done(harness)` or the timeout.
        fn pump(&mut self, secs: u64, done: impl Fn(&Harness) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < deadline {
                self.drain_ui();
                if done(self) {
                    return;
                }
                if let Ok(ev) = self.engine_rx.recv_timeout(Duration::from_millis(50)) {
                    self.player.handle_engine(ev);
                }
            }
            self.drain_ui();
        }
    }

    #[test]
    fn announce_tells_the_ui_the_volume_before_anything_plays() {
        let mut h = Harness::new();
        h.player.handle(PlayerCommand::SetVolume(0.6));
        while h.ui_rx.try_recv().is_ok() {}
        h.player.announce();
        let mut volume = None;
        while let Ok(ev) = h.ui_rx.try_recv() {
            if let Event::Player(s) = ev {
                volume = Some(s.volume);
            }
        }
        let v = volume.expect("a player snapshot is sent at launch");
        assert!((v - 0.6).abs() < 0.01, "{v}");
    }

    #[test]
    fn gapless_advance_follows_queue_order() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 0.4), h.track("b", 0.4), h.track("c", 0.4)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.pump(10, |h| h.titles.len() >= 3);
        assert_eq!(h.titles, ["a", "b", "c"]);
        assert_eq!(h.player.snapshot().current_index, Some(2));
    }

    #[test]
    fn stop_after_current_stops_and_keeps_the_next_track_ready() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 0.5), h.track("b", 0.4), h.track("c", 0.4)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.player.handle(PlayerCommand::StopAfterCurrent(true));
        assert!(h.player.snapshot().stop_after_current);
        h.pump(4, |h| h.player.snapshot().current_index == Some(1));
        h.pump(1, |_| false); // a stray gapless start would show up here
        assert_eq!(h.titles, ["a"]);
        let snap = h.player.snapshot();
        assert_eq!(snap.current_index, Some(1), "the next track is ready");
        assert!(!snap.stop_after_current, "the flag is used once");
        assert_ne!(snap.state, PlayState::Playing);
        // Play continues with b, and the flag does not come back.
        h.player.handle(PlayerCommand::Resume);
        h.pump(10, |h| h.titles.len() >= 3);
        assert_eq!(h.titles, ["a", "b", "c"]);
    }

    #[test]
    fn play_next_during_playback_is_played_next() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 0.8), h.track("b", 0.4), h.track("c", 0.4)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        let d = h.track("d", 0.4);
        h.player.handle(PlayerCommand::PlayNext(vec![d]));
        h.pump(10, |h| h.titles.len() >= 4);
        assert_eq!(h.titles, ["a", "d", "b", "c"]);
    }

    #[test]
    fn removing_the_pending_next_skips_it() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 0.8), h.track("b", 0.4), h.track("c", 0.4)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        let b_id = h.player.queue.entries()[1].id;
        h.player.handle(PlayerCommand::Remove(b_id));
        h.pump(10, |h| h.titles.len() >= 2);
        assert_eq!(h.titles, ["a", "c"]);
    }

    #[test]
    fn repeat_track_replays_gaplessly() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 0.4), h.track("b", 0.4)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.player.handle(PlayerCommand::SetRepeat(RepeatMode::Track));
        h.pump(10, |h| h.titles.len() >= 3);
        h.player.handle(PlayerCommand::Stop);
        assert_eq!(h.titles[..3], ["a", "a", "a"]);
    }

    #[test]
    fn lyrics_service_is_told_about_each_started_track() {
        let mut h = Harness::new();
        let (tx, rx) = crossbeam_channel::unbounded();
        h.player.set_lyrics(tx);
        let items = vec![h.track("a", 0.4), h.track("b", 0.4)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.pump(10, |h| h.titles.len() >= 2);
        let told: Vec<String> = rx
            .try_iter()
            .filter_map(|c| match c {
                crate::LyricsCommand::TrackChanged(p) => Some(p.file_stem().unwrap().to_string_lossy().into()),
                _ => None,
            })
            .collect();
        assert_eq!(told, ["a", "b"]);
    }

    #[test]
    fn waveforms_are_prepared_for_current_then_next_track() {
        use melatonin_core::fs_safety::AppFs;
        use melatonin_core::paths::AppPaths;

        let mut h = Harness::new();
        let paths = AppPaths::rooted_at(h.dir.path());
        let fs = AppFs::new(&paths);
        fs.create_dir_all(&paths.data_dir).unwrap();
        let (wtx, wrx) = async_channel::unbounded();
        let (_keep_alive, shutdown) = crossbeam_channel::bounded::<()>(1);
        h.player
            .set_waveforms(crate::waveform::spawn(paths.clone(), fs, EventSink(wtx), shutdown).unwrap());

        let items = vec![h.track("a", 0.5), h.track("b", 0.5)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        // Event for the current track arrives; both files end up in the cache.
        let first = wrx.recv_blocking().unwrap();
        assert!(matches!(first, Event::Waveform { path, .. } if path.ends_with("a.wav")));
        let deadline = Instant::now() + Duration::from_secs(10);
        let cached = |paths: &AppPaths| std::fs::read_dir(paths.waveform_cache_dir()).map_or(0, |d| d.count());
        while cached(&paths) < 2 {
            assert!(Instant::now() < deadline, "next track's waveform was not prepared");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn restored_track_gets_its_waveform_before_play() {
        use melatonin_core::fs_safety::AppFs;
        use melatonin_core::paths::AppPaths;

        let mut h = Harness::new();
        let items = vec![h.track("a", 0.5), h.track("b", 0.5)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.player.handle(PlayerCommand::Pause);
        // Next launch: a new player restores the saved queue and plays nothing.
        let (mut player, _engine_rx, _ui_rx) = Harness::make_player(&h.dir);
        let paths = AppPaths::rooted_at(h.dir.path());
        let fs = AppFs::new(&paths);
        fs.create_dir_all(&paths.data_dir).unwrap();
        let (wtx, wrx) = async_channel::unbounded();
        let (_keep_alive, shutdown) = crossbeam_channel::bounded::<()>(1);
        player.set_waveforms(crate::waveform::spawn(paths, fs, EventSink(wtx), shutdown).unwrap());
        player.announce();
        let first = wrx.recv_blocking().unwrap();
        assert!(matches!(first, Event::Waveform { path, .. } if path.ends_with("a.wav")));
        assert_ne!(player.snapshot().state, PlayState::Playing);
    }

    #[test]
    fn library_duration_fills_in_when_the_engine_has_none() {
        use melatonin_core::model::TrackMeta;
        use melatonin_storage::ScannedTrack;

        let mut h = Harness::new();
        let item = h.track("a", 2.0);
        // Index the file with a (different) duration, through a second connection.
        let mut other = Db::open(&h.dir.path().join("t.sqlite3")).unwrap();
        let root = other.upsert_root(h.dir.path()).unwrap();
        let mut meta = TrackMeta::default();
        meta.audio.duration_ms = Some(123_000);
        other
            .upsert_tracks(&[ScannedTrack {
                root_id: root,
                path: item.0.clone(),
                size: 1,
                mtime_ns: 1,
                meta,
            }])
            .unwrap();

        h.player.handle(PlayerCommand::Play {
            items: vec![item],
            start: 0,
        });
        assert_eq!(
            h.player.snapshot().duration_ms,
            Some(123_000),
            "shown before the engine knows"
        );
        h.player.handle_engine(EngineEvent::DurationChanged(None));
        assert_eq!(h.player.snapshot().duration_ms, Some(123_000));
        // The engine's own answer wins when it has one.
        h.player.handle_engine(EngineEvent::DurationChanged(Some(2_000)));
        assert_eq!(h.player.snapshot().duration_ms, Some(2_000));
    }

    #[test]
    fn playback_settings_apply_live() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 2.0)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        assert!(!h.player.snapshot().volume_locked);

        let cfg = PlaybackConfig {
            bit_perfect: true,
            previous_restarts_after_secs: 9.0,
            ..Default::default()
        };
        h.player.handle(PlayerCommand::ConfigChanged(Box::new(cfg)));
        assert!(h.player.snapshot().volume_locked, "bit-perfect locks the volume");
        assert_eq!(h.player.previous_restart_secs, 9.0);

        h.player.handle(PlayerCommand::ConfigChanged(Box::default()));
        assert!(!h.player.snapshot().volume_locked);
    }

    /// Regression: changing ReplayGain/clipping re-prerolls the pipeline; that must not look like a new track.
    #[test]
    fn settings_change_keeps_the_current_track() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 6.0), h.track("b", 6.0)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.pump(5, |h| h.player.snapshot().state == PlayState::Playing);
        let cfg = PlaybackConfig {
            replaygain_preamp_db: 2.0,
            ..Default::default()
        };
        h.player.handle(PlayerCommand::ConfigChanged(Box::new(cfg)));
        h.pump(1, |_| false);
        assert_eq!(h.titles, ["a"], "a settings change must not advance the queue");
        assert_eq!(h.player.snapshot().current_index, Some(0));
        assert_eq!(h.player.snapshot().state, PlayState::Playing);
        h.player.handle(PlayerCommand::TogglePlayPause);
        h.pump(2, |h| h.player.snapshot().state == PlayState::Paused);
        assert_eq!(h.player.snapshot().state, PlayState::Paused);
        h.player.handle(PlayerCommand::TogglePlayPause);
        h.pump(2, |h| h.player.snapshot().state == PlayState::Playing);
        assert_eq!(h.player.snapshot().state, PlayState::Playing);
    }

    /// Regression: on the only/last track the play button used to stay dead after a settings change.
    #[test]
    fn settings_change_on_the_last_track_keeps_play_working() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 6.0)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.pump(5, |h| h.player.snapshot().state == PlayState::Playing);
        h.player.handle(PlayerCommand::ConfigChanged(Box::default()));
        h.pump(1, |_| false);
        h.player.handle(PlayerCommand::TogglePlayPause);
        h.pump(2, |h| h.player.snapshot().state == PlayState::Paused);
        h.player.handle(PlayerCommand::TogglePlayPause);
        h.pump(2, |h| h.player.snapshot().state == PlayState::Playing);
        assert_eq!(h.player.snapshot().state, PlayState::Playing);
    }

    #[test]
    fn queue_ends_after_last_track() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 0.3)];
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.pump(10, |h| {
            h.player.snapshot().state == PlayState::Stopped && !h.titles.is_empty()
        });
        assert_eq!(h.titles, ["a"]);
        assert_eq!(h.player.snapshot().state, PlayState::Stopped);
    }

    #[test]
    fn unplayable_tracks_stop_after_error_streak() {
        let mut h = Harness::new();
        let items: Vec<_> = (0..8)
            .map(|i| (h.dir.path().join(format!("missing{i}.wav")), PlaybackSource::Loose))
            .collect();
        h.player.handle(PlayerCommand::Play { items, start: 0 });
        h.pump(10, |h| h.toasts.iter().any(|t| t.contains("repeated errors")));
        assert!(
            h.toasts.iter().any(|t| t.contains("repeated errors")),
            "toasts: {:?}",
            h.toasts
        );
        let cannot_play = h.toasts.iter().filter(|t| t.starts_with("Cannot play")).count();
        assert_eq!(cannot_play, MAX_ERROR_STREAK as usize);
    }

    #[test]
    fn queue_and_position_are_restored() {
        let mut h = Harness::new();
        let items = vec![h.track("a", 2.0), h.track("b", 0.4)];
        h.player.handle(PlayerCommand::Play { items, start: 1 });
        h.player.handle(PlayerCommand::Pause);
        h.player.shutdown();
        drop(h.player);

        let (p2, _rx, _ui) = Harness::make_player(&h.dir);
        let snap = p2.snapshot();
        assert_eq!(snap.current.as_ref().and_then(|e| e.path.file_stem()).unwrap(), "b");
        assert_eq!(snap.current_index, Some(1));
        assert_eq!(snap.state, PlayState::Stopped, "no device is opened until Play");
    }
}

#[cfg(test)]
mod message_tests {
    use super::cannot_play_message;
    use std::path::Path;

    /// Regression (2026-12-17): the toast showed GStreamer's raw error, with the full path and a source file path.
    #[test]
    fn cannot_play_is_plain_language() {
        let m = cannot_play_message(
            Some(Path::new("/music/Artist/Album/01.flac")),
            "No valid frames decoded before end of stream (../gstreamer/subprojects/gst-plugins-base/x.c(123))",
        );
        assert_eq!(
            m,
            "Cannot play \u{201c}01.flac\u{201d}: it looks damaged, or it is not an audio format Melatonin can read."
        );
        assert!(cannot_play_message(None, "Missing decoder: Opus").contains("no decoder"));
        assert!(cannot_play_message(None, "Resource not found.").contains("moved or deleted"));
    }
}
