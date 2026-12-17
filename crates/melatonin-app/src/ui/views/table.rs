//! A virtualised track table used by the queue and playlist pages: number, cover, title and
//! artists, album, optional source link, duration. Handles drag-and-drop reordering (by row key),
//! the Delete key and double-click, and reports them through callbacks; the page decides what
//! they mean.
//!
//! Track details come from the library DB on bind (small indexed reads on the UI thread); a
//! file that is not in the library falls back to the text the page supplies.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::glib::BoxedAnyObject;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use melatonin_service::{ArtworkTarget, PlayerCommand};

use crate::ui::artwork;
use crate::ui::ctx::{Ctx, fmt_clock};
use crate::ui::nav::Route;
use crate::ui::views::index_cell::{Action, IndexCell};
use crate::ui::views::track_menu::{self, TrackMenu};

const ART: i32 = 40;
/// Column widths in PIXELS, shared by the rows and the header above them. Widths in characters differ with the
/// font (the header is small caption text, the rows are body text), so the columns would drift apart.
const ALBUM_W: i32 = 150;
const SOURCE_W: i32 = 160;
const TIME_W: i32 = 56;
const MORE_W: i32 = 32;
const INDEX_W: i32 = 28;

#[derive(Debug, Clone)]
pub struct TableRow {
    /// Stable identity (queue entry id / playlist entry uid): what drag-and-drop and delete use.
    pub key: u64,
    /// Number shown in the first column.
    pub number: usize,
    pub path: Option<PathBuf>,
    pub available: bool,
    /// Title for files the library does not know.
    pub fallback: String,
    /// Queue only: where the entry came from, and where clicking it goes.
    pub source: Option<(String, Route)>,
}

pub struct TableOpts {
    pub show_source: bool,
    pub is_playing: Rc<dyn Fn(&TableRow) -> bool>,
    pub can_drag: Rc<dyn Fn() -> bool>,
    /// `(dragged key, key of the row it was dropped on)`.
    pub on_drop: Rc<dyn Fn(u64, u64)>,
    pub on_activate: Rc<dyn Fn(&TableRow)>,
    pub on_delete: Rc<dyn Fn(Vec<u64>)>,
    /// The right-click / ⋯ menu of a row (`None`: no menu for it).
    pub menu: track_menu::MenuBuilder,
}

#[derive(Clone)]
pub struct Table {
    /// Column headers above the scrolling list.
    pub root: gtk::Box,
    scroller: gtk::ScrolledWindow,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
}

