//! Artwork in the UI: an LRU cache of decoded textures in front of the thumbnail service (plan
//! 3.7/7.2), and the little widget that shows a cover or a placeholder.
//!
//! Nothing here blocks on the disk: requests go to the service, the cached PNG is read
//! asynchronously through GIO and only the (small) decode runs on the main thread. A target that
//! has no art is cached as `None` so scrolling does not ask again; those negative entries are
//! forgotten when the library changes (a cover may have appeared).
//!
//! Known gap: a cover that changes on disk is only picked up after a restart (textures are keyed
//! by target, not by source file). Covers the user sets from the app clear the cache (`clear`).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use melatonin_service::{ArtworkClient, ArtworkTarget, Event};

/// Decoded textures kept (the plan's ≈ 500).
pub const CAPACITY: usize = 500;

type Key = (ArtworkTarget, u32);
type Callback = Box<dyn FnOnce(Option<gdk::Texture>)>;

#[derive(Default)]
struct State {
    textures: HashMap<Key, Option<gdk::Texture>>,
    /// Least recently used first.
    order: VecDeque<Key>,
    waiting: HashMap<Key, Vec<Callback>>,
    /// Hash of the track list each playlist's art was last requested for.
    playlist_sig: HashMap<std::path::PathBuf, u64>,
}

/// A playlist's mosaic depends on its tracks, so a changed list must not be answered from the cache.
fn tracks_signature(tracks: &[std::path::PathBuf]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tracks.hash(&mut h);
    h.finish()
}

impl State {
    /// Remember the playlist's track list; `true` (after dropping every cached size of it) if it changed.
    fn playlist_changed(&mut self, playlist: &std::path::Path, tracks: &[std::path::PathBuf]) -> bool {
        let sig = tracks_signature(tracks);
        if self.playlist_sig.insert(playlist.to_path_buf(), sig) == Some(sig) {
            return false;
        }
        self.textures
            .retain(|(t, _), _| !matches!(t, ArtworkTarget::Playlist(p) if p == playlist));
        let live: std::collections::HashSet<Key> = self.textures.keys().cloned().collect();
        self.order.retain(|k| live.contains(k));
        true
    }

    fn touch(&mut self, key: &Key) {
        if let Some(i) = self.order.iter().position(|k| k == key) {
            self.order.remove(i);
        }
        self.order.push_back(key.clone());
    }
    fn insert(&mut self, key: Key, tex: Option<gdk::Texture>) {
        self.textures.insert(key.clone(), tex);
        self.touch(&key);
        while self.order.len() > CAPACITY {
            if let Some(old) = self.order.pop_front() {
                self.textures.remove(&old);
            }
        }
    }
}

#[derive(Clone)]
pub struct ArtworkCache(Rc<Inner>);

struct Inner {
    client: ArtworkClient,
    state: RefCell<State>,
}

impl ArtworkCache {
    pub fn new(client: ArtworkClient) -> Self {
        ArtworkCache(Rc::new(Inner {
            client,
            state: RefCell::default(),
        }))
    }

    /// Call `cb` with the texture (`None` = no art) now if cached, else when it arrives.
    /// Call `cb` with the texture (`None` = no art) now if cached, else when it arrives.
    /// For a playlist, `playlist_tracks` (in order) are what the mosaic is made of.
    pub fn get_with(
        &self,
        target: ArtworkTarget,
        size: u32,
        playlist_tracks: Option<Vec<std::path::PathBuf>>,
        cb: impl FnOnce(Option<gdk::Texture>) + 'static,
    ) {
        let key = (target, size);
        let mut st = self.0.state.borrow_mut();
        // A playlist whose tracks changed since the art was requested needs a fresh request, even if
        // an older one is still in flight (the service then replaces the queued track list).
        let changed = match (&key.0, &playlist_tracks) {
            (ArtworkTarget::Playlist(path), Some(tracks)) => st.playlist_changed(path, tracks),
            _ => false,
        };
        if let Some(t) = st.textures.get(&key).cloned() {
            st.touch(&key);
            drop(st);
            cb(t);
            return;
        }
        let first = changed || !st.waiting.contains_key(&key);
        st.waiting.entry(key.clone()).or_default().push(Box::new(cb));
        drop(st);
        if first {
            match (key.0, playlist_tracks) {
                (ArtworkTarget::Playlist(path), Some(tracks)) => self.0.client.request_playlist(path, tracks, key.1),
                (target, _) => self.0.client.request(target, key.1),
            }
        }
    }

    /// Drop every cached texture: a cover was changed on purpose, and it is also shown for
    /// each of the album's tracks and in playlist mosaics, which this cache cannot map back.
    pub fn clear(&self) {
        let mut st = self.0.state.borrow_mut();
        st.textures.clear();
        st.order.clear();
    }

