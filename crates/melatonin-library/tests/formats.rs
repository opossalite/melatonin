//! Tags and durations are read from every common format, not only the FLAC/MP3 fixtures
//! (plan 3.2). The files are real encodes made by GStreamer for this test.
#![allow(clippy::disallowed_methods)] // test fixtures in a temporary folder

use melatonin_library::metadata::read_track_meta;
use melatonin_testkit::{Encoded, snapshot};

#[test]
fn tags_and_duration_are_read_from_every_format() {
    let dir = tempfile::tempdir().unwrap();
    let mut checked = Vec::new();
    for kind in Encoded::ALL {
        let path = dir.path().join(format!("{kind:?}.{}", kind.extension()));
        let tags = [
            ("title", "Song in Format"),
            ("artist", "Some Artist"),
            ("album", "An Album"),
            ("track-number", "3"),
        ];
        if !kind.write(&path, 1.0, &tags).unwrap() {
            eprintln!("skipped {kind:?}: encoder not installed");
            continue;
        }
        let before = snapshot(dir.path());
        let meta = read_track_meta(&path, &[]).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        assert_eq!(snapshot(dir.path()), before, "reading must not change the file");
        assert_eq!(meta.title.as_deref(), Some("Song in Format"), "{kind:?}");
        assert_eq!(meta.artists, ["Some Artist"], "{kind:?}");
        assert_eq!(meta.album.as_deref(), Some("An Album"), "{kind:?}");
        assert_eq!(meta.track_number, Some(3), "{kind:?}");
        let d = meta
            .audio
            .duration_ms
            .unwrap_or_else(|| panic!("{kind:?}: no duration"));
        assert!((900..=1150).contains(&d), "{kind:?}: duration {d} ms");
        checked.push(kind);
    }
    assert!(checked.len() >= 3, "too few encoders: {checked:?}");
}

/// Damaged files (spec §20.8 "missing or malformed metadata"): an empty file, random bytes with
/// an audio extension, a file cut in half, and a good file without any tags. The scan finishes,
/// every file is listed (a damaged file may still play, and the user should see it), nothing is
/// modified, and grouping still works.
#[test]
fn damaged_and_untagged_files_do_not_break_a_scan() {
    use std::sync::atomic::AtomicBool;

    use melatonin_core::grouping::GroupingOptions;
    use melatonin_library::regroup::regroup_library;
    use melatonin_library::scanner::{ScanOptions, scan_root};
    use melatonin_storage::Db;

    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    let album = music.join("Band/Record");
    let good = album.join("01.flac");
    assert!(
        Encoded::Flac
            .write(
                &good,
                0.5,
                &[("title", "Good"), ("artist", "Band"), ("album", "Record")]
            )
            .unwrap()
    );
    let untagged = album.join("02.flac");
    assert!(Encoded::Flac.write(&untagged, 0.5, &[]).unwrap());
    std::fs::write(album.join("03 empty.flac"), b"").unwrap();
    std::fs::write(
        album.join("04 noise.mp3"),
        (0..4096u32).map(|i| (i * 7919 % 251) as u8).collect::<Vec<_>>(),
    )
    .unwrap();
    let whole = std::fs::read(&good).unwrap();
    std::fs::write(album.join("05 cut.flac"), &whole[..whole.len() / 2]).unwrap();
    let before = snapshot(&music);

    let mut db = Db::open_in_memory().unwrap();
    db.upsert_root(&music).unwrap();
    let root = db.roots().unwrap().remove(0);
    scan_root(&mut db, &root, &ScanOptions::default(), &AtomicBool::new(false), |_| {}).unwrap();
    regroup_library(
        &mut db,
        &GroupingOptions {
            compilation_artist: "Various Artists".into(),
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(snapshot(&music), before, "scanning must not change any file");
    let tracks = db.all_tracks().unwrap();
    assert_eq!(tracks.len(), 5, "every audio file is listed: {tracks:#?}");
    let good_track = tracks.iter().find(|t| t.path == good).unwrap();
    assert_eq!(good_track.meta.title.as_deref(), Some("Good"));
    // Untagged and damaged files get a title from the file name and still belong to an album.
    for t in &tracks {
        assert!(!t.display_title().is_empty(), "{}", t.path.display());
        assert!(t.album_id.is_some(), "{} has no album", t.path.display());
    }
    // FLAC tags are at the start: a file cut short keeps them.
    let cut = tracks.iter().find(|t| t.path.ends_with("05 cut.flac")).unwrap();
    assert_eq!(cut.display_title(), "Good");
    let noise = tracks.iter().find(|t| t.path.ends_with("04 noise.mp3")).unwrap();
    assert_eq!(noise.display_title(), "04 noise");
}
