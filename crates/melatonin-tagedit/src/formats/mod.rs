//! Native tag reading and writing per format (TAGGING_PLAN T1.2, T3.3), on top of lofty's
//! **format-specific** types. lofty's generic `Tag`/`ItemKey` is never used here: it loses native ids.
//!
//! Reading uses `implicit_conversions(false)`, so `TRACKNUMBER=03/12` stays as stored. A file is
//! read leniently (as players do) and also strictly. If only the lenient read works, the file gets
//! a `preservation_warning`: a write keeps what was read but drops what the lenient reader skipped
//! (damaged frames), and the preview must say so. (Strict mode alone would be too strict: it
//! rejects, e.g., an ID3v1 tag with an empty year, which is common.)
//!
//! MP4: tags are read with `read_properties(false)`. With properties on, lofty 0.26 walks into
//! `trak` and reads a *track-level* `trak.udta.meta.ilst` (as GStreamer's mp4mux writes it) as if
//! it were the movie-level one, and a save then writes a second copy at `moov.udta`. Files with
//! track-level tags are therefore read-only (`mp4::track_level_tags`).
//!
//! Writing ([`write`]) changes only what the ops touch, then calls lofty's `save_to` on the temp
//! copy that `AppFs::replace_verified` opened. This module is the only place allowed to call lofty
//! write APIs (AGENTS rule 3).
//!
//! STATUS: all six formats read and write. Known lofty limitations are listed in
//! docs/TAG_FORMATS.md and pinned by `KNOWN_LIMITATION_` tests.

mod ape;
mod id3;
mod mp4;
mod vorbis;

use std::fs::File;
use std::io::{BufReader, Seek};
use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::AudioFile;
use melatonin_core::tagedit::{EditOp, PictureRef, StagedImage};
use melatonin_core::tagmodel::{AudioFormat, FileTags, TagBlock, TagKind};

use crate::pictures::Pic;
use crate::{Result, TagEditError, io_err};

/// The format of a file, from its extension.
pub fn detect(path: &Path) -> Result<AudioFormat> {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(AudioFormat::from_extension)
        .ok_or_else(|| {
            TagEditError::UnsupportedFormat(
                path.extension()
                    .map(|e| e.to_string_lossy().to_uppercase())
                    .unwrap_or_else(|| "These".into()),
            )
        })
}

fn parse_options(mode: ParsingMode) -> ParseOptions {
    ParseOptions::new()
        .read_properties(false)
        .implicit_conversions(false)
        .read_cover_art(true)
        .parsing_mode(mode)
}

/// A file opened with its lofty type.
#[allow(clippy::large_enum_variant)] // one per open file, short-lived
pub(crate) enum Loaded {
    Flac(lofty::flac::FlacFile),
    Mpeg(lofty::mpeg::MpegFile),
    Mp4(lofty::mp4::Mp4File),
    Vorbis(lofty::ogg::VorbisFile),
    Opus(lofty::ogg::OpusFile),
    WavPack(lofty::wavpack::WavPackFile),
}

impl Loaded {
    fn read(file: &mut File, format: AudioFormat, mode: ParsingMode) -> std::result::Result<Self, String> {
        file.rewind().map_err(|e| e.to_string())?;
        let mut r = BufReader::new(file);
        let o = parse_options(mode);
        let e = |e: lofty::error::FileParseError| e.to_string();
        Ok(match format {
            AudioFormat::Flac => Self::Flac(lofty::flac::FlacFile::read_from(&mut r, o).map_err(e)?),
            AudioFormat::Mp3 => Self::Mpeg(lofty::mpeg::MpegFile::read_from(&mut r, o).map_err(e)?),
            AudioFormat::Mp4 => Self::Mp4(lofty::mp4::Mp4File::read_from(&mut r, o).map_err(e)?),
            AudioFormat::OggVorbis => Self::Vorbis(lofty::ogg::VorbisFile::read_from(&mut r, o).map_err(e)?),
            AudioFormat::Opus => Self::Opus(lofty::ogg::OpusFile::read_from(&mut r, o).map_err(e)?),
            AudioFormat::WavPack => Self::WavPack(lofty::wavpack::WavPackFile::read_from(&mut r, o).map_err(e)?),
        })
    }

