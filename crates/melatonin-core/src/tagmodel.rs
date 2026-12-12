//! The native, format-faithful tag model (docs/TAGGING_PLAN.md T1.1).
//!
//! Unlike [`crate::model::TrackMeta`] (Melatonin's *interpretation* of a file's tags), this keeps what
//! the file actually stores: the exact identifier spelling (`TIT2`, `TXXX:Mood`, `©nam`, `Artist`,
//! `artist`), every value in order (duplicates included), which tag block it lives in, and the
//! pictures (type, description, size and SHA-256, never the bytes). `melatonin-tagedit` reads files
//! into this model and writes [`crate::tagedit::EditOp`]s back. The types are plain serde data, so
//! they are also the future JSON interchange format (TAGGING_SPEC §12).
//!
//! STATUS: types, lookups, image sniffing and semantic comparison are done and tested.

use serde::{Deserialize, Serialize};

/// The audio container/codec of a file. Only formats the tag editor supports (TAGGING_SPEC §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AudioFormat {
    Flac,
    Mp3,
    Mp4,
    OggVorbis,
    Opus,
    WavPack,
}

impl AudioFormat {
    /// From a file extension (case-insensitive). `None` for formats the editor does not handle.
    pub fn from_extension(ext: &str) -> Option<Self> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "flac" => Self::Flac,
            "mp3" => Self::Mp3,
            "m4a" | "mp4" | "m4b" | "alac" => Self::Mp4,
            "ogg" | "oga" => Self::OggVorbis,
            "opus" => Self::Opus,
            "wv" => Self::WavPack,
            _ => return None,
        })
    }

    /// The tag kind the editor writes to by default for this format.
    pub fn primary_tag(self) -> TagKind {
        match self {
            Self::Flac | Self::OggVorbis | Self::Opus => TagKind::Vorbis,
            Self::Mp3 => TagKind::Id3v2,
            Self::Mp4 => TagKind::Mp4,
            Self::WavPack => TagKind::Ape,
        }
    }
}

/// A kind of tag block. The ID3v2 minor version is kept on the [`TagBlock`], not here, so that an
/// edit addresses "the ID3v2 tag" whatever its version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TagKind {
    /// Vorbis comments (FLAC, Ogg Vorbis, Opus). Keys are case-insensitive but their spelling is kept.
    Vorbis,
    /// ID3v2 (MP3; also stray ID3v2 on FLAC, read-only).
    Id3v2,
    /// ID3v1 (fixed fields at the end of an MP3). Read-only in the editor.
    Id3v1,
    /// APEv2 (WavPack; sometimes on MP3). Keys are case-insensitive but their spelling is kept.
    Ape,
    /// MP4 `ilst` atoms.
    Mp4,
}

impl TagKind {
    /// Whether identifiers of this kind compare case-insensitively (Vorbis, APE).
    pub fn case_insensitive_ids(self) -> bool {
        matches!(self, Self::Vorbis | Self::Ape)
    }

    /// Do two identifiers name the same entry in this kind of tag?
    pub fn same_id(self, a: &str, b: &str) -> bool {
        if self.case_insensitive_ids() {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    }

    /// A key for maps/sets: upper-cased for case-insensitive kinds, unchanged otherwise.
    pub fn id_key(self, id: &str) -> String {
        if self.case_insensitive_ids() {
            id.to_ascii_uppercase()
        } else {
            id.to_owned()
        }
    }
}

/// All tags of one file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileTags {
    pub format: AudioFormat,
    pub blocks: Vec<TagBlock>,
    /// Set when the file can be shown but not edited. Every block is then `editable: false`.
    #[serde(default)]
    pub read_only_reason: Option<String>,
    /// Set when saving may lose something the reader could not understand (e.g. damaged tag data
    /// that only a lenient parse could skip). The save preview must show it (TAGGING_SPEC §3.3).
    #[serde(default)]
    pub preservation_warning: Option<String>,
}

/// One tag block (an ID3v2 tag, the Vorbis comment block, the MP4 `ilst`, …).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TagBlock {
    pub kind: TagKind,
    /// ID3v2 minor version (2, 3 or 4); `None` for other kinds.
    pub version: Option<u8>,
    /// In first-appearance order. One entry per identifier spelling.
    pub entries: Vec<NativeEntry>,
    pub pictures: Vec<NativePicture>,
    /// False for blocks the editor must not change (ID3v1, stray ID3v2 on FLAC, formats whose round
    /// trip is not proven, TAGGING_PLAN T1.5).
    pub editable: bool,
}

