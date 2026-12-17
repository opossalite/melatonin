//! Playlists page (plan 7.4): one level of the playlist tree as cards, folders first. Folders
//! open in the same page (the back arrow goes up one level). Managed playlists can be created,
//! renamed, deleted and dragged onto a folder to move them; playlists from library folders are
//! read-only here (their edits live in overrides, see the playlist page).
//!
//! The page works like the album grid (same cards in a `GridView`, one click selects, a double click opens, a click
//! outside unselects). Sorted by name or in a custom order (drag a card onto another to put it there), either way
//! reversible; remembered across runs. Right-clicking the background offers New playlist / New folder / Import.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib::BoxedAnyObject;
use gtk::{gdk, gio, glib};
use melatonin_core::model::SortDirection;
use melatonin_core::text::sort_key;
use melatonin_playlists::PlaylistNode;
use melatonin_playlists::discovery::{NodeKind, RootKind};
use melatonin_service::{ArtworkTarget, Event, PlaylistCommand};
use serde::{Deserialize, Serialize};

use crate::ui::artwork;
use crate::ui::ctx::Ctx;
use crate::ui::dialogs;
use crate::ui::nav::Route;
use crate::ui::router::Page;

const CARD_ART: i32 = 192;
/// Prefix of a dragged playlist card's payload (tracks use their own, see `dnd.rs`).
const NODE_PREFIX: &str = "melatonin-playlist-node:";
const SORT_KEY: &str = "ui.playlist_sort";
const ORDER_KEY: &str = "ui.playlist_order";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeSort {
    Name,
    Custom,
}

const SORTS: [(&str, NodeSort); 2] = [("Name", NodeSort::Name), ("Custom order", NodeSort::Custom)];

/// The nodes shown for `folder` (`None` = top level). An unknown folder shows nothing.
pub fn children_of(tree: &[PlaylistNode], folder: Option<&Path>) -> Vec<PlaylistNode> {
    fn find<'a>(nodes: &'a [PlaylistNode], path: &Path) -> Option<&'a PlaylistNode> {
        nodes.iter().find_map(|n| {
            if n.path == path {
                Some(n)
            } else {
                find(&n.children, path)
            }
        })
    }
    match folder {
        None => tree.to_vec(),
        Some(f) => find(tree, f).map(|n| n.children.clone()).unwrap_or_default(),
    }
}

/// The folder that contains `folder` in the tree (`None` = the top level).
pub fn parent_of(tree: &[PlaylistNode], folder: &Path) -> Option<PathBuf> {
    fn find(nodes: &[PlaylistNode], target: &Path, parent: Option<&Path>) -> Option<Option<PathBuf>> {
        for n in nodes {
            if n.path == target {
                return Some(parent.map(Path::to_path_buf));
            }
            if let Some(found) = find(&n.children, target, Some(&n.path)) {
                return Some(found);
            }
        }
        None
    }
    find(tree, folder, None).flatten()
}

/// `nodes` (one level) in display order: folders first, then playlists; each group by name or by `custom`
/// (paths in the user's order; ones it does not list go after, by name), reversed when `dir` says so.
pub fn order_nodes(
    nodes: Vec<PlaylistNode>,
    sort: NodeSort,
    dir: SortDirection,
    custom: &[PathBuf],
) -> Vec<PlaylistNode> {
    let by_name = |a: &PlaylistNode, b: &PlaylistNode| {
        sort_key(&a.name)
            .cmp(&sort_key(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    };
    let rank = |n: &PlaylistNode| custom.iter().position(|p| *p == n.path).unwrap_or(usize::MAX);
    let (mut folders, mut lists): (Vec<_>, Vec<_>) = nodes.into_iter().partition(|n| n.kind == NodeKind::Folder);
    for group in [&mut folders, &mut lists] {
        match sort {
            NodeSort::Name => group.sort_by(by_name),
            NodeSort::Custom => group.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| by_name(a, b))),
        }
        if dir == SortDirection::Descending {
            group.reverse();
        }
    }
    folders.extend(lists);
    folders
}

