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
//! STATUS: layout, panel toggles, the album list placeholder, the playbar and the
//! spectrum are wired. Views (album grid, album detail, playlists, queue, now-playing,
//! search, settings) are TODO. See docs/IMPLEMENTATION_PLAN.md, phase 7.

use adw::prelude::*;
use melatonin_core::model::{AlbumSort, SortDirection};
use melatonin_service::{ArtworkTarget, Event, ServiceHandle};

use super::Shared;
use super::playbar::Playbar;
use super::spectrum::Spectrum;

pub fn build(
    app: &adw::Application,
    state: Shared,
    handle: ServiceHandle,
    events: async_channel::Receiver<Event>,
    initial_toasts: Vec<String>,
) {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Melatonin")
        .default_width(1400)
        .default_height(860)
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
        .active(true)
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
    let toggle_right = gtk::ToggleButton::builder()
        .icon_name("sidebar-show-right-symbolic")
        .active(true)
        .tooltip_text("Show now playing")
        .build();
    header.pack_end(&settings);
    header.pack_end(&toggle_right);

    // ---- panels ----
    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("mel-sidebar");
    sidebar.add_css_class("navigation-sidebar");
    for (label, icon) in [
        ("Albums", "media-optical-symbolic"),
        ("Playlists", "view-list-symbolic"),
        ("Queue", "media-playlist-consecutive-symbolic"),
    ] {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&gtk::Image::from_icon_name(icon));
        row.append(&gtk::Label::new(Some(label)));
        sidebar.append(&row);
    }

    let content = gtk::Stack::new();
    content.add_css_class("mel-content");
    let albums_model = gtk::StringList::new(&[]);
    let albums_view = album_list_view(&albums_model);
    content.add_titled(&albums_view, Some("albums"), "Albums");
    content.add_titled(&placeholder("Playlists"), Some("playlists"), "Playlists");
    content.add_titled(&placeholder("Queue"), Some("queue"), "Queue");
    {
        let content = content.clone();
        sidebar.connect_row_selected(move |_, row| {
            let page = match row.map(|r| r.index()) {
                Some(1) => "playlists",
                Some(2) => "queue",
                _ => "albums",
            };
            content.set_visible_child_name(page);
        });
    }

    let nowplaying = gtk::Box::new(gtk::Orientation::Vertical, 12);
    nowplaying.add_css_class("mel-nowplaying");
    nowplaying.append(&placeholder("Now playing"));

    let right_paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Horizontal)
        .start_child(&content)
        .end_child(&nowplaying)
        .resize_start_child(true)
        .resize_end_child(false)
        .shrink_end_child(false)
        .position(1000)
        .build();
    let main_paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Horizontal)
        .start_child(&sidebar)
        .end_child(&right_paned)
        .resize_start_child(false)
        .shrink_start_child(false)
        .position(240)
        .build();
    main_paned.set_vexpand(true);
    toggle_left
        .bind_property("active", &sidebar, "visible")
        .sync_create()
        .build();
    toggle_right
        .bind_property("active", &nowplaying, "visible")
        .sync_create()
        .build();
    // TODO(phase 7): persist paned positions + visibility under state_keys::LAYOUT.

    // ---- bottom ----
    let spectrum = Spectrum::new(state.clone(), handle.clone());
    let playbar = Playbar::new(handle.clone());

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&header);
    root.append(&main_paned);
    root.append(spectrum.widget());
    root.append(playbar.widget());
    toasts.set_child(Some(&root));
    window.set_content(Some(&toasts));

    // ---- keyboard shortcuts (spec §15) ----
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let handle = handle.clone();
        let search = search.clone();
        keys.connect_key_pressed(move |_, key, _, mods| {
            use gtk::gdk::{Key, ModifierType};
            let ctrl = mods.contains(ModifierType::CONTROL_MASK);
            let in_text = search.has_focus() || search.focus_child().is_some();
            match (key, ctrl) {
                (Key::space, false) if !in_text => handle.player(melatonin_service::PlayerCommand::TogglePlayPause),
                (Key::Left, true) => handle.player(melatonin_service::PlayerCommand::Previous),
                (Key::Right, true) => handle.player(melatonin_service::PlayerCommand::Next),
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
    // Closing hides the window when close_to_background is set (playback continues).
    {
        let state = state.clone();
        let app = app.clone();
        let handle = handle.clone();
        let hold = hold.clone();
        window.connect_close_request(move |w| {
            if state.borrow().config.interface.close_to_background {
                w.set_visible(false);
                // Keep the application alive with no visible window (one guard, however
                // often the window is closed).
                hold.borrow_mut().get_or_insert_with(|| app.hold());
                gtk::glib::Propagation::Stop
            } else {
                handle.shutdown();
                gtk::glib::Propagation::Proceed
            }
        });
    }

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
    let reader = handle.open_reader().ok();
    let refresh_albums = move |model: &gtk::StringList| {
        let Some(db) = &reader else { return };
        let albums = db
            .albums(AlbumSort::Artist, SortDirection::Ascending)
            .unwrap_or_default();
        let items: Vec<String> = albums
            .iter()
            .map(|a| {
                format!(
                    "{} — {}{}",
                    a.title,
                    a.artists.join(", "),
                    a.year.map(|y| format!(" ({y})")).unwrap_or_default()
                )
            })
            .collect();
        let refs: Vec<&str> = items.iter().map(String::as_str).collect();
        model.splice(0, model.n_items(), &refs);
    };
    refresh_albums(&albums_model);
    gtk::glib::spawn_future_local(async move {
        let artwork = handle.artwork().clone();
        let mut last_entry = None;
        let _volumes = volumes; // keeps the monitor (and its signal handlers) alive with the window
        while let Ok(ev) = events.recv().await {
            mpris.on_event(&ev);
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
                    playbar.update(&snap)
                }
                Event::LibraryChanged => refresh_albums(&albums_model),
                Event::Toast(t) => toasts.add_toast(adw::Toast::new(&t)),
                Event::ScanProgress { seen, .. } => tracing::debug!(seen, "scanning"),
                _ => {}
            }
        }
    });

    window.present();
}

fn placeholder(title: &str) -> gtk::Widget {
    adw::StatusPage::builder()
        .title(title)
        .description("Not implemented yet")
        .build()
        .upcast()
}

/// Temporary album list (virtualised ListView). Phase 7 replaces it with the GridView of covers.
fn album_list_view(model: &gtk::StringList) -> gtk::Widget {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let label = gtk::Label::builder().xalign(0.0).build();
        label.add_css_class("mel-row");
        item.downcast_ref::<gtk::ListItem>()
            .expect("ListItem")
            .set_child(Some(&label));
    });
    factory.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("ListItem");
        let s = item.item().and_downcast::<gtk::StringObject>().expect("StringObject");
        item.child()
            .and_downcast::<gtk::Label>()
            .expect("Label")
            .set_label(&s.string());
    });
    let view = gtk::ListView::new(Some(gtk::NoSelection::new(Some(model.clone()))), Some(factory));
    gtk::ScrolledWindow::builder()
        .child(&view)
        .vexpand(true)
        .build()
        .upcast()
}
