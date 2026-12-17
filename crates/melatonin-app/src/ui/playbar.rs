//! Bottom playback bar (spec §9, plan 7.8): cover (click to enlarge), title and artists from the
//! library (the title links to where the track came from), transport, the waveform seek bar,
//! stop / shuffle / repeat, the output-device menu and volume.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use melatonin_audio::PlayState;
use melatonin_audio::devices::{DeviceKind, OutputDevice};
use melatonin_core::model::{PlaybackSource, RepeatMode};
use melatonin_service::{ArtworkTarget, Event, PlayerCommand, PlayerSnapshot};

use super::Shared;
use super::artwork;
use super::ctx::{Ctx, fmt_clock};
use super::nav::Route;
use super::waveform::SeekBar;

/// A track's waveform peaks, as the service sends them.
type Peaks = (std::path::PathBuf, Vec<u8>);

const ART: i32 = 56;
/// Width of the two clocks around the seek bar (the same, so the bar is centered between them).
const CLOCK_W: i32 = 48;

#[derive(Clone)]
pub struct Playbar {
    root: gtk::Box,
    ctx: Ctx,
    art: gtk::Stack,
    title: gtk::Button,
    artist: gtk::Label,
    play: gtk::Button,
    seekbar: SeekBar,
    volume: gtk::Scale,
    shuffle: gtk::ToggleButton,
    repeat: gtk::Button,
    /// Every device the engine reported.
    devices: Rc<RefCell<Vec<OutputDevice>>>,
    /// The devices shown in the popover, in row order.
    shown_devices: Rc<RefCell<Vec<OutputDevice>>>,
    current_device: Rc<RefCell<String>>,
    device_list: gtk::ListBox,
    state: Shared,
    /// Queue entry shown now: when it changes the waveform and the cover are replaced.
    entry: Cell<Option<u64>>,
    current_path: Rc<RefCell<Option<std::path::PathBuf>>>,
    /// The last waveform received, which can arrive just before the player's track change.
    last_waveform: Rc<RefCell<Option<Peaks>>>,
    source: Rc<RefCell<Option<PlaybackSource>>>,
    duration_ms: Rc<Cell<Option<u64>>>,
    repeat_mode: Rc<Cell<RepeatMode>>,
    updating: Rc<Cell<bool>>,
    /// After a click on play/pause: the state the click asked for, until the player confirms it (or 1 s passes).
    expected_play: Rc<Cell<Option<(bool, std::time::Instant)>>>,
}

/// The speaker icon for a volume level (0..=1).
fn volume_icon(v: f64) -> &'static str {
    if v <= 0.0 {
        "audio-volume-muted-symbolic"
    } else if v < 0.34 {
        "audio-volume-low-symbolic"
    } else if v < 0.67 {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}

/// The volume slider's tooltip: the slider position in percent and the gain it applies in dB. The slider is cubic
/// (the engine plays at position³), so the gain is 20·log10(position³) = 60·log10(position).
fn volume_label(v: f64) -> String {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0 {
        return "0% (−∞ dB)".into();
    }
    let db = 60.0 * v.log10();
    let db = if db > -0.05 {
        "0 dB".to_string()
    } else {
        format!("−{:.1} dB", -db)
    };
    format!("{:.0}% ({db})", v * 100.0)
}

/// Show the level on the volume slider (tooltip and screen readers).
fn label_volume(slider: &gtk::Scale, v: f64) {
    let text = volume_label(v);
    slider.set_tooltip_text(Some(&text));
    slider.update_property(&[gtk::accessible::Property::ValueText(&text)]);
}

fn show_volume(mute: &gtk::Button, v: f64) {
    mute.set_icon_name(volume_icon(v));
    let tip = if v <= 0.0 { "Unmute" } else { "Mute" };
    mute.set_tooltip_text(Some(tip));
    mute.update_property(&[gtk::accessible::Property::Label(tip)]);
}

