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
    if let Some(f) = override_file
        && let Ok(text) = std::fs::read_to_string(f)
    {
        return Some(FoundLyrics {
            lyrics: parse_lrc(&text),
            source: LyricsSource::Override,
        });
    }
    let mut found: Vec<FoundLyrics> = Vec::new();
    if let Some(text) = read_embedded(track) {
        found.push(FoundLyrics {
            lyrics: parse_lrc(&text),
            source: LyricsSource::Embedded,
        });
    }
    for ext in ["lrc", "txt"] {
        let p = track.with_extension(ext);
        if let Ok(text) = std::fs::read_to_string(&p) {
            found.push(FoundLyrics {
                lyrics: parse_lrc(&text),
                source: LyricsSource::LocalFile(p),
            });
        }
    }
    found.retain(|f| !f.lyrics.is_empty());
    if prefer_synced && let Some(i) = found.iter().position(|f| f.lyrics.synced) {
        return Some(found.swap_remove(i));
    }
    found.into_iter().next()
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
        };
        cache.put(&q, &f);
        assert_eq!(cache.get(&q), Some(f));
    }
}
