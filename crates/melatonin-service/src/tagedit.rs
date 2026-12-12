//! Tag editor worker (docs/TAGGING_PLAN.md T3.5): opens files for editing and runs saves.
//!
//! The UI never touches files. It sends `Open` to get each file's tags and audio baseline, builds
//! `EditOp`s, and sends `Save`. The worker runs `melatonin_tagedit::save` (temp copy, verify,
//! atomic replace), stores a verification record for each saved file, asks the library worker to
//! re-read the saved files, and reports every file's result.
//!
//! STATUS: open, save (audio + external artwork), progress, records and library refresh done.
//! Not done: ReplayGain analysis (T6), per-library settings (T4).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crossbeam_channel::{Receiver, Sender, select};
use melatonin_core::config::Config;
use melatonin_core::fs_safety::AppFs;
use melatonin_core::paths::AppPaths;
use melatonin_core::replaygain::RgValues;
use melatonin_core::tagedit::ExternalArtOp;
use melatonin_core::tagmodel::FileTags;
use melatonin_core::verify_model::{EmbeddedCheck, VerifyRecord, VerifyStatus};
use melatonin_storage::Db;
use melatonin_tagedit::formats;
use melatonin_tagedit::payload::{self, Payload};
use melatonin_tagedit::save::{self, FileJob, FileReport, Outcome, SaveOptions};

use crate::verify::{DIGEST_KIND, hex_to_digest, mtime_ns};
use crate::{Event, EventSink, LibraryCommand, ServiceError};

#[derive(Debug, Clone)]
pub enum TagEditCommand {
    /// Read these files for the editor. `request` comes back in the answer.
    Open {
        request: u64,
        paths: Vec<PathBuf>,
    },
    /// Save the jobs, then the external artwork operations (cover.jpg and friends).
    Save {
        request: u64,
        jobs: Vec<FileJob>,
        external: Vec<ExternalArtOp>,
    },
    /// Measure loudness for ReplayGain. With `album`, also the gated album loudness of all the
    /// tracks together. Answer: `Event::ReplayGainAnalyzed`. Cancel with `ServiceHandle::cancel_tag_save`.
    AnalyzeReplayGain {
        request: u64,
        tracks: Vec<PathBuf>,
        album: bool,
    },
    ConfigChanged(Box<Config>),
}

/// The result of analyzing one track.
#[derive(Debug, Clone)]
pub struct TrackAnalysis {
    pub path: PathBuf,
    pub result: Result<RgValues, String>,
    /// The measured integrated loudness (for display), when the track could be measured.
    pub lufs: Option<f64>,
}

/// One file as the editor sees it when it opens.
#[derive(Debug, Clone)]
pub struct OpenedFile {
    pub path: PathBuf,
    /// The tags, or why the file can't be read.
    pub tags: Result<FileTags, String>,
    /// The audio payload now; pass it back in `FileJob::baseline` so a save notices changes.
    pub baseline: Option<Payload>,
    /// The last audio check of this file, if any.
    pub verification: Option<VerifyRecord>,
}

pub fn spawn(
    paths: AppPaths,
    config: Config,
    fs: AppFs,
    sink: EventSink,
    library: Sender<LibraryCommand>,
    cancel: Arc<AtomicBool>,
    shutdown: Receiver<()>,
) -> Result<Sender<TagEditCommand>, ServiceError> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let db = Db::open(&paths.database_file())?;
    std::thread::Builder::new()
        .name("melatonin-tagedit".into())
        .spawn(move || {
            let mut w = Worker {
                db,
                fs,
                sink,
                library,
                cancel,
                config,
            };
            loop {
                select! {
                    recv(rx) -> c => match c {
                        Ok(c) => w.handle(c),
                        Err(_) => return,
                    },
                    recv(shutdown) -> _ => return,
                }
            }
        })
        .map_err(|e| ServiceError::Other(e.to_string()))?;
    Ok(tx)
}

pub(crate) struct Worker {
    pub(crate) db: Db,
    pub(crate) fs: AppFs,
    pub(crate) sink: EventSink,
    pub(crate) library: Sender<LibraryCommand>,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) config: Config,
}

impl Worker {
    pub(crate) fn handle(&mut self, cmd: TagEditCommand) {
        match cmd {
            TagEditCommand::Open { request, paths } => {
                let files = paths.into_iter().map(|p| self.open(p)).collect();
                self.sink.send(Event::TagEditOpened { request, files });
            }
            TagEditCommand::Save {
                request,
                jobs,
                external,
            } => self.save(request, &jobs, &external),
            TagEditCommand::AnalyzeReplayGain { request, tracks, album } => self.analyze(request, &tracks, album),
            TagEditCommand::ConfigChanged(c) => self.config = *c,
        }
    }

