//! Verifier tests on GStreamer-made fixtures (skipped when an encoder is missing).
#![allow(clippy::disallowed_methods)] // test fixtures in temporary folders

use melatonin_core::tagmodel::AudioFormat;
use melatonin_testkit::Encoded;

use super::*;

struct Fx {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    verifier: Verifier,
    events: async_channel::Receiver<Event>,
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("music");
    std::fs::create_dir_all(&dir).unwrap();
    let (tx, rx) = async_channel::unbounded();
    let cfg = VerificationConfig {
        delay_between_files_ms: 0,
        ..Default::default()
    };
    Fx {
        dir,
        verifier: Verifier::new(
            Db::open_in_memory().unwrap(),
            cfg,
            EventSink(tx),
            Arc::new(AtomicBool::new(false)),
        ),
        events: rx,
        _tmp: tmp,
    }
}

fn file(fx: &Fx, kind: Encoded, name: &str) -> Option<PathBuf> {
    let p = fx.dir.join(name);
    kind.write(&p, 1.0, &[("title", "x")]).unwrap().then_some(p)
}

fn drain(fx: &Fx) -> Vec<Event> {
    std::iter::from_fn(|| fx.events.try_recv().ok()).collect()
}

#[test]
fn a_flac_passes_by_its_checksum_and_a_damaged_one_fails() {
    let mut f = fx();
    let Some(p) = file(&f, Encoded::Flac, "a.flac") else {
        return;
    };
    let r = f.verifier.check(&p).unwrap();
    assert_eq!((r.status, r.embedded), (VerifyStatus::Verified, EmbeddedCheck::Pass));
    assert!(r.digest.is_some());
    // Corrupt the MD5.
    let mut b = std::fs::read(&p).unwrap();
    b[8 + 18] ^= 0xFF;
    std::fs::write(&p, b).unwrap();
    let r = f.verifier.check(&p).unwrap();
    assert_eq!(r.status, VerifyStatus::Failed);
    assert_eq!(r.failure, Some(FailureKind::ChecksumMismatch));
}

#[test]
fn without_a_checksum_the_second_check_matches_the_baseline() {
    let mut f = fx();
    let Some(p) = file(&f, Encoded::Vorbis, "a.ogg") else {
        return;
    };
    let first = f.verifier.check(&p).unwrap();
    assert_eq!(first.status, VerifyStatus::Unverified, "only a baseline was recorded");
    let second = f.verifier.check(&p).unwrap();
    assert_eq!(second.status, VerifyStatus::VerifiedByComparison);
}

#[test]
fn a_tag_change_keeps_the_status_but_an_audio_change_fails_until_accepted() {
    let mut f = fx();
    let Some(p) = file(&f, Encoded::Vorbis, "a.ogg") else {
        return;
    };
    f.verifier.check(&p);
    f.verifier.check(&p);

    // A tag-only change (what an external tag editor does).
    let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&p).unwrap();
    let ops = [melatonin_core::tagedit::EditOp::SetValues {
        block: melatonin_core::tagmodel::TagKind::Vorbis,
        id: "TITLE".into(),
        values: vec!["a much longer title ".repeat(30)],
    }];
    melatonin_tagedit::formats::write(
        &mut file,
        AudioFormat::OggVorbis,
        &ops,
        &melatonin_tagedit::pictures::load_staged,
    )
    .unwrap();
    drop(file);
    assert_eq!(f.verifier.check(&p).unwrap().status, VerifyStatus::VerifiedByComparison);

    // The audio is replaced by other, valid audio (e.g. a re-encode by another program).
    Encoded::Vorbis.write(&p, 1.5, &[("title", "x")]).unwrap();
    let r = f.verifier.check(&p).unwrap();
    assert_eq!(r.status, VerifyStatus::Failed);
    assert_eq!(r.failure, Some(FailureKind::AudioChangedSinceBaseline));
    // Still failing next time: the old baseline is kept.
    assert_eq!(
        f.verifier.check(&p).unwrap().failure,
        Some(FailureKind::AudioChangedSinceBaseline)
    );

    f.verifier.accept_baseline(&p);
    let stored = f.verifier.db.verification(&p).unwrap().unwrap();
    assert_ne!(stored.status, VerifyStatus::Failed, "{stored:?}");
    assert_eq!(f.verifier.check(&p).unwrap().failure, None);
}

#[test]
fn damaged_audio_is_a_failure() {
    let mut f = fx();
    let Some(p) = file(&f, Encoded::Vorbis, "a.ogg") else {
        return;
    };
    f.verifier.check(&p);
    let mut b = std::fs::read(&p).unwrap();
    let n = b.len();
    b[n * 3 / 4] ^= 0x55;
    std::fs::write(&p, b).unwrap();
    assert_eq!(f.verifier.check(&p).unwrap().status, VerifyStatus::Failed);
}

#[test]
fn an_unreadable_file_is_a_failure_not_a_crash() {
    let mut f = fx();
    let p = f.dir.join("broken.flac");
    std::fs::write(&p, b"fLaC nope").unwrap();
    let r = f.verifier.check(&p).unwrap();
    assert_eq!(
        (r.status, r.failure),
        (VerifyStatus::Failed, Some(FailureKind::Unreadable))
    );
    assert!(f.verifier.check(&f.dir.join("gone.flac")).is_none());
}

#[test]
fn a_manual_run_reports_progress_and_a_summary_and_can_be_cancelled() {
    let mut f = fx();
    let (Some(a), Some(b)) = (file(&f, Encoded::Flac, "a.flac"), file(&f, Encoded::Flac, "b.flac")) else {
        return;
    };
    f.verifier.handle(VerifyCommand::Tracks(vec![a.clone(), b.clone()]));
    f.verifier.step();
    f.verifier.step();
    let events = drain(&f);
    assert!(
        events.iter().any(|e| matches!(
            e,
            Event::VerifyFinished {
                checked: 2,
                problems: 0,
                manual: true
            }
        )),
        "{events:?}"
    );

    f.verifier.handle(VerifyCommand::Tracks(vec![a, b]));
    f.verifier.step();
    f.verifier.handle(VerifyCommand::Cancel);
    let events = drain(&f);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::VerifyFinished { checked: 1, .. })),
        "{events:?}"
    );
    assert!(f.verifier.queue.is_empty());
}