    /// Feed every service event through here.
    pub fn on_event(&self, ev: &Event) {
        match ev {
            Event::LibraryChanged => {
                self.0.state.borrow_mut().textures.retain(|_, t| t.is_some());
                let live: std::collections::HashSet<Key> = self.0.state.borrow().textures.keys().cloned().collect();
                self.0.state.borrow_mut().order.retain(|k| live.contains(k));
            }
            Event::Artwork { target, size, path } => {
                let key = (target.clone(), *size);
                if !self.0.state.borrow().waiting.contains_key(&key) {
                    return;
                }
                match path {
                    None => self.finish(key, None),
                    Some(path) => {
                        let this = self.clone();
                        let file = gio::File::for_path(path);
                        glib::spawn_future_local(async move {
                            let tex = match file.load_bytes_future().await {
                                Ok((bytes, _)) => gdk::Texture::from_bytes(&bytes).ok(),
                                Err(e) => {
                                    tracing::debug!("reading thumbnail failed: {e}");
                                    None
                                }
                            };
                            this.finish(key, tex);
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn finish(&self, key: Key, tex: Option<gdk::Texture>) {
        let waiting = {
            let mut st = self.0.state.borrow_mut();
            st.insert(key.clone(), tex.clone());
            st.waiting.remove(&key).unwrap_or_default()
        };
        for cb in waiting {
            cb(tex.clone());
        }
    }
}

/// Size of the enlarged cover.
const VIEWER_ART: i32 = 720;

/// Show a cover large in a dialog (plan 10.3.6). A playlist needs its tracks for the mosaic.
pub fn present_viewer(
    cache: &ArtworkCache,
    anchor: &impl IsA<gtk::Widget>,
    target: ArtworkTarget,
    playlist_tracks: Option<Vec<std::path::PathBuf>>,
) {
    // Fit the window with room to spare: a cover larger than the window turns the dialog into a
    // bottom sheet that covers the whole backdrop, and then there is nothing left to click to close it.
    let size = anchor
        .as_ref()
        .root()
        .map(|r| viewer_size(r.width(), r.height()))
        .unwrap_or(VIEWER_ART);
    let big = new_art(size);
    show_with(cache, &big, target, 768, playlist_tracks);
    // From the window's content, not from the window itself: libadwaita puts several widgets of its own between
    // the two, and a search from the window gave up before reaching the layer (the viewer silently fell back to the
    // dialog that cannot be closed by clicking outside).
    let window = anchor.as_ref().root().and_downcast::<adw::ApplicationWindow>();
    let layer = window
        .as_ref()
        .and_then(adw::prelude::AdwApplicationWindowExt::content)
        .and_then(|c| find_named(&c, VIEWER_LAYER, 6))
        .and_then(|l| l.downcast::<gtk::Overlay>().ok());
    if let Some(overlay) = layer {
        show_in_layer(&overlay, &big, anchor.as_ref());
        return;
    }
    if window.is_some() {
        tracing::warn!("cover viewer: the window has no {VIEWER_LAYER}, using a dialog");
    }
    // A window without the viewer layer (not the main window): a dialog, closed with Escape.
    let dialog = adw::Dialog::builder()
        .title("Cover")
        .child(&big)
        .presentation_mode(adw::DialogPresentationMode::Floating)
        .build();
    adw::prelude::AdwDialogExt::present(&dialog, Some(anchor));
}

/// Name of the main window's overlay that shows the enlarged cover (window.rs).
pub const VIEWER_LAYER: &str = "mel-viewer-layer";

/// The enlarged cover over the whole window: a dimmed backdrop that closes on any click outside the cover, and on
/// Escape. Our own widget, not an `adw::Dialog`: the dialog's backdrop has gestures of its own that swallowed the
/// click, so closing it from outside never worked reliably (user, 2026-12-17: "genuinely fix this").
fn show_in_layer(overlay: &gtk::Overlay, cover: &gtk::Stack, anchor: &gtk::Widget) {
    // One at a time: a second click while it opens must not stack another viewer on top.
    let mut child = overlay.first_child();
    while let Some(c) = child {
        if c.has_css_class("mel-viewer-backdrop") && c.can_target() {
            return;
        }
        child = c.next_sibling();
    }
    let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
    backdrop.add_css_class("mel-viewer-backdrop");
    backdrop.set_hexpand(true);
    backdrop.set_vexpand(true);
    backdrop.set_focusable(true);
    cover.set_halign(gtk::Align::Center);
    cover.set_valign(gtk::Align::Center);
    cover.set_vexpand(true);
    backdrop.append(cover);
    backdrop.update_property(&[gtk::accessible::Property::Label(
        "Enlarged cover. Click outside or press Escape to close.",
    )]);

    let close: Rc<dyn Fn()> = {
        let (overlay, backdrop, anchor) = (overlay.downgrade(), backdrop.downgrade(), anchor.downgrade());
        Rc::new(move || {
            let Some(b) = backdrop.upgrade() else { return };
            if !b.can_target() {
                return; // already closing
            }
            // Play the opening backwards (theme.rs), then remove it. Clicks go through to the window meanwhile.
            b.remove_css_class("mel-viewer-open");
            b.set_can_target(false);
            if let Some(a) = anchor.upgrade() {
                a.grab_focus();
            }
            let (overlay, b) = (overlay.clone(), b.downgrade());
            glib::timeout_add_local_once(std::time::Duration::from_millis(VIEWER_CLOSE_MS), move || {
                if let (Some(o), Some(b)) = (overlay.upgrade(), b.upgrade())
                    && b.parent().is_some()
                {
                    o.remove_overlay(&b);
                }
            });
        })
    };
    // Press and release must both be outside the cover (a press on the cover that slips off does not close).
    let click = gtk::GestureClick::new();
    click.set_button(0);
    let pressed_outside = Rc::new(std::cell::Cell::new(false));
    let outside = {
        let (backdrop, cover) = (backdrop.downgrade(), cover.downgrade());
        move |x: f64, y: f64| -> bool {
            let (Some(b), Some(c)) = (backdrop.upgrade(), cover.upgrade()) else {
                return true;
            };
            c.compute_bounds(&b)
                .is_none_or(|r| !r.contains_point(&gtk::graphene::Point::new(x as f32, y as f32)))
        }
    };
    {
        let (pressed_outside, outside) = (pressed_outside.clone(), outside.clone());
        click.connect_pressed(move |g, _, x, y| {
            g.set_state(gtk::EventSequenceState::Claimed);
            pressed_outside.set(outside(x, y));
        });
    }
    {
        let close = close.clone();
        click.connect_released(move |_, _, x, y| {
            if pressed_outside.replace(false) && outside(x, y) {
                close();
            }
        });
    }
    backdrop.add_controller(click);
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            close();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    backdrop.add_controller(keys);
    overlay.add_overlay(&backdrop);
    backdrop.grab_focus();
    // Opened once one frame has been drawn in the closed look, so the transition has a start: the first tick comes
    // before the first frame (measured: switching there showed the cover fully open at once).
    let ticks = std::cell::Cell::new(0u8);
    backdrop.add_tick_callback(move |w, _| {
        ticks.set(ticks.get() + 1);
        if ticks.get() < 2 {
            return glib::ControlFlow::Continue;
        }
        if w.can_target() {
            w.add_css_class("mel-viewer-open");
        }
        glib::ControlFlow::Break
    });
}

/// How long the closing animation runs before the viewer is removed (the CSS transitions take up to 150 ms).
const VIEWER_CLOSE_MS: u64 = 160;

/// Depth-first search for a widget by name, at most `depth` levels below `w`.
fn find_named(w: &gtk::Widget, name: &str, depth: u32) -> Option<gtk::Widget> {
    if w.widget_name() == name {
        return Some(w.clone());
    }
    if depth == 0 {
        return None;
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if let Some(found) = find_named(&c, name, depth - 1) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

/// Side of the enlarged cover for a window of `w`×`h`: at most [`VIEWER_ART`], leaving a margin of
/// backdrop on every side so a click outside can close it.
fn viewer_size(w: i32, h: i32) -> i32 {
    const MARGIN: i32 = 96;
    (w.min(h) - 2 * MARGIN).clamp(128, VIEWER_ART)
}

/// Make a cover clickable (it is not a button: the pointer changes and a click calls `f`).
pub fn on_click(art: &impl IsA<gtk::Widget>, f: impl Fn(&gtk::Widget) + 'static) {
    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_PRIMARY);
    let weak = art.as_ref().downgrade();
    click.connect_released(move |_, _, _, _| {
        if let Some(w) = weak.upgrade() {
            f(&w);
        }
    });
    art.add_controller(click);
    art.set_cursor_from_name(Some("pointer"));
}

/// A square cover or a placeholder icon. Reusable (grid cards are recycled): call [`show`] again
/// and a late answer for the previous target is ignored.
pub fn new_art(size: i32) -> gtk::Stack {
    new_art_icon(size, "media-optical-symbolic")
}

/// [`new_art`] with a different placeholder icon (e.g. a folder).
pub fn new_art_icon(size: i32, icon: &str) -> gtk::Stack {
    let stack = gtk::Stack::new();
    stack.add_css_class("mel-artwork");
    stack.set_size_request(size, size);
    stack.set_halign(gtk::Align::Center);
    stack.set_valign(gtk::Align::Start);
    let picture = gtk::Picture::new();
    picture.set_content_fit(gtk::ContentFit::Cover);
    picture.set_can_shrink(true);
    stack.add_named(&picture, Some("art"));
    let none = gtk::Image::from_icon_name(icon);
    none.set_pixel_size(size / 3);
    none.add_css_class("mel-dim");
    stack.add_named(&none, Some("none"));
    stack.set_visible_child_name("none");
    stack.set_overflow(gtk::Overflow::Hidden);
    stack
}

/// Change the icon shown while there is no art.
pub fn set_placeholder(art: &gtk::Stack, icon: &str) {
    if let Some(img) = art.child_by_name("none").and_downcast::<gtk::Image>() {
        img.set_icon_name(Some(icon));
    }
}

/// Show only the placeholder `icon`, and drop any answer still on its way for what the widget showed before.
pub fn clear(art: &gtk::Stack, icon: &str) {
    set_placeholder(art, icon);
    art.set_widget_name("");
    art.set_visible_child_name("none");
}

/// Show the art of `target` at thumbnail `size` (a `THUMB_SIZES` value) in `art`.
pub fn show(cache: &ArtworkCache, art: &gtk::Stack, target: ArtworkTarget, size: u32) {
    show_with(cache, art, target, size, None);
}

/// [`show`] for a playlist, whose mosaic needs its track list.
pub fn show_with(
    cache: &ArtworkCache,
    art: &gtk::Stack,
    target: ArtworkTarget,
    size: u32,
    playlist_tracks: Option<Vec<std::path::PathBuf>>,
) {
    let ticket = format!("{target:?}@{size}");
    art.set_widget_name(&ticket);
    art.set_visible_child_name("none");
    let weak = art.downgrade();
    cache.get_with(target, size, playlist_tracks, move |tex| {
        let Some(art) = weak.upgrade() else { return };
        if art.widget_name() != ticket {
            return; // the widget was recycled for another item meanwhile
        }
        if let (Some(tex), Some(picture)) = (tex, art.child_by_name("art").and_downcast::<gtk::Picture>()) {
            picture.set_paintable(Some(&tex));
            art.set_visible_child_name("art");
        }
    });
}

#[cfg(test)]
mod tests {
    use melatonin_core::model::AlbumId;

    use super::*;

    #[test]
    fn viewer_leaves_backdrop_around_cover() {
        assert_eq!(viewer_size(1920, 1080), VIEWER_ART);
        assert_eq!(viewer_size(900, 700), 700 - 192);
        assert!(viewer_size(1200, 760) < 760);
        assert_eq!(viewer_size(100, 100), 128);
    }

    fn key(n: usize) -> Key {
        (ArtworkTarget::Album(AlbumId(n.to_string())), 192)
    }

    #[test]
    fn least_recently_used_entries_are_evicted() {
        let mut st = State::default();
        for n in 0..CAPACITY {
            st.insert(key(n), None);
        }
        st.touch(&key(0)); // the oldest entry is used again: now the newest
        st.insert(key(CAPACITY), None);
        st.insert(key(CAPACITY + 1), None);
        assert_eq!(st.textures.len(), CAPACITY);
        assert!(st.textures.contains_key(&key(0)), "recently used entry survives");
        assert!(!st.textures.contains_key(&key(1)) && !st.textures.contains_key(&key(2)));
        assert_eq!(st.order.len(), CAPACITY, "order and map stay in step");
    }

    /// Regression: a playlist's art was answered from the cache after tracks were added, so a 4th unique
    /// cover never produced the mosaic.
    #[test]
    fn a_changed_track_list_drops_the_cached_playlist_art() {
        use std::path::PathBuf;
        let list = PathBuf::from("/lists/a.m3u8");
        let other = PathBuf::from("/lists/b.m3u8");
        let t = |n: usize| {
            (0..n)
                .map(|i| PathBuf::from(format!("/m/{i}.flac")))
                .collect::<Vec<_>>()
        };
        let mut st = State::default();
        assert!(st.playlist_changed(&list, &t(3)), "first request");
        st.insert((ArtworkTarget::Playlist(list.clone()), 192), None);
        st.insert((ArtworkTarget::Playlist(list.clone()), 384), None);
        st.insert((ArtworkTarget::Playlist(other.clone()), 192), None);
        assert!(!st.playlist_changed(&list, &t(3)), "same tracks: keep the cache");
        assert_eq!(st.textures.len(), 3);
        assert!(st.playlist_changed(&list, &t(4)), "a 4th track: ask again");
        assert!(!st.textures.contains_key(&(ArtworkTarget::Playlist(list), 192)));
        assert!(
            st.textures.contains_key(&(ArtworkTarget::Playlist(other), 192)),
            "other playlists keep theirs"
        );
        assert_eq!(st.order.len(), st.textures.len());
    }
}
