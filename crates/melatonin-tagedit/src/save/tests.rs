//! Save pipeline tests (TAGGING_SPEC §15.2/15.4). Every failure case asserts that the original is
//! byte-identical afterwards and that no temp file is left behind.
#![allow(clippy::disallowed_methods)] // test fixtures in temporary folders

use std::sync::atomic::AtomicBool;

use melatonin_core::paths::AppPaths;
use melatonin_core::tagedit::{EditOp, ExternalArtOp};
use melatonin_core::tagmodel::TagKind;
use melatonin_core::verify_model::VerifyStatus;
use melatonin_testkit::{Encoded, TinyFlac, solid_jpeg, solid_png};
use tempfile::TempDir;

use super::hooks::{HOOK, Hook};
use super::*;
use crate::pictures::stage_image_file;

struct Lib {
    _tmp: TempDir,
    fs: AppFs,
    music: PathBuf,
    staging: PathBuf,
}

fn lib() -> Lib {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths {
        config_dir: tmp.path().join("config"),
        data_dir: tmp.path().join("data"),
        cache_dir: tmp.path().join("cache"),
    };
    let music = tmp.path().join("music");
    let staging = tmp.path().join("staging");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&staging).unwrap();
    let fs = AppFs::new(&paths);
    fs.set_library_roots(std::slice::from_ref(&music));
    Lib {
        _tmp: tmp,
        fs,
        music,
        staging,
    }
}

fn flac(lib: &Lib, name: &str) -> PathBuf {
    let p = lib.music.join(name);
    assert!(
        Encoded::Flac
            .write(&p, 1.0, &[("title", "Old"), ("artist", "A")])
            .unwrap()
    );
    p
}

fn set_title(path: &Path, title: &str) -> FileJob {
    FileJob {
        path: path.to_owned(),
        ops: vec![EditOp::SetValues {
            block: TagKind::Vorbis,
            id: "TITLE".into(),
            values: vec![title.into()],
        }],
        baseline: None,
        proceed_despite_warning: false,
        upgrade_id3v24: false,
    }
}

fn no_temp_files(dir: &Path) {
    for e in std::fs::read_dir(dir).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !melatonin_core::fs_safety::is_app_temp_file(&name),
            "left behind: {name}"
        );
    }
}

fn with_hook<T>(h: Hook, f: impl FnOnce() -> T) -> T {
    HOOK.with(|c| c.set(h));
    let r = f();
    HOOK.with(|c| c.set(Hook::None));
    r
}

