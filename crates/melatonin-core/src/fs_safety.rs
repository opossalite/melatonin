//! FILE SAFETY (spec §18) — the ONLY module allowed to mutate the filesystem.
//!
//! Every write, rename, delete or directory creation performed by Melatonin goes
//! through [`AppFs`]. `clippy.toml` bans the raw `std::fs` mutation functions
//! everywhere else, so bypassing this module fails `cargo clippy`.
//!
//! Rules enforced here:
//! 1. Paths must be absolute and must not contain `..` components.
//! 2. The *parent directory* of the target (after resolving symlinks) must lie inside
//!    an application-owned root (data dir, cache dir, managed playlist dirs).
//! 3. Targets that are symlinks are never written through or deleted.
//! 4. Inside a *playlist-only* root (managed playlist dirs, which the user may place
//!    inside their music library), only playlist files (`.m3u8`, `.m3u`) and folders may
//!    be created / modified / deleted. Audio and image files are never touched.
//! 5. Writing to an *external* playlist (copy-back of an override) requires a
//!    [`UserAuthorization`] token and may only overwrite an existing playlist file.
//!
//! The config directory (`~/.config/melatonin`) is never an allowed root.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use crate::paths::AppPaths;

/// File extensions that Melatonin treats as playlists.
pub const PLAYLIST_EXTENSIONS: &[&str] = &["m3u8", "m3u"];

