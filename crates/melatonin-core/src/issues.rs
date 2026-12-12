//! Tag problems of an album, found from its tracks' tags (docs/TAGGING_PLAN.md T4.4, TAGGING_SPEC
//! §6). Pure and read-only: it only describes what is wrong, in plain language. The Albums tab
//! shows the result as a badge, and the editor offers to fix it.
//!
//! STATUS: done with the built-in field set. Profile-defined fields (T4.1/T4.2) are not read yet.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::grouping::{AlbumGroup, AlbumKind};
use crate::model::TrackMeta;
use crate::text::fold;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    /// Tracks of the group have no album tag, or no album artist while others have one.
    MissingAlbumIdentifier,
    /// The album title is spelled differently between tracks (year, genre, artist and cover may differ).
    InconsistentAlbumField,
    MissingArtist,
    MissingNumbers,
    DuplicateNumbers,
    NumberGaps,
    DiscTotalMismatch,
    /// Explains why a track became a single: its folder holds tracks of different albums (D9).
    ConflictingAlbumTagsInFolder,
}

impl IssueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingAlbumIdentifier => "missing_album_identifier",
            Self::InconsistentAlbumField => "inconsistent_album_field",
            Self::MissingArtist => "missing_artist",
            Self::MissingNumbers => "missing_numbers",
            Self::DuplicateNumbers => "duplicate_numbers",
            Self::NumberGaps => "number_gaps",
            Self::DiscTotalMismatch => "disc_total_mismatch",
            Self::ConflictingAlbumTagsInFolder => "conflicting_album_tags_in_folder",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::MissingAlbumIdentifier,
            Self::InconsistentAlbumField,
            Self::MissingArtist,
            Self::MissingNumbers,
            Self::DuplicateNumbers,
            Self::NumberGaps,
            Self::DiscTotalMismatch,
            Self::ConflictingAlbumTagsInFolder,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumIssue {
    pub kind: IssueKind,
    /// Plain language, ready to show.
    pub detail: String,
}

