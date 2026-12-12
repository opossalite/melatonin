//! Manual album corrections from the album page (spec §5, plan 7.3): split some tracks into
//! their own album, or merge this album with another. The work is done by the library service
//! (`LibraryCommand::SplitAlbum` / `MergeAlbums`); these are only the dialogs. Corrections are
//! stored in Melatonin's database, never in the music files, and can be undone with
//! "Undo my corrections" (`ResetAlbum`).

use std::path::PathBuf;

use adw::prelude::*;
use melatonin_core::model::{Album, AlbumId, AlbumSort, SortDirection, Track};
use melatonin_service::{Event, LibraryCommand};

use crate::ui::ctx::Ctx;
use crate::ui::nav::Route;

const MAX_CANDIDATES: usize = 50;

/// Albums offered for merging: not `exclude`, matching every word of `query` in the title or
/// artists (case-insensitive), at most `limit`. Albums with the same title come first: they are
/// the usual reason to merge (an edition split by different tags).
pub fn merge_candidates<'a>(albums: &'a [Album], exclude: &Album, query: &str, limit: usize) -> Vec<&'a Album> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let same = |a: &Album| a.title.to_lowercase() == exclude.title.to_lowercase();
    let mut out: Vec<&Album> = albums
        .iter()
        .filter(|a| a.id != exclude.id)
        .filter(|a| {
            let hay = format!("{} {}", a.title, a.artists.join(" ")).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .collect();
    out.sort_by_key(|a| !same(a)); // stable: keeps the library order within each group
    out.truncate(limit);
    out
}

/// After a correction the album has a new id: follow one of its tracks to wherever it went.
fn follow_track(ctx: &Ctx, track: PathBuf) {
    let ctx2 = ctx.clone();
    ctx.subscribe(move |ev| {
        if !matches!(ev, Event::LibraryChanged) {
            return true;
        }
        if let Some(id) = ctx2.db.track_by_path(&track).ok().flatten().and_then(|t| t.album_id) {
            ctx2.navigate(Route::Album(id));
        }
        false
    });
}

pub fn split_dialog(ctx: &Ctx, anchor: &impl IsA<gtk::Widget>, album: &AlbumId, tracks: &[Track]) {
    let dialog = adw::AlertDialog::new(
        Some("Split album"),
        Some("The tracks you tick become an album of their own. Your files are not changed."),
    );
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    let mut checks = Vec::new();
    for t in tracks {
        let check = gtk::CheckButton::new();
        let row = adw::ActionRow::builder()
            .title(gtk::glib::markup_escape_text(&t.display_title()))
            .activatable_widget(&check)
            .build();
        row.add_prefix(&check);
        list.append(&row);
        checks.push((check, t.path.clone()));
    }
    let scroller = gtk::ScrolledWindow::builder()
        .child(&list)
        .min_content_height(200)
        .max_content_height(420)
        .propagate_natural_height(true)
        .build();
    dialog.set_extra_child(Some(&scroller));
    dialog.add_responses(&[("cancel", "Cancel"), ("split", "Split")]);
    dialog.set_response_appearance("split", adw::ResponseAppearance::Suggested);
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("split", false);
    // Splitting nothing, or everything, changes nothing: only allow a real split.
    let total = checks.len();
    for (c, _) in &checks {
        let (d, all) = (
            dialog.clone(),
            checks.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>(),
        );
        c.connect_toggled(move |_| {
            let n = all.iter().filter(|c| c.is_active()).count();
            d.set_response_enabled("split", n > 0 && n < total);
        });
    }
    let (ctx, album) = (ctx.clone(), album.clone());
    dialog.connect_response(Some("split"), move |_, _| {
        let chosen: Vec<PathBuf> = checks
            .iter()
            .filter(|(c, _)| c.is_active())
            .map(|(_, p)| p.clone())
            .collect();
        if let Some(first) = chosen.first() {
            follow_track(&ctx, first.clone());
        }
        ctx.handle.library(LibraryCommand::SplitAlbum {
            album: album.clone(),
            track_paths: chosen,
        });
    });
    dialog.present(Some(anchor));
}

pub fn merge_dialog(ctx: &Ctx, anchor: &impl IsA<gtk::Widget>, album: &Album, first_track: Option<PathBuf>) {
    let all = ctx
        .db
        .albums(AlbumSort::Title, SortDirection::Ascending)
        .unwrap_or_default();
    let dialog = adw::AlertDialog::new(
        Some("Merge with another album"),
        Some("Both albums become one. Your files are not changed."),
    );
    let search = gtk::SearchEntry::builder().placeholder_text("Find an album").build();
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    let scroller = gtk::ScrolledWindow::builder()
        .child(&list)
        .min_content_height(200)
        .max_content_height(420)
        .propagate_natural_height(true)
        .build();
    let col = gtk::Box::new(gtk::Orientation::Vertical, 8);
    col.append(&search);
    col.append(&scroller);
    dialog.set_extra_child(Some(&col));
    dialog.add_response("cancel", "Cancel");
    dialog.set_close_response("cancel");

    let shown: std::rc::Rc<std::cell::RefCell<Vec<AlbumId>>> = Default::default();
    let fill = {
        let (list, shown, all, me) = (list.clone(), shown.clone(), all, album.clone());
        move |q: &str| {
            list.remove_all();
            let found = merge_candidates(&all, &me, q, MAX_CANDIDATES);
            *shown.borrow_mut() = found.iter().map(|a| a.id.clone()).collect();
            for a in found {
                let mut sub = a.artists.join(", ");
                if let Some(y) = a.year {
                    sub = format!("{sub} · {y}");
                }
                sub = format!("{sub} · {} tracks", a.track_count);
                let row = adw::ActionRow::builder()
                    .title(gtk::glib::markup_escape_text(&a.title))
                    .subtitle(gtk::glib::markup_escape_text(&sub))
                    .activatable(true)
                    .build();
                list.append(&row);
            }
        }
    };
    fill("");
    search.connect_search_changed(move |e| fill(e.text().as_str()));
    let (ctx, me, d) = (ctx.clone(), album.id.clone(), dialog.clone());
    list.connect_row_activated(move |_, row| {
        let Some(other) = shown.borrow().get(row.index() as usize).cloned() else {
            return;
        };
        if let Some(t) = first_track.clone() {
            follow_track(&ctx, t);
        }
        ctx.handle.library(LibraryCommand::MergeAlbums {
            albums: vec![me.clone(), other],
        });
        d.close();
    });
    dialog.present(Some(anchor));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn album(id: &str, title: &str, artist: &str) -> Album {
        Album {
            id: AlbumId(id.into()),
            title: title.into(),
            artists: vec![artist.into()],
            year: None,
            directory: PathBuf::new(),
            track_count: 1,
            disc_count: 1,
            duration_ms: 0,
            is_compilation: false,
            unavailable: false,
        }
    }

    #[test]
    fn same_title_albums_come_first_and_self_is_left_out() {
        let me = album("1", "Blue", "A");
        let all = vec![
            album("0", "Another", "A"),
            me.clone(),
            album("2", "Blue", "A"),
            album("3", "Green", "B"),
        ];
        let ids = |v: Vec<&Album>| v.iter().map(|a| a.id.0.clone()).collect::<Vec<_>>();
        assert_eq!(ids(merge_candidates(&all, &me, "", 10)), ["2", "0", "3"]);
        assert_eq!(ids(merge_candidates(&all, &me, "b GREEN", 10)), ["3"]);
        assert_eq!(merge_candidates(&all, &me, "", 1).len(), 1);
    }
}
