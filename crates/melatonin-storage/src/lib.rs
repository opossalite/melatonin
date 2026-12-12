//! SQLite persistence (spec §17 "Database").
//!
//! One [`Db`] = one connection. The service layer owns a single WRITE connection on its
//! storage thread. Other threads may open their own connections (WAL mode allows
//! concurrent readers). Never share a `Db` across threads.
//!
//! Paths are stored as BLOBs of their raw bytes, because Linux paths need not be UTF-8.
//! Managed playlists are NOT stored here: they are M3U8 files. The DB only keeps
//! bookkeeping about overrides.

use std::collections::HashMap;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use melatonin_core::grouping::AlbumGroup;
use melatonin_core::model::{Album, AlbumId, AlbumSort, SortDirection, Track, TrackId, TrackMeta};
use rusqlite::{Connection, OptionalExtension, params};
use rusqlite_migration::{M, Migrations};
use serde::{Serialize, de::DeserializeOwned};

mod schema;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("migration failed: {0}")]
    Migration(#[from] rusqlite_migration::Error),
    #[error("corrupt JSON in database: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, DbError>;

pub fn path_blob(p: &Path) -> &[u8] {
    p.as_os_str().as_bytes()
}
pub fn blob_path(b: Vec<u8>) -> PathBuf {
    PathBuf::from(std::ffi::OsString::from_vec(b))
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RootRow {
    pub id: i64,
    pub path: PathBuf,
    pub available: bool,
    /// `st_dev` of the root when last seen available. A different (or the parent's)
    /// device means the drive is not mounted and the mount point is just an empty dir.
    pub device_id: Option<u64>,
    pub is_network: bool,
}

/// What the scanner needs to decide whether a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanStamp {
    pub id: TrackId,
    pub size: u64,
    pub mtime_ns: i64,
}

/// A track as produced by the scanner.
#[derive(Debug, Clone)]
pub struct ScannedTrack {
    pub root_id: i64,
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
    pub meta: TrackMeta,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistOverrideRow {
    pub original: PathBuf,
    pub override_file: PathBuf,
    /// Hash of the original's bytes when the override was created or last reconciled.
    pub base_hash: String,
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let migrations = Migrations::new(schema::MIGRATIONS.iter().map(|s| M::up(s)).collect());
        migrations.to_latest(&mut conn)?;
        Ok(Self { conn })
    }

    /// Escape hatch for subsystems with their own queries (keep SQL in this crate when
    /// possible).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    // ------------------------------------------------------------------ roots

    pub fn upsert_root(&self, path: &Path) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO roots(path) VALUES (?1) ON CONFLICT(path) DO NOTHING",
            params![path_blob(path)],
        )?;
        Ok(self
            .conn
            .query_row("SELECT id FROM roots WHERE path = ?1", params![path_blob(path)], |r| {
                r.get(0)
            })?)
    }

    pub fn roots(&self) -> Result<Vec<RootRow>> {
        let mut st = self
            .conn
            .prepare("SELECT id, path, available, device_id, is_network FROM roots ORDER BY id")?;
        let rows = st.query_map([], |r| {
            Ok(RootRow {
                id: r.get(0)?,
                path: blob_path(r.get(1)?),
                available: r.get(2)?,
                device_id: r.get::<_, Option<i64>>(3)?.map(|d| d as u64),
                is_network: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Mark a root (and all its tracks) available/unavailable. Tracks are NEVER deleted
    /// because a root disappeared (spec §5).
    pub fn set_root_available(
        &mut self,
        root_id: i64,
        available: bool,
        device_id: Option<u64>,
        is_network: bool,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE roots SET available = ?2, device_id = COALESCE(?3, device_id), is_network = ?4 WHERE id = ?1",
            params![root_id, available, device_id.map(|d| d as i64), is_network],
        )?;
        tx.execute(
            "UPDATE tracks SET available = ?2 WHERE root_id = ?1",
            params![root_id, available],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn mark_root_scanned(&self, root_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE roots SET last_scan_at = ?2 WHERE id = ?1",
            params![root_id, now()],
        )?;
        Ok(())
    }

    /// Remove a root the user deleted from the config, with its tracks.
    pub fn remove_root(&self, root_id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM roots WHERE id = ?1", params![root_id])?;
        Ok(())
    }

    // ----------------------------------------------------------------- tracks

    pub fn scan_stamps(&self, root_id: i64) -> Result<HashMap<PathBuf, ScanStamp>> {
        let mut st = self
            .conn
            .prepare("SELECT id, path, size, mtime_ns FROM tracks WHERE root_id = ?1")?;
        let rows = st.query_map(params![root_id], |r| {
            Ok((
                blob_path(r.get(1)?),
                ScanStamp {
                    id: r.get(0)?,
                    size: r.get::<_, i64>(2)? as u64,
                    mtime_ns: r.get(3)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Insert or update a batch in ONE transaction (call with batches of ~500).
    pub fn upsert_tracks(&mut self, batch: &[ScannedTrack]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO tracks(root_id, path, dir, size, mtime_ns, meta_json, available, scanned_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)
                 ON CONFLICT(path) DO UPDATE SET root_id = excluded.root_id, dir = excluded.dir,
                   size = excluded.size, mtime_ns = excluded.mtime_ns, meta_json = excluded.meta_json,
                   available = 1, scanned_at = excluded.scanned_at",
            )?;
            let ts = now();
            for t in batch {
                let dir = t.path.parent().unwrap_or(Path::new("/"));
                st.execute(params![
                    t.root_id,
                    path_blob(&t.path),
                    path_blob(dir),
                    t.size as i64,
                    t.mtime_ns,
                    serde_json::to_string(&t.meta)?,
                    ts
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_tracks(&mut self, ids: &[TrackId]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached("DELETE FROM tracks WHERE id = ?1")?;
            for id in ids {
                st.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn row_to_track(r: &rusqlite::Row<'_>) -> rusqlite::Result<TrackRow> {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    }

    fn build_track(raw: (TrackId, Vec<u8>, String, Option<String>, bool)) -> Result<Track> {
        Ok(Track {
            id: raw.0,
            path: blob_path(raw.1),
            meta: serde_json::from_str(&raw.2)?,
            album_id: raw.3.map(AlbumId),
            available: raw.4,
        })
    }

    /// Every track (for grouping and the search index).
    pub fn all_tracks(&self) -> Result<Vec<Track>> {
        let mut st = self
            .conn
            .prepare("SELECT id, path, meta_json, album_id, available FROM tracks")?;
        let raws = st
            .query_map([], Self::row_to_track)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter().map(Self::build_track).collect()
    }

    pub fn track_by_path(&self, path: &Path) -> Result<Option<Track>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, path, meta_json, album_id, available FROM tracks WHERE path = ?1",
                params![path_blob(path)],
                Self::row_to_track,
            )
            .optional()?;
        raw.map(Self::build_track).transpose()
    }

    pub fn album_tracks(&self, album: &AlbumId) -> Result<Vec<Track>> {
        let mut st = self.conn.prepare(
            "SELECT id, path, meta_json, album_id, available FROM tracks WHERE album_id = ?1 ORDER BY album_pos",
        )?;
        let raws = st
            .query_map(params![album.0], Self::row_to_track)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter().map(Self::build_track).collect()
    }

    // ----------------------------------------------------------------- albums

    /// Replace the album table with a fresh grouping result (one transaction).
    /// `duration_of` / `available_of` give per-track data the grouping does not carry.
    pub fn replace_albums(
        &mut self,
        groups: &[AlbumGroup],
        duration_of: impl Fn(TrackId) -> u64,
        available_of: impl Fn(TrackId) -> bool,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM albums", [])?;
        tx.execute("UPDATE tracks SET album_id = NULL, album_pos = NULL", [])?;
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO albums(id, title, artists_json, year, directory, track_count, disc_count,
                   duration_ms, is_compilation, unavailable, sort_title, sort_artist, grouping_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;
            let mut set = tx.prepare_cached("UPDATE tracks SET album_id = ?1, album_pos = ?2 WHERE id = ?3")?;
            for g in groups {
                let duration: u64 = g.track_ids.iter().map(|&t| duration_of(t)).sum();
                let unavailable = g.track_ids.iter().all(|&t| !available_of(t));
                let sort_artist = melatonin_core::text::sort_key(&g.artists.join(" "));
                ins.execute(params![
                    g.id.0,
                    g.title,
                    serde_json::to_string(&g.artists)?,
                    g.year,
                    path_blob(&g.directory),
                    g.track_ids.len() as i64,
                    g.disc_count as i64,
                    duration as i64,
                    g.is_compilation,
                    unavailable,
                    melatonin_core::text::sort_key(&g.title),
                    sort_artist,
                    g.key,
                ])?;
                for (pos, t) in g.track_ids.iter().enumerate() {
                    set.execute(params![g.id.0, pos as i64, t])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn albums(&self, sort: AlbumSort, dir: SortDirection) -> Result<Vec<Album>> {
        let order = match sort {
            AlbumSort::Title => "sort_title, sort_artist, year",
            AlbumSort::Artist => "sort_artist, year, sort_title",
            // Albums without a year sort last in ascending order.
            AlbumSort::Year => "year IS NULL, year, sort_artist, sort_title",
        };
        let order = match dir {
            SortDirection::Ascending => order.to_string(),
            SortDirection::Descending => order
                .split(", ")
                .map(|c| {
                    if c == "year IS NULL" {
                        c.to_string()
                    } else {
                        format!("{c} DESC")
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
        };
        let sql = format!(
            "SELECT id, title, artists_json, year, directory, track_count, disc_count, duration_ms,
                    is_compilation, unavailable FROM albums ORDER BY {order}, id"
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i32>>(3)?,
                r.get::<_, Vec<u8>>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, bool>(8)?,
                r.get::<_, bool>(9)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let r = row?;
            out.push(Album {
                id: AlbumId(r.0),
                title: r.1,
                artists: serde_json::from_str(&r.2)?,
                year: r.3,
                directory: blob_path(r.4),
                track_count: r.5 as u32,
                disc_count: r.6 as u32,
                duration_ms: r.7 as u64,
                is_compilation: r.8,
                unavailable: r.9,
            });
        }
        Ok(out)
    }

    /// One album by id (`None` when it no longer exists, e.g. after a regroup).
    pub fn album(&self, id: &AlbumId) -> Result<Option<Album>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, title, artists_json, year, directory, track_count, disc_count, duration_ms,
                        is_compilation, unavailable FROM albums WHERE id = ?1",
                [id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i32>>(3)?,
                        r.get::<_, Vec<u8>>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, bool>(8)?,
                        r.get::<_, bool>(9)?,
                    ))
                },
            )
            .optional()?;
        row.map(|r| {
            Ok(Album {
                id: AlbumId(r.0),
                title: r.1,
                artists: serde_json::from_str(&r.2)?,
                year: r.3,
                directory: blob_path(r.4),
                track_count: r.5 as u32,
                disc_count: r.6 as u32,
                duration_ms: r.7 as u64,
                is_compilation: r.8,
                unavailable: r.9,
            })
        })
        .transpose()
    }

    // ------------------------------------------------- manual album corrections

    /// Assign tracks (by path) to a manual group. Used for both split and merge:
    /// * merge A+B: assign all tracks of A and B to one new group id;
    /// * split: assign the selected tracks to a new group id.
    pub fn assign_manual_group(&mut self, paths: &[PathBuf], group_id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO album_assignments(track_path, group_id, created_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(track_path) DO UPDATE SET group_id = excluded.group_id",
            )?;
            let ts = now();
            for p in paths {
                st.execute(params![path_blob(p), group_id, ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn clear_manual_groups(&mut self, paths: &[PathBuf]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached("DELETE FROM album_assignments WHERE track_path = ?1")?;
            for p in paths {
                st.execute(params![path_blob(p)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn manual_groups(&self) -> Result<HashMap<PathBuf, String>> {
        let mut st = self
            .conn
            .prepare("SELECT track_path, group_id FROM album_assignments")?;
        let rows = st.query_map([], |r| Ok((blob_path(r.get(0)?), r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ------------------------------------------------------ artwork overrides

    /// `kind` is "album" (key = album id) or "playlist" (key = original playlist path).
    pub fn set_artwork_override(&self, kind: &str, key: &str, image: Option<&Path>) -> Result<()> {
        match image {
            Some(p) => self.conn.execute(
                "INSERT INTO artwork_overrides(target_kind, target_key, image_path) VALUES (?1, ?2, ?3)
                 ON CONFLICT(target_kind, target_key) DO UPDATE SET image_path = excluded.image_path",
                params![kind, key, path_blob(p)],
            )?,
            None => self.conn.execute(
                "DELETE FROM artwork_overrides WHERE target_kind = ?1 AND target_key = ?2",
                params![kind, key],
            )?,
        };
        Ok(())
    }

    pub fn artwork_override(&self, kind: &str, key: &str) -> Result<Option<PathBuf>> {
        Ok(self
            .conn
            .query_row(
                "SELECT image_path FROM artwork_overrides WHERE target_kind = ?1 AND target_key = ?2",
                params![kind, key],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .map(blob_path))
    }

    // ------------------------------------------------------ playlist overrides

    pub fn upsert_playlist_override(&self, row: &PlaylistOverrideRow) -> Result<()> {
        self.conn.execute(
            "INSERT INTO playlist_overrides(original_path, override_path, base_hash, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(original_path) DO UPDATE SET override_path = excluded.override_path,
               base_hash = excluded.base_hash, updated_at = excluded.updated_at",
            params![
                path_blob(&row.original),
                path_blob(&row.override_file),
                row.base_hash,
                now()
            ],
        )?;
        Ok(())
    }

    pub fn delete_playlist_override(&self, original: &Path) -> Result<()> {
        self.conn.execute(
            "DELETE FROM playlist_overrides WHERE original_path = ?1",
            params![path_blob(original)],
        )?;
        Ok(())
    }

    pub fn playlist_overrides(&self) -> Result<Vec<PlaylistOverrideRow>> {
        let mut st = self
            .conn
            .prepare("SELECT original_path, override_path, base_hash FROM playlist_overrides")?;
        let rows = st.query_map([], |r| {
            Ok(PlaylistOverrideRow {
                original: blob_path(r.get(0)?),
                override_file: blob_path(r.get(1)?),
                base_hash: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ------------------------------------------------------- lyrics bookkeeping

    pub fn set_lyric_override(&self, track: &Path, file: Option<&Path>) -> Result<()> {
        match file {
            Some(f) => self.conn.execute(
                "INSERT INTO lyric_overrides(track_path, file) VALUES (?1, ?2)
                 ON CONFLICT(track_path) DO UPDATE SET file = excluded.file",
                params![path_blob(track), path_blob(f)],
            )?,
            None => self.conn.execute(
                "DELETE FROM lyric_overrides WHERE track_path = ?1",
                params![path_blob(track)],
            )?,
        };
        Ok(())
    }

    pub fn lyric_override(&self, track: &Path) -> Result<Option<PathBuf>> {
        Ok(self
            .conn
            .query_row(
                "SELECT file FROM lyric_overrides WHERE track_path = ?1",
                params![path_blob(track)],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .map(blob_path))
    }

    // ------------------------------------------------------------ key/value state

    /// Persisted application state: queue, playback position, volume, output device,
    /// panel sizes … Values are JSON. Keys are listed in [`state_keys`].
    pub fn set_state<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.conn.execute(
            "INSERT INTO state(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }

    /// Returns None if missing OR unreadable (e.g. written by an incompatible version);
    /// state is never worth crashing over.
    pub fn state<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let raw: Option<String> = self
            .conn
            .query_row("SELECT value FROM state WHERE key = ?1", params![key], |r| r.get(0))
            .optional()?;
        Ok(raw.and_then(|s| match serde_json::from_str(&s) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!(key, error = %e, "discarding unreadable state value");
                None
            }
        }))
    }
}

/// (id, path bytes, metadata JSON, album id, available) as read by `row_to_track`.
type TrackRow = (TrackId, Vec<u8>, String, Option<String>, bool);

/// Well-known keys for [`Db::set_state`].
pub mod state_keys {
    pub const QUEUE: &str = "queue";
    pub const PLAYBACK_POSITION_MS: &str = "playback.position_ms";
    pub const VOLUME: &str = "playback.volume";
    pub const OUTPUT_DEVICE: &str = "playback.output_device";
    pub const LAYOUT: &str = "ui.layout";
    pub const ALBUM_SORT: &str = "ui.album_sort";
    /// Navigation history of the main window (`ui::nav::Nav`).
    pub const NAV: &str = "ui.nav";
    pub const TIME_DISPLAY_REMAINING: &str = "ui.time_remaining";
    pub const LYRICS_SYNCED_VIEW: &str = "ui.lyrics_synced";
    /// Playlist directories found inside library roots: `HashMap<root, Vec<dir>>`.
    pub const PLAYLIST_LIBRARY_DIRS: &str = "playlists.library_dirs";
}

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_core::grouping::{GroupInput, GroupingOptions, group_albums};

    fn scanned(root: i64, path: &str, album: &str, artist: &str, n: u32) -> ScannedTrack {
        ScannedTrack {
            root_id: root,
            path: PathBuf::from(path),
            size: 100,
            mtime_ns: 1,
            meta: TrackMeta {
                album: Some(album.into()),
                album_artists: vec![artist.into()],
                track_number: Some(n),
                audio: melatonin_core::model::AudioProperties {
                    duration_ms: Some(1000),
                    ..Default::default()
                },
                ..Default::default()
            },
        }
    }

    #[test]
    fn tracks_albums_round_trip() {
        let mut db = Db::open_in_memory().unwrap();
        let root = db.upsert_root(Path::new("/m")).unwrap();
        assert_eq!(db.upsert_root(Path::new("/m")).unwrap(), root);
        db.upsert_tracks(&[
            scanned(root, "/m/a/2.flac", "A", "X", 2),
            scanned(root, "/m/a/1.flac", "A", "X", 1),
            scanned(root, "/m/b/1.flac", "B", "Y", 1),
        ])
        .unwrap();
        let tracks = db.all_tracks().unwrap();
        let inputs: Vec<GroupInput> = tracks
            .iter()
            .map(|t| GroupInput {
                track_id: t.id,
                path: &t.path,
                meta: &t.meta,
                manual_group: None,
            })
            .collect();
        let groups = group_albums(&inputs, &GroupingOptions::default());
        db.replace_albums(&groups, |_| 1000, |_| true).unwrap();
        let albums = db.albums(AlbumSort::Title, SortDirection::Descending).unwrap();
        assert_eq!(albums.iter().map(|a| a.title.as_str()).collect::<Vec<_>>(), ["B", "A"]);
        let a = &albums[1];
        assert_eq!(a.duration_ms, 2000);
        let at = db.album_tracks(&a.id).unwrap();
        assert_eq!(at[0].path, PathBuf::from("/m/a/1.flac"));
    }

    #[test]
    fn root_unavailability_keeps_tracks() {
        let mut db = Db::open_in_memory().unwrap();
        let root = db.upsert_root(Path::new("/media/usb")).unwrap();
        db.upsert_tracks(&[scanned(root, "/media/usb/x.flac", "A", "X", 1)])
            .unwrap();
        db.set_root_available(root, false, None, false).unwrap();
        let t = db.all_tracks().unwrap();
        assert_eq!(t.len(), 1);
        assert!(!t[0].available);
        db.set_root_available(root, true, Some(42), false).unwrap();
        assert!(db.all_tracks().unwrap()[0].available);
        assert_eq!(db.roots().unwrap()[0].device_id, Some(42));
    }

    #[test]
    fn non_utf8_paths_survive() {
        let mut db = Db::open_in_memory().unwrap();
        let root = db.upsert_root(Path::new("/m")).unwrap();
        let p = blob_path(b"/m/caf\xe9.mp3".to_vec());
        let mut t = scanned(root, "/x", "A", "X", 1);
        t.path = p.clone();
        db.upsert_tracks(&[t]).unwrap();
        assert!(db.track_by_path(&p).unwrap().is_some());
        assert!(db.scan_stamps(root).unwrap().contains_key(&p));
    }

    #[test]
    fn state_is_tolerant() {
        let db = Db::open_in_memory().unwrap();
        db.set_state("k", &vec![1, 2, 3]).unwrap();
        assert_eq!(db.state::<Vec<i32>>("k").unwrap(), Some(vec![1, 2, 3]));
        assert_eq!(db.state::<String>("k").unwrap(), None);
        assert_eq!(db.state::<String>("missing").unwrap(), None);
    }

    #[test]
    fn manual_groups() {
        let mut db = Db::open_in_memory().unwrap();
        db.assign_manual_group(&[PathBuf::from("/a"), PathBuf::from("/b")], "g1")
            .unwrap();
        db.assign_manual_group(&[PathBuf::from("/b")], "g2").unwrap();
        let m = db.manual_groups().unwrap();
        assert_eq!(m[Path::new("/a")], "g1");
        assert_eq!(m[Path::new("/b")], "g2");
        db.clear_manual_groups(&[PathBuf::from("/a")]).unwrap();
        assert_eq!(db.manual_groups().unwrap().len(), 1);
    }
}
