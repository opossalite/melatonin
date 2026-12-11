//! Read-only metadata extraction with `lofty` (spec §13). Files are opened for READING
//! only. Lofty's write APIs must never be called anywhere in Melatonin.

use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::prelude::{Accessor, ItemKey};
use lofty::tag::Tag;
use melatonin_core::model::{AudioProperties, ReplayGainInfo, TrackMeta};
use melatonin_core::text::split_multi;

/// Audio file extensions the scanner considers. Everything GStreamer can decode is
/// playable, but only these are indexed.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "wv", "wav", "mp3", "m4a", "m4b", "mp4", "aac", "alac", "ogg", "oga", "opus", "ape", "mpc", "aiff", "aif",
    "aifc", "dsf", "wma", "spx", "tta",
];

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.iter().any(|a| a.eq_ignore_ascii_case(e)))
}

#[derive(Debug, thiserror::Error)]
#[error("cannot read tags of {path}: {message}")]
pub struct MetadataError {
    pub path: String,
    pub message: String,
}

fn options(read_cover_art: bool) -> ParseOptions {
    ParseOptions::new()
        .read_properties(true)
        .read_tags(true)
        .read_cover_art(read_cover_art)
        // Never fail a whole file because of one malformed frame.
        .parsing_mode(ParsingMode::Relaxed)
}

/// Read tags + audio properties. Unreadable tags produce an error. The scanner still
/// indexes the file with empty metadata (folder fallback), so it stays playable.
pub fn read_track_meta(path: &Path, split_separators: &[String]) -> Result<TrackMeta, MetadataError> {
    let err = |m: String| MetadataError {
        path: path.display().to_string(),
        message: m,
    };
    let probe = lofty::probe::Probe::open(path)
        .map_err(|e| err(e.to_string()))?
        .options(options(true))
        .guess_file_type()
        .map_err(|e| err(e.to_string()))?;
    let tagged = probe.read().map_err(|e| err(e.to_string()))?;

    let props = tagged.properties();
    let mut meta = TrackMeta {
        audio: AudioProperties {
            duration_ms: Some(props.duration().as_millis() as u64).filter(|d| *d > 0),
            sample_rate: props.sample_rate(),
            bit_depth: props.bit_depth(),
            channels: props.channels(),
            bitrate_kbps: props.audio_bitrate().or(props.overall_bitrate()),
            codec: Some(format!("{:?}", tagged.file_type())),
        },
        ..Default::default()
    };

    // Merge all tags the file carries, primary tag first (e.g. ID3v2 before ID3v1/APE).
    let mut tags: Vec<&Tag> = Vec::new();
    if let Some(p) = tagged.primary_tag() {
        tags.push(p);
    }
    for t in tagged.tags() {
        if !tags.iter().any(|x| std::ptr::eq(*x, t)) {
            tags.push(t);
        }
    }
    for tag in tags {
        fill_from_tag(&mut meta, tag, split_separators);
    }
    Ok(meta)
}

