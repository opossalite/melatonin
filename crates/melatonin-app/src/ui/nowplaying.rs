//! Now-playing panel (plan 7.7): cover, title, artists, album link and the lyrics.
//!
//! Synced lyrics highlight the line being sung and keep it in the middle of the panel (a 100 ms
//! timer that only does work while the panel is on screen); clicking a line seeks there. The
//! toggle switches to the plain text of the same lyrics. The ⋯ menu re-reads the lyrics, lets you
//! pick another online result, or write your own (stored by Melatonin, never in your files).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use melatonin_core::lyrics::Lyrics;
use melatonin_service::{
    ArtworkTarget, Candidate, Event, LyricsCommand, LyricsSource, LyricsState, PlayerCommand, PlayerSnapshot,
};
use melatonin_storage::state_keys;

use super::artwork;
use super::ctx::Ctx;
use super::nav::Route;

const ART: i32 = 280;

/// Which line is shown where, for the active-line tracking.
#[derive(Default)]
struct Lines {
    rows: Vec<gtk::ListBoxRow>,
    times: Vec<Option<u64>>,
    synced: bool,
    active: Option<usize>,
}

#[derive(Clone)]
pub struct NowPlaying {
    root: gtk::Box,
    inner: Rc<Inner>,
}

struct Inner {
    ctx: Ctx,
    art: gtk::Stack,
    title: gtk::Label,
    artists: gtk::Label,
    album: gtk::Button,
    album_target: RefCell<Option<Route>>,
    source_label: gtk::Label,
    stack: gtk::Stack,
    status: adw::StatusPage,
    list: gtk::ListBox,
    scroller: gtk::ScrolledWindow,
    synced_toggle: gtk::ToggleButton,
    clear_button: gtk::Button,
    entry: Cell<Option<u64>>,
    track: RefCell<Option<PathBuf>>,
    lyrics: RefCell<Option<(Lyrics, LyricsSource)>>,
    lines: RefCell<Lines>,
    /// Lyrics that arrived before the player said the track changed (the services run in
    /// parallel, so the order of their events is not fixed).
    early: RefCell<Option<(PathBuf, LyricsState)>>,
    prefer_synced: Cell<bool>,
}

impl NowPlaying {
    pub fn new(ctx: &Ctx) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.add_css_class("mel-nowplaying");
        root.set_width_request(300);
        for side in [
            |w: &gtk::Box, v| w.set_margin_start(v),
            |w: &gtk::Box, v| w.set_margin_end(v),
            |w: &gtk::Box, v| w.set_margin_top(v),
            |w: &gtk::Box, v| w.set_margin_bottom(v),
        ] {
            side(&root, 16);
        }

        let art = artwork::new_art(ART);
        art.set_halign(gtk::Align::Center);
        let title = gtk::Label::new(None);
        title.add_css_class("mel-title");
        let artists = gtk::Label::new(None);
        artists.add_css_class("mel-subtitle");
        for l in [&title, &artists] {
            l.set_wrap(true);
            l.set_xalign(0.0);
            l.set_selectable(true);
        }
        let album = gtk::Button::builder()
            .css_classes(["flat"])
            .halign(gtk::Align::Start)
            .build();
        let album_label = gtk::Label::new(None);
        album_label.set_xalign(0.0);
        album_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        album_label.add_css_class("mel-dim");
        album.set_child(Some(&album_label));
        album.set_visible(false);

        // Lyrics header.
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        header.set_margin_top(8);
        let heading = gtk::Label::new(Some("Lyrics"));
        heading.add_css_class("mel-title");
        heading.set_hexpand(true);
        heading.set_xalign(0.0);
        let synced_toggle = gtk::ToggleButton::builder()
            .label("Synced")
            .tooltip_text("Follow the song line by line")
            .css_classes(["flat"])
            .active(true)
            .build();
        let menu_col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let pop = gtk::Popover::new();
        pop.set_child(Some(&menu_col));
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Lyrics options")
            .popover(&pop)
            .css_classes(["flat"])
            .build();
        menu.update_property(&[gtk::accessible::Property::Label("Lyrics options")]);
        let item = |label: &str| {
            let b = gtk::Button::with_label(label);
            b.add_css_class("flat");
            menu_col.append(&b);
            b
        };
        let refresh = item("Refresh lyrics");
        let choose = item("Choose another result…");
        let edit = item("Edit lyrics…");
        let clear_button = item("Remove my lyrics");
        clear_button.set_visible(false);
        header.append(&heading);
        header.append(&synced_toggle);
        header.append(&menu);
        let source_label = gtk::Label::new(None);
        source_label.add_css_class("mel-dim");
        source_label.set_xalign(0.0);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(true);
        list.add_css_class("mel-lyrics");
        let scroller = gtk::ScrolledWindow::builder()
            .child(&list)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let status = adw::StatusPage::builder().build();
        status.add_css_class("compact");
        let stack = gtk::Stack::new();
        stack.add_named(&scroller, Some("lyrics"));
        stack.add_named(&status, Some("status"));
        stack.set_vexpand(true);
        stack.set_visible_child_name("status");
        status.set_title("Nothing playing");

