//! M3U / M3U8 parsing and serialisation (spec §7).
//!
//! Design goals:
//! * Lossless enough to round-trip external playlists: unknown directives and comments
//!   are kept attached to the entry that follows them, header directives are kept.
//! * Never fail: malformed lines are preserved or skipped, never fatal.
//! * The text decoding (BOM, legacy encodings for `.m3u`) happens in
//!   `melatonin-playlists`; this module works on `&str`.

use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtInf {
    /// Seconds; `-1`/missing → None.
    pub duration_secs: Option<i64>,
    /// Everything between the duration and the comma (key="value" attributes), verbatim.
    pub attributes: String,
    /// Text after the first comma, usually "Artist - Title".
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M3uEntry {
    /// The location exactly as written in the file (relative path, absolute path, URI).
    pub location: String,
    pub extinf: Option<ExtInf>,
    /// Other directive/comment lines that preceded this entry, verbatim.
    pub extra_lines: Vec<String>,
}

impl M3uEntry {
    pub fn new(location: String) -> Self {
        Self {
            location,
            extinf: None,
            extra_lines: vec![],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct M3uPlaylist {
    /// Directives before the first entry other than `#EXTM3U` (e.g. `#PLAYLIST:`).
    pub header: Vec<String>,
    pub entries: Vec<M3uEntry>,
    /// Comment/directive lines after the last entry.
    pub trailer: Vec<String>,
}

/// Directives that belong to the playlist header rather than the next entry.
const HEADER_DIRECTIVES: &[&str] = &["#PLAYLIST:", "#EXTENC:", "#MELATONIN-"];

pub fn parse(text: &str) -> M3uPlaylist {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut pl = M3uPlaylist::default();
    let mut pending_extinf: Option<ExtInf> = None;
    let mut pending_extra: Vec<String> = Vec::new();
    let mut seen_entry = false;

    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("#EXTM3U") {
            continue;
        }
        if let Some(rest) = strip_prefix_ci(trimmed, "#EXTINF:") {
            pending_extinf = Some(parse_extinf(rest));
            continue;
        }
        if trimmed.starts_with('#') {
            if !seen_entry
                && pending_extinf.is_none()
                && pending_extra.is_empty()
                && HEADER_DIRECTIVES
                    .iter()
                    .any(|d| trimmed.to_ascii_uppercase().starts_with(d))
            {
                pl.header.push(trimmed.to_string());
            } else {
                pending_extra.push(trimmed.to_string());
            }
            continue;
        }
        seen_entry = true;
        pl.entries.push(M3uEntry {
            location: trimmed.to_string(),
            extinf: pending_extinf.take(),
            extra_lines: std::mem::take(&mut pending_extra),
        });
    }
    // Dangling EXTINF without a location is dropped; dangling comments become the trailer.
    pl.trailer = pending_extra;
    pl
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_extinf(rest: &str) -> ExtInf {
    // `#EXTINF:123 tvg-id="x",Artist - Title` ; commas inside quoted attributes are allowed.
    let mut in_quotes = false;
    let mut comma = None;
    for (i, c) in rest.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                comma = Some(i);
                break;
            }
            _ => {}
        }
    }
    let (head, title) = match comma {
        Some(i) => (&rest[..i], rest[i + 1..].trim()),
        None => (rest, ""),
    };
    let head = head.trim();
    let (dur, attrs) = match head.find(char::is_whitespace) {
        Some(i) => (&head[..i], head[i..].trim()),
        None => (head, ""),
    };
    let duration_secs = dur
        .parse::<f64>()
        .ok()
        .filter(|d| *d >= 0.0 && d.is_finite())
        .map(|d| d.round() as i64);
    ExtInf {
        duration_secs,
        attributes: attrs.to_string(),
        title: title.to_string(),
    }
}

/// Serialise with LF line endings and a leading `#EXTM3U`.
pub fn serialize(pl: &M3uPlaylist) -> String {
    let mut out = String::from("#EXTM3U\n");
    for h in &pl.header {
        out.push_str(h);
        out.push('\n');
    }
    for e in &pl.entries {
        for x in &e.extra_lines {
            out.push_str(x);
            out.push('\n');
        }
        if let Some(inf) = &e.extinf {
            out.push_str("#EXTINF:");
            out.push_str(&inf.duration_secs.unwrap_or(-1).to_string());
            if !inf.attributes.is_empty() {
                out.push(' ');
                out.push_str(&inf.attributes);
            }
            out.push(',');
            out.push_str(&sanitize_line(&inf.title));
            out.push('\n');
        }
        out.push_str(&sanitize_line(&e.location));
        out.push('\n');
    }
    for t in &pl.trailer {
        out.push_str(t);
        out.push('\n');
    }
    out
}

/// Newlines inside a value would corrupt the file.
fn sanitize_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// Is this location a remote stream (kept, but never played or resolved as a file)?
pub fn is_remote(location: &str) -> bool {
    let l = location.to_ascii_lowercase();
    ["http://", "https://", "rtsp://", "mms://", "rtmp://"]
        .iter()
        .any(|p| l.starts_with(p))
}

/// Resolve an entry location to an absolute filesystem path.
/// Returns None for remote URLs or unparsable URIs.
pub fn resolve_location(location: &str, playlist_dir: &Path) -> Option<PathBuf> {
    if is_remote(location) {
        return None;
    }
    if let Some(rest) = strip_prefix_ci(location, "file://") {
        // file:///abs/path or file://localhost/abs/path
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return None;
        }
        return Some(PathBuf::from(percent_decode_to_os(rest)));
    }
    // Windows-style separators from playlists made on other systems.
    let loc = if location.contains('\\') && !location.contains('/') {
        location.replace('\\', "/")
    } else {
        location.to_string()
    };
    let p = Path::new(&loc);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        playlist_dir.join(p)
    };
    Some(normalize_lexically(&joined))
}

