#![allow(clippy::disallowed_methods)] // test fixtures in temporary folders

use std::fs::OpenOptions;

use melatonin_core::tagedit::EditOp;
use melatonin_core::tagmodel::TagKind;
use melatonin_testkit::{Encoded, TinyFlac, TinyMp3, solid_png};

use super::*;
use crate::formats;
use crate::pictures::{load_staged, stage_image_file};

fn tag_ops(dir: &Path, kind: TagKind) -> Vec<EditOp> {
    let img = dir.join("big.png");
    std::fs::write(&img, solid_png(300, 300, [1, 2, 3])).unwrap();
    let id = match kind {
        TagKind::Vorbis => "TITLE",
        TagKind::Id3v2 => "TIT2",
        TagKind::Mp4 => "©nam",
        TagKind::Ape => "Title",
        TagKind::Id3v1 => unreachable!(),
    };
    vec![
        EditOp::SetValues {
            block: kind,
            id: id.into(),
            values: vec!["A much longer title than before, to make the tag grow ".repeat(20)],
        },
        EditOp::AddPicture {
            block: kind,
            pic_type: 3,
            description: String::new(),
            image: stage_image_file(&img).unwrap(),
        },
    ]
}

fn write_copy(path: &Path, ops: &[EditOp]) -> std::path::PathBuf {
    let copy = path.with_extension(format!("copy.{}", path.extension().unwrap().to_string_lossy()));
    std::fs::copy(path, &copy).unwrap();
    let format = formats::detect(path).unwrap();
    let mut f = OpenOptions::new().read(true).write(true).open(&copy).unwrap();
    formats::write(&mut f, format, ops, &load_staged).unwrap();
    copy
}

fn flip_middle(path: &Path) {
    let mut b = std::fs::read(path).unwrap();
    let mid = b.len() * 2 / 3;
    b[mid] ^= 0x55;
    std::fs::write(path, b).unwrap();
}

#[test]
fn tag_writes_keep_the_payload_and_audio_changes_are_caught() {
    let dir = tempfile::tempdir().unwrap();
    let mut tested = 0;
    for kind in Encoded::ALL {
        let path = dir.path().join(format!("{kind:?}.{}", kind.extension()));
        if !kind.write(&path, 2.0, &[("title", "x")]).unwrap() {
            eprintln!("skipped {kind:?}: encoder not installed");
            continue;
        }
        let format = formats::detect(&path).unwrap();
        let p = extract(&path, format).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        assert!(p.audio_len > 1000, "{kind:?}: {p:?}");

        let written = write_copy(&path, &tag_ops(dir.path(), format.primary_tag()));
        assert_ne!(std::fs::read(&path).unwrap(), std::fs::read(&written).unwrap());
        assert_eq!(
            compare(&path, &written, format).unwrap(),
            PayloadCheck::Same,
            "{kind:?}"
        );

        flip_middle(&written);
        assert!(
            !matches!(compare(&path, &written, format), Ok(PayloadCheck::Same)),
            "{kind:?}: a changed audio byte went unnoticed"
        );
        tested += 1;
    }
    assert!(tested >= 4);
}

#[test]
fn mp3_trailing_tags_are_not_audio() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp3");
    let b = dir.path().join("b.mp3");
    TinyMp3::new().frame("TIT2", "x").write(&a);
    TinyMp3::new()
        .v23()
        .frame("TIT2", "a different tag")
        .apic(3, "image/png", "", solid_png(4, 4, [0, 0, 0]))
        .id3v1("v1")
        .write(&b);
    assert_eq!(compare(&a, &b, AudioFormat::Mp3).unwrap(), PayloadCheck::Same);
    let c = dir.path().join("c.mp3");
    TinyMp3::new().frame("TIT2", "x").mpeg_frames(9).write(&c);
    assert!(matches!(
        compare(&a, &c, AudioFormat::Mp3).unwrap(),
        PayloadCheck::Differs(_)
    ));
}

#[test]
fn flac_streaminfo_is_part_of_the_payload() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.flac");
    let b = dir.path().join("b.flac");
    TinyFlac::new().tag("TITLE", "x").seconds(10).write(&a);
    TinyFlac::new()
        .tag("TITLE", "y")
        .tag("ARTIST", "z")
        .seconds(10)
        .write(&b);
    assert_eq!(compare(&a, &b, AudioFormat::Flac).unwrap(), PayloadCheck::Same);
    let c = dir.path().join("c.flac");
    TinyFlac::new().tag("TITLE", "x").seconds(11).write(&c);
    assert!(matches!(
        compare(&a, &c, AudioFormat::Flac).unwrap(),
        PayloadCheck::Differs(_)
    ));
}
