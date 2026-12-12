//! Format tests: the round-trip gate (TAGGING_PLAN T1.5) and writer tests (T3.3).
//! Real encodes come from GStreamer (`melatonin_testkit::Encoded`); a missing encoder skips that
//! format with a message.
#![allow(clippy::disallowed_methods)] // test fixtures in temporary folders

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use melatonin_core::tagedit::{EditOp, StagedImage, apply, picture_ref};
use melatonin_core::tagmodel::{AudioFormat, NativeValue, TagKind};
use melatonin_testkit::{Encoded, TinyFlac, TinyMp3, solid_jpeg, solid_png};

use super::*;
use crate::pictures::{load_staged, sha256_hex, stage_image_file};

/// Every format with an encoder installed: (format, file with a few tags).
fn encoded(dir: &Path) -> Vec<(Encoded, PathBuf)> {
    let mut out = Vec::new();
    for kind in Encoded::ALL {
        let path = dir.join(format!("{kind:?}.{}", kind.extension()));
        let tags = [
            ("title", "Song"),
            ("artist", "Some Artist"),
            ("album", "An Album"),
            ("track-number", "3"),
        ];
        match kind.write(&path, 1.0, &tags) {
            Ok(true) => {
                out.push((kind, path));
            }
            Ok(false) => eprintln!("skipped {kind:?}: encoder not installed"),
            Err(e) => panic!("{kind:?}: {e}"),
        }
    }
    assert!(out.len() >= 4, "too few encoders installed: {out:?}");
    out
}

fn copy(src: &Path, name: &str) -> PathBuf {
    let dst = src.with_file_name(name);
    std::fs::copy(src, &dst).unwrap();
    dst
}

/// Write `ops` into `path` in place (tests only; the app always writes to a temp copy).
fn write_ops(path: &Path, ops: &[EditOp]) -> crate::Result<()> {
    let format = detect(path)?;
    let mut f: File = OpenOptions::new().read(true).write(true).open(path).unwrap();
    write(&mut f, format, ops, &load_staged)
}

fn image(dir: &Path, name: &str, bytes: &[u8]) -> StagedImage {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    stage_image_file(&p).unwrap()
}

/// The id of a custom field in each tag kind.
fn custom_id(kind: TagKind) -> &'static str {
    match kind {
        TagKind::Vorbis => "ERA",
        TagKind::Id3v2 => "TXXX:ERA",
        TagKind::Mp4 => "----:com.apple.iTunes:ERA",
        TagKind::Ape => "Era",
        TagKind::Id3v1 => unreachable!(),
    }
}

fn title_id(kind: TagKind) -> &'static str {
    match kind {
        TagKind::Vorbis => "TITLE",
        TagKind::Id3v2 => "TIT2",
        TagKind::Mp4 => "©nam",
        TagKind::Ape => "Title",
        TagKind::Id3v1 => unreachable!(),
    }
}

#[test]
fn every_format_reads_its_native_ids() {
    let dir = tempfile::tempdir().unwrap();
    for (kind, path) in encoded(dir.path()) {
        let tags = read(&path).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        assert!(tags.read_only_reason.is_none(), "{kind:?}: {:?}", tags.read_only_reason);
        assert!(
            tags.preservation_warning.is_none(),
            "{kind:?}: {:?}",
            tags.preservation_warning
        );
        let primary = tags.format.primary_tag();
        assert_eq!(
            tags.texts(primary, title_id(primary)),
            ["Song"],
            "{kind:?}: {:#?}",
            tags.blocks
        );
    }
}

