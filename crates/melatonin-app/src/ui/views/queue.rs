//! Queue page (plan 7.6): what plays next, with a Source column that links back to the album or
//! playlist each entry came from. Double-click jumps to an entry, drag reorders, Delete removes
//! the selected entries, "Clear" empties the queue.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::model::PlaybackSource;
use melatonin_core::queue::QueueEntry;
use melatonin_service::{Event, PlayerCommand};

use super::table::{Table, TableOpts, TableRow};
use crate::ui::ctx::Ctx;
use crate::ui::nav::Route;
use crate::ui::router::Page;

pub fn build(ctx: &Ctx) -> Page {
    let table = Table::new(
        ctx,
        TableOpts {
            show_source: true,
            is_playing: {
                let ctx = ctx.clone();
                Rc::new(move |row| {
                    let q = ctx.queue.borrow();
                    q.1.and_then(|i| q.0.get(i)).is_some_and(|e| e.id == row.key)
                })
            },
            can_drag: Rc::new(|| true),
            on_drop: {
                let ctx = ctx.clone();
                Rc::new(move |from, to| {
                    let target = ctx.queue.borrow().0.iter().position(|e| e.id == to);
                    if let Some(to) = target {
                        ctx.handle.player(PlayerCommand::Move { id: from, to });
                    }
                })
            },
            on_activate: {
                let ctx = ctx.clone();
                Rc::new(move |row| ctx.handle.player(PlayerCommand::JumpTo(row.key)))
            },
            on_delete: {
                let ctx = ctx.clone();
                Rc::new(move |keys| {
                    for id in keys {
                        ctx.handle.player(PlayerCommand::Remove(id));
                    }
                })
            },
        },
    );

    // ---- header ----
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.set_margin_start(16);
    bar.set_margin_end(16);
    bar.set_margin_top(8);
    bar.set_margin_bottom(4);
    let title = gtk::Label::new(Some("Queue"));
    title.add_css_class("mel-title-xl");
    let count = gtk::Label::new(None);
    count.add_css_class("mel-dim");
    count.set_hexpand(true);
    count.set_xalign(0.0);
    count.set_valign(gtk::Align::End);
    let clear = gtk::Button::with_label("Clear queue");
    clear.add_css_class("flat");
    {
        let ctx = ctx.clone();
        clear.connect_clicked(move |_| ctx.handle.player(PlayerCommand::Clear));
    }
    bar.append(&title);
    bar.append(&count);
    bar.append(&clear);

    let empty = adw::StatusPage::builder()
        .icon_name("media-playlist-consecutive-symbolic")
        .title("The queue is empty")
        .description("Play an album or a playlist, or use “Add to queue” on a track.")
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&table.root, Some("table"));
    stack.add_named(&empty, Some("empty"));

    // Entry ids last shown: when only the current entry moved, rebinding is enough and the scroll
    // position is kept.
    let shown: Rc<RefCell<Vec<u64>>> = Rc::default();
    let refresh = {
        let (ctx, table, stack, count, clear, shown) = (
            ctx.clone(),
            table.clone(),
            stack.clone(),
            count.clone(),
            clear.clone(),
            shown.clone(),
        );
        Rc::new(move || {
            let q = ctx.queue.borrow();
            let ids: Vec<u64> = q.0.iter().map(|e| e.id).collect();
            if *shown.borrow() != ids {
                table.set_rows(q.0.iter().enumerate().map(|(i, e)| row(i, e)).collect());
                *shown.borrow_mut() = ids;
            } else {
                table.refresh();
            }
            count.set_text(&match q.0.len() {
                0 => String::new(),
                1 => "1 track".to_string(),
                n => format!("{n} tracks"),
            });
            clear.set_sensitive(!q.0.is_empty());
            stack.set_visible_child_name(if q.0.is_empty() { "empty" } else { "table" });
        })
    };
    refresh();
    {
        let weak = stack.downgrade();
        let refresh = refresh.clone();
        ctx.subscribe(move |ev| {
            if weak.upgrade().is_none() {
                return false;
            }
            if matches!(ev, Event::Queue { .. } | Event::Player(_)) {
                refresh();
            }
            true
        });
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&bar);
    root.append(&stack);
    Page {
        widget: root.upcast(),
        scroll: Some(table.vadjustment()),
    }
}

fn row(i: usize, e: &QueueEntry) -> TableRow {
    let source = match &e.source {
        PlaybackSource::Album { id, title } => Some((title.clone(), Route::Album(id.clone()))),
        PlaybackSource::Playlist { path, name } => Some((name.clone(), Route::Playlist(path.clone()))),
        PlaybackSource::Loose => None,
    };
    TableRow {
        key: e.id,
        number: i + 1,
        path: Some(e.path.clone()),
        available: true,
        fallback: e
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        source,
    }
}
