//! The pure half of the MPRIS bridge: what we advertise on D-Bus, derived from the player
//! snapshot, plus the small decisions (seek targets, seek detection) the D-Bus callbacks need.
//! No D-Bus here, so everything is unit-tested.

use std::time::{Duration, Instant};

use melatonin_audio::PlayState;
use melatonin_core::model::{RepeatMode, TrackMeta};
use melatonin_service::PlayerSnapshot;

/// D-Bus object path prefix for track ids (`/io/github/opossalite/Melatonin/track/<queue entry id>`).
pub const TRACK_ID_PREFIX: &str = "/io/github/opossalite/Melatonin/track/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loop {
    None,
    Track,
    Playlist,
}

impl From<RepeatMode> for Loop {
    fn from(r: RepeatMode) -> Self {
        match r {
            RepeatMode::Off => Loop::None,
            RepeatMode::Track => Loop::Track,
            RepeatMode::Queue => Loop::Playlist,
        }
    }
}

impl From<Loop> for RepeatMode {
    fn from(l: Loop) -> Self {
        match l {
            Loop::None => RepeatMode::Off,
            Loop::Track => RepeatMode::Track,
            Loop::Playlist => RepeatMode::Queue,
        }
    }
}

/// `xesam:` metadata of the current track.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackInfo {
    /// Object path, unique per queue entry (the same file twice in the queue differs).
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artists: Vec<String>,
    pub length_ms: Option<u64>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub genres: Vec<String>,
}

impl TrackInfo {
    /// `meta` is the library's metadata for the file (None for files outside the library:
    /// the title then falls back to the file name).
    pub fn new(entry_id: u64, path: &std::path::Path, meta: Option<&TrackMeta>, length_ms: Option<u64>) -> Self {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let m = meta.cloned().unwrap_or_default();
        TrackInfo {
            id: format!("{TRACK_ID_PREFIX}{entry_id}"),
            title: m.title.filter(|t| !t.trim().is_empty()).unwrap_or(stem),
            artists: m.artists,
            album: m.album,
            album_artists: m.album_artists,
            length_ms: length_ms.or(m.audio.duration_ms),
            track_number: m.track_number,
            disc_number: m.disc_number,
            genres: m.genres,
        }
    }
}

/// Everything MPRIS shows about the player.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub status: Status,
    pub loop_mode: Loop,
    pub shuffle: bool,
    pub volume: f64,
    pub track: Option<TrackInfo>,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_seek: bool,
}

impl Default for Model {
    fn default() -> Self {
        Model::from_snapshot(
            &PlayerSnapshot {
                state: PlayState::Stopped,
                current: None,
                current_index: None,
                duration_ms: None,
                volume: 1.0,
                volume_locked: false,
                repeat: RepeatMode::Off,
                shuffle: false,
                output_device: String::new(),
                stop_after_current: false,
            },
            None,
        )
    }
}

impl Model {
    /// `track` must describe `snapshot.current` (or be None when nothing is current).
    pub fn from_snapshot(s: &PlayerSnapshot, track: Option<TrackInfo>) -> Self {
        let has_track = s.current.is_some();
        Model {
            status: match s.state {
                PlayState::Playing => Status::Playing,
                PlayState::Paused => Status::Paused,
                PlayState::Stopped => Status::Stopped,
            },
            loop_mode: s.repeat.into(),
            shuffle: s.shuffle,
            volume: s.volume.clamp(0.0, 1.0),
            track,
            // The controller ignores Next/Previous at the ends, so advertising them whenever a
            // track exists is safe. (Clients only use these flags to grey out buttons.)
            can_play: has_track,
            can_pause: has_track,
            can_go_next: has_track,
            can_go_previous: has_track,
            can_seek: has_track && s.duration_ms.is_some(),
        }
    }
}

/// Outcome of a relative `Seek(offset)` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekAction {
    To(u64),
    /// The offset went past the end: MPRIS says to skip to the next track.
    Next,
}

/// `position_ms`: where we are now. `offset_us`: requested relative seek in microseconds.
pub fn seek_by(position_ms: u64, duration_ms: Option<u64>, offset_us: i64) -> SeekAction {
    let target = position_ms as i128 + (offset_us / 1000) as i128;
    if target < 0 {
        return SeekAction::To(0);
    }
    match duration_ms {
        Some(d) if target >= d as i128 => SeekAction::Next,
        _ => SeekAction::To(target as u64),
    }
}

/// `SetPosition(trackid, position)`: only valid for the current track and inside it.
pub fn set_position_target(
    current_track_id: Option<&str>,
    requested_track_id: &str,
    position_us: i64,
    duration_ms: Option<u64>,
) -> Option<u64> {
    if current_track_id != Some(requested_track_id) || position_us < 0 {
        return None;
    }
    let ms = (position_us / 1000) as u64;
    match duration_ms {
        Some(d) if ms > d => None,
        _ => Some(ms),
    }
}

/// Decides when to emit the `Seeked` signal: the position jumped by more than we would
/// expect from the time that passed (the UI seeked, or the track restarted).
#[derive(Debug, Default)]
pub struct SeekDetector {
    last: Option<(u64, Instant)>,
}

impl SeekDetector {
    const TOLERANCE_MS: i128 = 1500;

    /// Feed the current position. Returns true if it is a discontinuity.
    pub fn observe(&mut self, position_ms: u64, playing: bool, now: Instant) -> bool {
        let jumped = match self.last {
            Some((last_pos, last_at)) => {
                let elapsed = if playing {
                    now.saturating_duration_since(last_at).as_millis() as i128
                } else {
                    0
                };
                (position_ms as i128 - (last_pos as i128 + elapsed)).abs() > Self::TOLERANCE_MS
            }
            None => false,
        };
        self.last = Some((position_ms, now));
        jumped
    }

