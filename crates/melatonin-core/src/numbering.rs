//! Track and disc numbering for the tag editor (docs/TAGGING_PLAN.md T5.4, TAGGING_SPEC §5).
//!
//! `renumber` takes the display order (with each track's disc) and the profile's numbering rules and
//! gives the text to store. Manual numbers (`overrides`) stay as the user set them and the other
//! tracks of the disc are numbered around them.
//!
//! STATUS: done and tested.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::profile::{NumberingLayout, NumberingProfile};
use crate::tagmodel::TagKind;

/// A track's place in the order: its file and the disc it is on (1-based).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub path: PathBuf,
    pub disc: u32,
}

/// The editor's list: tracks grouped into discs, in order. Reordering this list is how the user
/// renumbers; [`DiscLayout::slots`] feeds [`renumber`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscLayout {
    pub discs: Vec<Vec<PathBuf>>,
}

impl DiscLayout {
    /// Group `(path, disc, track)` by disc number, each disc sorted by track number (stable, so files
    /// with equal or missing numbers keep their given order).
    pub fn from_files(files: &[(PathBuf, u32, u32)]) -> Self {
        let mut nums: Vec<u32> = files.iter().map(|f| f.1).collect();
        nums.sort_unstable();
        nums.dedup();
        let discs = nums
            .iter()
            .map(|d| {
                let mut v: Vec<&(PathBuf, u32, u32)> = files.iter().filter(|f| f.1 == *d).collect();
                v.sort_by_key(|f| f.2);
                v.into_iter().map(|f| f.0.clone()).collect()
            })
            .collect();
        Self { discs }
    }

    /// `(disc index, position)` of a file.
    pub fn locate(&self, path: &std::path::Path) -> Option<(usize, usize)> {
        self.discs
            .iter()
            .enumerate()
            .find_map(|(d, v)| v.iter().position(|p| p == path).map(|i| (d, i)))
    }

    /// Every file, in order.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.discs.iter().flatten().cloned().collect()
    }

    /// Move one step up (`-1`) or down (`1`). At the edge of a disc the file goes to the end of the
    /// previous disc or the start of the next one. Returns false when it cannot move.
    pub fn move_by(&mut self, path: &std::path::Path, delta: isize) -> bool {
        let Some((d, i)) = self.locate(path) else { return false };
        let j = i as isize + delta;
        if (0..self.discs[d].len() as isize).contains(&j) {
            self.discs[d].swap(i, j as usize);
            return true;
        }
        let target = d as isize + delta;
        if !(0..self.discs.len() as isize).contains(&target) {
            return false;
        }
        let p = self.discs[d].remove(i);
        let t = target as usize;
        if delta < 0 {
            self.discs[t].push(p);
        } else {
            self.discs[t].insert(0, p);
        }
        true
    }

    /// Put a file at `pos` of disc `disc` (a position counted after the file has left its old place).
    pub fn move_to(&mut self, path: &std::path::Path, disc: usize, pos: usize) -> bool {
        let Some((d, i)) = self.locate(path) else { return false };
        if disc >= self.discs.len() {
            return false;
        }
        let p = self.discs[d].remove(i);
        let at = pos.min(self.discs[disc].len());
        self.discs[disc].insert(at, p);
        true
    }

    /// Put `path` just before `before` (a drop on a row). Returns false if either is unknown or they are the same.
    pub fn move_before(&mut self, path: &std::path::Path, before: &std::path::Path) -> bool {
        if path == before {
            return false;
        }
        let (Some((d, i)), Some((td, ti))) = (self.locate(path), self.locate(before)) else {
            return false;
        };
        let pos = if d == td && i < ti { ti - 1 } else { ti };
        self.move_to(path, td, pos)
    }

    /// Put `path` just after `after` (a drop on the lower half of a row). Returns false if either is unknown or
    /// they are the same.
    pub fn move_after(&mut self, path: &std::path::Path, after: &std::path::Path) -> bool {
        if path == after {
            return false;
        }
        let (Some((d, i)), Some((td, ti))) = (self.locate(path), self.locate(after)) else {
            return false;
        };
        let pos = if d == td && i < ti { ti } else { ti + 1 };
        self.move_to(path, td, pos)
    }

    pub fn add_disc(&mut self) {
        self.discs.push(Vec::new());
    }

    /// Drop discs with no tracks. Returns how many.
    pub fn remove_empty(&mut self) -> usize {
        let before = self.discs.len();
        self.discs.retain(|d| !d.is_empty());
        before - self.discs.len()
    }

    /// The order for [`renumber`]. Empty discs do not count, so disc numbers have no gaps.
    pub fn slots(&self) -> Vec<Slot> {
        self.discs
            .iter()
            .filter(|d| !d.is_empty())
            .enumerate()
            .flat_map(|(n, d)| {
                d.iter().map(move |p| Slot {
                    path: p.clone(),
                    disc: n as u32 + 1,
                })
            })
            .collect()
    }
}

