//! A virtualised track table used by the queue and playlist pages: number, cover, title and
//! artists, album, optional source link, duration. Handles drag-and-drop reordering (by row key),
//! the Delete key and double-click, and reports them through callbacks; the page decides what
//! they mean.
//!
//! Track details come from the library DB on bind (small indexed reads on the UI thread); a
//! file that is not in the library falls back to the text the page supplies.

use std::path::PathBuf;
use std::rc::Rc;

use gtk::glib::BoxedAnyObject;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use melatonin_service::ArtworkTarget;

use crate::ui::artwork;
use crate::ui::ctx::{Ctx, fmt_clock};
use crate::ui::nav::Route;

const ART: i32 = 40;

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
}

#[derive(Clone)]
pub struct Table {
    pub root: gtk::ScrolledWindow,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
}

impl Table {
    pub fn new(ctx: &Ctx, opts: TableOpts) -> Table {
        let store = gio::ListStore::new::<BoxedAnyObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let opts = Rc::new(opts);
        let factory = gtk::SignalListItemFactory::new();
        {
            let (ctx, opts) = (ctx.clone(), opts.clone());
            factory.connect_setup(move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().unwrap();
                item.set_child(Some(&row_widget(&ctx, &opts)));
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
                bind(&ctx, &widget, &row, &sep, (opts.is_playing)(&row));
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
        let table_root = gtk::ScrolledWindow::builder()
            .child(&list)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let table = Table {
            root: table_root,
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
        self.root.vadjustment()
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

fn row_widget(ctx: &Ctx, opts: &Rc<TableOpts>) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.add_css_class("mel-row");
    b.set_margin_top(4);
    b.set_margin_bottom(4);
    b.set_margin_start(12);
    b.set_margin_end(12);

    let num = gtk::Label::new(None);
    num.add_css_class("mel-dim");
    num.set_width_chars(4);
    num.set_xalign(1.0);
    b.append(&num);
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

    let album = gtk::Label::new(None);
    album.add_css_class("mel-dim");
    album.set_xalign(0.0);
    album.set_ellipsize(gtk::pango::EllipsizeMode::End);
    album.set_width_chars(18);
    album.set_max_width_chars(18);
    b.append(&album);

    if opts.show_source {
        let source = gtk::Button::new();
        source.add_css_class("flat");
        source.set_width_request(160);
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
    dur.set_width_chars(6);
    dur.set_xalign(1.0);
    b.append(&dur);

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
    b
}

fn bind(ctx: &Ctx, w: &gtk::Box, row: &TableRow, sep: &str, playing: bool) {
    let mut kids = std::iter::successors(w.first_child(), |c| c.next_sibling());
    let num = kids.next().and_downcast::<gtk::Label>().unwrap();
    let art = kids.next().and_downcast::<gtk::Stack>().unwrap();
    let text = kids.next().and_downcast::<gtk::Box>().unwrap();
    let album = kids.next().and_downcast::<gtk::Label>().unwrap();
    let rest: Vec<gtk::Widget> = kids.collect();
    let title = text.first_child().and_downcast::<gtk::Label>().unwrap();
    let artists = title.next_sibling().and_downcast::<gtk::Label>().unwrap();

    w.set_widget_name(&row.key.to_string());
    num.set_text(&row.number.to_string());

    let track = row.path.as_ref().and_then(|p| ctx.db.track_by_path(p).ok().flatten());
    match &track {
        Some(t) => {
            title.set_text(&t.display_title());
            artists.set_text(&t.meta.artists.join(sep));
            album.set_text(t.meta.album.as_deref().unwrap_or_default());
        }
        None => {
            title.set_text(&row.fallback);
            artists.set_text("");
            album.set_text("");
        }
    }
    let duration = track.as_ref().and_then(|t| t.meta.audio.duration_ms);
    if let Some(dur) = rest.last().and_then(|w| w.downcast_ref::<gtk::Label>()) {
        dur.set_text(&duration.map(fmt_clock).unwrap_or_default());
    }
    if let (Some((label, route)), Some(btn)) = (&row.source, rest.first().and_then(|w| w.downcast_ref::<gtk::Button>()))
    {
        btn.set_label(label);
        btn.set_widget_name(&serde_json::to_string(route).unwrap_or_default());
        if let Some(l) = btn.child().and_downcast::<gtk::Label>() {
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            l.set_xalign(0.0);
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
        Some(p) => artwork::show(&ctx.art, &art, ArtworkTarget::Track(p.clone()), 64),
        None => art.set_visible_child_name("none"),
    }
}
