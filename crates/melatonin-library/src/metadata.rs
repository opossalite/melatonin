//! Read-only metadata extraction with `lofty` (spec §13). Files are opened for READING
//! only. Lofty's write APIs must never be called anywhere in Melatonin.

use std::collections::BTreeMap;
use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::prelude::{Accessor, ItemKey};
use lofty::tag::Tag;
use melatonin_core::model::{AudioProperties, DurationSource, ReplayGainInfo, TrackMeta};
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
            duration_source: Some(DurationSource::Reader),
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
    // lofty only estimates VBR MP3 lengths: count the frames (or trust a header that checks out).
    if tagged.file_type() == lofty::file::FileType::Mpeg
        && let Some(d) = crate::duration::mp3_duration(path)
    {
        meta.audio.duration_ms = Some(d.ms).filter(|d| *d > 0);
        meta.audio.duration_source = Some(d.source);
    }
    capture_native_tags(path, tagged.file_type(), &mut meta.raw_tags);
    apply_r128(&mut meta);
    Ok(meta)
}

/// Opus `R128_*_GAIN`: a signed Q7.8 integer (1/256 dB) relative to −23 LUFS. ReplayGain 2.0 uses
/// −18 LUFS, so add 5 dB. `"-1280"` → 0.0, `"256"` → 6.0.
pub fn parse_r128(s: &str) -> Option<f64> {
    let q: i32 = s.trim().parse().ok()?;
    let db = f64::from(q) / 256.0 + 5.0;
    (db.abs() < 100.0).then_some(db)
}

