//! Recompute albums from all tracks (tags only; manual corrections were removed, plan 10.7.2), and store them.
//! Grouping is global (albums can span directories), so it always runs over the whole
//! library. 100k tracks group in well under a second. Callers debounce it after scans.

use melatonin_core::grouping::{GroupInput, GroupingOptions, group_albums};
use melatonin_storage::{Db, DbError};

pub fn regroup_library(db: &mut Db, opts: &GroupingOptions) -> Result<usize, DbError> {
    let tracks = db.all_tracks()?;
    let inputs: Vec<GroupInput<'_>> = tracks
        .iter()
        .map(|t| GroupInput {
            track_id: t.id,
            path: &t.path,
            meta: &t.meta,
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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

    /// Grouping comes from tags alone: folders and the album tag decide, nothing else.
    #[test]
    fn albums_follow_the_tags() {
        let mut db = db_with(&[
            ("/m/a/1.flac", "Alpha", 1),
            ("/m/a/2.flac", "Alpha", 2),
            ("/m/b/1.flac", "Beta", 1),
        ]);
        regroup_library(&mut db, &GroupingOptions::default()).unwrap();
        let mut counts: Vec<u32> = albums(&db).iter().map(|a| a.track_count).collect();
        counts.sort();
        assert_eq!(counts, vec![1, 2]);
    }
}