        for w in [
            art.upcast_ref::<gtk::Widget>(),
            title.upcast_ref(),
            artists.upcast_ref(),
            album.upcast_ref(),
            header.upcast_ref(),
            source_label.upcast_ref(),
            stack.upcast_ref(),
        ] {
            root.append(w);
        }

        let prefer_synced = ctx
            .db
            .state::<bool>(state_keys::LYRICS_SYNCED_VIEW)
            .ok()
            .flatten()
            .unwrap_or(true);
        synced_toggle.set_active(prefer_synced);
        let inner = Rc::new(Inner {
            ctx: ctx.clone(),
            art,
            title,
            artists,
            album,
            album_target: RefCell::default(),
            source_label,
            stack,
            status,
            list,
            scroller,
            synced_toggle: synced_toggle.clone(),
            clear_button: clear_button.clone(),
            entry: Cell::new(None),
            track: RefCell::default(),
            lyrics: RefCell::default(),
            lines: RefCell::default(),
            early: RefCell::default(),
            prefer_synced: Cell::new(prefer_synced),
        });
        let this = NowPlaying { root, inner };
        this.wire(&pop, &refresh, &choose, &edit);
        this
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    fn wire(&self, pop: &gtk::Popover, refresh: &gtk::Button, choose: &gtk::Button, edit: &gtk::Button) {
        let i = &self.inner;
        {
            let (ctx, target) = (i.ctx.clone(), self.inner.clone());
            i.album.connect_clicked(move |_| {
                if let Some(r) = target.album_target.borrow().clone() {
                    ctx.navigate(r);
                }
            });
        }
        {
            let inner = i.clone();
            i.synced_toggle.connect_toggled(move |b| {
                inner.prefer_synced.set(b.is_active());
                inner
                    .ctx
                    .handle
                    .save_ui_state(state_keys::LYRICS_SYNCED_VIEW, &b.is_active());
                inner.render_lyrics();
            });
        }
        {
            let inner = i.clone();
            i.list.connect_row_activated(move |_, row| {
                let l = inner.lines.borrow();
                if l.synced
                    && let Some(Some(t)) = l.times.get(row.index() as usize)
                {
                    inner.ctx.handle.player(PlayerCommand::Seek(*t));
                }
            });
        }
        {
            let (inner, pop) = (i.clone(), pop.clone());
            refresh.connect_clicked(move |_| {
                pop.popdown();
                inner.ctx.handle.lyrics(LyricsCommand::Refresh);
            });
        }
        {
            let (inner, pop) = (i.clone(), pop.clone());
            choose.connect_clicked(move |_| {
                pop.popdown();
                inner.ctx.handle.lyrics(LyricsCommand::FindOnline);
            });
        }
        {
            let (inner, pop, root) = (i.clone(), pop.clone(), self.root.clone());
            edit.connect_clicked(move |_| {
                pop.popdown();
                inner.edit_dialog(&root);
            });
        }
        {
            let inner = i.clone();
            i.clear_button.connect_clicked(move |_| {
                if let Some(t) = inner.track.borrow().clone() {
                    inner.ctx.handle.lyrics(LyricsCommand::ClearOverride(t));
                }
            });
        }
        // Keep the active line in view: only while the panel is on screen.
        {
            let (inner, root) = (i.clone(), self.root.clone());
            gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
                if root.is_mapped() {
                    inner.follow_playback();
                }
                gtk::glib::ControlFlow::Continue
            });
        }
    }

    pub fn on_event(&self, ev: &Event) {
        let i = &self.inner;
        match ev {
            Event::Player(s) => i.on_player(s),
            Event::Lyrics { track, state } => {
                if i.track.borrow().as_ref() == Some(track) {
                    i.on_lyrics(state);
                } else {
                    *i.early.borrow_mut() = Some((track.clone(), state.clone()));
                }
            }
            Event::LyricsCandidates { track, candidates } if i.track.borrow().as_ref() == Some(track) => {
                i.candidates_dialog(&self.root, candidates.clone());
            }
            _ => {}
        }
    }
}

