//! Human-readable labels for native tag identifiers (TAGGING_SPEC §3.2, TAGGING_PLAN T1.3).
//! Presentation only: the editor always shows the native id too, and unknown ids simply have no
//! label.
//!
//! STATUS: done (common ids of every tag kind). Extend the tables as needed.

use crate::tagmodel::TagKind;

const ID3V2: &[(&str, &str)] = &[
    ("TIT1", "Grouping"),
    ("TIT2", "Title"),
    ("TIT3", "Subtitle"),
    ("TPE1", "Artist"),
    ("TPE2", "Album artist"),
    ("TPE3", "Conductor"),
    ("TPE4", "Remixer"),
    ("TALB", "Album"),
    ("TRCK", "Track number"),
    ("TPOS", "Disc number"),
    ("TCON", "Genre"),
    ("TCOM", "Composer"),
    ("TEXT", "Lyricist"),
    ("TYER", "Year (ID3v2.3)"),
    ("TDAT", "Date (ID3v2.3)"),
    ("TDRC", "Recording date"),
    ("TDRL", "Release date"),
    ("TDOR", "Original release date"),
    ("TORY", "Original release year (ID3v2.3)"),
    ("TBPM", "BPM"),
    ("TKEY", "Initial key"),
    ("TLAN", "Language"),
    ("TPUB", "Label / publisher"),
    ("TCOP", "Copyright"),
    ("TENC", "Encoded by"),
    ("TSSE", "Encoder settings"),
    ("TSRC", "ISRC"),
    ("TMED", "Media type"),
    ("TSOA", "Album sort order"),
    ("TSOP", "Artist sort order"),
    ("TSOT", "Title sort order"),
    ("TSO2", "Album artist sort order"),
    ("TCMP", "Compilation (iTunes)"),
    ("TSST", "Disc subtitle"),
    ("TMOO", "Mood"),
    ("TLEN", "Length (ms)"),
    ("APIC", "Picture"),
    ("COMM", "Comment"),
    ("USLT", "Lyrics"),
    ("SYLT", "Synchronised lyrics"),
    ("TXXX", "User text"),
    ("WXXX", "User URL"),
    ("POPM", "Rating / play count"),
    ("PRIV", "Private data"),
    ("UFID", "Unique file identifier"),
    ("RVA2", "Relative volume adjustment"),
    ("GEOB", "Embedded object"),
    ("CHAP", "Chapter"),
    ("CTOC", "Table of contents"),
];

/// Vorbis comments and APEv2 share most field names (case-insensitive).
const VORBIS_APE: &[(&str, &str)] = &[
    ("TITLE", "Title"),
    ("SUBTITLE", "Subtitle"),
    ("ARTIST", "Artist"),
    ("ALBUMARTIST", "Album artist"),
    ("ALBUM ARTIST", "Album artist"),
    ("ALBUM", "Album"),
    ("TRACKNUMBER", "Track number"),
    ("TRACK", "Track number"),
    ("TRACKTOTAL", "Total tracks"),
    ("TOTALTRACKS", "Total tracks"),
    ("DISCNUMBER", "Disc number"),
    ("DISC", "Disc number"),
    ("DISCTOTAL", "Total discs"),
    ("TOTALDISCS", "Total discs"),
    ("DISCSUBTITLE", "Disc subtitle"),
    ("DATE", "Date"),
    ("YEAR", "Year"),
    ("ORIGINALDATE", "Original release date"),
    ("ORIGINALYEAR", "Original release year"),
    ("GENRE", "Genre"),
    ("COMPOSER", "Composer"),
    ("LYRICIST", "Lyricist"),
    ("CONDUCTOR", "Conductor"),
    ("PERFORMER", "Performer"),
    ("COMMENT", "Comment"),
    ("DESCRIPTION", "Description"),
    ("LYRICS", "Lyrics"),
    ("UNSYNCEDLYRICS", "Lyrics"),
    ("LABEL", "Label"),
    ("PUBLISHER", "Publisher"),
    ("CATALOGNUMBER", "Catalogue number"),
    ("BARCODE", "Barcode"),
    ("ISRC", "ISRC"),
    ("COPYRIGHT", "Copyright"),
    ("ENCODER", "Encoder"),
    ("ENCODED-BY", "Encoded by"),
    ("COMPILATION", "Compilation"),
    ("RELEASETYPE", "Release type"),
    ("RELEASESTATUS", "Release status"),
    ("MEDIA", "Media"),
    ("BPM", "BPM"),
    ("MOOD", "Mood"),
    ("GROUPING", "Grouping"),
    ("ALBUMSORT", "Album sort order"),
    ("ARTISTSORT", "Artist sort order"),
    ("ALBUMARTISTSORT", "Album artist sort order"),
    ("TITLESORT", "Title sort order"),
    ("MUSICBRAINZ_ALBUMID", "MusicBrainz release ID"),
    ("MUSICBRAINZ_RELEASEGROUPID", "MusicBrainz release group ID"),
    ("MUSICBRAINZ_TRACKID", "MusicBrainz recording ID"),
    ("MUSICBRAINZ_RELEASETRACKID", "MusicBrainz track ID"),
    ("MUSICBRAINZ_ARTISTID", "MusicBrainz artist ID"),
    ("MUSICBRAINZ_ALBUMARTISTID", "MusicBrainz album artist ID"),
    ("MUSICBRAINZ_ALBUMTYPE", "MusicBrainz release type"),
    ("REPLAYGAIN_TRACK_GAIN", "ReplayGain track gain"),
    ("REPLAYGAIN_TRACK_PEAK", "ReplayGain track peak"),
    ("REPLAYGAIN_ALBUM_GAIN", "ReplayGain album gain"),
    ("REPLAYGAIN_ALBUM_PEAK", "ReplayGain album peak"),
    ("REPLAYGAIN_REFERENCE_LOUDNESS", "ReplayGain reference loudness"),
    ("R128_TRACK_GAIN", "R128 track gain (Opus)"),
    ("R128_ALBUM_GAIN", "R128 album gain (Opus)"),
    ("METADATA_BLOCK_PICTURE", "Picture"),
    ("COVER ART (FRONT)", "Front cover"),
];

