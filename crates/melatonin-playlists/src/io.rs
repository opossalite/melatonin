//! Reading playlist files in their various encodings and formats.

use std::path::Path;

use melatonin_core::m3u::{self, ExtInf, M3uEntry, M3uPlaylist};

/// Decode playlist bytes: UTF-8 (BOM stripped) for `.m3u8`. Legacy `.m3u` files that are
/// not valid UTF-8 are decoded as Windows-1252, the de-facto legacy encoding.
pub fn decode(bytes: &[u8], path: &Path) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let is_m3u8 = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("m3u8"));
            if is_m3u8 {
                String::from_utf8_lossy(bytes).into_owned()
            } else {
                encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()
            }
        }
    }
}

pub fn read_m3u(path: &Path) -> std::io::Result<(M3uPlaylist, Vec<u8>)> {
    let bytes = std::fs::read(path)?;
    Ok((m3u::parse(&decode(&bytes, path)), bytes))
}

/// Parse a PLS file (import only).
pub fn parse_pls(text: &str) -> M3uPlaylist {
    use std::collections::BTreeMap;
    type Entry = (Option<String>, Option<String>, Option<i64>);
    let mut files: BTreeMap<u32, Entry> = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim().to_ascii_lowercase();
        let num = |prefix: &str| k.strip_prefix(prefix).and_then(|n| n.parse::<u32>().ok());
        if let Some(n) = num("file") {
            files.entry(n).or_default().0 = Some(v.trim().to_string());
        } else if let Some(n) = num("title") {
            files.entry(n).or_default().1 = Some(v.trim().to_string());
        } else if let Some(n) = num("length") {
            files.entry(n).or_default().2 = v.trim().parse().ok().filter(|l: &i64| *l >= 0);
        }
    }
    M3uPlaylist {
        entries: files
            .into_values()
            .filter_map(|(loc, title, len)| {
                Some(M3uEntry {
                    location: loc?,
                    extinf: (title.is_some() || len.is_some()).then(|| ExtInf {
                        duration_secs: len,
                        attributes: String::new(),
                        title: title.unwrap_or_default(),
                    }),
                    extra_lines: vec![],
                })
            })
            .collect(),
        ..Default::default()
    }
}

/// Validate a user-supplied playlist or folder name. Returns the trimmed name.
pub fn sanitize_name(name: &str) -> Result<String, &'static str> {
    let n = name.trim();
    if n.is_empty() {
        return Err("name is empty");
    }
    if n == "." || n == ".." || n.starts_with('.') {
        return Err("name cannot start with a dot");
    }
    if n.contains('/') || n.contains('\0') {
        return Err("name cannot contain '/'");
    }
    if n.len() > 200 {
        return Err("name is too long");
    }
    Ok(n.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_encoding() {
        let s = decode(b"caf\xe9.mp3\n", Path::new("x.m3u"));
        assert_eq!(s, "café.mp3\n");
        let s = decode(b"\xEF\xBB\xBFok", Path::new("x.m3u8"));
        assert_eq!(s, "ok");
    }

    #[test]
    fn pls() {
        let p = parse_pls("[playlist]\nFile1=a.mp3\nTitle1=A\nLength1=10\nFile2=b.mp3\nNumberOfEntries=2\n");
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[0].extinf.as_ref().unwrap().title, "A");
        assert!(p.entries[1].extinf.is_none());
    }

    #[test]
    fn names() {
        assert!(sanitize_name("  Rock  ").is_ok());
        for bad in ["", " ", ".hidden", "..", "a/b"] {
            assert!(sanitize_name(bad).is_err(), "{bad}");
        }
    }
}
