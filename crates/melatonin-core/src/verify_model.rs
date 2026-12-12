//! Audio-integrity verification results (TAGGING_SPEC §8, docs/TAGGING_PLAN.md T2.4).
//!
//! The checks themselves live in `melatonin-tagedit::verify`; this module only defines the results,
//! how they combine into a status, and the per-album summary. Pure.
//!
//! STATUS: types, status rules, records and album summary done and tested. Storage is
//! `melatonin-storage::verification` (migration v2). The background verifier is not built yet (T2.5).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One stored verification result for a file (the `verification` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRecord {
    pub path: PathBuf,
    /// Unix seconds.
    pub checked_at: i64,
    pub status: VerifyStatus,
    pub embedded: EmbeddedCheck,
    /// `Some(true/false)` when the audio was compared with a baseline or the original.
    pub comparison: Option<bool>,
    pub failure: Option<FailureKind>,
    pub detail: Option<String>,
    /// SHA-256 of the audio payload: the baseline for later checks (decision D5).
    pub digest: Option<[u8; 32]>,
    /// What `digest` is a digest of, e.g. `"payload-sha256-v1"`.
    pub digest_kind: Option<String>,
    /// The file's size and mtime when it was checked: a change makes the record stale.
    pub file_size: u64,
    pub file_mtime_ns: i64,
}

/// Result of the format's own checksum (FLAC STREAMINFO MD5, WavPack MD5) against a full decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmbeddedCheck {
    Pass,
    Fail,
    /// The format supports one, but this file has none (e.g. an all-zero FLAC MD5). Not a failure.
    Missing,
    /// The format has no embedded audio checksum (MP3, MP4, Ogg).
    NotApplicable,
    /// The file could not be decoded.
    Unreadable(String),
}

/// The status shown to the user (TAGGING_SPEC §8.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VerifyStatus {
    /// Embedded checks passed and the full audio comparison passed.
    Verified,
    /// No usable embedded checksum, but the full comparison passed.
    VerifiedByComparison,
    /// Not enough information yet (e.g. only a baseline was recorded).
    Unverified,
    /// A check failed, the audio differs, or the file is unreadable.
    Failed,
}

/// Why a check failed (TAGGING_SPEC §8.6: say which problem it was).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailureKind {
    ChecksumMismatch,
    AudioDiffers,
    Unreadable,
    /// The payload digest no longer matches the stored baseline (decision D5). The user can accept
    /// the new audio as the baseline.
    AudioChangedSinceBaseline,
}

/// The outcome of one verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub status: VerifyStatus,
    pub failure: Option<FailureKind>,
}

/// Combine the checks of one run.
/// - `embedded`: the embedded checksum result.
/// - `comparison`: `Some(true/false)` if the audio was compared (with the original file during a
///   save, or with the stored baseline digest during a periodic check); `None` if there was nothing
///   to compare against (first periodic check: the digest becomes the baseline).
pub fn verdict(embedded: &EmbeddedCheck, comparison: Option<bool>) -> Verdict {
    let fail = |kind| Verdict {
        status: VerifyStatus::Failed,
        failure: Some(kind),
    };
    match (embedded, comparison) {
        (EmbeddedCheck::Unreadable(_), _) => fail(FailureKind::Unreadable),
        (EmbeddedCheck::Fail, _) => fail(FailureKind::ChecksumMismatch),
        (_, Some(false)) => fail(FailureKind::AudioDiffers),
        (EmbeddedCheck::Pass, _) => Verdict {
            status: VerifyStatus::Verified,
            failure: None,
        },
        (EmbeddedCheck::Missing | EmbeddedCheck::NotApplicable, Some(true)) => Verdict {
            status: VerifyStatus::VerifiedByComparison,
            failure: None,
        },
        (EmbeddedCheck::Missing | EmbeddedCheck::NotApplicable, None) => Verdict {
            status: VerifyStatus::Unverified,
            failure: None,
        },
    }
}

