//! Album page (plan 7.3, first version): header with cover and actions, tracks grouped by disc.
//!
//! Done: header, play/shuffle, open folder, disc grouping, double-click to play, play next / add
//! to queue / add to playlist, current-track highlight. TODO: Set/Reset artwork, Split album,
//! Merge with.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use melatonin_core::model::{Album, AlbumId, PlaybackSource, Track};
use melatonin_service::{ArtworkTarget, Event, LibraryCommand, PlayerCommand};

use crate::ui::artwork;
use crate::ui::ctx::{Ctx, fmt_clock, fmt_total};
use crate::ui::dialogs;
use crate::ui::router::Page;
use crate::ui::views::index_cell::{Action, IndexCell};
use crate::ui::views::track_menu::{self, TrackMenu};
use melatonin_audio::PlayState;

const HEADER_ART: i32 = 384;

pub fn build(ctx: &Ctx, id: &AlbumId) -> Page {
    let album = ctx.db.album(id).ok().flatten();
    let Some(album) = album else {
        let w = adw::StatusPage::builder()
            .icon_name("media-optical-symbolic")
            .title("This album is no longer in your library")
            .description("It may have been moved, deleted, or regrouped after a rescan.")
            .build();
        return Page {
            widget: w.upcast(),
            scroll: None,
        };
    };
    let tracks = ctx.db.album_tracks(id).unwrap_or_default();
    let sep = ctx.artist_separator();
    let source = PlaybackSource::Album {
        id: album.id.clone(),
        title: album.title.clone(),
    };
    // What "play" queues: every available track, in album order.
    let playable: Vec<&Track> = tracks.iter().filter(|t| t.available).collect();
    let items: Rc<Vec<(PathBuf, PlaybackSource)>> =
        Rc::new(playable.iter().map(|t| (t.path.clone(), source.clone())).collect());

    let page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    page.set_margin_top(24);
    page.set_margin_bottom(24);
    page.set_margin_start(24);
    page.set_margin_end(24);
    let head = header(ctx, &album, &tracks, &sep, items.clone());
    page.append(&head);
    if let Some(bar) = problems_bar(ctx, &album, &tracks) {
        page.append(&bar);
    }

    // ---- track list ----
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_activate_on_single_click(false);
    // Row index → index into `items` (None for headers and unavailable tracks).
    let mut row_target: Vec<Option<usize>> = Vec::new();
    let rows: Rc<RefCell<Vec<TrackRowRef>>> = Rc::default();
    let more_width = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    let mut last_disc = None;
    let mut play_index = 0usize;
    let mut on_disc = 0usize;
    for t in &tracks {
        let disc = t.meta.disc_number.unwrap_or(1);
        if last_disc != Some(disc) {
            on_disc = 0;
        }
        on_disc += 1;
        if album.disc_count > 1 && last_disc != Some(disc) {
            last_disc = Some(disc);
            let label = gtk::Label::new(Some(&format!("Disc {disc}")));
            label.add_css_class("mel-subtitle");
            label.set_xalign(0.0);
            label.set_margin_top(12);
            label.set_margin_start(12);
            label.set_margin_bottom(4);
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&label));
            row.set_activatable(false);
            row.set_selectable(false);
            list.append(&row);
            row_target.push(None);
        }
        let start = play_index;
        let on_action = {
            let (ctx, items) = (ctx.clone(), items.clone());
            move |a: Action| match a {
                Action::PlayFrom => ctx.handle.player(PlayerCommand::Play {
                    items: items.to_vec(),
                    start,
                }),
                Action::TogglePlayPause => ctx.handle.player(PlayerCommand::TogglePlayPause),
            }
        };
        let (row, cell, number) = track_row(t, &album, &sep, shown_number(t.meta.track_number, on_disc), on_action);
        list.append(&row);
        if t.available {
            row_target.push(Some(play_index));
            play_index += 1;
            cell.follow_hover(&row);
            let (menu_path, menu_source) = (t.path.clone(), source.clone());
            let build: Rc<dyn Fn() -> Option<TrackMenu>> = Rc::new(move || {
                Some(TrackMenu {
                    path: menu_path.clone(),
                    source: menu_source.clone(),
                    // The page is already that album: no "Go to album".
                    album: None,
                    extra: Vec::new(),
                })
            });
            let b = build.clone();
            track_menu::attach(ctx, &row, move || b());
            // ⋯ opens the same menu as a right-click; it shows while the row is hovered or focused, like the
            // queue and playlist rows.
            if let Some(line) = row.child().and_downcast::<gtk::Box>() {
                let more = gtk::Button::from_icon_name("view-more-symbolic");
                more.add_css_class("flat");
                more.add_css_class("mel-icon-button");
                more.add_css_class("mel-row-hover");
                more.set_valign(gtk::Align::Center);
                more.set_tooltip_text(Some("More actions"));
                more.update_property(&[gtk::accessible::Property::Label("More actions")]);
                let (ctx, build) = (ctx.clone(), build.clone());
                more.connect_clicked(move |btn| {
                    if let Some(m) = build() {
                        track_menu::popup(&ctx, btn, None, m);
                    }
                });
                more_width.add_widget(&more);
                line.append(&more);
            }
            let item = (t.path.clone(), source.clone());
            row.add_controller(crate::ui::dnd::drag_source(move || vec![item.clone()]));
        } else {
            row_target.push(None);
        }
        rows.borrow_mut().push(TrackRowRef {
            path: t.path.clone(),
            row,
            cell,
            number,
        });
    }
    {
        let (ctx, items) = (ctx.clone(), items.clone());
        list.connect_row_activated(move |_, row| {
            if let Some(Some(start)) = row_target.get(row.index() as usize) {
                ctx.handle.player(PlayerCommand::Play {
                    items: items.to_vec(),
                    start: *start,
                });
            }
        });
    }
    // Titles and list as one block: the page's spacing between sections would set the titles apart from their list.
    let tracks_block = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tracks_block.append(&column_titles(&more_width));
    tracks_block.append(&list);
    page.append(&tracks_block);

    // ---- highlight the playing track; the number cell follows playback ----
    let mark = {
        let rows = rows.clone();
        move |current: Option<&PathBuf>, state: PlayState| {
            for r in rows.borrow().iter() {
                let is_current = current == Some(&r.path);
                if is_current {
                    r.row.add_css_class("mel-row-playing");
                } else {
                    r.row.remove_css_class("mel-row-playing");
                }
                r.cell.set(&r.number, is_current, state);
            }
        }
    };
    mark(ctx.now_playing.borrow().as_ref(), ctx.play_state.get());
    {
        let weak = list.downgrade();
        ctx.subscribe(move |ev| {
            if weak.upgrade().is_none() {
                return false;
            }
            if let Event::Player(snap) = ev {
                mark(snap.current.as_ref().map(|e| &e.path), snap.state);
            }
            true
        });
    }

    // "External": the page never asks its pane for the width of its widest row, so the pane cannot clip it on the
    // left. The header stacks instead when the cover leaves the title too little room.
    let scroller = gtk::ScrolledWindow::builder()
        .child(&page)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::External)
        .build();
    {
        let head = head.downgrade();
        scroller.hadjustment().connect_page_size_notify(move |adj| {
            // Not inside this notification: it runs during allocation, and a box changed then kept its old height
            // (the stacked header showed a cover-high gap under the cover, user 2026-12-17).
            let stacked = adj.page_size() > 0.0 && adj.page_size() < STACK_BELOW_PX;
            let head = head.clone();
            gtk::glib::idle_add_local_once(move || {
                if let Some(h) = head.upgrade() {
                    stack_header(&h, stacked);
                }
            });
        });
    }
    Page {
        widget: scroller.clone().upcast(),
        scroll: Some(scroller.vadjustment()),
    }
}

