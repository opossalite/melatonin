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
//! 6. Inside a *library* root (music folders, registered with [`AppFs::set_library_roots`]) the
//!    ordinary write functions refuse everything. Only the tag editor's three entry points work
//!    there (docs/TAGGING_PLAN.md T3.1, AGENTS rule 1):
//!    - [`AppFs::replace_verified`]: copy to a hidden temp file, let the caller write tags into the
//!      copy, let the caller verify the audio, and rename over the original only when it is the same;
//!    - [`AppFs::create_library_file`]: a NEW external artwork file, never clobbering;
//!    - [`AppFs::trash_library_image`]: move an external image to the desktop Trash (never unlink).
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
    #[error("{path} is hard-linked; it is skipped so the other links keep their content")]
    HardLinked { path: PathBuf },
    #[error("writing {path} failed: {message}")]
    WriteFailed { path: PathBuf, message: String },
    #[error("verifying {path} failed: {message}")]
    VerifyFailed { path: PathBuf, message: String },
    #[error("{path} was not replaced: {reason}")]
    NotSame { path: PathBuf, reason: String },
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
    /// A music library root: only the verified tag-editor operations (rule 6).
    LibraryTagWrites,
}

/// The verify closure's answer in [`AppFs::replace_verified`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioCheck {
    /// The audio (and everything else that must not change) is identical: commit.
    Same,
    /// Something differs: do not commit. The reason is shown to the user.
    Differs(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplaceOptions {
    /// Give the new file the original's modification time (decision D3).
    pub preserve_mtime: bool,
}

/// What [`AppFs::replace_verified`] committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceOutcome {
    /// The file that was replaced (a symlink's target).
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
}

/// Image extensions an external artwork file may have (for [`AppFs::trash_library_image`] and
/// [`AppFs::create_library_file`]).
pub const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];

#[derive(Debug, Clone)]
struct AllowedRoot {
    /// Canonicalised when possible (it may not exist yet on first run).
    path: PathBuf,
    kind: RootKind,
}

/// Proof that the user explicitly asked for an external playlist to be overwritten.
/// Construct it ONLY in direct response to a user action (e.g. "Copy changes to original").
#[derive(Debug)]
#[non_exhaustive]
pub struct UserAuthorization {
    pub action: &'static str,
}

