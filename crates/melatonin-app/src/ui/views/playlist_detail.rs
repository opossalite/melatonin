//! Playlist page (plan 7.5): cover mosaic, editable name, play/shuffle, filter and sort, drag to
//! reorder, Delete to remove. Playlists from your library folders are never edited in place: the
//! page shows a banner while there are unapplied changes (kept in an override) and offers to copy
//! them back, save them as a new playlist, or discard them.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::model::{PlaybackSource, SortDirection};
use melatonin_playlists::PlaylistEntry;
use melatonin_service::{ArtworkTarget, Event, PlayerCommand, PlaylistCommand, PlaylistView};

use super::listing::{RowText, SortKey, reorder, view_order};
use super::table::{Table, TableOpts, TableRow};
use super::track_menu::TrackMenu;
use crate::ui::artwork;
use crate::ui::ctx::{Ctx, fmt_total};
use crate::ui::dialogs;
use crate::ui::nav::Route;
use crate::ui::router::Page;

const HEADER_ART: i32 = 192;

/// The loaded playlist plus what was looked up for it, so filtering and sorting do not hit the DB.
#[derive(Default)]
struct State {
    view: Option<PlaylistView>,
    texts: Vec<RowText>,
    /// Entry indices in the order shown.
    order: Vec<usize>,
    total_ms: u64,
}

