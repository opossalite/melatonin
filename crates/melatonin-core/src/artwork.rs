//! Cover-file selection rules (spec §6). The I/O (listing a directory, reading embedded
//! art) lives in `melatonin-library::artwork`. These functions only decide.
//!
//! Album artwork precedence: user override → cover file in album dir → embedded art of
//! the album's tracks (first track in album order that has any) → placeholder.
//! Now-playing precedence: track's embedded art → album artwork → placeholder.
//!
//! Cover file precedence (deterministic, documented in default_config.toml):
//!   1. name rank: position of the stem in `cover_names` (cover < folder < front < album)
//!   2. extension rank: position in `cover_extensions` (jpg < jpeg < png < webp …)
//!   3. exact-case stem match before other casing (`cover.jpg` before `Cover.jpg`)
//!   4. byte-wise file name order as final tie-breaker.
//!
//! With the defaults, `cover.jpg` beats `cover.png`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Pick the best cover file among `files` (file names within one directory).
pub fn choose_cover_file<'a>(
    files: impl IntoIterator<Item = &'a OsStr>,
    names: &[String],
    extensions: &[String],
) -> Option<&'a OsStr> {
    files
        .into_iter()
        .filter_map(|f| rank(f, names, extensions).map(|r| (r, f)))
        .min_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.as_encoded_bytes().cmp(b.1.as_encoded_bytes()))
        })
        .map(|(_, f)| f)
}

fn rank(file: &OsStr, names: &[String], extensions: &[String]) -> Option<(usize, usize, bool)> {
    let p = Path::new(file);
    let stem = p.file_stem()?.to_str()?;
    let ext = p.extension()?.to_str()?;
    let name_rank = names.iter().position(|n| n.eq_ignore_ascii_case(stem))?;
    let ext_rank = extensions.iter().position(|e| e.eq_ignore_ascii_case(ext))?;
    let inexact_case = stem != names[name_rank] || ext != extensions[ext_rank];
    Some((name_rank, ext_rank, inexact_case))
}

/// Where the album cover is looked for, in order: the album directory, then (for
/// multi-disc albums stored in disc folders) each disc directory in sorted order.
pub fn cover_search_dirs(album_dir: &Path, track_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = vec![album_dir.to_path_buf()];
    let mut others: Vec<PathBuf> = track_dirs
        .iter()
        .filter(|d| d.as_path() != album_dir)
        .cloned()
        .collect();
    others.sort();
    others.dedup();
    dirs.extend(others);
    dirs
}

/// Which artwork source resolved (shown in the UI tooltip and used for caching keys).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ArtworkSource {
    Override(PathBuf),
    File(PathBuf),
    /// Embedded picture in this audio file.
    Embedded(PathBuf),
    Placeholder,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LibraryConfig;

    fn pick(files: &[&str]) -> Option<String> {
        let c = LibraryConfig::default();
        choose_cover_file(files.iter().map(OsStr::new), &c.cover_names, &c.cover_extensions)
            .map(|s| s.to_string_lossy().into_owned())
    }

    #[test]
    fn precedence() {
        assert_eq!(pick(&["cover.png", "cover.jpg"]).as_deref(), Some("cover.jpg"));
        assert_eq!(pick(&["folder.jpg", "cover.png"]).as_deref(), Some("cover.png"));
        assert_eq!(pick(&["Cover.JPG", "cover.jpg"]).as_deref(), Some("cover.jpg"));
        assert_eq!(pick(&["COVER.jpg", "Cover.jpg"]).as_deref(), Some("COVER.jpg"));
        assert_eq!(pick(&["back.jpg", "01.flac"]), None);
        assert_eq!(pick(&["cover.txt"]), None);
    }
}
