//! Lyrics model and LRC parsing (spec §10).
//!
//! Supports: standard `[mm:ss.xx]` stamps, several stamps per line, `[offset:±ms]`,
//! metadata tags (`[ar:]`, `[ti:]` …, ignored), enhanced/word-level `<mm:ss.xx>` stamps
//! (stripped: v1 highlights whole lines). Text without timestamps → unsynced lyrics.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricLine {
    /// Start time in ms (offset already applied). None for unsynced lyrics.
    pub time_ms: Option<u64>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lyrics {
    pub synced: bool,
    pub lines: Vec<LyricLine>,
}

impl Lyrics {
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|l| l.text.trim().is_empty())
    }

    /// Plain text (for the "unsynchronized" view of synced lyrics).
    pub fn plain_text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Index of the line active at `pos_ms` (the last line whose time ≤ pos).
    pub fn active_line(&self, pos_ms: u64) -> Option<usize> {
        if !self.synced {
            return None;
        }
        let idx = self.lines.partition_point(|l| l.time_ms.unwrap_or(0) <= pos_ms);
        idx.checked_sub(1)
    }

    /// Text for the editor: `[mm:ss.xx]line` for synced lyrics, one line per line otherwise.
    /// `parse_lrc(&l.to_lrc())` gives the lyrics back (to centisecond precision).
    pub fn to_lrc(&self) -> String {
        self.lines
            .iter()
            .map(|l| match (self.synced, l.time_ms) {
                (true, Some(t)) => format!(
                    "[{:02}:{:02}.{:02}]{}",
                    t / 60_000,
                    t / 1000 % 60,
                    t % 1000 / 10,
                    l.text
                ),
                _ => l.text.clone(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The text of a lyrics file to save: a valid LRC (`[ti:]`/`[ar:]`/`[al:]` headers, then `[mm:ss.xx]` lines) for
    /// synced lyrics, the bare text for plain ones. Always ends in a newline.
    pub fn to_file_text(&self, header: &LrcHeader) -> String {
        let mut out = String::new();
        if self.synced {
            for (tag, value) in [("ti", &header.title), ("ar", &header.artist), ("al", &header.album)] {
                // A newline or bracket in a tag would break the header line.
                let value: String = value
                    .chars()
                    .filter(|c| !matches!(c, '\n' | '\r' | '[' | ']'))
                    .collect();
                if !value.trim().is_empty() {
                    out.push_str(&format!("[{tag}:{}]\n", value.trim()));
                }
            }
            out.push_str(&self.to_lrc());
        } else {
            out.push_str(&self.plain_text());
        }
        out.push('\n');
        out
    }

    pub fn from_plain(text: &str) -> Self {
        Lyrics {
            synced: false,
            lines: text
                .lines()
                .map(|l| LyricLine {
                    time_ms: None,
                    text: l.trim_end().to_string(),
                })
                .collect(),
        }
    }
}

/// The song information written at the top of a saved `.lrc` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LrcHeader {
    pub title: String,
    pub artist: String,
    pub album: String,
}

/// The suggested file name for saved lyrics next to `audio`: its name with `.lrc` for synced lyrics, with
/// `plain_extension` ("txt" or "lrc") for plain ones. Anything else is read as "txt".
pub fn lyrics_file_name(audio: &std::path::Path, synced: bool, plain_extension: &str) -> String {
    let stem = audio
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "lyrics".into());
    let ext = if synced || plain_extension.trim().eq_ignore_ascii_case("lrc") {
        "lrc"
    } else {
        "txt"
    };
    format!("{stem}.{ext}")
}

/// Parse LRC text. Falls back to plain lyrics when there are no time stamps.
pub fn parse_lrc(text: &str) -> Lyrics {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut offset: i64 = 0;
    let mut timed: Vec<(i64, String)> = Vec::new();
    let mut any_stamp = false;

    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        while let Some(inner_end) = rest.strip_prefix('[').and_then(|r| r.find(']')) {
            let tag = &rest[1..inner_end + 1];
            rest = rest[inner_end + 2..].trim_start();
            if let Some(ms) = parse_stamp(tag) {
                stamps.push(ms);
            } else if let Some(v) = tag.strip_prefix("offset:") {
                // Positive offset = lyrics appear sooner.
                offset = v.trim().parse().unwrap_or(0);
            }
        }
        if stamps.is_empty() {
            continue;
        }
        any_stamp = true;
        let line_text = strip_word_stamps(rest);
        for s in stamps {
            timed.push((s, line_text.clone()));
        }
    }
    if !any_stamp {
        return Lyrics::from_plain(text);
    }
    timed.sort_by_key(|(t, _)| *t); // stable: keeps file order for equal stamps
    Lyrics {
        synced: true,
        lines: timed
            .into_iter()
            .map(|(t, text)| LyricLine {
                time_ms: Some((t - offset).max(0) as u64),
                text,
            })
            .collect(),
    }
}

