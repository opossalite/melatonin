//! LRCLIB: https://lrclib.net/docs. `GET /api/get` (exact match, duration ±2 s), with
//! `GET /api/search` as a fallback. Returns plainLyrics and syncedLyrics.

use std::time::Duration;

use melatonin_core::lyrics::{Lyrics, parse_lrc};
use serde::Deserialize;

use super::USER_AGENT;
use crate::{Candidate, LyricsProvider, LyricsQuery, ProviderError};

pub struct Lrclib {
    agent: ureq::Agent,
    base: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: i64,
    track_name: Option<String>,
    artist_name: Option<String>,
    duration: Option<f64>,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
    #[serde(default)]
    instrumental: bool,
}

impl Lrclib {
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .user_agent(USER_AGENT)
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            base: "https://lrclib.net".into(),
        }
    }

    fn to_candidate(r: Record) -> Option<Candidate> {
        if r.instrumental {
            return None;
        }
        let (synced_text, plain_text) = (
            r.synced_lyrics.filter(|s| !s.trim().is_empty()),
            r.plain_lyrics.filter(|s| !s.trim().is_empty()),
        );
        let (lyrics, synced, plain): (Lyrics, bool, Option<Lyrics>) = match (synced_text, plain_text) {
            // Both versions: keep the plain one too, so the panel can offer to switch.
            (Some(s), p) => (parse_lrc(&s), true, p.map(|p| Lyrics::from_plain(&p))),
            (None, Some(p)) => (Lyrics::from_plain(&p), false, None),
            _ => return None,
        };
        let synced = synced && lyrics.synced;
        Some(Candidate {
            provider: "lrclib".into(),
            id: r.id.to_string(),
            title: r.track_name.unwrap_or_default(),
            artist: r.artist_name.unwrap_or_default(),
            synced,
            // A "synced" text that did not parse as timed lines is just plain text.
            plain: if synced { plain } else { None },
            lyrics,
        })
    }

    fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        url: &str,
        query: &[(&str, String)],
    ) -> Result<Option<T>, ProviderError> {
        let mut req = self.agent.get(url);
        for (k, v) in query {
            req = req.query(k, v);
        }
        let mut resp = req.call().map_err(|e| ProviderError::Network(e.to_string()))?;
        match resp.status().as_u16() {
            200 => {
                let text = resp
                    .body_mut()
                    .read_to_string()
                    .map_err(|e| ProviderError::Network(e.to_string()))?;
                serde_json::from_str::<T>(&text)
                    .map(Some)
                    .map_err(|e| ProviderError::Parse(e.to_string()))
            }
            404 => Ok(None),
            429 => Err(ProviderError::RateLimited),
            s => Err(ProviderError::Network(format!("HTTP {s}"))),
        }
    }
}

impl LyricsProvider for Lrclib {
    fn name(&self) -> &'static str {
        "lrclib"
    }

    fn search(&self, q: &LyricsQuery) -> Result<Vec<Candidate>, ProviderError> {
        let mut params = vec![("track_name", q.title.clone()), ("artist_name", q.artist.clone())];
        if let Some(a) = &q.album {
            params.push(("album_name", a.clone()));
        }
        if let Some(d) = q.duration_ms {
            params.push(("duration", (d / 1000).to_string()));
        }
        if let Some(rec) = self.get_json::<Record>(&format!("{}/api/get", self.base), &params)?
            && let Some(c) = Self::to_candidate(rec)
        {
            return Ok(vec![c]);
        }
        let list: Vec<Record> = self
            .get_json(
                &format!("{}/api/search", self.base),
                &[("track_name", q.title.clone()), ("artist_name", q.artist.clone())],
            )?
            .unwrap_or_default();
        let want = q.duration_ms.map(|d| d as f64 / 1000.0);
        let mut out: Vec<Candidate> = list
            .into_iter()
            .filter(|r| match (want, r.duration) {
                (Some(w), Some(d)) => (w - d).abs() <= 2.0,
                _ => true,
            })
            .filter_map(Self::to_candidate)
            .collect();
        out.sort_by_key(|c| !c.synced);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(json: &str) -> Record {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_record_with_both_versions_keeps_the_plain_one() {
        let c = Lrclib::to_candidate(record(
            r#"{"id":1,"trackName":"T","artistName":"A","plainLyrics":"one\ntwo","syncedLyrics":"[00:01.00]one\n[00:02.00]two"}"#,
        ))
        .unwrap();
        assert!(c.synced && c.lyrics.synced);
        assert_eq!(c.plain.unwrap().lines.len(), 2);
    }

    #[test]
    fn single_version_records_have_no_second_version() {
        let synced_only = Lrclib::to_candidate(record(r#"{"id":2,"syncedLyrics":"[00:01.00]one"}"#)).unwrap();
        assert!(synced_only.synced && synced_only.plain.is_none());
        let plain_only = Lrclib::to_candidate(record(r#"{"id":3,"plainLyrics":"one"}"#)).unwrap();
        assert!(!plain_only.synced && plain_only.plain.is_none());
    }
}
