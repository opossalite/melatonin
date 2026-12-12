//! Lyrics (spec §10). Resolution order for a track, first hit wins:
//!   1. user override (data_dir/lyric-overrides, path stored in the DB)
//!   2. embedded lyrics (USLT / LYRICS / ©lyr)
//!   3. local `.lrc` next to the file (same stem), then `.txt`
//!   4. cache (`~/.cache/melatonin/lyrics/<key>.json`) of an earlier online result
//!   5. online providers, in configured order (only when playback starts, never prefetched)
//!
//! Within a source, synced lyrics win over plain ones if `prefer_synced`.
//! Source files are only read.
//!
//! STATUS: resolver, cache and the providers lrclib, lrcmux and lyrics.ovh are implemented
//! (response parsing is tested on fixtures, never over the network). A direct Genius provider is deferred: lrcmux already queries Genius
//! among its sources. See docs/IMPLEMENTATION_PLAN.md, phase 6 and "Later".

#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod providers;

use std::path::{Path, PathBuf};
use std::time::Duration;

use melatonin_core::fs_safety::AppFs;
use melatonin_core::lyrics::{Lyrics, parse_lrc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LyricsSource {
    Override,
    Embedded,
    LocalFile(PathBuf),
    Online { provider: String, id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundLyrics {
    pub lyrics: Lyrics,
    pub source: LyricsSource,
    /// A separate plain-text version of the same lyrics, when `lyrics` is synced and one exists
    /// (lrclib sends both; a `.lrc` may sit next to a `.txt`). Stripped timestamps do not count.
    #[serde(default)]
    pub plain: Option<Lyrics>,
}

/// What providers search with.
#[derive(Debug, Clone, Default)]
pub struct LyricsQuery {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
}

impl LyricsQuery {
    pub fn cache_key(&self) -> String {
        let raw = format!(
            "{}\0{}\0{}",
            melatonin_core::text::fold(&self.artist),
            melatonin_core::text::fold(&self.title),
            self.duration_ms.map(|d| d / 2000).unwrap_or(0)
        );
        melatonin_core::model::AlbumId::from_key(&raw).0
    }
}

/// One candidate from an online provider (the user can pick among several).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub provider: String,
    pub id: String,
    pub title: String,
    pub artist: String,
    pub synced: bool,
    pub lyrics: Lyrics,
    /// A real plain-text version next to synced `lyrics` (see [`FoundLyrics::plain`]).
    #[serde(default)]
    pub plain: Option<Lyrics>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("network: {0}")]
    Network(String),
    #[error("rate limited")]
    RateLimited,
    #[error("unexpected response: {0}")]
    Parse(String),
}

pub trait LyricsProvider: Send + Sync {
    fn name(&self) -> &'static str;
    /// Candidates, best first. Empty = nothing found (not an error).
    fn search(&self, q: &LyricsQuery) -> Result<Vec<Candidate>, ProviderError>;
}

/// Local sources only (1–3). Cheap. May run right at track start.
pub fn resolve_local(track: &Path, override_file: Option<&Path>, prefer_synced: bool) -> Option<FoundLyrics> {
    resolve_local_all(track, override_file, prefer_synced)
        .into_iter()
        .next()
}

/// Every local source that has lyrics, the one `resolve_local` would use first. A synced primary
/// carries the plain text of another local source as its `plain` version.
pub fn resolve_local_all(track: &Path, override_file: Option<&Path>, prefer_synced: bool) -> Vec<FoundLyrics> {
    resolve_local_all_in(track, override_file, prefer_synced, &[])
}

/// Like [`resolve_local_all`], and also looks for `<track name>.lrc/.txt` in `extra_dirs` (a library's
/// lyrics folders), after the file next to the track.
pub fn resolve_local_all_in(
    track: &Path,
    override_file: Option<&Path>,
    prefer_synced: bool,
    extra_dirs: &[std::path::PathBuf],
) -> Vec<FoundLyrics> {
    if let Some(f) = override_file
        && let Ok(text) = std::fs::read_to_string(f)
    {
        return vec![FoundLyrics {
            lyrics: parse_lrc(&text),
            source: LyricsSource::Override,
            plain: None,
        }];
    }
    let mut found: Vec<FoundLyrics> = Vec::new();
    if let Some(text) = read_embedded(track) {
        found.push(FoundLyrics {
            lyrics: parse_lrc(&text),
            source: LyricsSource::Embedded,
            plain: None,
        });
    }
    let mut candidates: Vec<std::path::PathBuf> = ["lrc", "txt"].iter().map(|e| track.with_extension(e)).collect();
    if let Some(name) = track.file_name() {
        for dir in extra_dirs {
            for ext in ["lrc", "txt"] {
                candidates.push(dir.join(name).with_extension(ext));
            }
        }
    }
    for p in candidates {
        if let Ok(text) = std::fs::read_to_string(&p) {
            found.push(FoundLyrics {
                lyrics: parse_lrc(&text),
                source: LyricsSource::LocalFile(p),
                plain: None,
            });
        }
    }
    found.retain(|f| !f.lyrics.is_empty());
    if prefer_synced && let Some(i) = found.iter().position(|f| f.lyrics.synced) {
        let first = found.remove(i);
        found.insert(0, first);
    }
    if let Some(primary) = found.first()
        && primary.lyrics.synced
        && let Some(plain) = found
            .iter()
            .skip(1)
            .find(|f| !f.lyrics.synced)
            .map(|f| f.lyrics.clone())
    {
        found[0].plain = Some(plain);
    }
    found
}

fn read_embedded(track: &Path) -> Option<String> {
    use lofty::file::TaggedFileExt;
    use lofty::prelude::ItemKey;
    let tagged = lofty::read_from_path(track).ok()?;
    tagged
        .tags()
        .iter()
        .find_map(|t| t.get_string(ItemKey::Lyrics).map(str::to_string))
        .filter(|l| !l.trim().is_empty())
}

/// Online lookup through the cache. `force_refresh` skips the cached entry.
/// Blocking (network): call from a worker thread.
pub fn resolve_online(
    q: &LyricsQuery,
    providers: &[Box<dyn LyricsProvider>],
    cache: &LyricsCache,
    prefer_synced: bool,
    force_refresh: bool,
) -> (Option<FoundLyrics>, Vec<Candidate>) {
    if !force_refresh && let Some(hit) = cache.get(q) {
        return (Some(hit), vec![]);
    }
    let mut all = Vec::new();
    for p in providers {
        match p.search(q) {
            Ok(c) => all.extend(c),
            Err(e) => tracing::info!(provider = p.name(), "lyrics lookup failed: {e}"),
        }
        // Stop at the first synced result if that's what we want.
        if all.iter().any(|c| c.synced || !prefer_synced) && !all.is_empty() {
            break;
        }
    }
    let best = if prefer_synced {
        all.iter().find(|c| c.synced).or(all.first())
    } else {
        all.first()
    }
    .cloned();
    let found = best.map(|c| FoundLyrics {
        lyrics: c.lyrics,
        source: LyricsSource::Online {
            provider: c.provider,
            id: c.id,
        },
        plain: c.plain,
    });
    if let Some(f) = &found {
        cache.put(q, f);
    }
    (found, all)
}

/// JSON files in `~/.cache/melatonin/lyrics/`. Negative results are not cached, so
/// lyrics published later are found on a later play.
pub struct LyricsCache {
    dir: PathBuf,
    fs: AppFs,
}

impl LyricsCache {
    pub fn new(dir: PathBuf, fs: AppFs) -> Self {
        Self { dir, fs }
    }
    fn file(&self, q: &LyricsQuery) -> PathBuf {
        self.dir.join(format!("{}.json", q.cache_key()))
    }
    pub fn get(&self, q: &LyricsQuery) -> Option<FoundLyrics> {
        serde_json::from_slice(&std::fs::read(self.file(q)).ok()?).ok()
    }
    pub fn put(&self, q: &LyricsQuery, f: &FoundLyrics) {
        let Ok(bytes) = serde_json::to_vec(f) else { return };
        let _ = self.fs.create_dir_all(&self.dir);
        if let Err(e) = self.fs.write_atomic(&self.file(q), &bytes) {
            tracing::warn!("lyrics cache write failed: {e}");
        }
    }
    pub fn remove(&self, q: &LyricsQuery) {
        let _ = self.fs.remove_file(&self.file(q));
    }
}

/// Build the configured providers.
pub fn providers_from_config(cfg: &melatonin_core::config::LyricsConfig) -> Vec<Box<dyn LyricsProvider>> {
    let timeout = Duration::from_secs(cfg.timeout_secs.max(1) as u64);
    cfg.providers
        .iter()
        .filter_map(|name| -> Option<Box<dyn LyricsProvider>> {
            match name.as_str() {
                "lrclib" => Some(Box::new(providers::lrclib::Lrclib::new(timeout))),
                "lrcmux" => Some(Box::new(providers::lrcmux::Lrcmux::new(timeout))),
                "lyrics.ovh" => Some(Box::new(providers::lyrics_ovh::LyricsOvh::new(timeout))),
                other => {
                    tracing::debug!("lyrics provider `{other}` not implemented yet");
                    None
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_lrc_preferred_when_synced() {
        let t = tempfile::tempdir().unwrap();
        let track = t.path().join("song.flac");
        std::fs::write(&track, b"not audio").unwrap();
        std::fs::write(t.path().join("song.txt"), "plain words").unwrap();
        std::fs::write(t.path().join("song.lrc"), "[00:01.00]synced").unwrap();
        let f = resolve_local(&track, None, true).unwrap();
        assert!(f.lyrics.synced);
        let f = resolve_local(&track, None, false).unwrap();
        assert!(matches!(f.source, LyricsSource::LocalFile(_)));
    }

    #[test]
    fn a_synced_lrc_next_to_a_txt_offers_both_versions() {
        let t = tempfile::tempdir().unwrap();
        let track = t.path().join("song.flac");
        std::fs::write(&track, b"not audio").unwrap();
        std::fs::write(t.path().join("song.txt"), "plain words").unwrap();
        std::fs::write(t.path().join("song.lrc"), "[00:01.00]synced").unwrap();
        let all = resolve_local_all(&track, None, true);
        assert_eq!(all.len(), 2, "both files are choosable sources");
        assert!(all[0].lyrics.synced, "the synced one is the default");
        assert_eq!(
            all[0].plain.as_ref().map(|p| p.lines[0].text.as_str()),
            Some("plain words")
        );
        // Only a .lrc: nothing to switch to, and its timestamps are not turned into a "plain" version.
        std::fs::remove_file(t.path().join("song.txt")).unwrap();
        let all = resolve_local_all(&track, None, true);
        assert_eq!(all.len(), 1);
        assert!(all[0].plain.is_none());
        // Old cache files have no `plain` field.
        let old = r#"{"lyrics":{"synced":false,"lines":[]},"source":"Embedded"}"#;
        assert!(serde_json::from_str::<FoundLyrics>(old).unwrap().plain.is_none());
    }

    #[test]
    fn cache_round_trip() {
        let t = tempfile::tempdir().unwrap();
        let paths = melatonin_core::paths::AppPaths::rooted_at(t.path());
        let cache = LyricsCache::new(paths.lyrics_cache_dir(), AppFs::new(&paths));
        let q = LyricsQuery {
            title: "T".into(),
            artist: "A".into(),
            ..Default::default()
        };
        assert!(cache.get(&q).is_none());
        let f = FoundLyrics {
            lyrics: parse_lrc("[00:01.00]x"),
            source: LyricsSource::Online {
                provider: "p".into(),
                id: "1".into(),
            },
            plain: Some(Lyrics::from_plain("x")),
        };
        cache.put(&q, &f);
        assert_eq!(cache.get(&q), Some(f));
    }

    #[test]
    fn a_librarys_lyrics_folder_is_searched_after_the_track_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (music, lyrics) = (dir.path().join("music"), dir.path().join("lyrics"));
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&lyrics).unwrap();
        let track = music.join("a.flac");
        std::fs::write(lyrics.join("a.lrc"), "[00:01.00]from the lyrics folder").unwrap();
        assert!(resolve_local_all(&track, None, true).is_empty());
        let found = resolve_local_all_in(&track, None, true, std::slice::from_ref(&lyrics));
        assert_eq!(found.len(), 1);
        assert!(matches!(&found[0].source, LyricsSource::LocalFile(p) if p == &lyrics.join("a.lrc")));
        // A file next to the track wins.
        std::fs::write(music.join("a.lrc"), "[00:01.00]next to it").unwrap();
        let found = resolve_local_all_in(&track, None, true, &[lyrics]);
        assert!(matches!(&found[0].source, LyricsSource::LocalFile(p) if p == &music.join("a.lrc")));
    }
}
