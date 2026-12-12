//! Core data models shared by every subsystem. No I/O here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Stable identifier of an album, derived deterministically from its grouping key
/// (see `grouping.rs`). It survives rescans as long as the grouping key is unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AlbumId(pub String);

impl AlbumId {
    pub fn from_key(key: &str) -> Self {
        let h = xxhash_rust::xxh3::xxh3_128(key.as_bytes());
        AlbumId(format!("{h:032x}"))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for AlbumId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Database row id of a track. Only valid within one database. Persist file paths,
/// not track ids, in anything that must survive a rebuilt database (playlists, queue).
pub type TrackId = i64;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReplayGainInfo {
    pub track_gain_db: Option<f64>,
    pub track_peak: Option<f64>,
    pub album_gain_db: Option<f64>,
    pub album_peak: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioProperties {
    pub duration_ms: Option<u64>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u8>,
    pub channels: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    /// Container/codec description, e.g. "FLAC", "MPEG-1 Layer 3", "AAC (M4A)".
    pub codec: Option<String>,
    /// How `duration_ms` was found (`None`: read by an older version, i.e. possibly an estimate).
    #[serde(default)]
    pub duration_source: Option<DurationSource>,
}

/// Where a track's length came from (plan 10.1.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DurationSource {
    /// A VBR header that agrees with the file.
    Header,
    /// Every frame was counted.
    Scanned,
    /// The tag reader's own figure (exact for most formats).
    Reader,
}

/// Everything read from one audio file. Read-only: there is no tag writing (spec §13).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackMeta {
    pub title: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artists: Vec<String>,
    pub compilation: bool,
    pub disc_number: Option<u32>,
    pub disc_total: Option<u32>,
    pub track_number: Option<u32>,
    pub track_total: Option<u32>,
    /// Raw date string as tagged ("1997", "1997-05-21").
    pub date: Option<String>,
    pub year: Option<i32>,
    pub original_year: Option<i32>,
    pub genres: Vec<String>,
    pub composers: Vec<String>,
    pub musicbrainz_album_id: Option<String>,
    pub musicbrainz_release_group_id: Option<String>,
    pub musicbrainz_track_id: Option<String>,
    pub replaygain: ReplayGainInfo,
    pub audio: AudioProperties,
    pub has_embedded_artwork: bool,
    pub has_embedded_lyrics: bool,
    /// Every tag as read, key upper-cased, values in original order. Preserved even if
    /// not displayed (spec §13).
    pub raw_tags: BTreeMap<String, Vec<String>>,
}

/// A track as known to the library (file + metadata + availability).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub path: PathBuf,
    pub meta: TrackMeta,
    pub album_id: Option<AlbumId>,
    /// False when the file's library root is unavailable (e.g. unplugged drive).
    pub available: bool,
}

impl Track {
    /// Title for display: the tag, or the file stem.
    pub fn display_title(&self) -> String {
        self.meta.title.clone().unwrap_or_else(|| file_stem_lossy(&self.path))
    }
}

pub fn file_stem_lossy(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// What kind of release a group is (docs/TAGGING_PLAN.md D9, D10).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlbumKind {
    #[default]
    Album,
    /// One track (or a single with B-sides) that is not part of an album.
    Single,
}

impl AlbumKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Album => "album",
            Self::Single => "single",
        }
    }
    pub fn parse(s: &str) -> Self {
        if s == "single" { Self::Single } else { Self::Album }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub id: AlbumId,
    pub title: String,
    pub artists: Vec<String>,
    pub year: Option<i32>,
    /// Representative directory, used for cover files and "Open in file manager".
    pub directory: PathBuf,
    pub track_count: u32,
    pub disc_count: u32,
    pub duration_ms: u64,
    pub is_compilation: bool,
    /// True when every track is unavailable.
    pub unavailable: bool,
    pub kind: AlbumKind,
}

/// Where a queued track came from (spec §8). Persisted with each queue entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PlaybackSource {
    Album {
        id: AlbumId,
        /// Snapshot for display if the album later disappears or is regrouped.
        title: String,
    },
    Playlist {
        /// Path of the ORIGINAL playlist file (never the override file).
        path: PathBuf,
        name: String,
    },
    /// Dropped from the file manager etc., no known collection.
    Loose,
}

impl PlaybackSource {
    pub fn label(&self) -> &str {
        match self {
            PlaybackSource::Album { title, .. } => title,
            PlaybackSource::Playlist { name, .. } => name,
            PlaybackSource::Loose => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    #[default]
    Off,
    Queue,
    Track,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlbumSort {
    Title,
    Artist,
    Year,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaylistSort {
    Custom,
    Title,
    Artist,
}