/// `mm:ss`, `mm:ss.x`, `mm:ss.xx`, `mm:ss.xxx`, `mm:ss:xx` → ms.
fn parse_stamp(tag: &str) -> Option<i64> {
    let (min, rest) = tag.split_once(':')?;
    let min: i64 = min.trim().parse().ok()?;
    let (sec, frac) = match rest.find(['.', ':']) {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let sec: i64 = sec.trim().parse().ok()?;
    if !(0..60).contains(&sec) || min < 0 {
        return None;
    }
    let frac_ms = if frac.is_empty() {
        0
    } else {
        if !frac.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let digits: String = frac.chars().take(3).collect();
        let n: i64 = digits.parse().ok()?;
        match digits.len() {
            1 => n * 100,
            2 => n * 10,
            _ => n,
        }
    };
    Some(min * 60_000 + sec * 1000 + frac_ms)
}

fn strip_word_stamps(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('<') {
        match rest[start..].find('>') {
            Some(end) if parse_stamp(&rest[start + 1..start + end]).is_some() => {
                out.push_str(&rest[..start]);
                rest = &rest[start + end + 1..];
            }
            _ => {
                out.push_str(&rest[..=start]);
                rest = &rest[start + 1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_saved_synced_file_is_a_valid_lrc_with_a_header() {
        let l = parse_lrc("[00:01.50]one\n[01:02.03]two");
        let header = LrcHeader {
            title: "Song [live]".into(),
            artist: "Band\nName".into(),
            album: String::new(),
        };
        let text = l.to_file_text(&header);
        assert_eq!(text, "[ti:Song live]\n[ar:BandName]\n[00:01.50]one\n[01:02.03]two\n");
        let back = parse_lrc(&text);
        assert!(back.synced);
        assert_eq!(back.lines, l.lines, "header lines are skipped, the lyrics survive");
    }

    #[test]
    fn a_saved_plain_file_is_only_the_text() {
        let l = Lyrics::from_plain("first\nsecond");
        let header = LrcHeader {
            title: "T".into(),
            ..Default::default()
        };
        assert_eq!(l.to_file_text(&header), "first\nsecond\n");
    }

    #[test]
    fn lyrics_files_are_named_after_the_song() {
        let p = std::path::Path::new("/m/Artist/01 Song.flac");
        assert_eq!(lyrics_file_name(p, true, "txt"), "01 Song.lrc");
        assert_eq!(lyrics_file_name(p, false, "txt"), "01 Song.txt");
        assert_eq!(lyrics_file_name(p, false, "LRC"), "01 Song.lrc");
        assert_eq!(lyrics_file_name(p, false, "weird"), "01 Song.txt");
        assert_eq!(lyrics_file_name(std::path::Path::new("/"), true, "txt"), "lyrics.lrc");
    }

    use super::*;

    #[test]
    fn parses_basic_and_repeated_stamps() {
        let l = parse_lrc("[ar:Someone]\n[00:12.50]Hello\n[00:01.00][00:20.000]Chorus\n");
        assert!(l.synced);
        let times: Vec<_> = l.lines.iter().map(|x| x.time_ms.unwrap()).collect();
        assert_eq!(times, [1000, 12500, 20000]);
        assert_eq!(l.lines[1].text, "Hello");
        assert_eq!(l.active_line(0), None);
        assert_eq!(l.active_line(12_499), Some(0));
        assert_eq!(l.active_line(12_500), Some(1));
        assert_eq!(l.active_line(99_999), Some(2));
    }

    #[test]
    fn offset_and_word_stamps() {
        let l = parse_lrc("[offset:+500]\n[00:01.00]<00:01.00>Hel<00:01.50>lo <b>\n");
        assert_eq!(l.lines[0].time_ms, Some(500));
        assert_eq!(l.lines[0].text, "Hello <b>");
    }

    #[test]
    fn plain_text_is_unsynced() {
        let l = parse_lrc("Just\nwords [not a stamp]");
        assert!(!l.synced);
        assert_eq!(l.lines.len(), 2);
        assert_eq!(l.active_line(1000), None);
    }

    #[test]
    fn to_lrc_round_trips() {
        let l = parse_lrc("[00:01.50]one\n[01:02.03]two\n");
        assert_eq!(l.to_lrc(), "[00:01.50]one\n[01:02.03]two");
        assert_eq!(parse_lrc(&l.to_lrc()), l);
        let plain = Lyrics::from_plain("a\nb");
        assert_eq!(plain.to_lrc(), "a\nb");
        assert_eq!(parse_lrc(&plain.to_lrc()), plain);
    }
}
