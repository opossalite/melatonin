//! The save pipeline (TAGGING_PLAN T3.4, TAGGING_SPEC §7.3). One file:
//!
//! - 1: read the latest tags (the file may have changed since the editor opened it).
//! - 2: pre-edit verification: the embedded checksum must not fail (unless the user overrode it).
//! - 3: baseline: the audio payload, compared with the one taken when the editor opened.
//! - 4–8: `AppFs::replace_verified` copies the file to a temp beside it, and [`formats::write`]
//!   applies only the ops to the temp.
//! - 9 and 11: verify the metadata: the temp re-read equals `apply(latest, ops)`. This includes
//!   every picture's SHA-256, so added pictures are byte-exact and untouched ones unchanged (§9.7).
//! - 10: verify the audio: the payloads are identical (or, if a payload can't be parsed, the
//!   decoded audio is).
//! - 12: commit (rename over the original) only when both checks passed.
//! - 13: re-open the committed file: same payload as the baseline, embedded check not newly failing.
//! - 14: report.
//!
//! A failure at any step leaves the original byte-identical. Files of a batch are independent.
//!
//! STATUS: pipeline, batch and external artwork done, with failure-injection tests. Not done:
//! progress events and verification records (the service, T3.5).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use melatonin_core::fs_safety::{AppFs, AudioCheck, ReplaceOptions, SafetyError};
use melatonin_core::tagedit::{EditOp, ExternalArtOp, apply};
use melatonin_core::verify_model::{EmbeddedCheck, VerifyStatus, verdict};

use crate::payload::{self, Payload, PayloadCheck};
use crate::pictures::{load_staged, sha256_hex};
use crate::{formats, verify};

/// One file to save.
#[derive(Debug, Clone)]
pub struct FileJob {
    pub path: PathBuf,
    pub ops: Vec<EditOp>,
    /// The payload taken when the editor opened the file (T5.1). `None` skips that check.
    pub baseline: Option<Payload>,
    /// The user saw the embedded-checksum warning in the preview and chose to save anyway.
    pub proceed_despite_warning: bool,
    /// Save an ID3v2.3 tag as ID3v2.4 (the profile's `id3v23 = "upgrade"`), so several values can be stored.
    pub upgrade_id3v24: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SaveOptions {
    /// `[tag_editor] preserve_mtime` (decision D3).
    pub preserve_mtime: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Saved {
        status: VerifyStatus,
    },
    /// Nothing was attempted (read-only file, no changes, hard link, cancelled).
    Skipped(String),
    /// Something went wrong; the original is untouched (except `after_commit`).
    Failed {
        reason: String,
        after_commit: bool,
    },
}

/// The result for one file, in plain language for the preview's result list.
#[derive(Debug, Clone)]
pub struct FileReport {
    pub path: PathBuf,
    pub outcome: Outcome,
    pub warnings: Vec<String>,
    /// For the verification record: the payload (unchanged by a save), the embedded check after
    /// saving, and the new size and mtime.
    pub payload: Option<Payload>,
    pub embedded: Option<EmbeddedCheck>,
    pub size: Option<u64>,
    pub mtime_ns: Option<i64>,
}

impl FileReport {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            outcome: Outcome::Skipped(String::new()),
            warnings: Vec::new(),
            payload: None,
            embedded: None,
            size: None,
            mtime_ns: None,
        }
    }
    fn fail(mut self, reason: impl Into<String>) -> Self {
        self.outcome = Outcome::Failed {
            reason: reason.into(),
            after_commit: false,
        };
        self
    }
    fn skip(mut self, reason: impl Into<String>) -> Self {
        self.outcome = Outcome::Skipped(reason.into());
        self
    }
}

/// Test hooks: inject failures without real disk faults.
#[cfg(test)]
pub(crate) mod hooks {
    use std::cell::Cell;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Hook {
        None,
        FailWrite,
        /// Flip a byte of the temp's audio after writing it.
        CorruptTempAudio,
        /// Make the metadata check fail.
        WrongMetadata,
    }
    thread_local! { pub static HOOK: Cell<Hook> = const { Cell::new(Hook::None) }; }
    pub fn get() -> Hook {
        HOOK.with(Cell::get)
    }
}

