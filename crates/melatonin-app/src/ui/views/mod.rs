//! The pages shown in the content area. Each `build` returns a [`Page`](super::router::Page).

pub mod album_detail;
pub mod albums;
pub mod index_cell;
pub mod listing;
pub mod playlist_detail;
pub mod playlists;
pub mod queue;
pub mod search;
pub mod table;
pub mod track_menu;

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use melatonin_audio::PlayState;
use melatonin_core::model::PlaybackSource;
use melatonin_service::Event;

use super::ctx::Ctx;

/// An entry of a popover menu: a flat button whose text starts at the left edge, like GTK's own menus (plain
/// buttons centre their label, which made Melatonin's menus look unlike every other menu on the desktop).
pub fn menu_item(label: &str) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    b.add_css_class("flat");
    if let Some(l) = b.child().and_downcast::<gtk::Label>() {
        l.set_xalign(0.0);
    }
    b
}

/// The big play button of an album or playlist page follows playback of that page's own collection (`mine`), like
/// Spotify's: it shows pause while the collection plays. The returned flag says whether the collection owns playback
/// (playing or paused), so a click can toggle play/pause instead of starting over. It used to always show "play".
pub fn follow_playback(
    ctx: &Ctx,
    play: &gtk::Button,
    start_tip: &'static str,
    mine: impl Fn(&PlaybackSource) -> bool + 'static,
) -> Rc<Cell<bool>> {
    let owns = Rc::new(Cell::new(false));
    let show = {
        let (play, owns) = (play.downgrade(), owns.clone());
        move |source: Option<&PlaybackSource>, state: PlayState| {
            let Some(play) = play.upgrade() else { return false };
            let (own, playing) = shown_play_state(source.is_some_and(&mine), state);
            owns.set(own);
            play.set_icon_name(if playing {
                "media-playback-pause-symbolic"
            } else {
                "media-playback-start-symbolic"
            });
            let tip = if playing { "Pause" } else { start_tip };
            play.set_tooltip_text(Some(tip));
            play.update_property(&[gtk::accessible::Property::Label(tip)]);
            true
        }
    };
    {
        let q = ctx.queue.borrow();
        let source = q.1.and_then(|i| q.0.get(i)).map(|e| e.source.clone());
        show(source.as_ref(), ctx.play_state.get());
    }
    ctx.subscribe(move |ev| match ev {
        Event::Player(snap) => show(snap.current.as_ref().map(|e| &e.source), snap.state),
        _ => true,
    });
    owns
}

/// (owns playback, shows pause) for a page whose collection is (`mine`) or is not the source of the current track.
fn shown_play_state(mine: bool, state: PlayState) -> (bool, bool) {
    let owns = mine && state != PlayState::Stopped;
    (owns, owns && state == PlayState::Playing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_button_shows_pause_only_for_its_own_playing_collection() {
        assert_eq!(shown_play_state(true, PlayState::Playing), (true, true));
        assert_eq!(shown_play_state(true, PlayState::Paused), (true, false));
        assert_eq!(shown_play_state(true, PlayState::Stopped), (false, false));
        assert_eq!(shown_play_state(false, PlayState::Playing), (false, false));
    }
}