/// T1.5: writing with no edits keeps every entry and picture.
#[test]
fn an_unchanged_write_keeps_everything() {
    let dir = tempfile::tempdir().unwrap();
    for (kind, path) in encoded(dir.path()) {
        // Give each file a picture and a custom field first, then write again with no ops.
        let primary = read(&path).unwrap().format.primary_tag();
        let img = image(dir.path(), "c.png", &solid_png(8, 8, [9, 9, 9]));
        write_ops(
            &path,
            &[
                EditOp::SetValues {
                    block: primary,
                    id: custom_id(primary).into(),
                    values: vec!["Late".into()],
                },
                EditOp::AddPicture {
                    block: primary,
                    pic_type: 3,
                    description: String::new(),
                    image: img,
                },
            ],
        )
        .unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        let before = read(&path).unwrap();
        let again = copy(&path, &format!("again.{}", kind.extension()));
        write_ops(&again, &[]).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        let after = read(&again).unwrap();
        assert_eq!(before.normalized(), after.normalized(), "{kind:?}");
        assert_eq!(before.blocks[0].pictures.len(), 1, "{kind:?}");
    }
}

/// T3.3: every op, written and read back, gives exactly `apply(before, ops)`.
#[test]
fn written_ops_read_back_as_applied() {
    let dir = tempfile::tempdir().unwrap();
    let png = solid_png(16, 8, [200, 10, 10]);
    let jpg = solid_jpeg(8, 16, [10, 200, 10]);
    for (kind, path) in encoded(dir.path()) {
        let before = read(&path).unwrap();
        let primary = before.format.primary_tag();
        let mp4 = primary == TagKind::Mp4;
        let mut ops = vec![
            EditOp::SetValues {
                block: primary,
                id: title_id(primary).into(),
                values: vec!["Новое имя ✓".into()],
            },
            EditOp::SetValues {
                block: primary,
                id: custom_id(primary).into(),
                values: vec!["one".into(), "two".into(), "two".into()],
            },
            EditOp::AddPicture {
                block: primary,
                pic_type: 3,
                description: String::new(),
                image: image(dir.path(), "a.png", &png),
            },
        ];
        if !mp4 {
            ops.push(EditOp::AddPicture {
                block: primary,
                pic_type: 4,
                description: "back".into(),
                image: image(dir.path(), "b.jpg", &jpg),
            });
        }
        let expected = apply(&before, &ops).unwrap();
        write_ops(&path, &ops).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        let after = read(&path).unwrap();
        assert_eq!(
            after.normalized(),
            expected.normalized(),
            "{kind:?}\n{:#?}",
            after.blocks
        );

        // Picture bytes come back exactly (TAGGING_SPEC §9.7).
        let block = after.block(primary).unwrap();
        let r = picture_ref(block, 0).unwrap();
        assert_eq!(
            sha256_hex(&picture_bytes(&path, primary, &r).unwrap()),
            sha256_hex(&png),
            "{kind:?}"
        );

        // Replace the first picture, remove nothing else.
        let ops2 = vec![EditOp::ReplacePicture {
            block: primary,
            target: r,
            pic_type: 3,
            description: String::new(),
            image: Some(image(dir.path(), "c.jpg", &jpg)),
        }];
        let expected = apply(&after, &ops2).unwrap();
        write_ops(&path, &ops2).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        assert_eq!(read(&path).unwrap().normalized(), expected.normalized(), "{kind:?}");

        // Remove the custom field again.
        let ops3 = vec![EditOp::RemoveId {
            block: primary,
            id: custom_id(primary).into(),
        }];
        write_ops(&path, &ops3).unwrap();
        assert!(
            read(&path).unwrap().texts(primary, custom_id(primary)).is_empty(),
            "{kind:?}"
        );
    }
}

#[test]
fn flac_keeps_unknown_blocks_spelling_order_and_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.flac");
    TinyFlac::new()
        .tags(&[("title", "T"), ("Artist", "A"), ("Artist", "A"), ("CUSTOM_RATING", "5")])
        .raw_block(2, b"TEST some application data".to_vec())
        .picture(4, "image/png", "back side", solid_png(2, 2, [1, 1, 1]))
        .picture(3, "image/png", "", solid_png(3, 3, [2, 2, 2]))
        .seconds(1)
        .write(&path);
    let before = read(&path).unwrap();
    let ids: Vec<_> = before.blocks[0].entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["title", "Artist", "CUSTOM_RATING"]);
    assert_eq!(before.texts(TagKind::Vorbis, "ARTIST"), ["A", "A"], "duplicates kept");
    let original_bytes = std::fs::read(&path).unwrap();

    write_ops(
        &path,
        &[EditOp::SetValues {
            block: TagKind::Vorbis,
            id: "TITLE".into(),
            values: vec!["New".into()],
        }],
    )
    .unwrap();
    let after = read(&path).unwrap();
    let ids: Vec<_> = after.blocks[0].entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["title", "Artist", "CUSTOM_RATING"], "spelling and order kept");
    assert_eq!(
        after.blocks[0].pictures, before.blocks[0].pictures,
        "pictures untouched"
    );
    let bytes = std::fs::read(&path).unwrap();
    let needle = b"TEST some application data";
    assert!(
        bytes.windows(needle.len()).any(|w| w == needle),
        "APPLICATION block kept"
    );
    assert_ne!(bytes, original_bytes);
}

