//! Shows the page for the current [`Nav`] entry in a `gtk::Stack` and keeps only the pages near
//! the cursor alive (plan 7.1). Pages are keyed by route: going back to an entry whose widget was
//! dropped rebuilds it and restores its scroll offset.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gtk::prelude::*;

use super::nav::{Nav, Route};

/// A built view and, if it scrolls, the adjustment whose value is saved in the history.
pub struct Page {
    pub widget: gtk::Widget,
    pub scroll: Option<gtk::Adjustment>,
}

#[derive(Clone)]
pub struct Router(Rc<Inner>);

struct Inner {
    nav: RefCell<Nav>,
    stack: gtk::Stack,
    pages: RefCell<HashMap<Route, (String, Page)>>,
    serial: Cell<u64>,
    build: Box<dyn Fn(&Route) -> Page>,
    changed: Box<dyn Fn(&Nav)>,
}

impl Router {
    pub fn new(
        nav: Nav,
        stack: gtk::Stack,
        build: impl Fn(&Route) -> Page + 'static,
        changed: impl Fn(&Nav) + 'static,
    ) -> Self {
        let r = Router(Rc::new(Inner {
            nav: RefCell::new(nav),
            stack,
            pages: RefCell::default(),
            serial: Cell::new(0),
            build: Box::new(build),
            changed: Box::new(changed),
        }));
        r.apply(|_| true);
        r
    }

    pub fn go(&self, route: Route) {
        self.apply(|n| n.push(route));
    }
    pub fn back(&self) {
        self.apply(Nav::back);
    }
    pub fn forward(&self) {
        self.apply(Nav::forward);
    }
    /// A playlist or folder moved: follow it in the history and rebuild what showed it.
    pub fn follow_rename(&self, old: &std::path::Path, new: &std::path::Path) {
        let changed = self.0.nav.borrow_mut().rewrite_paths(old, new);
        if !changed {
            return;
        }
        let stale: Vec<Route> = self
            .0
            .pages
            .borrow()
            .keys()
            .filter(|r| matches!(r, Route::Playlist(p) | Route::Playlists(Some(p)) if p.starts_with(old)))
            .cloned()
            .collect();
        for route in stale {
            if let Some((_, page)) = self.0.pages.borrow_mut().remove(&route) {
                self.0.stack.remove(&page.widget);
            }
        }
        self.apply(|_| true);
    }

    /// The search box changed (an empty query leaves the search page).
    pub fn search(&self, query: &str) {
        if query.is_empty() {
            self.apply(Nav::leave_search);
        } else {
            self.apply(|n| {
                n.search(query);
                true
            });
        }
    }

    fn apply(&self, mutate: impl FnOnce(&mut Nav) -> bool) {
        let inner = &self.0;
        // Remember where the page we are leaving was scrolled to.
        {
            let mut nav = inner.nav.borrow_mut();
            let route = nav.current().route.clone();
            if let Some((_, page)) = inner.pages.borrow().get(&route)
                && let Some(adj) = &page.scroll
            {
                nav.set_scroll(adj.value());
            }
            if !mutate(&mut nav) {
                return;
            }
        }
        let entry = inner.nav.borrow().current().clone();
        if !inner.pages.borrow().contains_key(&entry.route) {
            let page = (inner.build)(&entry.route);
            let name = format!("page{}", inner.serial.get());
            inner.serial.set(inner.serial.get() + 1);
            inner.stack.add_named(&page.widget, Some(&name));
            if let Some(adj) = &page.scroll {
                restore_scroll(adj, entry.scroll);
            }
            inner.pages.borrow_mut().insert(entry.route.clone(), (name, page));
        }
        let name = inner.pages.borrow()[&entry.route].0.clone();
        inner.stack.set_visible_child_name(&name);

        // Drop the widgets of entries that are no longer near the cursor.
        let nav = inner.nav.borrow();
        let alive: HashSet<Route> = (0..nav.count())
            .filter(|i| nav.is_alive(*i))
            .filter_map(|i| nav.entry(i).map(|e| e.route.clone()))
            .collect();
        let dead: Vec<Route> = inner
            .pages
            .borrow()
            .keys()
            .filter(|r| !alive.contains(*r))
            .cloned()
            .collect();
        for route in dead {
            if let Some((_, page)) = inner.pages.borrow_mut().remove(&route) {
                inner.stack.remove(&page.widget);
            }
        }
        (inner.changed)(&nav);
    }
}

/// Scroll to `value` as soon as the content is tall enough (lists fill in after the first
/// allocation).
fn restore_scroll(adj: &gtk::Adjustment, value: f64) {
    if value <= 0.0 {
        return;
    }
    if adj.upper() - adj.page_size() >= value {
        adj.set_value(value);
        return;
    }
    let done = Rc::new(Cell::new(false));
    adj.connect_changed(move |a| {
        if !done.get() && a.upper() - a.page_size() >= value {
            done.set(true);
            a.set_value(value);
        }
    });
}
