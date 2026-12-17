//! Main window: top bar, three resizable panels, spectrum, playback bar.
//!
//! ┌──────────────── topbar: ◀ ▶  [ search ]                        ⚙ ┐
//! │ sidebar │            content (Gtk.Stack)           │ now playing │
//! │ Albums  │                                          │  artwork    │
//! │ Playl.  │                                          │  info       │
//! │ Queue   │                                          │  lyrics     │
//! ├─────────┴──────────────────────────────────────────┴─────────────┤
//! │ spectrum                                                         │
//! │ playbar: art title/artist │ ⏮ ⏯ ⏭  waveform seek │ ⏹ 🔀 🔁 out vol │
//! └──────────────────────────────────────────────────────────────────┘
//!
//! STATUS: layout, panel toggles, navigation (history, back/forward, mouse buttons, restore),
//! the album grid, album/playlist/queue/search pages, the now-playing panel, the playbar with
//! waveform seek bar, layout persistence, live config reload, settings and shortcuts are wired;
//! views are all built; see docs/IMPLEMENTATION_PLAN.md for what is still open (phase 7.11/7.12, 8.4 tray).

use adw::prelude::*;
use melatonin_service::{ArtworkTarget, Event, ServiceHandle};

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use melatonin_storage::state_keys;

use super::Shared;
use super::ctx::Ctx;
use super::nav::{Nav, Route};
use super::playbar::Playbar;
use super::router::Router;

/// Icon size in the sidebar rail.
const RAIL_ICON: i32 = 28;
use super::spectrum::Spectrum;
use super::views;