/// `order` with `dragged` moved to where `target` is (it takes the target's place, from either side).
pub fn move_onto(order: &[PathBuf], dragged: &Path, target: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = order.to_vec();
    let (Some(from), Some(to)) = (
        out.iter().position(|p| p == dragged),
        out.iter().position(|p| p == target),
    ) else {
        return out;
    };
    let item = out.remove(from);
    out.insert(to, item);
    out
}

/// Sort and custom orders, loaded once from the DB and then kept here: the DB write goes through the service, so
/// reading it back right after a change (opening a folder) could see the old value.
#[derive(Default)]
struct Remembered {
    sort: Option<(NodeSort, SortDirection)>,
    /// Folder path ("" = top level) → the custom order of its children.
    order: Option<HashMap<String, Vec<PathBuf>>>,
}

thread_local! {
    static REMEMBERED: RefCell<Remembered> = RefCell::default();
}

fn folder_key(folder: Option<&Path>) -> String {
    folder.map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()
}

fn load_sort(ctx: &Ctx) -> (NodeSort, SortDirection) {
    REMEMBERED.with(|r| {
        *r.borrow_mut().sort.get_or_insert_with(|| {
            ctx.db
                .state::<(NodeSort, SortDirection)>(SORT_KEY)
                .ok()
                .flatten()
                .unwrap_or((NodeSort::Name, SortDirection::Ascending))
        })
    })
}

fn save_sort(ctx: &Ctx, v: (NodeSort, SortDirection)) {
    REMEMBERED.with(|r| r.borrow_mut().sort = Some(v));
    ctx.handle.save_ui_state(SORT_KEY, &v);
}

fn load_order(ctx: &Ctx, folder: Option<&Path>) -> Vec<PathBuf> {
    REMEMBERED.with(|r| {
        r.borrow_mut()
            .order
            .get_or_insert_with(|| ctx.db.state(ORDER_KEY).ok().flatten().unwrap_or_default())
            .get(&folder_key(folder))
            .cloned()
            .unwrap_or_default()
    })
}

fn save_order(ctx: &Ctx, folder: Option<&Path>, order: Vec<PathBuf>) {
    let all = REMEMBERED.with(|r| {
        let mut r = r.borrow_mut();
        let all = r
            .order
            .get_or_insert_with(|| ctx.db.state(ORDER_KEY).ok().flatten().unwrap_or_default());
        all.insert(folder_key(folder), order);
        all.clone()
    });
    ctx.handle.save_ui_state(ORDER_KEY, &all);
}

/// What the page needs at hand in its callbacks.
struct PageState {
    ctx: Ctx,
    folder: Option<PathBuf>,
    store: gio::ListStore,
    /// The nodes shown, in display order.
    nodes: RefCell<Vec<PlaylistNode>>,
    /// Track lists of loaded playlists, for their mosaics and counts.
    tracks: RefCell<HashMap<PathBuf, Vec<PathBuf>>>,
    /// The card each path is bound to (cards are recycled: check the card's name before using it).
    cards: RefCell<HashMap<PathBuf, glib::WeakRef<gtk::Box>>>,
    sort: Cell<(NodeSort, SortDirection)>,
    shown: Cell<u64>,
}

impl PageState {
    fn node(&self, path: &Path) -> Option<PlaylistNode> {
        self.nodes.borrow().iter().find(|n| n.path == path).cloned()
    }

    /// Rebuild the list from the tree; `reload` also asks for every playlist's tracks (for the mosaics).
    fn render(&self, reload: bool) {
        let list = {
            let tree = self.ctx.tree.borrow();
            let (sort, dir) = self.sort.get();
            let custom = load_order(&self.ctx, self.folder.as_deref());
            order_nodes(children_of(&tree, self.folder.as_deref()), sort, dir, &custom)
        };
        if reload {
            for n in list.iter().filter(|n| n.kind == NodeKind::Playlist) {
                self.ctx.handle.playlists(PlaylistCommand::Load(n.path.clone()));
            }
        }
        // Skip identical content: replacing the items would reset the scroll position and the selection.
        let fp = fingerprint(&list);
        if self.shown.get() == fp && self.store.n_items() as usize == list.len() {
            return;
        }
        self.shown.set(fp);
        let items: Vec<BoxedAnyObject> = list.iter().cloned().map(BoxedAnyObject::new).collect();
        *self.nodes.borrow_mut() = list;
        self.store.splice(0, self.store.n_items(), &items);
    }