    fn blocks(&self) -> Vec<TagBlock> {
        use lofty::ogg::OggPictureStorage;
        let mut out = Vec::new();
        match self {
            Self::Flac(f) => {
                // The PICTURE blocks belong with the Vorbis comments (one "Vorbis" block). Pictures
                // stored inside the comments (METADATA_BLOCK_PICTURE) are rare in FLAC and are not
                // shown; they are kept as they are.
                let empty = lofty::ogg::tag::VorbisComments::default();
                let comments = f.vorbis_comments().unwrap_or(&empty);
                out.push(vorbis::block(comments, f.pictures()));
                if let Some(t) = f.id3v2() {
                    let mut b = id3::block(t);
                    b.editable = false; // stray ID3v2 on FLAC: never edited (strict decoders reject it)
                    out.push(b);
                }
            }
            Self::Vorbis(f) => out.push(vorbis::block(f.vorbis_comments(), f.vorbis_comments().pictures())),
            Self::Opus(f) => out.push(vorbis::block(f.vorbis_comments(), f.vorbis_comments().pictures())),
            Self::Mpeg(f) => {
                if let Some(t) = f.id3v2() {
                    out.push(id3::block(t));
                }
                if let Some(t) = f.ape() {
                    out.push(ape::block(t));
                }
                if let Some(t) = f.id3v1() {
                    out.push(id3::v1_block(t));
                }
            }
            Self::Mp4(f) => {
                if let Some(t) = f.ilst() {
                    out.push(mp4::block(t));
                }
            }
            Self::WavPack(f) => {
                if let Some(t) = f.ape() {
                    out.push(ape::block(t));
                }
                if let Some(t) = f.id3v1() {
                    out.push(id3::v1_block(t));
                }
            }
        }
        out
    }