#[test]
fn id3v23_stays_v23_and_unknown_frames_survive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp3");
    TinyMp3::new()
        .v23()
        .frame("TIT2", "Old")
        .frame("TPE1", "Artist")
        .txxx("Mood", "calm")
        .raw_frame("PRIV", b"owner\0secret bytes".to_vec())
        .apic(3, "image/png", "cover", solid_png(2, 2, [5, 5, 5]))
        .id3v1("V1 title")
        .write(&path);
    let before = read(&path).unwrap();
    let id3 = before.block(TagKind::Id3v2).unwrap();
    assert_eq!(id3.version, Some(3));
    assert!(
        id3.entries.iter().any(|e| e.id == "PRIV" && !e.editable),
        "{:#?}",
        id3.entries
    );
    assert!(before.block(TagKind::Id3v1).is_some_and(|b| !b.editable));
    assert!(
        before.preservation_warning.is_some(),
        "an ID3v1 tag without a year fails lofty's strict mode: shown as a warning, still editable"
    );

    write_ops(
        &path,
        &[EditOp::SetValues {
            block: TagKind::Id3v2,
            id: "TIT2".into(),
            values: vec!["Ünïcode title".into()],
        }],
    )
    .unwrap();
    let after = read(&path).unwrap();
    assert_eq!(after.block(TagKind::Id3v2).unwrap().version, Some(3), "still ID3v2.3");
    assert_eq!(after.texts(TagKind::Id3v2, "TIT2"), ["Ünïcode title"]);
    assert_eq!(after.texts(TagKind::Id3v2, "TXXX:Mood"), ["calm"]);
    let expected = apply(
        &before,
        &[EditOp::SetValues {
            block: TagKind::Id3v2,
            id: "TIT2".into(),
            values: vec!["Ünïcode title".into()],
        }],
    )
    .unwrap();
    assert_eq!(after.normalized(), expected.normalized(), "{:#?}", after.blocks);
}

fn two_artists(id: &str) -> Vec<EditOp> {
    vec![EditOp::SetValues {
        block: TagKind::Id3v2,
        id: id.into(),
        values: vec!["aldn".into(), "glaive".into()],
    }]
}

#[test]
fn id3v24_stores_separate_values_and_id3v23_never_writes_a_slash() {
    let dir = tempfile::tempdir().unwrap();
    // ID3v2.4: two NUL-separated values read back as two values.
    let v24 = dir.path().join("v24.mp3");
    TinyMp3::new().frame("TIT2", "T").frame("TPE1", "x").write(&v24);
    let before = read(&v24).unwrap();
    assert_eq!(before.block(TagKind::Id3v2).unwrap().version, Some(4));
    write_ops(&v24, &two_artists("TPE1")).unwrap();
    assert_eq!(read(&v24).unwrap().texts(TagKind::Id3v2, "TPE1"), ["aldn", "glaive"]);

    // ID3v2.3 cannot: the write is refused instead of producing "aldn/glaive".
    let v23 = dir.path().join("v23.mp3");
    TinyMp3::new().v23().frame("TIT2", "T").frame("TPE1", "x").write(&v23);
    let original = std::fs::read(&v23).unwrap();
    assert!(write_ops(&v23, &two_artists("TPE1")).is_err());
    assert_eq!(
        std::fs::read(&v23).unwrap(),
        original,
        "a refused write changes nothing"
    );

    // With the profile's "upgrade" choice the file becomes ID3v2.4 and keeps the values separate.
    let mut f = OpenOptions::new().read(true).write(true).open(&v23).unwrap();
    write_with(&mut f, AudioFormat::Mp3, &two_artists("TPE1"), &load_staged, true).unwrap();
    let after = read(&v23).unwrap();
    assert_eq!(after.block(TagKind::Id3v2).unwrap().version, Some(4));
    assert_eq!(after.texts(TagKind::Id3v2, "TPE1"), ["aldn", "glaive"]);
    assert_eq!(
        after.texts(TagKind::Id3v2, "TIT2"),
        ["T"],
        "other frames survive the upgrade"
    );
}

