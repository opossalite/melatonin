//! Queue page (plan 7.6): what plays next, with a Source column that links back to the album or
//! playlist each entry came from. Double-click jumps to an entry, drag reorders, Delete removes
//! the selected entries, "Clear" empties the queue.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::model::PlaybackSource;
use melatonin_core::queue::QueueEntry;
use melatonin_service::{Event, PlayerCommand};

use super::table::{Table, TableOpts, TableRow};
use super::track_menu::TrackMenu;
use crate::ui::ctx::Ctx;
use crate::ui::nav::Route;
use crate::ui::router::Page;

/// Queue entries for files dropped on the queue: audio files only, each attached to its album
/// when the library knows it (so the Source column can link to it), else `Loose`. Folders are
/// ignored: reading them would block the UI.
fn dropped_items(
    paths: &[PathBuf],
    album_of: impl Fn(&Path) -> Option<(melatonin_core::model::AlbumId, String)>,
) -> Vec<(PathBuf, PlaybackSource)> {
    paths
        .iter()
        .filter(|p| melatonin_library::metadata::is_audio_file(p))
        .map(|p| {
            let source = match album_of(p) {
                Some((id, title)) => PlaybackSource::Album { id, title },
                None => PlaybackSource::Loose,
            };
            (p.clone(), source)
        })
        .collect()
}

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
            menu: {
                let ctx = ctx.clone();
                Rc::new(move |row| {
                    let entry = ctx.queue.borrow().0.iter().find(|e| e.id == row.key).cloned()?;
                    let album = ctx
                        .db
                        .track_by_path(&entry.path)
                        .ok()
                        .flatten()
                        .and_then(|t| t.album_id);
                    let (remove_ctx, id) = (ctx.clone(), entry.id);
                    Some(TrackMenu {
                        path: entry.path,
                        source: entry.source,
                        album,
                        extra: vec![(
                            "Remove from queue",
                            Rc::new(move || remove_ctx.handle.player(PlayerCommand::Remove(id))) as Rc<dyn Fn()>,
                        )],
                    })
                })
            },
        },
    );

    // ---- header ----
    // Title on the left, actions on the right; when the page is too narrow for both, the actions wrap onto a
    // second line instead of being cut off.
    let bar = adw::WrapBox::builder()
        .child_spacing(8)
        .line_spacing(4)
        .justify(adw::JustifyMode::Spread)
        .build();
    bar.set_margin_start(16);
    bar.set_margin_end(16);
    bar.set_margin_top(8);
    bar.set_margin_bottom(4);
    let title = gtk::Label::new(Some("Queue"));
    title.add_css_class("mel-title-xl");
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let count = gtk::Label::new(None);
    count.add_css_class("mel-dim");
    count.set_hexpand(true);
    count.set_xalign(0.0);
    count.set_valign(gtk::Align::End);
    // Sits on the title's baseline, like the albums count.
    count.set_margin_bottom(8);
    let clear = gtk::Button::with_label("Clear queue");
    clear.add_css_class("flat");
    clear.set_valign(gtk::Align::Center);
    {
        let ctx = ctx.clone();
        clear.connect_clicked(move |_| ctx.handle.player(PlayerCommand::Clear));
    }
    let stop_after = gtk::ToggleButton::builder()
        .label("Stop after this track")
        .tooltip_text("Stop when the playing track ends")
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    let syncing = Rc::new(std::cell::Cell::new(false));
    {
        let (ctx, syncing) = (ctx.clone(), syncing.clone());
        stop_after.connect_toggled(move |b| {
            if !syncing.get() {
                ctx.handle.player(PlayerCommand::StopAfterCurrent(b.is_active()));
            }
        });
    }
    let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    heading.append(&title);
    heading.append(&count);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_valign(gtk::Align::Center);
    actions.append(&stop_after);
    actions.append(&clear);
    bar.append(&heading);
    bar.append(&actions);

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
        let (stop_after, syncing) = (stop_after.clone(), syncing.clone());
        ctx.subscribe(move |ev| {
            if weak.upgrade().is_none() {
                return false;
            }
            if let Event::Player(snap) = ev {
                syncing.set(true);
                stop_after.set_active(snap.stop_after_current);
                stop_after.set_sensitive(snap.current.is_some());
                syncing.set(false);
            }
            if matches!(ev, Event::Queue { .. } | Event::Player(_)) {
                refresh();
            }
            true
        });
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    // Audio files dropped from a file manager are appended (they are only read, never moved).
    {
        let ctx = ctx.clone();
        let drop = gtk::DropTarget::new(gtk::gdk::FileList::static_type(), gtk::gdk::DragAction::COPY);
        drop.connect_drop(move |_, value, _, _| {
            let Ok(list) = value.get::<gtk::gdk::FileList>() else {
                return false;
            };
            let paths: Vec<PathBuf> = list.files().iter().filter_map(|f| f.path()).collect();
            let items = dropped_items(&paths, |p| {
                let t = ctx.db.track_by_path(p).ok().flatten()?;
                let album = ctx.db.album(&t.album_id?).ok().flatten()?;
                Some((album.id, album.title))
            });
            if items.is_empty() {
                return false;
            }
            ctx.handle.player(PlayerCommand::AddToQueue(items));
            true
        });
        root.add_controller(drop);
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_core::model::AlbumId;

    #[test]
    fn dropped_files_keep_only_audio_and_link_known_albums() {
        let known = PathBuf::from("/m/a/01.flac");
        let paths = vec![
            known.clone(),
            PathBuf::from("/x/notes.txt"),
            PathBuf::from("/x/loose.MP3"),
            PathBuf::from("/x/folder"),
        ];
        let id = AlbumId("abc".into());
        let items = dropped_items(&paths, |p| (p == known).then(|| (id.clone(), "Album".to_string())));
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0].1, PlaybackSource::Album { title, .. } if title == "Album"));
        assert_eq!(items[1], (PathBuf::from("/x/loose.MP3"), PlaybackSource::Loose));
    }
}