/// Save one file (steps 1–14).
pub fn save_file(fs: &AppFs, job: &FileJob, opts: &SaveOptions) -> FileReport {
    let report = FileReport::new(&job.path);
    if job.ops.is_empty() {
        return report.skip("no changes");
    }
    let format = match formats::detect(&job.path) {
        Ok(f) => f,
        Err(e) => return report.skip(e.to_string()),
    };
    // 1. Latest tags.
    let latest = match formats::read(&job.path) {
        Ok(t) => t,
        Err(e) => return report.fail(format!("the file could not be read ({e})")),
    };
    if let Some(why) = &latest.read_only_reason {
        return report.skip(format!("this file is not edited: {why}"));
    }
    // An upgraded ID3v2.3 tag is a v2.4 tag when the ops are applied (v2.4 allows several values).
    let mut base = latest.clone();
    if job.upgrade_id3v24
        && let Some(b) = base
            .blocks
            .iter_mut()
            .find(|b| b.kind == melatonin_core::tagmodel::TagKind::Id3v2)
        && b.version == Some(3)
    {
        b.version = Some(4);
    }
    let expected = match apply(&base, &job.ops) {
        Ok(t) => t,
        Err(e) => return report.fail(e.to_string()),
    };
    let mut report = report;
    if let Some(w) = &latest.preservation_warning {
        report.warnings.push(w.clone());
    }
    // 2. Pre-edit verification.
    let before_check = verify::embedded_check(&job.path, format);
    if matches!(before_check, EmbeddedCheck::Fail | EmbeddedCheck::Unreadable(_)) {
        if !job.proceed_despite_warning {
            return report.fail(
                "the file's own audio checksum does not match, so its audio may already be damaged; \
                 it was not changed (you can choose to save anyway in the preview)",
            );
        }
        report
            .warnings
            .push("saved although the file's own audio checksum did not match before saving".into());
    }
    // 3. Baseline.
    let baseline = match payload::extract(&job.path, format) {
        Ok(p) => p,
        Err(e) => return report.fail(format!("the audio could not be located in the file ({e})")),
    };
    if job.baseline.as_ref().is_some_and(|b| *b != baseline) {
        return report.fail("the audio of this file changed since you opened the editor; reopen it and try again");
    }
    // 4–12.
    let mut used_decoded = false;
    let result = fs.replace_verified(
        &job.path,
        ReplaceOptions {
            preserve_mtime: opts.preserve_mtime,
        },
        |tmp| {
            #[cfg(test)]
            if hooks::get() == hooks::Hook::FailWrite {
                return Err("injected write failure".into());
            }
            formats::write_with(tmp, format, &job.ops, &load_staged, job.upgrade_id3v24).map_err(|e| e.to_string())?;
            #[cfg(test)]
            if hooks::get() == hooks::Hook::CorruptTempAudio {
                corrupt_audio(tmp, format);
            }
            Ok(())
        },
        |original, tmp| {
            // 9 + 11. Metadata, pictures included.
            let mut f = std::fs::File::open(tmp).map_err(|e| e.to_string())?;
            let written = formats::read_from(&mut f, format).map_err(|e| e.to_string())?;
            #[allow(unused_mut)]
            let mut matches = written.normalized() == expected.normalized();
            #[cfg(test)]
            if hooks::get() == hooks::Hook::WrongMetadata {
                matches = false;
            }
            if !matches {
                return Ok(AudioCheck::Differs(
                    "the written tags did not read back as intended".into(),
                ));
            }
            // 10. Audio.
            match payload::compare(original, tmp, format) {
                Ok(PayloadCheck::Same) => Ok(AudioCheck::Same),
                Ok(PayloadCheck::Differs(why)) => Ok(AudioCheck::Differs(format!("the audio changed: {why}"))),
                Err(e) => {
                    tracing::warn!(path = %original.display(), error = %e, "payload unreadable; comparing decoded audio");
                    used_decoded = true;
                    match verify::compare_decoded(original, tmp) {
                        Ok(true) => Ok(AudioCheck::Same),
                        Ok(false) => Ok(AudioCheck::Differs("the decoded audio changed".into())),
                        Err(e) => Err(e.to_string()),
                    }
                }
            }
        },
    );
    let outcome = match result {
        Ok(o) => o,
        Err(e) => return report_safety_error(report, e),
    };
    // 13. After the commit.
    let committed = &outcome.path;
    let after = payload::extract(committed, format);
    let after_check = verify::embedded_check(committed, format);
    let newly_failing = matches!(after_check, EmbeddedCheck::Fail) && !matches!(before_check, EmbeddedCheck::Fail);
    if after.as_ref().ok() != Some(&baseline) || newly_failing {
        tracing::error!(path = %committed.display(), "verification failed after saving");
        report.outcome = Outcome::Failed {
            reason: "Verification failed after saving. The file was replaced, but its audio does not match \
                     what it was before. Restore it from a backup."
                .into(),
            after_commit: true,
        };
        report.embedded = Some(after_check);
        return report;
    }
    // 14.
    let v = verdict(&after_check, Some(true));
    let status = if used_decoded && v.status == VerifyStatus::Verified {
        VerifyStatus::VerifiedByComparison
    } else {
        v.status
    };
    report.outcome = Outcome::Saved { status };
    report.payload = Some(baseline);
    report.embedded = Some(after_check);
    report.size = Some(outcome.size);
    report.mtime_ns = Some(outcome.mtime_ns);
    report
}