    /// Fill a bound card's cover and track count.
    fn fill(&self, card: &gtk::Box, n: &PlaylistNode) {
        let art = card.first_child().and_downcast::<gtk::Stack>().unwrap();
        let count = card.last_child().and_downcast::<gtk::Label>().unwrap();
        match n.kind {
            NodeKind::Folder => {
                artwork::clear(&art, "folder-symbolic");
                count.set_text("Folder");
            }
            NodeKind::Playlist => match self.tracks.borrow().get(&n.path) {
                Some(t) => {
                    artwork::set_placeholder(&art, "view-list-symbolic");
                    artwork::show_with(
                        &self.ctx.art,
                        &art,
                        ArtworkTarget::Playlist(n.path.clone()),
                        CARD_ART as u32,
                        Some(t.clone()),
                    );
                    count.set_text(&match t.len() {
                        1 => "1 track".to_string(),
                        k => format!("{k} tracks"),
                    });
                }
                None => {
                    artwork::clear(&art, "view-list-symbolic");
                    count.set_text("");
                }
            },
        }
    }

    fn loaded(&self, view: &melatonin_service::PlaylistView) {
        let path = view.playlist.original.clone();
        let tracks: Vec<PathBuf> = view.playlist.entries.iter().filter_map(|e| e.path.clone()).collect();
        self.tracks.borrow_mut().insert(path.clone(), tracks);
        let card = self.cards.borrow().get(&path).and_then(|w| w.upgrade());
        if let Some(card) = card
            && card.widget_name().as_str() == path.to_string_lossy()
            && let Some(n) = self.node(&path)
        {
            self.fill(&card, &n);
        }
    }

    /// A card was dropped on `target`: into a folder it moves (managed only), onto a playlist it takes that place
    /// in the custom order (switching the page to the custom order, starting from what is shown).
    fn dropped_node(&self, dragged: &Path, target: &Path, sort_dd: &gtk::DropDown) -> bool {
        if dragged == target {
            return false;
        }
        let (Some(d), Some(t)) = (self.node(dragged), self.node(target)) else {
            return false;
        };
        if t.kind == NodeKind::Folder && t.root_kind == RootKind::Managed && d.root_kind == RootKind::Managed {
            self.ctx.handle.playlists(PlaylistCommand::Move {
                path: dragged.to_path_buf(),
                folder: target.to_path_buf(),
            });
            return true;
        }
        if t.kind != d.kind {
            return false; // folders always come first: a folder cannot sit among playlists
        }
        let shown: Vec<PathBuf> = self.nodes.borrow().iter().map(|n| n.path.clone()).collect();
        let mut order = move_onto(&shown, dragged, target);
        // Stored ascending, so reversing the view keeps the same order.
        if self.sort.get().1 == SortDirection::Descending {
            order.reverse();
        }
        save_order(&self.ctx, self.folder.as_deref(), order);
        if self.sort.get().0 == NodeSort::Custom {
            self.render(false);
        } else {
            // Its notify saves the sort and renders.
            sort_dd.set_selected(SORTS.iter().position(|s| s.1 == NodeSort::Custom).unwrap_or(1) as u32);
        }
        true
    }
}

fn fingerprint(nodes: &[PlaylistNode]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for n in nodes {
        (
            &n.path,
            &n.name,
            n.kind == NodeKind::Folder,
            n.root_kind == RootKind::Managed,
            n.duplicate_name,
            &n.location_hint,
        )
            .hash(&mut h);
    }
    h.finish()
}