impl UserAuthorization {
    pub fn user_requested(action: &'static str) -> Self {
        Self { action }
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

    /// Register the music library roots (or replace the set when config changes). Only the tag
    /// editor's verified operations may write there.
    pub fn set_library_roots(&self, dirs: &[PathBuf]) {
        let mut roots = self.roots.write().expect("poisoned");
        roots.retain(|r| r.kind != RootKind::LibraryTagWrites);
        for d in dirs {
            roots.push(AllowedRoot {
                path: canonical_or_lexical(d),
                kind: RootKind::LibraryTagWrites,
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
            RootKind::LibraryTagWrites => Err(SafetyError::refused(
                path,
                "music folders are changed only by the tag editor's verified save",
            )),
        }
    }

    /// Replace a music file with a tag-edited copy, only if `verify` says the audio is unchanged.
    ///
    /// 1. `original` is resolved (a symlink's target is edited) and must be a regular, writable,
    ///    non-hard-linked file inside a library root.
    /// 2. It is copied to `<dir>/.<name>.melatonin-<pid>-<n>.tmp` (hidden, no audio extension, so the
    ///    scanner and watcher ignore it). Permission bits are copied.
    /// 3. `write` gets the temp file opened read/write (for lofty's `save_to`). The original is
    ///    never opened for writing.
    /// 4. The temp is synced, then `verify(original, temp)` runs.
    /// 5. Only on [`AudioCheck::Same`] is the temp renamed over the original (and, with
    ///    `preserve_mtime`, given its modification time first).
    ///
    /// On every failure, including a panic in a closure, the temp file is removed and the original
    /// is untouched.
    pub fn replace_verified(
        &self,
        original: &Path,
        opts: ReplaceOptions,
        write: impl FnOnce(&mut File) -> std::result::Result<(), String>,
        verify: impl FnOnce(&Path, &Path) -> std::result::Result<AudioCheck, String>,
    ) -> Result<ReplaceOutcome> {
        let target = self.library_file_target(original)?;
        let meta = fs::metadata(&target).map_err(|e| SafetyError::io(&target, e))?;
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() > 1 {
                return Err(SafetyError::HardLinked { path: target });
            }
        }
        if meta.permissions().readonly() {
            return Err(SafetyError::refused(&target, "the file is read-only"));
        }
        let tmp = TempGuard::new(temp_path_beside(&target)?);
        // Reserve the name (fails if it exists), then copy the content and permissions.
        #[allow(clippy::disallowed_methods)]
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp.0)
            .map_err(|e| SafetyError::io(&tmp.0, e))?;
        #[allow(clippy::disallowed_methods)]
        fs::copy(&target, &tmp.0).map_err(|e| SafetyError::io(&tmp.0, e))?;
        {
            use std::os::unix::fs::MetadataExt;
            let tmp_meta = fs::metadata(&tmp.0).map_err(|e| SafetyError::io(&tmp.0, e))?;
            if tmp_meta.uid() != meta.uid() {
                return Err(SafetyError::refused(
                    &target,
                    "the file belongs to another user; replacing it would change its owner",
                ));
            }
        }
        {
            #[allow(clippy::disallowed_methods)]
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&tmp.0)
                .map_err(|e| SafetyError::io(&tmp.0, e))?;
            write(&mut f).map_err(|message| SafetyError::WriteFailed {
                path: target.clone(),
                message,
            })?;
            if opts.preserve_mtime
                && let Ok(mtime) = meta.modified()
            {
                f.set_times(fs::FileTimes::new().set_modified(mtime))
                    .map_err(|e| SafetyError::io(&tmp.0, e))?;
            }
            f.sync_all().map_err(|e| SafetyError::io(&tmp.0, e))?;
        }
        match verify(&target, &tmp.0) {
            Ok(AudioCheck::Same) => {}
            Ok(AudioCheck::Differs(reason)) => return Err(SafetyError::NotSame { path: target, reason }),
            Err(message) => return Err(SafetyError::VerifyFailed { path: target, message }),
        }
        // The original may have been replaced while we verified (another program): refuse.
        let now = fs::metadata(&target).map_err(|e| SafetyError::io(&target, e))?;
        if now.len() != meta.len() || now.modified().ok() != meta.modified().ok() {
            return Err(SafetyError::NotSame {
                path: target,
                reason: "the file changed on disk while it was being saved".into(),
            });
        }
        #[allow(clippy::disallowed_methods)]
        fs::rename(&tmp.0, &target).map_err(|e| SafetyError::io(&target, e))?;
        tmp.disarm();
        if let Some(dir) = target.parent()
            && let Ok(d) = File::open(dir)
        {
            let _ = d.sync_all();
        }
        let done = fs::metadata(&target).map_err(|e| SafetyError::io(&target, e))?;
        Ok(ReplaceOutcome {
            path: target,
            size: done.len(),
            mtime_ns: mtime_ns(&done),
        })
    }

    /// Replace an existing external artwork file with `bytes` through [`Self::replace_verified`]
    /// (the verify closure typically checks the temp's SHA-256).
    pub fn replace_library_image(
        &self,
        path: &Path,
        bytes: &[u8],
        verify: impl FnOnce(&Path, &Path) -> std::result::Result<AudioCheck, String>,
    ) -> Result<ReplaceOutcome> {
        if !is_image_file(path) {
            return Err(SafetyError::refused(path, "not an image file"));
        }
        self.replace_verified(
            path,
            ReplaceOptions::default(),
            |f| {
                use std::io::{Seek, SeekFrom};
                f.set_len(0)
                    .and_then(|_| f.seek(SeekFrom::Start(0)).map(|_| ()))
                    .and_then(|_| f.write_all(bytes))
                    .map_err(|e| e.to_string())
            },
            verify,
        )
    }