impl Table {
    pub fn new(ctx: &Ctx, opts: TableOpts) -> Table {
        let store = gio::ListStore::new::<BoxedAnyObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let opts = Rc::new(opts);
        let factory = gtk::SignalListItemFactory::new();
        // Each row's index cell, by the row widget's address (the cell is not reachable from the widget tree).
        let cells: Rc<RefCell<HashMap<usize, IndexCell>>> = Rc::default();
        {
            let (ctx, opts, store, cells) = (ctx.clone(), opts.clone(), store.clone(), cells.clone());
            factory.connect_setup(move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().unwrap();
                let (widget, cell) = row_widget(&ctx, &opts, &store);
                cells.borrow_mut().insert(widget.as_ptr() as usize, cell);
                item.set_child(Some(&widget));
            });
        }
        {
            let cells = cells.clone();
            factory.connect_teardown(move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().unwrap();
                if let Some(w) = item.child() {
                    cells.borrow_mut().remove(&(w.as_ptr() as usize));
                }
            });
        }
        {
            let (ctx, opts) = (ctx.clone(), opts.clone());
            let sep = ctx.artist_separator();
            factory.connect_bind(move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().unwrap();
                let obj = item.item().and_downcast::<BoxedAnyObject>().unwrap();
                let row = obj.borrow::<TableRow>();
                let widget = item.child().and_downcast::<gtk::Box>().unwrap();
                let cell = cells.borrow().get(&(widget.as_ptr() as usize)).cloned();
                bind(
                    &ctx,
                    &widget,
                    cell.as_ref(),
                    &row,
                    &sep,
                    (opts.is_playing)(&row),
                    opts.show_source,
                );
            });
        }
        let list = gtk::ListView::new(Some(selection.clone()), Some(factory));
        list.set_single_click_activate(false);
        list.add_css_class("mel-content");
        {
            let (store, opts) = (store.clone(), opts.clone());
            list.connect_activate(move |_, pos| {
                if let Some(obj) = store.item(pos).and_downcast::<BoxedAnyObject>() {
                    (opts.on_activate)(&obj.borrow::<TableRow>());
                }
            });
        }
        let scroller = gtk::ScrolledWindow::builder()
            .child(&list)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_vexpand(true);
        root.append(&header(opts.show_source));
        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        root.append(&scroller);
        let table = Table {
            root,
            scroller,
            store,
            selection,
        };
        let keys = gtk::EventControllerKey::new();
        {
            let (table, opts) = (table.clone(), opts.clone());
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Delete {
                    let selected = table.selected_keys();
                    if !selected.is_empty() {
                        (opts.on_delete)(selected);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        list.add_controller(keys);
        table
    }

    pub fn vadjustment(&self) -> gtk::Adjustment {
        self.scroller.vadjustment()
    }

    pub fn set_rows(&self, rows: Vec<TableRow>) {
        let items: Vec<BoxedAnyObject> = rows.into_iter().map(BoxedAnyObject::new).collect();
        self.store.splice(0, self.store.n_items(), &items);
    }

    /// Re-bind every visible row (the playing row changed) without touching the scroll position.
    pub fn refresh(&self) {
        let n = self.store.n_items();
        self.store.items_changed(0, n, n);
    }

    pub fn selected_keys(&self) -> Vec<u64> {
        let bits = self.selection.selection();
        let mut out = Vec::new();
        for i in 0..bits.size() {
            let pos = bits.nth(i as u32);
            if let Some(obj) = self.store.item(pos).and_downcast::<BoxedAnyObject>() {
                out.push(obj.borrow::<TableRow>().key);
            }
        }
        out
    }
}

/// Column titles above the list; the widths mirror `row_widget`.
fn header(show_source: bool) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.set_margin_top(6);
    b.set_margin_bottom(6);
    // Same horizontal inset as a row (its margin plus the list row's own padding).
    b.set_margin_start(12);
    b.set_margin_end(12);
    let label = |text: &str| {
        let l = gtk::Label::new(Some(text));
        l.add_css_class("mel-dim");
        l.add_css_class("caption-heading");
        l.set_xalign(0.0);
        l
    };
    let index = label("#");
    index.set_size_request(INDEX_W, -1);
    index.set_xalign(0.5);
    b.append(&index);
    let art = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    art.set_size_request(ART, -1);
    b.append(&art);
    let title = label("Title");
    title.set_hexpand(true);
    b.append(&title);
    let album = label("Album");
    fixed_width(&album, ALBUM_W);
    b.append(&album);
    if show_source {
        let source = label("From");
        fixed_width(&source, SOURCE_W);
        b.append(&source);
    }
    let time = label("Time");
    fixed_width(&time, TIME_W);
    time.set_xalign(1.0);
    b.append(&time);
    let more = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    more.set_size_request(MORE_W, -1);
    b.append(&more);
    b
}

fn find_row(store: &gio::ListStore, key: u64) -> Option<TableRow> {
    (0..store.n_items())
        .filter_map(|i| store.item(i).and_downcast::<BoxedAnyObject>())
        .map(|o| o.borrow::<TableRow>().clone())
        .find(|r| r.key == key)
}

/// Make `w` exactly `width` pixels wide, whatever its text or children ask for.
fn fixed_width(w: &impl IsA<gtk::Widget>, width: i32) {
    w.set_size_request(width, -1);
    w.set_hexpand(false);
    w.set_halign(gtk::Align::Fill);
}

/// A label that fills its parent and ellipsizes, instead of asking for the width of its text. (A label with
/// `max_width_chars(1)` inside a start-aligned parent shrinks to one character and shows only "…".)
fn filling_label() -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_xalign(0.0);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l.set_max_width_chars(1);
    l.set_hexpand(true);
    l.set_halign(gtk::Align::Fill);
    l
}

/// A link-style button whose child is a label (the album column).
fn link_button() -> gtk::Button {
    let l = filling_label();
    let b = gtk::Button::new();
    fixed_width(&b, ALBUM_W);
    b.set_child(Some(&l));
    b.add_css_class("flat");
    b.add_css_class("mel-link");
    b.set_cursor_from_name(Some("pointer"));
    b.set_valign(gtk::Align::Center);
    b
}

