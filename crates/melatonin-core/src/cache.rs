//! The regenerable cache (`$XDG_CACHE_HOME/melatonin`) and how to clear it (Settings → Advanced, B1.5).
//!
//! Cleared: resized cover images, found lyrics, seek-bar waveforms. **Not** cleared: logs, the library database,
//! playlists, settings, and of course your music. Everything cleared is made again when needed.
//!
//! STATUS: done and tested.

use std::path::{Path, PathBuf};

use crate::fs_safety::{AppFs, SafetyError};
use crate::paths::AppPaths;

/// One kind of cached data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKind {
    pub label: &'static str,
    /// What it is and what happens after it is cleared, in plain words.
    pub description: &'static str,
    pub dir: PathBuf,
}

/// Everything "Clear caches" deletes.
pub fn kinds(paths: &AppPaths) -> Vec<CacheKind> {
    vec![
        CacheKind {
            label: "Cover images",
            description: "Resized album covers for the album grid, the playback bar and the side panel. They are made again from the covers in your music folders.",
            dir: paths.artwork_cache_dir(),
        },
        CacheKind {
            label: "Lyrics",
            description: "Lyrics already found online, so songs are not searched for again. They are searched for again the next time a song plays.",
            dir: paths.lyrics_cache_dir(),
        },
        CacheKind {
            label: "Waveforms",
            description: "The seek bar's waveform of each song. Each one is rebuilt in the background the first time a song plays.",
            dir: paths.waveform_cache_dir(),
        },
    ]
}

/// Total size in bytes of the files below `dir` (0 when it does not exist).
pub fn size_of(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => size_of(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// "12.3 MB", "850 KB", "0 KB"-style size for the confirmation text.
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1000.0;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        format!("{:.1} GB", b / (KB * KB * KB))
    } else if b >= KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{} KB", (b / KB).ceil() as u64)
    }
}

/// Delete every cache in [`kinds`] and make the empty folders again (the services write into them). Returns the bytes freed.
pub fn clear(fs: &AppFs, paths: &AppPaths) -> Result<u64, SafetyError> {
    let mut freed = 0;
    for kind in kinds(paths) {
        freed += size_of(&kind.dir);
        if kind.dir.exists() {
            fs.remove_cache_dir_all(&kind.dir)?;
        }
        fs.create_dir_all(&kind.dir)?;
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_removes_caches_and_keeps_everything_else() {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        for k in kinds(&paths) {
            fs.create_dir_all(&k.dir).unwrap();
            fs.write_atomic(&k.dir.join("a.bin"), &[0u8; 1500]).unwrap();
        }
        fs.create_dir_all(&paths.log_dir()).unwrap();
        fs.write_atomic(&paths.log_dir().join("melatonin.log"), b"log").unwrap();
        fs.create_dir_all(&paths.data_dir).unwrap();
        fs.write_atomic(&paths.database_file(), b"db").unwrap();

        assert_eq!(clear(&fs, &paths).unwrap(), 4500);
        for k in kinds(&paths) {
            assert!(k.dir.is_dir(), "{} is made again, empty", k.label);
            assert_eq!(std::fs::read_dir(&k.dir).unwrap().count(), 0);
        }
        assert!(paths.log_dir().join("melatonin.log").exists(), "logs stay");
        assert!(paths.database_file().exists(), "the database stays");
        // Nothing to clear: still fine.
        assert_eq!(clear(&fs, &paths).unwrap(), 0);
    }

    #[test]
    fn sizes_read_plainly() {
        assert_eq!(format_size(0), "0 KB");
        assert_eq!(format_size(1), "1 KB");
        assert_eq!(format_size(850_000), "850 KB");
        assert_eq!(format_size(41_300_000), "41.3 MB");
        assert_eq!(format_size(2_500_000_000), "2.5 GB");
    }
}