/// Produce the location string to write for `track`, in a playlist stored in `playlist_dir`.
/// Relative when `prefer_relative` (and representable), else absolute. Non-UTF-8 paths are
/// written as percent-encoded `file://` URIs, since M3U8 is UTF-8 by definition.
pub fn make_location(track: &Path, playlist_dir: &Path, prefer_relative: bool) -> String {
    if track.to_str().is_none() {
        return path_to_file_uri(track);
    }
    if prefer_relative
        && let Some(rel) = relative_path(track, playlist_dir)
        && let Some(s) = rel.to_str()
    {
        return s.to_string();
    }
    track.to_str().expect("checked utf-8").to_string()
}

/// `a/b/c.flac` relative to `a/x` → `../b/c.flac`. Both must be absolute.
pub fn relative_path(target: &Path, base_dir: &Path) -> Option<PathBuf> {
    if !target.is_absolute() || !base_dir.is_absolute() {
        return None;
    }
    let (tn, bn) = (normalize_lexically(target), normalize_lexically(base_dir));
    let t: Vec<Component> = tn.components().collect();
    let b: Vec<Component> = bn.components().collect();
    let common = t.iter().zip(&b).take_while(|(x, y)| x == y).count();
    // Only "/" in common → an absolute path is clearer.
    if common <= 1 {
        return None;
    }
    let mut out = PathBuf::new();
    for _ in common..b.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c.as_os_str());
    }
    Some(out)
}

