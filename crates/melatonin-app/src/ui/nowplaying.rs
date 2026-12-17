//! Now-playing panel (plan 7.7, 10.4, 10.5): cover, title and artists, optional technical details
//! and the lyrics.
//!
//! What the panel shows is up to the user (cover, title and artists, technical details): the ⋯
//! menu toggles each, stored in the `interface.now_playing_*` settings.
//!
//! Synced lyrics highlight the line being sung and keep it in the middle of the panel (a 100 ms
//! timer that only does work while the panel is on screen); clicking a line seeks there. The sync
//! indicator reads None / Unsynced / Synced, or two buttons to switch when both versions exist.
//! The source button (like the output button in the playbar) lists where the lyrics can come from.
//! Nothing here asks which lyrics to use: a default is picked automatically.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use melatonin_core::lyrics::Lyrics;
use melatonin_core::model::TrackMeta;
use melatonin_service::{
    ArtworkTarget, Candidate, Event, FoundLyrics, LyricsCommand, LyricsSource, LyricsState, PlayerCommand,
    PlayerSnapshot,
};
use melatonin_storage::state_keys;

use super::artwork;
use super::ctx::{Ctx, fmt_clock};

const ART: i32 = 280;
/// Width of the lyrics source button's text, in characters; longer names end in "…".
const SOURCE_LABEL_CHARS: i32 = 12;

/// Which line is shown where, for the active-line tracking.
#[derive(Default)]
struct Lines {
    rows: Vec<gtk::ListBoxRow>,
    times: Vec<Option<u64>>,
    synced: bool,
    active: Option<usize>,
}

/// What the sync indicator in the lyrics header shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncIndicator {
    /// No lyrics (also while they load or are turned off).
    None,
    /// Only plain text exists (not clickable).
    Unsynced,
    /// Only synced lyrics exist (not clickable).
    Synced,
    /// Both exist: two buttons, the shown one is active.
    Both { synced_shown: bool },
}

pub fn sync_indicator(found: Option<&FoundLyrics>, prefer_synced: bool) -> SyncIndicator {
    match found {
        None => SyncIndicator::None,
        Some(f) if !f.lyrics.synced => SyncIndicator::Unsynced,
        Some(f) if f.plain.is_some() => SyncIndicator::Both {
            synced_shown: prefer_synced,
        },
        Some(_) => SyncIndicator::Synced,
    }
}

/// The version of the lyrics to show.
pub fn lyrics_to_show(f: &FoundLyrics, prefer_synced: bool) -> &Lyrics {
    match (&f.plain, prefer_synced) {
        (Some(plain), false) if f.lyrics.synced => plain,
        _ => &f.lyrics,
    }
}

/// Short name of a lyrics source for the source button and its popover.
pub fn source_name(source: &LyricsSource) -> String {
    match source {
        LyricsSource::Override => "Your own lyrics".to_string(),
        LyricsSource::Embedded => "File tags".to_string(),
        LyricsSource::LocalFile(p) => p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Lyrics file".into()),
        LyricsSource::Online { provider, .. } => provider.clone(),
    }
}

