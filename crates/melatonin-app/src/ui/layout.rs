//! Window layout that is remembered between runs (plan 7.10) and the narrow-window rules.
//!
//! What the user chose (`Layout`) is kept apart from what is shown (`effective`): a narrow window
//! hides the panels without forgetting that the user wanted them.

use serde::{Deserialize, Serialize};

/// The window never gets smaller than this, and never changes size by itself (a long album name or a longer lyrics
/// source name must not resize it). Only the user dragging an edge does.
pub const MIN_WINDOW_WIDTH: i32 = 900;
pub const MIN_WINDOW_HEIGHT: i32 = 600;

/// Below this width the now-playing panel is hidden.
pub const HIDE_NOW_PLAYING_BELOW: i32 = 1000;
/// Below this width the sidebar is hidden too.
pub const HIDE_SIDEBAR_BELOW: i32 = 700;

/// The sidebar is a rail of icons (names in tooltips) this wide; it is not resizable.
pub const RAIL_WIDTH: i32 = 76;
const MIN_NOW_PLAYING: i32 = 260;
const MAX_NOW_PLAYING: i32 = 480;
/// The main content never gets narrower than this because of a panel.
pub const MIN_CONTENT: i32 = 360;

/// Clamp the now-playing panel's width. `total_w` is the width of the area it shares with the content.
pub fn clamp_now_playing(w: i32, total_w: i32) -> i32 {
    let max = MAX_NOW_PLAYING.min(total_w - MIN_CONTENT).max(MIN_NOW_PLAYING);
    w.clamp(MIN_NOW_PLAYING, max)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub window_width: i32,
    pub window_height: i32,
    pub maximized: bool,
    pub sidebar_visible: bool,
    pub now_playing_visible: bool,
    pub now_playing_width: i32,
}

impl Default for Layout {
    fn default() -> Self {
        Layout {
            window_width: 1400,
            window_height: 860,
            maximized: false,
            sidebar_visible: true,
            now_playing_visible: true,
            now_playing_width: 340,
        }
    }
}

impl Layout {
    /// Saved values can be stale (another monitor, hand-edited): clamp them to sane ranges.
    pub fn sanitized(mut self) -> Self {
        self.window_width = self.window_width.clamp(MIN_WINDOW_WIDTH, 10_000);
        self.window_height = self.window_height.clamp(MIN_WINDOW_HEIGHT, 10_000);
        self.now_playing_width = self.now_playing_width.clamp(MIN_NOW_PLAYING, MAX_NOW_PLAYING);
        self
    }

    /// What is actually shown in a window `width` px wide: (sidebar, now playing).
    pub fn effective(&self, width: i32) -> (bool, bool) {
        (
            self.sidebar_visible && width >= HIDE_SIDEBAR_BELOW,
            self.now_playing_visible && width >= HIDE_NOW_PLAYING_BELOW,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_cannot_grow_over_the_content() {
        // Roomy window: plain min/max.
        assert_eq!(clamp_now_playing(900, 1400), MAX_NOW_PLAYING);
        assert_eq!(clamp_now_playing(10, 1400), MIN_NOW_PLAYING);
        // Tight window: the content keeps its minimum width.
        assert_eq!(clamp_now_playing(480, 700), 700 - MIN_CONTENT);
        // Never below the panel's own minimum, even when there is no room at all.
        assert_eq!(clamp_now_playing(400, 300), MIN_NOW_PLAYING);
    }

    #[test]
    fn narrow_windows_hide_panels_but_keep_the_choice() {
        let l = Layout::default();
        assert_eq!(l.effective(1400), (true, true));
        assert_eq!(l.effective(999), (true, false));
        assert_eq!(l.effective(699), (false, false));
        let mut off = l.clone();
        off.now_playing_visible = false;
        assert_eq!(off.effective(1400), (true, false));
        // Widening the window again brings back what the user had.
        assert_eq!(l.effective(1200), (true, true));
    }

    #[test]
    fn stored_layouts_survive_missing_and_silly_values() {
        // `sidebar_width` was saved before the sidebar became a fixed rail: it is ignored.
        let partial: Layout = serde_json::from_str(r#"{"sidebar_width": 300, "now_playing_width": 300}"#).unwrap();
        assert_eq!(partial.now_playing_width, 300);
        assert!(partial.now_playing_visible);
        let silly = Layout {
            window_width: 5,
            window_height: 99_999,
            now_playing_width: 5000,
            ..Layout::default()
        }
        .sanitized();
        assert_eq!((silly.window_width, silly.window_height), (MIN_WINDOW_WIDTH, 10_000));
        assert_eq!(silly.now_playing_width, MAX_NOW_PLAYING);
    }
}