fn row_widget(ctx: &Ctx, opts: &Rc<TableOpts>, store: &gio::ListStore) -> (gtk::Box, IndexCell) {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.set_margin_top(4);
    b.set_margin_bottom(4);
    b.set_margin_start(12);
    b.set_margin_end(12);

    // The number cell: number / playing icon / play / pause (plan 10.3.1). The row's key is in its
    // widget name (set in `bind`), because rows are recycled.
    let cell = IndexCell::new({
        let (ctx, opts, store, row) = (ctx.clone(), opts.clone(), store.clone(), b.downgrade());
        move |action| {
            let Some(row) = row.upgrade() else { return };
            match action {
                Action::TogglePlayPause => ctx.handle.player(PlayerCommand::TogglePlayPause),
                Action::PlayFrom => {
                    if let Some(r) = row.widget_name().parse().ok().and_then(|k| find_row(&store, k)) {
                        (opts.on_activate)(&r);
                    }
                }
            }
        }
    });
    cell.follow_hover(&b);
    b.append(cell.widget());
    b.append(&artwork::new_art(ART));

    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(None);
    let artists = gtk::Label::new(None);
    artists.add_css_class("mel-subtitle");
    for l in [&title, &artists] {
        l.set_xalign(0.0);
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        l.set_max_width_chars(1);
        text.append(l);
    }
    b.append(&text);

    // The album is a link to its page; its route travels in the button's name (see `bind`).
    let album = link_button();
    {
        let ctx = ctx.clone();
        album.connect_clicked(move |btn| {
            if let Ok(route) = serde_json::from_str::<Route>(&btn.widget_name()) {
                ctx.navigate(route);
            }
        });
    }
    b.append(&album);

    if opts.show_source {
        let source = gtk::Button::new();
        source.add_css_class("flat");
        source.add_css_class("mel-link");
        source.set_cursor_from_name(Some("pointer"));
        fixed_width(&source, SOURCE_W);
        source.set_valign(gtk::Align::Center);
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        inner.set_halign(gtk::Align::Fill);
        let icon = gtk::Image::new();
        let label = filling_label();
        inner.append(&icon);
        inner.append(&label);
        source.set_child(Some(&inner));
        let ctx = ctx.clone();
        source.connect_clicked(move |btn| {
            // The route to go to travels in the button's name (see `bind`).
            if let Ok(route) = serde_json::from_str::<Route>(&btn.widget_name()) {
                ctx.navigate(route);
            }
        });
        b.append(&source);
    }
    let dur = gtk::Label::new(None);
    dur.add_css_class("mel-dim");
    dur.add_css_class("numeric");
    fixed_width(&dur, TIME_W);
    dur.set_xalign(1.0);
    dur.set_valign(gtk::Align::Center);
    b.append(&dur);

    // ⋯ opens the same menu as a right-click; it shows while the row is hovered or focused.
    let more = gtk::Button::from_icon_name("view-more-symbolic");
    more.add_css_class("flat");
    more.add_css_class("mel-icon-button");
    more.add_css_class("mel-row-hover");
    more.set_size_request(MORE_W, -1);
    more.set_valign(gtk::Align::Center);
    more.set_tooltip_text(Some("More actions"));
    more.update_property(&[gtk::accessible::Property::Label("More actions")]);
    let menu_for = {
        let (opts, store, row) = (opts.clone(), store.clone(), b.downgrade());
        move || -> Option<TrackMenu> {
            let key = row.upgrade()?.widget_name().parse().ok()?;
            let r = find_row(&store, key).filter(|r| r.available)?;
            (opts.menu)(&r)
        }
    };
    {
        let (ctx, menu_for) = (ctx.clone(), menu_for.clone());
        more.connect_clicked(move |btn| {
            if let Some(m) = menu_for() {
                track_menu::popup(&ctx, btn, None, m);
            }
        });
    }
    b.append(&more);
    track_menu::attach(ctx, &b, menu_for);

    // Drag a row onto another to reorder. The row's key is in its widget name.
    let drag = gtk::DragSource::new();
    drag.set_actions(gdk::DragAction::MOVE);
    {
        let (opts, row) = (opts.clone(), b.downgrade());
        drag.connect_prepare(move |_, _, _| {
            if !(opts.can_drag)() {
                return None;
            }
            let key: u64 = row.upgrade()?.widget_name().parse().ok()?;
            Some(gdk::ContentProvider::for_value(&key.to_value()))
        });
    }
    b.add_controller(drag);
    let drop = gtk::DropTarget::new(u64::static_type(), gdk::DragAction::MOVE);
    {
        let (opts, row) = (opts.clone(), b.downgrade());
        drop.connect_drop(move |_, value, _, _| {
            let (Ok(from), Some(row)) = (value.get::<u64>(), row.upgrade()) else {
                return false;
            };
            let Ok(to) = row.widget_name().parse::<u64>() else {
                return false;
            };
            (opts.on_drop)(from, to);
            true
        });
    }
    b.add_controller(drop);
    (b, cell)
}