/// A periodic check's comparison with the baseline is reported as its own failure kind, so the UI
/// can offer "accept as the new baseline" (D5).
pub fn periodic_verdict(embedded: &EmbeddedCheck, baseline_matches: Option<bool>) -> Verdict {
    let mut v = verdict(embedded, baseline_matches);
    if v.failure == Some(FailureKind::AudioDiffers) {
        v.failure = Some(FailureKind::AudioChangedSinceBaseline);
    }
    v
}

/// Per-album counts (TAGGING_SPEC §8.7). Derived from track records, never stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumIntegrity {
    pub verified: u32,
    pub by_comparison: u32,
    pub not_checked: u32,
    pub unverified: u32,
    pub missing_checksum: u32,
    pub failed: u32,
    pub unreadable: u32,
}

impl AlbumIntegrity {
    /// Add one track: its latest verdict and embedded result, or `None` if never checked.
    pub fn add(&mut self, record: Option<(&Verdict, &EmbeddedCheck)>) {
        let Some((v, e)) = record else {
            self.not_checked += 1;
            return;
        };
        match v.status {
            VerifyStatus::Verified => self.verified += 1,
            VerifyStatus::VerifiedByComparison => self.by_comparison += 1,
            VerifyStatus::Unverified => self.unverified += 1,
            VerifyStatus::Failed if v.failure == Some(FailureKind::Unreadable) => self.unreadable += 1,
            VerifyStatus::Failed => self.failed += 1,
        }
        if *e == EmbeddedCheck::Missing {
            self.missing_checksum += 1;
        }
    }

    /// Something the user should look at (badge, decision D12).
    pub fn has_problems(&self) -> bool {
        self.failed + self.unreadable > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_rules_follow_the_spec() {
        use EmbeddedCheck::*;
        use VerifyStatus::*;
        let s = |e, c| verdict(&e, c).status;
        assert_eq!(s(Pass, Some(true)), Verified);
        assert_eq!(
            s(Pass, None),
            Verified,
            "an MD5 checked against a full decode is proof enough"
        );
        assert_eq!(s(Missing, Some(true)), VerifiedByComparison);
        assert_eq!(s(NotApplicable, Some(true)), VerifiedByComparison);
        assert_eq!(s(NotApplicable, None), Unverified, "first check: baseline only");
        assert_eq!(
            s(Fail, Some(true)),
            Failed,
            "a bad checksum fails even if the copy matches"
        );
        assert_eq!(s(Pass, Some(false)), Failed);
        assert_eq!(
            verdict(&Unreadable("x".into()), Some(true)).failure,
            Some(FailureKind::Unreadable)
        );
        assert_eq!(
            periodic_verdict(&NotApplicable, Some(false)).failure,
            Some(FailureKind::AudioChangedSinceBaseline)
        );
    }

    #[test]
    fn album_summary_counts_each_track() {
        let mut a = AlbumIntegrity::default();
        let ok = verdict(&EmbeddedCheck::Pass, None);
        let cmp = verdict(&EmbeddedCheck::Missing, Some(true));
        let bad = verdict(&EmbeddedCheck::Fail, None);
        let unread = verdict(&EmbeddedCheck::Unreadable("x".into()), None);
        a.add(Some((&ok, &EmbeddedCheck::Pass)));
        a.add(Some((&cmp, &EmbeddedCheck::Missing)));
        a.add(Some((&bad, &EmbeddedCheck::Fail)));
        a.add(Some((&unread, &EmbeddedCheck::Unreadable("x".into()))));
        a.add(None);
        assert_eq!(
            a,
            AlbumIntegrity {
                verified: 1,
                by_comparison: 1,
                not_checked: 1,
                unverified: 0,
                missing_checksum: 1,
                failed: 1,
                unreadable: 1
            }
        );
        assert!(a.has_problems());
    }
}
