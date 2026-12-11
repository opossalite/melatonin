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
    /// Set by `load_current`; the next TrackStarted for this path is that load, not a transition.
    awaiting_load: Option<PathBuf>,
    /// Restored position to apply on the first play after launch.
    restore_position_ms: Option<u64>,
    /// Whether the current entry is loaded in the engine.
    loaded: bool,
    error_streak: u32,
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
            awaiting_load: None,
            restore_position_ms,
            loaded: false,
            error_streak: 0,
            previous_restart_secs,
            last_position_save: Instant::now(),
            seed,
        }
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
        }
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

    fn sync_next(&mut self) {
        let next = self
            .queue
            .peek_next(Advance::Automatic)
            .and_then(|i| self.queue.entries().get(i));
        self.pending_next = next.map(|e| e.id);
        self.engine.set_next(next.map(|e| e.path.clone()));
    }

    fn load_current(&mut self, play: bool, position_ms: u64) {
        let Some(entry) = self.queue.current().cloned() else {
            self.engine.stop();
            self.loaded = false;
            return;
        };
        self.awaiting_load = Some(entry.path.clone());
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
                self.emit_player();
            }
            EngineEvent::Error { path, message } => self.on_error(path, message),
            EngineEvent::DurationChanged(d) => {
                self.duration_ms = d;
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
                    }
                }
            }
            self.emit_queue();
        }
        self.sync_next();
        self.emit_player();
        if let Some(cur) = self.queue.current() {
            self.events.send(Event::TrackChanged(cur.clone()));
        }
    }

    fn on_error(&mut self, path: Option<PathBuf>, message: String) {
        self.error_streak += 1;
        let name = path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        self.events.send(Event::Toast(format!("Cannot play {name}: {message}")));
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
