//! Deterministic album grouping (spec §5). Documented in docs/ARCHITECTURE.md §"Album grouping".
//!
//! Pipeline (each step is deterministic and order-independent):
//!
//! 0. (Removed: manual split/merge. Grouping comes from tags only, plan 10.7.2.)
//! 1. **Album directory.** Track's parent dir. A disc sub-folder (`CD1`, `Disc 2`, `disk-3 bonus`)
//!    is collapsed into its parent.
//! 2. **Title.** The ALBUM tag. If it is missing or blank, the album is the album directory
//!    (folder fallback, keyed by the directory path, never merged with anything else).
//! 3. **Album artists.** ALBUMARTIST values. If missing: COMPILATION=1 means the compilation
//!    artist. Otherwise adopt the album artist of siblings (same dir and title) if they
//!    agree. Otherwise, if the siblings' *primary* track artists ("A feat. B" → "A") differ,
//!    it is a compilation. Otherwise use that primary artist.
//!    The artist key is an order-insensitive set of folded names.
//! 4. **Candidate** = (folded title, artist set). Albums are never grouped by title alone.
//! 5. **MusicBrainz split.** If a candidate holds >1 distinct MusicBrainz album id, split by
//!    id. Tracks without an id join the partition that shares their directory (most
//!    tracks wins, ties → smallest id), or the largest partition.
//! 6. **Collision split.** If a partition spans several directories and two directories
//!    hold the same (disc, track) slot, they are different copies or editions: split by
//!    directory. Otherwise the directories are merged (e.g. a disc spread over folders).
//!
//! 7. **Singles** (docs/TAGGING_PLAN.md D9, D10). A track with no ALBUM tag becomes a single (its
//!    own group) when `untagged_as_single` is set, when its folder is named like `singles_folder_names`,
//!    or when its folder holds tracks with at least two different ALBUM values. Otherwise the folder
//!    fallback of step 2 applies, as before. A tagged group whose every track has a release type
//!    containing one of `release_types` ("single") is also a single (a single with B-sides).
//!
//! Year differences NEVER split an album (singles released earlier keep their year).
//! Editions with distinct titles ("Album (Deluxe)") are naturally separate (step 4).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub use crate::model::AlbumKind;
use crate::model::{AlbumId, TrackId, TrackMeta, file_stem_lossy};
use crate::text::{fold, primary_artist};

pub const UNKNOWN_ARTIST: &str = "Unknown Artist";

#[derive(Debug, Clone)]
pub struct GroupInput<'a> {
    pub track_id: TrackId,
    pub path: &'a Path,
    pub meta: &'a TrackMeta,
}

/// When a track is a single (decisions D9, D10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinglesRules {
    /// Every track without an ALBUM tag is a single (`untagged = "single"`).
    pub untagged_as_single: bool,
    /// Untagged tracks in a folder that holds two or more different ALBUM values are singles.
    pub conflicting_album_tags_make_singles: bool,
    /// Untagged tracks in a folder with one of these names (case and spacing ignored) are singles.
    pub folder_names: Vec<String>,
    /// A group whose tracks all have a release type containing one of these is a single.
    pub release_types: Vec<String>,
}

impl Default for SinglesRules {
    fn default() -> Self {
        Self {
            untagged_as_single: false,
            conflicting_album_tags_make_singles: true,
            folder_names: ["singles", "single", "misc", "loose"].map(String::from).to_vec(),
            release_types: vec!["single".into()],
        }
    }
}

#[derive(Debug, Clone)]
pub struct GroupingOptions {
    pub compilation_artist: String,
    pub singles: SinglesRules,
    /// Extra signature fields (docs/TAGGING_PLAN.md D11): for each, the upper-cased raw tag keys that
    /// hold it. Tracks only group together when these values (folded) match too.
    pub extra_signature: Vec<Vec<String>>,
    /// Added to every group key, so the same album in two profiles gets two ids. Empty for the
    /// default profile, which keeps today's ids.
    pub key_salt: String,
}

impl Default for GroupingOptions {
    fn default() -> Self {
        Self {
            compilation_artist: "Various Artists".into(),
            singles: SinglesRules::default(),
            extra_signature: vec![],
            key_salt: String::new(),
        }
    }
}