/// The info bar of tag issues and failed audio checks (decision D12). `None` when all is well.
fn problems_bar(ctx: &Ctx, album: &Album, tracks: &[Track]) -> Option<gtk::Widget> {
    let issues = ctx.db.album_issues(&album.id).unwrap_or_default();
    let integrity = ctx.db.album_integrity(&album.id).unwrap_or_default();
    let melatonin_core::issues::BadgeState::Warning { .. } =
        melatonin_core::issues::album_badge_state(&issues, &integrity)
    else {
        return None;
    };
    let mut lines: Vec<String> = issues
        .iter()
        .filter(|i| i.kind != melatonin_core::issues::IssueKind::ConflictingAlbumTagsInFolder)
        .map(|i| format!("Tags: {}", i.detail))
        .collect();
    if integrity.failed + integrity.unreadable > 0 {
        lines.push(format!(
            "Audio: {} track(s) failed the integrity check.",
            integrity.failed + integrity.unreadable
        ));
    }
    let bar = adw::Banner::new(&lines.join("\n"));
    bar.set_button_label(Some("Edit tags…"));
    bar.set_revealed(true);
    let (ctx, title) = (ctx.clone(), album.title.clone());
    let paths: Vec<PathBuf> = tracks.iter().filter(|t| t.available).map(|t| t.path.clone()).collect();
    bar.connect_button_clicked(move |b| crate::ui::tagedit::open(&ctx, b, &title, paths.clone(), None));
    Some(bar.upcast())
}

