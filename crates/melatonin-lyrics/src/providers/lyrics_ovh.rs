//! lyrics.ovh: `GET https://api.lyrics.ovh/v1/{artist}/{title}` → `{ "lyrics": "…" }`.
//! Plain text only, no key. Non-200 means "not found" (the service is flaky and returns
//! errors for unknown songs), except 429 which is reported as rate limiting.

use std::time::Duration;

use melatonin_core::lyrics::Lyrics;
use serde::Deserialize;

use super::{USER_AGENT, http_agent};
use crate::{Candidate, LyricsProvider, LyricsQuery, ProviderError};

pub struct LyricsOvh {
    agent: ureq::Agent,
    base: String,
}

#[derive(Debug, Deserialize)]
struct Response {
    lyrics: Option<String>,
}

impl LyricsOvh {
    pub fn new(timeout: Duration) -> Self {
        Self {
            agent: http_agent(timeout, USER_AGENT),
            base: "https://api.lyrics.ovh".into(),
        }
    }
}

/// Percent-encode one URL path segment (so `AC/DC` stays a single segment).
fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn parse(body: &str, q: &LyricsQuery) -> Result<Option<Candidate>, ProviderError> {
    let r: Response = serde_json::from_str(body).map_err(|e| ProviderError::Parse(e.to_string()))?;
    // The service pads text with CRLF and blank lines.
    let text = r.lyrics.unwrap_or_default().replace("\r\n", "\n");
    let lyrics = Lyrics::from_plain(text.trim());
    if lyrics.is_empty() {
        return Ok(None);
    }
    Ok(Some(Candidate {
        provider: "lyrics.ovh".into(),
        id: q.cache_key(),
        title: q.title.clone(),
        artist: q.artist.clone(),
        synced: false,
        lyrics,
        plain: None,
    }))
}

impl LyricsProvider for LyricsOvh {
    fn name(&self) -> &'static str {
        "lyrics.ovh"
    }

    fn search(&self, q: &LyricsQuery) -> Result<Vec<Candidate>, ProviderError> {
        let url = format!(
            "{}/v1/{}/{}",
            self.base,
            encode_segment(&q.artist),
            encode_segment(&q.title)
        );
        let mut resp = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| ProviderError::Network(e.to_string()))?;
        match resp.status().as_u16() {
            200 => {
                let body = resp
                    .body_mut()
                    .read_to_string()
                    .map_err(|e| ProviderError::Network(e.to_string()))?;
                Ok(parse(&body, q)?.into_iter().collect())
            }
            429 => Err(ProviderError::RateLimited),
            _ => Ok(vec![]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_slashes_and_unicode() {
        assert_eq!(encode_segment("AC/DC"), "AC%2FDC");
        assert_eq!(encode_segment("Björk"), "Bj%C3%B6rk");
        assert_eq!(encode_segment("a b"), "a%20b");
    }

    #[test]
    fn parses_and_cleans() {
        let q = LyricsQuery::default();
        let c = parse(
            r#"{"lyrics":"Paroles de la chanson\r\nline one\r\n\r\nline two\r\n"}"#,
            &q,
        )
        .unwrap()
        .unwrap();
        assert!(!c.synced);
        assert_eq!(c.lyrics.lines.len(), 4);
        assert!(parse(r#"{"lyrics":"  "}"#, &q).unwrap().is_none());
        assert!(parse(r#"{"error":"No lyrics found"}"#, &q).unwrap().is_none());
    }
}
