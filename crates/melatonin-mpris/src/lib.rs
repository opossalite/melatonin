//! MPRIS2 (`org.mpris.MediaPlayer2.melatonin`) and, through it, media keys (spec §15).
//! GNOME, KDE and most desktops route hardware media keys to the active MPRIS player.
//!
//! STATUS: TODO (phase 5). Plan:
//! * Use `mpris_server::Player` (zbus based). Run it on the GTK main context with
//!   `glib::spawn_future_local(player.run())`. zbus brings its own executor for I/O.
//! * Map `Player` callbacks (play_pause, next, previous, stop, seek, set_position,
//!   set_volume, set_shuffle, set_loop_status, raise, quit) to
//!   `melatonin_service::PlayerCommand`s through the `ServiceHandle`.
//! * On every `Event::Player` / `Event::TrackChanged`, update metadata (xesam:title,
//!   xesam:artist (list), xesam:album, xesam:albumArtist, mpris:length (µs),
//!   mpris:artUrl = file:// URL of the cached 384 px thumbnail, mpris:trackid =
//!   `/io/github/opossalite/Melatonin/track/<queue entry id>`), playback status,
//!   loop status (Off/Playlist/Track), shuffle and volume.
//! * Emit `Seeked` after user seeks (the position itself is polled by clients).
//! * `Raise` must present the window even when it is hidden (close-to-background).
//!
//! This crate must not depend on GTK: it receives callbacks/closures from the app.

/// D-Bus bus-name suffix: `org.mpris.MediaPlayer2.melatonin`.
pub const BUS_NAME_SUFFIX: &str = "melatonin";
/// Desktop entry name (without `.desktop`), used by shells to find the app icon.
pub const DESKTOP_ENTRY: &str = "io.github.opossalite.Melatonin";
