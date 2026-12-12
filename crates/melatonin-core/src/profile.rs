//! Metadata profiles (docs/TAGGING_PLAN.md T4.1, T4.2, decision D7).
//!
//! A profile says how a library's tags are read and edited: which fields identify an album, how
//! untagged tracks and singles are handled, how tracks are numbered, where artwork comes from, and
//! which native tag id each *profile field* (`title`, `albumartist`, `edition`, …) has in each tag
//! format. Every key has a default, so a user profile in the config only lists what differs.
//! The implicit profile named `default` reproduces the built-in behavior.
//!
//! STATUS: structure, built-in fields and field resolution done and tested. Grouping honors
//! `signature` (extra fields) and the singles rules. `split_separators` is applied per file by the
//! scanner (`Config::split_rules`). `multi_value` says how the editor WRITES several values per file type.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::grouping::{GroupingOptions, SinglesRules};
use crate::model::TrackMeta;
use crate::tagmodel::{AudioFormat, TagKind};
use crate::text::split_multi;

/// The native ids of one profile field, per tag kind. Missing = the field does not exist there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FieldIds {
    pub vorbis: Option<String>,
    pub id3v2: Option<String>,
    pub mp4: Option<String>,
    pub ape: Option<String>,
}

impl FieldIds {
    pub fn for_kind(&self, kind: TagKind) -> Option<&str> {
        match kind {
            TagKind::Vorbis => self.vorbis.as_deref(),
            TagKind::Id3v2 => self.id3v2.as_deref(),
            TagKind::Mp4 => self.mp4.as_deref(),
            TagKind::Ape => self.ape.as_deref(),
            TagKind::Id3v1 => None,
        }
    }
}