/// One identifier and all its values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeEntry {
    /// Exact spelling as stored. ID3v2 frames that are not unique by id carry their distinguishing
    /// part: `TXXX:<description>`, `COMM:<lang>:<description>`, `USLT:<lang>:<description>`,
    /// `WXXX:<description>`, `POPM:<email>`. MP4 freeform atoms: `----:<mean>:<name>`.
    pub id: String,
    /// In stored order; duplicates kept.
    pub values: Vec<NativeValue>,
    /// False for binary/unknown frames: shown read-only, always preserved.
    pub editable: bool,
}

/// One stored value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativeValue {
    Text(String),
    /// MP4 `trkn`/`disk`: number and optional total.
    Pair {
        n: u32,
        total: Option<u32>,
    },
    Bool(bool),
    Int(i64),
    /// Data the editor cannot show as text. Only its size and hash are kept.
    Binary {
        len: usize,
        sha256: String,
    },
}

impl NativeValue {
    /// The value as editable text (`None` for binary data).
    pub fn as_text(&self) -> Option<String> {
        match self {
            Self::Text(s) => Some(s.clone()),
            Self::Pair { n, total: Some(t) } => Some(format!("{n}/{t}")),
            Self::Pair { n, total: None } => Some(n.to_string()),
            Self::Bool(b) => Some(if *b { "1".into() } else { "0".into() }),
            Self::Int(i) => Some(i.to_string()),
            Self::Binary { .. } => None,
        }
    }
}

/// An embedded picture. The bytes are not kept in the model; `sha256` identifies them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativePicture {
    /// ID3/FLAC picture type, 0..=20 (3 = front cover). MP4 has no types: always 3 there.
    pub pic_type: u8,
    pub mime: String,
    pub description: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub len: usize,
    /// Lower-case hex SHA-256 of the exact image bytes.
    pub sha256: String,
}

/// An image file next to the music (`cover.jpg`, …): a "virtual" artwork entry (TAGGING_SPEC §9.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtworkFile {
    pub path: std::path::PathBuf,
    pub mime: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub len: u64,
    pub sha256: String,
}

impl FileTags {
    pub fn block(&self, kind: TagKind) -> Option<&TagBlock> {
        self.blocks.iter().find(|b| b.kind == kind)
    }

    pub fn block_mut(&mut self, kind: TagKind) -> Option<&mut TagBlock> {
        self.blocks.iter_mut().find(|b| b.kind == kind)
    }

    /// The values of `id` in the block of `kind` (empty if absent).
    pub fn values<'a>(&'a self, kind: TagKind, id: &'a str) -> Vec<&'a NativeValue> {
        self.block(kind)
            .map(|b| b.entries_for(id).flat_map(|e| e.values.iter()).collect())
            .unwrap_or_default()
    }

    /// The text values of `id` in the block of `kind`.
    pub fn texts(&self, kind: TagKind, id: &str) -> Vec<String> {
        self.values(kind, id)
            .into_iter()
            .filter_map(NativeValue::as_text)
            .collect()
    }

    /// A form of the tags that ignores what may legitimately change on a write without being a
    /// change of content: entry order, id spelling of case-insensitive kinds, and ID3v2 text
    /// encodings (not modelled). Value order and picture order are kept. Used to check that a write
    /// produced exactly the expected tags (TAGGING_PLAN T3.4 step 9).
    pub fn normalized(&self) -> NormalizedTags {
        let mut blocks = std::collections::BTreeMap::new();
        for b in &self.blocks {
            let mut entries = std::collections::BTreeMap::new();
            for e in &b.entries {
                entries
                    .entry(b.kind.id_key(&e.id))
                    .or_insert_with(Vec::new)
                    .extend(e.values.iter().cloned());
            }
            // An identifier with no values does not exist.
            entries.retain(|_, v: &mut Vec<NativeValue>| !v.is_empty());
            let pictures = b
                .pictures
                .iter()
                .map(|p| (p.pic_type, p.description.clone(), p.sha256.clone()))
                .collect();
            blocks.insert(b.kind, (entries, pictures));
        }
        // An empty block and a missing block are the same.
        blocks.retain(|_, (e, p): &mut (_, Vec<_>)| !e.is_empty() || !p.is_empty());
        NormalizedTags(blocks)
    }
}