    /// Forget the history (track changed: a new position is not a seek).
    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// How often the app should push the position (clients read the `Position` property on demand).
pub const POSITION_PUSH_INTERVAL: Duration = Duration::from_millis(500);

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_core::queue::QueueEntry;

    fn snap(state: PlayState, with_track: bool) -> PlayerSnapshot {
        PlayerSnapshot {
            state,
            current: with_track.then(|| QueueEntry {
                id: 7,
                path: "/m/a.flac".into(),
                source: melatonin_core::model::PlaybackSource::Loose,
            }),
            current_index: with_track.then_some(0),
            duration_ms: with_track.then_some(200_000),
            volume: 1.4,
            volume_locked: false,
            repeat: RepeatMode::Queue,
            shuffle: true,
            output_device: "default".into(),
            stop_after_current: false,
        }
    }

    #[test]
    fn model_from_snapshot() {
        let m = Model::from_snapshot(&snap(PlayState::Playing, true), None);
        assert_eq!(m.status, Status::Playing);
        assert_eq!(m.loop_mode, Loop::Playlist);
        assert!(m.shuffle && m.can_seek && m.can_play && m.can_go_next);
        assert_eq!(m.volume, 1.0, "clamped");

        let idle = Model::from_snapshot(&snap(PlayState::Stopped, false), None);
        assert!(!idle.can_play && !idle.can_pause && !idle.can_seek && !idle.can_go_previous);
        assert_eq!(
            idle,
            Model {
                shuffle: true,
                loop_mode: Loop::Playlist,
                ..Model::default()
            }
        );
    }

    #[test]
    fn loop_mapping_round_trips() {
        for r in [RepeatMode::Off, RepeatMode::Track, RepeatMode::Queue] {
            assert_eq!(RepeatMode::from(Loop::from(r)), r);
        }
    }

    #[test]
    fn track_info_prefers_tags_then_file_name() {
        let path = std::path::Path::new("/m/Some Song.flac");
        let bare = TrackInfo::new(3, path, None, Some(1000));
        assert_eq!(bare.title, "Some Song");
        assert_eq!(bare.id, "/io/github/opossalite/Melatonin/track/3");
        assert_eq!(bare.length_ms, Some(1000));

        let mut meta = TrackMeta {
            title: Some("Real Title".into()),
            artists: vec!["A".into(), "B".into()],
            ..Default::default()
        };
        meta.audio.duration_ms = Some(5000);
        let t = TrackInfo::new(4, path, Some(&meta), None);
        assert_eq!(
            (t.title.as_str(), t.artists.len(), t.length_ms),
            ("Real Title", 2, Some(5000))
        );
        // Same file queued twice: different ids.
        assert_ne!(TrackInfo::new(5, path, None, None).id, bare.id);
        // A blank tag title falls back too.
        meta.title = Some("  ".into());
        assert_eq!(TrackInfo::new(6, path, Some(&meta), None).title, "Some Song");
    }

    #[test]
    fn relative_seek() {
        assert_eq!(seek_by(10_000, Some(60_000), 5_000_000), SeekAction::To(15_000));
        assert_eq!(seek_by(10_000, Some(60_000), -30_000_000), SeekAction::To(0));
        assert_eq!(seek_by(58_000, Some(60_000), 5_000_000), SeekAction::Next);
        assert_eq!(seek_by(10_000, None, 5_000_000), SeekAction::To(15_000));
    }

    #[test]
    fn absolute_seek_checks_track_and_range() {
        let id = "/io/github/opossalite/Melatonin/track/9";
        assert_eq!(set_position_target(Some(id), id, 5_000_000, Some(60_000)), Some(5_000));
        assert_eq!(set_position_target(Some(id), "/other", 5_000_000, Some(60_000)), None);
        assert_eq!(set_position_target(None, id, 0, None), None);
        assert_eq!(set_position_target(Some(id), id, -1, None), None);
        assert_eq!(set_position_target(Some(id), id, 61_000_000, Some(60_000)), None);
    }

    #[test]
    fn seek_detection() {
        let t0 = Instant::now();
        let mut d = SeekDetector::default();
        assert!(!d.observe(1_000, true, t0), "first observation is never a seek");
        assert!(
            !d.observe(1_500, true, t0 + Duration::from_millis(500)),
            "normal progress"
        );
        assert!(
            d.observe(30_000, true, t0 + Duration::from_millis(1000)),
            "jump forward"
        );
        assert!(d.observe(2_000, true, t0 + Duration::from_millis(1500)), "jump back");
        // Paused: any change in position is a seek, no change is not.
        assert!(!d.observe(2_000, false, t0 + Duration::from_secs(5)));
        assert!(d.observe(9_000, false, t0 + Duration::from_secs(6)));
        d.reset();
        assert!(!d.observe(50_000, true, t0 + Duration::from_secs(7)));
    }
}

/// `file://` URL of a local path, percent-encoded (spaces, `#`, `?`, non-ASCII …), as
/// `mpris:artUrl` wants it.
pub fn file_url(path: &std::path::Path) -> String {
    use std::fmt::Write;
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod url_tests {
    use super::*;

    #[test]
    fn file_urls_are_percent_encoded() {
        assert_eq!(file_url(std::path::Path::new("/a/b.png")), "file:///a/b.png");
        assert_eq!(
            file_url(std::path::Path::new("/home/me/My Music/#1 hits/é.png")),
            "file:///home/me/My%20Music/%231%20hits/%C3%A9.png"
        );
    }
}
