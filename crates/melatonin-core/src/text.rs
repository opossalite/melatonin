//! Text normalisation for matching, grouping and sorting. Display strings are never
//! altered: these functions only produce *keys*.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Case-, diacritic-, width- and punctuation-variant-insensitive key.
///
/// `"  Björk — Homogénic’s  "` → `"bjork - homogenic's"`.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for c in s.nfkd() {
        if is_combining_mark(c) {
            continue;
        }
        let c = match c {
            '\u{2018}' | '\u{2019}' | '\u{201B}' | '\u{2032}' | '`' | '\u{00B4}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201F}' | '\u{2033}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2026}' => {
                // Ellipsis → "..."
                flush_space(&mut out, &mut pending_space);
                out.push_str("...");
                continue;
            }
            // Characters NFKD does not decompose.
            'ø' | 'Ø' => 'o',
            'æ' | 'Æ' => {
                flush_space(&mut out, &mut pending_space);
                out.push_str("ae");
                continue;
            }
            'œ' | 'Œ' => {
                flush_space(&mut out, &mut pending_space);
                out.push_str("oe");
                continue;
            }
            'ß' => {
                flush_space(&mut out, &mut pending_space);
                out.push_str("ss");
                continue;
            }
            'đ' | 'Đ' => 'd',
            'ł' | 'Ł' => 'l',
            c => c,
        };
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        flush_space(&mut out, &mut pending_space);
        out.extend(c.to_lowercase());
    }
    out
}

fn flush_space(out: &mut String, pending: &mut bool) {
    if *pending {
        out.push(' ');
        *pending = false;
    }
}

/// Key used for alphabetical sorting in the UI.
pub fn sort_key(s: &str) -> String {
    fold(s)
}

/// Strip a trailing featured-artist clause: `"A feat. B"` → `"A"`. Used only to find a
/// *primary* artist when deciding whether an untagged folder is a compilation.
pub fn primary_artist(s: &str) -> &str {
    let lower = s.to_lowercase();
    let mut cut = s.len();
    for pat in [
        " feat. ",
        " feat ",
        " ft. ",
        " ft ",
        " featuring ",
        " (feat. ",
        " (ft. ",
        " with ",
    ] {
        if let Some(i) = lower.find(pat)
            && i < cut
            && s.is_char_boundary(i)
        {
            cut = i;
        }
    }
    s[..cut].trim()
}

/// Split a single tag value on configured separators (`artist_split_separators`).
pub fn split_multi(value: &str, separators: &[String]) -> Vec<String> {
    let mut parts = vec![value.to_string()];
    for sep in separators.iter().filter(|s| !s.is_empty()) {
        parts = parts
            .iter()
            .flat_map(|p| p.split(sep.as_str()).map(str::to_string).collect::<Vec<_>>())
            .collect();
    }
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_variants() {
        assert_eq!(fold("  Björk — Homogénic’s  "), "bjork - homogenic's");
        assert_eq!(fold("ＡＢＣ"), "abc");
        assert_eq!(fold("Sigur Rós\tÁgætis   byrjun"), "sigur ros agaetis byrjun");
        assert_eq!(fold("Motörhead"), fold("MOTORHEAD"));
        assert_eq!(fold("Straße"), "strasse");
    }

    #[test]
    fn primary_artist_strips_features() {
        assert_eq!(primary_artist("Daft Punk feat. Pharrell"), "Daft Punk");
        assert_eq!(primary_artist("Daft Punk"), "Daft Punk");
        assert_eq!(primary_artist("A (feat. B)"), "A");
    }

    #[test]
    fn splits_on_configured_separators() {
        assert_eq!(split_multi("AC/DC", &[]), vec!["AC/DC"]);
        assert_eq!(split_multi("A; B ;C", &["; ".into(), ";".into()]), vec!["A", "B", "C"]);
    }
}
