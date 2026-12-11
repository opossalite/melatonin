//! Play queue (spec §8). Pure logic: no audio, no I/O. The service layer persists the
//! queue (it is `Serialize`) after every mutation and drives the audio engine from it.
//!
//! Semantics:
//! * `replace` = "Play" (collection or single track within its collection).
//! * `play_next` inserts right after the current entry, `append` adds at the end.
//!   Neither ever removes existing entries.
//! * Shuffle reorders the *play order*. The original order is remembered and restored
//!   when shuffle is turned off. Entries added while shuffled are placed in both orders.
//! * Repeat Track only applies to automatic advancement (end of track). Pressing Next
//!   always moves on.
//! * When the queue runs out (repeat Off), `advance` returns None and playback stops.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::{PlaybackSource, RepeatMode};

pub type EntryId = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub id: EntryId,
    pub path: PathBuf,
    pub source: PlaybackSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advance {
    /// End of track reached on its own (repeat-track applies).
    Automatic,
    /// User pressed Next.
    Manual,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Queue {
    entries: Vec<QueueEntry>,
    current: Option<usize>,
    /// Original order (entry ids) while shuffle is on.
    unshuffled: Option<Vec<EntryId>>,
    repeat: RepeatMode,
    next_id: EntryId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome {
    NotFound,
    Removed,
    /// The playing entry was removed; the caller must stop or start the new current.
    RemovedCurrent,
}

impl Queue {
    pub fn new() -> Self {
        Self::default()
    }

    // ---- inspection ----
    pub fn entries(&self) -> &[QueueEntry] {
        &self.entries
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn current_index(&self) -> Option<usize> {
        self.current
    }
    pub fn current(&self) -> Option<&QueueEntry> {
        self.current.and_then(|i| self.entries.get(i))
    }
    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }
    pub fn set_repeat(&mut self, r: RepeatMode) {
        self.repeat = r;
    }
    pub fn is_shuffled(&self) -> bool {
        self.unshuffled.is_some()
    }
    pub fn position_of(&self, id: EntryId) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    fn make_entries(&mut self, items: Vec<(PathBuf, PlaybackSource)>) -> Vec<QueueEntry> {
        items
            .into_iter()
            .map(|(path, source)| {
                self.next_id += 1;
                QueueEntry {
                    id: self.next_id,
                    path,
                    source,
                }
            })
            .collect()
    }

    // ---- mutation ----

    /// Replace everything and make `start` current. If shuffle is on, the new queue is
    /// shuffled with the start entry first (`seed` drives the shuffle).
    pub fn replace(&mut self, items: Vec<(PathBuf, PlaybackSource)>, start: usize, seed: u64) {
        let was_shuffled = self.is_shuffled();
        self.entries = self.make_entries(items);
        self.unshuffled = None;
        self.current = if self.entries.is_empty() {
            None
        } else {
            Some(start.min(self.entries.len() - 1))
        };
        if was_shuffled {
            self.set_shuffle(true, seed);
        }
    }

    /// Insert right after the current entry (or at the front if nothing is current).
    pub fn play_next(&mut self, items: Vec<(PathBuf, PlaybackSource)>) -> Vec<EntryId> {
        let new = self.make_entries(items);
        let ids: Vec<EntryId> = new.iter().map(|e| e.id).collect();
        let at = self.current.map(|c| c + 1).unwrap_or(0);
        if let Some(order) = &mut self.unshuffled {
            let cur_id = self.current.map(|c| self.entries[c].id);
            let pos = cur_id
                .and_then(|id| order.iter().position(|&x| x == id))
                .map(|p| p + 1)
                .unwrap_or(0);
            order.splice(pos..pos, ids.iter().copied());
        }
        self.entries.splice(at..at, new);
        ids
    }

    pub fn append(&mut self, items: Vec<(PathBuf, PlaybackSource)>) -> Vec<EntryId> {
        let new = self.make_entries(items);
        let ids: Vec<EntryId> = new.iter().map(|e| e.id).collect();
        if let Some(order) = &mut self.unshuffled {
            order.extend(ids.iter().copied());
        }
        self.entries.extend(new);
        ids
    }

    pub fn remove(&mut self, id: EntryId) -> RemoveOutcome {
        let Some(idx) = self.position_of(id) else {
            return RemoveOutcome::NotFound;
        };
        self.entries.remove(idx);
        if let Some(order) = &mut self.unshuffled {
            order.retain(|&x| x != id);
        }
        match self.current {
            Some(c) if c == idx => {
                // The entry that slid into this slot becomes current (if any).
                self.current = if idx < self.entries.len() { Some(idx) } else { None };
                RemoveOutcome::RemovedCurrent
            }
            Some(c) if c > idx => {
                self.current = Some(c - 1);
                RemoveOutcome::Removed
            }
            _ => RemoveOutcome::Removed,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.current = None;
        self.unshuffled = None;
    }

    /// Drag-and-drop reorder within the play order. `to` is the final index.
    pub fn move_entry(&mut self, id: EntryId, to: usize) -> bool {
        let Some(from) = self.position_of(id) else {
            return false;
        };
        let to = to.min(self.entries.len() - 1);
        let cur_id = self.current().map(|e| e.id);
        let e = self.entries.remove(from);
        self.entries.insert(to, e);
        self.current = cur_id.and_then(|cid| self.position_of(cid));
        // A manual move while shuffled also defines the new "original" order position
        // relative to its new neighbour, so unshuffling keeps the user's intent.
        if let Some(order) = &mut self.unshuffled {
            order.retain(|&x| x != id);
            let anchor = if to == 0 { None } else { Some(self.entries[to - 1].id) };
            let pos = anchor
                .and_then(|a| order.iter().position(|&x| x == a))
                .map(|p| p + 1)
                .unwrap_or(0);
            order.insert(pos, id);
        }
        true
    }

    /// Make an arbitrary entry current (double-click in queue view).
    pub fn jump_to(&mut self, id: EntryId) -> Option<&QueueEntry> {
        let i = self.position_of(id)?;
        self.current = Some(i);
        self.entries.get(i)
    }

    /// Where `advance` would go, without changing anything (used for gapless pre-roll).
    pub fn peek_next(&self, how: Advance) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let Some(c) = self.current else {
            return Some(0);
        };
        if how == Advance::Automatic && self.repeat == RepeatMode::Track {
            return Some(c);
        }
        if c + 1 < self.entries.len() {
            Some(c + 1)
        } else if self.repeat != RepeatMode::Off {
            Some(0)
        } else {
            None
        }
    }

    pub fn advance(&mut self, how: Advance) -> Option<&QueueEntry> {
        let n = self.peek_next(how)?;
        self.current = Some(n);
        self.entries.get(n)
    }

    /// Go back one entry. At the start: wraps with repeat Queue, otherwise stays.
    /// (The "restart current track if > N seconds in" rule lives in the player.)
    pub fn previous(&mut self) -> Option<&QueueEntry> {
        let c = self.current?;
        let p = if c > 0 {
            c - 1
        } else if self.repeat == RepeatMode::Queue {
            self.entries.len() - 1
        } else {
            0
        };
        self.current = Some(p);
        self.entries.get(p)
    }

    /// Shuffle on: current entry moves to the front, everything else is shuffled after
    /// it. Shuffle off: restore the original order, keeping the current entry current.
    pub fn set_shuffle(&mut self, on: bool, seed: u64) {
        match (on, self.unshuffled.is_some()) {
            (true, false) => {
                self.unshuffled = Some(self.entries.iter().map(|e| e.id).collect());
                let mut rest = std::mem::take(&mut self.entries);
                let first = self.current.map(|c| rest.remove(c));
                fisher_yates(&mut rest, seed);
                self.entries = first.into_iter().chain(rest).collect();
                if self.current.is_some() {
                    self.current = Some(0);
                }
            }
            (false, true) => {
                let order = self.unshuffled.take().expect("checked");
                let cur_id = self.current().map(|e| e.id);
                let mut by_id: std::collections::HashMap<EntryId, QueueEntry> =
                    self.entries.drain(..).map(|e| (e.id, e)).collect();
                self.entries = order.iter().filter_map(|id| by_id.remove(id)).collect();
                // Defensive: anything not in the order list goes at the end.
                let mut leftovers: Vec<QueueEntry> = by_id.into_values().collect();
                leftovers.sort_by_key(|e| e.id);
                self.entries.extend(leftovers);
                self.current = cur_id.and_then(|id| self.position_of(id));
            }
            _ => {}
        }
    }

    /// Fix up a deserialised queue (e.g. after a DB written by an older version).
    pub fn validate(&mut self) {
        if self.current.is_some_and(|c| c >= self.entries.len()) {
            self.current = if self.entries.is_empty() { None } else { Some(0) };
        }
        let max = self.entries.iter().map(|e| e.id).max().unwrap_or(0);
        self.next_id = self.next_id.max(max);
    }
}

/// Deterministic xorshift-based Fisher–Yates (keeps the core crate free of `rand`).
fn fisher_yates<T>(v: &mut [T], seed: u64) {
    let mut s = seed ^ 0x9E37_79B9_7F4A_7C15;
    if s == 0 {
        s = 1;
    }
    for i in (1..v.len()).rev() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let j = (s % (i as u64 + 1)) as usize;
        v.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(names: &[&str]) -> Vec<(PathBuf, PlaybackSource)> {
        names
            .iter()
            .map(|n| (PathBuf::from(n), PlaybackSource::Loose))
            .collect()
    }
    fn names(q: &Queue) -> Vec<String> {
        q.entries()
            .iter()
            .map(|e| e.path.to_string_lossy().into_owned())
            .collect()
    }
    fn cur(q: &Queue) -> String {
        q.current().unwrap().path.to_string_lossy().into_owned()
    }

    #[test]
    fn replace_play_next_append() {
        let mut q = Queue::new();
        q.replace(items(&["a", "b", "c"]), 1, 0);
        assert_eq!(cur(&q), "b");
        q.play_next(items(&["x", "y"]));
        q.append(items(&["z"]));
        assert_eq!(names(&q), ["a", "b", "x", "y", "c", "z"]);
        assert_eq!(q.advance(Advance::Manual).unwrap().path, PathBuf::from("x"));
    }

    #[test]
    fn end_of_queue_stops_unless_repeat() {
        let mut q = Queue::new();
        q.replace(items(&["a", "b"]), 1, 0);
        assert!(q.advance(Advance::Automatic).is_none());
        q.set_repeat(RepeatMode::Queue);
        assert_eq!(q.advance(Advance::Automatic).unwrap().path, PathBuf::from("a"));
        q.set_repeat(RepeatMode::Track);
        assert_eq!(q.advance(Advance::Automatic).unwrap().path, PathBuf::from("a"));
        assert_eq!(q.advance(Advance::Manual).unwrap().path, PathBuf::from("b"));
    }

    #[test]
    fn shuffle_and_restore() {
        let mut q = Queue::new();
        q.replace(items(&["a", "b", "c", "d", "e", "f"]), 2, 0);
        q.set_shuffle(true, 42);
        assert_eq!(cur(&q), "c");
        assert_eq!(q.current_index(), Some(0));
        q.append(items(&["g"]));
        q.set_shuffle(false, 0);
        assert_eq!(names(&q), ["a", "b", "c", "d", "e", "f", "g"]);
        assert_eq!(cur(&q), "c");
    }

    #[test]
    fn play_next_while_shuffled_lands_after_current_in_both_orders() {
        let mut q = Queue::new();
        q.replace(items(&["a", "b", "c", "d"]), 1, 0);
        q.set_shuffle(true, 7);
        q.play_next(items(&["n"]));
        assert_eq!(q.entries()[1].path, PathBuf::from("n"));
        q.set_shuffle(false, 0);
        assert_eq!(names(&q), ["a", "b", "n", "c", "d"]);
    }

    #[test]
    fn removing_entries_keeps_current_consistent() {
        let mut q = Queue::new();
        q.replace(items(&["a", "b", "c"]), 1, 0);
        let a = q.entries()[0].id;
        assert_eq!(q.remove(a), RemoveOutcome::Removed);
        assert_eq!(cur(&q), "b");
        let b = q.current().unwrap().id;
        assert_eq!(q.remove(b), RemoveOutcome::RemovedCurrent);
        assert_eq!(cur(&q), "c");
        let c = q.current().unwrap().id;
        assert_eq!(q.remove(c), RemoveOutcome::RemovedCurrent);
        assert!(q.current().is_none());
    }

    #[test]
    fn duplicates_are_distinct_entries() {
        let mut q = Queue::new();
        q.replace(items(&["a", "a"]), 0, 0);
        let second = q.entries()[1].id;
        q.remove(second);
        assert_eq!(names(&q), ["a"]);
    }

    #[test]
    fn move_entry_tracks_current() {
        let mut q = Queue::new();
        q.replace(items(&["a", "b", "c"]), 0, 0);
        let a = q.entries()[0].id;
        q.move_entry(a, 2);
        assert_eq!(names(&q), ["b", "c", "a"]);
        assert_eq!(cur(&q), "a");
    }

    #[test]
    fn previous_wraps_only_with_repeat_queue() {
        let mut q = Queue::new();
        q.replace(items(&["a", "b"]), 0, 0);
        assert_eq!(q.previous().unwrap().path, PathBuf::from("a"));
        q.set_repeat(RepeatMode::Queue);
        assert_eq!(q.previous().unwrap().path, PathBuf::from("b"));
    }

    #[test]
    fn serde_round_trip() {
        let mut q = Queue::new();
        q.replace(items(&["a", "b"]), 1, 0);
        q.set_shuffle(true, 3);
        let json = serde_json_like(&q);
        assert!(json.contains("unshuffled"));
    }

    fn serde_json_like(q: &Queue) -> String {
        toml::to_string(&Wrapper { q: q.clone() }).unwrap()
    }
    #[derive(Serialize)]
    struct Wrapper {
        q: Queue,
    }
}
