//! Recompute albums from all tracks + manual corrections, and store them.
//! Grouping is global (albums can span directories), so it always runs over the whole
//! library. 100k tracks group in well under a second. Callers debounce it after scans.

use std::path::PathBuf;

use melatonin_core::grouping::{GroupInput, GroupingOptions, group_albums};
use melatonin_core::model::AlbumId;
use melatonin_storage::{Db, DbError};

pub fn regroup_library(db: &mut Db, opts: &GroupingOptions) -> Result<usize, DbError> {
    let tracks = db.all_tracks()?;
    let manual = db.manual_groups()?;
    let inputs: Vec<GroupInput<'_>> = tracks
        .iter()
        .map(|t| GroupInput {
            track_id: t.id,
            path: &t.path,
            meta: &t.meta,
            manual_group: manual.get(&t.path).map(String::as_str),
        })
        .collect();
    let groups = group_albums(&inputs, opts);
    let by_id: std::collections::HashMap<i64, &melatonin_core::model::Track> =
        tracks.iter().map(|t| (t.id, t)).collect();
    db.replace_albums(
        &groups,
        |id| by_id.get(&id).and_then(|t| t.meta.audio.duration_ms).unwrap_or(0),
        |id| by_id.get(&id).is_some_and(|t| t.available),
    )?;
    Ok(groups.len())
}

/// Manual correction: merge several albums into one (spec §5). Returns the new group id.
/// Every track of every given album is assigned to it. Idempotent for the same input.
pub fn merge_albums(db: &mut Db, albums: &[AlbumId]) -> Result<Option<String>, DbError> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for a in albums {
        paths.extend(db.album_tracks(a)?.into_iter().map(|t| t.path));
    }
    if paths.is_empty() || albums.len() < 2 {
        return Ok(None);
    }
    paths.sort();
    paths.dedup();
    let id = group_id("merge", &paths);
    db.assign_manual_group(&paths, &id)?;
    Ok(Some(id))
}

/// Manual correction: move the chosen tracks of `album` into their own new album.
/// Paths that do not belong to the album are ignored. Returns the new group id, or
/// `None` when nothing was selected, or when the selection is the whole album (a no-op).
pub fn split_album(db: &mut Db, album: &AlbumId, selected: &[PathBuf]) -> Result<Option<String>, DbError> {
    let members: Vec<PathBuf> = db.album_tracks(album)?.into_iter().map(|t| t.path).collect();
    let mut chosen: Vec<PathBuf> = members.iter().filter(|p| selected.contains(p)).cloned().collect();
    if chosen.is_empty() || chosen.len() == members.len() {
        return Ok(None);
    }
    chosen.sort();
    let id = group_id("split", &chosen);
    db.assign_manual_group(&chosen, &id)?;
    Ok(Some(id))
}

/// Remove every manual correction affecting the tracks of `album`.
pub fn reset_album(db: &mut Db, album: &AlbumId) -> Result<(), DbError> {
    let paths: Vec<PathBuf> = db.album_tracks(album)?.into_iter().map(|t| t.path).collect();
    db.clear_manual_groups(&paths)
}

fn group_id(kind: &str, sorted_paths: &[PathBuf]) -> String {
    let mut key = String::new();
    for p in sorted_paths {
        key.push_str(&p.to_string_lossy());
        key.push('\0');
    }
    format!("{kind}-{}", &AlbumId::from_key(&key).0[..16])
}

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_core::model::{AlbumSort, SortDirection, TrackMeta};
    use melatonin_storage::ScannedTrack;

    fn db_with(tracks: &[(&str, &str, u32)]) -> Db {
        let mut db = Db::open_in_memory().unwrap();
        let root = db.upsert_root(std::path::Path::new("/m")).unwrap();
        let batch: Vec<ScannedTrack> = tracks
            .iter()
            .map(|(path, album, n)| ScannedTrack {
                root_id: root,
                path: PathBuf::from(path),
                size: 1,
                mtime_ns: 1,
                meta: TrackMeta {
                    title: Some(format!("t{n}")),
                    artists: vec!["Artist".into()],
                    album: Some((*album).into()),
                    track_number: Some(*n),
                    ..Default::default()
                },
            })
            .collect();
        db.upsert_tracks(&batch).unwrap();
        db
    }

    fn albums(db: &Db) -> Vec<melatonin_core::model::Album> {
        db.albums(AlbumSort::Title, SortDirection::Ascending).unwrap()
    }

    #[test]
    fn merge_then_reset() {
        let mut db = db_with(&[("/m/a/1.flac", "Alpha", 1), ("/m/b/1.flac", "Alpha (Remaster)", 1)]);
        let opts = GroupingOptions::default();
        regroup_library(&mut db, &opts).unwrap();
        let ids: Vec<AlbumId> = albums(&db).into_iter().map(|a| a.id).collect();
        assert_eq!(ids.len(), 2);

        assert!(merge_albums(&mut db, &ids).unwrap().is_some());
        regroup_library(&mut db, &opts).unwrap();
        assert_eq!(albums(&db).len(), 1);
        assert_eq!(albums(&db)[0].track_count, 2);

        let merged = albums(&db)[0].id.clone();
        reset_album(&mut db, &merged).unwrap();
        regroup_library(&mut db, &opts).unwrap();
        assert_eq!(albums(&db).len(), 2);
    }

    #[test]
    fn split_moves_selected_tracks() {
        let mut db = db_with(&[
            ("/m/a/1.flac", "Alpha", 1),
            ("/m/a/2.flac", "Alpha", 2),
            ("/m/a/3.flac", "Alpha", 3),
        ]);
        let opts = GroupingOptions::default();
        regroup_library(&mut db, &opts).unwrap();
        let id = albums(&db)[0].id.clone();

        // Whole album or nothing selected: no-op. Foreign paths are ignored.
        assert!(split_album(&mut db, &id, &[]).unwrap().is_none());
        let all: Vec<PathBuf> = ["1", "2", "3"]
            .iter()
            .map(|n| format!("/m/a/{n}.flac").into())
            .collect();
        assert!(split_album(&mut db, &id, &all).unwrap().is_none());
        assert!(
            split_album(&mut db, &id, &["/elsewhere.flac".into()])
                .unwrap()
                .is_none()
        );

        assert!(split_album(&mut db, &id, &["/m/a/3.flac".into()]).unwrap().is_some());
        regroup_library(&mut db, &opts).unwrap();
        let counts: Vec<u32> = {
            let mut c: Vec<u32> = albums(&db).iter().map(|a| a.track_count).collect();
            c.sort();
            c
        };
        assert_eq!(counts, vec![1, 2]);
    }

    #[test]
    fn merge_needs_two_albums() {
        let mut db = db_with(&[("/m/a/1.flac", "Alpha", 1)]);
        regroup_library(&mut db, &GroupingOptions::default()).unwrap();
        let id = albums(&db)[0].id.clone();
        assert!(merge_albums(&mut db, &[id]).unwrap().is_none());
    }
}
