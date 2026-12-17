//! Album grid (plan 7.2): cards with cover, title, artists and year; sort order remembered.

use std::cell::Cell;
use std::rc::Rc;

use gtk::gio;
use gtk::glib::BoxedAnyObject;
use gtk::prelude::*;
use melatonin_core::issues::{BadgeState, album_badge_state};
use melatonin_core::model::{Album, AlbumKind, AlbumSort, SortDirection};
use melatonin_service::{ArtworkTarget, Event};
use melatonin_storage::state_keys;

use crate::ui::artwork;
use crate::ui::ctx::Ctx;
use crate::ui::nav::Route;
use crate::ui::router::Page;

const CARD_ART: i32 = 192;
/// What the filter dropdown offers.
const FILTERS: [&str; 3] = ["All", "Singles", "Needs attention"];

/// The albums a filter keeps. `issues` maps an album to its number of tag issues.
fn apply_filter(
    albums: Vec<Album>,
    filter: usize,
    issues: &std::collections::HashMap<melatonin_core::model::AlbumId, u32>,
) -> Vec<Album> {
    albums
        .into_iter()
        .filter(|a| match filter {
            1 => a.kind == AlbumKind::Single,
            2 => issues.contains_key(&a.id),
            _ => true,
        })
        .collect()
}

const SORTS: [(&str, AlbumSort); 3] = [
    ("Title", AlbumSort::Title),
    ("Artist", AlbumSort::Artist),
    ("Year", AlbumSort::Year),
];