#[derive(Debug, thiserror::Error)]
pub enum SafetyError {
    #[error("refusing to modify {path}: {reason}")]
    Refused { path: PathBuf, reason: &'static str },
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl SafetyError {
    fn refused(path: &Path, reason: &'static str) -> Self {
        SafetyError::Refused {
            path: path.to_path_buf(),
            reason,
        }
    }
    fn io(path: &Path, source: io::Error) -> Self {
        SafetyError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

pub type Result<T> = std::result::Result<T, SafetyError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    /// Anything may be written (data dir, cache dir).
    Unrestricted,
    /// Only playlist files and directories (managed playlist dirs).
    PlaylistsOnly,
}

#[derive(Debug, Clone)]
struct AllowedRoot {
    /// Canonicalised when possible (it may not exist yet on first run).
    path: PathBuf,
    kind: RootKind,
}

/// Proof that the user explicitly asked for an external playlist to be overwritten.
/// Construct it ONLY in direct response to a user action (e.g. "Copy changes to original").
#[derive(Debug)]
pub struct UserAuthorization {
    _private: (),
    pub action: &'static str,
}

impl UserAuthorization {
    pub fn user_requested(action: &'static str) -> Self {
        Self { _private: (), action }
    }
}

/// Gatekeeper for all filesystem mutation. Cheap to clone.
#[derive(Debug, Clone)]
pub struct AppFs {
    roots: Arc<RwLock<Vec<AllowedRoot>>>,
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl AppFs {
    /// Create with the data and cache dirs as unrestricted roots.
    pub fn new(paths: &AppPaths) -> Self {
        let fs = Self {
            roots: Arc::new(RwLock::new(Vec::new())),
        };
        fs.add_root(&paths.data_dir, RootKind::Unrestricted);
        fs.add_root(&paths.cache_dir, RootKind::Unrestricted);
        fs
    }

    /// Register a managed playlist directory (or replace the set when config changes).
    pub fn set_managed_playlist_dirs(&self, dirs: &[PathBuf]) {
        let mut roots = self.roots.write().expect("poisoned");
        roots.retain(|r| r.kind != RootKind::PlaylistsOnly);
        for d in dirs {
            roots.push(AllowedRoot {
                path: canonical_or_lexical(d),
                kind: RootKind::PlaylistsOnly,
            });
        }
    }

    fn add_root(&self, path: &Path, kind: RootKind) {
        self.roots.write().expect("poisoned").push(AllowedRoot {
            path: canonical_or_lexical(path),
            kind,
        });
    }

    /// Returns which kind of root `path` would be written under, or an error.
    /// `path` itself need not exist; its nearest existing ancestor is canonicalised.
    pub fn check_writable(&self, path: &Path) -> Result<RootKind> {
        self.check(path, false)
    }

    /// `allow_root`: the root directory itself counts (only for creating directories).
    fn check(&self, path: &Path, allow_root: bool) -> Result<RootKind> {
        if !path.is_absolute() {
            return Err(SafetyError::refused(path, "path is not absolute"));
        }
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(SafetyError::refused(path, "path contains '..'"));
        }
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(SafetyError::refused(path, "target is a symlink"));
        }
        let resolved = resolve_through_existing_ancestor(path);
        let roots = self.roots.read().expect("poisoned");
        // Most specific (longest) matching root wins, so a PlaylistsOnly root inside the
        // data dir is still restricted.
        let root = roots
            .iter()
            .filter(|r| resolved.starts_with(&r.path) && (allow_root || resolved != r.path))
            .max_by_key(|r| r.path.as_os_str().len())
            .ok_or_else(|| SafetyError::refused(path, "outside every application-owned directory"))?;
        Ok(root.kind)
    }

    fn check_file_target(&self, path: &Path) -> Result<()> {
        match self.check_writable(path)? {
            RootKind::Unrestricted => Ok(()),
            RootKind::PlaylistsOnly if is_playlist_file(path) => Ok(()),
            RootKind::PlaylistsOnly => Err(SafetyError::refused(
                path,
                "only playlist files may be written inside a playlist directory",
            )),
        }
    }

    /// Atomically replace (or create) `path` with `contents`:
    /// temp file in the same directory → fsync → rename → fsync directory.
    pub fn write_atomic(&self, path: &Path, contents: &[u8]) -> Result<()> {
        self.check_file_target(path)?;
        write_atomic_unchecked(path, contents)
    }

    /// Create a file only if it does not exist yet (no clobbering). Used when creating
    /// new playlists so two concurrent creations cannot overwrite each other.
    pub fn create_new(&self, path: &Path, contents: &[u8]) -> Result<()> {
        self.check_file_target(path)?;
        #[allow(clippy::disallowed_methods)]
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| SafetyError::io(path, e))?;
        f.write_all(contents)
            .and_then(|_| f.sync_all())
            .map_err(|e| SafetyError::io(path, e))
    }

    pub fn create_dir_all(&self, path: &Path) -> Result<()> {
        // Directories are allowed in both root kinds, including the roots themselves.
        self.check(path, true)?;
        #[allow(clippy::disallowed_methods)]
        fs::create_dir_all(path).map_err(|e| SafetyError::io(path, e))
    }

    pub fn remove_file(&self, path: &Path) -> Result<()> {
        self.check_file_target(path)?;
        #[allow(clippy::disallowed_methods)]
        fs::remove_file(path).map_err(|e| SafetyError::io(path, e))
    }

    /// Remove an EMPTY directory (playlist folders are only deleted when empty, so a
    /// stray audio file inside one is never destroyed).
    pub fn remove_empty_dir(&self, path: &Path) -> Result<()> {
        self.check_writable(path)?;
        #[allow(clippy::disallowed_methods)]
        fs::remove_dir(path).map_err(|e| SafetyError::io(path, e))
    }

    /// Recursively delete a directory in an UNRESTRICTED root (cache maintenance).
    pub fn remove_cache_dir_all(&self, path: &Path) -> Result<()> {
        if self.check_writable(path)? != RootKind::Unrestricted {
            return Err(SafetyError::refused(path, "recursive delete outside data/cache"));
        }
        #[allow(clippy::disallowed_methods)]
        fs::remove_dir_all(path).map_err(|e| SafetyError::io(path, e))
    }

    /// Rename/move within application-owned roots. Refuses to clobber an existing target.
    pub fn rename_no_clobber(&self, from: &Path, to: &Path) -> Result<()> {
        let from_is_dir = fs::symlink_metadata(from).map(|m| m.is_dir()).unwrap_or(false);
        if from_is_dir {
            self.check_writable(from)?;
            self.check_writable(to)?;
        } else {
            self.check_file_target(from)?;
            self.check_file_target(to)?;
        }
        if fs::symlink_metadata(to).is_ok() {
            return Err(SafetyError::refused(to, "target already exists"));
        }
        #[allow(clippy::disallowed_methods)]
        fs::rename(from, to).map_err(|e| SafetyError::io(from, e))
    }

    /// Copy any readable file (e.g. a user-chosen cover image) INTO an app-owned path.
    /// The source is only read.
    pub fn copy_into(&self, src: &Path, dst: &Path) -> Result<()> {
        let bytes = fs::read(src).map_err(|e| SafetyError::io(src, e))?;
        self.write_atomic(dst, &bytes)
    }

    /// Overwrite an EXISTING external playlist file. Only for explicit user actions
    /// such as copying an override back to its original (spec §7).
    pub fn overwrite_external_playlist(&self, path: &Path, contents: &[u8], auth: UserAuthorization) -> Result<()> {
        tracing::info!(path = %path.display(), action = auth.action, "user-authorized external playlist write");
        if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(SafetyError::refused(path, "invalid path"));
        }
        if !is_playlist_file(path) {
            return Err(SafetyError::refused(path, "not a playlist file"));
        }
        let meta = fs::symlink_metadata(path).map_err(|e| SafetyError::io(path, e))?;
        if !meta.is_file() {
            return Err(SafetyError::refused(path, "not a regular file"));
        }
        write_atomic_unchecked(path, contents)
    }
}

