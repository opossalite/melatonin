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
    db.replace_album_issues(&album_issues(&groups, &tracks, opts))?;
    Ok(groups.len())
}

/// Tag problems of every album (docs/TAGGING_PLAN.md T4.4).
fn album_issues(
    groups: &[melatonin_core::grouping::AlbumGroup],
    tracks: &[melatonin_core::model::Track],
    opts: &GroupingOptions,
) -> Vec<(melatonin_core::model::AlbumId, Vec<melatonin_core::issues::AlbumIssue>)> {
    use std::collections::{BTreeSet, HashMap};

    use melatonin_core::grouping::album_dir;
    use melatonin_core::issues::{detect, folder_conflict};
    use melatonin_core::model::Track;

    let by_id: HashMap<i64, &Track> = tracks.iter().map(|t| (t.id, t)).collect();
    // The distinct album titles per folder, for the "why is this a single" explanation.
    let mut titles: HashMap<std::path::PathBuf, BTreeSet<String>> = HashMap::new();
    for t in tracks {
        if let Some(a) = t.meta.album.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            titles.entry(album_dir(&t.path)).or_default().insert(a.to_owned());
        }
    }
    groups
        .iter()
        .map(|g| {
            let members: Vec<&Track> = g.track_ids.iter().filter_map(|id| by_id.get(id).copied()).collect();
            let metas: Vec<&melatonin_core::model::TrackMeta> = members.iter().map(|t| &t.meta).collect();
            let mut found = detect(g, &metas);
            if g.kind == melatonin_core::grouping::AlbumKind::Single
                && opts.singles.conflicting_album_tags_make_singles
                && let Some(t) = members.first()
                && t.meta.album.as_deref().is_none_or(|a| a.trim().is_empty())
                && let Some(set) = titles.get(&album_dir(&t.path))
                && set.len() >= 2
            {
                found.push(folder_conflict(&set.iter().cloned().collect::<Vec<_>>()));
            }
            (g.id.clone(), found)
        })
        .collect()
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

    #[test]
    fn regrouping_stores_kinds_and_issues() {
        let mut db = Db::open_in_memory().unwrap();
        let root = db.upsert_root(std::path::Path::new("/m")).unwrap();
        let tr = |path: &str, album: Option<&str>, n: Option<u32>| ScannedTrack {
            root_id: root,
            path: PathBuf::from(path),
            size: 1,
            mtime_ns: 1,
            meta: TrackMeta {
                title: Some("t".into()),
                artists: vec!["A".into()],
                album: album.map(Into::into),
                track_number: n,
                ..Default::default()
            },
        };
        db.upsert_tracks(&[
            tr("/m/x/1.flac", Some("X"), Some(1)),
            tr("/m/x/3.flac", Some("X"), Some(3)),
            tr("/m/Singles/a.flac", None, None),
        ])
        .unwrap();
        regroup_library(&mut db, &GroupingOptions::default()).unwrap();
        let albums = db.albums(AlbumSort::Title, SortDirection::Ascending).unwrap();
        let single = albums
            .iter()
            .find(|a| a.kind == melatonin_core::model::AlbumKind::Single)
            .unwrap();
        assert_eq!(single.track_count, 1);
        let x = albums.iter().find(|a| a.title == "X").unwrap();
        let issues = db.album_issues(&x.id).unwrap();
        assert!(issues.iter().any(|i| i.detail.contains("No track 2")), "{issues:?}");
        assert_eq!(db.album_issue_counts().unwrap().get(&x.id), Some(&1));
    }
}