/// The line being sung at `pos_ms`: the last line that started at or before it.
fn active_index(times: &[Option<u64>], pos_ms: u64) -> Option<usize> {
    times.partition_point(|t| t.unwrap_or(0) <= pos_ms).checked_sub(1)
}

impl Inner {
    fn on_player(&self, s: &PlayerSnapshot) {
        let id = s.current.as_ref().map(|e| e.id);
        if id == self.entry.get() {
            return;
        }
        self.entry.set(id);
        *self.lyrics.borrow_mut() = None;
        *self.lines.borrow_mut() = Lines::default();
        let Some(e) = &s.current else {
            *self.track.borrow_mut() = None;
            self.title.set_text("");
            self.artists.set_text("");
            self.album.set_visible(false);
            self.art.set_visible_child_name("none");
            self.show_status("Nothing playing", "");
            return;
        };
        *self.track.borrow_mut() = Some(e.path.clone());
        let track = self.ctx.db.track_by_path(&e.path).ok().flatten();
        match &track {
            Some(t) => {
                self.title.set_text(&t.display_title());
                self.artists
                    .set_text(&t.meta.artists.join(&self.ctx.artist_separator()));
                let album = t.meta.album.clone().filter(|a| !a.is_empty());
                self.album.set_visible(album.is_some());
                if let (Some(a), Some(l)) = (&album, self.album.child().and_downcast::<gtk::Label>()) {
                    l.set_text(a);
                }
                *self.album_target.borrow_mut() = t.album_id.clone().map(Route::Album);
                self.album.set_sensitive(t.album_id.is_some());
            }
            None => {
                self.title.set_text(&melatonin_core::model::file_stem_lossy(&e.path));
                self.artists.set_text("");
                self.album.set_visible(false);
            }
        }
        artwork::show(&self.ctx.art, &self.art, ArtworkTarget::Track(e.path.clone()), 384);
        self.show_status("Looking for lyrics…", "");
        let early = self.early.borrow_mut().take();
        if let Some((track, state)) = early
            && track == e.path
        {
            self.on_lyrics(&state);
        }
    }

    fn show_status(&self, title: &str, description: &str) {
        self.status.set_title(title);
        self.status.set_description(Some(description));
        self.stack.set_visible_child_name("status");
        self.source_label.set_text("");
        self.clear_button.set_visible(false);
    }

    fn on_lyrics(&self, state: &LyricsState) {
        match state {
            LyricsState::Disabled => self.show_status("Lyrics are turned off", "You can turn them on in the settings."),
            LyricsState::Searching => self.show_status("Looking for lyrics…", "Asking the online providers."),
            LyricsState::NotFound => self.show_status(
                "No lyrics found",
                "Use the ⋯ menu to choose another result or to write your own.",
            ),
            LyricsState::Found(f) => {
                *self.lyrics.borrow_mut() = Some((f.lyrics.clone(), f.source.clone()));
                self.render_lyrics();
            }
        }
    }