pub fn build(
    app: &adw::Application,
    state: Shared,
    handle: ServiceHandle,
    events: async_channel::Receiver<Event>,
    initial_toasts: Vec<String>,
) {
    let saved_layout: super::layout::Layout = {
        let db = handle.open_reader().ok();
        db.and_then(|db| db.state(melatonin_storage::state_keys::LAYOUT).ok().flatten())
            .unwrap_or_default()
    };
    let saved_layout = saved_layout.sanitized();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Melatonin")
        .default_width(saved_layout.window_width)
        .default_height(saved_layout.window_height)
        .maximized(saved_layout.maximized)
        .width_request(super::layout::MIN_WINDOW_WIDTH)
        .height_request(super::layout::MIN_WINDOW_HEIGHT)
        .build();
    let toasts = adw::ToastOverlay::new();

    // ---- top bar ----
    let header = adw::HeaderBar::new();
    header.add_css_class("mel-topbar");
    let back = gtk::Button::from_icon_name("go-previous-symbolic");
    back.set_tooltip_text(Some("Back"));
    let fwd = gtk::Button::from_icon_name("go-next-symbolic");
    fwd.set_tooltip_text(Some("Forward"));
    let toggle_left = gtk::ToggleButton::builder()
        .icon_name("sidebar-show-symbolic")
        .active(saved_layout.sidebar_visible)
        .tooltip_text("Show navigation")
        .build();
    header.pack_start(&toggle_left);
    header.pack_start(&back);
    header.pack_start(&fwd);
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search your library")
        .width_request(420)
        .build();
    header.set_title_widget(Some(&search));
    let settings = gtk::Button::from_icon_name("emblem-system-symbolic");
    settings.set_tooltip_text(Some("Settings"));
    // The button for the right panel opens a menu: show or hide the panel, and what it shows.
    let toggle_right = gtk::CheckButton::with_label("Show the panel");
    toggle_right.set_active(saved_layout.now_playing_visible);
    let right_menu = gtk::MenuButton::builder()
        .icon_name("sidebar-show-right-symbolic")
        .tooltip_text("Now playing panel")
        .build();
    right_menu.update_property(&[gtk::accessible::Property::Label("Now playing panel")]);
    header.pack_end(&settings);
    header.pack_end(&right_menu);

    // ---- panels ----
    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("mel-sidebar");
    sidebar.add_css_class("navigation-sidebar");
    // A rail of large icons; the name shows on hover (user, 2026-12-17).
    sidebar.add_css_class("mel-rail");
    sidebar.set_width_request(super::layout::RAIL_WIDTH);
    for (label, icon) in [
        ("Albums", "media-optical-symbolic"),
        ("Playlists", "view-list-symbolic"),
        ("Queue", "media-playlist-consecutive-symbolic"),
    ] {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let image = gtk::Image::from_icon_name(icon);
        image.set_pixel_size(RAIL_ICON);
        image.set_hexpand(true);
        image.set_halign(gtk::Align::Center);
        row.append(&image);
        row.set_tooltip_text(Some(label));
        image.update_property(&[gtk::accessible::Property::Label(label)]);
        if label == "Queue" {
            // Tracks dragged here are appended to the queue.
            let h = handle.clone();
            row.add_controller(super::dnd::drop_target(move |items| {
                h.player(melatonin_service::PlayerCommand::AddToQueue(items));
                true
            }));
        }
        sidebar.append(&row);
    }

    let content = gtk::Stack::new();
    content.add_css_class("mel-content");
    content.set_transition_type(gtk::StackTransitionType::Crossfade);
    content.set_transition_duration(120);
    // Each page sizes itself: a homogeneous stack gave every page the minimum width of the widest one (the playlists
    // header), and the pane then clipped the left edge of all pages when the panel was narrower than that.
    content.set_hhomogeneous(false);
    content.set_vhomogeneous(false);

    // ---- navigation (plan 7.1) ----
    let ctx = Ctx::new(
        handle.clone(),
        state.clone(),
        handle.open_reader().expect("reader connection"),
    );
    let saved: Option<Nav> = ctx.db.state(state_keys::NAV).ok().flatten();
    let nav = saved
        .map(|n| {
            Nav::restore(n, |r| match r {
                Route::Album(id) => ctx.db.album(id).ok().flatten().is_some(),
                Route::Playlist(p) => p.is_file(),
                Route::Playlists(Some(d)) => d.is_dir(),
                _ => true,
            })
        })
        .unwrap_or_default();
    // True while the code (not the user) moves the sidebar selection.
    let syncing = Rc::new(Cell::new(false));
    let router = {
        let build_ctx = ctx.clone();
        let (back, fwd, sidebar, syncing, handle) = (
            back.clone(),
            fwd.clone(),
            sidebar.clone(),
            syncing.clone(),
            handle.clone(),
        );
        Router::new(
            nav,
            content.clone(),
            move |route| match route {
                Route::Albums => views::albums::build(&build_ctx),
                Route::Album(id) => views::album_detail::build(&build_ctx, id),
                Route::Playlists(folder) => views::playlists::build(&build_ctx, folder.as_deref()),
                Route::Playlist(path) => views::playlist_detail::build(&build_ctx, path),
                Route::Queue => views::queue::build(&build_ctx),
                Route::Search(q) => views::search::build(&build_ctx, q),
            },
            move |nav| {
                back.set_sensitive(nav.can_back());
                fwd.set_sensitive(nav.can_forward());
                syncing.set(true);
                match nav.current().route.sidebar_row().and_then(|i| sidebar.row_at_index(i)) {
                    Some(row) => sidebar.select_row(Some(&row)),
                    None => sidebar.unselect_all(),
                }
                syncing.set(false);
                handle.save_ui_state(state_keys::NAV, nav);
            },
        )
    };
    {
        let router = router.clone();
        ctx.set_navigator(move |r| router.go(r));
    }
    {
        let (router, syncing) = (router.clone(), syncing.clone());
        sidebar.connect_row_selected(move |_, row| {
            if syncing.get() {
                return;
            }
            if let Some(row) = row {
                router.go(Route::sidebar_root(row.index()));
            }
        });
    }
    {
        // Clicking the row that is already selected (e.g. "Albums" while an album is open) selects nothing
        // new, so `row-selected` stays silent: `row-activated` fires on every click and on Enter.
        let router = router.clone();
        sidebar.connect_row_activated(move |_, row| router.go(Route::sidebar_root(row.index())));
    }
    {
        let r = router.clone();
        back.connect_clicked(move |_| r.back());
        let r = router.clone();
        fwd.connect_clicked(move |_| r.forward());
        let r = router.clone();
        search.connect_search_changed(move |e| r.search(e.text().as_str()));
    }
    // Mouse back/forward buttons.
    {
        let click = gtk::GestureClick::new();
        click.set_button(0);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let router = router.clone();
        let win = window.downgrade();
        click.connect_pressed(move |g, _, _, _| {
            // Focus rings are for keyboard use: once a key turned them on, GTK keeps drawing them on whatever is
            // clicked next (a cover, a title link). Any mouse press turns them off again until the next key.
            if let Some(w) = win.upgrade() {
                w.set_focus_visible(false);
            }
            match g.current_button() {
                8 => router.back(),
                9 => router.forward(),
                _ => {}
            }
        });
        window.add_controller(click);
    }

    // Alt+Tab is a key press in this window, so coming back to it showed focus highlights: clear them whenever the
    // window loses or gains focus.
    window.connect_is_active_notify(|w| w.set_focus_visible(false));

    // Clicking the dimmed backdrop closes the open dialog (libadwaita has no such option for floating
    // dialogs). Both the press and the release must land outside, so a text-selection drag that ends
    // outside the dialog does not close it.
    {
        // "Outside" = outside the dialog's card (its child), measured in window coordinates. The AdwDialog widget
        // itself, and `pick()` results inside its widget tree, also cover the dimmed backdrop, so they cannot tell.
        let outside = |window: &adw::ApplicationWindow, x: f64, y: f64| -> bool {
            let Some(dialog) = window.visible_dialog() else {
                return false;
            };
            let card = dialog.child().unwrap_or_else(|| dialog.clone().upcast());
            let Some(bounds) = card.compute_bounds(window) else {
                return false;
            };
            let outside = !bounds.contains_point(&gtk::graphene::Point::new(x as f32, y as f32));
            tracing::debug!(x, y, ?outside, card = ?(bounds.x(), bounds.y(), bounds.width(), bounds.height()), "click while a dialog is open");
            outside
        };
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let pressed_outside = Rc::new(Cell::new(false));
        {
            let (window, pressed_outside) = (window.clone(), pressed_outside.clone());
            click.connect_pressed(move |g, _, x, y| {
                let out = outside(&window, x, y);
                pressed_outside.set(out);
                // Claim right away: the dialog's backdrop has its own gestures, and if one of them claims the
                // press first, GTK cancels this gesture and `released` never comes.
                if out {
                    g.set_state(gtk::EventSequenceState::Claimed);
                }
            });
        }
        let window2 = window.clone();
        click.connect_released(move |g, _, x, y| {
            if pressed_outside.replace(false)
                && outside(&window2, x, y)
                && let Some(dialog) = window2.visible_dialog()
            {
                g.set_state(gtk::EventSequenceState::Claimed);
                if !dialog.close() {
                    tracing::debug!("dialog refused to close (can-close is false)");
                }
            }
        });
        window.add_controller(click);
    }

    let now_panel = super::nowplaying::NowPlaying::new(&ctx);
    let nowplaying = now_panel.widget().clone();
    {
        // The panel's options go under the header button, below "Show the panel".
        let pop = now_panel.options_popover();
        if let Some(options) = pop.child().and_downcast::<gtk::Box>() {
            toggle_right.set_margin_start(6);
            toggle_right.set_margin_end(6);
            toggle_right.set_margin_top(3);
            toggle_right.set_margin_bottom(3);
            options.prepend(&gtk::Separator::new(gtk::Orientation::Horizontal));
            options.prepend(&toggle_right);
        }
        right_menu.set_popover(Some(&pop));
    }

    // A page wider than its pane is cut on the RIGHT: a paned shrinks an oversized child by cutting its start, which
    // hid page titles and track numbers ("ueue"). In this holder the page keeps its left edge; it asks for no width
    // ("External": no scrollbar, no minimum), and vertical scrolling stays the pages' own.
    let content_holder = gtk::ScrolledWindow::builder()
        .child(&content)
        .hscrollbar_policy(gtk::PolicyType::External)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let right_paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Horizontal)
        .start_child(&content_holder)
        .end_child(&nowplaying)
        .resize_start_child(true)
        .resize_end_child(false)
        // The page's own minimum width must never move the dividers or widen the window (user, 2026-12-16: opening
        // some albums changed the right panel's width). The content may shrink under the divider; dragging is
        // still clamped to MIN_CONTENT below.
        .shrink_start_child(true)
        .shrink_end_child(false)
        .position((saved_layout.window_width - super::layout::RAIL_WIDTH - saved_layout.now_playing_width).max(300))
        .build();
    // The rail has a fixed width, so no divider between it and the content.
    // The gap the divider used to make between the panels.
    let main_panels = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    main_panels.append(&sidebar);
    right_paned.set_hexpand(true);
    main_panels.append(&right_paned);
    main_panels.set_vexpand(true);
    // Layout: the toggles hold what the user wants, the window width decides what is shown.
    let layout = Rc::new(RefCell::new(saved_layout.clone()));
    let apply_layout: Rc<dyn Fn()> = {
        let (layout, window, sidebar, nowplaying) =
            (layout.clone(), window.clone(), sidebar.clone(), nowplaying.clone());
        Rc::new(move || {
            let (side, now) = layout.borrow().effective(window.width());
            sidebar.set_visible(side);
            nowplaying.set_visible(now);
        })
    };
    // Saving is debounced: dragging a divider fires many notifications.
    let save_layout: Rc<dyn Fn()> = {
        let pending = Rc::new(std::cell::Cell::new(false));
        let (layout, window, right_paned, handle) =
            (layout.clone(), window.clone(), right_paned.clone(), handle.clone());
        Rc::new(move || {
            if pending.replace(true) {
                return;
            }
            let (layout, window, right_paned, handle, pending) = (
                layout.clone(),
                window.clone(),
                right_paned.clone(),
                handle.clone(),
                pending.clone(),
            );
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || {
                pending.set(false);
                let mut l = layout.borrow_mut();
                l.maximized = window.is_maximized();
                if !l.maximized {
                    // The default size, not the allocation: it is what restores the window, and it follows the
                    // user's resizes. Saving `width()` lost the decorations' few pixels on every launch (the window
                    // shrank ~10 px each time).
                    let (w, h) = window.default_size();
                    if w > 0 && h > 0 {
                        l.window_width = w;
                        l.window_height = h;
                    }
                }
                // Only record the width of the panel if it is on screen, or a hidden one would save 0.
                if right_paned.end_child().is_some_and(|w| w.is_visible()) {
                    l.now_playing_width = right_paned.width() - right_paned.position();
                }
                let snapshot = l.clone().sanitized();
                drop(l);
                handle.save_ui_state(melatonin_storage::state_keys::LAYOUT, &snapshot);
            });
        })
    };
    {
        let (layout, apply, save) = (layout.clone(), apply_layout.clone(), save_layout.clone());
        toggle_left.connect_toggled(move |b| {
            layout.borrow_mut().sidebar_visible = b.is_active();
            apply();
            save();
        });
    }
    {
        let (layout, apply, save) = (layout.clone(), apply_layout.clone(), save_layout.clone());
        toggle_right.connect_toggled(move |b| {
            layout.borrow_mut().now_playing_visible = b.is_active();
            apply();
            save();
        });
    }
    // The panels cannot be dragged wider than their maximum or over the content (10.1.7, 10.1.8).
    content.set_width_request(super::layout::MIN_CONTENT);
    {
        let (rp, np, guard) = (right_paned.clone(), nowplaying.clone(), Rc::new(Cell::new(false)));
        right_paned.connect_notify_local(Some("position"), move |p, _| {
            if guard.get() || !np.is_visible() || p.width() <= 0 {
                return;
            }
            let np_w = p.width() - p.position();
            let ok = super::layout::clamp_now_playing(np_w, p.width());
            if ok != np_w {
                guard.set(true);
                rp.set_position(p.width() - ok);
                guard.set(false);
            }
        });
    }
    {
        let save = save_layout.clone();
        right_paned.connect_notify_local(Some("position"), move |_, _| save());
    }
    {
        let (apply, save) = (apply_layout.clone(), save_layout.clone());
        window.connect_default_width_notify(move |_| {
            apply();
            save();
        });
        let (apply, save) = (apply_layout.clone(), save_layout.clone());
        window.connect_maximized_notify(move |_| {
            apply();
            save();
        });
        let (apply, save) = (apply_layout, save_layout);
        let save_h = save.clone();
        window.connect_notify_local(Some("default-height"), move |_, _| save_h());
        // Width changes of a resized (not default-sized) window: check on every size allocation.
        let w = window.clone();
        let last = Rc::new(std::cell::Cell::new(0));
        // The saved width of the now-playing panel is applied once the pane has its real size
        // (a maximized window is wider than the saved, unmaximized width).
        let (rp, np_width, placed) = (right_paned.clone(), saved_layout.now_playing_width, Cell::new(false));
        window.add_tick_callback(move |_, _| {
            if !placed.get() && rp.width() > 0 {
                placed.set(true);
                rp.set_position((rp.width() - np_width).max(300));
            }
            let now = w.width();
            if now != last.replace(now) {
                apply();
                save();
            }
            gtk::glib::ControlFlow::Continue
        });
    }

    // ---- bottom ----
    let spectrum = Spectrum::new(&ctx, state.clone(), handle.clone());
    let playbar = Playbar::new(&ctx, state.clone());

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&header);
    root.append(&main_panels);
    root.append(spectrum.widget());
    root.append(playbar.widget());
    // The enlarged cover is shown over everything in this layer (artwork.rs `present_viewer`).
    let viewer_layer = gtk::Overlay::new();
    viewer_layer.set_widget_name(super::artwork::VIEWER_LAYER);
    viewer_layer.set_child(Some(&root));
    toasts.set_child(Some(&viewer_layer));
    window.set_content(Some(&toasts));

    // ---- live settings: reload on file changes, settings window, Ctrl+O / Ctrl+, / Ctrl+Q ----
    let toast_fn: Rc<dyn Fn(&str)> = {
        let toasts = toasts.clone();
        Rc::new(move |t: &str| toasts.add_toast(adw::Toast::new(t)))
    };
    {
        let toast_fn = toast_fn.clone();
        ctx.set_toaster(move |t| toast_fn(t));
    }
    let reloader = super::reload::Reloader::new(state.clone(), handle.clone(), toast_fn.clone(), {
        let (state, spectrum, playbar, now_panel) =
            (state.clone(), spectrum.clone(), playbar.clone(), now_panel.clone());
        Rc::new(move || {
            spectrum.apply_config(&state);
            playbar.render_devices();
            now_panel.apply_config();
        })
    });
    {
        // Views (the now-playing panel's menu) change single on/off settings through this.
        let (state, reloader, toast) = (state.clone(), reloader.clone(), toast_fn.clone());
        ctx.set_config_writer(move |key, item| {
            let paths = state.borrow().paths.clone();
            match melatonin_core::config::write_override(
                &melatonin_core::fs_safety::AppFs::new(&paths),
                &paths,
                key,
                item,
            ) {
                Ok(()) => reloader.reload(),
                Err(e) => toast(&format!("Could not save the setting: {e}")),
            }
        });
    }
    let monitors = reloader.watch();
    {
        let (ctx, state, reloader, toast, win) = (
            ctx.clone(),
            state.clone(),
            reloader.clone(),
            toast_fn.clone(),
            window.clone(),
        );
        settings.connect_clicked(move |_| {
            super::settings::show(&ctx, state.clone(), reloader.clone(), toast.clone(), &win)
        });
    }

    // ---- keyboard shortcuts (spec §15) ----
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let handle = handle.clone();
        let search = search.clone();
        let router = router.clone();
        let (ctx, state, reloader, toast, win, app) = (
            ctx.clone(),
            state.clone(),
            reloader.clone(),
            toast_fn.clone(),
            window.clone(),
            app.clone(),
        );
        keys.connect_key_pressed(move |_, key, _, mods| {
            use gtk::gdk::{Key, ModifierType};
            let ctrl = mods.contains(ModifierType::CONTROL_MASK);
            let in_text = search.has_focus() || search.focus_child().is_some();
            // Any text field (search, settings, dialogs, the lyrics editor) keeps its keys.
            let typing = in_text || is_typing(&win);
            let alt = mods.contains(ModifierType::ALT_MASK);
            match (key, ctrl) {
                (Key::space, false) if !typing => handle.player(melatonin_service::PlayerCommand::TogglePlayPause),
                (Key::Left, false) if alt && !typing => router.back(),
                (Key::Right, false) if alt && !typing => router.forward(),
                (Key::Left, true) if !typing => handle.player(melatonin_service::PlayerCommand::Previous),
                (Key::Right, true) if !typing => handle.player(melatonin_service::PlayerCommand::Next),
                (Key::comma, true) => super::settings::show(&ctx, state.clone(), reloader.clone(), toast.clone(), &win),
                (Key::o, true) => {
                    super::settings::add_folder_dialog(state.clone(), reloader.clone(), toast.clone(), win.upcast_ref())
                }
                (Key::q, true) => {
                    ctx.handle.shutdown();
                    app.quit();
                }
                (Key::f, true) => {
                    search.grab_focus();
                }
                (Key::Escape, false) if in_text => search.set_text(""),
                _ => return gtk::glib::Propagation::Proceed,
            }
            gtk::glib::Propagation::Stop
        });
    }
    window.add_controller(keys);

    let hold: super::mpris::BackgroundHold = Default::default();
    // Closing the window quits. (Playing on in the background needs the tray applet, L.3.)
    {
        let handle = handle.clone();
        window.connect_close_request(move |_| {
            handle.shutdown();
            gtk::glib::Propagation::Proceed
        });
    }

    // The file monitors stop when dropped: tie them to the window.
    window.connect_destroy(move |_| {
        let _alive = &monitors;
    });
    for t in initial_toasts {
        toasts.add_toast(adw::Toast::new(&t));
    }

    // ---- MPRIS (media keys, desktop media controls) ----
    let mpris = super::mpris::start(app, &window, &handle, &hold);

    // ---- removable drives: re-check the library roots as soon as the desktop mounts or
    // unmounts something, instead of waiting for the periodic check ----
    let volumes = gtk::gio::VolumeMonitor::get();
    {
        let h = handle.clone();
        volumes.connect_mount_added(move |_, _| h.library(melatonin_service::LibraryCommand::CheckAvailability));
        let h = handle.clone();
        volumes.connect_mount_removed(move |_, _| h.library(melatonin_service::LibraryCommand::CheckAvailability));
    }

    // ---- event dispatch ----
    let (notify_app, notify_window) = (app.clone(), window.clone());
    gtk::glib::spawn_future_local(async move {
        let artwork = handle.artwork().clone();
        let mut last_entry = None;
        let mut last_notified = None;
        let _volumes = volumes; // keeps the monitor (and its signal handlers) alive with the window
        while let Ok(ev) = events.recv().await {
            mpris.on_event(&ev);
            ctx.dispatch(&ev);
            now_panel.on_event(&ev);
            match ev {
                Event::Player(snap) => {
                    // Cover for the desktop's media controls (and later the now-playing panel).
                    let id = snap.current.as_ref().map(|e| e.id);
                    if id != last_entry {
                        last_entry = id;
                        if let Some(e) = &snap.current {
                            artwork.request(ArtworkTarget::Track(e.path.clone()), 384);
                        }
                    }
                    // Notify once per track, when it is actually playing (the change itself
                    // usually arrives while the new track is still loading).
                    if let Some(e) = &snap.current
                        && snap.state == melatonin_audio::PlayState::Playing
                        && last_notified != Some(e.id)
                    {
                        last_notified = Some(e.id);
                        if state.borrow().config.interface.notifications && !notify_window.is_active() {
                            let (title, artists) = ctx.track_text(&e.path);
                            let n = gtk::gio::Notification::new(&title);
                            n.set_body(Some(&artists));
                            notify_app.send_notification(Some("track-changed"), &n);
                        }
                    }
                    playbar.on_event(&Event::Player(snap))
                }
                ev @ (Event::Waveform { .. } | Event::Devices(_)) => playbar.on_event(&ev),
                Event::PlaylistRenamed { old, new } => router.follow_rename(&old, &new),
                Event::Toast(t) => toasts.add_toast(adw::Toast::new(&t)),
                Event::VerifyFinished {
                    checked,
                    problems,
                    manual: true,
                } => toasts.add_toast(adw::Toast::new(&match problems {
                    0 => format!("Audio check finished: {checked} file(s), no problems."),
                    n => format!("Audio check finished: {n} of {checked} file(s) have problems."),
                })),
                Event::ScanProgress { seen, .. } => tracing::debug!(seen, "scanning"),
                _ => {}
            }
        }
    });

    window.present();
}

/// True when keyboard focus is in something that takes text (an entry, a text view, a spin
/// button), so that global shortcuts must not take its keys.
fn is_typing(window: &adw::ApplicationWindow) -> bool {
    let mut w = gtk::prelude::GtkWindowExt::focus(window);
    for _ in 0..4 {
        let Some(x) = w else { return false };
        if x.is::<gtk::Editable>() || x.is::<gtk::TextView>() {
            return true;
        }
        w = x.parent();
    }
    false
}