/// Remove `.` and resolve `..` without touching the filesystem.
pub fn normalize_lexically(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn percent_decode_to_os(s: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    std::ffi::OsString::from_vec(out)
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn path_to_file_uri(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~!$&'()*+,;=:@".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\u{feff}#EXTM3U\r\n#PLAYLIST:Road trip\r\n\r\n#EXTINF:215,Artist - Song\r\n../Music/A/01.flac\r\n# a comment\r\n#EXTVLCOPT:start-time=5\r\n/abs/path/02.mp3\r\nhttp://radio.example/stream\r\n#EXTINF:12,dangling\r\n";

    #[test]
    fn parses_and_preserves() {
        let pl = parse(SAMPLE);
        assert_eq!(pl.header, vec!["#PLAYLIST:Road trip"]);
        assert_eq!(pl.entries.len(), 3);
        let e0 = &pl.entries[0];
        assert_eq!(e0.location, "../Music/A/01.flac");
        assert_eq!(e0.extinf.as_ref().unwrap().duration_secs, Some(215));
        assert_eq!(e0.extinf.as_ref().unwrap().title, "Artist - Song");
        assert_eq!(
            pl.entries[1].extra_lines,
            vec!["# a comment", "#EXTVLCOPT:start-time=5"]
        );
        assert!(is_remote(&pl.entries[2].location));
    }

    #[test]
    fn round_trips() {
        let pl = parse(SAMPLE);
        let again = parse(&serialize(&pl));
        assert_eq!(pl, again);
    }

    #[test]
    fn extinf_with_attributes_and_commas() {
        let pl = parse("#EXTINF:-1 tvg-name=\"a,b\",Title, with comma\nx.mp3\n");
        let inf = pl.entries[0].extinf.clone().unwrap();
        assert_eq!(inf.duration_secs, None);
        assert_eq!(inf.attributes, "tvg-name=\"a,b\"");
        assert_eq!(inf.title, "Title, with comma");
    }

    #[test]
    fn resolves_locations() {
        let dir = Path::new("/home/u/pl/Rock");
        assert_eq!(
            resolve_location("../../Music/a.flac", dir),
            Some(PathBuf::from("/home/u/Music/a.flac"))
        );
        assert_eq!(resolve_location("/x/y.mp3", dir), Some(PathBuf::from("/x/y.mp3")));
        assert_eq!(
            resolve_location("file:///x/My%20Song.mp3", dir),
            Some(PathBuf::from("/x/My Song.mp3"))
        );
        assert_eq!(
            resolve_location("Sub\\b.mp3", dir),
            Some(PathBuf::from("/home/u/pl/Rock/Sub/b.mp3"))
        );
        assert_eq!(resolve_location("https://x/y", dir), None);
    }

    #[test]
    fn makes_relative_locations() {
        let dir = Path::new("/home/u/.local/share/melatonin/playlists");
        assert_eq!(
            make_location(Path::new("/home/u/Music/A/01.flac"), dir, true),
            "../../../../Music/A/01.flac"
        );
        assert_eq!(
            make_location(Path::new("/mnt/nas/a.flac"), dir, true),
            "/mnt/nas/a.flac"
        );
        assert_eq!(
            make_location(Path::new("/home/u/Music/a.flac"), dir, false),
            "/home/u/Music/a.flac"
        );
    }

    #[test]
    fn non_utf8_paths_become_uris_and_resolve_back() {
        use std::os::unix::ffi::OsStrExt;
        let p = Path::new(std::ffi::OsStr::from_bytes(b"/m/caf\xe9.mp3"));
        let loc = make_location(p, Path::new("/m"), true);
        assert_eq!(loc, "file:///m/caf%E9.mp3");
        assert_eq!(resolve_location(&loc, Path::new("/")).unwrap(), p);
    }

    #[test]
    fn newline_in_title_cannot_corrupt() {
        let pl = M3uPlaylist {
            entries: vec![M3uEntry {
                location: "a.mp3".into(),
                extinf: Some(ExtInf {
                    duration_secs: Some(1),
                    attributes: String::new(),
                    title: "x\ny".into(),
                }),
                extra_lines: vec![],
            }],
            ..Default::default()
        };
        assert_eq!(parse(&serialize(&pl)).entries.len(), 1);
    }
}

/// Content fingerprint used to detect external modification of playlists (not crypto).
pub fn content_hash(bytes: &[u8]) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(bytes))
}
