//! Navigation history (plan 7.1). Pure logic, no GTK, so it is unit-tested.
//!
//! A browser-like list of visited [`Route`]s with a cursor. Each entry remembers the scroll
//! offset it was left at. Like Lollypop, only the views near the cursor stay alive as widgets
//! ([`Nav::is_alive`]); the rest are just `(route, scroll)` and are rebuilt when visited again,
//! so memory does not grow with browsing. The last [`MAX_ENTRIES`] entries are saved between
//! sessions; entries whose target no longer exists are dropped on restore.

use std::path::PathBuf;

use melatonin_core::model::AlbumId;
use serde::{Deserialize, Serialize};

pub const MAX_ENTRIES: usize = 50;
/// How many entries before the cursor keep a live widget (the cursor's own and one forward entry
/// are alive too).
pub const KEEP_BACK: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Route {
    Albums,
    Album(AlbumId),
    /// A folder of playlists (`None` = the top level).
    Playlists(Option<PathBuf>),
    Playlist(PathBuf),
    Queue,
    Search(String),
}

impl Route {
    /// Which sidebar row is highlighted (0 albums, 1 playlists, 2 queue): only while a tab's principal page is
    /// shown. Detail pages (an album, a playlist, a playlist folder) and search highlight nothing.
    pub fn sidebar_row(&self) -> Option<i32> {
        match self {
            Route::Albums => Some(0),
            Route::Playlists(None) => Some(1),
            Route::Queue => Some(2),
            Route::Album(_) | Route::Playlists(Some(_)) | Route::Playlist(_) | Route::Search(_) => None,
        }
    }