pub fn build(ctx: &Ctx, path: &Path) -> Page {
    let original = path.to_path_buf();
    let st: Rc<RefCell<State>> = Rc::default();
    let sort: Rc<Cell<(SortKey, SortDirection)>> = Rc::new(Cell::new((SortKey::Custom, SortDirection::Ascending)));
    let query: Rc<RefCell<String>> = Rc::default();
    let can_reorder = {
        let (sort, query) = (sort.clone(), query.clone());
        Rc::new(move || sort.get().0 == SortKey::Custom && query.borrow().is_empty())
    };

    // Removing entries (the Delete key and the row menu).
    let delete: Rc<dyn Fn(Vec<u64>)> = {
        let (ctx, st, original) = (ctx.clone(), st.clone(), original.clone());
        Rc::new(move |keys| {
            let Some(mut entries) = st.borrow().view.as_ref().map(|v| v.playlist.entries.clone()) else {
                return;
            };
            entries.retain(|e| !keys.contains(&e.uid));
            ctx.handle.playlists(PlaylistCommand::Save {
                original: original.clone(),
                entries,
            });
        })
    };

    let table = Table::new(
        ctx,
        TableOpts {
            show_source: false,
            is_playing: {
                let ctx = ctx.clone();
                Rc::new(move |row| row.path.is_some() && *ctx.now_playing.borrow() == row.path)
            },
            can_drag: {
                let f = can_reorder.clone();
                Rc::new(move || f())
            },
            on_drop: {
                let (ctx, st, original) = (ctx.clone(), st.clone(), original.clone());
                Rc::new(move |from, to| {
                    let Some(mut entries) = st.borrow().view.as_ref().map(|v| v.playlist.entries.clone()) else {
                        return;
                    };
                    let (Some(a), Some(b)) = (
                        entries.iter().position(|e| e.uid == from),
                        entries.iter().position(|e| e.uid == to),
                    ) else {
                        return;
                    };
                    reorder(&mut entries, a, b);
                    ctx.handle.playlists(PlaylistCommand::Save {
                        original: original.clone(),
                        entries,
                    });
                })
            },
            on_activate: {
                let (ctx, st) = (ctx.clone(), st.clone());
                Rc::new(move |row| play_from(&ctx, &st.borrow(), Some(row.key)))
            },
            on_delete: delete.clone(),
            menu: {
                let (st, delete) = (st.clone(), delete.clone());
                Rc::new(move |row| {
                    let s = st.borrow();
                    let view = s.view.as_ref()?;
                    let key = row.key;
                    let delete = delete.clone();
                    Some(TrackMenu {
                        path: row.path.clone()?,
                        source: PlaybackSource::Playlist {
                            path: view.playlist.original.clone(),
                            name: view.playlist.name.clone(),
                        },
                        album: None,
                        extra: vec![(
                            "Remove from playlist",
                            Rc::new(move || delete(vec![key])) as Rc<dyn Fn()>,
                        )],
                    })
                })
            },
        },
    );

    // ---- header ----
    let art = artwork::new_art_icon(HEADER_ART, "view-list-symbolic");
    // The playlist and tracks the header cover was last made from (for the enlarged view).
    let art_tracks: Rc<RefCell<(PathBuf, Vec<PathBuf>)>> = Rc::default();
    {
        let (ctx, art_tracks) = (ctx.clone(), art_tracks.clone());
        artwork::on_click(&art, move |w| {
            let (path, tracks) = art_tracks.borrow().clone();
            artwork::present_viewer(&ctx.art, w, ArtworkTarget::Playlist(path), Some(tracks));
        });
    }
    let name = gtk::EditableLabel::new("");
    name.add_css_class("mel-title-xl");
    name.set_tooltip_text(Some("Click to rename"));
    let subtitle = gtk::Label::new(None);
    subtitle.add_css_class("mel-dim");
    subtitle.set_xalign(0.0);
    let play = gtk::Button::from_icon_name("media-playback-start-symbolic");
    play.add_css_class("mel-play-button");
    play.add_css_class("circular");
    play.set_tooltip_text(Some("Play"));
    let shuffle = gtk::Button::from_icon_name("media-playlist-shuffle-symbolic");
    shuffle.add_css_class("circular");
    shuffle.set_tooltip_text(Some("Shuffle"));
    let more = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("More")
        .build();
    more.add_css_class("circular");
    let menu_col = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let menu_pop = gtk::Popover::new();
    menu_pop.set_child(Some(&menu_col));
    more.set_popover(Some(&menu_pop));
    let menu_button = |label: &str| {
        let b = super::menu_item(label);
        menu_col.append(&b);
        b
    };
    let open_location = menu_button("Open file location");
    let save_as = menu_button("Save as new playlist…");
    let delete = menu_button("Delete playlist");
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_margin_top(8);
    for w in [
        play.upcast_ref::<gtk::Widget>(),
        shuffle.upcast_ref(),
        more.upcast_ref(),
    ] {
        actions.append(w);
    }
    let info = gtk::Box::new(gtk::Orientation::Vertical, 4);
    info.set_valign(gtk::Align::End);
    info.set_hexpand(true);
    info.append(&name);
    info.append(&subtitle);
    info.append(&actions);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 20);
    header.set_margin_top(16);
    header.set_margin_start(24);
    header.set_margin_end(24);
    header.append(&art);
    header.append(&info);

    // ---- banners ----
    let banner = |text: &str| {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.add_css_class("mel-card");
        row.set_margin_start(24);
        row.set_margin_end(24);
        row.set_margin_top(8);
        let label = gtk::Label::new(Some(text));
        label.set_wrap(true);
        label.set_xalign(0.0);
        label.set_hexpand(true);
        row.append(&label);
        row.set_visible(false);
        row
    };
    let changed = banner("This playlist was changed in Melatonin. The original file has not been touched.");
    let conflict = banner("The original file changed on disk while you had unsaved changes here.");
    let add_button = |row: &gtk::Box, label: &str| {
        let b = gtk::Button::with_label(label);
        row.append(&b);
        b
    };
    let copy_back = add_button(&changed, "Copy to original");
    let changed_save_new = add_button(&changed, "Save as new playlist");
    let discard = add_button(&changed, "Discard changes");
    let keep_mine = add_button(&conflict, "Keep mine");
    let use_theirs = add_button(&conflict, "Use theirs");
    let conflict_save_new = add_button(&conflict, "Save mine as new");

    // ---- filter and sort ----
    let tools = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    tools.set_margin_start(24);
    tools.set_margin_end(24);
    tools.set_margin_top(12);
    tools.set_margin_bottom(4);
    // The filter is an icon that opens a search box (Ctrl+F too); closing it clears the filter.
    let filter = gtk::SearchEntry::builder()
        .placeholder_text("Filter this playlist")
        .hexpand(true)
        .width_request(260)
        .build();
    let filter_toggle = gtk::ToggleButton::builder()
        .icon_name("system-search-symbolic")
        .tooltip_text("Filter this playlist (Ctrl+F)")
        .css_classes(["flat"])
        .build();
    filter_toggle.update_property(&[gtk::accessible::Property::Label("Filter this playlist")]);
    let filter_reveal = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideRight)
        .child(&filter)
        .build();
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let sort_dd = gtk::DropDown::from_strings(&["Playlist order", "Title", "Artist"]);
    sort_dd.set_tooltip_text(Some("Sort by (drag and drop only works in playlist order)"));
    let reverse = gtk::ToggleButton::builder()
        .icon_name("view-sort-descending-symbolic")
        .tooltip_text("Reverse the order")
        .build();
    reverse.add_css_class("flat");
    tools.append(&filter_toggle);
    tools.append(&filter_reveal);
    tools.append(&spacer);
    tools.append(&sort_dd);
    tools.append(&reverse);

    let loading = adw::StatusPage::builder().title("Loading…").build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    for w in [
        header.upcast_ref::<gtk::Widget>(),
        changed.upcast_ref(),
        conflict.upcast_ref(),
        tools.upcast_ref(),
    ] {
        content.append(w);
    }
    content.append(&table.root);
    let stack = gtk::Stack::new();
    stack.add_named(&loading, Some("loading"));
    stack.add_named(&content, Some("page"));

    // ---- rendering ----
    let render_rows = {
        let (ctx, st, table, sort, query) = (ctx.clone(), st.clone(), table.clone(), sort.clone(), query.clone());
        Rc::new(move || {
            let mut s = st.borrow_mut();
            let Some(view) = &s.view else { return };
            let (key, dir) = sort.get();
            let order = view_order(&s.texts, &query.borrow(), key, dir);
            let numbered = key == SortKey::Custom && query.borrow().is_empty();
            let rows = order
                .iter()
                .enumerate()
                .map(|(n, &i)| {
                    let e = &view.playlist.entries[i];
                    TableRow {
                        key: e.uid,
                        number: if numbered { i + 1 } else { n + 1 },
                        path: e.path.clone(),
                        available: view.available.get(i).copied().unwrap_or(false),
                        fallback: fallback_title(e),
                        source: None,
                    }
                })
                .collect();
            table.set_rows(rows);
            s.order = order;
            let _ = &ctx;
        })
    };
    let render_all = {
        let (ctx, st, art, name, subtitle, play, shuffle, delete, changed, conflict, stack, render_rows) = (
            ctx.clone(),
            st.clone(),
            art.clone(),
            name.clone(),
            subtitle.clone(),
            play.clone(),
            shuffle.clone(),
            delete.clone(),
            changed.clone(),
            conflict.clone(),
            stack.clone(),
            render_rows.clone(),
        );
        Rc::new(move |view: PlaylistView| {
            {
                let mut s = st.borrow_mut();
                let (texts, total) = describe(&ctx, &view);
                s.texts = texts;
                s.total_ms = total;
                s.view = Some(view);
            }
            let s = st.borrow();
            let pl = &s.view.as_ref().unwrap().playlist;
            if !name.is_editing() && name.text() != pl.name {
                name.set_text(&pl.name);
            }
            let missing = s.view.as_ref().unwrap().available.iter().filter(|a| !**a).count();
            let mut facts = vec![match pl.entries.len() {
                1 => "1 track".to_string(),
                n => format!("{n} tracks"),
            }];
            if s.total_ms > 0 {
                facts.push(fmt_total(s.total_ms));
            }
            if missing > 0 {
                facts.push(format!("{missing} missing"));
            }
            if !pl.managed {
                facts.push("from your music folder".into());
            }
            subtitle.set_text(&facts.join(" · "));
            let playable = pl.entries.len() > missing;
            play.set_sensitive(playable);
            shuffle.set_sensitive(playable);
            delete.set_visible(pl.managed);
            conflict.set_visible(pl.conflict);
            changed.set_visible(pl.has_override && !pl.conflict);
            let tracks: Vec<PathBuf> = pl.entries.iter().filter_map(|e| e.path.clone()).collect();
            *art_tracks.borrow_mut() = (pl.original.clone(), tracks.clone());
            artwork::show_with(
                &ctx.art,
                &art,
                ArtworkTarget::Playlist(pl.original.clone()),
                HEADER_ART as u32,
                Some(tracks),
            );
            drop(s);
            render_rows();
            stack.set_visible_child_name("page");
        })
    };

    // ---- wiring ----
    {
        // Open or close the filter box. Closing clears the filter, so no hidden filter hides rows.
        {
            let (reveal, entry) = (filter_reveal.clone(), filter.clone());
            filter_toggle.connect_toggled(move |t| {
                reveal.set_reveal_child(t.is_active());
                if t.is_active() {
                    entry.grab_focus();
                } else {
                    entry.set_text("");
                }
            });
            let toggle = filter_toggle.clone();
            filter.connect_stop_search(move |_| toggle.set_active(false));
            // Ctrl+F opens it from anywhere on the page.
            let shortcuts = gtk::ShortcutController::new();
            shortcuts.set_scope(gtk::ShortcutScope::Local);
            let toggle = filter_toggle.clone();
            shortcuts.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string("<Control>f"),
                Some(gtk::CallbackAction::new(move |_, _| {
                    toggle.set_active(true);
                    gtk::glib::Propagation::Stop
                })),
            ));
            content.add_controller(shortcuts);
        }
        // A click anywhere outside the title ends renaming (clicking blank space does not move focus, so the
        // editable label would stay in edit mode with its caret).
        {
            let name = name.clone();
            let click = gtk::GestureClick::new();
            click.set_propagation_phase(gtk::PropagationPhase::Capture);
            click.connect_pressed(move |g, _, x, y| {
                if !name.is_editing() {
                    return;
                }
                let inside = g
                    .widget()
                    .and_then(|w| w.pick(x, y, gtk::PickFlags::DEFAULT))
                    .is_some_and(|t| t.is_ancestor(&name) || t == *name.upcast_ref::<gtk::Widget>());
                if !inside {
                    name.stop_editing(true);
                }
            });
            content.add_controller(click);
        }
        {
            let (render_rows, query, filter_w) = (render_rows.clone(), query.clone(), filter.clone());
            filter.connect_search_changed(move |_| {
                *query.borrow_mut() = filter_w.text().to_string();
                render_rows();
            });
        }
        let (r, dd, rev, sort) = (render_rows.clone(), sort_dd.clone(), reverse.clone(), sort.clone());
        let apply = Rc::new(move || {
            let key = match dd.selected() {
                1 => SortKey::Title,
                2 => SortKey::Artist,
                _ => SortKey::Custom,
            };
            let dir = if rev.is_active() {
                SortDirection::Descending
            } else {
                SortDirection::Ascending
            };
            sort.set((key, dir));
            r();
        });
        let a = apply.clone();
        sort_dd.connect_selected_notify(move |_| a());
        reverse.connect_toggled(move |_| apply());
    }
    {
        let mine = original.clone();
        let owns = super::follow_playback(
            ctx,
            &play,
            "Play",
            move |s| matches!(s, PlaybackSource::Playlist { path, .. } if *path == mine),
        );
        let (c, s) = (ctx.clone(), st.clone());
        play.connect_clicked(move |_| {
            if owns.get() {
                c.handle.player(PlayerCommand::TogglePlayPause);
            } else {
                play_from(&c, &s.borrow(), None);
            }
        });
        let (c, s) = (ctx.clone(), st.clone());
        shuffle.connect_clicked(move |_| {
            c.handle.player(PlayerCommand::SetShuffle(true));
            play_from(&c, &s.borrow(), None);
        });
    }
    {
        let (ctx, st, original) = (ctx.clone(), st.clone(), original.clone());
        name.connect_editing_notify(move |label| {
            if label.is_editing() {
                return;
            }
            let new = label.text().trim().to_string();
            let Some((old, managed)) = st
                .borrow()
                .view
                .as_ref()
                .map(|v| (v.playlist.name.clone(), v.playlist.managed))
            else {
                return;
            };
            if new.is_empty() {
                label.set_text(&old);
            } else if new != old {
                ctx.handle.playlists(PlaylistCommand::Rename {
                    path: original.clone(),
                    name: new,
                });
                if !managed {
                    // An external playlist keeps its path: reload to show the new name.
                    ctx.handle.playlists(PlaylistCommand::Load(original.clone()));
                }
            }
        });
    }
    {
        let (st, pop) = (st.clone(), menu_pop.clone());
        open_location.connect_clicked(move |b| {
            pop.popdown();
            let Some(file) = st.borrow().view.as_ref().map(|v| v.playlist.backing.clone()) else {
                return;
            };
            let launcher = gtk::FileLauncher::new(Some(&gtk::gio::File::for_path(&file)));
            let window = b.root().and_downcast::<gtk::Window>();
            launcher.open_containing_folder(window.as_ref(), gtk::gio::Cancellable::NONE, |r| {
                if let Err(e) = r {
                    tracing::warn!("showing the playlist file failed: {e}");
                }
            });
        });
    }
    let save_new = {
        let (ctx, st, original) = (ctx.clone(), st.clone(), original.clone());
        Rc::new(move |anchor: &gtk::Button| {
            let Some((entries, name)) = st
                .borrow()
                .view
                .as_ref()
                .map(|v| (v.playlist.entries.clone(), v.playlist.name.clone()))
            else {
                return;
            };
            let (ctx, original) = (ctx.clone(), original.clone());
            dialogs::ask_text(
                anchor,
                "Save as new playlist",
                &format!("{name} (copy)"),
                "Save",
                move |new_name| {
                    ctx.handle.playlists(PlaylistCommand::SaveAsManaged {
                        original: original.clone(),
                        entries: entries.clone(),
                        folder: ctx.managed_dir(),
                        name: new_name,
                    });
                },
            );
        })
    };
    for b in [&changed_save_new, &conflict_save_new] {
        let f = save_new.clone();
        b.connect_clicked(move |b| f(b));
    }
    {
        let (f, pop) = (save_new.clone(), menu_pop.clone());
        save_as.connect_clicked(move |b| {
            pop.popdown();
            f(b);
        });
    }
    {
        let (c, o) = (ctx.clone(), original.clone());
        copy_back.connect_clicked(move |b| {
            let (ctx, original) = (c.clone(), o.clone());
            dialogs::confirm(
                b,
                "Overwrite the original file?",
                "This writes your changes into the playlist file in your music folder. It is the only way Melatonin changes a file there.",
                "Overwrite",
                true,
                move || ctx.handle.playlists(PlaylistCommand::CopyBack(original.clone())),
            );
        });
        let (c, o) = (ctx.clone(), original.clone());
        discard.connect_clicked(move |_| c.handle.playlists(PlaylistCommand::DiscardOverride(o.clone())));
    }
    for (b, keep) in [(&keep_mine, true), (&use_theirs, false)] {
        let (ctx, original) = (ctx.clone(), original.clone());
        b.connect_clicked(move |_| {
            ctx.handle.playlists(PlaylistCommand::ResolveConflict {
                original: original.clone(),
                keep_mine: keep,
            });
        });
    }
    {
        let (ctx, st, original, pop) = (ctx.clone(), st.clone(), original.clone(), menu_pop.clone());
        delete.connect_clicked(move |b| {
            pop.popdown();
            let name = st
                .borrow()
                .view
                .as_ref()
                .map(|v| v.playlist.name.clone())
                .unwrap_or_default();
            let (ctx, original) = (ctx.clone(), original.clone());
            dialogs::confirm(
                b,
                &format!("Delete “{name}”?"),
                "The tracks themselves are not touched.",
                "Delete",
                true,
                move || {
                    let parent = original.parent().map(Path::to_path_buf);
                    ctx.handle.playlists(PlaylistCommand::Delete(original.clone()));
                    // Back to the folder it was in (the top level when that is the managed root).
                    let folder = parent.filter(|p| *p != ctx.managed_dir());
                    ctx.navigate(Route::Playlists(folder));
                },
            );
        });
    }

    // ---- events ----
    {
        let weak = stack.downgrade();
        let (ctx2, original, table, render_all) = (ctx.clone(), original.clone(), table.clone(), render_all.clone());
        ctx.subscribe(move |ev| {
            if weak.upgrade().is_none() {
                return false;
            }
            match ev {
                Event::PlaylistLoaded(v) if v.playlist.original == original => render_all((**v).clone()),
                Event::PlaylistChanged(p) | Event::PlaylistConflict(p) if *p == original => {
                    ctx2.handle.playlists(PlaylistCommand::Load(original.clone()));
                }
                Event::Player(_) => table.refresh(),
                _ => {}
            }
            true
        });
    }
    ctx.handle.playlists(PlaylistCommand::Load(original));

    Page {
        widget: stack.upcast(),
        scroll: Some(table.vadjustment()),
    }
}