/// The technical details of a track as (label, value) lines; unknown values are left out.
pub fn tech_lines(meta: &TrackMeta) -> Vec<(&'static str, String)> {
    let a = &meta.audio;
    let mut out = Vec::new();
    if let Some(c) = a.codec.as_ref().filter(|c| !c.is_empty()) {
        out.push(("Format", c.clone()));
    }
    if let Some(r) = a.sample_rate {
        let khz = f64::from(r) / 1000.0;
        out.push((
            "Sample rate",
            if (khz - khz.round()).abs() < 0.05 {
                format!("{khz:.0} kHz")
            } else {
                format!("{khz:.1} kHz")
            },
        ));
    }
    if let Some(b) = a.bit_depth {
        out.push(("Bit depth", format!("{b}-bit")));
    }
    if let Some(c) = a.channels {
        out.push((
            "Channels",
            match c {
                1 => "Mono".to_string(),
                2 => "Stereo".to_string(),
                n => format!("{n} channels"),
            },
        ));
    }
    if let Some(b) = a.bitrate_kbps {
        out.push(("Bitrate", format!("{b} kbps")));
    }
    if let Some(d) = a.duration_ms {
        out.push(("Length", fmt_clock(d)));
    }
    let rg = &meta.replaygain;
    if let Some(g) = rg.track_gain_db {
        out.push((
            "Track gain",
            match rg.track_peak {
                Some(p) => format!("{g:+.1} dB (peak {p:.2})"),
                None => format!("{g:+.1} dB"),
            },
        ));
    }
    if let Some(g) = rg.album_gain_db {
        out.push((
            "Album gain",
            match rg.album_peak {
                Some(p) => format!("{g:+.1} dB (peak {p:.2})"),
                None => format!("{g:+.1} dB"),
            },
        ));
    }
    out
}

/// What a row of the source popover does when activated.
#[derive(Clone)]
enum RowAction {
    None,
    Local(FoundLyrics),
    Choose(Candidate),
    Search,
    Refresh,
    Save,
}

#[derive(Clone)]
pub struct NowPlaying {
    root: gtk::Box,
    inner: Rc<Inner>,
}

struct Inner {
    ctx: Ctx,
    art: gtk::Stack,
    /// The track whose cover is shown (the enlarged view opens it).
    art_track: Rc<RefCell<Option<PathBuf>>>,
    title: gtk::Label,
    artists: gtk::Label,
    tech_box: gtk::Box,
    has_tech: Cell<bool>,
    view_checks: [gtk::CheckButton; 4],
    /// The popover with those checks. The window's header button shows it.
    view_pop: gtk::Popover,
    /// The lyrics header and list, hidden while lyrics are turned off.
    lyrics_parts: [gtk::Widget; 2],
    /// Set while the checks are being synced from the config (so that does not write it back).
    applying: Cell<bool>,
    stack: gtk::Stack,
    status: adw::StatusPage,
    list: gtk::ListBox,
    scroller: gtk::ScrolledWindow,
    sync_label: gtk::Label,
    sync_buttons: gtk::Box,
    synced_btn: gtk::ToggleButton,
    plain_btn: gtk::ToggleButton,
    source_button: gtk::MenuButton,
    /// The source button's text. Fixed width and ellipsized: a longer source name must not widen the panel and the window.
    source_label: gtk::Label,
    source_pop: gtk::Popover,
    source_list: gtk::ListBox,
    source_actions: RefCell<Vec<RowAction>>,
    entry: Cell<Option<u64>>,
    track: RefCell<Option<PathBuf>>,
    found: RefCell<Option<FoundLyrics>>,
    local_sources: RefCell<Vec<FoundLyrics>>,
    candidates: RefCell<Vec<Candidate>>,
    /// An online search the user asked for is running.
    searching: Cell<bool>,
    /// An online search finished for this track (so an empty list means "nothing found").
    searched: Cell<bool>,
    lines: RefCell<Lines>,
    /// Lyrics that arrived before the player said the track changed (the services run in
    /// parallel, so the order of their events is not fixed).
    early: RefCell<Option<(PathBuf, LyricsState)>>,
    early_local: RefCell<Option<(PathBuf, Vec<FoundLyrics>)>>,
    prefer_synced: Cell<bool>,
}

