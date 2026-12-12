//! Schema migrations. NEVER edit a migration that has shipped: append a new one.

pub const MIGRATIONS: &[&str] = &[
    // v1
    r#"
CREATE TABLE roots (
    id           INTEGER PRIMARY KEY,
    path         BLOB    NOT NULL UNIQUE,
    available    INTEGER NOT NULL DEFAULT 1,
    device_id    INTEGER,
    is_network   INTEGER NOT NULL DEFAULT 0,
    last_scan_at INTEGER
);

CREATE TABLE tracks (
    id          INTEGER PRIMARY KEY,
    root_id     INTEGER NOT NULL REFERENCES roots(id) ON DELETE CASCADE,
    path        BLOB    NOT NULL UNIQUE,
    dir         BLOB    NOT NULL,
    size        INTEGER NOT NULL,
    mtime_ns    INTEGER NOT NULL,
    -- melatonin_core::model::TrackMeta as JSON, including every raw tag.
    meta_json   TEXT    NOT NULL,
    album_id    TEXT,
    album_pos   INTEGER,
    available   INTEGER NOT NULL DEFAULT 1,
    scanned_at  INTEGER NOT NULL
);
CREATE INDEX tracks_root  ON tracks(root_id);
CREATE INDEX tracks_dir   ON tracks(dir);
CREATE INDEX tracks_album ON tracks(album_id, album_pos);

-- Derived from tracks by melatonin_core::grouping. Fully rewritten after each regroup.
CREATE TABLE albums (
    id             TEXT    PRIMARY KEY,
    title          TEXT    NOT NULL,
    artists_json   TEXT    NOT NULL,
    year           INTEGER,
    directory      BLOB    NOT NULL,
    track_count    INTEGER NOT NULL,
    disc_count     INTEGER NOT NULL,
    duration_ms    INTEGER NOT NULL,
    is_compilation INTEGER NOT NULL,
    unavailable    INTEGER NOT NULL,
    sort_title     TEXT    NOT NULL,
    sort_artist    TEXT    NOT NULL,
    grouping_key   TEXT    NOT NULL
);

-- Manual album corrections (split/merge). Keyed by path so they survive a rebuilt DB.
CREATE TABLE album_assignments (
    track_path BLOB PRIMARY KEY,
    group_id   TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE artwork_overrides (
    target_kind TEXT NOT NULL,      -- 'album' | 'playlist'
    target_key  TEXT NOT NULL,      -- album id | original playlist path
    image_path  BLOB NOT NULL,      -- copy inside data_dir/artwork-overrides
    PRIMARY KEY (target_kind, target_key)
);

CREATE TABLE playlist_overrides (
    original_path BLOB PRIMARY KEY,
    override_path BLOB NOT NULL,
    base_hash     TEXT NOT NULL,
    updated_at    INTEGER NOT NULL
);

CREATE TABLE lyric_overrides (
    track_path BLOB PRIMARY KEY,
    file       BLOB NOT NULL
);

CREATE TABLE state (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#,
    // v2: audio verification records, album issues (docs/TAGGING_PLAN.md T2.4, T4)
    r#"
CREATE TABLE verification (
    path          BLOB PRIMARY KEY,
    checked_at    INTEGER NOT NULL,
    status        TEXT    NOT NULL,
    embedded      TEXT    NOT NULL,
    comparison    INTEGER,
    failure       TEXT,
    detail        TEXT,
    digest        BLOB,
    digest_kind   TEXT,
    file_size     INTEGER NOT NULL,
    file_mtime_ns INTEGER NOT NULL
);
CREATE TABLE album_issues (
    album_id TEXT NOT NULL,
    kind     TEXT NOT NULL,
    detail   TEXT NOT NULL
);
CREATE INDEX album_issues_album ON album_issues(album_id);
ALTER TABLE albums ADD COLUMN kind TEXT NOT NULL DEFAULT 'album';
"#,
];
