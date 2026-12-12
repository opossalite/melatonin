//! Tag editing for Melatonin (docs/TAGGING_PLAN.md): native tag reading and writing per format,
//! audio-payload comparison, embedded audio checksums, and the verified per-file save pipeline.
//!
//! This is the only crate allowed to write tags (AGENTS rule 3), and only from
//! [`formats`] on the temp copy that `AppFs::replace_verified` opens. Everything else here only
//! reads. The pure semantics of an edit live in `melatonin_core::tagedit`.
//!
//! STATUS (2026-12-12): formats (read + write, all six), payload comparison (FLAC, MP3, WavPack,
//! Ogg, MP4), decoded comparison, FLAC MD5 check, digests, capability matrix and `save_file` /
//! `save_batch` are implemented and tested on GStreamer-made fixtures. Not built yet: WavPack MD5
//! check (T2.3) and UI (T5). The service wiring is `melatonin-service::{tagedit, verify}`.

pub mod capabilities;
pub mod formats;
pub mod payload;
pub mod pictures;
pub mod save;
pub mod verify;

use std::path::PathBuf;

/// Errors of this crate. Messages are plain language: they end up in the save report.
#[derive(Debug, thiserror::Error)]
pub enum TagEditError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{0} files are not supported by the tag editor")]
    UnsupportedFormat(String),
    #[error("{what} is not possible in this file format")]
    Unsupported { what: String },
    #[error("could not read the tags: {0}")]
    Read(String),
    #[error("could not write the tags: {0}")]
    Write(String),
    #[error(transparent)]
    Apply(#[from] melatonin_core::tagedit::ApplyError),
    #[error("the image {0} changed since it was chosen; choose it again")]
    ImageChanged(PathBuf),
    #[error("could not compare the audio: {0}")]
    Compare(String),
    #[error("could not decode the audio: {0}")]
    Decode(String),
}

pub type Result<T> = std::result::Result<T, TagEditError>;

pub(crate) fn io_err(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> TagEditError {
    let path = path.into();
    move |source| TagEditError::Io { path, source }
}
