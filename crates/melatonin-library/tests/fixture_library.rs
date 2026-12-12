//! Scans the generated fixture library (melatonin-testkit) and checks the grouping rules and tag
//! reading end to end, plus the safety rule: scanning never changes a file.
use std::sync::atomic::AtomicBool;

use melatonin_core::grouping::GroupingOptions;
use melatonin_core::model::{AlbumSort, SortDirection};
use melatonin_library::regroup::regroup_library;
use melatonin_library::scanner::{ScanOptions, scan_root};
use melatonin_storage::Db;
use melatonin_testkit::{build_library, snapshot};

fn scanned() -> (tempfile::TempDir, melatonin_testkit::FixtureLibrary, Db) {
    let t = tempfile::tempdir().unwrap();
    let lib = build_library(&t.path().join("music"));
    let mut db = Db::open_in_memory().unwrap();
    db.upsert_root(&lib.root).unwrap();
    let root = db.roots().unwrap().remove(0);
    let opts = ScanOptions {
        exclude_hidden: true,
        playlist_dir_names: vec!["Playlists".into()],
        ..Default::default()
    };
    scan_root(&mut db, &root, &opts, &AtomicBool::new(false), |_| {}).unwrap();
    regroup_library(
        &mut db,
        &GroupingOptions {
            compilation_artist: "Various Artists".into(),
            ..Default::default()
        },
    )
    .unwrap();
    (t, lib, db)
}

#[test]
fn grouping_rules_on_the_fixture_library() {
    let (_t, _lib, db) = scanned();
    let albums = db.albums(AlbumSort::Title, SortDirection::Ascending).unwrap();
    let find = |title: &str| albums.iter().filter(|a| a.title == title).collect::<Vec<_>>();

    // Disc folders CD1/CD2 are one album with two discs.
    let two = find("Album Two");
    assert_eq!(two.len(), 1, "{albums:#?}");
    assert_eq!((two[0].track_count, two[0].disc_count), (2, 2));

    // No ALBUMARTIST + different artists = one compilation.
    let mix = find("Mixtape");
    assert_eq!(mix.len(), 1);
    assert!(mix[0].is_compilation);
    assert_eq!(mix[0].track_count, 3);

    // Same title, different MusicBrainz release ids = two albums.
    assert_eq!(find("Same Title").len(), 2);

    // The ordinary album, with its tracks in track order.
    let one = find("Album One");
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].year, Some(2001));
    let tracks = db.album_tracks(&one[0].id).unwrap();
    let titles: Vec<_> = tracks.iter().map(|t| t.meta.title.clone().unwrap()).collect();
    assert_eq!(titles, ["One", "Two", "Three"]);
}

#[test]
fn tags_are_read_from_the_fixtures() {
    let (_t, lib, db) = scanned();
    let t1 = db.track_by_path(&lib.album_one.join("01.flac")).unwrap().unwrap();
    assert!(t1.meta.has_embedded_artwork);
    assert_eq!(t1.meta.replaygain.track_gain_db, Some(-6.5));
    assert_eq!(t1.meta.replaygain.album_gain_db, Some(-7.0));
    assert_eq!(t1.meta.audio.duration_ms, Some(180_000));

    let t2 = db.track_by_path(&lib.album_one.join("02.flac")).unwrap().unwrap();
    assert!(!t2.meta.has_embedded_artwork);
    assert!(t2.meta.artists.iter().any(|a| a == "Guest"), "{:?}", t2.meta.artists);

    // Untagged file: still indexed (named after the folder/file, see grouping fallback).
    let untagged = db.track_by_path(&lib.root.join("Misc/untagged.flac")).unwrap().unwrap();
    assert!(untagged.meta.title.is_none() || untagged.meta.title.as_deref() == Some("untagged"));

    // ID3v2 custom frame is kept as a raw tag.
    let mp3 = db.track_by_path(&lib.root.join("Misc/song.mp3")).unwrap().unwrap();
    assert_eq!(mp3.meta.title.as_deref(), Some("Mp3 Song"));
    assert_eq!(
        mp3.meta.raw_tags.get("TXXX:MOOD").map(|v| v.as_slice()),
        Some(&["calm".to_string()][..])
    );
}

/// Rule 1 / plan 3.8 (library part): a full scan never touches the user's files.
#[test]
fn scanning_does_not_modify_any_file() {
    let t = tempfile::tempdir().unwrap();
    let lib = build_library(&t.path().join("music"));
    let before = snapshot(&lib.root);
    assert!(before.len() >= 14);

    let mut db = Db::open_in_memory().unwrap();
    db.upsert_root(&lib.root).unwrap();
    let root = db.roots().unwrap().remove(0);
    let cancel = AtomicBool::new(false);
    for _ in 0..2 {
        scan_root(&mut db, &root, &ScanOptions::default(), &cancel, |_| {}).unwrap();
    }
    assert_eq!(snapshot(&lib.root), before, "files or directories changed");
}