/// Built-in profile fields: (name, vorbis, id3v2, mp4, ape). `None` = not stored in that format.
type BuiltinRow = (&'static str, &'static str, &'static str, &'static str, &'static str);
pub const BUILTIN_FIELDS: &[BuiltinRow] = &[
    ("title", "TITLE", "TIT2", "©nam", "Title"),
    ("artist", "ARTIST", "TPE1", "©ART", "Artist"),
    ("album", "ALBUM", "TALB", "©alb", "Album"),
    ("albumartist", "ALBUMARTIST", "TPE2", "aART", "Album Artist"),
    ("date", "DATE", "TDRC", "©day", "Year"),
    (
        "originaldate",
        "ORIGINALDATE",
        "TDOR",
        "----:com.apple.iTunes:ORIGINALDATE",
        "ORIGINALDATE",
    ),
    ("genre", "GENRE", "TCON", "©gen", "Genre"),
    ("composer", "COMPOSER", "TCOM", "©wrt", "Composer"),
    // The Picard convention: the real list of artists, next to ARTIST holding a joined display string.
    (
        "artists",
        "ARTISTS",
        "TXXX:ARTISTS",
        "----:com.apple.iTunes:ARTISTS",
        "ARTISTS",
    ),
    (
        "albumartists",
        "ALBUMARTISTS",
        "TXXX:ALBUMARTISTS",
        "----:com.apple.iTunes:ALBUMARTISTS",
        "ALBUMARTISTS",
    ),
    (
        "conductor",
        "CONDUCTOR",
        "TPE3",
        "----:com.apple.iTunes:CONDUCTOR",
        "Conductor",
    ),
    ("tracknumber", "TRACKNUMBER", "TRCK", "trkn", "Track"),
    ("discnumber", "DISCNUMBER", "TPOS", "disk", "Disc"),
    ("comment", "COMMENT", "COMM::eng:", "©cmt", "Comment"),
    ("label", "LABEL", "TPUB", "----:com.apple.iTunes:LABEL", "Label"),
    (
        "catalognumber",
        "CATALOGNUMBER",
        "TXXX:CATALOGNUMBER",
        "----:com.apple.iTunes:CATALOGNUMBER",
        "CatalogNumber",
    ),
    ("compilation", "COMPILATION", "TCMP", "cpil", "Compilation"),
    (
        "discsubtitle",
        "DISCSUBTITLE",
        "TSST",
        "----:com.apple.iTunes:DISCSUBTITLE",
        "DiscSubtitle",
    ),
    (
        "releasetype",
        "RELEASETYPE",
        "TXXX:MusicBrainz Album Type",
        "----:com.apple.iTunes:MusicBrainz Album Type",
        "MUSICBRAINZ_ALBUMTYPE",
    ),
    (
        "musicbrainz_albumid",
        "MUSICBRAINZ_ALBUMID",
        "TXXX:MusicBrainz Album Id",
        "----:com.apple.iTunes:MusicBrainz Album Id",
        "MUSICBRAINZ_ALBUMID",
    ),
    (
        "replaygain_track_gain",
        "REPLAYGAIN_TRACK_GAIN",
        "TXXX:REPLAYGAIN_TRACK_GAIN",
        "----:com.apple.iTunes:REPLAYGAIN_TRACK_GAIN",
        "REPLAYGAIN_TRACK_GAIN",
    ),
    (
        "replaygain_track_peak",
        "REPLAYGAIN_TRACK_PEAK",
        "TXXX:REPLAYGAIN_TRACK_PEAK",
        "----:com.apple.iTunes:REPLAYGAIN_TRACK_PEAK",
        "REPLAYGAIN_TRACK_PEAK",
    ),
    (
        "replaygain_album_gain",
        "REPLAYGAIN_ALBUM_GAIN",
        "TXXX:REPLAYGAIN_ALBUM_GAIN",
        "----:com.apple.iTunes:REPLAYGAIN_ALBUM_GAIN",
        "REPLAYGAIN_ALBUM_GAIN",
    ),
    (
        "replaygain_album_peak",
        "REPLAYGAIN_ALBUM_PEAK",
        "TXXX:REPLAYGAIN_ALBUM_PEAK",
        "----:com.apple.iTunes:REPLAYGAIN_ALBUM_PEAK",
        "REPLAYGAIN_ALBUM_PEAK",
    ),
];

fn builtin(name: &str) -> Option<FieldIds> {
    BUILTIN_FIELDS.iter().find(|r| r.0 == name).map(|r| FieldIds {
        vorbis: Some(r.1.into()),
        id3v2: Some(r.2.into()),
        mp4: Some(r.3.into()),
        ape: Some(r.4.into()),
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UntaggedMode {
    /// Untagged tracks form their folder's album (the built-in behavior).
    #[default]
    Folder,
    /// Each untagged track is a single.
    Single,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupingProfile {
    /// Fields that together identify an album. The first two built-ins are `album` and `albumartist`;
    /// any further field (e.g. `date`, `edition`) also has to match.
    pub signature: Vec<String>,
    /// Tracks without an album tag: `"folder"` or `"single"`.
    pub untagged: UntaggedMode,
    /// Untagged tracks in a folder that holds two or more different albums become singles.
    pub conflicting_album_tags_make_singles: bool,
    /// Untagged tracks in a folder with one of these names (case ignored) become singles.
    pub singles_folder_names: Vec<String>,
    /// A group whose tracks all have a release type containing one of these is a single.
    pub single_release_types: Vec<String>,
}

impl Default for GroupingProfile {
    fn default() -> Self {
        Self {
            signature: vec!["album".into(), "albumartist".into()],
            untagged: UntaggedMode::Folder,
            conflicting_album_tags_make_singles: true,
            singles_folder_names: ["singles", "single", "misc", "loose"].map(String::from).to_vec(),
            single_release_types: vec!["single".into()],
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NumberingLayout {
    /// `DISCNUMBER` and `TRACKNUMBER` are separate fields.
    #[default]
    Separate,
    /// One field holds both, as `combined_format` says.
    Combined,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NumberingProfile {
    pub layout: NumberingLayout,
    /// With `layout = "combined"`: `{disc}` and `{track}` are replaced.
    pub combined_format: String,
    /// Zero padding where the format can store text (not MP4 `trkn`).
    pub track_digits: u32,
    pub disc_digits: u32,
    pub include_track_total: bool,
    pub include_disc_total: bool,
    /// Numbering restarts on each disc (false: it continues across discs).
    pub restart_each_disc: bool,
    /// Offer to renumber automatically (false: only when asked).
    pub automatic: bool,
}

impl Default for NumberingProfile {
    fn default() -> Self {
        Self {
            layout: NumberingLayout::Separate,
            combined_format: "{disc}-{track}".into(),
            track_digits: 2,
            disc_digits: 1,
            include_track_total: false,
            include_disc_total: false,
            restart_each_disc: true,
            automatic: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtworkProfile {
    /// Where an album's cover comes from, first match wins: `external:<pattern>`, `embedded:front`, `embedded:any`.
    pub album_sources: Vec<String>,
    /// Where a track's cover comes from; `album` means the album's.
    pub track_sources: Vec<String>,
    /// External artwork file names (without extension) that are shown and editable.
    pub external_patterns: Vec<String>,
    pub external_extensions: Vec<String>,
    /// Rules like `"external:cover.* = embedded:front"`: checked and offered, never applied silently.
    pub sync_rules: Vec<String>,
}

impl Default for ArtworkProfile {
    fn default() -> Self {
        Self {
            album_sources: [
                "external:cover.*",
                "external:folder.*",
                "external:front.*",
                "embedded:front",
                "embedded:any",
            ]
            .map(String::from)
            .to_vec(),
            track_sources: ["embedded:front", "embedded:any", "album"].map(String::from).to_vec(),
            external_patterns: ["cover.*", "folder.*", "front.*", "back.*", "artist.*"]
                .map(String::from)
                .to_vec(),
            external_extensions: ["jpg", "jpeg", "png", "webp"].map(String::from).to_vec(),
            sync_rules: vec![],
        }
    }
}

/// How several values of one field (e.g. two artists) are WRITTEN into a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiValueStyle {
    /// One tag entry per value (repeated `ARTIST=`, NUL-separated ID3v2.4 frame, several MP4 data atoms).
    #[default]
    Separate,
    /// One entry, the values joined by `joined_with`.
    Joined,
    /// A joined entry for simple players plus an `ARTISTS` / `ALBUMARTISTS` list with each value
    /// (the MusicBrainz Picard convention). Only artist and album artist have a list; other fields use `Joined`.
    JoinedWithList,
}

/// What to do with ID3v2.3 files, which cannot store separate values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Id3v23Policy {
    /// Stay ID3v2.3 and use `mp3_v23_style`.
    #[default]
    Keep,
    /// Save the file as ID3v2.4 (and use the `mp3` style). Very old players may not read v2.4.
    Upgrade,
}

/// How the editor writes several values, per file type (docs/UI_FEEDBACK_2026-12-12.md 1.3, 4b).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MultiValueProfile {
    pub flac: MultiValueStyle,
    pub ogg: MultiValueStyle,
    pub opus: MultiValueStyle,
    pub wavpack: MultiValueStyle,
    /// MP3 with ID3v2.4.
    pub mp3: MultiValueStyle,
    pub mp4: MultiValueStyle,
    /// Placed between values for the joined styles.
    pub joined_with: String,
    pub id3v23: Id3v23Policy,
    /// The style of ID3v2.3 files that stay v2.3: `joined` or `joined_with_list` (`separate` counts as `joined`).
    pub mp3_v23_style: MultiValueStyle,
}

impl Default for MultiValueProfile {
    fn default() -> Self {
        Self {
            flac: MultiValueStyle::Separate,
            ogg: MultiValueStyle::Separate,
            opus: MultiValueStyle::Separate,
            wavpack: MultiValueStyle::Separate,
            mp3: MultiValueStyle::Separate,
            mp4: MultiValueStyle::JoinedWithList,
            joined_with: "; ".into(),
            id3v23: Id3v23Policy::Keep,
            mp3_v23_style: MultiValueStyle::JoinedWithList,
        }
    }
}

/// The style to use for one file, after the format's limits are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedStyle {
    pub style: MultiValueStyle,
    /// The file has to become ID3v2.4 to store this style.
    pub upgrade_to_id3v24: bool,
}

impl MultiValueProfile {
    /// The style for a file of `format`; `id3v2_version` is the minor version (3 or 4) of its ID3v2 tag.
    /// A format that cannot store separate values never gets `Separate`.
    pub fn style_for(&self, format: AudioFormat, id3v2_version: Option<u8>) -> ResolvedStyle {
        let plain = |style| ResolvedStyle {
            style,
            upgrade_to_id3v24: false,
        };
        match format {
            AudioFormat::Flac => plain(self.flac),
            AudioFormat::OggVorbis => plain(self.ogg),
            AudioFormat::Opus => plain(self.opus),
            AudioFormat::WavPack => plain(self.wavpack),
            AudioFormat::Mp4 => plain(self.mp4),
            AudioFormat::Mp3 if id3v2_version == Some(3) => match self.id3v23 {
                Id3v23Policy::Upgrade => ResolvedStyle {
                    style: self.mp3,
                    upgrade_to_id3v24: true,
                },
                Id3v23Policy::Keep => plain(match self.mp3_v23_style {
                    MultiValueStyle::Separate => MultiValueStyle::Joined,
                    s => s,
                }),
            },
            AudioFormat::Mp3 => plain(self.mp3),
        }
    }

    /// Join values for the joined styles.
    pub fn join(&self, values: &[String]) -> String {
        values.join(&self.joined_with)
    }

    /// Whether values joined with `joined_with` split into the same list again when read with `separators`.
    pub fn round_trips(&self, separators: &[String]) -> bool {
        let probe = ["A".to_owned(), "B".to_owned()];
        split_multi(&self.join(&probe), separators) == probe
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// Fields shown in the editor's standard section, in order.
    pub editor_fields: Vec<String>,
    /// Fields that belong to the album (edited once for all tracks).
    pub album_fields: Vec<String>,
    /// Fields that belong to a disc.
    pub disc_fields: Vec<String>,
    pub grouping: GroupingProfile,
    /// Separators that split one stored tag value into several when files are read (e.g. `";"`).
    /// Only artist, album artist, genre and composer are split. Empty = keep values as stored.
    pub split_separators: Vec<String>,
    /// How several values are written when saving in the tag editor, per file type.
    pub multi_value: MultiValueProfile,
    pub numbering: NumberingProfile,
    pub artwork: ArtworkProfile,
    /// Profile fields and their native ids. Entries here add to or replace the built-in ones.
    pub fields: BTreeMap<String, FieldIds>,
}

impl Default for Profile {
    fn default() -> Self {
        let l = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect();
        Self {
            editor_fields: l(&[
                "title",
                "artist",
                "album",
                "albumartist",
                "date",
                "genre",
                "composer",
                "tracknumber",
                "discnumber",
                "comment",
            ]),
            album_fields: l(&[
                "album",
                "albumartist",
                "date",
                "genre",
                "label",
                "catalognumber",
                "compilation",
            ]),
            disc_fields: l(&["discsubtitle"]),
            grouping: GroupingProfile::default(),
            split_separators: vec![";".into()],
            multi_value: MultiValueProfile::default(),
            numbering: NumberingProfile::default(),
            artwork: ArtworkProfile::default(),
            fields: BTreeMap::new(),
        }
    }
}

impl Profile {
    /// The native ids of a profile field: the profile's own entry, else the built-in one.
    pub fn field_ids(&self, field: &str) -> Option<FieldIds> {
        self.fields.get(field).cloned().or_else(|| builtin(field))
    }

    /// The native id of `field` in tag kind `kind`, for the editor and the writers.
    pub fn native_id(&self, field: &str, kind: TagKind) -> Option<String> {
        self.field_ids(field)?.for_kind(kind).map(str::to_owned)
    }

    /// All field names this profile knows: the built-in ones and the user's own.
    pub fn field_names(&self) -> Vec<String> {
        let mut v: Vec<String> = BUILTIN_FIELDS.iter().map(|r| r.0.to_owned()).collect();
        for k in self.fields.keys() {
            if !v.contains(k) {
                v.push(k.clone());
            }
        }
        v
    }

    /// The values of a profile field in a track's raw tags (every tag kind, in order). Raw keys are
    /// stored upper-cased, so the lookup is case-insensitive.
    pub fn field_values(&self, meta: &TrackMeta, field: &str) -> Vec<String> {
        let Some(ids) = self.field_ids(field) else {
            return vec![];
        };
        let mut out: Vec<String> = Vec::new();
        for id in [&ids.vorbis, &ids.id3v2, &ids.mp4, &ids.ape].into_iter().flatten() {
            if let Some(v) = meta.raw_tags.get(&id.to_uppercase()) {
                for x in v {
                    if !out.contains(x) {
                        out.push(x.clone());
                    }
                }
            }
        }
        out
    }

    /// The album grouping rules of this profile.
    pub fn grouping_options(&self, compilation_artist: &str) -> GroupingOptions {
        // Signature fields other than the two built-in ones need the track's raw tags.
        let extra = self
            .grouping
            .signature
            .iter()
            .filter(|f| !matches!(f.as_str(), "album" | "albumartist"))
            .map(|f| {
                let ids = self.field_ids(f).unwrap_or_default();
                [ids.vorbis, ids.id3v2, ids.mp4, ids.ape]
                    .into_iter()
                    .flatten()
                    .map(|k| k.to_uppercase())
                    .collect()
            })
            .collect();
        GroupingOptions {
            compilation_artist: compilation_artist.to_owned(),
            singles: SinglesRules {
                untagged_as_single: self.grouping.untagged == UntaggedMode::Single,
                conflicting_album_tags_make_singles: self.grouping.conflicting_album_tags_make_singles,
                folder_names: self.grouping.singles_folder_names.clone(),
                release_types: self.grouping.single_release_types.clone(),
            },
            extra_signature: extra,
            key_salt: String::new(),
        }
    }
}

/// A part of a profile that can be copied to another profile (docs/UI_FEEDBACK_2026-12-12.md 1.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// `split_separators`.
    ReadingTags,
    /// `multi_value`.
    SavingSeveralValues,
    Numbering,
    /// `grouping`.
    Albums,
    Artwork,
    /// `editor_fields`, `album_fields`, `disc_fields` and the custom `fields`.
    EditorFields,
}

impl Section {
    pub const ALL: [Section; 6] = [
        Section::ReadingTags,
        Section::SavingSeveralValues,
        Section::Numbering,
        Section::Albums,
        Section::Artwork,
        Section::EditorFields,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::ReadingTags => "Reading tags",
            Section::SavingSeveralValues => "Saving several values",
            Section::Numbering => "Numbering",
            Section::Albums => "Albums",
            Section::Artwork => "Artwork",
            Section::EditorFields => "Editor fields",
        }
    }
}

/// `dst` with the chosen `sections` taken from `src`; everything else in `dst` stays.
pub fn copy_sections(src: &Profile, dst: &Profile, sections: &[Section]) -> Profile {
    let mut out = dst.clone();
    for s in sections {
        match s {
            Section::ReadingTags => out.split_separators = src.split_separators.clone(),
            Section::SavingSeveralValues => out.multi_value = src.multi_value.clone(),
            Section::Numbering => out.numbering = src.numbering.clone(),
            Section::Albums => out.grouping = src.grouping.clone(),
            Section::Artwork => out.artwork = src.artwork.clone(),
            Section::EditorFields => {
                out.editor_fields = src.editor_fields.clone();
                out.album_fields = src.album_fields.clone();
                out.disc_fields = src.disc_fields.clone();
                out.fields = src.fields.clone();
            }
        }
    }
    out
}

impl Profile {
    /// The whole profile as a TOML table, for `[profiles.<name>]` in the override file. The whole table is
    /// written (not single keys), so what the settings show is what is in effect. It is marked `replace = true`:
    /// a table of the same name in config.toml is then ignored instead of merged, so a field or id removed
    /// in the settings does not come back from there.
    pub fn to_toml_item(&self) -> toml_edit::Item {
        let text = toml::to_string(self).unwrap_or_default();
        let doc = text.parse::<toml_edit::DocumentMut>().unwrap_or_default();
        let mut table = doc.into_table();
        table.insert(crate::config::PROFILE_REPLACE_KEY, toml_edit::value(true));
        // Put the marker first, where a person reading the file sees it.
        table.sort_values_by(|a, _, b, _| {
            (b.get() == crate::config::PROFILE_REPLACE_KEY).cmp(&(a.get() == crate::config::PROFILE_REPLACE_KEY))
        });
        toml_edit::Item::Table(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(raw: &[(&str, &str)]) -> TrackMeta {
        let mut m = TrackMeta::default();
        for (k, v) in raw {
            m.raw_tags.entry((*k).to_owned()).or_default().push((*v).to_owned());
        }
        m
    }

    #[test]
    fn built_in_fields_resolve_in_every_tag_kind() {
        let p = Profile::default();
        assert_eq!(p.native_id("title", TagKind::Mp4).as_deref(), Some("©nam"));
        assert_eq!(p.native_id("albumartist", TagKind::Id3v2).as_deref(), Some("TPE2"));
        assert_eq!(p.native_id("nope", TagKind::Vorbis), None);
        assert_eq!(p.native_id("title", TagKind::Id3v1), None);
        // Each built-in has all four ids.
        for r in BUILTIN_FIELDS {
            assert!(
                p.field_ids(r.0).is_some_and(|f| f.vorbis.is_some() && f.mp4.is_some()),
                "{}",
                r.0
            );
        }
    }

    #[test]
    fn values_come_from_whichever_tag_kind_has_them() {
        let p = Profile::default();
        assert_eq!(p.field_values(&meta(&[("TITLE", "a")]), "title"), ["a"]);
        assert_eq!(p.field_values(&meta(&[("TIT2", "b")]), "title"), ["b"]);
        assert_eq!(p.field_values(&meta(&[("©NAM", "c")]), "title"), ["c"]);
        assert_eq!(
            p.field_values(&meta(&[("TXXX:CATALOGNUMBER", "X1")]), "catalognumber"),
            ["X1"]
        );
        assert_eq!(
            p.field_values(
                &meta(&[("----:COM.APPLE.ITUNES:MUSICBRAINZ ALBUM TYPE", "Single")]),
                "releasetype"
            ),
            ["Single"]
        );
        assert!(p.field_values(&meta(&[]), "title").is_empty());
    }

    #[test]
    fn user_fields_extend_and_override_the_built_ins() {
        let mut p = Profile::default();
        p.fields.insert(
            "edition".into(),
            FieldIds {
                vorbis: Some("EDITION".into()),
                id3v2: Some("TXXX:Edition".into()),
                ..Default::default()
            },
        );
        p.fields.insert(
            "title".into(),
            FieldIds {
                vorbis: Some("TRACKTITLE".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            p.field_values(&meta(&[("TXXX:EDITION", "Deluxe")]), "edition"),
            ["Deluxe"]
        );
        assert_eq!(p.native_id("title", TagKind::Vorbis).as_deref(), Some("TRACKTITLE"));
        assert_eq!(
            p.native_id("title", TagKind::Mp4),
            None,
            "an override replaces the whole entry"
        );
        assert!(p.field_names().contains(&"edition".to_string()));
    }

    #[test]
    fn a_partial_profile_inherits_the_rest() {
        let p: Profile = toml::from_str("[grouping]\nuntagged = \"single\"\n[numbering]\ntrack_digits = 3\n").unwrap();
        assert_eq!(p.grouping.untagged, UntaggedMode::Single);
        assert_eq!(p.grouping.signature, ["album", "albumartist"]);
        assert_eq!((p.numbering.track_digits, p.numbering.disc_digits), (3, 1));
        assert_eq!(p.editor_fields.len(), 10);
    }

    #[test]
    fn grouping_options_carry_extra_signature_fields_and_singles_rules() {
        let mut p = Profile::default();
        p.grouping.signature.push("date".into());
        p.grouping.untagged = UntaggedMode::Single;
        let o = p.grouping_options("VA");
        assert_eq!(o.compilation_artist, "VA");
        assert!(o.singles.untagged_as_single);
        assert_eq!(o.extra_signature.len(), 1);
        assert!(o.extra_signature[0].contains(&"TDRC".to_owned()));
    }

    #[test]
    fn multi_value_style_respects_format_limits() {
        let mv = MultiValueProfile::default();
        let s = mv.style_for(AudioFormat::Flac, None);
        assert_eq!(s.style, MultiValueStyle::Separate);
        assert_eq!(
            mv.style_for(AudioFormat::Mp4, None).style,
            MultiValueStyle::JoinedWithList
        );
        assert_eq!(mv.style_for(AudioFormat::Mp3, Some(4)).style, MultiValueStyle::Separate);
        // ID3v2.3 never gets separate values; it stays v2.3 by default.
        let v23 = mv.style_for(AudioFormat::Mp3, Some(3));
        assert_eq!(v23.style, MultiValueStyle::JoinedWithList);
        assert!(!v23.upgrade_to_id3v24);
        let plain = MultiValueProfile {
            mp3_v23_style: MultiValueStyle::Separate,
            ..MultiValueProfile::default()
        };
        assert_eq!(
            plain.style_for(AudioFormat::Mp3, Some(3)).style,
            MultiValueStyle::Joined
        );
        // Upgrading saves the file as v2.4 with the MP3 style.
        let up = MultiValueProfile {
            id3v23: Id3v23Policy::Upgrade,
            ..MultiValueProfile::default()
        };
        let r = up.style_for(AudioFormat::Mp3, Some(3));
        assert_eq!((r.style, r.upgrade_to_id3v24), (MultiValueStyle::Separate, true));
    }

    #[test]
    fn joined_values_must_split_again() {
        let mv = MultiValueProfile::default();
        assert!(mv.round_trips(&[";".into()]));
        assert!(mv.round_trips(&["; ".into()]));
        assert!(!mv.round_trips(&[" / ".into()]));
        assert!(!mv.round_trips(&[]));
        assert_eq!(mv.join(&["aldn".into(), "glaive".into()]), "aldn; glaive");
    }

    #[test]
    fn a_profile_with_only_some_keys_uses_defaults_for_the_rest() {
        let p: Profile = toml::from_str("[multi_value]\nmp3 = \"joined\"\n").unwrap();
        assert_eq!(p.multi_value.mp3, MultiValueStyle::Joined);
        assert_eq!(p.multi_value.flac, MultiValueStyle::Separate);
        assert_eq!(p.split_separators, [";"]);
    }

    #[test]
    fn copying_sections_replaces_only_those_sections() {
        let mut src = Profile {
            split_separators: vec![" / ".into()],
            ..Profile::default()
        };
        src.numbering.track_digits = 3;
        src.multi_value.mp3 = MultiValueStyle::Joined;
        let mut dst = Profile::default();
        dst.numbering.automatic = false;
        let out = copy_sections(&src, &dst, &[Section::ReadingTags, Section::Numbering]);
        assert_eq!(out.split_separators, [" / "]);
        assert_eq!(out.numbering.track_digits, 3);
        assert_eq!(out.multi_value, dst.multi_value, "not copied");
        let all = copy_sections(&src, &dst, &Section::ALL);
        assert_eq!(all, src);
    }

    #[test]
    fn a_profile_survives_the_trip_through_its_toml_table() {
        let mut p = Profile {
            split_separators: vec![";".into(), " & ".into()],
            ..Profile::default()
        };
        p.multi_value.mp4 = MultiValueStyle::Joined;
        p.multi_value.id3v23 = Id3v23Policy::Upgrade;
        p.numbering.layout = NumberingLayout::Combined;
        p.fields.insert(
            "edition".into(),
            FieldIds {
                vorbis: Some("EDITION".into()),
                ..FieldIds::default()
            },
        );
        let item = p.to_toml_item();
        let mut doc = toml_edit::DocumentMut::new();
        doc["profiles"] = toml_edit::Item::Table(toml_edit::Table::new());
        doc["profiles"]["x"] = item;
        let back: toml::Table = toml::from_str(&doc.to_string()).unwrap();
        let q: Profile = back["profiles"]["x"].clone().try_into().unwrap();
        assert_eq!(q, p);
    }
}
