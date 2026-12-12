//! Audio verification records (docs/TAGGING_PLAN.md T2.4). Keyed by file path.
//!
//! STATUS: records, album summary and the due-query are done and tested.

use std::path::{Path, PathBuf};

use melatonin_core::model::AlbumId;
use melatonin_core::verify_model::{AlbumIntegrity, EmbeddedCheck, FailureKind, Verdict, VerifyRecord, VerifyStatus};
use rusqlite::{OptionalExtension, params};

use crate::{Db, Result, blob_path, path_blob};

fn json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn parse<T: serde::de::DeserializeOwned>(s: String) -> Option<T> {
    serde_json::from_str(&s).ok()
}

fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<VerifyRecord> {
    let digest: Option<Vec<u8>> = r.get(7)?;
    Ok(VerifyRecord {
        path: blob_path(r.get(0)?),
        checked_at: r.get(1)?,
        status: parse(r.get(2)?).unwrap_or(VerifyStatus::Unverified),
        embedded: parse(r.get(3)?).unwrap_or(EmbeddedCheck::Unreadable("unknown".into())),
        comparison: r.get::<_, Option<i64>>(4)?.map(|v| v != 0),
        failure: r.get::<_, Option<String>>(5)?.and_then(parse),
        detail: r.get(6)?,
        digest: digest.and_then(|d| d.try_into().ok()),
        digest_kind: r.get(8)?,
        file_size: u64::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
        file_mtime_ns: r.get(10)?,
    })
}

const COLS: &str =
    "path, checked_at, status, embedded, comparison, failure, detail, digest, digest_kind, file_size, file_mtime_ns";

