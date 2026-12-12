//! Background audio verification (docs/TAGGING_PLAN.md T2.5, decisions D5 and D6).
//!
//! One worker thread, at idle I/O priority, checks one file at a time: the format's own checksum
//! where it has one, a full decode otherwise (so unreadable files are found), and the audio
//! payload digest against the baseline stored by the first check. It runs for files that are due
//! (never checked, older than `interval_days`, or whose size or mtime changed) and on request for
//! the whole library, one album or given tracks. It writes only to the database, never to music
//! files, never removes tracks, and never blocks playback, scanning or editing (TAGGING_SPEC §8.6).
//!
//! STATUS: worker, manual runs, baseline acceptance and tests done. Not done: queuing files the
//! scanner reports as changed (the due query already picks up changed size/mtime), and the UI.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, select};
use melatonin_core::config::{Config, VerificationConfig};
use melatonin_core::model::AlbumId;
use melatonin_core::paths::AppPaths;
use melatonin_core::verify_model::{EmbeddedCheck, FailureKind, VerifyRecord, VerifyStatus, periodic_verdict};
use melatonin_storage::Db;
use melatonin_tagedit::{formats, payload, verify};

use crate::{Event, EventSink, ServiceError};

/// What `VerifyRecord::digest` is a digest of.
pub const DIGEST_KIND: &str = "payload-sha256-v1";

#[derive(Debug, Clone)]
pub enum VerifyCommand {
    /// Every available track, now (manual; ignores the interval).
    Library,
    Album(AlbumId),
    Tracks(Vec<PathBuf>),
    /// After "audio changed since baseline": the user accepts the file's audio as it is now.
    AcceptBaseline(PathBuf),
    /// Stop the current manual run.
    Cancel,
    ConfigChanged(Box<Config>),
}

pub fn spawn(
    paths: AppPaths,
    config: Config,
    sink: EventSink,
    scanning: Arc<AtomicBool>,
    shutdown: Receiver<()>,
) -> Result<Sender<VerifyCommand>, ServiceError> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let db = Db::open(&paths.database_file())?;
    std::thread::Builder::new()
        .name("melatonin-verify".into())
        .spawn(move || {
            lower_io_priority();
            let mut w = Verifier::new(db, config.verification, sink, scanning);
            w.run(&rx, &shutdown);
        })
        .map_err(|e| ServiceError::Other(e.to_string()))?;
    Ok(tx)
}

