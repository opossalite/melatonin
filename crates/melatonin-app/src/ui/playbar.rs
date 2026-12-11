//! Bottom playback bar (spec §9).
//!
//! STATUS: transport buttons, time toggle, volume, shuffle/repeat wired. TODO (phase 7):
//! artwork + clickable title/artist (navigate to the queue entry's source), the
//! waveform seekbar (custom DrawingArea fed by the waveform cache), and the output
//! device popover (ServiceHandle → Event::Devices).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use melatonin_audio::PlayState;
use melatonin_core::model::RepeatMode;
use melatonin_service::{PlayerCommand, PlayerSnapshot, ServiceHandle};

pub struct Playbar {
    root: gtk::Box,
    title: gtk::Label,
    artist: gtk::Label,
    play: gtk::Button,
    seek: gtk::Scale,
    time: gtk::Label,
    volume: gtk::Scale,
    shuffle: gtk::ToggleButton,
    repeat: gtk::Button,
    duration_ms: Rc<Cell<Option<u64>>>,
    repeat_mode: Rc<Cell<RepeatMode>>,
    updating: Rc<Cell<bool>>,
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(icon);
    b.set_tooltip_text(Some(tooltip));
    b.add_css_class("flat");
    b
}

fn fmt_ms(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl Playbar {
    pub fn new(handle: ServiceHandle) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        root.add_css_class("mel-playbar");

        // Left: track info.
        let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
        info.set_width_request(280);
        let title = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title.add_css_class("mel-title");
        let artist = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        artist.add_css_class("mel-subtitle");
        info.append(&title);
        info.append(&artist);

        // Center: transport + seek.
        let center = gtk::Box::new(gtk::Orientation::Vertical, 4);
        center.set_hexpand(true);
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
        let seek_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let seek = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.001);
        seek.set_hexpand(true);
        seek.add_css_class("mel-seek");
        seek.update_property(&[gtk::accessible::Property::Label("Seek")]);
        let time = gtk::Label::new(Some("0:00"));
        time.add_css_class("mel-dim");
        let time_btn = gtk::Button::builder()
            .child(&time)
            .css_classes(["flat"])
            .tooltip_text("Toggle elapsed / remaining")
            .build();
        seek_row.append(&seek);
        seek_row.append(&time_btn);
        center.append(&transport);
        center.append(&seek_row);

        // Right: stop, shuffle, repeat, output, volume.
        let right = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let stop = icon_button("media-playback-stop-symbolic", "Stop");
        let shuffle = gtk::ToggleButton::builder()
            .icon_name("media-playlist-shuffle-symbolic")
            .tooltip_text("Shuffle")
            .css_classes(["flat"])
            .build();
        let repeat = icon_button("media-playlist-repeat-symbolic", "Repeat: off");
        let output = icon_button("audio-speakers-symbolic", "Output device");
        let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
        volume.set_width_request(120);
        volume.add_css_class("mel-volume");
        volume.update_property(&[gtk::accessible::Property::Label("Volume")]);
        for w in [
            stop.upcast_ref::<gtk::Widget>(),
            shuffle.upcast_ref(),
            repeat.upcast_ref(),
            output.upcast_ref(),
            volume.upcast_ref(),
        ] {
            right.append(w);
        }

        root.append(&info);
        root.append(&center);
        root.append(&right);

        let this = Self {
            root,
            title,
            artist,
            play: play.clone(),
            seek: seek.clone(),
            time: time.clone(),
            volume: volume.clone(),
            shuffle: shuffle.clone(),
            repeat: repeat.clone(),
            duration_ms: Rc::new(Cell::new(None)),
            repeat_mode: Rc::new(Cell::new(RepeatMode::Off)),
            updating: Rc::new(Cell::new(false)),
        };

        let h = handle.clone();
        prev.connect_clicked(move |_| h.player(PlayerCommand::Previous));
        let h = handle.clone();
        play.connect_clicked(move |_| h.player(PlayerCommand::TogglePlayPause));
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
        volume.connect_value_changed(move |s| {
            if !upd.get() {
                h.player(PlayerCommand::SetVolume(s.value()));
            }
        });
        let (h, dur, upd) = (handle.clone(), this.duration_ms.clone(), this.updating.clone());
        seek.connect_change_value(move |_, _, v| {
            if !upd.get()
                && let Some(d) = dur.get()
            {
                h.player(PlayerCommand::Seek((v.clamp(0.0, 1.0) * d as f64) as u64));
            }
            gtk::glib::Propagation::Proceed
        });
        let remaining = Rc::new(Cell::new(false));
        let r = remaining.clone();
        time_btn.connect_clicked(move |_| r.set(!r.get()));

        // Position polling (cheap GStreamer query), 4 Hz.
        let (clock, dur, upd, seek_w, time_w) = (
            handle.clock.clone(),
            this.duration_ms.clone(),
            this.updating.clone(),
            seek.clone(),
            time.clone(),
        );
        gtk::glib::timeout_add_local(Duration::from_millis(250), move || {
            let pos = clock.position_ms().unwrap_or(0);
            if let Some(d) = dur.get().filter(|d| *d > 0) {
                upd.set(true);
                seek_w.set_value(pos as f64 / d as f64);
                upd.set(false);
                time_w.set_label(&if remaining.get() {
                    format!("-{}", fmt_ms(d.saturating_sub(pos)))
                } else {
                    format!("{} / {}", fmt_ms(pos), fmt_ms(d))
                });
            }
            gtk::glib::ControlFlow::Continue
        });
        this
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn update(&self, s: &PlayerSnapshot) {
        self.updating.set(true);
        let playing = s.state == PlayState::Playing;
        self.play.set_icon_name(if playing {
            "media-playback-pause-symbolic"
        } else {
            "media-playback-start-symbolic"
        });
        self.play.set_tooltip_text(Some(if playing { "Pause" } else { "Play" }));
        self.duration_ms.set(s.duration_ms);
        if let Some(e) = &s.current {
            // TODO(phase 7): use library metadata (title/artists) instead of the file name.
            self.title.set_label(&melatonin_core::model::file_stem_lossy(&e.path));
            self.artist.set_label(e.source.label());
        }
        self.volume.set_value(s.volume);
        self.volume.set_sensitive(!s.volume_locked);
        self.shuffle.set_active(s.shuffle);
        self.repeat_mode.set(s.repeat);
        let (icon, tip) = match s.repeat {
            RepeatMode::Off => ("media-playlist-repeat-symbolic", "Repeat: off"),
            RepeatMode::Queue => ("media-playlist-repeat-symbolic", "Repeat: queue"),
            RepeatMode::Track => ("media-playlist-repeat-song-symbolic", "Repeat: track"),
        };
        self.repeat.set_icon_name(icon);
        self.repeat.set_tooltip_text(Some(tip));
        if s.repeat == RepeatMode::Off {
            self.repeat.remove_css_class("accent");
        } else {
            self.repeat.add_css_class("accent");
        }
        let _ = (&self.seek, &self.time);
        self.updating.set(false);
    }
}