    /// Create a NEW external artwork file in a library folder (never overwrites).
    pub fn create_library_file(&self, path: &Path, contents: &[u8]) -> Result<()> {
        if !is_image_file(path) {
            return Err(SafetyError::refused(
                path,
                "only image files may be created in music folders",
            ));
        }
        if self.check_writable(path)? != RootKind::LibraryTagWrites {
            return Err(SafetyError::refused(path, "not inside a music library folder"));
        }
        #[allow(clippy::disallowed_methods)]
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| SafetyError::io(path, e))?;
        let r = f.write_all(contents).and_then(|_| f.sync_all());
        if let Err(e) = r {
            drop(f);
            #[allow(clippy::disallowed_methods)]
            let _ = fs::remove_file(path);
            return Err(SafetyError::io(path, e));
        }
        Ok(())
    }

    /// Move an external artwork image to the desktop Trash (decision D4). Never unlinks.
    pub fn trash_library_image(&self, path: &Path) -> Result<()> {
        if !is_image_file(path) {
            return Err(SafetyError::refused(path, "only image files may be moved to the Trash"));
        }
        let target = self.library_file_target(path)?;
        trash::delete(&target).map_err(|e| SafetyError::WriteFailed {
            path: target.clone(),
            message: format!("could not move to the Trash: {e}"),
        })
    }

    /// The real file behind `path` (symlinks followed), checked to be a regular file in a library root.
    fn library_file_target(&self, path: &Path) -> Result<PathBuf> {
        if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(SafetyError::refused(path, "invalid path"));
        }
        let target = path.canonicalize().map_err(|e| SafetyError::io(path, e))?;
        let meta = fs::symlink_metadata(&target).map_err(|e| SafetyError::io(&target, e))?;
        if !meta.is_file() {
            return Err(SafetyError::refused(&target, "not a regular file"));
        }
        if self.check(&target, false)? != RootKind::LibraryTagWrites {
            return Err(SafetyError::refused(&target, "not inside a music library folder"));
        }
        Ok(target)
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

    /// Save a lyrics text file at a place the user picked in a save dialog (which asked about overwriting).
    /// Only `.lrc` and `.txt` files, never anything else, so a mistaken pick cannot replace music or an image. A
    /// symlink is not followed or replaced.
    pub fn write_user_chosen_lyrics(&self, path: &Path, contents: &[u8], auth: UserAuthorization) -> Result<()> {
        tracing::info!(action = auth.action, "user-authorized lyrics file write");
        if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(SafetyError::refused(path, "invalid path"));
        }
        if !is_lyrics_file(path) {
            return Err(SafetyError::refused(
                path,
                "lyrics are saved only as .lrc or .txt files",
            ));
        }
        match fs::symlink_metadata(path) {
            Ok(m) if !m.is_file() => return Err(SafetyError::refused(path, "not a regular file")),
            Ok(_) | Err(_) => {}
        }
        write_atomic_unchecked(path, contents)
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

/// Extensions of the lyrics files Melatonin saves.
pub const LYRICS_EXTENSIONS: &[&str] = &["lrc", "txt"];

pub fn is_lyrics_file(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| LYRICS_EXTENSIONS.iter().any(|p| p.eq_ignore_ascii_case(e)))
}

pub fn is_image_file(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|e| IMAGE_EXTENSIONS.iter().any(|p| p.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}

/// Whether `name` is one of the temp files [`AppFs`] creates (the scanner must skip them).
pub fn is_app_temp_file(name: &str) -> bool {
    name.starts_with('.')
        && (name.ends_with(".tmp") && name.contains(".melatonin-") || name.contains(".melatonin-tmp-"))
}

fn mtime_ns(meta: &fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    meta.mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec())
}

fn temp_path_beside(target: &Path) -> Result<PathBuf> {
    let dir = target
        .parent()
        .ok_or_else(|| SafetyError::refused(target, "no parent directory"))?;
    let name = target
        .file_name()
        .ok_or_else(|| SafetyError::refused(target, "no file name"))?;
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".melatonin-{}-{n}.tmp", std::process::id()));
    Ok(dir.join(tmp_name))
}

/// Removes the temp file on drop unless disarmed (also on panic).
struct TempGuard(PathBuf, std::cell::Cell<bool>);

