//! Turning ReplayGain analysis results into tag edits (docs/TAGGING_PLAN.md T6.2, decision D15).
//! Pure: the analysis itself is `melatonin_audio::loudness`.
//!
//! - Vorbis, FLAC, WavPack (APE), MP3 (`TXXX:`) and MP4 (`----:com.apple.iTunes:`):
//!   `REPLAYGAIN_TRACK_GAIN` ("-6.54 dB"), `_TRACK_PEAK`, `_ALBUM_GAIN`, `_ALBUM_PEAK` and
//!   `REPLAYGAIN_REFERENCE_LOUDNESS` ("-18.00 LUFS").
//! - Opus: `R128_TRACK_GAIN` / `R128_ALBUM_GAIN` as integers (Q7.8 relative to −23 LUFS), no peaks
//!   and no reference tag. Old `REPLAYGAIN_*` tags are removed only on request.
//!
//! Existing spelling is reused (`replaygain_track_gain` keeps its case), like every other edit.
//!
//! STATUS: done and tested for every format.

use crate::tagedit::EditOp;
use crate::tagmodel::{AudioFormat, FileTags, TagKind};

/// The reference loudness tag value.
pub const REFERENCE_VALUE: &str = "-18.00 LUFS";

/// A track's or album's measured values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgValues {
    pub gain_db: f64,
    /// Linear true peak (1.0 = full scale).
    pub peak: f64,
    /// `R128_*_GAIN` for Opus: Q7.8 relative to −23 LUFS.
    pub r128_q78: i32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RgOptions {
    /// Opus only: also remove any `REPLAYGAIN_*` tags (off by default; shown in the preview).
    pub remove_old_replaygain_on_opus: bool,
}

const KEYS: [&str; 5] = [
    "REPLAYGAIN_TRACK_GAIN",
    "REPLAYGAIN_TRACK_PEAK",
    "REPLAYGAIN_ALBUM_GAIN",
    "REPLAYGAIN_ALBUM_PEAK",
    "REPLAYGAIN_REFERENCE_LOUDNESS",
];

/// The id a ReplayGain field has in this kind of tag.
fn native_id(kind: TagKind, key: &str) -> String {
    match kind {
        TagKind::Id3v2 => format!("TXXX:{key}"),
        TagKind::Mp4 => format!("----:com.apple.iTunes:{key}"),
        _ => key.to_owned(),
    }
}

/// The edits that store these results in `tags`. `track` and `album` may each be absent (an album
/// result is only meaningful with the track results, but the caller decides).
pub fn rg_ops(tags: &FileTags, track: Option<RgValues>, album: Option<RgValues>, opts: RgOptions) -> Vec<EditOp> {
    let kind = tags.format.primary_tag();
    let block = tags.block(kind);
    // The spelling already in the file, if any.
    let id_for = |native: String| -> String {
        block
            .and_then(|b| b.entries.iter().find(|e| e.id.eq_ignore_ascii_case(&native)))
            .map_or(native, |e| e.id.clone())
    };
    let set = |native: String, value: String| EditOp::SetValues {
        block: kind,
        id: id_for(native),
        values: vec![value],
    };
    let mut ops = Vec::new();
    if tags.format == AudioFormat::Opus {
        if let Some(t) = track {
            ops.push(set("R128_TRACK_GAIN".into(), t.r128_q78.to_string()));
        }
        if let Some(a) = album {
            ops.push(set("R128_ALBUM_GAIN".into(), a.r128_q78.to_string()));
        }
        if opts.remove_old_replaygain_on_opus
            && let Some(b) = block
        {
            for e in &b.entries {
                if KEYS.iter().any(|k| e.id.eq_ignore_ascii_case(k)) && !ops.iter().any(|o| is_remove_of(o, &e.id)) {
                    ops.push(EditOp::RemoveId {
                        block: kind,
                        id: e.id.clone(),
                    });
                }
            }
        }
        return ops;
    }
    if let Some(t) = track {
        ops.push(set(native_id(kind, KEYS[0]), format!("{:.2} dB", t.gain_db)));
        ops.push(set(native_id(kind, KEYS[1]), format!("{:.6}", t.peak)));
    }
    if let Some(a) = album {
        ops.push(set(native_id(kind, KEYS[2]), format!("{:.2} dB", a.gain_db)));
        ops.push(set(native_id(kind, KEYS[3]), format!("{:.6}", a.peak)));
    }
    if track.is_some() || album.is_some() {
        ops.push(set(native_id(kind, KEYS[4]), REFERENCE_VALUE.into()));
    }
    ops
}