    /// The top-level page a sidebar row opens (the inverse of `sidebar_row`).
    pub fn sidebar_root(row: i32) -> Route {
        match row {
            1 => Route::Playlists(None),
            2 => Route::Queue,
            _ => Route::Albums,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub route: Route,
    /// Vertical scroll offset when the entry was left.
    pub scroll: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Nav {
    entries: Vec<Entry>,
    index: usize,
}

impl Default for Nav {
    fn default() -> Self {
        Self::new(Route::Albums)
    }
}

impl Nav {
    pub fn new(root: Route) -> Self {
        Nav {
            entries: vec![Entry {
                route: root,
                scroll: 0.0,
            }],
            index: 0,
        }
    }

    pub fn current(&self) -> &Entry {
        &self.entries[self.index]
    }
    #[cfg(test)]
    pub fn index(&self) -> usize {
        self.index
    }
    pub fn count(&self) -> usize {
        self.entries.len()
    }
    pub fn entry(&self, i: usize) -> Option<&Entry> {
        self.entries.get(i)
    }
    pub fn can_back(&self) -> bool {
        self.index > 0
    }
    pub fn can_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Does entry `i` keep its widget? (Cursor, the entry after it, and a few before.)
    pub fn is_alive(&self, i: usize) -> bool {
        i <= self.index + 1 && i + KEEP_BACK >= self.index
    }

    /// Remember where the current view is scrolled to.
    pub fn set_scroll(&mut self, scroll: f64) {
        self.entries[self.index].scroll = scroll;
    }

    /// Visit a new route. Visiting the current route again changes nothing (returns `false`).
    /// The forward history is discarded, as in a browser.
    pub fn push(&mut self, route: Route) -> bool {
        if self.current().route == route {
            return false;
        }
        self.entries.truncate(self.index + 1);
        self.entries.push(Entry { route, scroll: 0.0 });
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
        true
    }

    /// While typing in the search box the query changes on every keystroke: the search entry is
    /// updated in place instead of filling the history with one entry per letter.
    pub fn search(&mut self, query: &str) {
        if let Route::Search(q) = &mut self.entries[self.index].route {
            *q = query.to_string();
        } else {
            self.push(Route::Search(query.to_string()));
        }
    }

    /// Leave a search page (Escape or an emptied box): back to where the user came from, and the
    /// search entry is forgotten rather than left in the forward history.
    pub fn leave_search(&mut self) -> bool {
        if !matches!(self.current().route, Route::Search(_)) {
            return false;
        }
        if self.index == 0 {
            self.entries[0].route = Route::Albums;
            return true;
        }
        self.entries.remove(self.index);
        self.index -= 1;
        true
    }

    /// A playlist or folder was renamed or moved: follow it in every entry. Returns `true` if
    /// anything changed.
    pub fn rewrite_paths(&mut self, old: &std::path::Path, new: &std::path::Path) -> bool {
        let fix = |p: &PathBuf| -> Option<PathBuf> { p.strip_prefix(old).ok().map(|rest| new.join(rest)) };
        let mut changed = false;
        for e in &mut self.entries {
            let replacement = match &e.route {
                Route::Playlist(p) => fix(p).map(Route::Playlist),
                Route::Playlists(Some(p)) => fix(p).map(|p| Route::Playlists(Some(p))),
                _ => None,
            };
            if let Some(r) = replacement {
                e.route = r;
                changed = true;
            }
        }
        changed
    }

    pub fn back(&mut self) -> bool {
        if self.can_back() {
            self.index -= 1;
            return true;
        }
        false
    }
    pub fn forward(&mut self) -> bool {
        if self.can_forward() {
            self.index += 1;
            return true;
        }
        false
    }

    /// Restore saved history, dropping entries that no longer resolve (a deleted playlist, an
    /// album that was regrouped) and consecutive duplicates. The cursor lands on the nearest
    /// surviving entry; an empty result becomes the Albums page.
    pub fn restore(saved: Nav, resolves: impl Fn(&Route) -> bool) -> Nav {
        let mut entries: Vec<Entry> = Vec::new();
        let mut index = 0;
        for (i, e) in saved.entries.into_iter().enumerate() {
            if !resolves(&e.route) || entries.last().is_some_and(|l| l.route == e.route) {
                if i <= saved.index && !entries.is_empty() {
                    index = entries.len() - 1;
                }
                continue;
            }
            entries.push(e);
            if i <= saved.index {
                index = entries.len() - 1;
            }
        }
        if entries.is_empty() {
            return Nav::default();
        }
        // Search pages are not worth restoring.
        let index = index.min(entries.len() - 1);
        let mut nav = Nav { entries, index };
        if matches!(nav.current().route, Route::Search(_)) {
            nav.leave_search();
        }
        nav.entries.retain(|e| !matches!(e.route, Route::Search(_)));
        nav.index = nav.index.min(nav.entries.len().saturating_sub(1));
        if nav.entries.is_empty() {
            return Nav::default();
        }
        nav
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn album(n: &str) -> Route {
        Route::Album(AlbumId(n.into()))
    }

    #[test]
    fn sidebar_rows_round_trip_and_the_section_page_is_reachable_from_a_detail_page() {
        for r in 0..3 {
            assert_eq!(Route::sidebar_root(r).sidebar_row(), Some(r));
        }
        let mut n = Nav::default();
        n.push(album("x"));
        assert!(n.push(Route::sidebar_root(0)), "the Albums tab leaves an open album");
        assert_eq!(n.current().route, Route::Albums);
    }

    #[test]
    fn push_back_forward_and_truncation() {
        let mut n = Nav::default();
        assert!(!n.can_back() && !n.can_forward());
        assert!(n.push(album("a")));
        assert!(!n.push(album("a")), "same route twice is a no-op");
        n.push(album("b"));
        assert!(n.back() && n.back() && !n.back());
        assert_eq!(n.current().route, Route::Albums);
        assert!(n.forward());
        n.push(Route::Queue); // discards "b"
        assert_eq!(n.count(), 3);
        assert!(!n.can_forward());
        assert_eq!(n.entry(1).unwrap().route, album("a"));
    }

    #[test]
    fn scroll_is_kept_per_entry() {
        let mut n = Nav::default();
        n.set_scroll(120.0);
        n.push(album("a"));
        n.set_scroll(40.0);
        n.back();
        assert_eq!(n.current().scroll, 120.0);
        n.forward();
        assert_eq!(n.current().scroll, 40.0);
        n.push(album("b"));
        assert_eq!(n.current().scroll, 0.0, "a fresh entry starts at the top");
    }

    #[test]
    fn history_is_capped() {
        let mut n = Nav::default();
        for i in 0..(MAX_ENTRIES + 20) {
            n.push(album(&i.to_string()));
        }
        assert_eq!(n.count(), MAX_ENTRIES);
        assert_eq!(n.index(), MAX_ENTRIES - 1);
        assert_eq!(n.current().route, album(&(MAX_ENTRIES + 19).to_string()));
    }

    #[test]
    fn only_nearby_views_stay_alive() {
        let mut n = Nav::default();
        for i in 0..10 {
            n.push(album(&i.to_string()));
        }
        let alive: Vec<usize> = (0..n.count()).filter(|i| n.is_alive(*i)).collect();
        assert_eq!(alive, [7, 8, 9, 10]);
        n.back();
        n.back();
        let alive: Vec<usize> = (0..n.count()).filter(|i| n.is_alive(*i)).collect();
        assert_eq!(alive, [5, 6, 7, 8, 9]);
    }

    #[test]
    fn search_updates_in_place_and_leaving_forgets_it() {
        let mut n = Nav::default();
        n.push(album("a"));
        n.search("b");
        n.search("be");
        n.search("bea");
        assert_eq!(n.count(), 3, "one search entry, not one per letter");
        assert_eq!(n.current().route, Route::Search("bea".into()));
        assert!(n.leave_search());
        assert_eq!(n.current().route, album("a"));
        assert!(!n.can_forward(), "the search page is gone, not in the forward history");
        assert!(!n.leave_search());
    }

    #[test]
    fn restore_drops_dead_routes_and_keeps_the_cursor_sensible() {
        let mut n = Nav::default();
        n.push(album("gone"));
        n.push(album("kept"));
        n.push(Route::Playlist("/p/x.m3u8".into()));
        n.back(); // cursor on "kept"
        let json = serde_json::to_string(&n).unwrap();
        let saved: Nav = serde_json::from_str(&json).unwrap();
        let r = Nav::restore(saved, |r| *r != album("gone"));
        assert_eq!(r.count(), 3);
        assert_eq!(r.current().route, album("kept"));
        assert!(r.can_forward());

        // The cursor's own entry vanished: land on the one before it.
        let saved: Nav = serde_json::from_str(&json).unwrap();
        let r = Nav::restore(saved, |r| *r != album("kept"));
        assert_eq!(r.current().route, album("gone"));

        // Nothing resolves: start fresh.
        let saved: Nav = serde_json::from_str(&json).unwrap();
        let r = Nav::restore(saved, |_| false);
        assert_eq!(r, Nav::default());
    }

    #[test]
    fn restore_discards_search_pages_and_duplicates() {
        let mut n = Nav::default();
        n.push(album("a"));
        n.search("query");
        let r = Nav::restore(n, |_| true);
        assert_eq!(r.current().route, album("a"));
        assert!(r.entries.iter().all(|e| !matches!(e.route, Route::Search(_))));
    }

    #[test]
    fn renamed_playlists_and_folders_are_followed() {
        let mut n = Nav::default();
        n.push(Route::Playlists(Some("/m/Rock".into())));
        n.push(Route::Playlist("/m/Rock/Classic.m3u8".into()));
        n.push(Route::Playlist("/m/Other.m3u8".into()));
        assert!(n.rewrite_paths("/m/Rock".as_ref(), "/m/Metal".as_ref()));
        assert_eq!(n.entry(1).unwrap().route, Route::Playlists(Some("/m/Metal".into())));
        assert_eq!(
            n.entry(2).unwrap().route,
            Route::Playlist("/m/Metal/Classic.m3u8".into())
        );
        assert_eq!(
            n.entry(3).unwrap().route,
            Route::Playlist("/m/Other.m3u8".into()),
            "unrelated entries stay"
        );
        assert!(!n.rewrite_paths("/nope".as_ref(), "/x".as_ref()));
    }

    #[test]
    fn sidebar_rows() {
        assert_eq!(Route::Albums.sidebar_row(), Some(0));
        assert_eq!(
            album("x").sidebar_row(),
            None,
            "an open album does not highlight the Albums tab"
        );
        assert_eq!(Route::Playlist("/p/a.m3u".into()).sidebar_row(), None);
        assert_eq!(Route::Playlists(Some("/p".into())).sidebar_row(), None);
        assert_eq!(Route::Playlists(None).sidebar_row(), Some(1));
        assert_eq!(Route::Queue.sidebar_row(), Some(2));
        assert_eq!(Route::Search("x".into()).sidebar_row(), None);
    }
}