pub fn build(ctx: &Ctx) -> Page {
    let (sort, dir) = ctx
        .db
        .state::<(AlbumSort, SortDirection)>(state_keys::ALBUM_SORT)
        .ok()
        .flatten()
        .unwrap_or((AlbumSort::Artist, SortDirection::Ascending));
    let store = gio::ListStore::new::<BoxedAnyObject>();

    // ---- toolbar: sort ----
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.set_margin_start(16);
    bar.set_margin_end(16);
    bar.set_margin_top(8);
    bar.set_margin_bottom(4);
    // A page title like Playlists and Queue have, with the count beside it.
    let title = gtk::Label::new(Some("Albums"));
    title.add_css_class("mel-title-xl");
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let count = gtk::Label::new(None);
    count.add_css_class("mel-dim");
    count.set_hexpand(true);
    count.set_xalign(0.0);
    count.set_valign(gtk::Align::End);
    count.set_margin_bottom(8);
    let labels: Vec<&str> = SORTS.iter().map(|s| s.0).collect();
    let dropdown = gtk::DropDown::from_strings(&labels);
    dropdown.set_tooltip_text(Some("Sort albums by"));
    dropdown.set_selected(SORTS.iter().position(|s| s.1 == sort).unwrap_or(0) as u32);
    let reverse = gtk::ToggleButton::builder()
        .icon_name("view-sort-descending-symbolic")
        .tooltip_text("Reverse the order")
        .active(dir == SortDirection::Descending)
        .build();
    reverse.add_css_class("flat");
    let filter_dd = gtk::DropDown::from_strings(&FILTERS);
    filter_dd.set_tooltip_text(Some("Show only some albums"));
    for w in [
        filter_dd.upcast_ref::<gtk::Widget>(),
        dropdown.upcast_ref(),
        reverse.upcast_ref(),
    ] {
        w.set_valign(gtk::Align::Center);
    }
    bar.append(&title);
    bar.append(&count);
    bar.append(&filter_dd);
    bar.append(&dropdown);
    bar.append(&reverse);

    // ---- grid ----
    let factory = gtk::SignalListItemFactory::new();
    {
        let drag_ctx = ctx.clone();
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let c = card();
            open_on_click(&drag_ctx, item, &c);
            add_album_drag(&drag_ctx, &c);
            add_album_menu(&drag_ctx, &c);
            item.set_child(Some(&c));
        });
        let sep = ctx.artist_separator();
        let art = ctx.clone();
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let obj = item.item().and_downcast::<BoxedAnyObject>().unwrap();
            let album = obj.borrow::<Album>();
            let card = item.child().and_downcast::<gtk::Box>().unwrap();
            bind_card(&card, &album, &sep, &art);
        });
    }
    // One click selects an album; a double click, or a click on the selected album, opens it; a click anywhere
    // else in the page unselects.
    let selection = gtk::SingleSelection::new(Some(store.clone()));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);
    let grid = gtk::GridView::new(Some(selection.clone()), Some(factory));
    grid.set_min_columns(2);
    grid.set_max_columns(12);
    // Double-click (or Enter) opens an album: with a single click, a double-click also hit the album page (user, 2026-12-13).
    grid.set_single_click_activate(false);
    grid.add_css_class("mel-content");
    {
        let ctx = ctx.clone();
        let store = store.clone();
        grid.connect_activate(move |_, pos| {
            if let Some(obj) = store.item(pos).and_downcast::<BoxedAnyObject>() {
                let id = obj.borrow::<Album>().id.clone();
                ctx.navigate(Route::Album(id));
            }
        });
    }
    let scroller = gtk::ScrolledWindow::builder()
        .child(&grid)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();

    // ---- data ----
    let shown: Rc<Cell<u64>> = Rc::default();
    let refresh = {
        let (ctx, store, count) = (ctx.clone(), store.clone(), count.clone());
        let shown = shown.clone();
        let filter_dd = filter_dd.clone();
        Rc::new(move |sort: AlbumSort, dir: SortDirection| {
            let filter = filter_dd.selected() as usize;
            let issues = if filter == 2 {
                ctx.db.album_issue_counts().unwrap_or_default()
            } else {
                Default::default()
            };
            let albums = apply_filter(ctx.db.albums(sort, dir).unwrap_or_default(), filter, &issues);
            // Skip identical content: replacing the items would reset the scroll position.
            let fingerprint = fingerprint(&albums, sort, dir) ^ ((filter as u64) << 56);
            if shown.get() == fingerprint && store.n_items() as usize == albums.len() {
                return;
            }
            shown.set(fingerprint);
            let items: Vec<BoxedAnyObject> = albums.iter().cloned().map(BoxedAnyObject::new).collect();
            store.splice(0, store.n_items(), &items);
            count.set_text(&match albums.len() {
                0 if filter != 0 => "No albums match this filter.".to_string(),
                0 => "No albums yet. Add a music folder to get started.".to_string(),
                1 => "1 album".to_string(),
                n => format!("{n} albums"),
            });
        })
    };
    refresh(sort, dir);

    let current = Rc::new(Cell::new((sort, dir)));
    let on_sort = {
        let (ctx, refresh, current) = (ctx.clone(), refresh.clone(), current.clone());
        let (dropdown, reverse) = (dropdown.clone(), reverse.clone());
        Rc::new(move || {
            let sort = SORTS[dropdown.selected() as usize % SORTS.len()].1;
            let dir = if reverse.is_active() {
                SortDirection::Descending
            } else {
                SortDirection::Ascending
            };
            current.set((sort, dir));
            ctx.handle.save_ui_state(state_keys::ALBUM_SORT, &(sort, dir));
            refresh(sort, dir);
        })
    };
    {
        let f = on_sort.clone();
        dropdown.connect_selected_notify(move |_| f());
        let f = on_sort.clone();
        filter_dd.connect_selected_notify(move |_| f());
        let f = on_sort.clone();
        reverse.connect_toggled(move |_| f());
    }
    {
        let weak = grid.downgrade();
        let (refresh, current) = (refresh.clone(), current.clone());
        ctx.subscribe(move |ev| {
            if weak.upgrade().is_none() {
                return false;
            }
            if matches!(ev, Event::LibraryChanged) {
                let (s, d) = current.get();
                refresh(s, d);
            }
            true
        });
    }
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&bar);
    root.append(&scroller);
    {
        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (selection, root_w) = (selection.clone(), root.clone());
        click.connect_pressed(move |gesture, _, x, y| {
            let mut in_cell = false;
            // Over an album card (a grid item) the grid selects it itself.
            let mut w = root_w.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(cur) = w {
                in_cell |= cur.css_name() == "child" && cur.parent().is_some_and(|p| p.is::<gtk::GridView>());
                if cur.has_css_class("mel-card") {
                    return;
                }
                w = cur.parent();
            }
            // A click on the gap around a card is "outside": it must not select the card. Clicks on the bar
            // above (sort menu...) are left alone.
            if in_cell {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
            selection.unselect_all();
        });
        root.add_controller(click);
    }
    Page {
        widget: root.upcast(),
        scroll: Some(scroller.vadjustment()),
    }
}

