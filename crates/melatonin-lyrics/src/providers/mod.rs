//! Online lyrics providers. Each one is isolated: a broken provider (site redesign,
//! API change) must fail with `ProviderError`, never panic or block others.
//!
//! Implemented: `lrclib` (https://lrclib.net, synced), `lrcmux` (aggregator incl. Genius,
//! synced), `lyrics.ovh` (plain). None need a key. Tauon's t_lyrics.py was the reference.
//!
//! DEFERRED (not phase 6): a direct `genius` provider. lrcmux already uses Genius as one
//! of its upstream sources, so Melatonin gets Genius coverage without scraping. Only build
//! it if lrcmux coverage proves insufficient. If it is built: scraping stays isolated in
//! `genius.rs`, tested against a saved fixture page. See IMPLEMENTATION_PLAN "Later" L.1.

pub mod lrclib;
pub mod lrcmux;
pub mod lyrics_ovh;

/// User-Agent for every request (no user data in it).
pub const USER_AGENT: &str = concat!(
    "Melatonin/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/opossalite/melatonin)"
);

/// Shared HTTP agent: global timeout, no error-on-status (providers map status codes).
pub(crate) fn http_agent(timeout: std::time::Duration, user_agent: &str) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .user_agent(user_agent)
        .http_status_as_error(false)
        .build()
        .into()
}
