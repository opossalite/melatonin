//! MPRIS2 (`org.mpris.MediaPlayer2.melatonin`) and, through it, media keys (spec §15).
//! GNOME, KDE and most desktops route hardware media keys to the active MPRIS player.
//!
//! Split in two:
//! * [`model`]: pure state and decisions (no D-Bus), unit-tested.
//! * this file: the D-Bus glue over `mpris_server::Player`.
//!
//! `mpris_server::Player` is `Rc`-based, so everything here runs on ONE thread with a local
//! executor (the app uses the GLib main context). The crate stays GTK-free: the app passes
//! plain closures ([`Hooks`]) and spawns the two futures returned by [`start`]:
//!
//! ```ignore
//! let started = melatonin_mpris::start(hooks).await?;
//! glib::spawn_future_local(started.server);
//! glib::spawn_future_local(started.updates);
//! // in the app's event loop:   started.mpris.on_event(&event);
//! // in its ~500 ms timer:      started.mpris.set_position(clock.position_ms());
//! ```
//!
//! STATUS: implemented and verified over a private D-Bus session (see the ignored test).
//! TODO: `mpris:artUrl` (needs the thumbnail service, plan 3.7: use a `file://` URL of the
//! cached 384 px thumbnail), `OpenUri`, playlist/track-list interfaces (not planned).

pub mod model;

use std::cell::RefCell;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::time::Instant;

use melatonin_core::model::TrackMeta;
use melatonin_service::{ArtworkTarget, Event, PlayerCommand, PlayerSnapshot};
use mpris_server::{LocalServerRunTask, LoopStatus, Metadata, PlaybackStatus, Player, Time, TrackId, zbus};

use crate::model::{Loop, Model, SeekAction, SeekDetector, Status, TrackInfo};

/// Desktop entry name (without `.desktop`), used by shells to find the app icon.
pub const DESKTOP_ENTRY: &str = "io.github.opossalite.Melatonin";
/// Preferred bus name suffix: `org.mpris.MediaPlayer2.melatonin`. A second running instance
/// falls back to `melatonin.instance<pid>`, as the spec recommends.
pub const BUS_NAME_SUFFIX: &str = "melatonin";

/// Library metadata for a file (`None` outside the library).
pub type LookupFn = Box<dyn Fn(&Path) -> Option<TrackMeta>>;

/// What the bridge needs from the application. Called on the main thread.
pub struct Hooks {
    /// Send a command to the player service.
    pub send: Rc<dyn Fn(PlayerCommand)>,
    /// Current playback position (cheap clock query).
    pub position_ms: Rc<dyn Fn() -> Option<u64>>,
    /// Library metadata of a file (a small DB read), `None` if unknown.
    pub lookup: LookupFn,
    /// Present the main window (also when hidden in the background).
    pub raise: Rc<dyn Fn()>,
    /// Quit the application.
    pub quit: Rc<dyn Fn()>,
}

enum Update {
    Snapshot(Box<PlayerSnapshot>),
    Position(u64),
    /// A thumbnail for the track at this path is ready.
    Art {
        track: PathBuf,
        file: PathBuf,
    },
}

/// Feeds state into the bridge. Cheap, non-blocking, callable from sync code.
#[derive(Clone)]
pub struct Mpris {
    tx: async_channel::Sender<Update>,
}

impl Mpris {
    /// Call for every service event (only player snapshots matter).
    pub fn on_event(&self, ev: &Event) {
        match ev {
            Event::Player(s) => {
                let _ = self.tx.try_send(Update::Snapshot(s.clone()));
            }
            // The cover of a track (request it with `ArtworkTarget::Track`, any size ≥ 192).
            Event::Artwork {
                target: ArtworkTarget::Track(track),
                path: Some(file),
                ..
            } => {
                let _ = self.tx.try_send(Update::Art {
                    track: track.clone(),
                    file: file.clone(),
                });
            }
            _ => {}
        }
    }

    /// Push the playback position (about every 500 ms while the UI is alive). Clients read the
    /// `Position` property on demand, and a jump is announced with the `Seeked` signal.
    pub fn set_position(&self, ms: u64) {
        let _ = self.tx.try_send(Update::Position(ms));
    }
}

pub struct Started {
    pub mpris: Mpris,
    /// D-Bus request handling. Spawn it right away, on the main (local) executor.
    pub server: LocalServerRunTask,
    /// Applies pushed state to the D-Bus properties. Spawn it on the same executor. It ends
    /// when every [`Mpris`] clone is dropped.
    pub updates: Pin<Box<dyn Future<Output = ()>>>,
}

/// Mutable state shared by the D-Bus callbacks and the update task (single-threaded).
struct Shared {
    model: Model,
    duration_ms: Option<u64>,
    seek: SeekDetector,
    /// File of the playing queue entry, and its cover URL once the thumbnail exists.
    current_path: Option<PathBuf>,
    art_url: Option<String>,
}

