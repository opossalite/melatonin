//! Online lyrics providers. Each one is isolated: a broken provider (site redesign,
//! API change) must fail with `ProviderError`, never panic or block others.
//!
//! Implemented: `lrclib` (https://lrclib.net, no key, synced).
//! TODO (phase 6), with Tauon's t_lyrics.py as the reference:
//! * `lrcmux`: GET https://api.lrcmux.dev/get?artist=&title=&format=json (no key, synced). Honour Retry-After on 429.
//! * `lyrics.ovh`: GET https://api.lyrics.ovh/v1/{artist}/{title} (no key, plain).
//!
//! DEFERRED (not phase 6): a direct `genius` provider. lrcmux already uses Genius as one
//! of its upstream sources, so Melatonin gets Genius coverage without scraping. Only build
//! it if lrcmux coverage proves insufficient. If it is built: scraping stays isolated in
//! `genius.rs`, tested against a saved fixture page. See IMPLEMENTATION_PLAN "Later" L.1.

pub mod lrclib;

/// User-Agent for every request (no user data in it).
pub const USER_AGENT: &str = concat!(
    "Melatonin/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/opossalite/melatonin)"
);