impl TempGuard {
    fn new(p: PathBuf) -> Self {
        Self(p, std::cell::Cell::new(true))
    }
    fn disarm(&self) {
        self.1.set(false);
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.1.get() {
            #[allow(clippy::disallowed_methods)]
            let _ = fs::remove_file(&self.0);
        }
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
    fn saved_lyrics_go_only_to_lrc_and_txt_files() {
        let (t, _paths, fs) = setup();
        let auth = || UserAuthorization::user_requested("save lyrics");
        let dir = t.path().join("music");
        std::fs::create_dir_all(&dir).unwrap();
        let ok = dir.join("song.lrc");
        fs.write_user_chosen_lyrics(&ok, b"[00:01.00]hi\n", auth()).unwrap();
        assert_eq!(std::fs::read(&ok).unwrap(), b"[00:01.00]hi\n");
        fs.write_user_chosen_lyrics(&dir.join("song.TXT"), b"hi\n", auth())
            .unwrap();
        // Never music, images, or a file without a lyrics extension, even when it exists.
        for name in ["song.flac", "song.mp3", "cover.jpg", "song", "song.lrc.exe"] {
            let p = dir.join(name);
            std::fs::write(&p, b"original").unwrap();
            assert!(fs.write_user_chosen_lyrics(&p, b"x", auth()).is_err(), "{name}");
            assert_eq!(std::fs::read(&p).unwrap(), b"original", "{name} untouched");
        }
        // Relative paths and `..` are refused; a symlink is not replaced.
        assert!(
            fs.write_user_chosen_lyrics(Path::new("song.lrc"), b"x", auth())
                .is_err()
        );
        assert!(
            fs.write_user_chosen_lyrics(&dir.join("../x.lrc"), b"x", auth())
                .is_err()
        );
        let link = dir.join("link.lrc");
        std::os::unix::fs::symlink(dir.join("song.flac"), &link).unwrap();
        assert!(fs.write_user_chosen_lyrics(&link, b"x", auth()).is_err());
        assert_eq!(std::fs::read(dir.join("song.flac")).unwrap(), b"original");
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
        fs.set_managed_playlist_dirs(std::slice::from_ref(&pl));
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

    /// A temp dir with app paths and a registered music library at `<tmp>/music`.
    fn library() -> (tempfile::TempDir, PathBuf, AppFs) {
        let (t, _paths, fs) = setup();
        let music = t.path().join("music");
        std::fs::create_dir_all(&music).unwrap();
        fs.set_library_roots(std::slice::from_ref(&music));
        (t, music, fs)
    }

    fn no_temp_left(dir: &Path) -> bool {
        std::fs::read_dir(dir)
            .unwrap()
            .all(|e| !e.unwrap().file_name().to_string_lossy().contains(".melatonin-"))
    }

    fn append(text: &'static [u8]) -> impl FnOnce(&mut File) -> std::result::Result<(), String> {
        move |f| {
            use std::io::{Seek, SeekFrom};
            f.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
            f.write_all(text).map_err(|e| e.to_string())
        }
    }

    #[test]
    fn ordinary_writes_are_refused_in_music_folders() {
        let (_t, music, fs) = library();
        let song = music.join("a.flac");
        std::fs::write(&song, b"audio").unwrap();
        assert!(fs.write_atomic(&song, b"x").is_err());
        assert!(fs.remove_file(&song).is_err());
        assert!(fs.write_atomic(&music.join("new.txt"), b"x").is_err());
        assert!(fs.rename_no_clobber(&song, &music.join("b.flac")).is_err());
        assert_eq!(std::fs::read(&song).unwrap(), b"audio");
    }

    #[test]
    fn a_verified_copy_replaces_the_original() {
        let (_t, music, fs) = library();
        let song = music.join("a.flac");
        std::fs::write(&song, b"audio").unwrap();
        let out = fs
            .replace_verified(&song, ReplaceOptions::default(), append(b"+tags"), |orig, tmp| {
                assert_eq!(
                    std::fs::read(orig).unwrap(),
                    b"audio",
                    "original untouched while verifying"
                );
                assert_eq!(std::fs::read(tmp).unwrap(), b"audio+tags");
                Ok(AudioCheck::Same)
            })
            .unwrap();
        assert_eq!(std::fs::read(&song).unwrap(), b"audio+tags");
        assert_eq!(out.size, 10);
        assert!(no_temp_left(&music));
    }

    #[test]
    fn nothing_is_replaced_when_writing_or_verifying_fails() {
        let (_t, music, fs) = library();
        let song = music.join("a.flac");
        std::fs::write(&song, b"audio").unwrap();
        let o = ReplaceOptions::default();
        let r = fs.replace_verified(&song, o, append(b"x"), |_, _| Ok(AudioCheck::Differs("changed".into())));
        assert!(matches!(r, Err(SafetyError::NotSame { .. })));
        let r = fs.replace_verified(&song, o, |_| Err("lofty said no".into()), |_, _| Ok(AudioCheck::Same));
        assert!(matches!(r, Err(SafetyError::WriteFailed { .. })));
        let r = fs.replace_verified(&song, o, append(b"x"), |_, _| Err("could not decode".into()));
        assert!(matches!(r, Err(SafetyError::VerifyFailed { .. })));
        let fs2 = fs.clone();
        let song2 = song.clone();
        let panicked = std::panic::catch_unwind(move || {
            let _ = fs2.replace_verified(&song2, o, |_| panic!("boom"), |_, _| Ok(AudioCheck::Same));
        });
        assert!(panicked.is_err());
        assert_eq!(std::fs::read(&song).unwrap(), b"audio");
        assert!(no_temp_left(&music));
    }

    #[test]
    fn hard_links_read_only_files_and_outside_paths_are_refused() {
        let (t, music, fs) = library();
        let o = ReplaceOptions::default();
        let ok = |_: &Path, _: &Path| Ok(AudioCheck::Same);
        let song = music.join("a.flac");
        std::fs::write(&song, b"audio").unwrap();
        std::fs::hard_link(&song, music.join("link.flac")).unwrap();
        assert!(matches!(
            fs.replace_verified(&song, o, append(b"x"), ok),
            Err(SafetyError::HardLinked { .. })
        ));
        let ro = music.join("ro.flac");
        std::fs::write(&ro, b"audio").unwrap();
        let mut p = std::fs::metadata(&ro).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&ro, p).unwrap();
        assert!(fs.replace_verified(&ro, o, append(b"x"), ok).is_err());
        let outside = t.path().join("elsewhere.flac");
        std::fs::write(&outside, b"audio").unwrap();
        assert!(fs.replace_verified(&outside, o, append(b"x"), ok).is_err());
        for f in [&song, &ro, &outside] {
            assert_eq!(std::fs::read(f).unwrap(), b"audio");
        }
        assert!(no_temp_left(&music));
    }

    #[test]
    fn a_symlink_is_followed_and_kept() {
        let (_t, music, fs) = library();
        let real = music.join("real.flac");
        std::fs::write(&real, b"audio").unwrap();
        let link = music.join("link.flac");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let out = fs
            .replace_verified(&link, ReplaceOptions::default(), append(b"!"), |_, _| {
                Ok(AudioCheck::Same)
            })
            .unwrap();
        assert_eq!(out.path, real.canonicalize().unwrap());
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&link).unwrap(), b"audio!");
    }

    #[test]
    fn mtime_is_kept_only_when_asked() {
        let (_t, music, fs) = library();
        let song = music.join("a.flac");
        std::fs::write(&song, b"audio").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        File::options()
            .write(true)
            .open(&song)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let keep = ReplaceOptions { preserve_mtime: true };
        fs.replace_verified(&song, keep, append(b"x"), |_, _| Ok(AudioCheck::Same))
            .unwrap();
        assert_eq!(std::fs::metadata(&song).unwrap().modified().unwrap(), old);
        fs.replace_verified(&song, ReplaceOptions::default(), append(b"y"), |_, _| {
            Ok(AudioCheck::Same)
        })
        .unwrap();
        assert_ne!(std::fs::metadata(&song).unwrap().modified().unwrap(), old);
    }

    #[test]
    fn library_images_can_be_created_but_not_clobbered() {
        let (_t, music, fs) = library();
        fs.create_library_file(&music.join("cover.jpg"), b"jpeg").unwrap();
        assert!(fs.create_library_file(&music.join("cover.jpg"), b"other").is_err());
        assert!(fs.create_library_file(&music.join("song.flac"), b"x").is_err());
        assert_eq!(std::fs::read(music.join("cover.jpg")).unwrap(), b"jpeg");
        fs.replace_library_image(&music.join("cover.jpg"), b"png!", |_, tmp| {
            Ok(if std::fs::read(tmp).unwrap() == b"png!" {
                AudioCheck::Same
            } else {
                AudioCheck::Differs("bytes".into())
            })
        })
        .unwrap();
        assert_eq!(std::fs::read(music.join("cover.jpg")).unwrap(), b"png!");
        assert!(fs.trash_library_image(&music.join("song.flac")).is_err(), "only images");
    }

    #[test]
    fn app_temp_files_are_recognized() {
        assert!(is_app_temp_file(".a.flac.melatonin-12-3.tmp"));
        assert!(is_app_temp_file(".x.m3u8.melatonin-tmp-1-2"));
        assert!(!is_app_temp_file("a.flac"));
        assert!(!is_app_temp_file(".hidden.flac"));
    }

    /// Moves a real file to the user's Trash, so it is not run by default.
    #[test]
    #[ignore]
    fn images_go_to_the_trash() {
        let (_t, music, fs) = library();
        fs.create_library_file(&music.join("cover.png"), b"png").unwrap();
        fs.trash_library_image(&music.join("cover.png")).unwrap();
        assert!(!music.join("cover.png").exists());
    }
}