fn fingerprint(albums: &[Album], sort: AlbumSort, dir: SortDirection) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (sort as u8, dir as u8).hash(&mut h);
    for a in albums {
        (
            &a.id,
            &a.title,
            &a.artists,
            a.year,
            a.unavailable,
            a.track_count,
            a.kind.as_str(),
        )
            .hash(&mut h);
    }
    h.finish()
}

/// art / title / artists / year. Children are looked up by position in `bind_card`.
pub fn card() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 4);
    b.add_css_class("mel-card");
    b.set_margin_top(8);
    b.set_margin_bottom(8);
    b.set_margin_start(8);
    b.set_margin_end(8);
    b.set_width_request(CARD_ART);
    b.append(&artwork::new_art(CARD_ART));
    let title = gtk::Label::new(None);
    title.add_css_class("mel-title");
    let artists = gtk::Label::new(None);
    artists.add_css_class("mel-subtitle");
    let year = gtk::Label::new(None);
    year.add_css_class("mel-dim");
    for l in [&title, &artists, &year] {
        // Centered under the cover.
        l.set_xalign(0.5);
        l.set_justify(gtk::Justification::Center);
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        l.set_max_width_chars(1);
        l.set_hexpand(true);
        b.append(l);
    }
    b
}

/// Open a card on click. With `interface.single_click_opens` any single click opens it. Otherwise a click on a card
/// that was already selected opens it (as a double-click does): the first click selects, the next one opens. Only
/// a click that started on a selected card counts, so a double-click on an unselected card still opens it just once
/// (through the grid's own activation). The setting is read at each click, so changing it applies at once.
pub fn open_on_click(ctx: &Ctx, item: &gtk::ListItem, card: &gtk::Box) {
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_PRIMARY);
    let was_selected = Rc::new(Cell::new(false));
    {
        let (ctx, item, was_selected) = (ctx.clone(), item.downgrade(), was_selected.clone());
        click.connect_pressed(move |_, n_press, _, _| {
            // Read before the grid handles the press: the selection is the one from before this click.
            let opens = ctx.single_click_opens() || item.upgrade().is_some_and(|i| i.is_selected());
            was_selected.set(n_press == 1 && opens);
        });
    }
    let item = item.downgrade();
    click.connect_released(move |g, n_press, _, _| {
        if n_press == 1
            && was_selected.take()
            && let Some(item) = item.upgrade()
            && let Some(grid) = g.widget().and_then(|w| w.ancestor(gtk::GridView::static_type()))
        {
            // The grid's own activation, so it opens exactly as a double-click does.
            grid.emit_by_name::<()>("activate", &[&item.position()]);
        }
    });
    card.add_controller(click);
}

/// Let a card be dragged onto the queue or a playlist. The card is recycled for other albums,
/// so the album is looked up from the card when the drag starts (`bind_card` names it).
pub fn add_album_drag(ctx: &Ctx, card: &gtk::Box) {
    let (ctx, weak) = (ctx.clone(), card.downgrade());
    card.add_controller(crate::ui::dnd::drag_source(move || {
        let Some(card) = weak.upgrade() else { return Vec::new() };
        let id = melatonin_core::model::AlbumId(card.widget_name().to_string());
        let Some(album) = ctx.db.album(&id).ok().flatten() else {
            return Vec::new();
        };
        let source = melatonin_core::model::PlaybackSource::Album {
            id: album.id.clone(),
            title: album.title.clone(),
        };
        ctx.db
            .album_tracks(&id)
            .unwrap_or_default()
            .into_iter()
            .filter(|t| t.available)
            .map(|t| (t.path, source.clone()))
            .collect()
    }));
}