#[test]
fn mp4_numbers_are_pairs_and_flags_are_typed() {
    let dir = tempfile::tempdir().unwrap();
    let Some((_, path)) = encoded(dir.path())
        .into_iter()
        .find(|(k, _)| *k == Encoded::Alac || *k == Encoded::Aac)
    else {
        eprintln!("skipped: no MP4 encoder");
        return;
    };
    let ops = [
        EditOp::SetValues {
            block: TagKind::Mp4,
            id: "trkn".into(),
            values: vec!["4/12".into()],
        },
        EditOp::SetValues {
            block: TagKind::Mp4,
            id: "disk".into(),
            values: vec!["2".into()],
        },
        EditOp::SetValues {
            block: TagKind::Mp4,
            id: "cpil".into(),
            values: vec!["1".into()],
        },
    ];
    write_ops(&path, &ops).unwrap();
    let t = read(&path).unwrap();
    assert_eq!(
        t.values(TagKind::Mp4, "trkn"),
        [&NativeValue::Pair { n: 4, total: Some(12) }]
    );
    assert_eq!(
        t.values(TagKind::Mp4, "disk"),
        [&NativeValue::Pair { n: 2, total: None }]
    );
    assert_eq!(t.values(TagKind::Mp4, "cpil"), [&NativeValue::Bool(true)]);
}

#[test]
fn mp4_track_level_tags_are_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.m4a");
    if !Encoded::Aac
        .write_track_level_mp4_tags(&path, 1.0, &[("title", "Song")])
        .unwrap()
    {
        eprintln!("skipped: no AAC encoder");
        return;
    }
    let t = read(&path).unwrap();
    assert!(t.read_only_reason.is_some());
    let before = std::fs::read(&path).unwrap();
    let err = write_ops(
        &path,
        &[EditOp::SetValues {
            block: TagKind::Mp4,
            id: "©nam".into(),
            values: vec!["x".into()],
        }],
    );
    assert!(err.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn vorbis_track_numbers_are_not_converted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.flac");
    TinyFlac::new()
        .tags(&[("TRACKNUMBER", "03/12"), ("DISCNUMBER", "1-2")])
        .seconds(1)
        .write(&path);
    let t = read(&path).unwrap();
    assert_eq!(t.texts(TagKind::Vorbis, "TRACKNUMBER"), ["03/12"]);
    assert_eq!(t.texts(TagKind::Vorbis, "DISCNUMBER"), ["1-2"]);
}

/// lofty spells TRACKNUMBER/DISCNUMBER in upper case when it reads them, whatever the file has.
/// Our comparison ignores Vorbis key case, so this is harmless, but a write does change the
/// spelling of those two keys. Pinned so a lofty upgrade that fixes it is noticed.
#[test]
#[allow(non_snake_case)]
fn KNOWN_LIMITATION_vorbis_tracknumber_spelling_is_upper_cased() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.flac");
    TinyFlac::new().tags(&[("tracknumber", "3")]).seconds(1).write(&path);
    let t = read(&path).unwrap();
    assert_eq!(t.blocks[0].entries[0].id, "TRACKNUMBER");
}

#[test]
fn unsupported_formats_are_refused() {
    assert!(detect(Path::new("/x/a.wav")).is_err());
    assert_eq!(detect(Path::new("/x/a.OPUS")).unwrap(), AudioFormat::Opus);
}