    fn render_lyrics(&self) {
        let Some((lyrics, source)) = self.lyrics.borrow().clone() else {
            return;
        };
        self.list.remove_all();
        let synced = lyrics.synced && self.prefer_synced.get();
        let mut lines = Lines {
            synced,
            ..Default::default()
        };
        for l in &lyrics.lines {
            let label = gtk::Label::new(Some(if l.text.is_empty() { " " } else { &l.text }));
            label.set_wrap(true);
            label.set_xalign(0.0);
            label.add_css_class("mel-lyrics-line");
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&label));
            row.set_activatable(synced && l.time_ms.is_some());
            self.list.append(&row);
            lines.rows.push(row);
            lines.times.push(l.time_ms);
        }
        *self.lines.borrow_mut() = lines;
        self.synced_toggle.set_sensitive(lyrics.synced);
        self.source_label.set_text(&match &source {
            LyricsSource::Override => "Your own lyrics".to_string(),
            LyricsSource::Embedded => "From the file's tags".to_string(),
            LyricsSource::LocalFile(p) => format!(
                "From {}",
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            LyricsSource::Online { provider, .. } => format!("From {provider}"),
        });
        self.clear_button.set_visible(source == LyricsSource::Override);
        self.stack.set_visible_child_name("lyrics");
        self.scroller.vadjustment().set_value(0.0);
    }

    /// Highlight the line being sung and centre it.
    fn follow_playback(&self) {
        let mut lines = self.lines.borrow_mut();
        if !lines.synced {
            return;
        }
        let Some(pos) = self.ctx.handle.clock.position_ms() else {
            return;
        };
        let now = active_index(&lines.times, pos);
        if now == lines.active {
            return;
        }
        if let Some(row) = lines.active.and_then(|i| lines.rows.get(i)) {
            row.remove_css_class("mel-lyrics-active");
        }
        lines.active = now;
        let Some(row) = now.and_then(|i| lines.rows.get(i)) else {
            return;
        };
        row.add_css_class("mel-lyrics-active");
        if let Some(p) = row.compute_point(&self.list, &gtk::graphene::Point::new(0.0, 0.0)) {
            let adj = self.scroller.vadjustment();
            let target = f64::from(p.y()) + f64::from(row.height()) / 2.0 - adj.page_size() / 2.0;
            adj.set_value(target.clamp(0.0, (adj.upper() - adj.page_size()).max(0.0)));
        }
    }

    fn edit_dialog(&self, anchor: &gtk::Box) {
        let Some(track) = self.track.borrow().clone() else {
            return;
        };
        let current = self
            .lyrics
            .borrow()
            .as_ref()
            .map(|(l, _)| l.to_lrc())
            .unwrap_or_default();
        let text = gtk::TextView::new();
        text.buffer().set_text(&current);
        text.set_monospace(true);
        text.set_wrap_mode(gtk::WrapMode::WordChar);
        let scroller = gtk::ScrolledWindow::builder()
            .child(&text)
            .min_content_height(300)
            .min_content_width(420)
            .build();
        let dialog = adw::AlertDialog::new(
            Some("Edit lyrics"),
            Some(
                "Plain text, or LRC with [mm:ss.xx] time stamps. Stored by Melatonin; your music file is not changed. Saving empty text removes your lyrics.",
            ),
        );
        dialog.set_extra_child(Some(&scroller));
        dialog.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_close_response("cancel");
        let ctx = self.ctx.clone();
        dialog.connect_response(Some("save"), move |_, _| {
            let buf = text.buffer();
            let body = buf.text(&buf.start_iter(), &buf.end_iter(), false).to_string();
            ctx.handle.lyrics(LyricsCommand::SetOverride {
                track: track.clone(),
                text: body,
            });
        });
        dialog.present(Some(anchor));
    }

    fn candidates_dialog(&self, anchor: &gtk::Box, candidates: Vec<Candidate>) {
        if candidates.is_empty() {
            let d = adw::AlertDialog::new(
                Some("No lyrics found online"),
                Some("None of the providers had a match for this song."),
            );
            d.add_response("ok", "OK");
            d.present(Some(anchor));
            return;
        }
        let dialog = adw::AlertDialog::new(Some("Choose lyrics"), Some("Pick the version that matches the song."));
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        for c in &candidates {
            let row = adw::ActionRow::builder()
                .title(gtk::glib::markup_escape_text(&format!("{} — {}", c.artist, c.title)))
                .subtitle(gtk::glib::markup_escape_text(&format!(
                    "{} · {}",
                    c.provider,
                    if c.synced { "synced" } else { "plain text" }
                )))
                .activatable(true)
                .build();
            list.append(&row);
        }
        let scroller = gtk::ScrolledWindow::builder()
            .child(&list)
            .min_content_height(120)
            .max_content_height(360)
            .propagate_natural_height(true)
            .build();
        dialog.set_extra_child(Some(&scroller));
        dialog.add_response("cancel", "Cancel");
        dialog.set_close_response("cancel");
        let (ctx, d) = (self.ctx.clone(), dialog.clone());
        list.connect_row_activated(move |_, row| {
            if let Some(c) = candidates.get(row.index() as usize) {
                ctx.handle.lyrics(LyricsCommand::Choose(c.clone()));
            }
            d.close();
        });
        dialog.present(Some(anchor));
    }
}

#[cfg(test)]
mod tests {
    use super::active_index;

    #[test]
    fn the_active_line_is_the_last_one_started() {
        let t = [Some(1000), Some(5000), Some(9000)];
        assert_eq!(active_index(&t, 0), None);
        assert_eq!(active_index(&t, 1000), Some(0));
        assert_eq!(active_index(&t, 8999), Some(1));
        assert_eq!(active_index(&t, 60_000), Some(2));
    }
}