/// Register on the session bus as `org.mpris.MediaPlayer2.melatonin` (or the instance fallback).
pub async fn start(hooks: Hooks) -> zbus::Result<Started> {
    start_with_name(hooks, BUS_NAME_SUFFIX).await
}

/// Like [`start`] with an explicit bus name suffix (tests use a unique one).
pub async fn start_with_name(hooks: Hooks, suffix: &str) -> zbus::Result<Started> {
    let player = match build_player(suffix).await {
        Ok(p) => p,
        Err(e) => {
            let fallback = format!("{suffix}.instance{}", std::process::id());
            tracing::info!("MPRIS name `{suffix}` unavailable ({e}); using `{fallback}`");
            build_player(&fallback).await?
        }
    };
    let shared = Rc::new(RefCell::new(Shared {
        model: Model::default(),
        duration_ms: None,
        seek: SeekDetector::default(),
        current_path: None,
        art_url: None,
    }));
    connect_callbacks(&player, &hooks, &shared);

    let server = player.run();
    let (tx, rx) = async_channel::unbounded();
    let updates = Box::pin(async move {
        while let Ok(update) = rx.recv().await {
            match update {
                Update::Snapshot(s) => apply_snapshot(&player, &hooks, &shared, &s).await,
                Update::Position(ms) => apply_position(&player, &shared, ms).await,
                Update::Art { track, file } => apply_art(&player, &shared, &track, &file).await,
            }
        }
    });
    Ok(Started {
        mpris: Mpris { tx },
        server,
        updates,
    })
}

async fn build_player(suffix: &str) -> zbus::Result<Player> {
    Player::builder(suffix)
        .identity("Melatonin")
        .desktop_entry(DESKTOP_ENTRY)
        .can_raise(true)
        .can_quit(true)
        .can_control(true)
        .supported_uri_schemes(["file"])
        .build()
        .await
}

fn connect_callbacks(player: &Player, hooks: &Hooks, shared: &Rc<RefCell<Shared>>) {
    let raise = hooks.raise.clone();
    player.connect_raise(move |_| raise());
    let quit = hooks.quit.clone();
    player.connect_quit(move |_| quit());
    let send = |cmd: fn() -> PlayerCommand| {
        let s = hooks.send.clone();
        move |_: &Player| s(cmd())
    };
    player.connect_play(send(|| PlayerCommand::Resume));
    player.connect_pause(send(|| PlayerCommand::Pause));
    player.connect_play_pause(send(|| PlayerCommand::TogglePlayPause));
    player.connect_stop(send(|| PlayerCommand::Stop));
    player.connect_next(send(|| PlayerCommand::Next));
    player.connect_previous(send(|| PlayerCommand::Previous));

    let (s, pos, sh) = (hooks.send.clone(), hooks.position_ms.clone(), shared.clone());
    player.connect_seek(move |_, offset| {
        let duration = sh.borrow().duration_ms;
        let now = pos().unwrap_or(0);
        match model::seek_by(now, duration, offset.as_micros()) {
            SeekAction::To(ms) => s(PlayerCommand::Seek(ms)),
            SeekAction::Next => s(PlayerCommand::Next),
        }
    });

    let (s, sh) = (hooks.send.clone(), shared.clone());
    player.connect_set_position(move |_, track, position| {
        let st = sh.borrow();
        let current = st.model.track.as_ref().map(|t| t.id.as_str());
        if let Some(ms) = model::set_position_target(current, track.as_str(), position.as_micros(), st.duration_ms) {
            s(PlayerCommand::Seek(ms));
        }
    });

    let s = hooks.send.clone();
    player.connect_set_volume(move |_, v| s(PlayerCommand::SetVolume(v.clamp(0.0, 1.0))));
    let s = hooks.send.clone();
    player.connect_set_shuffle(move |_, on| s(PlayerCommand::SetShuffle(on)));
    let s = hooks.send.clone();
    player.connect_set_loop_status(move |_, l| {
        let mode = match l {
            LoopStatus::None => Loop::None,
            LoopStatus::Track => Loop::Track,
            LoopStatus::Playlist => Loop::Playlist,
        };
        s(PlayerCommand::SetRepeat(mode.into()));
    });
}