/// Play the playlist as currently shown (filter and sort applied), starting at `from` (an entry
/// uid) or the first track. Missing files are skipped.
fn play_from(ctx: &Ctx, s: &State, from: Option<u64>) {
    let Some(view) = &s.view else { return };
    let source = PlaybackSource::Playlist {
        path: view.playlist.original.clone(),
        name: view.playlist.name.clone(),
    };
    let mut items = Vec::new();
    let mut start = 0;
    for &i in &s.order {
        let e = &view.playlist.entries[i];
        let (Some(path), true) = (&e.path, view.available.get(i).copied().unwrap_or(false)) else {
            continue;
        };
        if from == Some(e.uid) {
            start = items.len();
        }
        items.push((path.clone(), source.clone()));
    }
    if !items.is_empty() {
        ctx.handle.player(PlayerCommand::Play { items, start });
    }
}

fn fallback_title(e: &PlaylistEntry) -> String {
    if let Some(x) = &e.extinf
        && !x.title.is_empty()
    {
        return x.title.clone();
    }
    e.location.rsplit(['/', '\\']).next().unwrap_or(&e.location).to_string()
}

/// Text used by the filter/sort for every entry, and the total duration of the known tracks.
fn describe(ctx: &Ctx, view: &PlaylistView) -> (Vec<RowText>, u64) {
    let sep = ctx.artist_separator();
    let mut total = 0;
    let texts = view
        .playlist
        .entries
        .iter()
        .map(|e| {
            let track = e.path.as_ref().and_then(|p| ctx.db.track_by_path(p).ok().flatten());
            match track {
                Some(t) => {
                    total += t.meta.audio.duration_ms.unwrap_or(0);
                    RowText {
                        title: t.display_title(),
                        artists: t.meta.artists.join(&sep),
                        album: t.meta.album.clone().unwrap_or_default(),
                    }
                }
                None => RowText {
                    title: fallback_title(e),
                    ..Default::default()
                },
            }
        })
        .collect();
    (texts, total)
}