    fn analyze(&mut self, request: u64, paths: &[PathBuf], album: bool) {
        use melatonin_audio::loudness::{analyze_album, analyze_track};
        self.cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut measured = Vec::new();
        let mut tracks = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            self.sink.send(Event::ReplayGainProgress {
                done: i,
                total: paths.len(),
            });
            match analyze_track(p, &self.cancel) {
                Ok(t) => {
                    tracks.push(TrackAnalysis {
                        path: p.clone(),
                        result: Ok(RgValues {
                            gain_db: t.gain_db(),
                            peak: t.true_peak,
                            r128_q78: t.r128_q78(),
                        }),
                        lufs: Some(t.integrated_lufs),
                    });
                    measured.push(t);
                }
                Err(melatonin_audio::loudness::LoudnessError::Cancelled) => break,
                Err(e) => tracks.push(TrackAnalysis {
                    path: p.clone(),
                    result: Err(e.to_string()),
                    lufs: None,
                }),
            }
        }
        let cancelled = self.cancel.load(std::sync::atomic::Ordering::Relaxed);
        let album = (album && !cancelled).then(|| {
            // An album needs every track measured.
            if measured.len() != paths.len() {
                return Err("some tracks could not be measured, so there is no album loudness".to_owned());
            }
            analyze_album(&measured.iter().collect::<Vec<_>>())
                .map(|a| RgValues {
                    gain_db: a.gain_db(),
                    peak: a.true_peak,
                    r128_q78: a.r128_q78(),
                })
                .map_err(|e| e.to_string())
        });
        self.sink.send(Event::ReplayGainAnalyzed {
            request,
            tracks,
            album,
            cancelled,
        });
    }

    fn open(&self, path: PathBuf) -> OpenedFile {
        let tags = formats::read(&path).map_err(|e| e.to_string());
        let baseline = formats::detect(&path)
            .ok()
            .and_then(|f| payload::extract(&path, f).ok());
        let verification = self.db.verification(&path).ok().flatten();
        OpenedFile {
            path,
            tags,
            baseline,
            verification,
        }
    }

    fn save(&mut self, request: u64, jobs: &[FileJob], external: &[ExternalArtOp]) {
        self.cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        let opts = SaveOptions {
            preserve_mtime: self.config.tag_editor.preserve_mtime,
        };
        let total = jobs.len();
        let sink = self.sink.clone();
        let reports = save::save_batch(&self.fs, jobs, &opts, &self.cancel, |done, r| {
            sink.send(Event::TagSaveProgress {
                done,
                total,
                current: r.path.clone(),
            });
        });
        let mut saved = Vec::new();
        for r in &reports {
            if let Some(rec) = record_of(r) {
                if let Err(e) = self.db.upsert_verification(&rec) {
                    tracing::warn!(path = %r.path.display(), "storing a verification record failed: {e}");
                }
                saved.push(r.path.clone());
            } else if matches!(r.outcome, Outcome::Failed { after_commit: true, .. }) {
                // The file was replaced but did not check out: keep the evidence.
                saved.push(r.path.clone());
            }
        }
        let art = save::apply_external_art(&self.fs, external);
        if !saved.is_empty() {
            // The scanner's size+mtime check can miss a save that kept the old mtime: force it.
            let _ = self.library.send(LibraryCommand::RescanPaths(saved));
        }
        let problems = reports
            .iter()
            .filter(|r| matches!(r.outcome, Outcome::Failed { .. }))
            .count()
            + art.iter().filter(|a| a.result.is_err()).count();
        if problems > 0 {
            self.sink.send(Event::Toast(format!(
                "{problems} change{} could not be saved. Open the results for details.",
                if problems == 1 { "" } else { "s" }
            )));
        }
        self.sink.send(Event::TagSaveFinished { request, reports, art });
    }
}

/// The verification record of a saved file: the audio is proven identical, so the digest is the
/// same as before.
fn record_of(r: &FileReport) -> Option<VerifyRecord> {
    let Outcome::Saved { status } = r.outcome else {
        return None;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let meta = std::fs::metadata(&r.path).ok();
    Some(VerifyRecord {
        path: r.path.clone(),
        checked_at: now,
        status,
        embedded: r.embedded.clone().unwrap_or(EmbeddedCheck::NotApplicable),
        comparison: Some(true),
        failure: None,
        detail: Some("checked when the tags were saved".into()),
        digest: r.payload.as_ref().and_then(|p| hex_to_digest(&p.audio)),
        digest_kind: Some(DIGEST_KIND.into()),
        file_size: r.size.or(meta.as_ref().map(std::fs::Metadata::len)).unwrap_or(0),
        file_mtime_ns: r.mtime_ns.or(meta.as_ref().map(mtime_ns)).unwrap_or(0),
    })
    .filter(|rec| rec.status != VerifyStatus::Failed)
}

#[cfg(test)]
mod tests;