/// The title and the artists sit together at their natural height, inside a block that always reserves two lines
/// of each, so the lyrics below do not jump when the next song has a longer or shorter name. (Padding each label to
/// two lines instead left a blank line between a one-line title and the artists.)
fn reserve_name_lines(title: &gtk::Label, artists: &gtk::Label) {
    let Some(block) = title.parent().and_downcast::<gtk::Box>() else {
        return;
    };
    let lines = |l: &gtk::Label| l.create_pango_layout(Some("Ag\nAg")).pixel_size().1;
    block.set_height_request(lines(title) + block.spacing() + lines(artists));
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
        let art_track: Rc<RefCell<Option<PathBuf>>> = Rc::default();
        {
            let (ctx, art_track) = (ctx.clone(), art_track.clone());
            artwork::on_click(&art, move |w| {
                if let Some(p) = art_track.borrow().clone() {
                    artwork::present_viewer(&ctx.art, w, ArtworkTarget::Track(p), None);
                }
            });
        }
        let title = gtk::Label::new(None);
        title.add_css_class("mel-title");
        let artists = gtk::Label::new(None);
        artists.add_css_class("mel-subtitle");
        // Long names wrap to two lines, then end in "…". An ellipsized label has no minimum width of its own, so a
        // long title can never push the panel (and the window) wider.
        for l in [&title, &artists] {
            l.set_wrap(true);
            l.set_lines(2);
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            l.set_xalign(0.0);
        }
        let names = gtk::Box::new(gtk::Orientation::Vertical, 2);
        names.append(&title);
        names.append(&artists);
        reserve_name_lines(&title, &artists);
        let tech_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        tech_box.set_visible(false);

        // Panel options: what the panel shows.
        let view_col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let view_pop = gtk::Popover::new();
        view_pop.set_child(Some(&view_col));
        let view_checks = [
            "Show cover",
            "Show title and artists",
            "Show technical details",
            "Show lyrics",
        ]
        .map(|label| {
            let c = gtk::CheckButton::with_label(label);
            c.set_margin_start(6);
            c.set_margin_end(6);
            c.set_margin_top(3);
            c.set_margin_bottom(3);
            view_col.append(&c);
            c
        });

        // Lyrics header: heading, sync indicator, source button, panel options.
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.set_margin_top(8);
        header.set_margin_bottom(8);
        let heading = gtk::Label::new(Some("Lyrics"));
        heading.add_css_class("mel-title");
        heading.set_hexpand(true);
        heading.set_xalign(0.0);
        let sync_label = gtk::Label::new(None);
        sync_label.set_visible(false);
        sync_label.add_css_class("mel-dim");
        let synced_btn = gtk::ToggleButton::with_label("Synced");
        let plain_btn = gtk::ToggleButton::with_label("Unsynced");
        plain_btn.set_group(Some(&synced_btn));
        let sync_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        sync_buttons.add_css_class("linked");
        sync_buttons.append(&synced_btn);
        sync_buttons.append(&plain_btn);
        sync_buttons.set_visible(false);
        let source_list = gtk::ListBox::new();
        source_list.set_selection_mode(gtk::SelectionMode::None);
        source_list.add_css_class("navigation-sidebar");
        let source_pop = gtk::Popover::new();
        source_pop.set_child(Some(&source_list));
        let source_label = gtk::Label::new(Some("Source"));
        source_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        source_label.set_width_chars(SOURCE_LABEL_CHARS);
        source_label.set_max_width_chars(SOURCE_LABEL_CHARS);
        let source_button = gtk::MenuButton::builder()
            .child(&source_label)
            .tooltip_text("Where the lyrics come from")
            .popover(&source_pop)
            .css_classes(["flat"])
            .build();
        source_button.update_property(&[gtk::accessible::Property::Label("Lyrics source")]);
        header.append(&heading);
        header.append(&sync_label);
        header.append(&sync_buttons);
        header.append(&source_button);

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
            names.upcast_ref(),
            tech_box.upcast_ref(),
            header.upcast_ref(),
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
        let inner = Rc::new(Inner {
            ctx: ctx.clone(),
            art,
            art_track,
            title,
            artists,
            tech_box,
            has_tech: Cell::new(false),
            view_checks,
            view_pop,
            lyrics_parts: [header.clone().upcast(), stack.clone().upcast()],
            applying: Cell::new(false),
            stack,
            status,
            list,
            scroller,
            sync_label,
            sync_buttons,
            synced_btn,
            plain_btn,
            source_button,
            source_label,
            source_pop,
            source_list,
            source_actions: RefCell::default(),
            entry: Cell::new(None),
            track: RefCell::default(),
            found: RefCell::default(),
            local_sources: RefCell::default(),
            candidates: RefCell::default(),
            searching: Cell::new(false),
            searched: Cell::new(false),
            lines: RefCell::default(),
            early: RefCell::default(),
            early_local: RefCell::default(),
            prefer_synced: Cell::new(prefer_synced),
        });
        let this = NowPlaying { root, inner };
        this.wire();
        this.apply_config();
        this.inner.update_sync_indicator();
        this.inner.render_sources();
        this
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Re-read what the panel shows from the settings.
    pub fn apply_config(&self) {
        let i = &self.inner;
        let (cfg, lyrics_on) = {
            let st = i.ctx.state.borrow();
            (st.config.interface.clone(), st.config.lyrics.enabled)
        };
        i.applying.set(true);
        for (check, on) in i.view_checks.iter().zip([
            cfg.now_playing_show_cover,
            cfg.now_playing_show_title,
            cfg.now_playing_show_tech,
            lyrics_on,
        ]) {
            check.set_active(on);
        }
        i.applying.set(false);
        i.art.set_visible(cfg.now_playing_show_cover);
        if let Some(names) = i.title.parent() {
            names.set_visible(cfg.now_playing_show_title);
        }
        i.reserve_name_lines();
        i.tech_box.set_visible(cfg.now_playing_show_tech && i.has_tech.get());
        for w in &i.lyrics_parts {
            w.set_visible(lyrics_on);
        }
    }

    /// The panel's options (cover, title, technical details, lyrics), for the window's header button.
    pub fn options_popover(&self) -> gtk::Popover {
        self.inner.view_pop.clone()
    }

    fn wire(&self) {
        let i = &self.inner;
        // Panel options write the settings (the reload then calls `apply_config`).
        // "Show lyrics" is the same setting as the switch in the settings window (`lyrics.enabled`).
        for (check, key) in i.view_checks.iter().zip([
            ["interface", "now_playing_show_cover"],
            ["interface", "now_playing_show_title"],
            ["interface", "now_playing_show_tech"],
            ["lyrics", "enabled"],
        ]) {
            let inner = i.clone();
            check.connect_toggled(move |c| {
                if !inner.applying.get() {
                    inner.ctx.set_config_bool(&key, c.is_active());
                }
            });
        }
        // Sync buttons (only visible when both versions exist).
        for (btn, synced) in [(&i.synced_btn, true), (&i.plain_btn, false)] {
            let inner = i.clone();
            btn.connect_toggled(move |b| {
                if !b.is_active() || inner.applying.get() {
                    return;
                }
                inner.prefer_synced.set(synced);
                inner.ctx.handle.save_ui_state(state_keys::LYRICS_SYNCED_VIEW, &synced);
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
        // The source popover: opening it looks for online alternatives once per track.
        {
            let inner = i.clone();
            i.source_pop.connect_show(move |_| {
                if !inner.searched.get() && !inner.searching.get() && inner.track.borrow().is_some() {
                    inner.searching.set(true);
                    inner.ctx.handle.lyrics(LyricsCommand::FindOnline);
                }
                inner.render_sources();
            });
        }
        {
            let inner = i.clone();
            i.source_list.connect_row_activated(move |_, row| {
                let action = inner.source_actions.borrow().get(row.index() as usize).cloned();
                match action {
                    Some(RowAction::Local(f)) => {
                        inner.source_pop.popdown();
                        inner.ctx.handle.lyrics(LyricsCommand::UseLocal(f));
                    }
                    Some(RowAction::Choose(c)) => {
                        inner.source_pop.popdown();
                        inner.ctx.handle.lyrics(LyricsCommand::Choose(c));
                    }
                    Some(RowAction::Search) => {
                        inner.searching.set(true);
                        inner.ctx.handle.lyrics(LyricsCommand::FindOnline);
                        inner.render_sources();
                    }
                    Some(RowAction::Refresh) => {
                        inner.source_pop.popdown();
                        inner.searched.set(false);
                        inner.candidates.borrow_mut().clear();
                        inner.ctx.handle.lyrics(LyricsCommand::Refresh);
                    }
                    Some(RowAction::Save) => {
                        inner.source_pop.popdown();
                        inner.save_lyrics();
                    }
                    Some(RowAction::None) | None => {}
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
            Event::LyricsLocal { track, sources } => {
                if i.track.borrow().as_ref() == Some(track) {
                    *i.local_sources.borrow_mut() = sources.clone();
                    i.render_sources();
                } else {
                    *i.early_local.borrow_mut() = Some((track.clone(), sources.clone()));
                }
            }
            Event::LyricsCandidates {
                track,
                candidates,
                requested,
            } if i.track.borrow().as_ref() == Some(track) => {
                if *requested {
                    i.searching.set(false);
                    i.searched.set(true);
                    *i.candidates.borrow_mut() = candidates.clone();
                } else if i.candidates.borrow().is_empty() {
                    // An automatic lookup's alternatives: kept for the popover, nothing opens.
                    *i.candidates.borrow_mut() = candidates.clone();
                }
                i.render_sources();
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
    /// Re-measured each time, so it follows font and text-size changes.
    fn reserve_name_lines(&self) {
        reserve_name_lines(&self.title, &self.artists);
    }

    fn on_player(&self, s: &PlayerSnapshot) {
        let id = s.current.as_ref().map(|e| e.id);
        if id == self.entry.get() {
            return;
        }
        self.entry.set(id);
        *self.found.borrow_mut() = None;
        *self.lines.borrow_mut() = Lines::default();
        self.local_sources.borrow_mut().clear();
        self.candidates.borrow_mut().clear();
        self.searching.set(false);
        self.searched.set(false);
        let Some(e) = &s.current else {
            *self.track.borrow_mut() = None;
            *self.art_track.borrow_mut() = None;
            self.title.set_text("");
            self.artists.set_text("");
            self.set_tech(None);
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
                self.set_tech(Some(&t.meta));
            }
            None => {
                self.title.set_text(&melatonin_core::model::file_stem_lossy(&e.path));
                self.artists.set_text("");
                self.set_tech(None);
            }
        }
        self.reserve_name_lines();
        *self.art_track.borrow_mut() = Some(e.path.clone());
        artwork::show(&self.ctx.art, &self.art, ArtworkTarget::Track(e.path.clone()), 384);
        self.show_status("Looking for lyrics…", "");
        if let Some((track, sources)) = self.early_local.borrow_mut().take()
            && track == e.path
        {
            *self.local_sources.borrow_mut() = sources;
        }
        let early = self.early.borrow_mut().take();
        if let Some((track, state)) = early
            && track == e.path
        {
            self.on_lyrics(&state);
        }
        self.render_sources();
    }

    /// Fill the technical details (`None`: nothing to show).
    fn set_tech(&self, meta: Option<&TrackMeta>) {
        while let Some(c) = self.tech_box.first_child() {
            self.tech_box.remove(&c);
        }
        let lines = meta.map(tech_lines).unwrap_or_default();
        for (label, value) in &lines {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let l = gtk::Label::new(Some(label));
            l.add_css_class("mel-dim");
            l.set_xalign(0.0);
            l.set_hexpand(true);
            let v = gtk::Label::new(Some(value));
            v.set_xalign(1.0);
            v.set_wrap(true);
            v.add_css_class("numeric");
            row.append(&l);
            row.append(&v);
            self.tech_box.append(&row);
        }
        self.has_tech.set(!lines.is_empty());
        let show = self.ctx.state.borrow().config.interface.now_playing_show_tech;
        self.tech_box.set_visible(show && !lines.is_empty());
    }

    fn show_status(&self, title: &str, description: &str) {
        self.status.set_title(title);
        self.status.set_description(Some(description));
        self.stack.set_visible_child_name("status");
        *self.found.borrow_mut() = None;
        self.update_sync_indicator();
        self.set_source_text("Source");
    }

    fn set_source_text(&self, text: &str) {
        self.source_label.set_text(text);
        self.source_button
            .set_tooltip_text(Some(&format!("Lyrics source: {text}")));
    }

    fn on_lyrics(&self, state: &LyricsState) {
        match state {
            LyricsState::Disabled => self.show_status("Lyrics are turned off", "You can turn them on in the settings."),
            LyricsState::Searching => self.show_status("Looking for lyrics…", "Asking the online providers."),
            LyricsState::NotFound => self.show_status("No lyrics found", "Try the source button to search again."),
            LyricsState::Found(f) => {
                *self.found.borrow_mut() = Some(f.clone());
                self.render_lyrics();
            }
        }
        self.render_sources();
    }

    /// The indicator in the header: nothing, Unsynced, Synced, or both as buttons.
    fn update_sync_indicator(&self) {
        let found = self.found.borrow();
        let ind = sync_indicator(found.as_ref(), self.prefer_synced.get());
        self.applying.set(true);
        match ind {
            SyncIndicator::None | SyncIndicator::Unsynced | SyncIndicator::Synced => {
                self.sync_buttons.set_visible(false);
                // "None" says nothing the empty panel does not: only show a label when lyrics exist.
                self.sync_label.set_visible(ind != SyncIndicator::None);
                self.sync_label.set_text(match ind {
                    SyncIndicator::Unsynced => "Unsynced",
                    SyncIndicator::Synced => "Synced",
                    _ => "",
                });
            }
            SyncIndicator::Both { synced_shown } => {
                self.sync_label.set_visible(false);
                self.sync_buttons.set_visible(true);
                self.synced_btn.set_active(synced_shown);
                self.plain_btn.set_active(!synced_shown);
            }
        }
        self.applying.set(false);
    }

    fn render_lyrics(&self) {
        let Some(found) = self.found.borrow().clone() else {
            return;
        };
        self.list.remove_all();
        let lyrics = lyrics_to_show(&found, self.prefer_synced.get()).clone();
        let synced = lyrics.synced;
        let mut lines = Lines {
            synced,
            ..Default::default()
        };
        for l in &lyrics.lines {
            let label = gtk::Label::new(Some(if l.text.is_empty() { " " } else { &l.text }));
            label.set_wrap(true);
            label.set_xalign(0.0);
            label.set_selectable(false);
            label.add_css_class("mel-lyrics-line");
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&label));
            row.set_activatable(synced && l.time_ms.is_some());
            self.list.append(&row);
            lines.rows.push(row);
            lines.times.push(l.time_ms);
        }
        *self.lines.borrow_mut() = lines;
        self.update_sync_indicator();
        self.set_source_text(&source_name(&found.source));
        self.stack.set_visible_child_name("lyrics");
        self.scroller.vadjustment().set_value(0.0);
    }

    /// Rebuild the source popover: local sources, online alternatives, and the actions.
    /// "Save lyrics…": ask where, then write the lyrics being shown as a `.lrc` (synced) or plain text file.
    fn save_lyrics(self: &Rc<Self>) {
        let (Some(found), Some(audio)) = (self.found.borrow().clone(), self.track.borrow().clone()) else {
            return;
        };
        // What the panel shows: the synced version when it is chosen and exists, otherwise plain text.
        let lyrics = if found.lyrics.synced && self.prefer_synced.get() {
            found.lyrics.clone()
        } else if found.lyrics.synced {
            found
                .plain
                .clone()
                .unwrap_or_else(|| melatonin_core::lyrics::Lyrics::from_plain(&found.lyrics.plain_text()))
        } else {
            found.lyrics.clone()
        };
        let header = match self.ctx.db.track_by_path(&audio).ok().flatten() {
            Some(t) => melatonin_core::lyrics::LrcHeader {
                title: t.display_title(),
                artist: t.meta.artists.join(&self.ctx.artist_separator()),
                album: t.meta.album.clone().unwrap_or_default(),
            },
            None => melatonin_core::lyrics::LrcHeader::default(),
        };
        let plain_ext = self.ctx.state.borrow().config.lyrics.plain_extension.clone();
        let name = melatonin_core::lyrics::lyrics_file_name(&audio, lyrics.synced, &plain_ext);
        let dialog = gtk::FileDialog::builder()
            .title("Save lyrics")
            .initial_name(name)
            .build();
        if let Some(dir) = audio.parent() {
            dialog.set_initial_folder(Some(&gtk::gio::File::for_path(dir)));
        }
        let text = lyrics.to_file_text(&header);
        let (inner, window) = (self.clone(), self.source_button.root().and_downcast::<gtk::Window>());
        dialog.save(window.as_ref(), gtk::gio::Cancellable::NONE, move |result| {
            // Cancelled: nothing to do.
            let Some(path) = result.ok().and_then(|f| f.path()) else {
                return;
            };
            let inner = inner.clone();
            let paths = inner.ctx.state.borrow().paths.clone();
            gtk::glib::spawn_future_local(async move {
                let target = path.clone();
                let written = gtk::gio::spawn_blocking(move || {
                    melatonin_core::fs_safety::AppFs::new(&paths).write_user_chosen_lyrics(
                        &target,
                        text.as_bytes(),
                        melatonin_core::fs_safety::UserAuthorization::user_requested("save lyrics"),
                    )
                })
                .await;
                match written {
                    Ok(Ok(())) => {
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        inner.ctx.toast(&format!("Saved {name}"));
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "could not save lyrics");
                        inner.ctx.toast("Could not save the lyrics. Pick a name ending in .lrc or .txt in a folder you can write to.");
                    }
                    Err(_) => inner.ctx.toast("Could not save the lyrics."),
                }
            });
        });
    }

    fn render_sources(&self) {
        self.source_list.remove_all();
        let mut actions = Vec::new();
        let current = self.found.borrow().as_ref().map(|f| f.source.clone());
        let row = |text: &str, checked: bool, sensitive: bool| {
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let tick = gtk::Image::from_icon_name("object-select-symbolic");
            tick.set_opacity(if checked { 1.0 } else { 0.0 });
            let l = gtk::Label::new(Some(text));
            l.set_xalign(0.0);
            l.set_hexpand(true);
            b.append(&tick);
            b.append(&l);
            let r = gtk::ListBoxRow::new();
            r.set_child(Some(&b));
            r.set_activatable(sensitive);
            r.set_sensitive(sensitive);
            r
        };
        for f in self.local_sources.borrow().iter() {
            let kind = if f.lyrics.synced { "synced" } else { "plain text" };
            let text = format!("{} · {kind}", source_name(&f.source));
            self.source_list
                .append(&row(&text, current.as_ref() == Some(&f.source), true));
            actions.push(RowAction::Local(f.clone()));
        }
        for c in self.candidates.borrow().iter() {
            let is_current = matches!(&current, Some(LyricsSource::Online { provider, id })
                if *provider == c.provider && *id == c.id);
            let kind = if c.synced { "synced" } else { "plain text" };
            self.source_list
                .append(&row(&format!("{} · {kind}", c.provider), is_current, true));
            actions.push(RowAction::Choose(c.clone()));
        }
        if self.searching.get() {
            self.source_list.append(&row("Searching…", false, false));
            actions.push(RowAction::None);
        } else if self.searched.get() && self.candidates.borrow().is_empty() && self.local_sources.borrow().is_empty() {
            self.source_list.append(&row("Nothing found online", false, false));
            actions.push(RowAction::None);
        }
        if self.track.borrow().is_none() {
            // Nothing playing: say so instead of showing an empty popover.
            self.source_list.append(&row("None (nothing playing)", false, false));
            actions.push(RowAction::None);
        } else {
            self.source_list
                .append(&row("Search online again", false, !self.searching.get()));
            actions.push(RowAction::Search);
            self.source_list.append(&row("Refresh lyrics", false, true));
            actions.push(RowAction::Refresh);
            self.source_list
                .append(&row("Save lyrics…", false, self.found.borrow().is_some()));
            actions.push(RowAction::Save);
        }
        *self.source_actions.borrow_mut() = actions;
    }

    /// Highlight the line being sung and center it.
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
}

#[cfg(test)]
mod tests {
    use melatonin_core::model::{AudioProperties, ReplayGainInfo};

    use super::*;

    fn found(synced: bool, plain: bool) -> FoundLyrics {
        FoundLyrics {
            lyrics: if synced {
                melatonin_core::lyrics::parse_lrc("[00:01.00]a")
            } else {
                Lyrics::from_plain("a")
            },
            source: LyricsSource::Embedded,
            plain: plain.then(|| Lyrics::from_plain("a")),
        }
    }

    #[test]
    fn the_active_line_is_the_last_one_started() {
        let t = [Some(1000), Some(5000), Some(9000)];
        assert_eq!(active_index(&t, 0), None);
        assert_eq!(active_index(&t, 1000), Some(0));
        assert_eq!(active_index(&t, 8999), Some(1));
        assert_eq!(active_index(&t, 60_000), Some(2));
    }

    /// Regression: "Synced" used to show before any lyrics had loaded.
    #[test]
    fn the_sync_indicator_follows_what_was_found() {
        for prefer in [true, false] {
            assert_eq!(
                sync_indicator(None, prefer),
                SyncIndicator::None,
                "loading or not found"
            );
            assert_eq!(
                sync_indicator(Some(&found(false, false)), prefer),
                SyncIndicator::Unsynced
            );
            assert_eq!(sync_indicator(Some(&found(true, false)), prefer), SyncIndicator::Synced);
            assert_eq!(
                sync_indicator(Some(&found(true, true)), prefer),
                SyncIndicator::Both { synced_shown: prefer }
            );
        }
    }

    #[test]
    fn only_a_real_second_version_can_be_switched_to() {
        let both = found(true, true);
        assert!(lyrics_to_show(&both, true).synced);
        assert!(!lyrics_to_show(&both, false).synced);
        // Synced only: the preference never turns it into stripped text.
        let synced = found(true, false);
        assert!(lyrics_to_show(&synced, false).synced);
        assert!(!lyrics_to_show(&found(false, false), true).synced);
    }

    #[test]
    fn technical_details_skip_what_is_unknown() {
        let mut m = TrackMeta {
            audio: AudioProperties {
                duration_ms: Some(185_000),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
                bitrate_kbps: Some(900),
                codec: Some("FLAC".into()),
                duration_source: None,
            },
            replaygain: ReplayGainInfo {
                track_gain_db: Some(-6.5),
                track_peak: Some(0.98),
                album_gain_db: Some(2.0),
                album_peak: None,
            },
            ..Default::default()
        };
        let lines = tech_lines(&m);
        let get = |k: &str| lines.iter().find(|(l, _)| *l == k).map(|(_, v)| v.as_str());
        assert_eq!(get("Format"), Some("FLAC"));
        assert_eq!(get("Sample rate"), Some("44.1 kHz"));
        assert_eq!(get("Bit depth"), Some("16-bit"));
        assert_eq!(get("Channels"), Some("Stereo"));
        assert_eq!(get("Bitrate"), Some("900 kbps"));
        assert_eq!(get("Length"), Some("3:05"));
        assert_eq!(get("Track gain"), Some("-6.5 dB (peak 0.98)"));
        assert_eq!(get("Album gain"), Some("+2.0 dB"));
        m.audio.sample_rate = Some(48_000);
        m.audio.bit_depth = None;
        m.replaygain = ReplayGainInfo::default();
        let lines = tech_lines(&m);
        assert!(lines.iter().any(|(l, v)| *l == "Sample rate" && v == "48 kHz"));
        assert!(!lines.iter().any(|(l, _)| *l == "Bit depth" || l.contains("gain")));
        assert!(tech_lines(&TrackMeta::default()).is_empty());
    }
}