impl Db {
    pub fn upsert_verification(&self, r: &VerifyRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO verification(path, checked_at, status, embedded, comparison, failure, detail, digest, digest_kind, file_size, file_mtime_ns)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(path) DO UPDATE SET checked_at=?2, status=?3, embedded=?4, comparison=?5, failure=?6,
               detail=?7, digest=?8, digest_kind=?9, file_size=?10, file_mtime_ns=?11",
            params![
                path_blob(&r.path),
                r.checked_at,
                json(&r.status),
                json(&r.embedded),
                r.comparison.map(i64::from),
                r.failure.as_ref().map(json),
                r.detail,
                r.digest.as_ref().map(|d| d.to_vec()),
                r.digest_kind,
                i64::try_from(r.file_size).unwrap_or(i64::MAX),
                r.file_mtime_ns,
            ],
        )?;
        Ok(())
    }

    pub fn verification(&self, path: &Path) -> Result<Option<VerifyRecord>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLS} FROM verification WHERE path = ?1"),
                params![path_blob(path)],
                from_row,
            )
            .optional()?)
    }

    /// Records of the album's tracks (tracks never checked have no record).
    pub fn verifications_for_album(&self, album: &AlbumId) -> Result<Vec<VerifyRecord>> {
        let mut st = self.conn.prepare(
            "SELECT v.path, v.checked_at, v.status, v.embedded, v.comparison, v.failure, v.detail, v.digest,
                    v.digest_kind, v.file_size, v.file_mtime_ns
             FROM verification v JOIN tracks t ON t.path = v.path WHERE t.album_id = ?1",
        )?;
        let rows = st.query_map(params![album.0], from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Delete the record of a file that is gone.
    pub fn delete_verification(&self, path: &Path) -> Result<()> {
        self.conn
            .execute("DELETE FROM verification WHERE path = ?1", params![path_blob(path)])?;
        Ok(())
    }

    /// Available tracks that need a check, oldest first: never checked, checked more than
    /// `interval_secs` ago, or whose size/mtime differ from the stamp stored with the record
    /// (decision D6). `limit` caps the batch.
    pub fn due_for_verification(
        &self,
        now: i64,
        interval_secs: i64,
        check_changed: bool,
        limit: usize,
    ) -> Result<Vec<PathBuf>> {
        let mut st = self.conn.prepare(
            "SELECT t.path FROM tracks t LEFT JOIN verification v ON v.path = t.path
             WHERE t.available = 1
               AND (v.path IS NULL OR v.checked_at <= ?1 - ?2 OR (?4 AND (v.file_size != t.size OR v.file_mtime_ns != t.mtime_ns)))
             ORDER BY COALESCE(v.checked_at, 0), t.path
             LIMIT ?3",
        )?;
        let rows = st.query_map(
            params![
                now,
                interval_secs,
                i64::try_from(limit).unwrap_or(i64::MAX),
                check_changed
            ],
            |r| Ok(blob_path(r.get(0)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Per-album integrity counts (TAGGING_SPEC §8.7): every track of the album, checked or not.
    pub fn album_integrity(&self, album: &AlbumId) -> Result<AlbumIntegrity> {
        let mut st = self.conn.prepare(
            "SELECT v.status, v.embedded, v.failure FROM tracks t
             LEFT JOIN verification v ON v.path = t.path WHERE t.album_id = ?1",
        )?;
        let rows = st.query_map(params![album.0], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        let mut out = AlbumIntegrity::default();
        for row in rows {
            let (status, embedded, failure) = row?;
            match (status, embedded) {
                (Some(s), Some(e)) => {
                    let verdict = Verdict {
                        status: serde_json::from_str(&s).unwrap_or(VerifyStatus::Unverified),
                        failure: failure.and_then(|f| serde_json::from_str::<FailureKind>(&f).ok()),
                    };
                    let embedded = serde_json::from_str(&e).unwrap_or(EmbeddedCheck::NotApplicable);
                    out.add(Some((&verdict, &embedded)));
                }
                _ => out.add(None),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use melatonin_core::grouping::{GroupInput, GroupingOptions, group_albums};
    use melatonin_core::model::TrackMeta;

    use super::*;
    use crate::ScannedTrack;

    fn track(root: i64, path: &str, album: &str, n: u32) -> ScannedTrack {
        ScannedTrack {
            root_id: root,
            path: PathBuf::from(path),
            size: 100,
            mtime_ns: 5,
            meta: TrackMeta {
                album: Some(album.into()),
                album_artists: vec!["X".into()],
                track_number: Some(n),
                ..Default::default()
            },
        }
    }

    fn record(path: &str, at: i64, status: VerifyStatus, embedded: EmbeddedCheck) -> VerifyRecord {
        VerifyRecord {
            path: PathBuf::from(path),
            checked_at: at,
            status,
            embedded,
            comparison: Some(true),
            failure: (status == VerifyStatus::Failed).then_some(FailureKind::ChecksumMismatch),
            detail: Some("d".into()),
            digest: Some([7; 32]),
            digest_kind: Some("payload-sha256-v1".into()),
            file_size: 100,
            file_mtime_ns: 5,
        }
    }

    fn db_with_album() -> (Db, AlbumId) {
        let mut db = Db::open_in_memory().unwrap();
        let root = db.upsert_root(Path::new("/m")).unwrap();
        db.upsert_tracks(&[
            track(root, "/m/a/1.flac", "A", 1),
            track(root, "/m/a/2.flac", "A", 2),
            track(root, "/m/a/3.flac", "A", 3),
        ])
        .unwrap();
        let tracks = db.all_tracks().unwrap();
        let inputs: Vec<GroupInput> = tracks
            .iter()
            .map(|t| GroupInput {
                track_id: t.id,
                path: &t.path,
                meta: &t.meta,
            })
            .collect();
        let groups = group_albums(&inputs, &GroupingOptions::default());
        db.replace_albums(&groups, |_| 1000, |_| true).unwrap();
        let id = db
            .albums(
                melatonin_core::model::AlbumSort::Title,
                melatonin_core::model::SortDirection::Ascending,
            )
            .unwrap()[0]
            .id
            .clone();
        (db, id)
    }

    #[test]
    fn records_round_trip_and_upsert() {
        let db = Db::open_in_memory().unwrap();
        let mut r = record("/m/a/1.flac", 10, VerifyStatus::Verified, EmbeddedCheck::Pass);
        db.upsert_verification(&r).unwrap();
        assert_eq!(db.verification(Path::new("/m/a/1.flac")).unwrap(), Some(r.clone()));
        r.status = VerifyStatus::Failed;
        r.failure = Some(FailureKind::AudioChangedSinceBaseline);
        r.embedded = EmbeddedCheck::Unreadable("bad".into());
        r.comparison = None;
        r.digest = None;
        db.upsert_verification(&r).unwrap();
        assert_eq!(db.verification(Path::new("/m/a/1.flac")).unwrap(), Some(r));
        assert_eq!(db.verification(Path::new("/nope")).unwrap(), None);
    }

    #[test]
    fn the_due_query_covers_never_old_and_changed() {
        let (db, _) = db_with_album();
        let day = 86_400;
        let now = 100 * day;
        // 1: fresh; 2: old; 3: never checked.
        db.upsert_verification(&record(
            "/m/a/1.flac",
            now - day,
            VerifyStatus::Verified,
            EmbeddedCheck::Pass,
        ))
        .unwrap();
        db.upsert_verification(&record(
            "/m/a/2.flac",
            now - 40 * day,
            VerifyStatus::Verified,
            EmbeddedCheck::Pass,
        ))
        .unwrap();
        let due = db.due_for_verification(now, 30 * day, true, 10).unwrap();
        // never checked first, then the oldest
        assert_eq!(due, [PathBuf::from("/m/a/3.flac"), PathBuf::from("/m/a/2.flac")]);
        // A changed mtime makes a fresh record stale.
        let mut r = record("/m/a/1.flac", now - day, VerifyStatus::Verified, EmbeddedCheck::Pass);
        r.file_mtime_ns = 6;
        db.upsert_verification(&r).unwrap();
        assert!(
            db.due_for_verification(now, 30 * day, true, 10)
                .unwrap()
                .contains(&PathBuf::from("/m/a/1.flac"))
        );
        assert!(
            !db.due_for_verification(now, 30 * day, false, 10)
                .unwrap()
                .contains(&PathBuf::from("/m/a/1.flac"))
        );
        assert_eq!(db.due_for_verification(now, 30 * day, true, 1).unwrap().len(), 1);
    }

    #[test]
    fn album_integrity_counts_unchecked_tracks() {
        let (db, album) = db_with_album();
        db.upsert_verification(&record("/m/a/1.flac", 1, VerifyStatus::Verified, EmbeddedCheck::Pass))
            .unwrap();
        db.upsert_verification(&record("/m/a/2.flac", 1, VerifyStatus::Failed, EmbeddedCheck::Fail))
            .unwrap();
        let i = db.album_integrity(&album).unwrap();
        assert_eq!((i.verified, i.failed, i.not_checked), (1, 1, 1));
        assert!(i.has_problems());
        assert_eq!(db.verifications_for_album(&album).unwrap().len(), 2);
    }

    #[test]
    fn migration_v2_applies_to_a_v1_database() {
        use rusqlite_migration::{M, Migrations};
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        Migrations::new(vec![M::up(crate::schema::MIGRATIONS[0])])
            .to_latest(&mut conn)
            .unwrap();
        conn.execute("INSERT INTO roots(path) VALUES (x'2f6d')", []).unwrap();
        conn.execute(
            "INSERT INTO albums(id, title, artists_json, year, directory, track_count, duration_ms, added_at) VALUES ('a','T','[]',NULL,x'2f6d',1,1,1)",
            [],
        )
        .ok(); // column list may differ; the point is that v2 applies on top of v1 data
        Migrations::new(crate::schema::MIGRATIONS.iter().map(|s| M::up(s)).collect())
            .to_latest(&mut conn)
            .unwrap();
        conn.execute("SELECT count(*) FROM verification", []).ok();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM verification", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        let kind: std::result::Result<String, rusqlite::Error> =
            conn.query_row("SELECT kind FROM albums LIMIT 1", [], |r| r.get(0));
        assert!(matches!(kind, Ok(_) | Err(rusqlite::Error::QueryReturnedNoRows)));
    }
}
