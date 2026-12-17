//! The track-number cell of a song row, Spotify style (plan 10.3.1).
//!
//! | Row | Not hovered | Hovered (click) |
//! |---|---|---|
//! | Not the current track | number | ▶ play from this track |
//! | Current, playing | "now playing" icon | ⏸ pause |
//! | Current, paused | number | ▶ resume |
//! | Current, stopped | number | ▶ play from this track |
//!
//! [`face`] and [`action`] are the pure rules (tested); [`IndexCell`] is the widget that follows them.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use melatonin_audio::PlayState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Number,
    NowPlaying,
    Play,
    Pause,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start playing from this row (what a double-click does).
    PlayFrom,
    /// Pause or resume the track that is already loaded.
    TogglePlayPause,
}

/// What the cell shows.
pub fn face(is_current: bool, state: PlayState, hovered: bool) -> Face {
    match (is_current && state == PlayState::Playing, hovered) {
        (true, true) => Face::Pause,
        (true, false) => Face::NowPlaying,
        (false, true) => Face::Play,
        (false, false) => Face::Number,
    }
}

/// What clicking the cell does.
pub fn action(is_current: bool, state: PlayState) -> Action {
    if is_current && state != PlayState::Stopped {
        Action::TogglePlayPause
    } else {
        Action::PlayFrom
    }
}

pub const WIDTH: i32 = 28;

#[derive(Clone)]
pub struct IndexCell {
    stack: gtk::Stack,
    number: gtk::Label,
    current: Rc<Cell<bool>>,
    state: Rc<Cell<PlayState>>,
    hovered: Rc<Cell<bool>>,
}

impl IndexCell {
    /// `on_action` runs when the play/pause button is clicked.
    pub fn new(on_action: impl Fn(Action) + 'static) -> Self {
        let stack = gtk::Stack::new();
        stack.set_size_request(WIDTH, -1);
        stack.set_valign(gtk::Align::Center);
        stack.set_hhomogeneous(true);
        let number = gtk::Label::new(None);
        number.add_css_class("mel-dim");
        number.add_css_class("numeric");
        number.set_xalign(0.5);
        let now = gtk::Image::from_icon_name("audio-volume-high-symbolic");
        let current = Rc::new(Cell::new(false));
        let state = Rc::new(Cell::new(PlayState::Stopped));
        let button = |icon: &str, tip: &str| {
            let b = gtk::Button::from_icon_name(icon);
            b.add_css_class("flat");
            b.add_css_class("mel-icon-button");
            b.set_tooltip_text(Some(tip));
            b.update_property(&[gtk::accessible::Property::Label(tip)]);
            b
        };
        let (play, pause) = (
            button("media-playback-start-symbolic", "Play"),
            button("media-playback-pause-symbolic", "Pause"),
        );
        let on_action = Rc::new(on_action);
        for b in [&play, &pause] {
            let (on_action, current, state) = (on_action.clone(), current.clone(), state.clone());
            b.connect_clicked(move |_| on_action(action(current.get(), state.get())));
        }
        stack.add_named(&number, Some("number"));
        stack.add_named(&now, Some("now"));
        stack.add_named(&play, Some("play"));
        stack.add_named(&pause, Some("pause"));
        IndexCell {
            stack,
            number,
            current,
            state,
            hovered: Rc::default(),
        }
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.stack
    }

    /// Show `text` as the number, and the right face for this row's playback state.
    pub fn set(&self, text: &str, is_current: bool, state: PlayState) {
        self.number.set_text(text);
        self.current.set(is_current);
        self.state.set(state);
        self.refresh();
    }

    pub fn set_hovered(&self, hovered: bool) {
        self.hovered.set(hovered);
        self.refresh();
    }

    /// Follow the pointer entering or leaving `row`.
    pub fn follow_hover(&self, row: &impl IsA<gtk::Widget>) {
        let motion = gtk::EventControllerMotion::new();
        let cell = self.clone();
        motion.connect_enter(move |_, _, _| cell.set_hovered(true));
        let cell = self.clone();
        motion.connect_leave(move |_| cell.set_hovered(false));
        row.add_controller(motion);
    }

    fn refresh(&self) {
        let name = match face(self.current.get(), self.state.get(), self.hovered.get()) {
            Face::Number => "number",
            Face::NowPlaying => "now",
            Face::Play => "play",
            Face::Pause => "pause",
        };
        self.stack.set_visible_child_name(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PlayState::{Paused, Playing, Stopped};

    #[test]
    fn the_cell_follows_the_spotify_rules() {
        // Not the current track.
        for st in [Playing, Paused, Stopped] {
            assert_eq!(face(false, st, false), Face::Number);
            assert_eq!(face(false, st, true), Face::Play);
            assert_eq!(action(false, st), Action::PlayFrom);
        }
        // Current and playing: icon, pause on hover.
        assert_eq!(face(true, Playing, false), Face::NowPlaying);
        assert_eq!(face(true, Playing, true), Face::Pause);
        assert_eq!(action(true, Playing), Action::TogglePlayPause);
        // Current and paused: the number comes back, play on hover.
        assert_eq!(face(true, Paused, false), Face::Number);
        assert_eq!(face(true, Paused, true), Face::Play);
        assert_eq!(action(true, Paused), Action::TogglePlayPause);
        // Current but stopped: play from this row again.
        assert_eq!(face(true, Stopped, false), Face::Number);
        assert_eq!(face(true, Stopped, true), Face::Play);
        assert_eq!(action(true, Stopped), Action::PlayFrom);
    }
}