fn issue(kind: IssueKind, detail: String) -> AlbumIssue {
    AlbumIssue { kind, detail }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// A list of at most five items, then "and N more".
fn list<T: std::fmt::Display>(items: &[T]) -> String {
    let shown: Vec<String> = items.iter().take(5).map(ToString::to_string).collect();
    let rest = items.len().saturating_sub(5);
    if rest > 0 {
        format!("{} and {rest} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// The issues of one album. `tracks` are the group's tracks' tags.
pub fn detect(group: &AlbumGroup, tracks: &[&TrackMeta]) -> Vec<AlbumIssue> {
    let mut out = Vec::new();
    if tracks.is_empty() {
        return out;
    }
    // --- artists (every kind of group) ---
    let no_artist = tracks
        .iter()
        .filter(|m| m.artists.is_empty() && m.album_artists.is_empty())
        .count();
    if no_artist > 0 {
        out.push(issue(
            IssueKind::MissingArtist,
            format!("{} no artist.", plural(no_artist, "track has", "tracks have")),
        ));
    }
    if group.kind == AlbumKind::Single {
        return out;
    }

    // --- album identifier ---
    let no_album = tracks
        .iter()
        .filter(|m| m.album.as_deref().is_none_or(|a| a.trim().is_empty()))
        .count();
    if no_album > 0 {
        out.push(issue(
            IssueKind::MissingAlbumIdentifier,
            format!("{} no album title.", plural(no_album, "track has", "tracks have")),
        ));
    }
    let with_aa = tracks.iter().filter(|m| !m.album_artists.is_empty()).count();
    if with_aa > 0 && with_aa < tracks.len() {
        out.push(issue(
            IssueKind::MissingAlbumIdentifier,
            format!(
                "{} no album artist, although the others do.",
                plural(tracks.len() - with_aa, "track has", "tracks have")
            ),
        ));
    }

    // --- album-level fields that should agree ---
    let mut differing = |name: &str, values: Vec<String>| {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for v in values {
            *counts.entry(v).or_default() += 1;
        }
        if counts.len() > 1 {
            let parts: Vec<String> = counts
                .iter()
                .map(|(v, n)| format!("\"{v}\" ({})", plural(*n, "track", "tracks")))
                .collect();
            out.push(issue(
                IssueKind::InconsistentAlbumField,
                format!("{name} differs: {}.", parts.join(", ")),
            ));
        }
    };
    // The grouping ignores case, so spelling differences are the ones to report. Year, genre, artist and
    // cover may differ between tracks of one album (singles released at other times), so they are NOT issues.
    differing(
        "The album title",
        tracks
            .iter()
            .filter_map(|m| m.album.as_deref())
            .map(|a| a.trim().to_owned())
            .collect(),
    );

    // --- numbering, per disc ---
    let missing = tracks.iter().filter(|m| m.track_number.is_none()).count();
    if missing > 0 {
        out.push(issue(
            IssueKind::MissingNumbers,
            format!("{} no track number.", plural(missing, "track has", "tracks have")),
        ));
    }
    let mut discs: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for m in tracks {
        if let Some(n) = m.track_number {
            discs.entry(m.disc_number.unwrap_or(1)).or_default().push(n);
        }
    }
    let many_discs = discs.len() > 1;
    for (disc, numbers) in &discs {
        let where_ = if many_discs {
            format!(" on disc {disc}")
        } else {
            String::new()
        };
        let mut seen = BTreeSet::new();
        let dupes: Vec<u32> = numbers
            .iter()
            .copied()
            .filter(|n| !seen.insert(*n))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        for d in &dupes {
            let times = numbers.iter().filter(|n| *n == d).count();
            out.push(issue(
                IssueKind::DuplicateNumbers,
                format!("{} are numbered {d}{where_}.", plural(times, "track", "tracks")),
            ));
        }
        let unique: Vec<u32> = seen.into_iter().collect();
        if let Some(&max) = unique.last() {
            // A disc that starts above 1 is a gap too, but only count it when it is small.
            let gaps: Vec<u32> = (1..max).filter(|n| !unique.contains(n)).collect();
            if !gaps.is_empty() && max <= 999 {
                out.push(issue(
                    IssueKind::NumberGaps,
                    format!("No track {}{where_}.", list(&gaps)),
                ));
            }
        }
    }

    // --- disc totals ---
    let actual_discs = tracks
        .iter()
        .map(|m| m.disc_number.unwrap_or(1))
        .collect::<BTreeSet<_>>()
        .len() as u32;
    let totals: BTreeSet<u32> = tracks.iter().filter_map(|m| m.disc_total).filter(|t| *t > 0).collect();
    if totals.len() > 1 {
        out.push(issue(
            IssueKind::DiscTotalMismatch,
            format!(
                "The tracks disagree on the number of discs ({}).",
                list(&totals.iter().collect::<Vec<_>>())
            ),
        ));
    } else if let Some(&t) = totals.iter().next()
        && t != actual_discs
        && actual_discs > 0
    {
        out.push(issue(
            IssueKind::DiscTotalMismatch,
            format!(
                "Tagged as {} but {} found.",
                plural(t as usize, "disc", "discs"),
                plural(actual_discs as usize, "disc", "discs")
            ),
        ));
    }
    let _ = fold; // titles are compared exactly on purpose (spelling is the problem)
    out
}

/// What an album card's badge shows (docs/TAGGING_PLAN.md T4.6, decision D12): tag issues and
/// audio-integrity problems share one warning badge, and its popover lists both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeState {
    None,
    Warning { tag_issues: usize, integrity_problems: u32 },
}

/// `integrity` counts failed and unreadable tracks; tracks that were never checked are not a problem.
pub fn album_badge_state(issues: &[AlbumIssue], integrity: &crate::verify_model::AlbumIntegrity) -> BadgeState {
    // Folder-conflict notes explain a single; they are information, not a problem to fix.
    let tag_issues = issues
        .iter()
        .filter(|i| i.kind != IssueKind::ConflictingAlbumTagsInFolder)
        .count();
    let integrity_problems = integrity.failed + integrity.unreadable;
    if tag_issues == 0 && integrity_problems == 0 {
        BadgeState::None
    } else {
        BadgeState::Warning {
            tag_issues,
            integrity_problems,
        }
    }
}

/// For a track that became a single because its folder holds tracks of several albums (D9).
pub fn folder_conflict(albums: &[String]) -> AlbumIssue {
    issue(
        IssueKind::ConflictingAlbumTagsInFolder,
        format!(
            "This track has no album tag and its folder holds several albums ({}), so it is shown as a single.",
            list(albums)
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn group(kind: AlbumKind) -> AlbumGroup {
        AlbumGroup {
            id: crate::model::AlbumId("a".into()),
            key: String::new(),
            title: "A".into(),
            artists: vec!["X".into()],
            year: None,
            directory: PathBuf::from("/m/a"),
            is_compilation: false,
            from_folder: false,
            track_ids: vec![],
            disc_count: 1,
            kind,
        }
    }

    fn m(n: Option<u32>) -> TrackMeta {
        TrackMeta {
            title: Some("t".into()),
            artists: vec!["X".into()],
            album: Some("A".into()),
            album_artists: vec!["X".into()],
            track_number: n,
            ..Default::default()
        }
    }

    fn kinds(metas: &[TrackMeta]) -> Vec<IssueKind> {
        let refs: Vec<&TrackMeta> = metas.iter().collect();
        detect(&group(AlbumKind::Album), &refs)
            .into_iter()
            .map(|i| i.kind)
            .collect()
    }

    #[test]
    fn a_clean_album_has_no_issues() {
        assert!(kinds(&[m(Some(1)), m(Some(2)), m(Some(3))]).is_empty());
    }

    #[test]
    fn numbering_problems() {
        assert_eq!(kinds(&[m(Some(1)), m(None)]), [IssueKind::MissingNumbers]);
        assert_eq!(kinds(&[m(Some(1)), m(Some(1))]), [IssueKind::DuplicateNumbers]);
        let metas = [m(Some(1)), m(Some(2)), m(Some(5))];
        let refs: Vec<&TrackMeta> = metas.iter().collect();
        let found = detect(&group(AlbumKind::Album), &refs);
        assert_eq!(found[0].kind, IssueKind::NumberGaps);
        assert_eq!(found[0].detail, "No track 3, 4.");
    }

    #[test]
    fn numbers_are_checked_per_disc() {
        let mut a = m(Some(1));
        a.disc_number = Some(1);
        let mut b = m(Some(1));
        b.disc_number = Some(2);
        assert!(kinds(&[a, b]).is_empty(), "track 1 on two discs is fine");
    }

    #[test]
    fn differing_fields_and_missing_album_artist() {
        let mut b = m(Some(2));
        b.album = Some("a".into());
        let mut c = m(Some(3));
        c.album_artists.clear();
        let k = kinds(&[m(Some(1)), b, c]);
        assert!(k.contains(&IssueKind::InconsistentAlbumField));
        assert!(k.contains(&IssueKind::MissingAlbumIdentifier));
    }

    #[test]
    fn year_and_genre_may_differ_within_an_album() {
        let mut b = m(Some(2));
        b.year = Some(1999);
        b.genres = vec!["Jazz".into()];
        let k = kinds(&[m(Some(1)), b]);
        assert!(!k.contains(&IssueKind::InconsistentAlbumField));
    }

    #[test]
    fn missing_artist_and_disc_totals() {
        let mut a = m(Some(1));
        a.artists.clear();
        a.album_artists.clear();
        let mut b = m(Some(2));
        b.disc_total = Some(2);
        let k = kinds(&[a, b]);
        assert!(k.contains(&IssueKind::MissingArtist));
        assert!(k.contains(&IssueKind::DiscTotalMismatch));
    }

    #[test]
    fn singles_are_only_checked_for_an_artist() {
        let mut x = m(None);
        x.album = None;
        let refs = [&x];
        assert!(detect(&group(AlbumKind::Single), &refs).is_empty());
    }

    #[test]
    fn the_badge_combines_tag_issues_and_integrity() {
        use crate::verify_model::AlbumIntegrity;
        let none = AlbumIntegrity::default();
        assert_eq!(album_badge_state(&[], &none), BadgeState::None);
        let note = folder_conflict(&["A".into(), "B".into()]);
        assert_eq!(
            album_badge_state(&[note], &none),
            BadgeState::None,
            "an explanation is not a problem"
        );
        let bad = AlbumIntegrity {
            failed: 1,
            unreadable: 1,
            not_checked: 5,
            ..Default::default()
        };
        let i = issue(IssueKind::NumberGaps, "x".into());
        assert_eq!(
            album_badge_state(&[i], &bad),
            BadgeState::Warning {
                tag_issues: 1,
                integrity_problems: 2
            }
        );
    }

    #[test]
    fn kinds_round_trip_through_their_storage_names() {
        for k in [IssueKind::NumberGaps, IssueKind::ConflictingAlbumTagsInFolder] {
            assert_eq!(IssueKind::parse(k.as_str()), Some(k));
        }
        assert!(
            folder_conflict(&["A".into(), "B".into()])
                .detail
                .contains("several albums")
        );
    }
}