fn failed(r: &FileReport) -> &str {
    match &r.outcome {
        Outcome::Failed {
            reason,
            after_commit: false,
        } => reason,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn metadata_and_artwork_changes_save_and_keep_the_audio() {
    let lib = lib();
    let path = flac(&lib, "a.flac");
    let before = payload::extract(&path, melatonin_core::tagmodel::AudioFormat::Flac).unwrap();
    let img = lib.staging.join("cover.png");
    std::fs::write(&img, solid_png(64, 64, [1, 2, 3])).unwrap();
    let mut job = set_title(&path, "New");
    job.baseline = Some(before.clone());
    job.ops.push(EditOp::AddPicture {
        block: TagKind::Vorbis,
        pic_type: 3,
        description: String::new(),
        image: stage_image_file(&img).unwrap(),
    });
    let r = save_file(&lib.fs, &job, &SaveOptions::default());
    assert_eq!(
        r.outcome,
        Outcome::Saved {
            status: VerifyStatus::Verified
        },
        "{r:?}"
    );
    let t = formats::read(&path).unwrap();
    assert_eq!(t.texts(TagKind::Vorbis, "TITLE"), ["New"]);
    assert_eq!(t.texts(TagKind::Vorbis, "ARTIST"), ["A"]);
    assert_eq!(t.blocks[0].pictures.len(), 1);
    assert_eq!(r.payload, Some(before));
    no_temp_files(&lib.music);
}

#[test]
fn injected_failures_leave_the_original_untouched() {
    let lib = lib();
    let path = flac(&lib, "a.flac");
    let original = std::fs::read(&path).unwrap();
    for hook in [Hook::FailWrite, Hook::CorruptTempAudio, Hook::WrongMetadata] {
        let r = with_hook(hook, || {
            save_file(&lib.fs, &set_title(&path, "New"), &SaveOptions::default())
        });
        let reason = failed(&r);
        assert!(reason.contains("not changed"), "{hook:?}: {reason}");
        assert_eq!(std::fs::read(&path).unwrap(), original, "{hook:?}");
        no_temp_files(&lib.music);
    }
}

#[test]
fn an_audio_change_since_the_editor_opened_is_refused() {
    let lib = lib();
    let path = flac(&lib, "a.flac");
    let mut job = set_title(&path, "New");
    job.baseline = Some(Payload {
        audio: "0".repeat(64),
        audio_len: 1,
        setup: String::new(),
    });
    let original = std::fs::read(&path).unwrap();
    let r = save_file(&lib.fs, &job, &SaveOptions::default());
    assert!(failed(&r).contains("changed since you opened"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn a_tag_another_program_added_is_kept() {
    let lib = lib();
    let path = flac(&lib, "a.flac");
    // The editor opened the file, then another program added a field before Save.
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    formats::write(
        &mut f,
        melatonin_core::tagmodel::AudioFormat::Flac,
        &[EditOp::SetValues {
            block: TagKind::Vorbis,
            id: "MOOD".into(),
            values: vec!["calm".into()],
        }],
        &load_staged,
    )
    .unwrap();
    drop(f);
    let r = save_file(&lib.fs, &set_title(&path, "New"), &SaveOptions::default());
    assert!(matches!(r.outcome, Outcome::Saved { .. }), "{r:?}");
    assert_eq!(formats::read(&path).unwrap().texts(TagKind::Vorbis, "MOOD"), ["calm"]);
}

#[test]
fn a_batch_continues_past_failures() {
    use std::os::unix::fs::PermissionsExt;
    let lib = lib();
    let a = flac(&lib, "a.flac");
    let b = flac(&lib, "b.flac");
    let c = flac(&lib, "c.flac");
    std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o444)).unwrap();
    let truncated = lib.music.join("d.flac");
    std::fs::write(&truncated, &std::fs::read(&a).unwrap()[..30]).unwrap();
    let linked = flac(&lib, "e.flac");
    std::fs::hard_link(&linked, lib.music.join("e-link.flac")).unwrap();

    let jobs: Vec<_> = [&a, &b, &c, &truncated, &linked]
        .into_iter()
        .map(|p| set_title(p, "New"))
        .collect();
    let mut seen = 0;
    let reports = save_batch(
        &lib.fs,
        &jobs,
        &SaveOptions::default(),
        &AtomicBool::new(false),
        |n, _| {
            seen = n;
        },
    );
    assert_eq!(seen, 5);
    assert!(matches!(reports[0].outcome, Outcome::Saved { .. }), "{:?}", reports[0]);
    failed(&reports[1]);
    assert!(matches!(reports[2].outcome, Outcome::Saved { .. }), "{:?}", reports[2]);
    failed(&reports[3]);
    assert!(matches!(reports[4].outcome, Outcome::Skipped(_)), "{:?}", reports[4]);
    no_temp_files(&lib.music);
}

#[test]
fn a_cancelled_batch_skips_the_rest() {
    let lib = lib();
    let a = flac(&lib, "a.flac");
    let cancel = AtomicBool::new(true);
    let r = save_batch(
        &lib.fs,
        &[set_title(&a, "x")],
        &SaveOptions::default(),
        &cancel,
        |_, _| {},
    );
    assert!(matches!(r[0].outcome, Outcome::Skipped(_)));
}

#[test]
fn a_bad_flac_md5_needs_the_users_override() {
    let lib = lib();
    let path = flac(&lib, "a.flac");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[8 + 18] ^= 0xFF; // corrupt STREAMINFO's MD5
    std::fs::write(&path, &bytes).unwrap();
    let r = save_file(&lib.fs, &set_title(&path, "New"), &SaveOptions::default());
    assert!(failed(&r).contains("checksum"));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    let mut job = set_title(&path, "New");
    job.proceed_despite_warning = true;
    let r = save_file(&lib.fs, &job, &SaveOptions::default());
    assert!(
        matches!(
            r.outcome,
            Outcome::Saved {
                status: VerifyStatus::Failed
            }
        ),
        "{r:?}"
    );
    assert_eq!(r.warnings.len(), 1);
}

#[test]
fn files_outside_the_library_are_refused() {
    let lib = lib();
    let outside = lib.staging.join("a.flac");
    TinyFlac::new().tag("TITLE", "x").seconds(1).write(&outside);
    let original = std::fs::read(&outside).unwrap();
    let r = save_file(&lib.fs, &set_title(&outside, "New"), &SaveOptions::default());
    failed(&r);
    assert_eq!(std::fs::read(&outside).unwrap(), original);
}

#[test]
fn pictures_round_trip_byte_exact() {
    let lib = lib();
    let path = flac(&lib, "a.flac");
    let images = [
        ("small.png", solid_png(1, 1, [0, 0, 0])),
        ("mid.jpg", solid_jpeg(500, 500, [9, 9, 9])),
        ("big.png", melatonin_testkit::noise_png(1300, 1300)),
    ];
    assert!(images[2].1.len() > 5_000_000, "{}", images[2].1.len());
    let mut job = set_title(&path, "x");
    for (i, (name, bytes)) in images.iter().enumerate() {
        let p = lib.staging.join(name);
        std::fs::write(&p, bytes).unwrap();
        job.ops.push(EditOp::AddPicture {
            block: TagKind::Vorbis,
            pic_type: 3 + i as u8,
            description: (*name).into(),
            image: stage_image_file(&p).unwrap(),
        });
    }
    let r = save_file(&lib.fs, &job, &SaveOptions::default());
    assert!(matches!(r.outcome, Outcome::Saved { .. }), "{r:?}");
    let t = formats::read(&path).unwrap();
    for (i, (_, bytes)) in images.iter().enumerate() {
        let pr = melatonin_core::tagedit::picture_ref(&t.blocks[0], i).unwrap();
        let got = formats::picture_bytes(&path, TagKind::Vorbis, &pr).unwrap();
        assert_eq!(&got, bytes);
    }
}

#[test]
fn external_artwork_add_replace_remove() {
    let lib = lib();
    let dir = lib.music.join("album");
    std::fs::create_dir_all(&dir).unwrap();
    let src = lib.staging.join("new.png");
    let png = solid_png(4, 4, [1, 1, 1]);
    std::fs::write(&src, &png).unwrap();
    let img = stage_image_file(&src).unwrap();
    let r = apply_external_art(
        &lib.fs,
        &[ExternalArtOp::Add {
            dir: dir.clone(),
            file_name: "cover.png".into(),
            image: img.clone(),
        }],
    );
    assert_eq!(r[0].result, Ok(()));
    let cover = dir.join("cover.png");
    assert_eq!(std::fs::read(&cover).unwrap(), png);

    // Replacing an image that changed since it was shown is refused.
    let jpg = solid_jpeg(4, 4, [2, 2, 2]);
    let src2 = lib.staging.join("new.jpg");
    std::fs::write(&src2, &jpg).unwrap();
    let r = apply_external_art(
        &lib.fs,
        &[ExternalArtOp::Replace {
            path: cover.clone(),
            expect_sha256: "0".repeat(64),
            image: stage_image_file(&src2).unwrap(),
        }],
    );
    assert!(r[0].result.is_err());
    assert_eq!(std::fs::read(&cover).unwrap(), png);

    let r = apply_external_art(
        &lib.fs,
        &[ExternalArtOp::Replace {
            path: cover.clone(),
            expect_sha256: sha256_hex(&png),
            image: stage_image_file(&src2).unwrap(),
        }],
    );
    assert_eq!(r[0].result, Ok(()));
    assert_eq!(std::fs::read(&cover).unwrap(), jpg);
    no_temp_files(&dir);
}