fn bind(
    ctx: &Ctx,
    w: &gtk::Box,
    cell: Option<&IndexCell>,
    row: &TableRow,
    sep: &str,
    playing: bool,
    show_source: bool,
) {
    let kids: Vec<gtk::Widget> = std::iter::successors(w.first_child(), |c| c.next_sibling()).collect();
    // Order: cell, art, text, album, [source], duration, more.
    let art = kids[1].downcast_ref::<gtk::Stack>().unwrap();
    let text = kids[2].downcast_ref::<gtk::Box>().unwrap();
    let album = kids[3].downcast_ref::<gtk::Button>().unwrap();
    let source = show_source.then(|| kids[4].downcast_ref::<gtk::Button>().unwrap());
    let dur = kids[4 + usize::from(show_source)].downcast_ref::<gtk::Label>().unwrap();
    let title = text.first_child().and_downcast::<gtk::Label>().unwrap();
    let artists = title.next_sibling().and_downcast::<gtk::Label>().unwrap();
    let album_label = album.child().and_downcast::<gtk::Label>().unwrap();

    w.set_widget_name(&row.key.to_string());
    if let Some(cell) = cell {
        cell.set(&row.number.to_string(), playing, ctx.play_state.get());
    }

    let track = row.path.as_ref().and_then(|p| ctx.db.track_by_path(p).ok().flatten());
    match &track {
        Some(t) => {
            title.set_text(&t.display_title());
            artists.set_text(&t.meta.artists.join(sep));
            album_label.set_text(t.meta.album.as_deref().unwrap_or_default());
            match &t.album_id {
                Some(id) => {
                    album.set_widget_name(&serde_json::to_string(&Route::Album(id.clone())).unwrap_or_default());
                    album.set_sensitive(true);
                }
                None => {
                    album.set_widget_name("");
                    album.set_sensitive(false);
                }
            }
        }
        None => {
            title.set_text(&row.fallback);
            artists.set_text("");
            album_label.set_text("");
            album.set_widget_name("");
            album.set_sensitive(false);
        }
    }
    let duration = track.as_ref().and_then(|t| t.meta.audio.duration_ms);
    dur.set_text(&duration.map(fmt_clock).unwrap_or_default());
    if let Some(btn) = source {
        // Recycled rows must not keep the previous row's source.
        let inner = btn.child().and_downcast::<gtk::Box>().unwrap();
        let icon = inner.first_child().and_downcast::<gtk::Image>().unwrap();
        let label = icon.next_sibling().and_downcast::<gtk::Label>().unwrap();
        match &row.source {
            Some((name, route)) => {
                label.set_text(name);
                icon.set_icon_name(Some(source_icon(route)));
                icon.set_visible(true);
                btn.set_widget_name(&serde_json::to_string(route).unwrap_or_default());
                btn.set_sensitive(true);
            }
            None => {
                label.set_text("");
                icon.set_visible(false);
                btn.set_widget_name("");
                btn.set_sensitive(false);
            }
        }
    }

    for (on, class) in [(playing, "mel-row-playing"), (!row.available, "mel-row-unavailable")] {
        if on {
            w.add_css_class(class);
        } else {
            w.remove_css_class(class);
        }
    }
    w.set_tooltip_text((!row.available).then_some("This file is missing or on a drive that is not connected"));
    match &row.path {
        Some(p) => artwork::show(&ctx.art, art, ArtworkTarget::Track(p.clone()), 64),
        None => art.set_visible_child_name("none"),
    }
}

/// The icon shown next to a source: the same as its tab in the sidebar.
pub fn source_icon(route: &Route) -> &'static str {
    match route {
        Route::Playlist(_) | Route::Playlists(_) => "view-list-symbolic",
        _ => "media-optical-symbolic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_use_the_sidebar_icons() {
        use melatonin_core::model::AlbumId;
        assert_eq!(
            source_icon(&Route::Album(AlbumId("x".into()))),
            "media-optical-symbolic"
        );
        assert_eq!(
            source_icon(&Route::Playlist(PathBuf::from("/p.m3u8"))),
            "view-list-symbolic"
        );
    }
}
