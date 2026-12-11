//! Playlist subsystem (spec §7): discovery of managed and external playlists, reading
//! and writing M3U8, external-playlist overrides and conflict detection.
//!
//! Vocabulary:
//! * **managed** playlist: lives under the managed dir and is edited in place.
//! * **external** playlist: any other root (library `Playlists/` dirs, configured extra
//!   roots). It is NEVER written automatically. Edits go to an **override** file in
//!   `playlist-overrides/`, which keeps `#MELATONIN-ORIGIN:` (original path) and
//!   `#MELATONIN-BASE:` (hash of the original when the override was made).
//! * **conflict**: the original changed after the override was made (hash ≠ base).
//!
//! A playlist's identity everywhere (queue sources, artwork overrides, UI) is the path
//! of its ORIGINAL file.

#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod discovery;
pub mod io;
pub mod manager;

pub use discovery::{PlaylistNode, PlaylistRoot, RootKind, discover};
pub use manager::{LoadedPlaylist, PlaylistEntry, PlaylistError, PlaylistManager};