/// Below this page width the header puts the information under the cover instead of beside it: page margins
/// (2 × 24) + cover (384) + spacing (24) leave the title at least 224 px.
const STACK_BELOW_PX: f64 = 680.0;

/// Cover beside the information (wide) or above it (narrow).
fn stack_header(h: &gtk::Box, stacked: bool) {
    let orientation = if stacked {
        gtk::Orientation::Vertical
    } else {
        gtk::Orientation::Horizontal
    };
    if h.orientation() != orientation {
        h.set_orientation(orientation);
        if let Some(info) = h.last_child() {
            info.set_valign(if stacked { gtk::Align::Start } else { gtk::Align::End });
        }
        // Stacked, the cover lines up with the text under it.
        if let Some(art) = h.first_child() {
            art.set_halign(if stacked { gtk::Align::Start } else { gtk::Align::Center });
        }
    }
}

fn header(
    ctx: &Ctx,
    album: &Album,
    tracks: &[Track],
    sep: &str,
    items: Rc<Vec<(PathBuf, PlaybackSource)>>,
) -> gtk::Box {
    let h = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    let track_count = tracks.len();
    let art = artwork::new_art(HEADER_ART);
    artwork::show(
        &ctx.art,
        &art,
        ArtworkTarget::Album(album.id.clone()),
        HEADER_ART as u32,
    );
    {
        let (ctx, id) = (ctx.clone(), album.id.clone());
        artwork::on_click(&art, move |w| {
            artwork::present_viewer(&ctx.art, w, ArtworkTarget::Album(id.clone()), None)
        });
    }
    h.append(&art);

    let info = gtk::Box::new(gtk::Orientation::Vertical, 6);
    info.set_valign(gtk::Align::End);
    info.set_hexpand(true);
    let title = gtk::Label::new(Some(&album.title));
    title.add_css_class("mel-title-xl");
    title.set_xalign(0.0);
    // Wraps to three lines, then "…" (and the full name on hover). An ellipsized label has no minimum width of its
    // own: a long album name must never make the window wider.
    title.set_wrap(true);
    title.set_lines(3);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.set_tooltip_text(Some(&album.title));
    let artists = gtk::Label::new(Some(&album.artists.join(sep)));
    artists.add_css_class("mel-title");
    artists.set_xalign(0.0);
    artists.set_wrap(true);
    artists.set_lines(2);
    artists.set_ellipsize(gtk::pango::EllipsizeMode::End);
    artists.set_tooltip_text(Some(&album.artists.join(sep)));
    let mut facts = Vec::new();
    if let Some(y) = album.year {
        facts.push(y.to_string());
    }
    facts.push(if track_count == 1 {
        "1 track".to_string()
    } else {
        format!("{track_count} tracks")
    });
    facts.push(fmt_total(album.duration_ms));
    let sub = gtk::Label::new(Some(&facts.join(" · ")));
    sub.add_css_class("mel-dim");
    sub.set_xalign(0.0);
    info.append(&title);
    info.append(&artists);
    info.append(&sub);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_margin_top(12);
    let play = gtk::Button::from_icon_name("media-playback-start-symbolic");
    play.add_css_class("mel-play-button");
    play.add_css_class("circular");
    play.set_tooltip_text(Some("Play album"));
    let shuffle = gtk::Button::from_icon_name("media-playlist-shuffle-symbolic");
    shuffle.add_css_class("circular");
    shuffle.set_tooltip_text(Some("Shuffle album"));
    let more = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("More")
        .build();
    more.add_css_class("circular");
    let open = super::menu_item("Open folder");
    open.add_css_class("flat");
    let add_all = super::menu_item("Add album to playlist…");
    add_all.add_css_class("flat");
    let edit_tags = super::menu_item("Edit tags…");
    edit_tags.add_css_class("flat");
    let check_audio = super::menu_item("Check audio integrity");
    check_audio.add_css_class("flat");
    check_audio.set_tooltip_text(Some("Verify that the audio of these files is intact"));
    let set_cover = super::menu_item("Choose cover image…");
    set_cover.add_css_class("flat");
    let reset_cover = super::menu_item("Use the automatic cover");
    reset_cover.add_css_class("flat");
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu.append(&open);
    menu.append(&add_all);
    menu.append(&edit_tags);
    menu.append(&check_audio);
    menu.append(&set_cover);
    menu.append(&reset_cover);
    let pop = gtk::Popover::new();
    pop.set_child(Some(&menu));
    more.set_popover(Some(&pop));
    for b in [&play, &shuffle] {
        actions.append(b);
    }
    actions.append(&more);
    info.append(&actions);
    h.append(&info);

    {
        let (ctx, pop, album) = (ctx.clone(), pop.clone(), album.clone());
        let paths: Vec<PathBuf> = tracks.iter().filter(|t| t.available).map(|t| t.path.clone()).collect();
        edit_tags.connect_clicked(move |b| {
            pop.popdown();
            crate::ui::tagedit::open(&ctx, b, &album.title, paths.clone(), None);
        });
    }
    {
        let (ctx, pop, id) = (ctx.clone(), pop.clone(), album.id.clone());
        check_audio.connect_clicked(move |_| {
            pop.popdown();
            ctx.handle.verify(melatonin_service::VerifyCommand::Album(id.clone()));
        });
    }
    play.set_sensitive(!items.is_empty());
    shuffle.set_sensitive(!items.is_empty());
    {
        let id = album.id.clone();
        let owns = super::follow_playback(
            ctx,
            &play,
            "Play album",
            move |s| matches!(s, PlaybackSource::Album { id: a, .. } if *a == id),
        );
        let (ctx, items) = (ctx.clone(), items.clone());
        play.connect_clicked(move |_| {
            if owns.get() {
                ctx.handle.player(PlayerCommand::TogglePlayPause);
            } else {
                ctx.handle.player(PlayerCommand::Play {
                    items: items.to_vec(),
                    start: 0,
                });
            }
        });
    }
    {
        let (ctx, items) = (ctx.clone(), items.clone());
        shuffle.connect_clicked(move |_| {
            ctx.handle.player(PlayerCommand::SetShuffle(true));
            ctx.handle.player(PlayerCommand::Play {
                items: items.to_vec(),
                start: gtk::glib::random_int_range(0, items.len().max(1) as i32) as usize,
            });
        });
    }
    {
        let (ctx, items, pop) = (ctx.clone(), items.clone(), pop.clone());
        add_all.connect_clicked(move |b| {
            pop.popdown();
            dialogs::pick_playlist(&ctx, b, items.iter().map(|(p, _)| p.clone()).collect());
        });
    }
    {
        let (ctx, id, art, pop) = (ctx.clone(), album.id.clone(), art.clone(), pop.clone());
        let change = move |image: Option<PathBuf>| {
            let target = ArtworkTarget::Album(id.clone());
            ctx.handle.library(LibraryCommand::SetArtwork {
                kind: "album".into(),
                key: id.as_str().to_string(),
                image,
            });
            // The service answers with LibraryChanged once the new cover is stored.
            let (ctx2, art2) = (ctx.clone(), art.clone());
            ctx.subscribe(move |ev| {
                if matches!(ev, Event::LibraryChanged) {
                    ctx2.art.clear();
                    artwork::show(&ctx2.art, &art2, target.clone(), HEADER_ART as u32);
                    return false;
                }
                art2.root().is_some()
            });
        };
        let change = Rc::new(change);
        let c = change.clone();
        reset_cover.connect_clicked({
            let pop = pop.clone();
            move |_| {
                pop.popdown();
                c(None);
            }
        });
        set_cover.connect_clicked(move |b| {
            pop.popdown();
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Images"));
            for m in ["image/png", "image/jpeg", "image/webp"] {
                filter.add_mime_type(m);
            }
            let chooser = gtk::FileDialog::builder()
                .title("Choose a cover image")
                .default_filter(&filter)
                .build();
            let window = b.root().and_downcast::<gtk::Window>();
            let change = change.clone();
            chooser.open(window.as_ref(), gtk::gio::Cancellable::NONE, move |res| {
                if let Ok(f) = res {
                    change(f.path());
                }
            });
        });
    }
    {
        let dir = album.directory.clone();
        let pop = pop.clone();
        open.connect_clicked(move |b| {
            pop.popdown();
            let launcher = gtk::FileLauncher::new(Some(&gtk::gio::File::for_path(&dir)));
            let window = b.root().and_downcast::<gtk::Window>();
            launcher.launch(window.as_ref(), gtk::gio::Cancellable::NONE, |r| {
                if let Err(e) = r {
                    tracing::warn!("opening the album folder failed: {e}");
                }
            });
        });
    }
    h
}