/// Raw tag keys (upper-cased, as stored) that carry a release type.
const RELEASE_TYPE_KEYS: [&str; 4] = [
    "RELEASETYPE",
    "MUSICBRAINZ_ALBUMTYPE",
    "TXXX:MUSICBRAINZ ALBUM TYPE",
    "----:COM.APPLE.ITUNES:MUSICBRAINZ ALBUM TYPE",
];

/// The folded values of the extra signature fields, as a key suffix (empty by default, so default
/// grouping keys and album ids are unchanged).
fn extra_signature_key(meta: &TrackMeta, opts: &GroupingOptions) -> String {
    let mut out = String::new();
    for keys in &opts.extra_signature {
        let value = keys
            .iter()
            .find_map(|k| meta.raw_tags.get(k).and_then(|v| v.first()))
            .map(|v| fold(v))
            .unwrap_or_default();
        out.push_str("\u{1e}x:");
        out.push_str(&value);
    }
    out
}

fn has_release_type(meta: &TrackMeta, wanted: &[String]) -> bool {
    RELEASE_TYPE_KEYS
        .iter()
        .filter_map(|k| meta.raw_tags.get(*k))
        .flatten()
        .any(|v| {
            let v = fold(v);
            wanted.iter().any(|w| !w.is_empty() && v.contains(&fold(w)))
        })
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlbumGroup {
    pub id: AlbumId,
    /// The full grouping key the id was derived from (debugging and tests).
    pub key: String,
    pub title: String,
    pub artists: Vec<String>,
    pub year: Option<i32>,
    pub directory: PathBuf,
    pub is_compilation: bool,
    pub from_folder: bool,
    /// Ordered by (disc, track number, title, path).
    pub track_ids: Vec<TrackId>,
    pub disc_count: u32,
    pub kind: AlbumKind,
}

/// Returns the directory that represents the album for a track path.
pub fn album_dir(track_path: &Path) -> PathBuf {
    let parent = track_path.parent().unwrap_or(Path::new("/"));
    match parent.file_name().and_then(|n| n.to_str()) {
        Some(name) if is_disc_folder(name) => parent.parent().unwrap_or(parent).to_path_buf(),
        _ => parent.to_path_buf(),
    }
}

/// `CD1`, `cd 2`, `Disc 03`, `disk-1`, `Disc 1 - Bonus`, `DVD1` ...
pub fn is_disc_folder(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    for prefix in ["disc", "disk", "cd", "dvd"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let rest = rest.trim_start_matches([' ', '.', '_', '-']);
            return rest.chars().next().is_some_and(|c| c.is_ascii_digit());
        }
    }
    false
}

struct Prepared<'a> {
    input: &'a GroupInput<'a>,
    dir: PathBuf,
    /// None → folder fallback.
    title_key: Option<String>,
    artist_key: String,
    display_artists: Vec<String>,
    is_compilation: bool,
    /// Grouped on its own (step 7).
    single: bool,
}