pub fn build(ctx: &Ctx, folder: Option<&Path>) -> Page {
    let folder: Option<PathBuf> = folder.map(Path::to_path_buf);
    let store = gio::ListStore::new::<BoxedAnyObject>();
    let st = Rc::new(PageState {
        ctx: ctx.clone(),
        folder: folder.clone(),
        store: store.clone(),
        nodes: RefCell::default(),
        tracks: RefCell::default(),
        cards: RefCell::default(),
        sort: Cell::new(load_sort(ctx)),
        shown: Cell::new(0),
    });

    // ---- header ----
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.set_margin_start(16);
    bar.set_margin_end(16);
    bar.set_margin_top(8);
    bar.set_margin_bottom(4);
    if let Some(f) = &folder {
        let up = gtk::Button::from_icon_name("go-up-symbolic");
        up.add_css_class("flat");
        up.set_tooltip_text(Some("Up one level"));
        let (ctx, f) = (ctx.clone(), f.clone());
        up.connect_clicked(move |_| {
            let parent = parent_of(&ctx.tree.borrow(), &f);
            ctx.navigate(Route::Playlists(parent));
        });
        bar.append(&up);
    }
    let title = gtk::Label::new(None);
    title.add_css_class("mel-title-xl");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    // Ellipsized, so a long folder name or a narrow panel never makes the page wider than its pane.
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.set_max_width_chars(1);
    bar.append(&title);
    // One "+" menu instead of three text buttons: they took so much room that the title was cut to "Playli…".
    let new_playlist = super::menu_item("New playlist…");
    let new_folder = super::menu_item("New folder…");
    let import = super::menu_item("Import…");
    let new_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    for b in [&new_playlist, &new_folder, &import] {
        b.add_css_class("flat");
        if let Some(l) = b.child().and_downcast::<gtk::Label>() {
            l.set_xalign(0.0);
        }
        new_box.append(b);
    }
    let new_popover = gtk::Popover::new();
    new_popover.set_child(Some(&new_box));
    let new_menu = gtk::MenuButton::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("New playlist, new folder or import")
        .popover(&new_popover)
        .valign(gtk::Align::Center)
        .build();
    new_menu.add_css_class("flat");
    bar.append(&new_menu);
    let (sort, dir) = st.sort.get();
    let labels: Vec<&str> = SORTS.iter().map(|s| s.0).collect();
    let sort_dd = gtk::DropDown::from_strings(&labels);
    sort_dd.set_tooltip_text(Some("Sort playlists by"));
    sort_dd.set_valign(gtk::Align::Center);
    sort_dd.set_selected(SORTS.iter().position(|s| s.1 == sort).unwrap_or(0) as u32);
    let reverse = gtk::ToggleButton::builder()
        .icon_name("view-sort-descending-symbolic")
        .tooltip_text("Reverse the order")
        .active(dir == SortDirection::Descending)
        .valign(gtk::Align::Center)
        .build();
    reverse.add_css_class("flat");
    bar.append(&sort_dd);
    bar.append(&reverse);

    // ---- actions (header buttons and the background menu) ----
    // Where new things go: inside this folder when it is managed, else the managed root.
    let target_dir = {
        let (ctx, folder) = (ctx.clone(), folder.clone());
        Rc::new(move || {
            let managed = ctx.managed_dir();
            match &folder {
                Some(f) if f.starts_with(&managed) => f.clone(),
                _ => managed,
            }
        })
    };
    // A playlist created from this page opens right away.
    let open_next_created = Rc::new(Cell::new(false));
    type Action = Rc<dyn Fn(&gtk::Widget)>;
    let do_new_playlist: Action = {
        let (ctx, dir, flag) = (ctx.clone(), target_dir.clone(), open_next_created.clone());
        Rc::new(move |anchor: &gtk::Widget| {
            let (ctx, dir, flag) = (ctx.clone(), dir.clone(), flag.clone());
            dialogs::ask_text(anchor, "New playlist", "", "Create", move |name| {
                flag.set(true);
                ctx.handle.playlists(PlaylistCommand::Create {
                    folder: dir(),
                    name,
                    entries: vec![],
                });
            });
        })
    };
    let do_new_folder: Action = {
        let (ctx, dir) = (ctx.clone(), target_dir.clone());
        Rc::new(move |anchor: &gtk::Widget| {
            let (ctx, dir) = (ctx.clone(), dir.clone());
            dialogs::ask_text(anchor, "New folder", "", "Create", move |name| {
                ctx.handle
                    .playlists(PlaylistCommand::CreateFolder { parent: dir(), name });
            });
        })
    };
    let do_import: Action = {
        let (ctx, dir) = (ctx.clone(), target_dir.clone());
        Rc::new(move |anchor: &gtk::Widget| {
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Playlists (.m3u, .m3u8, .pls)"));
            for pat in ["*.m3u", "*.m3u8", "*.pls"] {
                filter.add_pattern(pat);
            }
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let chooser = gtk::FileDialog::builder()
                .title("Import playlist")
                .filters(&filters)
                .build();
            let (ctx, dir) = (ctx.clone(), dir.clone());
            let window = anchor.root().and_downcast::<gtk::Window>();
            chooser.open(window.as_ref(), gio::Cancellable::NONE, move |r| {
                if let Some(source) = r.ok().and_then(|f| f.path()) {
                    ctx.handle.playlists(PlaylistCommand::Import { source, folder: dir() });
                }
            });
        })
    };
    for (b, f) in [
        (&new_playlist, &do_new_playlist),
        (&new_folder, &do_new_folder),
        (&import, &do_import),
    ] {
        let (f, menu) = (f.clone(), new_menu.clone());
        b.connect_clicked(move |_| {
            menu.popdown();
            f(menu.upcast_ref());
        });
    }

    // ---- grid ----
    let factory = gtk::SignalListItemFactory::new();
    {
        let st_bind = st.clone();
        let (st, sort_dd) = (st.clone(), sort_dd.clone());
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let c = super::albums::card();
            // The album card's middle line (artists) is unused here; hidden, so the count sits right under the name.
            if let Some(artists) = c.last_child().and_then(|l| l.prev_sibling()) {
                artists.set_visible(false);
            }
            super::albums::open_on_click(&st.ctx, item, &c);
            attach_actions(&st, &c);
            attach_drag_and_drop(&st, &c, &sort_dd);
            item.set_child(Some(&c));
        });
        let st = st_bind;
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let obj = item.item().and_downcast::<BoxedAnyObject>().unwrap();
            let n = obj.borrow::<PlaylistNode>();
            let card = item.child().and_downcast::<gtk::Box>().unwrap();
            bind_card(&st, &card, &n);
        });
    }
    let selection = gtk::SingleSelection::new(Some(store.clone()));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);
    let grid = gtk::GridView::new(Some(selection.clone()), Some(factory));
    grid.set_min_columns(2);
    grid.set_max_columns(12);
    // One click selects, a double click (or Enter) opens.
    grid.set_single_click_activate(false);
    grid.add_css_class("mel-content");
    {
        let (ctx, store) = (ctx.clone(), store.clone());
        grid.connect_activate(move |_, pos| {
            if let Some(obj) = store.item(pos).and_downcast::<BoxedAnyObject>() {
                let n = obj.borrow::<PlaylistNode>();
                ctx.navigate(match n.kind {
                    NodeKind::Folder => Route::Playlists(Some(n.path.clone())),
                    NodeKind::Playlist => Route::Playlist(n.path.clone()),
                });
            }
        });
    }
    let empty = adw::StatusPage::builder()
        .icon_name("view-list-symbolic")
        .title("No playlists here")
        .description("Create one, import an .m3u or .pls file, or put playlists in a “Playlists” folder inside your music folder.")
        .build();
    let scroller = gtk::ScrolledWindow::builder()
        .child(&grid)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&scroller, Some("cards"));
    stack.add_named(&empty, Some("empty"));

    let update_header = {
        let (st, title, stack) = (st.clone(), title.clone(), stack.clone());
        Rc::new(move || {
            let tree = st.ctx.tree.borrow();
            title.set_text(&match &st.folder {
                Some(f) => find_name(&tree, f).unwrap_or_else(|| "Playlists".into()),
                None => "Playlists".into(),
            });
            stack.set_visible_child_name(if st.nodes.borrow().is_empty() { "empty" } else { "cards" });
        })
    };
    st.render(true);
    update_header();

    {
        let on_sort = {
            let (st, sort_dd, reverse) = (st.clone(), sort_dd.clone(), reverse.clone());
            Rc::new(move || {
                let sort = SORTS[sort_dd.selected() as usize % SORTS.len()].1;
                let dir = if reverse.is_active() {
                    SortDirection::Descending
                } else {
                    SortDirection::Ascending
                };
                st.sort.set((sort, dir));
                save_sort(&st.ctx, (sort, dir));
                st.render(false);
            })
        };
        let f = on_sort.clone();
        sort_dd.connect_selected_notify(move |_| f());
        reverse.connect_toggled(move |_| on_sort());
    }
    {
        let weak = grid.downgrade();
        let (st, update_header, flag) = (st.clone(), update_header.clone(), open_next_created);
        ctx.subscribe(move |ev| {
            if weak.upgrade().is_none() {
                return false;
            }
            match ev {
                Event::PlaylistsTree(_) => {
                    st.render(true);
                    update_header();
                }
                Event::PlaylistCreated(path) if flag.replace(false) => st.ctx.navigate(Route::Playlist(path.clone())),
                Event::PlaylistLoaded(view) => st.loaded(view),
                _ => {}
            }
            true
        });
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&bar);
    root.append(&stack);
    // Is (x, y) on a card? Also says whether it is inside a grid cell (the gap around a card).
    let hit = {
        let root_w = root.clone();
        move |x: f64, y: f64| -> (bool, bool, bool) {
            let (mut in_cell, mut in_bar) = (false, false);
            let mut w = root_w.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(cur) = w {
                in_cell |= cur.css_name() == "child" && cur.parent().is_some_and(|p| p.is::<gtk::GridView>());
                if cur.has_css_class("mel-card") {
                    return (true, in_cell, in_bar);
                }
                in_bar |= cur.parent().as_ref() == Some(root_w.upcast_ref()) && cur.is::<gtk::Box>();
                w = cur.parent();
            }
            (false, in_cell, in_bar)
        }
    };
    let hit = Rc::new(hit);
    {
        // A click anywhere that is not a card unselects (as in the album grid).
        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (selection, hit) = (selection.clone(), hit.clone());
        click.connect_pressed(move |gesture, _, x, y| {
            let (on_card, in_cell, _) = hit(x, y);
            if on_card {
                return;
            }
            // A click on the gap around a card is "outside": it must not select the card.
            if in_cell {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
            selection.unselect_all();
        });
        root.add_controller(click);
    }
    {
        // Right-click on the background: create or import here.
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        let root_w = root.clone();
        let actions = [
            ("New playlist…", do_new_playlist),
            ("New folder…", do_new_folder),
            ("Import…", do_import),
        ];
        click.connect_pressed(move |_, _, x, y| {
            let (on_card, _, in_bar) = hit(x, y);
            if on_card || in_bar {
                return;
            }
            let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let pop = gtk::Popover::new();
            pop.set_child(Some(&col));
            pop.set_parent(&root_w);
            pop.set_has_arrow(false);
            pop.set_halign(gtk::Align::Start);
            pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            for (label, f) in &actions {
                let b = super::menu_item(label);
                let (f, pop, anchor) = (f.clone(), pop.clone(), root_w.clone());
                b.connect_clicked(move |_| {
                    pop.popdown();
                    f(anchor.upcast_ref());
                });
                col.append(&b);
            }
            pop.connect_closed(|p| {
                let p = p.clone();
                glib::idle_add_local_once(move || p.unparent());
            });
            pop.popup();
        });
        root.add_controller(click);
    }
    Page {
        widget: root.upcast(),
        scroll: Some(scroller.vadjustment()),
    }
}

