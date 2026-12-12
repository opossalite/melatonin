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
    use super::*;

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