fn strings(tag: &Tag, key: ItemKey) -> Vec<String> {
    tag.get_strings(key)
        .flat_map(|s| s.split('\0')) // ID3v2.4 multi-value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Fill only fields that are still empty, so the primary tag wins.
fn fill_from_tag(meta: &mut TrackMeta, tag: &Tag, seps: &[String]) {
    let split_all = |v: Vec<String>| -> Vec<String> { v.iter().flat_map(|s| split_multi(s, seps)).collect() };

    if meta.title.is_none() {
        meta.title = tag.title().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    }
    if meta.album.is_none() {
        meta.album = tag.album().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    }
    if meta.artists.is_empty() {
        let single = split_all(strings(tag, ItemKey::TrackArtist));
        let multi = strings(tag, ItemKey::TrackArtists);
        // Picard writes ARTIST="A feat. B" plus ARTISTS=["A","B"]. Prefer the real
        // multi-value list when ARTIST is a single joined string.
        meta.artists = if single.len() <= 1 && multi.len() > 1 {
            multi
        } else {
            single
        };
    }
    if meta.album_artists.is_empty() {
        let single = split_all(strings(tag, ItemKey::AlbumArtist));
        let multi = strings(tag, ItemKey::AlbumArtists);
        meta.album_artists = if single.len() <= 1 && multi.len() > 1 {
            multi
        } else {
            single
        };
    }
    if meta.genres.is_empty() {
        meta.genres = split_all(strings(tag, ItemKey::Genre));
    }
    if meta.composers.is_empty() {
        meta.composers = split_all(strings(tag, ItemKey::Composer));
    }
    meta.track_number = meta.track_number.or(tag.track());
    meta.track_total = meta.track_total.or(tag.track_total());
    meta.disc_number = meta.disc_number.or(tag.disk());
    meta.disc_total = meta.disc_total.or(tag.disk_total());
    if meta.date.is_none() {
        meta.date = tag
            .get_string(ItemKey::RecordingDate)
            .or_else(|| tag.get_string(ItemKey::Year))
            .or_else(|| tag.get_string(ItemKey::ReleaseDate))
            .map(str::to_string);
        meta.year = meta
            .year
            .or_else(|| tag.date().map(|d| d.year as i32))
            .or_else(|| meta.date.as_deref().and_then(parse_year));
    }
    if meta.original_year.is_none() {
        meta.original_year = tag.get_string(ItemKey::OriginalReleaseDate).and_then(parse_year);
    }
    if !meta.compilation {
        meta.compilation = tag
            .get_string(ItemKey::FlagCompilation)
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "True" | "TRUE" | "yes"));
    }
    let first = |k: ItemKey| {
        tag.get_string(k)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    meta.musicbrainz_album_id = meta
        .musicbrainz_album_id
        .take()
        .or_else(|| first(ItemKey::MusicBrainzReleaseId));
    meta.musicbrainz_release_group_id = meta
        .musicbrainz_release_group_id
        .take()
        .or_else(|| first(ItemKey::MusicBrainzReleaseGroupId));
    meta.musicbrainz_track_id = meta
        .musicbrainz_track_id
        .take()
        .or_else(|| first(ItemKey::MusicBrainzTrackId));

    let rg = &mut meta.replaygain;
    let db = |k: ItemKey| tag.get_string(k).and_then(parse_gain);
    let pk = |k: ItemKey| {
        tag.get_string(k)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
    };
    *rg = ReplayGainInfo {
        track_gain_db: rg.track_gain_db.or(db(ItemKey::ReplayGainTrackGain)),
        track_peak: rg.track_peak.or(pk(ItemKey::ReplayGainTrackPeak)),
        album_gain_db: rg.album_gain_db.or(db(ItemKey::ReplayGainAlbumGain)),
        album_peak: rg.album_peak.or(pk(ItemKey::ReplayGainAlbumPeak)),
    };

    meta.has_embedded_artwork |= !tag.pictures().is_empty();
    meta.has_embedded_lyrics |= tag.get_string(ItemKey::Lyrics).is_some_and(|l| !l.trim().is_empty());

    // Preserve every known item under its native key (spec §13: keep what we do not display).
    // TODO(phase 3): also capture keys lofty's generic Tag drops (format-specific readers).
    let tag_type = tag.tag_type();
    for item in tag.items() {
        let key = item
            .key()
            .map_key(tag_type)
            .map(str::to_string)
            .unwrap_or_else(|| format!("{:?}", item.key()));
        if let Some(text) = item.value().text() {
            let entry = meta.raw_tags.entry(key.to_uppercase()).or_default();
            if !entry.iter().any(|v| v == text) && text.len() < 4096 {
                entry.push(text.to_string());
            }
        }
    }
}

/// "-6.54 dB" / "+1.2dB" / "-3.1" → dB.
pub fn parse_gain(s: &str) -> Option<f64> {
    let t = s.trim();
    let t = t
        .strip_suffix("dB")
        .or_else(|| t.strip_suffix("db"))
        .or_else(|| t.strip_suffix("DB"))
        .unwrap_or(t);
    t.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && v.abs() < 100.0)
}

/// First 4-digit run in a date string ("1997-05-21", "May 1997").
pub fn parse_year(s: &str) -> Option<i32> {
    let b = s.as_bytes();
    (0..b.len().saturating_sub(3))
        .find(|&i| {
            b[i..i + 4].iter().all(u8::is_ascii_digit)
                && (i == 0 || !b[i - 1].is_ascii_digit())
                && (i + 4 == b.len() || !b[i + 4].is_ascii_digit())
        })
        .and_then(|i| s[i..i + 4].parse().ok())
        .filter(|y| (1000..=9999).contains(y))
}

/// Embedded picture bytes (front cover preferred), read on demand for artwork
/// resolution. Not stored in the DB.
pub fn read_embedded_picture(path: &Path) -> Option<Vec<u8>> {
    let tagged = lofty::probe::Probe::open(path)
        .ok()?
        .options(options(true))
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    let mut best: Option<(u8, Vec<u8>)> = None;
    for tag in tagged.tags() {
        for pic in tag.pictures() {
            let rank = match pic.pic_type() {
                lofty::picture::PictureType::CoverFront => 0,
                lofty::picture::PictureType::Other => 1,
                _ => 2,
            };
            if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                best = Some((rank, pic.data().to_vec()));
            }
        }
    }
    best.map(|(_, d)| d)
}

/// Embedded lyrics (USLT / LYRICS / ©lyr), for the lyrics subsystem.
pub fn read_embedded_lyrics(path: &Path) -> Option<String> {
    let tagged = lofty::probe::Probe::open(path)
        .ok()?
        .options(options(false))
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    tagged
        .tags()
        .iter()
        .find_map(|t| t.get_string(ItemKey::Lyrics).map(str::to_string))
        .filter(|l| !l.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gains_and_years() {
        assert_eq!(parse_gain("-6.54 dB"), Some(-6.54));
        assert_eq!(parse_gain("+1.20dB"), Some(1.2));
        assert_eq!(parse_gain("garbage"), None);
        assert_eq!(parse_year("1997-05-21"), Some(1997));
        assert_eq!(parse_year("May 2003"), Some(2003));
        assert_eq!(parse_year("12345"), None);
        assert_eq!(parse_year(""), None);
    }

    #[test]
    fn extensions() {
        assert!(is_audio_file(Path::new("/a/b.FLAC")));
        assert!(is_audio_file(Path::new("/a/b.wv")));
        assert!(!is_audio_file(Path::new("/a/cover.jpg")));
    }
}