fn find_name(tree: &[PlaylistNode], path: &Path) -> Option<String> {
    tree.iter().find_map(|n| {
        if n.path == path {
            Some(n.name.clone())
        } else {
            find_name(&n.children, path)
        }
    })
}

/// Name / where it comes from / kind and size, under the cover (the album card's layout).
fn bind_card(st: &PageState, card: &gtk::Box, n: &PlaylistNode) {
    // The drag, drop and menu find the node by this name (cards are recycled).
    card.set_widget_name(&n.path.to_string_lossy());
    st.cards.borrow_mut().insert(n.path.clone(), card.downgrade());
    let art = card.first_child().unwrap();
    let title = art.next_sibling().and_downcast::<gtk::Label>().unwrap();
    let sub = title.next_sibling().and_downcast::<gtk::Label>().unwrap();
    title.set_text(&n.name);
    title.set_tooltip_text(Some(&n.name));
    sub.set_text(&if n.duplicate_name {
        n.location_hint.clone()
    } else if n.root_kind != RootKind::Managed {
        "From your music folder".to_string()
    } else {
        String::new()
    });
    st.fill(card, n);
}

fn card_path(card: &impl IsA<gtk::Widget>) -> PathBuf {
    PathBuf::from(card.as_ref().widget_name().as_str())
}