const MP4: &[(&str, &str)] = &[
    ("©nam", "Title"),
    ("©ART", "Artist"),
    ("aART", "Album artist"),
    ("©alb", "Album"),
    ("trkn", "Track number"),
    ("disk", "Disc number"),
    ("©day", "Date"),
    ("©gen", "Genre"),
    ("gnre", "Genre (ID3 index)"),
    ("©wrt", "Composer"),
    ("©cmt", "Comment"),
    ("©lyr", "Lyrics"),
    ("©grp", "Grouping"),
    ("©too", "Encoder"),
    ("cprt", "Copyright"),
    ("cpil", "Compilation"),
    ("pgap", "Gapless playback"),
    ("tmpo", "BPM"),
    ("covr", "Picture"),
    ("soal", "Album sort order"),
    ("soar", "Artist sort order"),
    ("soaa", "Album artist sort order"),
    ("sonm", "Title sort order"),
    ("desc", "Description"),
    ("rtng", "Advisory rating"),
    ("stik", "Media kind"),
];

/// Label for `id` in a tag of `kind`. ID3v2 ids with a qualifier (`TXXX:Mood`, `COMM:eng:`) use
/// the frame part; MP4 freeform atoms (`----:com.apple.iTunes:NAME`) and ID3 `TXXX:NAME` fall back to
/// the Vorbis table for NAME.
pub fn label(kind: TagKind, id: &str) -> Option<&'static str> {
    let find = |table: &[(&str, &'static str)], key: &str, ci: bool| {
        table
            .iter()
            .find(|(k, _)| if ci { k.eq_ignore_ascii_case(key) } else { *k == key })
            .map(|(_, l)| *l)
    };
    match kind {
        TagKind::Vorbis | TagKind::Ape => find(VORBIS_APE, id, true),
        TagKind::Id3v2 => match id.split_once(':') {
            Some(("TXXX", name)) => find(VORBIS_APE, name, true).or(find(ID3V2, "TXXX", false)),
            Some((frame, _)) => find(ID3V2, frame, false),
            None => find(ID3V2, id, false),
        },
        TagKind::Mp4 => match id.strip_prefix("----:").and_then(|r| r.rsplit_once(':')) {
            Some((_, name)) => find(VORBIS_APE, name, true),
            None => find(MP4, id, false),
        },
        TagKind::Id3v1 => find(VORBIS_APE, id, true),
    }
}

/// Name of an ID3/FLAC picture type.
pub fn picture_type_label(t: u8) -> &'static str {
    crate::tagmodel::PICTURE_TYPES
        .get(usize::from(t))
        .copied()
        .unwrap_or("Unknown")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_by_kind() {
        assert_eq!(label(TagKind::Id3v2, "TPE2"), Some("Album artist"));
        assert_eq!(label(TagKind::Id3v2, "tpe2"), None, "ID3 ids are exact");
        assert_eq!(
            label(TagKind::Id3v2, "TXXX:replaygain_track_gain"),
            Some("ReplayGain track gain")
        );
        assert_eq!(label(TagKind::Id3v2, "TXXX:ERA"), Some("User text"));
        assert_eq!(label(TagKind::Id3v2, "COMM:eng:"), Some("Comment"));
        assert_eq!(label(TagKind::Vorbis, "albumartist"), Some("Album artist"));
        assert_eq!(label(TagKind::Mp4, "©nam"), Some("Title"));
        assert_eq!(
            label(TagKind::Mp4, "----:com.apple.iTunes:MusicBrainz Album Type"),
            None
        );
        assert_eq!(label(TagKind::Mp4, "----:com.apple.iTunes:ISRC"), Some("ISRC"));
        assert_eq!(label(TagKind::Vorbis, "CUSTOM_RATING"), None);
        assert_eq!(picture_type_label(3), "Front cover");
        assert_eq!(picture_type_label(99), "Unknown");
    }
}
