//! Window layout that is remembered between runs (plan 7.10) and the narrow-window rules.
//!
//! What the user chose (`Layout`) is kept apart from what is shown (`effective`): a narrow window
//! hides the panels without forgetting that the user wanted them.

use serde::{Deserialize, Serialize};

/// Below this width the now-playing panel is hidden.
pub const HIDE_NOW_PLAYING_BELOW: i32 = 1000;
/// Below this width the sidebar is hidden too.
pub const HIDE_SIDEBAR_BELOW: i32 = 700;

const MIN_PANEL: i32 = 160;
const MAX_PANEL: i32 = 700;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub window_width: i32,
    pub window_height: i32,
    pub maximized: bool,
    pub sidebar_visible: bool,
    pub now_playing_visible: bool,
    pub sidebar_width: i32,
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
            sidebar_width: 240,
            now_playing_width: 340,
        }
    }
}

impl Layout {
    /// Saved values can be stale (another monitor, hand-edited): clamp them to sane ranges.
    pub fn sanitized(mut self) -> Self {
        self.window_width = self.window_width.clamp(480, 10_000);
        self.window_height = self.window_height.clamp(360, 10_000);
        self.sidebar_width = self.sidebar_width.clamp(MIN_PANEL, MAX_PANEL);
        self.now_playing_width = self.now_playing_width.clamp(MIN_PANEL, MAX_PANEL);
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
        let partial: Layout = serde_json::from_str(r#"{"sidebar_width": 300}"#).unwrap();
        assert_eq!(partial.sidebar_width, 300);
        assert!(partial.now_playing_visible);
        let silly = Layout {
            window_width: 5,
            window_height: 99_999,
            sidebar_width: 0,
            now_playing_width: 5000,
            ..Layout::default()
        }
        .sanitized();
        assert_eq!((silly.window_width, silly.window_height), (480, 10_000));
        assert_eq!((silly.sidebar_width, silly.now_playing_width), (160, 700));
    }
}