/// What to store for one track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberValues {
    /// The track-number field's text, e.g. `"03"`, `"3/12"` or, combined, `"2-03"`.
    pub track: String,
    /// The disc-number field's text. `None` with the combined layout (the disc is inside `track`).
    pub disc: Option<String>,
    /// The track number itself, for showing "was 5, now 3".
    pub number: u32,
}

fn pad(n: u32, digits: u32) -> String {
    format!("{n:0>width$}", width = digits as usize)
}

pub fn renumber(
    order: &[Slot],
    rules: &NumberingProfile,
    overrides: &BTreeMap<PathBuf, u32>,
) -> BTreeMap<PathBuf, NumberValues> {
    let discs: BTreeSet<u32> = order.iter().map(|s| s.disc).collect();
    let disc_total = discs.len() as u32;
    let mut out = BTreeMap::new();
    let mut continued = 0u32;
    for &d in &discs {
        let members: Vec<&Slot> = order.iter().filter(|s| s.disc == d).collect();
        let fixed: BTreeSet<u32> = members.iter().filter_map(|s| overrides.get(&s.path).copied()).collect();
        let total = if rules.restart_each_disc {
            members.len() as u32
        } else {
            order.len() as u32
        };
        let mut next = if rules.restart_each_disc { 0 } else { continued };
        for s in &members {
            let n = overrides.get(&s.path).copied().unwrap_or_else(|| {
                loop {
                    next += 1;
                    if !fixed.contains(&next) {
                        break next;
                    }
                }
            });
            let track_text = pad(n, rules.track_digits);
            let disc_text = pad(d, rules.disc_digits);
            let values = match rules.layout {
                NumberingLayout::Combined => NumberValues {
                    track: rules
                        .combined_format
                        .replace("{disc}", &disc_text)
                        .replace("{track}", &track_text),
                    disc: None,
                    number: n,
                },
                NumberingLayout::Separate => NumberValues {
                    track: if rules.include_track_total {
                        format!("{track_text}/{total}")
                    } else {
                        track_text
                    },
                    disc: Some(if rules.include_disc_total {
                        format!("{disc_text}/{disc_total}")
                    } else {
                        disc_text
                    }),
                    number: n,
                },
            };
            out.insert(s.path.clone(), values);
        }
        continued += members.len() as u32;
    }
    out
}