fn lower_io_priority() {
    use ioprio::{Class, Pid, Priority, Target};
    if let Err(e) = ioprio::set_priority(Target::Process(Pid::from_raw(0)), Priority::new(Class::Idle)) {
        tracing::debug!("could not lower the verifier's I/O priority: {e}");
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

pub(crate) fn hex_to_digest(h: &str) -> Option<[u8; 32]> {
    if h.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

pub(crate) fn mtime_ns(m: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    m.mtime() * 1_000_000_000 + m.mtime_nsec()
}

/// The idle wait when nothing is due.
const IDLE_CHECK: Duration = Duration::from_secs(60);

pub struct Verifier {
    db: Db,
    config: VerificationConfig,
    sink: EventSink,
    scanning: Arc<AtomicBool>,
    /// A manual run: files still to check, and how many there were.
    queue: VecDeque<PathBuf>,
    total: usize,
    checked: usize,
    problems: usize,
    last_file: Instant,
    next_idle_check: Instant,
}

impl Verifier {
    pub fn new(db: Db, config: VerificationConfig, sink: EventSink, scanning: Arc<AtomicBool>) -> Self {
        Self {
            db,
            config,
            sink,
            scanning,
            queue: VecDeque::new(),
            total: 0,
            checked: 0,
            problems: 0,
            last_file: Instant::now(),
            next_idle_check: Instant::now(),
        }
    }

    fn run(&mut self, rx: &Receiver<VerifyCommand>, shutdown: &Receiver<()>) {
        loop {
            let wait = if self.queue.is_empty() {
                IDLE_CHECK.min(Duration::from_secs(5))
            } else {
                Duration::from_millis(self.config.delay_between_files_ms)
            };
            select! {
                recv(rx) -> c => match c {
                    Ok(c) => self.handle(c),
                    Err(_) => return,
                },
                recv(shutdown) -> _ => return,
                default(wait) => self.step(),
            }
        }
    }

    pub fn handle(&mut self, cmd: VerifyCommand) {
        match cmd {
            VerifyCommand::Library => {
                let paths = self
                    .db
                    .all_tracks()
                    .map(|t| t.into_iter().filter(|t| t.available).map(|t| t.path).collect());
                self.start_manual(paths.unwrap_or_default());
            }
            VerifyCommand::Album(id) => {
                let paths = self
                    .db
                    .album_tracks(&id)
                    .map(|t| t.into_iter().map(|t| t.path).collect());
                self.start_manual(paths.unwrap_or_default());
            }
            VerifyCommand::Tracks(paths) => self.start_manual(paths),
            VerifyCommand::AcceptBaseline(path) => self.accept_baseline(&path),
            VerifyCommand::Cancel => {
                if !self.queue.is_empty() {
                    self.queue.clear();
                    self.finish(true);
                }
            }
            VerifyCommand::ConfigChanged(cfg) => self.config = cfg.verification,
        }
    }

    fn start_manual(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.queue.extend(paths);
        self.total = self.queue.len() + self.checked;
        self.sink.send(Event::VerifyProgress {
            done: self.checked,
            total: self.total,
        });
    }

    /// One unit of work: the next queued file, or (when idle and enabled) one due file.
    pub fn step(&mut self) {
        if self.last_file.elapsed() < Duration::from_millis(self.config.delay_between_files_ms) {
            return;
        }
        if let Some(path) = self.queue.pop_front() {
            self.check(&path);
            self.sink.send(Event::VerifyProgress {
                done: self.checked,
                total: self.total,
            });
            if self.queue.is_empty() {
                self.finish(true);
            }
            return;
        }
        if !self.config.enabled
            || Instant::now() < self.next_idle_check
            || (self.config.pause_during_scan && self.scanning.load(Ordering::Relaxed))
        {
            return;
        }
        let interval = i64::from(self.config.interval_days) * 86_400;
        match self
            .db
            .due_for_verification(now_secs(), interval, self.config.check_changed_files, 1)
        {
            Ok(due) if !due.is_empty() => {
                self.check(&due[0]);
                // A run of background checks ends when nothing is due; report problems once then.
            }
            Ok(_) => {
                self.next_idle_check = Instant::now() + IDLE_CHECK;
                if self.checked > 0 {
                    self.finish(false);
                }
            }
            Err(e) => {
                tracing::warn!("verification query failed: {e}");
                self.next_idle_check = Instant::now() + IDLE_CHECK;
            }
        }
    }

    fn finish(&mut self, manual: bool) {
        let (checked, problems) = (self.checked, self.problems);
        self.checked = 0;
        self.problems = 0;
        self.total = 0;
        self.sink.send(Event::VerifyFinished {
            checked,
            problems,
            manual,
        });
        if problems > 0 {
            self.sink.send(Event::Toast(format!(
                "Audio check: {problems} of {checked} files have a problem. See the album's details."
            )));
        } else if manual {
            self.sink.send(Event::Toast(format!(
                "Audio check finished: {checked} files, no problems."
            )));
        }
    }

    /// Check one file and store the record.
    pub fn check(&mut self, path: &Path) -> Option<VerifyRecord> {
        self.last_file = Instant::now();
        let record = self.evaluate(path)?;
        if let Err(e) = self.db.upsert_verification(&record) {
            tracing::warn!(path = %path.display(), "storing a verification record failed: {e}");
        }
        self.checked += 1;
        if record.status == VerifyStatus::Failed {
            self.problems += 1;
        }
        Some(record)
    }

    /// Build the record without storing it. `None` when the file is gone (nothing to say).
    pub fn evaluate(&self, path: &Path) -> Option<VerifyRecord> {
        let meta = std::fs::metadata(path).ok()?;
        let previous = self.db.verification(path).ok().flatten();
        let stamp = |mut r: VerifyRecord| {
            r.file_size = meta.len();
            r.file_mtime_ns = mtime_ns(&meta);
            r.checked_at = now_secs();
            r.path = path.to_owned();
            r
        };
        let base = VerifyRecord {
            path: path.to_owned(),
            checked_at: 0,
            status: VerifyStatus::Unverified,
            embedded: EmbeddedCheck::NotApplicable,
            comparison: None,
            failure: None,
            detail: None,
            digest: None,
            digest_kind: None,
            file_size: 0,
            file_mtime_ns: 0,
        };
        let unreadable = |why: String| {
            let mut r = base.clone();
            r.status = VerifyStatus::Failed;
            r.failure = Some(FailureKind::Unreadable);
            r.embedded = EmbeddedCheck::Unreadable(why.clone());
            r.detail = Some(why);
            r.digest = previous.as_ref().and_then(|p| p.digest);
            r.digest_kind = previous.as_ref().and_then(|p| p.digest_kind.clone());
            stamp(r)
        };
        let Ok(format) = formats::detect(path) else {
            return Some(unreadable("not a supported audio file".into()));
        };
        let payload = match payload::extract(path, format) {
            Ok(p) => p,
            Err(e) => return Some(unreadable(e.to_string())),
        };
        let digest = hex_to_digest(&payload.audio);
        let mut embedded = verify::embedded_check(path, format);
        // No checksum to lean on: decode everything once, so damaged files are found.
        if matches!(embedded, EmbeddedCheck::NotApplicable | EmbeddedCheck::Missing)
            && let Err(e) = verify::decoded_digest(path)
        {
            embedded = EmbeddedCheck::Unreadable(e.to_string());
        }
        // The baseline: the digest stored by an earlier check (D5). A changed one is a failure
        // until the user accepts it; the old baseline is kept so the failure stays visible.
        let stored = previous
            .as_ref()
            .filter(|p| p.digest_kind.as_deref() == Some(DIGEST_KIND))
            .and_then(|p| p.digest);
        let comparison = stored.map(|s| Some(s) == digest);
        let v = periodic_verdict(&embedded, comparison);
        let mut r = base;
        r.status = v.status;
        r.failure = v.failure;
        r.comparison = comparison;
        r.detail = match (&r.failure, &embedded) {
            (Some(FailureKind::ChecksumMismatch), _) => Some("the file's own audio checksum does not match".into()),
            (Some(FailureKind::AudioChangedSinceBaseline), _) => {
                Some("the audio changed since it was last checked".into())
            }
            (Some(FailureKind::Unreadable), EmbeddedCheck::Unreadable(w)) => Some(w.clone()),
            _ => None,
        };
        r.embedded = embedded;
        r.digest = if comparison == Some(false) { stored } else { digest };
        r.digest_kind = Some(DIGEST_KIND.into());
        Some(stamp(r))
    }

    /// D5: take the file's current audio as the new baseline.
    pub fn accept_baseline(&mut self, path: &Path) {
        let Some(mut record) = self.evaluate_ignoring_baseline(path) else {
            return;
        };
        record.detail = Some("the new audio was accepted as the baseline".into());
        if let Err(e) = self.db.upsert_verification(&record) {
            tracing::warn!("accepting a baseline failed: {e}");
            return;
        }
        self.sink.send(Event::LibraryChanged);
    }

    fn evaluate_ignoring_baseline(&self, path: &Path) -> Option<VerifyRecord> {
        // Check against nothing: the digest becomes the baseline and the verdict follows the
        // embedded check alone.
        let saved = self.db.verification(path).ok().flatten();
        if saved.is_some() {
            let _ = self.db.delete_verification(path);
        }
        let r = self.evaluate(path);
        if r.is_none()
            && let Some(s) = saved
        {
            let _ = self.db.upsert_verification(&s);
        }
        r
    }
}

#[cfg(test)]
mod tests;