/// See [`FileTags::normalized`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::type_complexity)]
pub struct NormalizedTags(
    pub  std::collections::BTreeMap<
        TagKind,
        (
            std::collections::BTreeMap<String, Vec<NativeValue>>,
            Vec<(u8, String, String)>,
        ),
    >,
);

impl TagBlock {
    pub fn new(kind: TagKind) -> Self {
        Self {
            kind,
            version: (kind == TagKind::Id3v2).then_some(4),
            entries: Vec::new(),
            pictures: Vec::new(),
            editable: kind != TagKind::Id3v1,
        }
    }

    /// Entries naming `id` (several for case-insensitive kinds with different spellings).
    pub fn entries_for<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a NativeEntry> + 'a {
        self.entries.iter().filter(move |e| self.kind.same_id(&e.id, id))
    }

    /// Append `value` to the entry spelled exactly `id`, creating it (reading helpers use this to
    /// build blocks in stored order).
    pub fn push_value(&mut self, id: &str, value: NativeValue, editable: bool) {
        match self.entries.iter_mut().find(|e| e.id == id) {
            Some(e) => {
                e.values.push(value);
                e.editable &= editable;
            }
            None => self.entries.push(NativeEntry {
                id: id.to_owned(),
                values: vec![value],
                editable,
            }),
        }
    }
}

/// Lower-case hex SHA-256 helper type check: 64 hex digits.
pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Picture type names (ID3v2 APIC / FLAC PICTURE), index = type.
pub const PICTURE_TYPES: [&str; 21] = [
    "Other",
    "File icon",
    "Other file icon",
    "Front cover",
    "Back cover",
    "Leaflet page",
    "Media",
    "Lead artist",
    "Artist",
    "Conductor",
    "Band",
    "Composer",
    "Lyricist",
    "Recording location",
    "During recording",
    "During performance",
    "Video screen capture",
    "Bright coloured fish",
    "Illustration",
    "Band logotype",
    "Publisher logotype",
];

