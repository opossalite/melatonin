//! lrcmux (https://lrcmux.dev): an aggregator over many lyrics sources (Genius among them),
//! no key. `GET https://api.lrcmux.dev/get?artist=&title=&format=json`.
//!
//! The response schema is not published. This follows what Tauon's client reads (verified
//! December 2026): `{ meta: { instrumental, level: "word"|"line"|… }, lines: [{ text,
//! start, end, words: [...] }] }`. `start` is treated as milliseconds (inferred from
//! Tauon's code, not documented). Word-level timing is ignored: we use line starts.
//! 404 = nothing found, 429 = rate limited (we do not retry within a lookup).

use std::time::Duration;

use melatonin_core::lyrics::{LyricLine, Lyrics};
use serde::Deserialize;

use super::{USER_AGENT, http_agent};
use crate::{Candidate, LyricsProvider, LyricsQuery, ProviderError};

pub struct Lrcmux {
    agent: ureq::Agent,
    base: String,
}

#[derive(Debug, Deserialize)]
struct Response {
    #[serde(default)]
    meta: Meta,
    #[serde(default)]
    lines: Vec<Line>,
}

#[derive(Debug, Default, Deserialize)]
struct Meta {
    #[serde(default)]
    instrumental: bool,
    level: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Line {
    text: Option<String>,
    start: Option<f64>,
}

impl Lrcmux {
    pub fn new(timeout: Duration) -> Self {
        Self {
            agent: http_agent(timeout, USER_AGENT),
            base: "https://api.lrcmux.dev".into(),
        }
    }
}

/// Pure conversion, separated for testing. `None` = instrumental or empty.
fn parse(body: &str, q: &LyricsQuery) -> Result<Option<Candidate>, ProviderError> {
    let r: Response = serde_json::from_str(body).map_err(|e| ProviderError::Parse(e.to_string()))?;
    if r.meta.instrumental || r.lines.is_empty() {
        return Ok(None);
    }
    let timed = matches!(r.meta.level.as_deref(), Some("word" | "line"));
    let lyrics = if timed {
        Lyrics {
            synced: true,
            lines: r
                .lines
                .iter()
                .map(|l| LyricLine {
                    time_ms: l.start.filter(|s| s.is_finite() && *s >= 0.0).map(|s| s as u64),
                    text: l.text.clone().unwrap_or_default(),
                })
                .collect(),
        }
    } else {
        let text: Vec<&str> = r.lines.iter().map(|l| l.text.as_deref().unwrap_or("")).collect();
        Lyrics::from_plain(&text.join("\n"))
    };
    // A "timed" response where lines lack timestamps is not usable as synced lyrics.
    let synced = lyrics.synced && lyrics.lines.iter().all(|l| l.time_ms.is_some());
    let lyrics = if synced || !timed {
        lyrics
    } else {
        Lyrics::from_plain(
            &lyrics
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };
    if lyrics.is_empty() {
        return Ok(None);
    }
    Ok(Some(Candidate {
        provider: "lrcmux".into(),
        id: q.cache_key(),
        title: q.title.clone(),
        artist: q.artist.clone(),
        synced,
        lyrics,
        plain: None,
    }))
}

impl LyricsProvider for Lrcmux {
    fn name(&self) -> &'static str {
        "lrcmux"
    }

    fn search(&self, q: &LyricsQuery) -> Result<Vec<Candidate>, ProviderError> {
        let mut resp = self
            .agent
            .get(&format!("{}/get", self.base))
            .query("artist", &q.artist)
            .query("title", &q.title)
            .query("format", "json")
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
            404 => Ok(vec![]),
            429 => Err(ProviderError::RateLimited),
            s => Err(ProviderError::Network(format!("HTTP {s}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q() -> LyricsQuery {
        LyricsQuery {
            title: "T".into(),
            artist: "A".into(),
            ..Default::default()
        }
    }

    #[test]
    fn line_level_is_synced() {
        let body = r#"{"meta":{"level":"line"},"lines":[{"text":"one","start":1000,"end":2000},{"text":"two","start":2500.5}]}"#;
        let c = parse(body, &q()).unwrap().unwrap();
        assert!(c.synced);
        assert_eq!(c.lyrics.lines[0].time_ms, Some(1000));
        assert_eq!(c.lyrics.lines[1].time_ms, Some(2500));
        assert_eq!(c.lyrics.lines[1].text, "two");
    }

    #[test]
    fn unknown_level_is_plain() {
        let body = r#"{"meta":{"level":"none"},"lines":[{"text":"a"},{"text":"b"}]}"#;
        let c = parse(body, &q()).unwrap().unwrap();
        assert!(!c.synced);
        assert_eq!(c.lyrics.lines.len(), 2);
        assert!(c.lyrics.lines.iter().all(|l| l.time_ms.is_none()));
    }

    #[test]
    fn missing_timestamps_degrade_to_plain() {
        let body = r#"{"meta":{"level":"line"},"lines":[{"text":"a","start":1},{"text":"b"}]}"#;
        let c = parse(body, &q()).unwrap().unwrap();
        assert!(!c.synced);
        assert!(c.lyrics.lines.iter().all(|l| l.time_ms.is_none()));
    }

    #[test]
    fn instrumental_empty_and_garbage() {
        assert!(
            parse(r#"{"meta":{"instrumental":true},"lines":[{"text":"x"}]}"#, &q())
                .unwrap()
                .is_none()
        );
        assert!(parse(r#"{"lines":[]}"#, &q()).unwrap().is_none());
        assert!(parse("<html>", &q()).is_err());
    }
}