pub fn group_albums(inputs: &[GroupInput<'_>], opts: &GroupingOptions) -> Vec<AlbumGroup> {
    let comp_key = fold(&opts.compilation_artist);

    // --- steps 1-2 ---
    let mut prepared: Vec<Prepared<'_>> = inputs
        .iter()
        .map(|input| {
            let title_key = input
                .meta
                .album
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(fold);
            Prepared {
                input,
                dir: album_dir(input.path),
                title_key,
                artist_key: String::new(),
                display_artists: Vec::new(),
                is_compilation: false,
                single: false,
            }
        })
        .collect();

    // --- step 7 (decided first): which untagged tracks are singles ---
    let mut albums_in_dir: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for p in &prepared {
        if let Some(t) = &p.title_key {
            albums_in_dir.entry(p.dir.clone()).or_default().insert(t.clone());
        }
    }
    let rules = &opts.singles;
    let folder_names: BTreeSet<String> = rules.folder_names.iter().map(|n| fold(n)).collect();
    for p in &mut prepared {
        if p.title_key.is_some() {
            continue;
        }
        let in_singles_folder = p
            .dir
            .file_name()
            .is_some_and(|n| folder_names.contains(&fold(&n.to_string_lossy())));
        let conflicting =
            rules.conflicting_album_tags_make_singles && albums_in_dir.get(&p.dir).is_some_and(|set| set.len() >= 2);
        p.single = rules.untagged_as_single || in_singles_folder || conflicting;
    }

    // --- step 3: artists, resolved per (dir, title) bucket ---
    let mut buckets: BTreeMap<(PathBuf, Option<String>), Vec<usize>> = BTreeMap::new();
    for (i, p) in prepared.iter().enumerate().filter(|(_, p)| !p.single) {
        buckets.entry((p.dir.clone(), p.title_key.clone())).or_default().push(i);
    }
    for idxs in buckets.values() {
        resolve_bucket_artists(&mut prepared, idxs, opts, &comp_key);
    }

    // --- step 0 + 4: candidates ---
    let mut candidates: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, p) in prepared.iter().enumerate() {
        let key = match &p.title_key {
            _ if p.single => format!("single:{}", p.input.path.to_string_lossy()),
            Some(t) => format!(
                "t:{t}\u{1e}a:{}{}",
                p.artist_key,
                extra_signature_key(p.input.meta, opts)
            ),
            None => format!("dir:{}", p.dir.to_string_lossy()),
        };
        let key = if opts.key_salt.is_empty() {
            key
        } else {
            format!("{key}\u{1e}p:{}", opts.key_salt)
        };
        candidates.entry(key).or_default().push(i);
    }

    let mut out = Vec::new();
    for (key, members) in candidates {
        let folder = key.starts_with("dir:") || key.starts_with("single:");
        let partitions: Vec<(String, Vec<usize>)> = if folder {
            vec![(key, members)]
        } else {
            split_by_mbid(&prepared, key, members)
                .into_iter()
                .flat_map(|(k, m)| split_by_collision(&prepared, k, m))
                .collect()
        };
        for (k, m) in partitions {
            out.push(build_group(&prepared, k, &m, opts));
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn resolve_bucket_artists(prepared: &mut [Prepared<'_>], idxs: &[usize], opts: &GroupingOptions, comp_key: &str) {
    // Album-artist sets used by tagged siblings.
    let tagged_sets: BTreeSet<String> = idxs
        .iter()
        .filter(|&&i| !prepared[i].input.meta.album_artists.is_empty())
        .map(|&i| artist_set_key(&prepared[i].input.meta.album_artists))
        .collect();
    let sibling_display: Option<Vec<String>> = if tagged_sets.len() == 1 {
        mode_by(
            idxs.iter()
                .filter(|&&i| !prepared[i].input.meta.album_artists.is_empty())
                .map(|&i| prepared[i].input.meta.album_artists.clone()),
        )
    } else {
        None
    };

    // Primary artists of untagged, non-compilation tracks.
    let untagged: Vec<usize> = idxs
        .iter()
        .copied()
        .filter(|&i| {
            let m = prepared[i].input.meta;
            m.album_artists.is_empty() && !m.compilation
        })
        .collect();
    let primaries: BTreeSet<String> = untagged
        .iter()
        .filter_map(|&i| prepared[i].input.meta.artists.first())
        .map(|a| fold(primary_artist(a)))
        .collect();
    let primary_display: Option<String> = mode_by(
        untagged
            .iter()
            .filter_map(|&i| prepared[i].input.meta.artists.first())
            .map(|a| primary_artist(a).to_string()),
    );

    for &i in idxs {
        let meta = prepared[i].input.meta;
        let (display, compilation) = if !meta.album_artists.is_empty() {
            let set = artist_set_key(&meta.album_artists);
            (meta.album_artists.clone(), set == comp_key)
        } else if meta.compilation {
            (vec![opts.compilation_artist.clone()], true)
        } else if let Some(sib) = &sibling_display {
            let comp = artist_set_key(sib) == comp_key;
            (sib.clone(), comp)
        } else if primaries.len() > 1 {
            (vec![opts.compilation_artist.clone()], true)
        } else if let Some(p) = &primary_display {
            (vec![p.clone()], false)
        } else {
            (vec![], false)
        };
        let p = &mut prepared[i];
        p.artist_key = artist_set_key(&display);
        p.display_artists = display;
        p.is_compilation = compilation;
    }
}

/// Order-insensitive, folded, de-duplicated artist set key.
fn artist_set_key(artists: &[String]) -> String {
    let set: BTreeSet<String> = artists.iter().map(|a| fold(a)).filter(|a| !a.is_empty()).collect();
    set.into_iter().collect::<Vec<_>>().join("\u{1f}")
}

fn split_by_mbid(prepared: &[Prepared<'_>], key: String, members: Vec<usize>) -> Vec<(String, Vec<usize>)> {
    let mbid = |i: usize| {
        prepared[i]
            .input
            .meta
            .musicbrainz_album_id
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    };
    let mut parts: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut without = Vec::new();
    for &i in &members {
        match mbid(i) {
            Some(id) => parts.entry(id).or_default().push(i),
            None => without.push(i),
        }
    }
    if parts.len() <= 1 {
        return vec![(key, members)];
    }
    for i in without {
        let dir = &prepared[i].dir;
        // Partition with most tracks in the same directory; ties → smallest mbid (BTreeMap order).
        let by_dir = parts
            .iter()
            .map(|(id, m)| (id.clone(), m.iter().filter(|&&j| &prepared[j].dir == dir).count()))
            .filter(|(_, n)| *n > 0)
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));
        let target = match by_dir {
            Some((id, _)) => id,
            None => parts
                .iter()
                .max_by(|a, b| a.1.len().cmp(&b.1.len()).then_with(|| b.0.cmp(a.0)))
                .map(|(id, _)| id.clone())
                .expect("parts non-empty"),
        };
        parts.get_mut(&target).expect("exists").push(i);
    }
    parts
        .into_iter()
        .map(|(id, m)| (format!("{key}\u{1e}mb:{id}"), m))
        .collect()
}

fn split_by_collision(prepared: &[Prepared<'_>], key: String, members: Vec<usize>) -> Vec<(String, Vec<usize>)> {
    let mut by_dir: BTreeMap<&Path, Vec<usize>> = BTreeMap::new();
    for &i in &members {
        by_dir.entry(prepared[i].dir.as_path()).or_default().push(i);
    }
    if by_dir.len() <= 1 {
        return vec![(key, members)];
    }
    let mut seen: HashMap<(u32, u32), &Path> = HashMap::new();
    let mut collision = false;
    'outer: for (dir, idxs) in &by_dir {
        for &i in idxs {
            let m = prepared[i].input.meta;
            if let Some(t) = m.track_number {
                let slot = (m.disc_number.unwrap_or(1), t);
                match seen.get(&slot) {
                    Some(other) if other != dir => {
                        collision = true;
                        break 'outer;
                    }
                    _ => {
                        seen.insert(slot, dir);
                    }
                }
            }
        }
    }
    if !collision {
        return vec![(key, members)];
    }
    by_dir
        .into_iter()
        .map(|(dir, m)| (format!("{key}\u{1e}d:{}", dir.to_string_lossy()), m))
        .collect()
}

fn build_single(prepared: &[Prepared<'_>], key: String, member: usize) -> AlbumGroup {
    let p = &prepared[member];
    let meta = p.input.meta;
    let title = meta
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or_else(|| file_stem_lossy(p.input.path), str::to_owned);
    let artists = if !meta.album_artists.is_empty() {
        meta.album_artists.clone()
    } else if !meta.artists.is_empty() {
        meta.artists.clone()
    } else {
        vec![UNKNOWN_ARTIST.to_string()]
    };
    AlbumGroup {
        id: AlbumId::from_key(&key),
        key,
        title,
        artists,
        year: meta.year,
        directory: p.dir.clone(),
        is_compilation: false,
        from_folder: false,
        track_ids: vec![p.input.track_id],
        disc_count: 1,
        kind: AlbumKind::Single,
    }
}

fn build_group(prepared: &[Prepared<'_>], key: String, members: &[usize], opts: &GroupingOptions) -> AlbumGroup {
    if key.starts_with("single:") {
        return build_single(prepared, key, members[0]);
    }
    let from_folder = key.starts_with("dir:");
    let title = if from_folder {
        prepared[members[0]]
            .dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Unknown Album".into())
    } else {
        mode_by(
            members
                .iter()
                .filter_map(|&i| prepared[i].input.meta.album.as_deref())
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
        )
        .unwrap_or_else(|| {
            // Manual group of untagged files.
            prepared[members[0]]
                .dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    };
    let is_compilation = members.iter().any(|&i| prepared[i].is_compilation)
        && members.iter().filter(|&&i| prepared[i].is_compilation).count() * 2 >= members.len();
    let artists = if is_compilation {
        mode_by(
            members
                .iter()
                .filter(|&&i| prepared[i].is_compilation)
                .map(|&i| prepared[i].display_artists.clone()),
        )
        .unwrap_or_else(|| vec![opts.compilation_artist.clone()])
    } else {
        mode_by(
            members
                .iter()
                .map(|&i| prepared[i].display_artists.clone())
                .filter(|a| !a.is_empty()),
        )
        .unwrap_or_else(|| vec![UNKNOWN_ARTIST.to_string()])
    };
    // The album year is the LATEST year of its tracks (tracks may come from different years).
    let year = members.iter().filter_map(|&i| prepared[i].input.meta.year).max();
    let directory = mode_by(members.iter().map(|&i| prepared[i].dir.clone())).expect("non-empty");

    let mut ordered: Vec<usize> = members.to_vec();
    ordered.sort_by(|&a, &b| {
        let ma = prepared[a].input.meta;
        let mb = prepared[b].input.meta;
        (ma.disc_number.unwrap_or(1), ma.track_number.unwrap_or(u32::MAX))
            .cmp(&(mb.disc_number.unwrap_or(1), mb.track_number.unwrap_or(u32::MAX)))
            .then_with(|| fold(ma.title.as_deref().unwrap_or("")).cmp(&fold(mb.title.as_deref().unwrap_or(""))))
            .then_with(|| prepared[a].input.path.cmp(prepared[b].input.path))
    });
    let discs: BTreeSet<u32> = members
        .iter()
        .map(|&i| prepared[i].input.meta.disc_number.unwrap_or(1))
        .collect();

    AlbumGroup {
        id: AlbumId::from_key(&key),
        key,
        title,
        artists,
        year,
        directory,
        is_compilation,
        from_folder,
        track_ids: ordered.iter().map(|&i| prepared[i].input.track_id).collect(),
        disc_count: discs.len() as u32,
        kind: if !from_folder
            && members
                .iter()
                .all(|&i| has_release_type(prepared[i].input.meta, &opts.singles.release_types))
        {
            AlbumKind::Single
        } else {
            AlbumKind::Album
        },
    }
}

/// Most frequent value; ties broken by the smallest value (deterministic).
fn mode_by<T: Ord + Clone>(values: impl Iterator<Item = T>) -> Option<T> {
    let mut counts: BTreeMap<T, usize> = BTreeMap::new();
    for v in values {
        *counts.entry(v).or_default() += 1;
    }
    // BTreeMap iterates ascending, `max_by_key` returns the LAST max → iterate reversed
    // so the smallest value wins ties.
    counts.into_iter().rev().max_by_key(|(_, n)| *n).map(|(v, _)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default, Clone)]
    struct T {
        path: &'static str,
        album: Option<&'static str>,
        aa: Vec<&'static str>,
        artist: Vec<&'static str>,
        disc: Option<u32>,
        track: Option<u32>,
        year: Option<i32>,
        mbid: Option<&'static str>,
        comp: bool,
    }

    fn meta(t: &T) -> TrackMeta {
        TrackMeta {
            album: t.album.map(Into::into),
            album_artists: t.aa.iter().map(|s| s.to_string()).collect(),
            artists: t.artist.iter().map(|s| s.to_string()).collect(),
            disc_number: t.disc,
            track_number: t.track,
            year: t.year,
            musicbrainz_album_id: t.mbid.map(Into::into),
            compilation: t.comp,
            ..Default::default()
        }
    }

    fn run(ts: &[T]) -> Vec<AlbumGroup> {
        let metas: Vec<TrackMeta> = ts.iter().map(meta).collect();
        let paths: Vec<PathBuf> = ts.iter().map(|t| PathBuf::from(t.path)).collect();
        let inputs: Vec<GroupInput> = ts
            .iter()
            .enumerate()
            .map(|(i, _)| GroupInput {
                track_id: i as i64,
                path: &paths[i],
                meta: &metas[i],
            })
            .collect();
        group_albums(&inputs, &GroupingOptions::default())
    }

    fn t(path: &'static str, album: &'static str, aa: &[&'static str], track: u32) -> T {
        T {
            path,
            album: Some(album),
            aa: aa.to_vec(),
            artist: aa.to_vec(),
            track: Some(track),
            ..Default::default()
        }
    }

    #[test]
    fn same_title_different_artists_never_merge() {
        let g = run(&[
            t("/m/a/1.flac", "Greatest Hits", &["Queen"], 1),
            t("/m/b/1.flac", "Greatest Hits", &["ABBA"], 1),
        ]);
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn incidental_differences_do_not_split() {
        let g = run(&[
            t("/m/a/1.flac", "OK Computer", &["Radiohead"], 1),
            t("/m/a/2.flac", "ok computer ", &["RADIOHEAD"], 2),
            T {
                year: Some(1996),
                ..t("/m/a/3.flac", "OK Computer", &["Radiohead"], 3)
            },
        ]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].track_ids, vec![0, 1, 2]);
        assert_eq!(g[0].title, "OK Computer");
    }

    #[test]
    fn album_year_is_the_latest_of_its_tracks() {
        let g = run(&[
            T {
                year: Some(2021),
                ..t("/m/a/1.flac", "Greenhouse", &["aldn"], 1)
            },
            T {
                year: Some(2024),
                ..t("/m/a/2.flac", "Greenhouse", &["aldn"], 2)
            },
            T {
                year: Some(2021),
                ..t("/m/a/3.flac", "Greenhouse", &["aldn"], 3)
            },
        ]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].year, Some(2024), "the latest year wins even as a minority");
    }

    #[test]
    fn multiple_album_artists_are_order_insensitive() {
        let g = run(&[
            t("/m/a/1.flac", "Watch the Throne", &["JAY-Z", "Kanye West"], 1),
            t("/m/a/2.flac", "Watch the Throne", &["Kanye West", "JAY-Z"], 2),
        ]);
        assert_eq!(g.len(), 1);
    }

    #[test]
    fn disc_folders_merge_into_one_album() {
        let g = run(&[
            T {
                disc: Some(1),
                ..t("/m/Album/CD1/01.flac", "Mellon Collie", &["Smashing Pumpkins"], 1)
            },
            T {
                disc: Some(2),
                ..t("/m/Album/CD2/01.flac", "Mellon Collie", &["Smashing Pumpkins"], 1)
            },
        ]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].directory, PathBuf::from("/m/Album"));
        assert_eq!(g[0].disc_count, 2);
    }

    #[test]
    fn duplicate_slots_in_different_dirs_split_editions() {
        let g = run(&[
            t("/m/Abbey Road (1969)/01.flac", "Abbey Road", &["The Beatles"], 1),
            t(
                "/m/Abbey Road (2019 Remaster)/01.flac",
                "Abbey Road",
                &["The Beatles"],
                1,
            ),
        ]);
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn non_colliding_dirs_merge() {
        // Album split across two folders without slot collisions.
        let g = run(&[
            t("/m/x/01.flac", "Split", &["A"], 1),
            t("/m/y/02.flac", "Split", &["A"], 2),
        ]);
        assert_eq!(g.len(), 1);
    }

    #[test]
    fn musicbrainz_ids_split_and_untagged_follow_directory() {
        let g = run(&[
            T {
                mbid: Some("aaa"),
                ..t("/m/x/01.flac", "Album", &["A"], 1)
            },
            t("/m/x/02.flac", "Album", &["A"], 2),
            T {
                mbid: Some("bbb"),
                ..t("/m/y/01.flac", "Album", &["A"], 1)
            },
        ]);
        assert_eq!(g.len(), 2);
        let x = g.iter().find(|a| a.track_ids.contains(&0)).unwrap();
        assert!(x.track_ids.contains(&1));
    }

    #[test]
    fn compilation_without_album_artist_stays_together() {
        let mk = |p, a, n| T {
            path: p,
            album: Some("Now 42"),
            artist: vec![a],
            track: Some(n),
            ..Default::default()
        };
        let g = run(&[mk("/m/now/1.mp3", "Artist A", 1), mk("/m/now/2.mp3", "Artist B", 2)]);
        assert_eq!(g.len(), 1);
        assert!(g[0].is_compilation);
        assert_eq!(g[0].artists, vec!["Various Artists"]);
    }

    #[test]
    fn featured_artists_do_not_make_a_compilation() {
        let mk = |p, a, n| T {
            path: p,
            album: Some("Discovery"),
            artist: vec![a],
            track: Some(n),
            ..Default::default()
        };
        let g = run(&[
            mk("/m/d/1.mp3", "Daft Punk", 1),
            mk("/m/d/2.mp3", "Daft Punk feat. Romanthony", 2),
        ]);
        assert_eq!(g.len(), 1);
        assert!(!g[0].is_compilation);
        assert_eq!(g[0].artists, vec!["Daft Punk"]);
    }

    #[test]
    fn missing_album_artist_adopts_siblings() {
        let g = run(&[
            t("/m/d/1.flac", "Album", &["Band"], 1),
            T {
                aa: vec![],
                artist: vec!["Band feat. X"],
                ..t("/m/d/2.flac", "Album", &[], 2)
            },
        ]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].artists, vec!["Band"]);
    }

    #[test]
    fn untagged_falls_back_to_folder_and_never_merges_across_folders() {
        let g = run(&[
            T {
                path: "/m/Some Folder/a.mp3",
                ..Default::default()
            },
            T {
                path: "/m/Some Folder/b.mp3",
                ..Default::default()
            },
            T {
                path: "/n/Some Folder/a.mp3",
                ..Default::default()
            },
        ]);
        assert_eq!(g.len(), 2);
        assert!(g.iter().all(|a| a.from_folder && a.title == "Some Folder"));
    }

    #[test]
    fn singles_are_separate_albums() {
        let g = run(&[
            t("/m/s/1.flac", "Song - Single", &["A"], 1),
            t("/m/al/1.flac", "Album", &["A"], 1),
        ]);
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn ids_are_stable_and_order_independent() {
        let a = vec![
            t("/m/a/1.flac", "X", &["A"], 1),
            t("/m/a/2.flac", "X", &["A"], 2),
            t("/m/b/1.flac", "Y", &["B"], 1),
        ];
        let mut b = a.clone();
        b.reverse();
        let ga: Vec<_> = run(&a).into_iter().map(|g| g.id).collect();
        let gb: Vec<_> = run(&b).into_iter().map(|g| g.id).collect();
        assert_eq!(ga, gb);
    }

    #[test]
    fn disc_folder_detection() {
        for yes in ["CD1", "cd 2", "Disc 03", "disk-1", "Disc 1 - Bonus", "DVD1"] {
            assert!(is_disc_folder(yes), "{yes}");
        }
        for no in ["CDs", "Discovery", "Disc", "cd", "Discography"] {
            assert!(!is_disc_folder(no), "{no}");
        }
    }

    // ---- singles (D9, D10) ----

    fn untagged(path: &'static str, title: &'static str, artist: &'static str) -> T {
        let _ = title;
        T {
            path,
            artist: vec![artist],
            ..Default::default()
        }
    }

    #[test]
    fn untagged_tracks_in_a_normal_folder_still_form_the_folder_album() {
        let g = run(&[untagged("/m/x/1.flac", "a", "A"), untagged("/m/x/2.flac", "b", "A")]);
        assert_eq!(g.len(), 1);
        assert!(g[0].from_folder);
        assert_eq!(g[0].kind, AlbumKind::Album);
    }

    #[test]
    fn a_singles_folder_makes_each_untagged_track_a_single() {
        let g = run(&[
            untagged("/m/Singles/1.flac", "a", "A"),
            untagged("/m/Singles/2.flac", "b", "B"),
        ]);
        assert_eq!(g.len(), 2);
        assert!(g.iter().all(|g| g.kind == AlbumKind::Single && g.track_ids.len() == 1));
        let mut artists: Vec<_> = g.iter().map(|g| g.artists[0].clone()).collect();
        artists.sort();
        assert_eq!(artists, ["A", "B"], "no 'Various Artists' guess for singles");
    }

    #[test]
    fn conflicting_album_tags_in_a_folder_make_the_untagged_tracks_singles() {
        let g = run(&[
            t("/m/mix/1.flac", "One", &["X"], 1),
            t("/m/mix/2.flac", "Two", &["X"], 1),
            untagged("/m/mix/3.flac", "loose", "X"),
        ]);
        assert_eq!(g.len(), 3);
        assert_eq!(g.iter().filter(|g| g.kind == AlbumKind::Single).count(), 1);

        // The rule can be turned off: the loose track forms the folder album, as before.
        let metas: Vec<TrackMeta> = [
            t("/m/mix/1.flac", "One", &["X"], 1),
            t("/m/mix/2.flac", "Two", &["X"], 1),
            untagged("/m/mix/3.flac", "loose", "X"),
        ]
        .iter()
        .map(meta)
        .collect();
        let paths: Vec<PathBuf> = (1..=3).map(|i| PathBuf::from(format!("/m/mix/{i}.flac"))).collect();
        let inputs: Vec<GroupInput> = (0..3)
            .map(|i| GroupInput {
                track_id: i as i64,
                path: &paths[i],
                meta: &metas[i],
            })
            .collect();
        let mut opts = GroupingOptions::default();
        opts.singles.conflicting_album_tags_make_singles = false;
        let g = group_albums(&inputs, &opts);
        assert!(g.iter().all(|g| g.kind == AlbumKind::Album) && g.len() == 3);
    }

    #[test]
    fn untagged_as_single_mode() {
        let metas = [meta(&untagged("/m/x/1.flac", "a", "A"))];
        let path = PathBuf::from("/m/x/1.flac");
        let inputs = [GroupInput {
            track_id: 0,
            path: &path,
            meta: &metas[0],
        }];
        let mut opts = GroupingOptions::default();
        opts.singles.untagged_as_single = true;
        let g = group_albums(&inputs, &opts);
        assert_eq!(
            (g[0].kind, g[0].title.as_str()),
            (AlbumKind::Single, "1"),
            "title falls back to the file name"
        );
    }

    #[test]
    fn a_release_type_of_single_makes_a_group_with_b_sides_a_single() {
        let mut metas: Vec<TrackMeta> = [t("/m/s/1.flac", "Song", &["X"], 1), t("/m/s/2.flac", "Song", &["X"], 2)]
            .iter()
            .map(meta)
            .collect();
        for m in &mut metas {
            m.raw_tags.insert("RELEASETYPE".into(), vec!["Single".into()]);
        }
        let paths = [PathBuf::from("/m/s/1.flac"), PathBuf::from("/m/s/2.flac")];
        let inputs: Vec<GroupInput> = (0..2)
            .map(|i| GroupInput {
                track_id: i as i64,
                path: &paths[i],
                meta: &metas[i],
            })
            .collect();
        let g = group_albums(&inputs, &GroupingOptions::default());
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].kind, g[0].track_ids.len()), (AlbumKind::Single, 2));
        // Only when every track says so.
        metas[1].raw_tags.clear();
        let inputs: Vec<GroupInput> = (0..2)
            .map(|i| GroupInput {
                track_id: i as i64,
                path: &paths[i],
                meta: &metas[i],
            })
            .collect();
        assert_eq!(
            group_albums(&inputs, &GroupingOptions::default())[0].kind,
            AlbumKind::Album
        );
    }

    #[test]
    fn a_custom_signature_splits_releases_that_differ_in_an_extra_field() {
        let mut metas: Vec<TrackMeta> = [
            t("/m/a/1.flac", "Album", &["X"], 1),
            t("/m/b/1.flac", "Album", &["X"], 1),
        ]
        .iter()
        .map(meta)
        .collect();
        metas[0].raw_tags.insert("TDRC".into(), vec!["1999".into()]);
        metas[1].raw_tags.insert("TDRC".into(), vec!["2010".into()]);
        let paths = [PathBuf::from("/m/a/1.flac"), PathBuf::from("/m/b/1.flac")];
        let inputs: Vec<GroupInput> = (0..2)
            .map(|i| GroupInput {
                track_id: i as i64,
                path: &paths[i],
                meta: &metas[i],
            })
            .collect();
        // The default signature merges them (the same title and artist, no collision) ...
        // ... but they are in different folders with the same track number: that is a collision split,
        // so use the same folder to isolate the signature.
        let paths2 = [PathBuf::from("/m/a/1.flac"), PathBuf::from("/m/a/2.flac")];
        let inputs2: Vec<GroupInput> = (0..2)
            .map(|i| GroupInput {
                track_id: i as i64,
                path: &paths2[i],
                meta: &metas[i],
            })
            .collect();
        assert_eq!(group_albums(&inputs2, &GroupingOptions::default()).len(), 1);
        let opts = GroupingOptions {
            extra_signature: vec![vec!["TDRC".into()]],
            ..Default::default()
        };
        assert_eq!(group_albums(&inputs2, &opts).len(), 2);
        let _ = inputs;
    }
}