/// Right-click (or a long press) on a card: Play, Add to queue, Edit tags…. Like the drag, it looks the album up
/// when it is used, because the card is recycled for other albums.
pub fn add_album_menu(ctx: &Ctx, card: &gtk::Box) {
    let open_menu = {
        let (ctx, weak) = (ctx.clone(), card.downgrade());
        move |x: f64, y: f64| {
            let Some(card) = weak.upgrade() else { return };
            let id = melatonin_core::model::AlbumId(card.widget_name().to_string());
            let Some(album) = ctx.db.album(&id).ok().flatten() else {
                return;
            };
            let tracks: Vec<_> = ctx
                .db
                .album_tracks(&id)
                .unwrap_or_default()
                .into_iter()
                .filter(|t| t.available)
                .collect();
            let source = melatonin_core::model::PlaybackSource::Album {
                id: album.id.clone(),
                title: album.title.clone(),
            };
            let items: Vec<_> = tracks.iter().map(|t| (t.path.clone(), source.clone())).collect();
            let paths: Vec<std::path::PathBuf> = tracks.iter().map(|t| t.path.clone()).collect();

            let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let pop = gtk::Popover::new();
            pop.set_child(Some(&col));
            pop.set_parent(&card);
            pop.set_has_arrow(false);
            pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            let entry = |label: &str, run: Rc<dyn Fn(&gtk::Widget)>| {
                let b = super::menu_item(label);
                b.set_sensitive(!items.is_empty());
                let pop = pop.clone();
                b.connect_clicked(move |b| {
                    pop.popdown();
                    run(b.upcast_ref());
                });
                col.append(&b);
            };
            {
                let (ctx, items) = (ctx.clone(), items.clone());
                entry(
                    "Play",
                    Rc::new(move |_| {
                        ctx.handle.player(melatonin_service::PlayerCommand::Play {
                            items: items.clone(),
                            start: 0,
                        })
                    }),
                );
            }
            {
                let (ctx, items) = (ctx.clone(), items.clone());
                entry(
                    "Add to queue",
                    Rc::new(move |_| {
                        ctx.handle
                            .player(melatonin_service::PlayerCommand::AddToQueue(items.clone()))
                    }),
                );
            }
            {
                let (ctx, title) = (ctx.clone(), album.title.clone());
                entry(
                    "Edit tags…",
                    Rc::new(move |w| crate::ui::tagedit::open(&ctx, w, &title, paths.clone(), None)),
                );
            }
            pop.connect_closed(|p| {
                let p = p.clone();
                gtk::glib::idle_add_local_once(move || p.unparent());
            });
            pop.popup();
        }
    };
    let open_menu = Rc::new(open_menu);
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    {
        let open_menu = open_menu.clone();
        click.connect_pressed(move |_, _, x, y| open_menu(x, y));
    }
    card.add_controller(click);
    let press = gtk::GestureLongPress::new();
    press.connect_pressed(move |_, x, y| open_menu(x, y));
    card.add_controller(press);
}

pub fn bind_card(card: &gtk::Box, album: &Album, sep: &str, ctx: &Ctx) {
    card.set_widget_name(album.id.as_str());
    let art = card.first_child().and_downcast::<gtk::Stack>().unwrap();
    let title = art.next_sibling().and_downcast::<gtk::Label>().unwrap();
    let artists = title.next_sibling().and_downcast::<gtk::Label>().unwrap();
    let year = artists.next_sibling().and_downcast::<gtk::Label>().unwrap();
    title.set_text(&album.title);
    title.set_tooltip_text(Some(&album.title));
    artists.set_text(&album.artists.join(sep));
    let mut bits: Vec<String> = album.year.map(|y| y.to_string()).into_iter().collect();
    if album.kind == AlbumKind::Single {
        bits.push("Single".into());
    }
    let issues = ctx.db.album_issues(&album.id).unwrap_or_default();
    let integrity = ctx.db.album_integrity(&album.id).unwrap_or_default();
    let mut tip: Vec<String> = issues.iter().map(|i| i.detail.clone()).collect();
    if integrity.failed + integrity.unreadable > 0 {
        tip.push(format!(
            "{} track(s) failed the audio check.",
            integrity.failed + integrity.unreadable
        ));
    }
    if let BadgeState::Warning {
        tag_issues,
        integrity_problems,
    } = album_badge_state(&issues, &integrity)
    {
        bits.push(format!("⚠ {}", tag_issues as u32 + integrity_problems));
    }
    year.set_text(&bits.join(" · "));
    year.set_tooltip_text((!tip.is_empty()).then(|| tip.join("\n")).as_deref());
    if album.unavailable {
        card.add_css_class("mel-row-unavailable");
    } else {
        card.remove_css_class("mel-row-unavailable");
    }
    artwork::show(&ctx.art, &art, ArtworkTarget::Album(album.id.clone()), CARD_ART as u32);
}