fn report_safety_error(report: FileReport, e: SafetyError) -> FileReport {
    match e {
        SafetyError::HardLinked { .. } => {
            report.skip("the file has other hard links; it was skipped so they keep their content".to_string())
        }
        SafetyError::WriteFailed { message, .. } => {
            report.fail(format!("writing the tags failed ({message}); the file was not changed"))
        }
        SafetyError::VerifyFailed { message, .. } => report.fail(format!(
            "the result could not be checked ({message}); the file was not changed"
        )),
        SafetyError::NotSame { reason, .. } => report.fail(format!("{reason}; the file was not changed")),
        other => report.fail(format!("{other}; the file was not changed")),
    }
}

/// Save many files (TAGGING_SPEC §7.5). Files are independent; one failure never stops the
/// others. `cancel` is checked between files, never in the middle of one. `progress(done, report)`
/// runs after every file.
pub fn save_batch(
    fs: &AppFs,
    jobs: &[FileJob],
    opts: &SaveOptions,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, &FileReport),
) -> Vec<FileReport> {
    let mut out = Vec::with_capacity(jobs.len());
    for (i, job) in jobs.iter().enumerate() {
        let report = if cancel.load(Ordering::Relaxed) {
            FileReport::new(&job.path).skip("cancelled before this file was started")
        } else {
            save_file(fs, job, opts)
        };
        progress(i + 1, &report);
        out.push(report);
    }
    out
}

/// The result of one external artwork operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtReport {
    pub path: PathBuf,
    pub result: Result<(), String>,
}

/// Apply external artwork ops (cover.jpg and friends). Run them after the audio files of the same
/// folder. Removing moves the file to the Trash.
pub fn apply_external_art(fs: &AppFs, ops: &[ExternalArtOp]) -> Vec<ArtReport> {
    ops.iter()
        .map(|op| {
            let (path, result) = match op {
                ExternalArtOp::Add { dir, file_name, image } => {
                    let path = dir.join(file_name);
                    let r = load_staged(image)
                        .map_err(|e| e.to_string())
                        .and_then(|bytes| fs.create_library_file(&path, &bytes).map_err(|e| e.to_string()));
                    (path, r)
                }
                ExternalArtOp::Replace {
                    path,
                    expect_sha256,
                    image,
                } => (path.clone(), replace_art(fs, path, expect_sha256, image)),
                ExternalArtOp::Remove { path, expect_sha256 } => {
                    let r = unchanged(path, expect_sha256)
                        .and_then(|()| fs.trash_library_image(path).map_err(|e| e.to_string()));
                    (path.clone(), r)
                }
            };
            ArtReport { path, result }
        })
        .collect()
}

/// The image must still be the one the user saw.
fn unchanged(path: &Path, expect_sha256: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{} could not be read ({e})", path.display()))?;
    if sha256_hex(&bytes) != expect_sha256 {
        return Err(format!(
            "{} changed since the editor opened; it was left alone",
            path.display()
        ));
    }
    Ok(())
}

fn replace_art(
    fs: &AppFs,
    path: &Path,
    expect_sha256: &str,
    image: &melatonin_core::tagedit::StagedImage,
) -> Result<(), String> {
    unchanged(path, expect_sha256)?;
    let bytes = load_staged(image).map_err(|e| e.to_string())?;
    let want = image.sha256.clone();
    fs.replace_library_image(path, &bytes, |_, tmp| {
        let got = std::fs::read(tmp).map_err(|e| e.to_string())?;
        Ok(if sha256_hex(&got) == want {
            AudioCheck::Same
        } else {
            AudioCheck::Differs("the written image differs from the chosen one".into())
        })
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}

#[cfg(test)]
fn corrupt_audio(tmp: &mut std::fs::File, format: melatonin_core::tagmodel::AudioFormat) {
    use std::io::{Read, Seek, SeekFrom, Write};
    let _ = format;
    let len = tmp.metadata().unwrap().len();
    let at = len - len / 4; // well inside the audio for every fixture used
    let mut b = [0u8; 1];
    tmp.seek(SeekFrom::Start(at)).unwrap();
    tmp.read_exact(&mut b).unwrap();
    tmp.seek(SeekFrom::Start(at)).unwrap();
    tmp.write_all(&[b[0] ^ 0x5A]).unwrap();
}

#[cfg(test)]
mod tests;
