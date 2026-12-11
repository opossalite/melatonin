//! Filesystem monitoring shared by every subsystem (library roots, playlist roots,
//! config dir, theme dirs). The service layer owns ONE [`FsWatcher`] and routes the
//! changed paths by prefix.
//!
//! Known limits (handled by the caller):
//! * inotify watch limit (`fs.inotify.max_user_watches`): `watch` returns
//!   [`WatchError::LimitReached`]. Fall back to periodic rescans and tell the user.
//! * Network filesystems: inotify sees only local changes, so don't watch them. Poll.
//! * Queue overflow: delivered as [`FsChange::Rescan`] for the affected path.
//! * Symlinked config files: watch the symlink TARGET's directory too, because editing
//!   the target elsewhere generates no event in `~/.config/melatonin`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crossbeam_channel::Sender;
use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};

#[derive(Debug, Clone, PartialEq)]
pub enum FsChange {
    /// These paths were created, modified, removed or renamed (both old and new names).
    Changed(Vec<PathBuf>),
    /// Events were lost below this path: rescan it fully.
    Rescan(PathBuf),
    Error(String),
}

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error("inotify watch limit reached while watching {0}")]
    LimitReached(PathBuf),
    #[error("cannot watch {path}: {message}")]
    Other { path: PathBuf, message: String },
}

pub struct FsWatcher {
    debouncer: Debouncer<RecommendedWatcher, RecommendedCache>,
}

impl FsWatcher {
    /// `debounce`: ~500 ms for library roots, so a large copy settles before rescanning.
    pub fn new(tx: Sender<FsChange>, debounce: Duration) -> notify::Result<Self> {
        let debouncer = new_debouncer(debounce, None, move |res: DebounceEventResult| match res {
            Ok(events) => {
                let mut paths: Vec<PathBuf> = Vec::new();
                for ev in events {
                    if ev.need_rescan() {
                        for p in &ev.paths {
                            let _ = tx.send(FsChange::Rescan(p.clone()));
                        }
                        continue;
                    }
                    if ev.kind.is_access() {
                        continue;
                    }
                    paths.extend(ev.paths.iter().cloned());
                }
                paths.sort();
                paths.dedup();
                if !paths.is_empty() {
                    let _ = tx.send(FsChange::Changed(paths));
                }
            }
            Err(errors) => {
                for e in errors {
                    let _ = tx.send(FsChange::Error(e.to_string()));
                }
            }
        })?;
        Ok(Self { debouncer })
    }

    pub fn watch(&mut self, path: &Path, recursive: bool) -> Result<(), WatchError> {
        let mode = if recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        self.debouncer.watch(path, mode).map_err(|e| match &e.kind {
            notify::ErrorKind::MaxFilesWatch => WatchError::LimitReached(path.to_path_buf()),
            _ => WatchError::Other {
                path: path.to_path_buf(),
                message: e.to_string(),
            },
        })
    }

    pub fn unwatch(&mut self, path: &Path) {
        let _ = self.debouncer.unwatch(path);
    }
}