/// Right-click (or a long press) on a managed card: Rename…, Delete.
fn attach_actions(st: &Rc<PageState>, card: &gtk::Box) {
    let open_menu = {
        let (st, weak) = (Rc::downgrade(st), card.downgrade());
        move |x: f64, y: f64| {
            let (Some(st), Some(card)) = (st.upgrade(), weak.upgrade()) else {
                return;
            };
            let Some(n) = st.node(&card_path(&card)) else { return };
            if n.root_kind != RootKind::Managed {
                return;
            }
            let pop = gtk::Popover::new();
            pop.set_parent(&card);
            pop.set_has_arrow(false);
            pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let rename = super::menu_item("Rename…");
            let delete = super::menu_item("Delete");
            for b in [&rename, &delete] {
                b.add_css_class("flat");
                col.append(b);
            }
            {
                let (ctx, n, pop, card) = (st.ctx.clone(), n.clone(), pop.clone(), card.clone());
                rename.connect_clicked(move |_| {
                    pop.popdown();
                    let (ctx, path) = (ctx.clone(), n.path.clone());
                    dialogs::ask_text(&card, "Rename", &n.name, "Rename", move |name| {
                        ctx.handle.playlists(PlaylistCommand::Rename {
                            path: path.clone(),
                            name,
                        });
                    });
                });
            }
            {
                let (ctx, n, pop, card) = (st.ctx.clone(), n.clone(), pop.clone(), card.clone());
                delete.connect_clicked(move |_| {
                    pop.popdown();
                    let (ctx, path) = (ctx.clone(), n.path.clone());
                    let (what, body) = match n.kind {
                        NodeKind::Folder => ("folder", "Only empty folders can be deleted."),
                        NodeKind::Playlist => ("playlist", "The tracks themselves are not touched."),
                    };
                    dialogs::confirm(
                        &card,
                        &format!("Delete the {what} “{}”?", n.name),
                        body,
                        "Delete",
                        true,
                        move || {
                            ctx.handle.playlists(PlaylistCommand::Delete(path.clone()));
                        },
                    );
                });
            }
            pop.set_child(Some(&col));
            pop.connect_closed(|p| {
                let p = p.clone();
                glib::idle_add_local_once(move || p.unparent());
            });
            pop.popup();
        }
    };
    let open_menu = Rc::new(open_menu);
    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_SECONDARY);
    {
        let open_menu = open_menu.clone();
        click.connect_pressed(move |_, _, x, y| open_menu(x, y));
    }
    card.add_controller(click);
    let press = gtk::GestureLongPress::new();
    press.connect_pressed(move |_, x, y| open_menu(x, y));
    card.add_controller(press);
}

