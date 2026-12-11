//! Global search (spec §14): in-memory index, rebuilt or patched by the service layer
//! whenever library or playlist events arrive. 100k tracks × ~6 fields is a few MB and a
//! scan takes a few ms, so no FTS engine is needed.
//!
//! Matching:
//! * Query and fields are folded (`text::fold`): case, diacritic, width and
//!   punctuation-variant insensitive.
//! * The query is split into tokens. EVERY token must match at least one field (AND).
//! * Token quality: whole word = 1.0, word prefix = 0.75, substring = 0.35.
//! * Field weights: title/name 1.0, artist 0.8, album artist 0.7, album 0.6,
//!   genre/composer 0.4, file/directory name 0.15 (low-priority fallback).
//! * Bonus when the whole query equals (+2.0) or prefixes (+1.0) a field, times its weight.
//! * Ties: shorter best-matching field first, then insertion order (stable).

use crate::text::fold;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocKind {
    Album,
    Track,
    Playlist,
    PlaylistFolder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Title,
    Artist,
    AlbumArtist,
    Album,
    Genre,
    Composer,
    FileName,
}

impl Field {
    fn weight(self) -> f32 {
        match self {
            Field::Title => 1.0,
            Field::Artist => 0.8,
            Field::AlbumArtist => 0.7,
            Field::Album => 0.6,
            Field::Genre | Field::Composer => 0.4,
            Field::FileName => 0.15,
        }
    }
}

#[derive(Debug, Clone)]
struct IndexedField {
    field: Field,
    folded: String,
}

#[derive(Debug, Clone)]
struct Doc {
    kind: DocKind,
    handle: u64,
    fields: Vec<IndexedField>,
    alive: bool,
}

/// Caller-provided document. `handle` is whatever the caller needs to find the item
/// again (track id, index into an album list, playlist node id …).
pub struct SearchDoc<'a> {
    pub kind: DocKind,
    pub handle: u64,
    pub fields: Vec<(Field, &'a str)>,
}

#[derive(Debug, Default, Clone)]
pub struct SearchIndex {
    docs: Vec<Doc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub kind: DocKind,
    pub handle: u64,
    pub score: f32,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct SearchResults {
    pub albums: Vec<Hit>,
    pub tracks: Vec<Hit>,
    /// Playlists and playlist folders together.
    pub playlists: Vec<Hit>,
}

impl SearchIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, doc: SearchDoc<'_>) {
        self.docs.push(Doc {
            kind: doc.kind,
            handle: doc.handle,
            fields: doc
                .fields
                .into_iter()
                .filter(|(_, v)| !v.trim().is_empty())
                .map(|(field, v)| IndexedField { field, folded: fold(v) })
                .collect(),
            alive: true,
        });
    }

    /// Mark documents dead (cheap). Call `compact` occasionally.
    pub fn remove(&mut self, kind: DocKind, handle: u64) {
        for d in self.docs.iter_mut().filter(|d| d.kind == kind && d.handle == handle) {
            d.alive = false;
        }
    }

    pub fn remove_kind(&mut self, kind: DocKind) {
        self.docs.retain(|d| d.kind != kind);
    }

    pub fn compact(&mut self) {
        self.docs.retain(|d| d.alive);
    }

    pub fn search(&self, query: &str, limit_per_section: usize) -> SearchResults {
        let q = fold(query);
        let tokens: Vec<&str> = q.split(' ').filter(|t| !t.is_empty()).collect();
        let mut res = SearchResults::default();
        if tokens.is_empty() {
            return res;
        }
        let mut scored: Vec<(Hit, usize, usize)> = Vec::new(); // (hit, best field len, order)
        for (order, d) in self.docs.iter().enumerate().filter(|(_, d)| d.alive) {
            if let Some((score, len)) = score_doc(d, &q, &tokens) {
                scored.push((
                    Hit {
                        kind: d.kind,
                        handle: d.handle,
                        score,
                    },
                    len,
                    order,
                ));
            }
        }
        scored.sort_by(|a, b| b.0.score.total_cmp(&a.0.score).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        for (hit, _, _) in scored {
            let section = match hit.kind {
                DocKind::Album => &mut res.albums,
                DocKind::Track => &mut res.tracks,
                DocKind::Playlist | DocKind::PlaylistFolder => &mut res.playlists,
            };
            if section.len() < limit_per_section {
                section.push(hit);
            }
        }
        res
    }
}

fn score_doc(d: &Doc, full_query: &str, tokens: &[&str]) -> Option<(f32, usize)> {
    let mut total = 0.0;
    let mut best_len = usize::MAX;
    for tok in tokens {
        let mut best = 0.0f32;
        for f in &d.fields {
            let q = token_quality(&f.folded, tok) * f.field.weight();
            if q > best {
                best = q;
            }
        }
        if best == 0.0 {
            return None;
        }
        total += best;
    }
    for f in &d.fields {
        let w = f.field.weight();
        if f.folded == full_query {
            total += 2.0 * w;
        } else if f.folded.starts_with(full_query) {
            total += 1.0 * w;
        }
        if f.folded.contains(tokens[0]) {
            best_len = best_len.min(f.folded.len());
        }
    }
    Some((total, best_len))
}

fn token_quality(field: &str, tok: &str) -> f32 {
    let mut best = 0.0f32;
    for word in field.split(|c: char| !c.is_alphanumeric()) {
        if word == tok {
            return 1.0;
        }
        if word.starts_with(tok) {
            best = best.max(0.75);
        }
    }
    if best == 0.0 && field.contains(tok) {
        best = 0.35;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx() -> SearchIndex {
        let mut i = SearchIndex::new();
        i.insert(SearchDoc {
            kind: DocKind::Album,
            handle: 1,
            fields: vec![(Field::Title, "Homogenic"), (Field::AlbumArtist, "Björk")],
        });
        i.insert(SearchDoc {
            kind: DocKind::Track,
            handle: 2,
            fields: vec![
                (Field::Title, "Jóga"),
                (Field::Artist, "Björk"),
                (Field::Album, "Homogenic"),
            ],
        });
        i.insert(SearchDoc {
            kind: DocKind::Track,
            handle: 3,
            fields: vec![(Field::Title, "Bachelorette"), (Field::Artist, "Björk")],
        });
        i.insert(SearchDoc {
            kind: DocKind::Playlist,
            handle: 4,
            fields: vec![(Field::Title, "Bjork favourites")],
        });
        i.insert(SearchDoc {
            kind: DocKind::Track,
            handle: 5,
            fields: vec![(Field::Title, "Other"), (Field::FileName, "joga_demo.flac")],
        });
        i
    }

    #[test]
    fn diacritic_and_case_insensitive() {
        let r = idx().search("BJORK", 10);
        assert_eq!(r.albums.len(), 1);
        assert_eq!(r.tracks.len(), 2);
        assert_eq!(r.playlists.len(), 1);
    }

    #[test]
    fn all_tokens_must_match_and_title_ranks_first() {
        let r = idx().search("joga", 10);
        assert_eq!(r.tracks[0].handle, 2);
        assert_eq!(r.tracks.len(), 2); // filename fallback ranks below
        assert!(idx().search("joga bachelorette", 10).tracks.is_empty());
        assert_eq!(idx().search("bjo jog", 10).tracks[0].handle, 2);
    }

    #[test]
    fn removal() {
        let mut i = idx();
        i.remove(DocKind::Track, 2);
        assert!(i.search("joga", 10).tracks.iter().all(|h| h.handle != 2));
    }
}
