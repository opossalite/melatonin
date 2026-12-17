//! What every view needs, passed around as one cheap-to-clone value: the service handle, the
//! texture cache, a read-only DB connection (small queries only), a tiny event bus, and the
//! navigation function.

use std::cell::RefCell;
use std::rc::Rc;

use melatonin_core::queue::QueueEntry;
use melatonin_playlists::PlaylistNode;
use melatonin_service::{Event, ServiceHandle};
use melatonin_storage::Db;

use super::Shared;
use super::artwork::ArtworkCache;
use super::nav::Route;
use super::search::SearchModel;

/// Returns `false` to unsubscribe (its widget is gone).
type Subscriber = Box<dyn FnMut(&Event) -> bool>;
type Navigator = Rc<dyn Fn(Route)>;
type ConfigWriter = Rc<dyn Fn(&[&str], toml_edit::Item)>;
type Toaster = Rc<dyn Fn(&str)>;

#[derive(Clone)]
pub struct Ctx {
    pub handle: ServiceHandle,
    pub art: ArtworkCache,
    pub state: Shared,
    /// For queries on the UI thread (lists, one album's tracks). Never write through it.
    pub db: Rc<Db>,
    /// File of the track playing right now (for highlighting rows).
    pub now_playing: Rc<RefCell<Option<std::path::PathBuf>>>,
    /// Whether that track is playing, paused or stopped.
    pub play_state: Rc<std::cell::Cell<melatonin_audio::PlayState>>,
    /// The play queue as last announced, and the index of the current entry.
    pub queue: Rc<RefCell<(Vec<QueueEntry>, Option<usize>)>>,
    /// The playlist tree (managed + external roots) as last announced.
    pub tree: Rc<RefCell<Vec<PlaylistNode>>>,
    /// Search index, rebuilt in the background when something it covers changes.
    pub search: SearchModel,
    subscribers: Rc<RefCell<Vec<Subscriber>>>,
    /// Writes one setting to the overrides file and reloads (set by the window).
    config_writer: Rc<RefCell<Option<ConfigWriter>>>,
    toaster: Rc<RefCell<Option<Toaster>>>,
    navigate: Rc<RefCell<Option<Navigator>>>,
}

impl Ctx {
    /// Title and artists of a file for display: from the library, else the file name.
    pub fn track_text(&self, path: &std::path::Path) -> (String, String) {
        match self.db.track_by_path(path).ok().flatten() {
            Some(t) => (t.display_title(), t.meta.artists.join(&self.artist_separator())),
            None => (melatonin_core::model::file_stem_lossy(path), String::new()),
        }
    }

    pub fn new(handle: ServiceHandle, state: Shared, db: Db) -> Self {
        Ctx {
            art: ArtworkCache::new(handle.artwork().clone()),
            handle,
            state,
            db: Rc::new(db),
            now_playing: Rc::default(),
            play_state: Rc::new(std::cell::Cell::new(melatonin_audio::PlayState::Stopped)),
            queue: Rc::default(),
            tree: Rc::default(),
            search: SearchModel::default(),
            subscribers: Rc::default(),
            config_writer: Rc::default(),
            toaster: Rc::default(),
            navigate: Rc::default(),
        }
    }

    /// Observe service events for as long as `f` returns `true`.
    pub fn subscribe(&self, f: impl FnMut(&Event) -> bool + 'static) {
        self.subscribers.borrow_mut().push(Box::new(f));
    }

    /// Deliver an event to the cache and every live view.
    pub fn dispatch(&self, ev: &Event) {
        self.art.on_event(ev);
        match ev {
            Event::Player(snap) => {
                *self.now_playing.borrow_mut() = snap.current.as_ref().map(|e| e.path.clone());
                self.play_state.set(snap.state);
            }
            Event::Queue { entries, current } => *self.queue.borrow_mut() = (entries.clone(), *current),
            Event::PlaylistsTree(tree) => {
                *self.tree.borrow_mut() = tree.clone();
                self.search.mark_stale();
            }
            Event::LibraryChanged => self.search.mark_stale(),
            _ => {}
        }
        // Subscribers may subscribe more (a view building a view): work on a snapshot.
        let mut current = std::mem::take(&mut *self.subscribers.borrow_mut());
        current.retain_mut(|f| f(ev));
        let mut subs = self.subscribers.borrow_mut();
        current.append(&mut subs);
        *subs = current;
    }

    /// Let views change a setting (installed by the window once the reloader exists).
    pub fn set_config_writer(&self, f: impl Fn(&[&str], toml_edit::Item) + 'static) {
        *self.config_writer.borrow_mut() = Some(Rc::new(f));
    }

    /// Where messages for the user appear (set by the window).
    pub fn set_toaster(&self, f: impl Fn(&str) + 'static) {
        *self.toaster.borrow_mut() = Some(Rc::new(f));
    }

    /// Show a short message in the window.
    pub fn toast(&self, text: &str) {
        let f = self.toaster.borrow().clone();
        if let Some(f) = f {
            f(text);
        }
    }

    pub fn set_config_item(&self, key: &[&str], value: toml_edit::Item) {
        let f = self.config_writer.borrow().clone();
        if let Some(f) = f {
            f(key, value);
        }
    }

    pub fn set_config_bool(&self, key: &[&str], value: bool) {
        self.set_config_item(key, toml_edit::value(value));
    }

    pub fn set_navigator(&self, f: impl Fn(Route) + 'static) {
        *self.navigate.borrow_mut() = Some(Rc::new(f));
    }

    pub fn navigate(&self, route: Route) {
        let f = self.navigate.borrow().clone();
        if let Some(f) = f {
            f(route);
        }
    }

    /// Folder where new playlists are created.
    pub fn managed_dir(&self) -> std::path::PathBuf {
        let st = self.state.borrow();
        st.config.managed_playlists_dir(&st.paths)
    }

    /// Album and playlist cards open on one click (`interface.single_click_opens`).
    pub fn single_click_opens(&self) -> bool {
        self.state.borrow().config.interface.single_click_opens
    }

    pub fn artist_separator(&self) -> String {
        self.state.borrow().config.interface.artist_separator.clone()
    }
}

/// `3:07`, or `1:02:03` from an hour up.
pub fn fmt_clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// `45 min`, `1 h 12 min`: for album totals.
pub fn fmt_total(ms: u64) -> String {
    let min = (ms + 30_000) / 60_000;
    if min >= 60 {
        format!("{} h {} min", min / 60, min % 60)
    } else {
        format!("{} min", min.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_total_formats() {
        assert_eq!(fmt_clock(0), "0:00");
        assert_eq!(fmt_clock(187_000), "3:07");
        assert_eq!(fmt_clock(3_723_000), "1:02:03");
        assert_eq!(fmt_total(20_000), "1 min");
        assert_eq!(fmt_total(45 * 60_000), "45 min");
        assert_eq!(fmt_total(72 * 60_000), "1 h 12 min");
    }
}