/// What the play/pause button shows: the player's state, except right after a click, when an update sent before
/// the click must not flip the icon back. After 1 s the player's word wins (the click may have done nothing).
fn shown_playing(reported: bool, expected: Option<(bool, std::time::Instant)>, now: std::time::Instant) -> bool {
    match expected {
        Some((want, at)) if now.duration_since(at) < std::time::Duration::from_secs(1) => want,
        _ => reported,
    }
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(icon);
    b.set_tooltip_text(Some(tooltip));
    b.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    b.add_css_class("flat");
    b
}

fn device_icon(k: DeviceKind) -> &'static str {
    match k {
        DeviceKind::Usb => "audio-card-symbolic",
        DeviceKind::Bluetooth => "bluetooth-symbolic",
        DeviceKind::Hdmi => "video-display-symbolic",
        DeviceKind::Internal | DeviceKind::Unknown => "audio-speakers-symbolic",
    }
}

/// The two clocks around the seek bar: elapsed on the left; the length, or the time remaining
/// (with a minus sign) on the right. Without a known length the right one reads 0:00.
pub fn clock_labels(pos_ms: u64, dur_ms: Option<u64>, remaining: bool) -> (String, String) {
    let left = fmt_clock(pos_ms);
    let right = match dur_ms.filter(|d| *d > 0) {
        Some(d) if remaining => format!("-{}", fmt_clock(d.saturating_sub(pos_ms))),
        Some(d) => fmt_clock(d),
        None => "0:00".to_string(),
    };
    (left, right)
}

/// The center column (transport and seek bar) takes this share of the playbar, like Spotify's ...
const CENTER_SHARE: f64 = 0.4;
/// ... up to this width, so on wide windows the seek bar does not run across the whole screen.
const CENTER_MAX: i32 = 722;
/// The center column (without its margins) is never narrower than this: transport, clocks and a usable seek bar.
const CENTER_MIN: i32 = 300;

/// Where the playbar's columns go in a bar `width` px wide: (x of the center column, its width). The center is
/// `CENTER_SHARE` of the bar (at most `CENTER_MAX`, at least what it needs) and sits in the middle of the window;
/// the left column gets everything before it and the right column everything after it. When the sides need more
/// room than that leaves, the center shrinks first (down to `center_min`), and only then gives up being centered.
fn playbar_columns(width: i32, left_min: i32, center_min: i32, right_min: i32) -> (i32, i32) {
    let target = ((width as f64 * CENTER_SHARE).round() as i32).min(CENTER_MAX);
    let room_centered = width - 2 * left_min.max(right_min);
    let center = target.min(room_centered).max(center_min);
    let room = (width - left_min - right_min).max(center_min);
    let center = center.min(room);
    let x = ((width - center) / 2)
        .max(left_min)
        .min(width - right_min - center)
        .max(0);
    (x, center)
}

