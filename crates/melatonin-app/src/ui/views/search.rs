//! Search results page (plan 7.9): albums as cards, tracks as rows (play queues the track's album
//! from it), playlists and folders as rows. The page is rebuilt for every query; it reads the
//! index built in the background (`ui/search.rs`) and fills in when a fresh one arrives.

use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::model::PlaybackSource;
use melatonin_service::PlayerCommand;

use super::albums;
use crate::ui::ctx::{Ctx, fmt_clock};
use crate::ui::nav::Route;
use crate::ui::router::Page;
use crate::ui::search::SearchData;

const ALBUMS: usize = 24;
const TRACKS: usize = 50;
const PLAYLISTS: usize = 24;

pub fn build(ctx: &Ctx, query: &str) -> Page {
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(12);
    body.set_margin_bottom(24);
    body.set_margin_start(24);
    body.set_margin_end(24);
    let scroller = gtk::ScrolledWindow::builder()
        .child(&body)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();

    let render = {
        let (ctx, body, query) = (ctx.clone(), body.clone(), query.to_string());
        Rc::new(move || {
            while let Some(c) = body.first_child() {
                body.remove(&c);
            }
            match ctx.search.data() {
                None => body.append(&status("Indexing your library…", "Results appear in a moment.", true)),
                Some(data) => fill(&ctx, &body, &data, &query),
            }
        })
    };
    render();
    ctx.search.ensure(&ctx.handle, ctx.tree.borrow().clone());
    {
        let weak = body.downgrade();
        let render = render.clone();
        ctx.search.on_ready(move || {
            if weak.upgrade().is_none() {
                return false;
            }
            render();
            true
        });
    }
    Page {
        widget: scroller.clone().upcast(),
        scroll: Some(scroller.vadjustment()),
    }
}

fn status(title: &str, description: &str, spinner: bool) -> gtk::Widget {
    let page = adw::StatusPage::builder().title(title).description(description).build();
    if spinner {
        page.set_child(Some(&gtk::Spinner::builder().spinning(true).build()));
    } else {
        page.set_icon_name(Some("edit-find-symbolic"));
    }
    page.upcast()
}

fn heading(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.add_css_class("mel-title");
    l.set_xalign(0.0);
    l.set_margin_top(12);
    l
}

fn fill(ctx: &Ctx, body: &gtk::Box, data: &Rc<SearchData>, query: &str) {
    let found = data.index.search(query, TRACKS);
    if found.albums.is_empty() && found.tracks.is_empty() && found.playlists.is_empty() {
        body.append(&status(
            &format!("No results for “{query}”"),
            "Check the spelling, or try fewer words.",
            false,
        ));
        return;
    }
    let sep = ctx.artist_separator();

    if !found.albums.is_empty() {
        body.append(&heading("Albums"));
        let flow = gtk::FlowBox::new();
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.add_css_class("mel-content");
        flow.set_homogeneous(true);
        flow.set_min_children_per_line(2);
        flow.set_max_children_per_line(12);
        flow.set_activate_on_single_click(true);
        let mut ids = Vec::new();
        for hit in found.albums.iter().take(ALBUMS) {
            let album = &data.albums[hit.handle as usize];
            let card = albums::card();
            albums::add_album_drag(ctx, &card);
            albums::add_album_menu(ctx, &card);
            albums::bind_card(&card, album, &sep, ctx);
            flow.append(&card);
            ids.push(album.id.clone());
        }
        let ctx2 = ctx.clone();
        flow.connect_child_activated(move |_, child| {
            if let Some(id) = ids.get(child.index() as usize) {
                ctx2.navigate(Route::Album(id.clone()));
            }
        });
        body.append(&flow);
    }

    if !found.tracks.is_empty() {
        body.append(&heading("Tracks"));
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(false);
        let hits: Vec<_> = found
            .tracks
            .iter()
            .take(TRACKS)
            .map(|h| data.tracks[h.handle as usize].clone())
            .collect();
        for t in &hits {
            let row = adw::ActionRow::builder()
                .title(glib_escape(&t.title))
                .subtitle(glib_escape(&format!("{} · {}", t.artists.join(&sep), t.album_title)))
                .activatable(true)
                .build();
            let dur = gtk::Label::new(Some(&t.duration_ms.map(fmt_clock).unwrap_or_default()));
            dur.add_css_class("mel-dim");
            row.add_suffix(&dur);
            list.append(&row);
        }
        let ctx2 = ctx.clone();
        list.connect_row_activated(move |_, row| {
            if let Some(t) = hits.get(row.index() as usize) {
                play_in_album(&ctx2, t);
            }
        });
        body.append(&list);
    }

    if !found.playlists.is_empty() {
        body.append(&heading("Playlists"));
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let hits: Vec<_> = found
            .playlists
            .iter()
            .take(PLAYLISTS)
            .map(|h| data.playlists[h.handle as usize].clone())
            .collect();
        for p in &hits {
            let row = adw::ActionRow::builder()
                .title(glib_escape(&p.name))
                .activatable(true)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(if p.is_folder {
                "folder-symbolic"
            } else {
                "view-list-symbolic"
            }));
            list.append(&row);
        }
        let ctx2 = ctx.clone();
        list.connect_row_activated(move |_, row| {
            if let Some(p) = hits.get(row.index() as usize) {
                ctx2.navigate(if p.is_folder {
                    Route::Playlists(Some(p.path.clone()))
                } else {
                    Route::Playlist(p.path.clone())
                });
            }
        });
        body.append(&list);
    }
}

/// `adw::ActionRow` titles and subtitles are Pango markup: text from tags must be escaped.
fn glib_escape(s: &str) -> String {
    gtk::glib::markup_escape_text(s).to_string()
}

/// Play the track's album starting at it; a track without an album plays alone.
fn play_in_album(ctx: &Ctx, t: &crate::ui::search::TrackHit) {
    if let Some(id) = &t.album
        && let Ok(Some(album)) = ctx.db.album(id)
    {
        let source = PlaybackSource::Album {
            id: album.id.clone(),
            title: album.title.clone(),
        };
        let tracks: Vec<PathBuf> = ctx
            .db
            .album_tracks(id)
            .unwrap_or_default()
            .into_iter()
            .filter(|x| x.available)
            .map(|x| x.path)
            .collect();
        if let Some(start) = tracks.iter().position(|p| *p == t.path) {
            let items = tracks.into_iter().map(|p| (p, source.clone())).collect();
            ctx.handle.player(PlayerCommand::Play { items, start });
            return;
        }
    }
    ctx.handle.player(PlayerCommand::Play {
        items: vec![(t.path.clone(), PlaybackSource::Loose)],
        start: 0,
    });
}