fn is_remove_of(op: &EditOp, id: &str) -> bool {
    matches!(op, EditOp::RemoveId { id: i, .. } if i == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tagedit::apply;
    use crate::tagmodel::{NativeValue, TagBlock};

    fn tags(format: AudioFormat, entries: &[(&str, &str)]) -> FileTags {
        let kind = format.primary_tag();
        let mut b = TagBlock::new(kind);
        for (id, v) in entries {
            b.push_value(id, NativeValue::Text((*v).into()), true);
        }
        FileTags {
            format,
            blocks: vec![b],
            read_only_reason: None,
            preservation_warning: None,
        }
    }

    const T: RgValues = RgValues {
        gain_db: -6.5432,
        peak: 0.987_654_321,
        r128_q78: 1234,
    };
    const A: RgValues = RgValues {
        gain_db: -7.0,
        peak: 1.0,
        r128_q78: -256,
    };

    fn texts(t: &FileTags, id: &str) -> Vec<String> {
        t.texts(t.format.primary_tag(), id)
    }

    #[test]
    fn vorbis_family_gets_the_five_fields() {
        let t = tags(AudioFormat::Flac, &[]);
        let out = apply(&t, &rg_ops(&t, Some(T), Some(A), RgOptions::default())).unwrap();
        assert_eq!(texts(&out, "REPLAYGAIN_TRACK_GAIN"), ["-6.54 dB"]);
        assert_eq!(texts(&out, "REPLAYGAIN_TRACK_PEAK"), ["0.987654"]);
        assert_eq!(texts(&out, "REPLAYGAIN_ALBUM_GAIN"), ["-7.00 dB"]);
        assert_eq!(texts(&out, "REPLAYGAIN_ALBUM_PEAK"), ["1.000000"]);
        assert_eq!(texts(&out, "REPLAYGAIN_REFERENCE_LOUDNESS"), ["-18.00 LUFS"]);
    }

    #[test]
    fn existing_spelling_is_reused() {
        let t = tags(
            AudioFormat::OggVorbis,
            &[("replaygain_track_gain", "1.00 dB"), ("TITLE", "x")],
        );
        let ops = rg_ops(&t, Some(T), None, RgOptions::default());
        let out = apply(&t, &ops).unwrap();
        assert_eq!(out.blocks[0].entries[0].id, "replaygain_track_gain");
        assert_eq!(texts(&out, "replaygain_track_gain"), ["-6.54 dB"]);
        // A track-only analysis leaves album tags alone.
        assert!(texts(&out, "REPLAYGAIN_ALBUM_GAIN").is_empty());
    }

    #[test]
    fn mp3_uses_txxx_and_keeps_description_case() {
        let t = tags(AudioFormat::Mp3, &[("TXXX:replaygain_track_peak", "0.5")]);
        let out = apply(&t, &rg_ops(&t, Some(T), None, RgOptions::default())).unwrap();
        assert_eq!(texts(&out, "TXXX:replaygain_track_peak"), ["0.987654"]);
        assert_eq!(texts(&out, "TXXX:REPLAYGAIN_TRACK_GAIN"), ["-6.54 dB"]);
    }

    #[test]
    fn mp4_uses_itunes_freeform_atoms() {
        let t = tags(AudioFormat::Mp4, &[]);
        let out = apply(&t, &rg_ops(&t, Some(T), Some(A), RgOptions::default())).unwrap();
        assert_eq!(texts(&out, "----:com.apple.iTunes:REPLAYGAIN_ALBUM_GAIN"), ["-7.00 dB"]);
    }

    #[test]
    fn wavpack_uses_ape_items() {
        let t = tags(AudioFormat::WavPack, &[]);
        let out = apply(&t, &rg_ops(&t, Some(T), None, RgOptions::default())).unwrap();
        assert_eq!(texts(&out, "REPLAYGAIN_TRACK_GAIN"), ["-6.54 dB"]);
    }

    #[test]
    fn opus_gets_integer_gains_and_no_peaks() {
        let t = tags(AudioFormat::Opus, &[("REPLAYGAIN_TRACK_GAIN", "-3 dB")]);
        let out = apply(&t, &rg_ops(&t, Some(T), Some(A), RgOptions::default())).unwrap();
        assert_eq!(texts(&out, "R128_TRACK_GAIN"), ["1234"]);
        assert_eq!(texts(&out, "R128_ALBUM_GAIN"), ["-256"]);
        assert!(texts(&out, "REPLAYGAIN_TRACK_PEAK").is_empty());
        assert!(texts(&out, "REPLAYGAIN_REFERENCE_LOUDNESS").is_empty());
        assert_eq!(
            texts(&out, "REPLAYGAIN_TRACK_GAIN"),
            ["-3 dB"],
            "old tags stay unless asked"
        );

        let ops = rg_ops(
            &t,
            Some(T),
            None,
            RgOptions {
                remove_old_replaygain_on_opus: true,
            },
        );
        let out = apply(&t, &ops).unwrap();
        assert!(texts(&out, "REPLAYGAIN_TRACK_GAIN").is_empty());
    }

    #[test]
    fn nothing_analyzed_means_no_edits() {
        let t = tags(AudioFormat::Flac, &[]);
        assert!(rg_ops(&t, None, None, RgOptions::default()).is_empty());
    }
}