    /// The pictures of the block `kind`, with their bytes.
    fn pictures(&self, kind: TagKind) -> Vec<Pic> {
        use lofty::ogg::OggPictureStorage;
        match (self, kind) {
            (Self::Flac(f), TagKind::Vorbis) => vorbis::pics(f.pictures()),
            (Self::Vorbis(f), TagKind::Vorbis) => vorbis::pics(f.vorbis_comments().pictures()),
            (Self::Opus(f), TagKind::Vorbis) => vorbis::pics(f.vorbis_comments().pictures()),
            (Self::Mpeg(f), TagKind::Id3v2) => f.id3v2().map(id3::pics).unwrap_or_default(),
            (Self::Flac(f), TagKind::Id3v2) => f.id3v2().map(id3::pics).unwrap_or_default(),
            (Self::Mpeg(f), TagKind::Ape) => f.ape().map(ape::pics).unwrap_or_default(),
            (Self::WavPack(f), TagKind::Ape) => f.ape().map(ape::pics).unwrap_or_default(),
            (Self::Mp4(f), TagKind::Mp4) => f.ilst().map(mp4::pics).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn apply(
        &mut self,
        ops: &[EditOp],
        images: &dyn Fn(&StagedImage) -> Result<Vec<u8>>,
        upgrade_id3v24: bool,
    ) -> Result<()> {
        use lofty::ogg::OggPictureStorage;
        let kinds: std::collections::BTreeSet<TagKind> = ops.iter().map(EditOp::block).collect();
        for kind in kinds {
            match (&mut *self, kind) {
                (Self::Flac(f), TagKind::Vorbis) => {
                    let mut comments = f.vorbis_comments().cloned().unwrap_or_default();
                    vorbis::apply_entries(&mut comments, ops)?;
                    f.set_vorbis_comments(comments);
                    if melatonin_core::tagedit::touches_pictures(ops, kind) {
                        let mut pics = vorbis::pics(f.pictures());
                        crate::pictures::apply_picture_ops(&mut pics, kind, ops, images)?;
                        f.remove_pictures();
                        for p in pics {
                            vorbis::insert(f, p)?;
                        }
                    }
                }
                (Self::Vorbis(f), TagKind::Vorbis) => vorbis::apply_all(f.vorbis_comments_mut(), ops, images)?,
                (Self::Opus(f), TagKind::Vorbis) => vorbis::apply_all(f.vorbis_comments_mut(), ops, images)?,
                (Self::Mpeg(f), TagKind::Id3v2) => {
                    let tag = f.id3v2().cloned().unwrap_or_default();
                    f.set_id3v2(id3::apply(tag, ops, images, upgrade_id3v24)?);
                }
                (Self::Mpeg(f), TagKind::Ape) => {
                    let tag = f.ape().cloned().unwrap_or_default();
                    f.set_ape(ape::apply(tag, ops, images)?);
                }
                (Self::WavPack(f), TagKind::Ape) => {
                    let tag = f.ape().cloned().unwrap_or_default();
                    f.set_ape(ape::apply(tag, ops, images)?);
                }
                (Self::Mp4(f), TagKind::Mp4) => {
                    let tag = f.ilst().cloned().unwrap_or_default();
                    f.set_ilst(mp4::apply(tag, ops, images)?);
                }
                (_, kind) => {
                    return Err(TagEditError::Unsupported {
                        what: format!("editing a {kind:?} tag"),
                    });
                }
            }
        }
        Ok(())
    }

    fn id3v23(&self) -> bool {
        let v = match self {
            Self::Mpeg(f) => f.id3v2().map(|t| t.original_version()),
            _ => None,
        };
        v == Some(lofty::id3::v2::Id3v2Version::V3)
    }

    #[allow(clippy::disallowed_methods)] // the one place tags are written (AGENTS rule 3)
    fn save(&self, file: &mut File, id3v23: bool) -> Result<()> {
        let options = WriteOptions::new()
            .remove_others(false)
            .use_id3v23(id3v23)
            .lossy_text_encoding(false);
        file.rewind().map_err(|e| TagEditError::Write(e.to_string()))?;
        let r = match self {
            Self::Flac(f) => f.save_to(file, options),
            Self::Mpeg(f) => f.save_to(file, options),
            Self::Mp4(f) => f.save_to(file, options),
            Self::Vorbis(f) => f.save_to(file, options),
            Self::Opus(f) => f.save_to(file, options),
            Self::WavPack(f) => f.save_to(file, options),
        };
        r.map_err(|e| TagEditError::Write(e.to_string()))
    }
}

/// Read every tag block of a file (TAGGING_PLAN T1.2).
pub fn read(path: &Path) -> Result<FileTags> {
    let format = detect(path)?;
    let mut f = File::open(path).map_err(io_err(path))?;
    read_from(&mut f, format)
}

/// [`read`] on an open file (the save pipeline re-reads its temp copy this way).
pub fn read_from(file: &mut File, format: AudioFormat) -> Result<FileTags> {
    let lenient = Loaded::read(file, format, ParsingMode::BestAttempt).map_err(TagEditError::Read)?;
    let strict = Loaded::read(file, format, ParsingMode::Strict).err();
    let preservation_warning = strict
        .map(|e| format!("part of the tag data is damaged ({e}); saving keeps what could be read and drops the rest"));
    let mut blocks = lenient.blocks();
    let mut read_only_reason = None;
    if format == AudioFormat::Mp4 && mp4::track_level_tags(file)? {
        read_only_reason = Some(mp4::TRACK_LEVEL_REASON.to_owned());
        for b in &mut blocks {
            b.editable = false;
        }
    }
    Ok(FileTags {
        format,
        blocks,
        read_only_reason,
        preservation_warning,
    })
}

/// The bytes of one embedded picture.
pub fn picture_bytes(path: &Path, kind: TagKind, picture: &PictureRef) -> Result<Vec<u8>> {
    let format = detect(path)?;
    let mut f = File::open(path).map_err(io_err(path))?;
    let loaded = Loaded::read(&mut f, format, ParsingMode::BestAttempt).map_err(TagEditError::Read)?;
    loaded
        .pictures(kind)
        .into_iter()
        .filter(|p| crate::pictures::sha256_hex(&p.data) == picture.sha256)
        .nth(picture.occurrence)
        .map(|p| p.data)
        .ok_or(melatonin_core::tagedit::ApplyError::PictureChanged.into())
}

/// Write `ops` into `file` (the temp copy), changing nothing else (TAGGING_PLAN T3.3).
/// `images` loads a staged image's bytes (normally [`crate::pictures::load_staged`]).
pub fn write(
    file: &mut File,
    format: AudioFormat,
    ops: &[EditOp],
    images: &dyn Fn(&StagedImage) -> Result<Vec<u8>>,
) -> Result<()> {
    write_with(file, format, ops, images, false)
}

/// [`write`], optionally saving an ID3v2.3 tag as ID3v2.4 (`upgrade_id3v24`, profile `id3v23 = "upgrade"`), which
/// is what lets it hold several separate values.
pub fn write_with(
    file: &mut File,
    format: AudioFormat,
    ops: &[EditOp],
    images: &dyn Fn(&StagedImage) -> Result<Vec<u8>>,
    upgrade_id3v24: bool,
) -> Result<()> {
    let mut loaded = Loaded::read(file, format, ParsingMode::BestAttempt).map_err(TagEditError::Write)?;
    if format == AudioFormat::Mp4 && mp4::track_level_tags(file)? {
        return Err(TagEditError::Unsupported {
            what: mp4::TRACK_LEVEL_REASON.into(),
        });
    }
    // Keep ID3v2.3 files at v2.3 (the version is lost once the tag is rebuilt).
    let id3v23 = loaded.id3v23() && !upgrade_id3v24;
    loaded.apply(ops, images, upgrade_id3v24)?;
    loaded.save(file, id3v23)
}

#[cfg(test)]
mod tests;