/// Image kind and dimensions from the first bytes, without decoding (PNG, JPEG, GIF, WebP, BMP).
/// Returns (mime, width, height); unknown formats give ("application/octet-stream", None, None).
pub fn sniff_image(bytes: &[u8]) -> (&'static str, Option<u32>, Option<u32>) {
    let be16 = |i: usize| bytes.get(i..i + 2).map(|b| u32::from(u16::from_be_bytes([b[0], b[1]])));
    let le16 = |i: usize| bytes.get(i..i + 2).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])));
    let be32 = |i: usize| {
        bytes
            .get(i..i + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let le32 = |i: usize| {
        bytes
            .get(i..i + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ("image/png", be32(16), be32(20));
    }
    if bytes.starts_with(b"GIF8") {
        return ("image/gif", le16(6), le16(8));
    }
    if bytes.starts_with(b"BM") {
        return ("image/bmp", le32(18), le32(22).map(|h| (h as i32).unsigned_abs()));
    }
    if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let (w, h) = match &bytes[12..16] {
            b"VP8X" => (
                Some(1 + (u32::from(bytes[24]) | u32::from(bytes[25]) << 8 | u32::from(bytes[26]) << 16)),
                Some(1 + (u32::from(bytes[27]) | u32::from(bytes[28]) << 8 | u32::from(bytes[29]) << 16)),
            ),
            b"VP8 " => (le16(26).map(|v| v & 0x3FFF), le16(28).map(|v| v & 0x3FFF)),
            b"VP8L" => {
                let b = le32(21).unwrap_or(0);
                (Some((b & 0x3FFF) + 1), Some(((b >> 14) & 0x3FFF) + 1))
            }
            _ => (None, None),
        };
        return ("image/webp", w, h);
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        // Walk the JPEG markers to the first start-of-frame.
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xFF {
                i += 1;
                continue;
            }
            let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
            if is_sof {
                return ("image/jpeg", be16(i + 7), be16(i + 5));
            }
            if matches!(marker, 0xD0..=0xD9 | 0x01) {
                i += 2;
                continue;
            }
            let Some(len) = be16(i + 2) else { break };
            i += 2 + len as usize;
        }
        return ("image/jpeg", None, None);
    }
    ("application/octet-stream", None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(kind: TagKind, entries: &[(&str, &[&str])]) -> TagBlock {
        let mut b = TagBlock::new(kind);
        for (id, vals) in entries {
            for v in *vals {
                b.push_value(id, NativeValue::Text((*v).into()), true);
            }
        }
        b
    }

    #[test]
    fn lookups_respect_each_kinds_case_rules() {
        let tags = FileTags {
            format: AudioFormat::Flac,
            blocks: vec![block(TagKind::Vorbis, &[("Artist", &["A", "B"]), ("ARTIST", &["C"])])],
            read_only_reason: None,
            preservation_warning: None,
        };
        assert_eq!(tags.texts(TagKind::Vorbis, "artist"), ["A", "B", "C"]);
        let id3 = FileTags {
            format: AudioFormat::Mp3,
            blocks: vec![block(TagKind::Id3v2, &[("TIT2", &["T"])])],
            read_only_reason: None,
            preservation_warning: None,
        };
        assert_eq!(id3.texts(TagKind::Id3v2, "TIT2"), ["T"]);
        assert!(id3.texts(TagKind::Id3v2, "tit2").is_empty(), "ID3 ids are exact");
    }

    #[test]
    fn normalized_ignores_entry_order_and_vorbis_spelling_but_not_value_order() {
        let a = FileTags {
            format: AudioFormat::Flac,
            blocks: vec![block(TagKind::Vorbis, &[("TITLE", &["x"]), ("artist", &["A", "B"])])],
            read_only_reason: None,
            preservation_warning: None,
        };
        let b = FileTags {
            format: AudioFormat::Flac,
            blocks: vec![block(TagKind::Vorbis, &[("ARTIST", &["A", "B"]), ("Title", &["x"])])],
            read_only_reason: None,
            preservation_warning: None,
        };
        assert_eq!(a.normalized(), b.normalized());
        let c = FileTags {
            format: AudioFormat::Flac,
            blocks: vec![block(TagKind::Vorbis, &[("TITLE", &["x"]), ("ARTIST", &["B", "A"])])],
            read_only_reason: None,
            preservation_warning: None,
        };
        assert_ne!(a.normalized(), c.normalized());
        // An empty block equals no block.
        let empty = FileTags {
            format: AudioFormat::Flac,
            blocks: vec![TagBlock::new(TagKind::Ape)],
            read_only_reason: None,
            preservation_warning: None,
        };
        let none = FileTags {
            format: AudioFormat::Flac,
            blocks: vec![],
            read_only_reason: None,
            preservation_warning: None,
        };
        assert_eq!(empty.normalized(), none.normalized());
    }

    #[test]
    fn values_have_a_text_form_except_binary() {
        assert_eq!(NativeValue::Pair { n: 3, total: Some(12) }.as_text().unwrap(), "3/12");
        assert_eq!(NativeValue::Pair { n: 3, total: None }.as_text().unwrap(), "3");
        assert_eq!(NativeValue::Bool(true).as_text().unwrap(), "1");
        assert!(
            NativeValue::Binary {
                len: 3,
                sha256: String::new()
            }
            .as_text()
            .is_none()
        );
    }

    #[test]
    fn image_kinds_and_sizes_are_sniffed() {
        // Minimal PNG header with IHDR 640x480.
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(640u32.to_be_bytes());
        png.extend(480u32.to_be_bytes());
        assert_eq!(sniff_image(&png), ("image/png", Some(640), Some(480)));
        // JPEG: SOI, APP0 (len 16), SOF0 with 100x50.
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16];
        jpg.extend([0u8; 14]);
        jpg.extend([0xFF, 0xC0, 0, 17, 8, 0, 50, 0, 100, 3]);
        jpg.extend([0u8; 12]);
        assert_eq!(sniff_image(&jpg), ("image/jpeg", Some(100), Some(50)));
        assert_eq!(sniff_image(b"nope").0, "application/octet-stream");
    }

    #[test]
    fn formats_come_from_extensions() {
        assert_eq!(AudioFormat::from_extension("FLAC"), Some(AudioFormat::Flac));
        assert_eq!(AudioFormat::from_extension("m4a"), Some(AudioFormat::Mp4));
        assert_eq!(AudioFormat::from_extension("wav"), None);
        assert_eq!(AudioFormat::Mp3.primary_tag(), TagKind::Id3v2);
    }
}