/// One row of the track list. The index cell (number / playing icon / play / pause) is returned
/// so the page can update it as playback changes.
fn track_row(
    t: &Track,
    album: &Album,
    sep: &str,
    number: String,
    on_action: impl Fn(Action) + 'static,
) -> (gtk::ListBoxRow, IndexCell, String) {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("mel-row");
    if !t.available {
        row.add_css_class("mel-row-unavailable");
        row.set_activatable(false);
    }
    // The row's own padding (`.mel-row`) is the only inset: no extra margins, so the index and the
    // title sit close to the left edge.
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    b.set_margin_top(2);
    b.set_margin_bottom(2);
    let cell = IndexCell::new(on_action);
    cell.set(&number, false, PlayState::Stopped);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(Some(&t.display_title()));
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(&title);
    // Track artists only when they differ from the album's (compilations, features).
    if !t.meta.artists.is_empty() && t.meta.artists != album.artists {
        let a = gtk::Label::new(Some(&t.meta.artists.join(sep)));
        a.add_css_class("mel-subtitle");
        a.set_xalign(0.0);
        a.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&a);
    }
    let dur = gtk::Label::new(Some(&t.meta.audio.duration_ms.map(fmt_clock).unwrap_or_default()));
    dur.add_css_class("mel-dim");
    dur.set_valign(gtk::Align::Center);
    b.append(cell.widget());
    b.append(&text);
    b.append(&dur);
    row.set_child(Some(&b));
    (row, cell, number)
}

