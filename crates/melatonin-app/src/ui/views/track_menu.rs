//! The right-click / ⋯ menu of a song row, shared by the album, playlist and queue pages
//! (plan 10.3.3, 10.3.4). It does not select the row: it acts on the clicked track only.

use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use melatonin_core::model::{AlbumId, PlaybackSource};
use melatonin_service::PlayerCommand;

use crate::ui::ctx::Ctx;
use crate::ui::dialogs;
use crate::ui::nav::Route;

/// A menu entry only one page has: its label and what it does.
pub type MenuAction = (&'static str, Rc<dyn Fn()>);

/// What the menu is about, and the entries only this page has (Remove…).
pub struct TrackMenu {
    pub path: PathBuf,
    pub source: PlaybackSource,
    pub album: Option<AlbumId>,
    pub extra: Vec<MenuAction>,
}

/// The labels of the standard entries for a track (the pure part, tested).
pub fn standard_entries(has_album: bool, show_go_to_album: bool) -> Vec<&'static str> {
    let mut v = vec!["Play next", "Add to queue", "Add to playlist…"];
    if has_album && show_go_to_album {
        v.push("Go to album");
    }
    v
}

/// Pop the menu up over `anchor`, at the pointer (`at`) or under the widget.
pub fn popup(ctx: &Ctx, anchor: &impl IsA<gtk::Widget>, at: Option<(f64, f64)>, menu: TrackMenu) {
    let anchor = anchor.as_ref();
    let pop = gtk::Popover::new();
    pop.set_parent(anchor);
    pop.set_has_arrow(false);
    if let Some((x, y)) = at {
        pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    }
    let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let add = |label: &str, run: Rc<dyn Fn()>| {
        let b = gtk::Button::with_label(label);
        b.add_css_class("flat");
        let pop = pop.clone();
        b.connect_clicked(move |_| {
            pop.popdown();
            run();
        });
        col.append(&b);
    };
    let item = (menu.path.clone(), menu.source.clone());
    for label in standard_entries(menu.album.is_some(), true) {
        let run: Rc<dyn Fn()> = match label {
            "Play next" => {
                let (ctx, item) = (ctx.clone(), item.clone());
                Rc::new(move || ctx.handle.player(PlayerCommand::PlayNext(vec![item.clone()])))
            }
            "Add to queue" => {
                let (ctx, item) = (ctx.clone(), item.clone());
                Rc::new(move || ctx.handle.player(PlayerCommand::AddToQueue(vec![item.clone()])))
            }
            "Add to playlist…" => {
                let (ctx, path, anchor) = (ctx.clone(), menu.path.clone(), anchor.clone());
                Rc::new(move || dialogs::pick_playlist(&ctx, &anchor, vec![path.clone()]))
            }
            _ => {
                let (ctx, id) = (ctx.clone(), menu.album.clone());
                Rc::new(move || {
                    if let Some(id) = &id {
                        ctx.navigate(Route::Album(id.clone()));
                    }
                })
            }
        };
        add(label, run);
    }
    {
        // The track's album siblings are opened too, so numbering has the whole album to work with.
        let (ctx2, path, anchor2) = (ctx.clone(), menu.path.clone(), anchor.clone());
        add(
            "Edit tags…",
            Rc::new(move || {
                let siblings = ctx2
                    .db
                    .track_by_path(&path)
                    .ok()
                    .flatten()
                    .and_then(|t| t.album_id)
                    .and_then(|id| ctx2.db.album_tracks(&id).ok())
                    .map(|v| {
                        v.into_iter()
                            .filter(|t| t.available)
                            .map(|t| t.path)
                            .collect::<Vec<_>>()
                    })
                    .filter(|v| v.contains(&path))
                    .unwrap_or_else(|| vec![path.clone()]);
                let title = melatonin_core::model::file_stem_lossy(&path);
                crate::ui::tagedit::open(&ctx2, &anchor2, &title, siblings, Some(path.clone()));
            }),
        );
    }
    for (label, run) in menu.extra {
        add(label, run);
    }
    pop.set_child(Some(&col));
    pop.connect_closed(|p| {
        let p = p.clone();
        gtk::glib::idle_add_local_once(move || p.unparent());
    });
    pop.popup();
}

/// Builds the menu for a row at click time (rows are recycled); `None` = no menu.
pub type MenuBuilder = Rc<dyn Fn(&super::table::TableRow) -> Option<TrackMenu>>;

/// Right-click on `widget` opens the menu built by `build` (called at click time, so recycled rows
/// always get their current track). `build` returns `None` for rows without a menu.
pub fn attach(ctx: &Ctx, widget: &impl IsA<gtk::Widget>, build: impl Fn() -> Option<TrackMenu> + 'static) {
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    let (ctx, weak) = (ctx.clone(), widget.as_ref().downgrade());
    click.connect_pressed(move |_, _, x, y| {
        let (Some(w), Some(menu)) = (weak.upgrade(), build()) else {
            return;
        };
        popup(&ctx, &w, Some((x, y)), menu);
    });
    widget.add_controller(click);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_to_album_only_for_tracks_with_an_album() {
        assert_eq!(
            standard_entries(true, true),
            ["Play next", "Add to queue", "Add to playlist…", "Go to album"]
        );
        assert_eq!(
            standard_entries(false, true),
            ["Play next", "Add to queue", "Add to playlist…"]
        );
        assert_eq!(standard_entries(true, false).len(), 3);
    }
}