/// What a tag kind can store of `values`: MP4 holds numbers only (`trkn`/`disk`), so padding goes and a
/// combined value is split into disc and track again. Returns the (track, disc) text and a warning
/// for the preview when something could not be kept.
pub fn for_kind(
    kind: TagKind,
    values: &NumberValues,
    rules: &NumberingProfile,
    disc: u32,
) -> (String, Option<String>, Option<String>) {
    if kind != TagKind::Mp4 {
        return (values.track.clone(), values.disc.clone(), None);
    }
    let total_part = values
        .track
        .split_once('/')
        .map(|(_, t)| format!("/{t}"))
        .unwrap_or_default();
    let disc_total_part = values
        .disc
        .as_deref()
        .and_then(|d| d.split_once('/'))
        .map(|(_, t)| format!("/{t}"))
        .unwrap_or_default();
    let warn = (rules.layout == NumberingLayout::Combined).then(|| {
        format!(
            "MP4 can't store '{}'; disc and track are stored separately.",
            values.track
        )
    });
    (
        format!("{}{total_part}", values.number),
        Some(format!("{disc}{disc_total_part}")),
        warn,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn dropping_below_a_row_puts_the_track_after_it() {
        let p = |n: &str| PathBuf::from(n);
        let mut l = DiscLayout {
            discs: vec![vec![p("a"), p("b"), p("c")], vec![p("d")]],
        };
        // From above to below: "a" after "b".
        assert!(l.move_after(&p("a"), &p("b")));
        assert_eq!(l.discs[0], vec![p("b"), p("a"), p("c")]);
        // From below to above: "c" after "b".
        assert!(l.move_after(&p("c"), &p("b")));
        assert_eq!(l.discs[0], vec![p("b"), p("c"), p("a")]);
        // To the end of the last disc, and across discs.
        assert!(l.move_after(&p("b"), &p("d")));
        assert_eq!(l.discs[1], vec![p("d"), p("b")]);
        // Onto itself, or an unknown file: nothing.
        assert!(!l.move_after(&p("a"), &p("a")));
        assert!(!l.move_after(&p("zzz"), &p("a")));
    }

    use super::*;
    use std::path::Path;

    fn slots(spec: &[(&str, u32)]) -> Vec<Slot> {
        spec.iter()
            .map(|(p, d)| Slot {
                path: (*p).into(),
                disc: *d,
            })
            .collect()
    }
    fn t(m: &BTreeMap<PathBuf, NumberValues>, p: &str) -> String {
        m[&PathBuf::from(p)].track.clone()
    }

    #[test]
    fn a_layout_groups_by_disc_and_track_number() {
        let f = |p: &str, d, t| (PathBuf::from(p), d, t);
        let l = DiscLayout::from_files(&[f("c", 2, 1), f("b", 1, 2), f("a", 1, 1), f("d", 2, 2)]);
        assert_eq!(
            l.discs,
            vec![vec![PathBuf::from("a"), "b".into()], vec!["c".into(), "d".into()]]
        );
        assert_eq!(l.locate(std::path::Path::new("c")), Some((1, 0)));
    }

    #[test]
    fn moving_across_a_disc_edge_changes_the_disc() {
        let mut l = DiscLayout {
            discs: vec![vec!["a".into(), "b".into()], vec!["c".into()]],
        };
        assert!(l.move_by(std::path::Path::new("b"), 1), "down from the end of disc 1");
        assert_eq!(l.discs, vec![vec![PathBuf::from("a")], vec!["b".into(), "c".into()]]);
        assert!(l.move_by(std::path::Path::new("b"), -1), "and back up");
        assert_eq!(l.discs[0], ["a", "b"].map(PathBuf::from));
        assert!(
            !l.move_by(std::path::Path::new("a"), -1),
            "nothing above the first track"
        );
        assert!(!l.move_by(std::path::Path::new("c"), 1), "nothing below the last");
        assert!(l.move_by(std::path::Path::new("a"), 1) && l.discs[0][0] == Path::new("b"));
    }

    #[test]
    fn dropping_a_track_on_another_disc_and_empty_discs() {
        let mut l = DiscLayout {
            discs: vec![vec!["a".into(), "b".into()]],
        };
        l.add_disc();
        assert!(l.move_to(std::path::Path::new("a"), 1, 0));
        let slots = l.slots();
        assert_eq!((slots[0].path.clone(), slots[0].disc), (PathBuf::from("b"), 1));
        assert_eq!((slots[1].path.clone(), slots[1].disc), (PathBuf::from("a"), 2));
        l.move_to(std::path::Path::new("b"), 1, 9);
        assert_eq!(l.discs[0].len(), 0);
        assert_eq!(
            l.slots().iter().map(|s| s.disc).collect::<Vec<_>>(),
            [1, 1],
            "an empty disc leaves no gap"
        );
        assert_eq!(l.remove_empty(), 1);
        assert_eq!(l.discs.len(), 1);
    }

    #[test]
    fn dropping_before_a_row_lands_right_before_it() {
        let p = std::path::Path::new;
        let mut l = DiscLayout {
            discs: vec![vec!["a".into(), "b".into(), "c".into()], vec!["d".into()]],
        };
        assert!(l.move_before(p("a"), p("c")));
        assert_eq!(
            l.discs[0],
            ["b", "a", "c"].map(PathBuf::from),
            "a comes before c, after b"
        );
        assert!(l.move_before(p("c"), p("b")));
        assert_eq!(l.discs[0], ["c", "b", "a"].map(PathBuf::from));
        assert!(l.move_before(p("b"), p("d")));
        assert_eq!(l.discs[1], ["b", "d"].map(PathBuf::from));
        assert!(!l.move_before(p("b"), p("b")) && !l.move_before(p("zz"), p("b")));
    }

    #[test]
    fn reordering_renumbers_through_the_layout() {
        let mut l = DiscLayout {
            discs: vec![vec!["a".into(), "b".into(), "c".into()]],
        };
        l.move_by(std::path::Path::new("c"), -1);
        let m = renumber(&l.slots(), &NumberingProfile::default(), &BTreeMap::new());
        assert_eq!(
            (t(&m, "a"), t(&m, "c"), t(&m, "b")),
            ("01".into(), "02".into(), "03".into())
        );
    }

    #[test]
    fn one_disc_is_numbered_in_order_with_padding() {
        let m = renumber(
            &slots(&[("a", 1), ("b", 1), ("c", 1)]),
            &NumberingProfile::default(),
            &BTreeMap::new(),
        );
        assert_eq!(
            (t(&m, "a"), t(&m, "b"), t(&m, "c")),
            ("01".into(), "02".into(), "03".into())
        );
        assert_eq!(m[&PathBuf::from("a")].disc.as_deref(), Some("1"));
    }

    #[test]
    fn totals_are_added_when_asked() {
        let rules = NumberingProfile {
            include_track_total: true,
            include_disc_total: true,
            ..Default::default()
        };
        let m = renumber(&slots(&[("a", 1), ("b", 1), ("c", 2)]), &rules, &BTreeMap::new());
        assert_eq!(t(&m, "a"), "01/2");
        assert_eq!(t(&m, "c"), "01/1");
        assert_eq!(m[&PathBuf::from("c")].disc.as_deref(), Some("2/2"));
    }

    #[test]
    fn numbering_restarts_on_each_disc_or_continues() {
        let order = slots(&[("a", 1), ("b", 1), ("c", 2), ("d", 2)]);
        let m = renumber(&order, &NumberingProfile::default(), &BTreeMap::new());
        assert_eq!((t(&m, "c"), t(&m, "d")), ("01".into(), "02".into()));
        let rules = NumberingProfile {
            restart_each_disc: false,
            ..Default::default()
        };
        let m = renumber(&order, &rules, &BTreeMap::new());
        assert_eq!((t(&m, "c"), t(&m, "d")), ("03".into(), "04".into()));
    }

    #[test]
    fn the_combined_layout_puts_the_disc_in_the_track_field() {
        let rules = NumberingProfile {
            layout: NumberingLayout::Combined,
            ..Default::default()
        };
        let m = renumber(&slots(&[("a", 2)]), &rules, &BTreeMap::new());
        assert_eq!(t(&m, "a"), "2-01");
        assert_eq!(m[&PathBuf::from("a")].disc, None);
    }

    #[test]
    fn a_manual_number_stays_and_the_others_go_around_it() {
        let ov = BTreeMap::from([(PathBuf::from("b"), 1)]);
        let m = renumber(
            &slots(&[("a", 1), ("b", 1), ("c", 1)]),
            &NumberingProfile::default(),
            &ov,
        );
        assert_eq!(
            (t(&m, "a"), t(&m, "b"), t(&m, "c")),
            ("02".into(), "01".into(), "03".into())
        );
    }

    #[test]
    fn a_single_disc_with_no_tracks_is_empty() {
        assert!(renumber(&[], &NumberingProfile::default(), &BTreeMap::new()).is_empty());
    }

    #[test]
    fn mp4_stores_numbers_not_text_and_says_so_for_the_combined_layout() {
        let rules = NumberingProfile {
            layout: NumberingLayout::Combined,
            ..Default::default()
        };
        let m = renumber(&slots(&[("a", 2)]), &rules, &BTreeMap::new());
        let (track, disc, warn) = for_kind(TagKind::Mp4, &m[&PathBuf::from("a")], &rules, 2);
        assert_eq!((track.as_str(), disc.as_deref()), ("1", Some("2")));
        assert!(warn.unwrap().contains("2-01"));
        let sep = NumberingProfile::default();
        let m = renumber(&slots(&[("a", 1)]), &sep, &BTreeMap::new());
        let (track, _, warn) = for_kind(TagKind::Mp4, &m[&PathBuf::from("a")], &sep, 1);
        assert_eq!(track, "1");
        assert!(warn.is_none());
        let (track, _, _) = for_kind(TagKind::Vorbis, &m[&PathBuf::from("a")], &sep, 1);
        assert_eq!(track, "01");
    }
}