impl Playbar {
    pub fn new(ctx: &Ctx, state: Shared) -> Self {
        let handle = ctx.handle.clone();
        // Three columns sized like Spotify's playbar (`playbar_columns`): the transport and the seek bar in the middle
        // of the window, 40% of its width up to 722 px; the track info and the buttons beside it.
        // The CenterBox keeps the center column in the middle of the window; its width is set from the bar's width
        // (an invisible probe over the bar reports it), after the layout pass that reported it.
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.add_css_class("mel-playbar");
        let bar = gtk::CenterBox::new();
        bar.set_hexpand(true);
        let overlay = gtk::Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_child(Some(&bar));
        let probe = gtk::DrawingArea::new();
        probe.set_can_target(false);
        overlay.add_overlay(&probe);
        overlay.set_measure_overlay(&probe, false);
        root.append(&overlay);

        // Left: cover and track info.
        let art = artwork::new_art(ART);
        let art_button = gtk::Button::builder()
            .child(&art)
            .css_classes(["flat", "mel-image-button"])
            .tooltip_text("Show the cover larger")
            .focus_on_click(false)
            .build();
        art_button.update_property(&[gtk::accessible::Property::Label("Show the cover larger")]);
        let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
        // Fills the left column (the title ellipsizes there); never narrower than this.
        info.set_size_request(140, -1);
        info.set_hexpand(true);
        info.set_valign(gtk::Align::Center);
        // The title fills the info column and ellipsizes. (A start-aligned button around a label that may be
        // one character wide shrinks to "…".) `hexpand` stays off so it does not push the center column.
        let title = gtk::Button::builder()
            .css_classes(["flat", "mel-link"])
            .halign(gtk::Align::Fill)
            .hexpand(false)
            .focus_on_click(false)
            .build();
        title.set_cursor_from_name(Some("pointer"));
        let title_label = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(1)
            .halign(gtk::Align::Fill)
            .build();
        title_label.add_css_class("mel-title");
        title.set_child(Some(&title_label));
        let artist = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(1)
            .build();
        artist.add_css_class("mel-subtitle");
        info.append(&title);
        info.append(&artist);

        // Center: transport + seek.
        let center = gtk::Box::new(gtk::Orientation::Vertical, 6);
        // Its width is set from the bar's (`playbar_columns`); the seek bar fills what the clocks leave.
        center.set_size_request(CENTER_MIN, -1);
        center.set_margin_start(12);
        center.set_margin_end(12);
        // The width is a maximum (a clamp), not a size request: a request is also a minimum, and the window could
        // then no longer be made narrower than the center it had just been given.
        let center_clamp = adw::Clamp::builder()
            .child(&center)
            .maximum_size(CENTER_MAX)
            .tightening_threshold(CENTER_MAX)
            .build();
        center.set_valign(gtk::Align::Center);
        let transport = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        transport.set_halign(gtk::Align::Center);
        let prev = icon_button("media-skip-backward-symbolic", "Previous");
        let play = icon_button("media-playback-start-symbolic", "Play");
        play.remove_css_class("flat");
        play.add_css_class("mel-play-button");
        play.add_css_class("circular");
        let next = icon_button("media-skip-forward-symbolic", "Next");
        transport.append(&prev);
        transport.append(&play);
        transport.append(&next);
        let seekbar = SeekBar::new(state.clone(), handle.clone());
        // Elapsed time on the left of the bar; length (or time remaining, click to toggle) on the right.
        let elapsed = gtk::Label::new(Some("0:00"));
        elapsed.add_css_class("mel-dim");
        elapsed.add_css_class("numeric");
        // The two clocks have the same pixel width, so the seek bar between them is centered.
        elapsed.set_size_request(CLOCK_W, -1);
        elapsed.set_xalign(1.0);
        let time = gtk::Label::new(Some("0:00"));
        time.add_css_class("mel-dim");
        time.add_css_class("numeric");
        time.set_size_request(CLOCK_W, -1);
        time.set_xalign(0.0);
        let time_btn = gtk::Button::builder()
            .child(&time)
            .css_classes(["flat", "mel-link"])
            .tooltip_text("Toggle length / time remaining")
            .build();
        time_btn.update_property(&[gtk::accessible::Property::Label("Toggle length or time remaining")]);
        let seek_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        seek_row.append(&elapsed);
        seek_row.append(seekbar.widget());
        seek_row.append(&time_btn);
        center.append(&transport);
        center.append(&seek_row);

        // Right: stop, shuffle, repeat, output, volume.
        let right = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        right.set_valign(gtk::Align::Center);
        let stop = icon_button("media-playback-stop-symbolic", "Stop");
        let shuffle = gtk::ToggleButton::builder()
            .icon_name("media-playlist-shuffle-symbolic")
            .tooltip_text("Shuffle")
            .css_classes(["flat"])
            .build();
        shuffle.update_property(&[gtk::accessible::Property::Label("Shuffle")]);
        let repeat = icon_button("media-playlist-repeat-symbolic", "Repeat: off");
        let device_list = gtk::ListBox::new();
        device_list.set_selection_mode(gtk::SelectionMode::None);
        device_list.add_css_class("navigation-sidebar");
        let device_pop = gtk::Popover::new();
        device_pop.set_child(Some(&device_list));
        let output = gtk::MenuButton::builder()
            // Headphones: "where the sound goes". Not a speaker (it looks like the volume icon beside it) and not
            // the sound-card chip (it read as nothing, user 2026-12-17).
            .icon_name("audio-headphones-symbolic")
            .tooltip_text("Output device")
            .popover(&device_pop)
            .css_classes(["flat"])
            .build();
        output.update_property(&[gtk::accessible::Property::Label("Output device")]);
        // The speaker shows the level and mutes / restores on click.
        let mute = icon_button(volume_icon(1.0), "Mute");
        let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
        volume.set_width_request(120);
        volume.add_css_class("mel-volume");
        volume.update_property(&[gtk::accessible::Property::Label("Volume")]);
        label_volume(&volume, volume.value());
        for w in [
            stop.upcast_ref::<gtk::Widget>(),
            shuffle.upcast_ref(),
            repeat.upcast_ref(),
            output.upcast_ref(),
            mute.upcast_ref(),
            volume.upcast_ref(),
        ] {
            right.append(w);
        }

        let left = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        left.append(&art_button);
        left.append(&info);
        bar.set_start_widget(Some(&left));
        bar.set_center_widget(Some(&center_clamp));
        bar.set_end_widget(Some(&right));
        {
            let (left, center, right) = (left.downgrade(), center_clamp.downgrade(), right.downgrade());
            let shown = Rc::new(Cell::new(0));
            probe.connect_resize(move |_, width, _| {
                let (Some(left), Some(center), Some(right)) = (left.upgrade(), center.upgrade(), right.upgrade())
                else {
                    return;
                };
                let min_w = |w: &gtk::Widget| w.measure(gtk::Orientation::Horizontal, -1).0;
                let (_, wanted) = playbar_columns(
                    width,
                    min_w(left.upcast_ref()),
                    min_w(center.upcast_ref()),
                    min_w(right.upcast_ref()),
                );
                if shown.replace(wanted) != wanted {
                    // Not during this allocation: a size changed while GTK lays out is only used a layout later.
                    let center = center.downgrade();
                    gtk::glib::idle_add_local_once(move || {
                        if let Some(c) = center.upgrade() {
                            c.set_maximum_size(wanted);
                            c.set_tightening_threshold(wanted);
                        }
                    });
                }
            });
        }

        let this = Self {
            root,
            ctx: ctx.clone(),
            art,
            title,
            artist,
            play: play.clone(),
            seekbar: seekbar.clone(),
            volume: volume.clone(),
            shuffle: shuffle.clone(),
            repeat: repeat.clone(),
            devices: Rc::default(),
            shown_devices: Rc::default(),
            current_device: Rc::default(),
            device_list,
            state,
            entry: Cell::new(None),
            current_path: Rc::default(),
            last_waveform: Rc::default(),
            source: Rc::default(),
            duration_ms: Rc::new(Cell::new(None)),
            repeat_mode: Rc::new(Cell::new(RepeatMode::Off)),
            updating: Rc::new(Cell::new(false)),
            expected_play: Rc::default(),
        };

        let h = handle.clone();
        prev.connect_clicked(move |_| h.player(PlayerCommand::Previous));
        let h = handle.clone();
        {
            // Flip the icon at once: pausing waits for the fade to be heard (the output's buffer, ~200 ms), and
            // the button only followed when the player reported back. The next snapshot sets the real state.
            let (current, expected) = (this.current_path.clone(), this.expected_play.clone());
            play.connect_clicked(move |b| {
                if current.borrow().is_some() {
                    let playing = b.icon_name().as_deref() == Some("media-playback-pause-symbolic");
                    b.set_icon_name(if playing {
                        "media-playback-start-symbolic"
                    } else {
                        "media-playback-pause-symbolic"
                    });
                    expected.set(Some((!playing, std::time::Instant::now())));
                }
                h.player(PlayerCommand::TogglePlayPause)
            });
        }
        let h = handle.clone();
        next.connect_clicked(move |_| h.player(PlayerCommand::Next));
        let h = handle.clone();
        stop.connect_clicked(move |_| h.player(PlayerCommand::Stop));
        let (h, upd) = (handle.clone(), this.updating.clone());
        shuffle.connect_toggled(move |b| {
            if !upd.get() {
                h.player(PlayerCommand::SetShuffle(b.is_active()));
            }
        });
        let (h, mode) = (handle.clone(), this.repeat_mode.clone());
        repeat.connect_clicked(move |_| {
            let next = match mode.get() {
                RepeatMode::Off => RepeatMode::Queue,
                RepeatMode::Queue => RepeatMode::Track,
                RepeatMode::Track => RepeatMode::Off,
            };
            h.player(PlayerCommand::SetRepeat(next));
        });
        let (h, upd) = (handle.clone(), this.updating.clone());
        let mute_btn = mute.clone();
        volume.connect_value_changed(move |s| {
            show_volume(&mute_btn, s.value());
            label_volume(s, s.value());
            if !upd.get() {
                h.player(PlayerCommand::SetVolume(s.value()));
            }
        });
        // Mute remembers the level it left, and the next click goes back to it.
        let before_mute = Rc::new(Cell::new(1.0f64));
        let slider = volume.clone();
        mute.connect_clicked(move |_| {
            let v = slider.value();
            if v > 0.0 {
                before_mute.set(v);
                slider.set_value(0.0);
            } else {
                slider.set_value(before_mute.get().max(0.05));
            }
        });
        let remaining = Rc::new(Cell::new(
            ctx.db
                .state::<bool>(melatonin_storage::state_keys::TIME_DISPLAY_REMAINING)
                .ok()
                .flatten()
                .unwrap_or(false),
        ));
        {
            let (r, h) = (remaining.clone(), handle.clone());
            time_btn.connect_clicked(move |_| {
                r.set(!r.get());
                h.save_ui_state(melatonin_storage::state_keys::TIME_DISPLAY_REMAINING, &r.get());
            });
        }

        // Title → where the track came from.
        {
            let (ctx, source) = (ctx.clone(), this.source.clone());
            this.title.connect_clicked(move |_| match source.borrow().as_ref() {
                Some(PlaybackSource::Album { id, .. }) => ctx.navigate(Route::Album(id.clone())),
                Some(PlaybackSource::Playlist { path, .. }) => ctx.navigate(Route::Playlist(path.clone())),
                Some(PlaybackSource::Loose) | None => ctx.navigate(Route::Queue),
            });
        }
        // Cover → enlarged.
        {
            let (ctx, path) = (ctx.clone(), this.current_path.clone());
            art_button.connect_clicked(move |b| {
                let Some(p) = path.borrow().clone() else { return };
                artwork::present_viewer(&ctx.art, b, ArtworkTarget::Track(p), None);
            });
        }
        // Output device list.
        {
            let (devices, ctx2, pop) = (this.shown_devices.clone(), ctx.clone(), device_pop);
            this.device_list.connect_row_activated(move |_, row| {
                let id = devices.borrow().get(row.index() as usize).map(|d| d.id.clone());
                if let Some(id) = id {
                    ctx2.handle.player(PlayerCommand::SetOutputDevice(id));
                }
                pop.popdown();
            });
        }

        // Position polling (cheap GStreamer query), 4 Hz.
        let (clock, dur, seekbar, time_w) = (handle.clock.clone(), this.duration_ms.clone(), seekbar, time);
        let elapsed_w = elapsed;
        gtk::glib::timeout_add_local(Duration::from_millis(250), move || {
            let pos = clock.position_ms().unwrap_or(0);
            seekbar.set_position(pos);
            let (left, right) = clock_labels(pos, dur.get(), remaining.get());
            elapsed_w.set_label(&left);
            time_w.set_label(&right);
            gtk::glib::ControlFlow::Continue
        });
        this
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn on_event(&self, ev: &Event) {
        match ev {
            Event::Player(s) => self.update(s),
            Event::Waveform { path, peaks } => {
                if self.current_path.borrow().as_ref() == Some(path) {
                    self.seekbar.set_peaks(peaks.clone());
                }
                *self.last_waveform.borrow_mut() = Some((path.clone(), peaks.clone()));
            }
            Event::Devices(list) => {
                *self.devices.borrow_mut() = list.clone();
                self.render_devices();
            }
            _ => {}
        }
    }

    /// Rebuild the output list (also after a settings change: exclusive mode shows more).
    pub fn render_devices(&self) {
        self.device_list.remove_all();
        // "(exclusive)" entries only make sense when exclusive mode is on.
        let exclusive_on = self.state.borrow().config.playback.exclusive;
        let current = self.current_device.borrow().clone();
        let shown: Vec<OutputDevice> = self
            .devices
            .borrow()
            .iter()
            .filter(|d| exclusive_on || !d.exclusive)
            .cloned()
            .collect();
        for d in &shown {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.append(&gtk::Image::from_icon_name(device_icon(d.kind)));
            let name = if d.exclusive {
                format!("{} (exclusive)", d.name)
            } else {
                d.name.clone()
            };
            let label = gtk::Label::new(Some(&name));
            label.set_hexpand(true);
            label.set_xalign(0.0);
            row.append(&label);
            let check = gtk::Image::from_icon_name("object-select-symbolic");
            check.set_visible(d.id == current);
            row.append(&check);
            self.device_list.append(&row);
        }
        *self.shown_devices.borrow_mut() = shown;
    }

    fn update(&self, s: &PlayerSnapshot) {
        self.updating.set(true);
        let reported = s.state == PlayState::Playing;
        let playing = shown_playing(reported, self.expected_play.get(), std::time::Instant::now());
        if self.expected_play.get().is_some_and(|(want, _)| want == reported) {
            self.expected_play.set(None);
        }
        let tip = if playing { "Pause" } else { "Play" };
        self.play.set_icon_name(if playing {
            "media-playback-pause-symbolic"
        } else {
            "media-playback-start-symbolic"
        });
        self.play.set_tooltip_text(Some(tip));
        self.play.update_property(&[gtk::accessible::Property::Label(tip)]);
        self.duration_ms.set(s.duration_ms);
        self.seekbar.set_duration(s.duration_ms);

        let entry_id = s.current.as_ref().map(|e| e.id);
        if entry_id != self.entry.get() {
            self.entry.set(entry_id);
            self.seekbar.clear();
            *self.current_path.borrow_mut() = s.current.as_ref().map(|e| e.path.clone());
            if let (Some(e), Some((path, peaks))) = (&s.current, &*self.last_waveform.borrow())
                && &e.path == path
            {
                self.seekbar.set_peaks(peaks.clone());
            }
            *self.source.borrow_mut() = s.current.as_ref().map(|e| e.source.clone());
            match &s.current {
                Some(e) => {
                    let (title, artists) = self.ctx.track_text(&e.path);
                    if let Some(l) = self.title.child().and_downcast::<gtk::Label>() {
                        l.set_label(&title);
                    }
                    self.title
                        .set_tooltip_text(Some(&format!("Go to {}", e.source.label())));
                    self.artist.set_label(&artists);
                    artwork::show(&self.ctx.art, &self.art, ArtworkTarget::Track(e.path.clone()), 64);
                }
                None => {
                    if let Some(l) = self.title.child().and_downcast::<gtk::Label>() {
                        l.set_label("");
                    }
                    self.artist.set_label("");
                    self.art.set_visible_child_name("none");
                }
            }
        }
        self.volume.set_value(s.volume);
        label_volume(&self.volume, s.volume);
        self.volume.set_sensitive(!s.volume_locked);
        // The mute button sits right before the slider and is locked with it (bit-perfect output).
        if let Some(mute) = self.volume.prev_sibling().and_downcast::<gtk::Button>() {
            mute.set_sensitive(!s.volume_locked);
            // Also here: setting the slider to the value it already has emits no change.
            show_volume(&mute, s.volume);
        }
        self.shuffle.set_active(s.shuffle);
        self.repeat_mode.set(s.repeat);
        let (icon, tip) = match s.repeat {
            RepeatMode::Off => ("media-playlist-repeat-symbolic", "Repeat: off"),
            RepeatMode::Queue => ("media-playlist-repeat-symbolic", "Repeat: queue"),
            RepeatMode::Track => ("media-playlist-repeat-song-symbolic", "Repeat: track"),
        };
        self.repeat.set_icon_name(icon);
        self.repeat.set_tooltip_text(Some(tip));
        self.repeat.update_property(&[gtk::accessible::Property::Label(tip)]);
        if s.repeat == RepeatMode::Off {
            self.repeat.remove_css_class("accent");
        } else {
            self.repeat.add_css_class("accent");
        }
        if *self.current_device.borrow() != s.output_device {
            *self.current_device.borrow_mut() = s.output_device.clone();
            self.render_devices();
        }
        self.updating.set(false);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn playbar_center_is_like_spotify() {
        // Roomy: 40% of the bar, centered.
        assert_eq!(playbar_columns(1280, 200, 320, 330), (384, 512));
        // Wide: capped at 722 px, still centered.
        assert_eq!(playbar_columns(2550, 200, 320, 330), (914, 722));
        // The buttons need more than the centered layout leaves: the center shrinks, still centered.
        assert_eq!(playbar_columns(1000, 200, 320, 330), (330, 340));
        // Too narrow for that: the center keeps its minimum and moves left of the middle.
        assert_eq!(playbar_columns(900, 200, 320, 330), (250, 320));
        // Not even the minimums fit: everything starts at the left edge in order.
        assert_eq!(playbar_columns(600, 200, 320, 330), (0, 320));
    }

    #[test]
    fn volume_label_shows_percent_and_gain() {
        assert_eq!(volume_label(1.0), "100% (0 dB)");
        assert_eq!(volume_label(0.5), "50% (−18.1 dB)");
        assert_eq!(volume_label(0.1), "10% (−60.0 dB)");
        assert_eq!(volume_label(0.0), "0% (−∞ dB)");
        assert_eq!(volume_label(1.2), "100% (0 dB)", "clamped");
    }

    #[test]
    fn volume_icon_follows_the_level() {
        assert_eq!(volume_icon(0.0), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon(0.2), "audio-volume-low-symbolic");
        assert_eq!(volume_icon(0.5), "audio-volume-medium-symbolic");
        assert_eq!(volume_icon(1.0), "audio-volume-high-symbolic");
    }

    use super::*;

    #[test]
    fn play_button_keeps_the_clicked_state_briefly() {
        let t = std::time::Instant::now();
        // A stale "playing" update right after clicking pause keeps the paused icon.
        assert!(!shown_playing(
            true,
            Some((false, t)),
            t + std::time::Duration::from_millis(100)
        ));
        // Later, the player's word wins.
        assert!(shown_playing(
            true,
            Some((false, t)),
            t + std::time::Duration::from_secs(2)
        ));
        assert!(shown_playing(true, None, t));
    }

    #[test]
    fn clocks_show_elapsed_on_the_left_and_length_or_remaining_on_the_right() {
        assert_eq!(
            clock_labels(65_000, Some(200_000), false),
            ("1:05".into(), "3:20".into())
        );
        assert_eq!(
            clock_labels(65_000, Some(200_000), true),
            ("1:05".into(), "-2:15".into())
        );
        assert_eq!(clock_labels(0, None, false), ("0:00".into(), "0:00".into()));
        assert_eq!(clock_labels(5_000, Some(0), true), ("0:05".into(), "0:00".into()));
        // Position past the end (stale length): never underflows.
        assert_eq!(
            clock_labels(90_000, Some(60_000), true),
            ("1:30".into(), "-0:00".into())
        );
    }
}