/// Use the R128 gains only when the file has no `REPLAYGAIN_*` tags. (GStreamer's `opusdec` already
/// applies the OpusHead output gain, so these are for display and album gain only.)
fn apply_r128(meta: &mut melatonin_core::model::TrackMeta) {
    let get = |k: &str| meta.raw_tags.get(k).and_then(|v| v.first()).and_then(|v| parse_r128(v));
    let (t, a) = (get("R128_TRACK_GAIN"), get("R128_ALBUM_GAIN"));
    let rg = &mut meta.replaygain;
    rg.track_gain_db = rg.track_gain_db.or(t);
    rg.album_gain_db = rg.album_gain_db.or(a);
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
    // Keys the generic Tag drops are added by `capture_native_tags`.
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

const MAX_RAW_VALUE_LEN: usize = 4096;

fn push_raw(raw: &mut BTreeMap<String, Vec<String>>, key: &str, value: &str) {
    let value = value.trim();
    if key.is_empty() || value.is_empty() || value.len() >= MAX_RAW_VALUE_LEN {
        return;
    }
    let entry = raw.entry(key.to_uppercase()).or_default();
    if !entry.iter().any(|v| v == value) {
        entry.push(value.to_string());
    }
}

fn raw_options() -> ParseOptions {
    ParseOptions::new()
        .parsing_mode(ParsingMode::Relaxed)
        .read_properties(false)
        .read_cover_art(false)
}

/// Spec §13: preserve every tag, even ones we do not display. lofty's generic `Tag`
/// drops keys it has no mapping for (custom Vorbis fields, APE items, ID3v2 TXXX), so
/// the concrete tag types are read directly. This re-opens the file (without audio
/// properties or pictures; the OS page cache makes it cheap). Failures are ignored: raw
/// tags are best-effort. Read-only.
fn capture_native_tags(path: &Path, file_type: FileType, raw: &mut BTreeMap<String, Vec<String>>) {
    use lofty::file::AudioFile;
    let Ok(file) = std::fs::File::open(path) else { return };
    let mut r = std::io::BufReader::new(file);
    let o = raw_options();
    match file_type {
        FileType::Flac => {
            if let Ok(f) = lofty::flac::FlacFile::read_from(&mut r, o) {
                f.vorbis_comments().inspect(|t| raw_vorbis(t, raw));
            }
        }
        FileType::Vorbis => {
            if let Ok(f) = lofty::ogg::VorbisFile::read_from(&mut r, o) {
                raw_vorbis(f.vorbis_comments(), raw);
            }
        }
        FileType::Opus => {
            if let Ok(f) = lofty::ogg::OpusFile::read_from(&mut r, o) {
                raw_vorbis(f.vorbis_comments(), raw);
            }
        }
        FileType::WavPack => {
            if let Ok(f) = lofty::wavpack::WavPackFile::read_from(&mut r, o) {
                f.ape().inspect(|t| raw_ape(t, raw));
            }
        }
        FileType::Mp4 => {
            if let Ok(f) = lofty::mp4::Mp4File::read_from(&mut r, o) {
                f.ilst().inspect(|t| raw_mp4(t, raw));
            }
        }
        FileType::Ape => {
            if let Ok(f) = lofty::ape::ApeFile::read_from(&mut r, o) {
                f.ape().inspect(|t| raw_ape(t, raw));
            }
        }
        FileType::Mpeg => {
            if let Ok(f) = lofty::mpeg::MpegFile::read_from(&mut r, o) {
                f.id3v2().inspect(|t| raw_id3v2(t, raw));
                f.ape().inspect(|t| raw_ape(t, raw));
            }
        }
        _ => {}
    }
}

/// MP4: fourcc atoms under their four-character id (`©nam`), freeform atoms as
/// `----:<mean>:<name>`, `trkn`/`disk` as `n/total`.
fn raw_mp4(tag: &lofty::mp4::Ilst, raw: &mut BTreeMap<String, Vec<String>>) {
    use lofty::mp4::{AtomData, AtomIdent};
    for atom in tag {
        let id = match atom.ident() {
            AtomIdent::Fourcc(b) => b.iter().map(|&c| char::from(c)).collect::<String>(),
            AtomIdent::Freeform { mean, name } => format!("----:{mean}:{name}"),
        };
        for d in atom.data() {
            match d {
                AtomData::UTF8(s) | AtomData::UTF16(s) => push_raw(raw, &id, s),
                AtomData::Unknown { data, .. } if (id == "trkn" || id == "disk") && data.len() >= 6 => {
                    let n = u16::from_be_bytes([data[2], data[3]]);
                    let t = u16::from_be_bytes([data[4], data[5]]);
                    push_raw(raw, &id, &if t > 0 { format!("{n}/{t}") } else { n.to_string() });
                }
                AtomData::Bool(b) => push_raw(raw, &id, if *b { "1" } else { "0" }),
                AtomData::SignedInteger(i) => push_raw(raw, &id, &i.to_string()),
                AtomData::UnsignedInteger(i) => push_raw(raw, &id, &i.to_string()),
                _ => {}
            }
        }
    }
}

fn raw_vorbis(tag: &lofty::ogg::tag::VorbisComments, raw: &mut BTreeMap<String, Vec<String>>) {
    for (k, v) in tag.items() {
        push_raw(raw, k, v);
    }
}

fn raw_ape(tag: &lofty::ape::ApeTag, raw: &mut BTreeMap<String, Vec<String>>) {
    for item in tag {
        if let Some(text) = item.value().text() {
            push_raw(raw, item.key(), text);
        }
    }
}

/// ID3v2: user text (`TXXX:<description>`) and plain text frames (`TIT2`, `TPE1`, …).
fn raw_id3v2(tag: &lofty::id3::v2::Id3v2Tag, raw: &mut BTreeMap<String, Vec<String>>) {
    use lofty::id3::v2::Frame;
    for frame in tag {
        match frame {
            Frame::UserText(f) => push_raw(raw, &format!("TXXX:{}", f.description), &f.content),
            Frame::Text(f) => {
                for v in f.value.split('\0') {
                    push_raw(raw, frame.id().as_str(), v);
                }
            }
            _ => {}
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
    #[test]
    fn r128_gains_convert_to_replaygain() {
        assert_eq!(super::parse_r128("-1280"), Some(0.0));
        assert_eq!(super::parse_r128("256"), Some(6.0));
        assert_eq!(super::parse_r128("junk"), None);
    }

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

    /// A minimal FLAC with no audio frames: STREAMINFO + VORBIS_COMMENT (built by hand, so
    /// tests never need lofty's write APIs).
    fn tiny_flac(comments: &[&str]) -> Vec<u8> {
        let mut out = b"fLaC".to_vec();
        // STREAMINFO (type 0, not last), 34 bytes.
        out.extend([0x00, 0, 0, 34]);
        out.extend([0x10, 0x00, 0x10, 0x00]); // block sizes 4096
        out.extend([0; 6]); // frame sizes unknown
        let packed: u64 = (44100u64 << 44) | (1 << 41) | (15 << 36); // 44.1 kHz, 2 ch, 16 bit, 0 samples
        out.extend(packed.to_be_bytes());
        out.extend([0; 16]); // md5
        // VORBIS_COMMENT (type 4, last).
        let mut vc = Vec::new();
        let vendor = b"test";
        vc.extend((vendor.len() as u32).to_le_bytes());
        vc.extend(vendor);
        vc.extend((comments.len() as u32).to_le_bytes());
        for c in comments {
            vc.extend((c.len() as u32).to_le_bytes());
            vc.extend(c.as_bytes());
        }
        out.push(0x80 | 4);
        out.extend(&(vc.len() as u32).to_be_bytes()[1..]);
        out.extend(vc);
        out
    }

    #[test]
    fn raw_tags_keep_custom_vorbis_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.flac");
        std::fs::write(
            &path,
            tiny_flac(&[
                "TITLE=Song",
                "ARTIST=A",
                "MYFIELD=custom one",
                "MYFIELD=custom two",
                "mood=calm",
            ]),
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();

        let meta = read_track_meta(&path, &[]).unwrap();
        assert_eq!(meta.title.as_deref(), Some("Song"));
        assert_eq!(meta.raw_tags["MYFIELD"], vec!["custom one", "custom two"]);
        assert_eq!(meta.raw_tags["MOOD"], vec!["calm"]);
        assert_eq!(meta.raw_tags["TITLE"], vec!["Song"]);
        // Reading never modifies the file.
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn one_tag_value_with_several_names_is_split_on_the_configured_separators() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.flac");
        // The real case: ARTIST holds both names in ONE value; names with "&" and "/" are single artists.
        std::fs::write(
            &path,
            tiny_flac(&["ARTIST=aldn; glaive", "ALBUMARTIST=Simon & Garfunkel"]),
        )
        .unwrap();
        let split = read_track_meta(&path, &[";".to_string()]).unwrap();
        assert_eq!(split.artists, ["aldn", "glaive"]);
        assert_eq!(split.album_artists, ["Simon & Garfunkel"], "\"&\" is not a separator");
        std::fs::write(&path, tiny_flac(&["ARTIST=AC/DC"])).unwrap();
        assert_eq!(read_track_meta(&path, &[";".to_string()]).unwrap().artists, ["AC/DC"]);
        // With no separators the value stays as stored.
        std::fs::write(&path, tiny_flac(&["ARTIST=aldn; glaive"])).unwrap();
        assert_eq!(read_track_meta(&path, &[]).unwrap().artists, ["aldn; glaive"]);
    }

    #[test]
    fn raw_tags_ignore_empty_and_oversized_values() {
        let mut raw = BTreeMap::new();
        push_raw(&mut raw, "K", "  ");
        push_raw(&mut raw, "", "v");
        push_raw(&mut raw, "K", &"x".repeat(MAX_RAW_VALUE_LEN));
        push_raw(&mut raw, "k", "v");
        push_raw(&mut raw, "K", "v");
        assert_eq!(raw["K"], vec!["v"]);
        assert_eq!(raw.len(), 1);
    }
}
