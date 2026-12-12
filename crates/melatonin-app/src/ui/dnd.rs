//! Dragging tracks inside Melatonin (plan 7.11): album cards and track rows can be dropped on
//! the Queue entry of the sidebar (appended to the queue) or on a playlist card (appended to the
//! playlist). The payload is text with a prefix, so other drop targets that take text (moving a
//! playlist into a folder) refuse it, and the drag only offers COPY: nothing is ever moved.

use std::path::PathBuf;

use gtk::gdk;
use gtk::prelude::*;
use melatonin_core::model::PlaybackSource;

pub type Items = Vec<(PathBuf, PlaybackSource)>;

const PREFIX: &str = "melatonin-tracks:";

pub fn encode(items: &Items) -> Option<String> {
    // Paths that are not UTF-8 cannot travel as JSON text; they are left out.
    let usable: Items = items.iter().filter(|(p, _)| p.to_str().is_some()).cloned().collect();
    if usable.is_empty() {
        return None;
    }
    serde_json::to_string(&usable).ok().map(|j| format!("{PREFIX}{j}"))
}

pub fn decode(text: &str) -> Option<Items> {
    serde_json::from_str(text.strip_prefix(PREFIX)?)
        .ok()
        .filter(|v: &Items| !v.is_empty())
}

/// A drag that carries whatever `items()` returns when the drag starts.
pub fn drag_source(items: impl Fn() -> Items + 'static) -> gtk::DragSource {
    let drag = gtk::DragSource::new();
    drag.set_actions(gdk::DragAction::COPY);
    drag.connect_prepare(move |_, _, _| encode(&items()).map(|t| gdk::ContentProvider::for_value(&t.to_value())));
    drag
}

/// Accepts dragged tracks; `on_drop` returns whether it used them.
pub fn drop_target(on_drop: impl Fn(Items) -> bool + 'static) -> gtk::DropTarget {
    let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::COPY);
    drop.connect_drop(move |_, value, _, _| {
        value
            .get::<String>()
            .ok()
            .and_then(|t| decode(&t))
            .is_some_and(&on_drop)
    });
    drop
}

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_core::model::AlbumId;

    #[test]
    fn payload_round_trips_and_foreign_text_is_refused() {
        let items: Items = vec![
            (
                "/m/a b/01.flac".into(),
                PlaybackSource::Album {
                    id: AlbumId("x".into()),
                    title: "A \"B\"".into(),
                },
            ),
            ("/m/loose.mp3".into(), PlaybackSource::Loose),
        ];
        let text = encode(&items).unwrap();
        assert_eq!(decode(&text).unwrap(), items);
        assert!(
            decode("/home/me/Playlists/road.m3u8").is_none(),
            "a playlist path is not tracks"
        );
        assert!(decode("melatonin-tracks:[]").is_none());
        assert!(decode("melatonin-tracks:{oops").is_none());
        assert!(encode(&vec![]).is_none());
    }
}
