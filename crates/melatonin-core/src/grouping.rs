//! Deterministic album grouping (spec §5). Documented in docs/ARCHITECTURE.md §"Album grouping".
//!
//! Pipeline (each step is deterministic and order-independent):
//!
//! 0. **Manual overrides.** Tracks assigned to a manual group (a user split or merge)
//!    bypass everything and are grouped by that group id.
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
//! Year differences NEVER split an album (singles released earlier keep their year).
//! Editions with distinct titles ("Album (Deluxe)") are naturally separate (step 4).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::model::{AlbumId, TrackId, TrackMeta};
use crate::text::{fold, primary_artist};

pub const UNKNOWN_ARTIST: &str = "Unknown Artist";

#[derive(Debug, Clone)]
pub struct GroupInput<'a> {
    pub track_id: TrackId,
    pub path: &'a Path,
    pub meta: &'a TrackMeta,
    /// Manual group assignment from `album_assignments`, if any.
    pub manual_group: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct GroupingOptions {
    pub compilation_artist: String,
}

impl Default for GroupingOptions {
    fn default() -> Self {
        Self {
            compilation_artist: "Various Artists".into(),
        }
    }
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
            }
        })
        .collect();

    // --- step 3: artists, resolved per (dir, title) bucket ---
    let mut buckets: BTreeMap<(PathBuf, Option<String>), Vec<usize>> = BTreeMap::new();
    for (i, p) in prepared.iter().enumerate() {
        buckets.entry((p.dir.clone(), p.title_key.clone())).or_default().push(i);
    }
    for idxs in buckets.values() {
        resolve_bucket_artists(&mut prepared, idxs, opts, &comp_key);
    }

    // --- step 0 + 4: candidates ---
    let mut candidates: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, p) in prepared.iter().enumerate() {
        let key = if let Some(g) = p.input.manual_group {
            format!("m:{g}")
        } else {
            match &p.title_key {
                Some(t) => format!("t:{t}\u{1e}a:{}", p.artist_key),
                None => format!("dir:{}", p.dir.to_string_lossy()),
            }
        };
        candidates.entry(key).or_default().push(i);
    }

    let mut out = Vec::new();
    for (key, members) in candidates {
        let manual_or_folder = key.starts_with("m:") || key.starts_with("dir:");
        let partitions: Vec<(String, Vec<usize>)> = if manual_or_folder {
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

fn build_group(prepared: &[Prepared<'_>], key: String, members: &[usize], opts: &GroupingOptions) -> AlbumGroup {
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
    let year = mode_by(members.iter().filter_map(|&i| prepared[i].input.meta.year));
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
        manual: Option<&'static str>,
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
            .map(|(i, t)| GroupInput {
                track_id: i as i64,
                path: &paths[i],
                meta: &metas[i],
                manual_group: t.manual,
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
    fn manual_groups_override_everything() {
        let g = run(&[
            T {
                manual: Some("g1"),
                ..t("/m/a/1.flac", "X", &["A"], 1)
            },
            T {
                manual: Some("g1"),
                ..t("/m/b/1.flac", "Y", &["B"], 1)
            },
            t("/m/a/2.flac", "X", &["A"], 2),
        ]);
        assert_eq!(g.len(), 2);
        assert!(g.iter().any(|a| a.track_ids == vec![0, 1]));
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
}
