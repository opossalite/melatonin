//! Plan 3.8 / spec §18: the user's music folder is never modified.
//!
//! Runs the real library, artwork, lyrics and waveform services over a fixture library and
//! compares every file (size and content hash) and the directory layout before and after. No new
//! file may appear in the music folder either: everything we write lives under the data and cache
//! dirs.
#![allow(clippy::disallowed_methods)]

use std::time::{Duration, Instant};

use melatonin_core::config::Config;
use melatonin_core::fs_safety::AppFs;
use melatonin_core::model::{AlbumSort, SortDirection};
use melatonin_core::paths::AppPaths;
use melatonin_storage::Db;
use melatonin_testkit::{build_library, snapshot, wav_bytes, write_file};

use crate::{ArtworkTarget, Event, EventSink, LyricsCommand, LyricsState, artwork, library, lyrics, waveform};

fn wait_for<T>(rx: &async_channel::Receiver<Event>, what: &str, mut pick: impl FnMut(Event) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        while let Ok(ev) = rx.try_recv() {
            if let Some(v) = pick(ev) {
                return v;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn services_never_modify_the_music_folder() {
    let t = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted_at(t.path());
    let fs = AppFs::new(&paths);
    fs.create_dir_all(&paths.data_dir).unwrap();
    fs.create_dir_all(&paths.cache_dir).unwrap();

    let music = t.path().join("music");
    let lib = build_library(&music);
    write_file(&music.join("Misc/tone.wav"), &wav_bytes(1.0, 8000));
    write_file(&lib.album_one.join("01.lrc"), b"[00:01.00]local line\n"); // sits next to 01.flac
    let before = snapshot(&music);

    let mut config = Config::default();
    config.library.roots = vec![music.clone()];
    config.library.watch = false;
    config.lyrics.online = false; // never any network in tests

    let (utx, ui) = async_channel::unbounded();
    let sink = EventSink(utx);
    let (shutdown_tx, shutdown) = crossbeam_channel::bounded::<()>(16);
    let (playlists_tx, _playlists_rx) = crossbeam_channel::unbounded();

    let library_tx = library::spawn(
        paths.clone(),
        config.clone(),
        fs.clone(),
        sink.clone(),
        playlists_tx,
        shutdown.clone(),
    )
    .unwrap();
    let artwork = artwork::spawn(
        paths.clone(),
        config.library.clone(),
        fs.clone(),
        sink.clone(),
        shutdown.clone(),
    )
    .unwrap();
    let lyrics_tx = lyrics::spawn(
        paths.clone(),
        config.clone(),
        fs.clone(),
        sink.clone(),
        shutdown.clone(),
    )
    .unwrap();
    let waveforms = waveform::spawn(paths.clone(), fs.clone(), sink.clone(), shutdown.clone()).unwrap();

    // Scan (and the regroup after it).
    wait_for(&ui, "ScanFinished", |e| matches!(e, Event::ScanFinished).then_some(()));
    let _ = library_tx; // keeps the command channel open until the end
    let db = Db::open(&paths.database_file()).unwrap();
    let albums = db.albums(AlbumSort::Title, SortDirection::Ascending).unwrap();
    assert!(albums.len() >= 6, "{albums:#?}");

    // Thumbnails of every album at every size, and of a track with embedded art.
    let mut asked = 0;
    for a in &albums {
        for size in melatonin_library::artwork::THUMB_SIZES {
            artwork.request(ArtworkTarget::Album(a.id.clone()), *size);
            asked += 1;
        }
    }
    artwork.request(ArtworkTarget::Track(lib.album_one.join("01.flac")), 192);
    asked += 1;
    for _ in 0..asked {
        wait_for(&ui, "Artwork", |e| matches!(e, Event::Artwork { .. }).then_some(()));
    }

    // Lyrics: the local .lrc is found; an embedded-only track too.
    lyrics_tx
        .send(LyricsCommand::TrackChanged(lib.album_one.join("01.flac")))
        .unwrap();
    let state = wait_for(&ui, "Lyrics", |e| match e {
        Event::Lyrics { state, .. } if !matches!(state, LyricsState::Searching) => Some(state),
        _ => None,
    });
    assert!(matches!(state, LyricsState::Found(_)), "{state:?}");

    // Waveform of a real, decodable file.
    waveforms.prepare(Some(music.join("Misc/tone.wav")), None);
    wait_for(&ui, "Waveform", |e| matches!(e, Event::Waveform { .. }).then_some(()));

    for _ in 0..16 {
        let _ = shutdown_tx.try_send(());
    }

    assert_eq!(snapshot(&music), before, "the music folder changed");
    // And the services did write their caches where they should.
    assert!(paths.artwork_cache_dir().is_dir() && paths.waveform_cache_dir().is_dir());
}