/// Every card can be dragged: onto another card to reorder (custom order), onto a folder to move it there
/// (managed only). Tracks dropped on a managed playlist are appended to it.
fn attach_drag_and_drop(st: &Rc<PageState>, card: &gtk::Box, sort_dd: &gtk::DropDown) {
    let drag = gtk::DragSource::new();
    drag.set_actions(gdk::DragAction::MOVE);
    let weak = card.downgrade();
    drag.connect_prepare(move |_, _, _| {
        let card = weak.upgrade()?;
        let text = format!("{NODE_PREFIX}{}", card.widget_name());
        Some(gdk::ContentProvider::for_value(&text.to_value()))
    });
    card.add_controller(drag);

    let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE | gdk::DragAction::COPY);
    let (st, weak, sort_dd) = (Rc::downgrade(st), card.downgrade(), sort_dd.downgrade());
    drop.connect_drop(move |_, value, _, _| {
        let (Some(st), Some(card), Some(sort_dd)) = (st.upgrade(), weak.upgrade(), sort_dd.upgrade()) else {
            return false;
        };
        let Ok(text) = value.get::<String>() else { return false };
        let target = card_path(&card);
        if let Some(dragged) = text.strip_prefix(NODE_PREFIX) {
            return st.dropped_node(Path::new(dragged), &target, &sort_dd);
        }
        let Some(items) = crate::ui::dnd::decode(&text) else {
            return false;
        };
        match st.node(&target) {
            Some(n) if n.kind == NodeKind::Playlist && n.root_kind == RootKind::Managed => {
                st.ctx.handle.playlists(PlaylistCommand::Append {
                    original: target,
                    paths: items.into_iter().map(|(p, _)| p).collect(),
                });
                true
            }
            _ => false,
        }
    });
    card.add_controller(drop);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(path: &str, kind: NodeKind, children: Vec<PlaylistNode>) -> PlaylistNode {
        PlaylistNode {
            path: path.into(),
            name: path.rsplit('/').next().unwrap().into(),
            kind,
            root_kind: RootKind::Managed,
            duplicate_name: false,
            location_hint: String::new(),
            children,
        }
    }

    fn tree() -> Vec<PlaylistNode> {
        vec![
            node(
                "/m/Rock",
                NodeKind::Folder,
                vec![
                    node(
                        "/m/Rock/Metal",
                        NodeKind::Folder,
                        vec![node("/m/Rock/Metal/Heavy", NodeKind::Playlist, vec![])],
                    ),
                    node("/m/Rock/Classic", NodeKind::Playlist, vec![]),
                ],
            ),
            node("/m/Mix", NodeKind::Playlist, vec![]),
        ]
    }

    #[test]
    fn order_keeps_folders_first_and_follows_custom_order() {
        let nodes = vec![
            node("/m/b", NodeKind::Playlist, vec![]),
            node("/m/Z", NodeKind::Folder, vec![]),
            node("/m/a", NodeKind::Playlist, vec![]),
            node("/m/c", NodeKind::Playlist, vec![]),
            node("/m/A", NodeKind::Folder, vec![]),
        ];
        let names = |v: Vec<PlaylistNode>| v.into_iter().map(|n| n.name).collect::<Vec<_>>();
        assert_eq!(
            names(order_nodes(
                nodes.clone(),
                NodeSort::Name,
                SortDirection::Ascending,
                &[]
            )),
            ["A", "Z", "a", "b", "c"]
        );
        assert_eq!(
            names(order_nodes(
                nodes.clone(),
                NodeSort::Name,
                SortDirection::Descending,
                &[]
            )),
            ["Z", "A", "c", "b", "a"]
        );
        // Unlisted ones (a) go after the listed ones, by name.
        let custom: Vec<PathBuf> = ["/m/c", "/m/b", "/m/Z"].iter().map(PathBuf::from).collect();
        assert_eq!(
            names(order_nodes(
                nodes.clone(),
                NodeSort::Custom,
                SortDirection::Ascending,
                &custom
            )),
            ["Z", "A", "c", "b", "a"]
        );
        assert_eq!(
            names(order_nodes(nodes, NodeSort::Custom, SortDirection::Descending, &custom)),
            ["A", "Z", "a", "b", "c"]
        );
    }

    #[test]
    fn dropping_takes_the_targets_place() {
        let order: Vec<PathBuf> = ["a", "b", "c", "d"].iter().map(PathBuf::from).collect();
        let names = |v: Vec<PathBuf>| {
            v.into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(move_onto(&order, "a".as_ref(), "c".as_ref())),
            ["b", "c", "a", "d"]
        );
        assert_eq!(
            names(move_onto(&order, "d".as_ref(), "b".as_ref())),
            ["a", "d", "b", "c"]
        );
        assert_eq!(
            names(move_onto(&order, "x".as_ref(), "b".as_ref())),
            ["a", "b", "c", "d"]
        );
    }

    #[test]
    fn children_and_parents() {
        let t = tree();
        assert_eq!(children_of(&t, None).len(), 2);
        let rock: Vec<String> = children_of(&t, Some("/m/Rock".as_ref()))
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert_eq!(rock, ["Metal", "Classic"]);
        assert!(children_of(&t, Some("/m/Gone".as_ref())).is_empty());

        assert_eq!(
            parent_of(&t, "/m/Rock".as_ref()),
            None,
            "top-level folder: parent is the top level"
        );
        assert_eq!(parent_of(&t, "/m/Rock/Metal".as_ref()), Some("/m/Rock".into()));
        assert_eq!(parent_of(&t, "/m/Nope".as_ref()), None);
    }
}
