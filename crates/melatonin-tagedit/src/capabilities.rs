//! What each format × tag kind can store (TAGGING_PLAN T1.4). Mirrored, with the limitations, in
//! `docs/TAG_FORMATS.md`; a test keeps the two in step.
//!
//! The editor uses this to decide what to offer (e.g. no picture description field for MP4, no
//! second value for an ID3v2.3 text frame), and the issue detector to explain what a format can't
//! do. `melatonin_core::tagedit::apply` enforces the same limits.
//!
//! STATUS: done for the six formats. `editable` reflects the T1.5 round-trip results.

use melatonin_core::tagmodel::{AudioFormat, TagKind};

/// How track/disc numbers are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberingRepr {
    /// `TRACKNUMBER`/`TRACKTOTAL` (or `n/t`) as free text.
    VorbisText,
    /// `TRCK`/`TPOS` text, `n` or `n/t`.
    Id3Text,
    /// `trkn`/`disk`: binary (number, total) pairs. No text, no leading zeros, no ranges.
    Mp4Pair,
    /// `Track`/`Disc` text, `n` or `n/t`.
    ApeText,
    /// ID3v1: a single byte, read-only here.
    Id3v1Byte,
}

/// How ReplayGain values are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayGainRepr {
    /// `REPLAYGAIN_TRACK_GAIN` etc. as Vorbis comments.
    VorbisTags,
    /// `TXXX:REPLAYGAIN_*` frames.
    Id3Txxx,
    /// `----:com.apple.iTunes:REPLAYGAIN_*` freeform atoms.
    Mp4Freeform,
    /// `R128_TRACK_GAIN`/`R128_ALBUM_GAIN`: Q7.8 integers relative to −23 LUFS, no peaks.
    OpusR128,
    /// `REPLAYGAIN_*` APE items.
    ApeTags,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// Any field name may be added (TXXX / freeform / custom keys).
    pub arbitrary_ids: bool,
    /// A field may hold several values.
    pub multi_value: bool,
    /// The same value may appear twice in one field.
    pub duplicate_values: bool,
    /// The spelling (case) of field names is kept on write.
    pub case_preserved: bool,
    /// Fields the editor does not understand survive a write.
    pub unknown_preserved: bool,
    pub pictures: bool,
    pub multiple_pictures: bool,
    pub picture_descriptions: bool,
    /// Pictures carry a type (front, back, …).
    pub picture_types: bool,
    /// The format stores a checksum of the audio that can be verified.
    pub embedded_audio_checksum: bool,
    pub numbering: NumberingRepr,
    pub replaygain: ReplayGainRepr,
    /// The tag can be written (T1.5 passed for it).
    pub editable: bool,
}

/// The tag kinds a format can carry, primary first.
pub fn tag_kinds(f: AudioFormat) -> &'static [TagKind] {
    match f {
        AudioFormat::Flac => &[TagKind::Vorbis, TagKind::Id3v2],
        AudioFormat::OggVorbis | AudioFormat::Opus => &[TagKind::Vorbis],
        AudioFormat::Mp3 => &[TagKind::Id3v2, TagKind::Ape, TagKind::Id3v1],
        AudioFormat::Mp4 => &[TagKind::Mp4],
        AudioFormat::WavPack => &[TagKind::Ape, TagKind::Id3v1],
    }
}

/// The capabilities of tag `k` in format `f`. `id3_version` matters only for ID3v2 (3 or 4).
pub fn capabilities(f: AudioFormat, k: TagKind, id3_version: Option<u8>) -> Capabilities {
    let base = Capabilities {
        arbitrary_ids: true,
        multi_value: true,
        duplicate_values: true,
        case_preserved: true,
        unknown_preserved: true,
        pictures: true,
        multiple_pictures: true,
        picture_descriptions: true,
        picture_types: true,
        embedded_audio_checksum: matches!(f, AudioFormat::Flac),
        numbering: NumberingRepr::VorbisText,
        replaygain: ReplayGainRepr::None,
        editable: true,
    };
    match k {
        TagKind::Vorbis => Capabilities {
            replaygain: if f == AudioFormat::Opus {
                ReplayGainRepr::OpusR128
            } else {
                ReplayGainRepr::VorbisTags
            },
            ..base
        },
        TagKind::Id3v2 => Capabilities {
            // v2.3 has no multi-value text frames (lofty would join with '/').
            multi_value: id3_version != Some(3),
            numbering: NumberingRepr::Id3Text,
            replaygain: ReplayGainRepr::Id3Txxx,
            // A stray ID3v2 tag on FLAC is shown, never written.
            editable: f != AudioFormat::Flac,
            ..base
        },
        TagKind::Mp4 => Capabilities {
            picture_descriptions: false,
            picture_types: false,
            numbering: NumberingRepr::Mp4Pair,
            replaygain: ReplayGainRepr::Mp4Freeform,
            ..base
        },
        TagKind::Ape => Capabilities {
            // APE keys are unique: one picture per type.
            multiple_pictures: false,
            numbering: NumberingRepr::ApeText,
            replaygain: ReplayGainRepr::ApeTags,
            case_preserved: true,
            ..base
        },
        TagKind::Id3v1 => Capabilities {
            arbitrary_ids: false,
            multi_value: false,
            duplicate_values: false,
            unknown_preserved: false,
            pictures: false,
            multiple_pictures: false,
            picture_descriptions: false,
            picture_types: false,
            numbering: NumberingRepr::Id3v1Byte,
            replaygain: ReplayGainRepr::None,
            editable: false,
            ..base
        },
    }
}

pub const ALL_FORMATS: [AudioFormat; 6] = [
    AudioFormat::Flac,
    AudioFormat::Mp3,
    AudioFormat::Mp4,
    AudioFormat::OggVorbis,
    AudioFormat::Opus,
    AudioFormat::WavPack,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_format_has_a_primary_editable_tag() {
        for f in ALL_FORMATS {
            let kinds = tag_kinds(f);
            assert_eq!(kinds[0], f.primary_tag(), "{f:?}");
            assert!(capabilities(f, kinds[0], Some(4)).editable, "{f:?}");
            for k in kinds {
                let _ = capabilities(f, *k, Some(3));
            }
        }
    }

    #[test]
    fn the_doc_lists_every_format() {
        let doc = include_str!("../../../docs/TAG_FORMATS.md");
        for name in ["FLAC", "MP3", "MP4", "Ogg Vorbis", "Opus", "WavPack"] {
            assert!(
                doc.contains(&format!("| {name} ")),
                "TAG_FORMATS.md does not list {name}"
            );
        }
        for limitation in [
            "KNOWN_LIMITATION_vorbis_tracknumber_spelling_is_upper_cased",
            "trak.udta",
        ] {
            assert!(doc.contains(limitation), "TAG_FORMATS.md does not mention {limitation}");
        }
    }

    #[test]
    fn mp4_pictures_have_no_type_or_description() {
        let c = capabilities(AudioFormat::Mp4, TagKind::Mp4, None);
        assert!(!c.picture_types && !c.picture_descriptions);
        assert_eq!(c.numbering, NumberingRepr::Mp4Pair);
    }
}
