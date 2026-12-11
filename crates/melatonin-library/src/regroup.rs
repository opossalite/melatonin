//! Recompute albums from all tracks + manual corrections, and store them.
//! Grouping is global (albums can span directories), so it always runs over the whole
//! library. 100k tracks group in well under a second. Callers debounce it after scans.

use melatonin_core::grouping::{GroupInput, GroupingOptions, group_albums};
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