pub fn is_playlist_file(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|e| PLAYLIST_EXTENSIONS.iter().any(|p| p.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}

fn canonical_or_lexical(p: &Path) -> PathBuf {
    resolve_through_existing_ancestor(p)
}

/// Canonicalise the longest existing ancestor of `p`, then re-append the rest.
fn resolve_through_existing_ancestor(p: &Path) -> PathBuf {
    let mut existing = p.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(c) = existing.canonicalize() {
            let mut out = c;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (existing.file_name().map(|s| s.to_os_string()), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return p.to_path_buf(),
        }
    }
}

fn write_atomic_unchecked(path: &Path, contents: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| SafetyError::refused(path, "no parent directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| SafetyError::refused(path, "no file name"))?;
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".melatonin-tmp-{}-{n}", std::process::id()));
    let tmp = dir.join(tmp_name);

    let result = (|| -> io::Result<()> {
        #[allow(clippy::disallowed_methods)]
        let mut f = File::create(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()?;
        drop(f);
        #[allow(clippy::disallowed_methods)]
        fs::rename(&tmp, path)?;
        // Make the rename durable. Failure here is not fatal.
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        #[allow(clippy::disallowed_methods)]
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| SafetyError::io(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, AppPaths, AppFs) {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        (t, paths, fs)
    }

    #[test]
    fn writes_inside_data_dir() {
        let (_t, paths, fs) = setup();
        fs.create_dir_all(&paths.data_dir).unwrap();
        let f = paths.data_dir.join("x.toml");
        fs.write_atomic(&f, b"a=1").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"a=1");
        fs.write_atomic(&f, b"a=2").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"a=2");
    }

    #[test]
    fn refuses_config_dir_and_outside() {
        let (t, paths, fs) = setup();
        assert!(fs.write_atomic(&paths.config_file(), b"x").is_err());
        assert!(fs.write_atomic(&t.path().join("music/a.flac"), b"x").is_err());
        assert!(fs.write_atomic(Path::new("relative.txt"), b"x").is_err());
        let sneaky = paths.data_dir.join("../config/config.toml");
        assert!(fs.write_atomic(&sneaky, b"x").is_err());
    }

    #[test]
    fn playlist_root_only_allows_playlists() {
        let (t, _paths, fs) = setup();
        let music = t.path().join("music");
        let pl = music.join("Playlists");
        std::fs::create_dir_all(&pl).unwrap();
        fs.set_managed_playlist_dirs(&[pl.clone()]);
        fs.write_atomic(&pl.join("a.m3u8"), b"#EXTM3U\n").unwrap();
        assert!(fs.write_atomic(&pl.join("cover.jpg"), b"x").is_err());
        assert!(fs.write_atomic(&pl.join("song.flac"), b"x").is_err());
        assert!(fs.write_atomic(&music.join("other.m3u8"), b"x").is_err());
        fs.create_dir_all(&pl.join("Rock/Classic")).unwrap();
    }

    #[test]
    fn refuses_symlink_targets() {
        let (t, paths, fs) = setup();
        fs.create_dir_all(&paths.data_dir).unwrap();
        let victim = t.path().join("victim.flac");
        std::fs::write(&victim, b"audio").unwrap();
        let link = paths.data_dir.join("link.m3u8");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(fs.write_atomic(&link, b"x").is_err());
        assert!(fs.remove_file(&link).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"audio");
    }

    #[test]
    fn symlinked_dir_escaping_root_is_refused() {
        let (t, paths, fs) = setup();
        fs.create_dir_all(&paths.data_dir).unwrap();
        let outside = t.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, paths.data_dir.join("escape")).unwrap();
        assert!(fs.write_atomic(&paths.data_dir.join("escape/x.txt"), b"x").is_err());
    }

    #[test]
    fn external_playlist_overwrite_requires_existing_playlist() {
        let (t, _paths, fs) = setup();
        let ext = t.path().join("lib/Playlists/a.m3u8");
        std::fs::create_dir_all(ext.parent().unwrap()).unwrap();
        assert!(
            fs.overwrite_external_playlist(&ext, b"x", UserAuthorization::user_requested("test"))
                .is_err()
        );
        std::fs::write(&ext, b"old").unwrap();
        fs.overwrite_external_playlist(&ext, b"new", UserAuthorization::user_requested("test"))
            .unwrap();
        assert_eq!(std::fs::read(&ext).unwrap(), b"new");
        let audio = t.path().join("lib/a.flac");
        std::fs::write(&audio, b"audio").unwrap();
        assert!(
            fs.overwrite_external_playlist(&audio, b"x", UserAuthorization::user_requested("test"))
                .is_err()
        );
    }
}