fn metadata_for(track: Option<&TrackInfo>, art_url: Option<&str>) -> Metadata {
    let mut m = Metadata::new();
    let Some(t) = track else {
        m.set_trackid(Some(TrackId::NO_TRACK));
        return m;
    };
    m.set_trackid(Some(TrackId::try_from(t.id.as_str()).unwrap_or(TrackId::NO_TRACK)));
    m.set_title(Some(t.title.clone()));
    if !t.artists.is_empty() {
        m.set_artist(Some(t.artists.clone()));
    }
    if let Some(a) = &t.album {
        m.set_album(Some(a.clone()));
    }
    if !t.album_artists.is_empty() {
        m.set_album_artist(Some(t.album_artists.clone()));
    }
    if !t.genres.is_empty() {
        m.set_genre(Some(t.genres.clone()));
    }
    if let Some(l) = t.length_ms {
        m.set_length(Some(Time::from_millis(l as i64)));
    }
    if let Some(u) = art_url {
        m.set_art_url(Some(u.to_string()));
    }
    m.set_track_number(t.track_number.map(|n| n as i32));
    m.set_disc_number(t.disc_number.map(|n| n as i32));
    m
}

fn log_err<T>(what: &str, r: zbus::Result<T>) {
    if let Err(e) = r {
        tracing::debug!("MPRIS {what}: {e}");
    }
}

/// The cover for the playing track arrived: advertise it (ignored if the track moved on).
async fn apply_art(player: &Player, shared: &Rc<RefCell<Shared>>, track: &Path, file: &Path) {
    let (info, url) = {
        let mut st = shared.borrow_mut();
        if st.current_path.as_deref() != Some(track) {
            return;
        }
        let url = model::file_url(file);
        if st.art_url.as_deref() == Some(url.as_str()) {
            return;
        }
        st.art_url = Some(url.clone());
        (st.model.track.clone(), url)
    };
    log_err(
        "art",
        player.set_metadata(metadata_for(info.as_ref(), Some(&url))).await,
    );
}

/// Push the differences between the advertised model and the new one to D-Bus.
async fn apply_snapshot(player: &Player, hooks: &Hooks, shared: &Rc<RefCell<Shared>>, s: &PlayerSnapshot) {
    let track = s.current.as_ref().map(|e| {
        let meta = (hooks.lookup)(&e.path);
        TrackInfo::new(e.id, &e.path, meta.as_ref(), s.duration_ms)
    });
    let new = Model::from_snapshot(s, track);
    let old = {
        let mut st = shared.borrow_mut();
        st.duration_ms = s.duration_ms;
        // A different queue entry: the old cover must not stay on the new track.
        if st.model.track.as_ref().map(|t| &t.id) != new.track.as_ref().map(|t| &t.id) {
            st.art_url = None;
        }
        st.current_path = s.current.as_ref().map(|e| e.path.clone());
        std::mem::replace(&mut st.model, new.clone())
    };

    if old.track != new.track {
        // Build first: no RefCell borrow may live across the await.
        let metadata = metadata_for(new.track.as_ref(), shared.borrow().art_url.as_deref());
        log_err("metadata", player.set_metadata(metadata).await);
        if old.track.as_ref().map(|t| &t.id) != new.track.as_ref().map(|t| &t.id) {
            // A new track starts at 0: not a user seek.
            let mut st = shared.borrow_mut();
            st.seek.reset();
            player.set_position(Time::ZERO);
        }
    }
    if old.status != new.status {
        let status = match new.status {
            Status::Playing => PlaybackStatus::Playing,
            Status::Paused => PlaybackStatus::Paused,
            Status::Stopped => PlaybackStatus::Stopped,
        };
        log_err("status", player.set_playback_status(status).await);
    }
    if old.loop_mode != new.loop_mode {
        let l = match new.loop_mode {
            Loop::None => LoopStatus::None,
            Loop::Track => LoopStatus::Track,
            Loop::Playlist => LoopStatus::Playlist,
        };
        log_err("loop", player.set_loop_status(l).await);
    }
    if old.shuffle != new.shuffle {
        log_err("shuffle", player.set_shuffle(new.shuffle).await);
    }
    if old.volume != new.volume {
        log_err("volume", player.set_volume(new.volume).await);
    }
    if old.can_play != new.can_play {
        log_err("can_play", player.set_can_play(new.can_play).await);
    }
    if old.can_pause != new.can_pause {
        log_err("can_pause", player.set_can_pause(new.can_pause).await);
    }
    if old.can_go_next != new.can_go_next {
        log_err("can_go_next", player.set_can_go_next(new.can_go_next).await);
    }
    if old.can_go_previous != new.can_go_previous {
        log_err("can_go_previous", player.set_can_go_previous(new.can_go_previous).await);
    }
    if old.can_seek != new.can_seek {
        log_err("can_seek", player.set_can_seek(new.can_seek).await);
    }
}

async fn apply_position(player: &Player, shared: &Rc<RefCell<Shared>>, ms: u64) {
    let seeked = {
        let mut st = shared.borrow_mut();
        let playing = st.model.status == Status::Playing;
        st.seek.observe(ms, playing, Instant::now())
    };
    let t = Time::from_millis(ms as i64);
    player.set_position(t);
    if seeked {
        log_err("seeked", player.seeked(t).await);
    }
}