/// The number shown for a track: its track-number tag, or else its position on the disc (a single, or a file
/// without the tag, showed no number at all).
fn shown_number(tag: Option<u32>, position_on_disc: usize) -> String {
    tag.map_or_else(|| position_on_disc.to_string(), |n| n.to_string())
}

/// "#", "Title" and "Time" above the track list, aligned with the rows (`track_row`: index cell, spacing 8, title
/// that expands, duration, then the "⋯" button).
fn column_titles(more_width: &gtk::SizeGroup) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    b.add_css_class("mel-row-header");
    let label = |text: &str| {
        let l = gtk::Label::new(Some(text));
        l.add_css_class("mel-dim");
        l.add_css_class("caption-heading");
        l
    };
    let index = label("#");
    index.set_size_request(super::index_cell::WIDTH, -1);
    index.set_xalign(0.5);
    let title = label("Title");
    title.set_xalign(0.0);
    title.set_hexpand(true);
    let time = label("Time");
    time.set_xalign(1.0);
    // The rows end with the "⋯" button that appears on hover: a spacer as wide as that button (`more_width`, a
    // width-only size group, so the header stays one text line tall) keeps "Time" above the durations.
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    more_width.add_widget(&spacer);
    b.append(&index);
    b.append(&title);
    b.append(&time);
    b.append(&spacer);
    b
}

/// What the page keeps of each track row to update it while playing.
struct TrackRowRef {
    path: PathBuf,
    row: gtk::ListBoxRow,
    cell: IndexCell,
    number: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (2026-12-17): a track without a track-number tag showed no number on its album page.
    #[test]
    fn number_falls_back_to_the_position_on_the_disc() {
        assert_eq!(shown_number(Some(7), 1), "7");
        assert_eq!(shown_number(None, 3), "3");
    }
}
