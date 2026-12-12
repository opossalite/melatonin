//! End-to-end: open a fixture album, edit it, save, and see the events, records and rescan request.
#![allow(clippy::disallowed_methods)] // test fixtures in temporary folders

use melatonin_core::tagedit::EditOp;
use melatonin_core::tagmodel::TagKind;
use melatonin_testkit::Encoded;

use super::*;

#[test]
fn replaygain_analysis_stages_into_edits_that_save() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted_at(tmp.path());
    let music = tmp.path().join("music");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let fs = AppFs::new(&paths);
    fs.set_library_roots(std::slice::from_ref(&music));
    let files: Vec<PathBuf> = ["1.flac", "2.flac"]
        .iter()
        .map(|n| {
            let p = music.join(n);
            assert!(Encoded::Flac.write(&p, 3.0, &[("title", "t")]).unwrap());
            p
        })
        .collect();
    let (ev_tx, ev_rx) = async_channel::unbounded();
    let (lib_tx, _lib_rx) = crossbeam_channel::unbounded();
    let mut w = Worker {
        db: Db::open(&paths.database_file()).unwrap(),
        fs,
        sink: EventSink(ev_tx),
        library: lib_tx,
        cancel: Arc::new(AtomicBool::new(false)),
        config: Config::default(),
    };
    w.handle(TagEditCommand::AnalyzeReplayGain {
        request: 1,
        tracks: files.clone(),
        album: true,
    });
    let events: Vec<Event> = std::iter::from_fn(|| ev_rx.try_recv().ok()).collect();
    let Some(Event::ReplayGainAnalyzed {
        tracks,
        album,
        cancelled: false,
        ..
    }) = events
        .into_iter()
        .find(|e| matches!(e, Event::ReplayGainAnalyzed { .. }))
    else {
        panic!("no analysis result")
    };
    let album = album.unwrap().unwrap();
    assert!(tracks.iter().all(|t| t.result.is_ok()));

    // Stage the results and save them with the usual pipeline.
    let jobs: Vec<FileJob> = tracks
        .iter()
        .map(|t| {
            let tags = formats::read(&t.path).unwrap();
            FileJob {
                path: t.path.clone(),
                ops: melatonin_core::replaygain::rg_ops(&tags, t.result.clone().ok(), Some(album), Default::default()),
                baseline: None,
                proceed_despite_warning: false,
                upgrade_id3v24: false,
            }
        })
        .collect();
    w.handle(TagEditCommand::Save {
        request: 2,
        jobs,
        external: vec![],
    });
    for p in &files {
        let t = formats::read(p).unwrap();
        assert_eq!(
            t.texts(TagKind::Vorbis, "REPLAYGAIN_REFERENCE_LOUDNESS"),
            ["-18.00 LUFS"]
        );
        assert_eq!(t.texts(TagKind::Vorbis, "REPLAYGAIN_TRACK_GAIN").len(), 1);
        assert_eq!(t.texts(TagKind::Vorbis, "REPLAYGAIN_ALBUM_GAIN").len(), 1);
    }
}

#[test]
fn editing_an_album_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted_at(tmp.path());
    let music = tmp.path().join("music");
    std::fs::create_dir_all(&music).unwrap();
    let fs = AppFs::new(&paths);
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    fs.set_library_roots(std::slice::from_ref(&music));
    let files: Vec<PathBuf> = ["1.flac", "2.flac"]
        .iter()
        .map(|n| {
            let p = music.join(n);
            if !Encoded::Flac
                .write(&p, 1.0, &[("title", "Old"), ("album", "Al")])
                .unwrap()
            {
                panic!("flacenc missing");
            }
            p
        })
        .collect();

    let (ev_tx, ev_rx) = async_channel::unbounded();
    let (lib_tx, lib_rx) = crossbeam_channel::unbounded();
    let mut w = Worker {
        db: Db::open(&paths.database_file()).unwrap(),
        fs,
        sink: EventSink(ev_tx),
        library: lib_tx,
        cancel: Arc::new(AtomicBool::new(false)),
        config: Config::default(),
    };

    w.handle(TagEditCommand::Open {
        request: 7,
        paths: files.clone(),
    });
    let Ok(Event::TagEditOpened {
        request: 7,
        files: opened,
    }) = ev_rx.try_recv()
    else {
        panic!("no TagEditOpened")
    };
    assert_eq!(opened.len(), 2);
    assert!(opened.iter().all(|o| o.tags.is_ok() && o.baseline.is_some()));

    let jobs: Vec<FileJob> = opened
        .iter()
        .map(|o| FileJob {
            path: o.path.clone(),
            ops: vec![EditOp::SetValues {
                block: TagKind::Vorbis,
                id: "ALBUM".into(),
                values: vec!["Renamed".into()],
            }],
            baseline: o.baseline.clone(),
            proceed_despite_warning: false,
            upgrade_id3v24: false,
        })
        .collect();
    w.handle(TagEditCommand::Save {
        request: 8,
        jobs,
        external: vec![],
    });

    let events: Vec<Event> = std::iter::from_fn(|| ev_rx.try_recv().ok()).collect();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::TagSaveProgress { .. }))
            .count(),
        2
    );
    let Some(Event::TagSaveFinished {
        request: 8, reports, ..
    }) = events.iter().find(|e| matches!(e, Event::TagSaveFinished { .. }))
    else {
        panic!("no TagSaveFinished: {events:?}")
    };
    assert!(
        reports.iter().all(|r| matches!(r.outcome, Outcome::Saved { .. })),
        "{reports:?}"
    );

    for p in &files {
        assert_eq!(formats::read(p).unwrap().texts(TagKind::Vorbis, "ALBUM"), ["Renamed"]);
        let rec =
            w.db.verification(p)
                .unwrap()
                .expect("a record is stored for each saved file");
        assert_eq!(rec.status, VerifyStatus::Verified);
        assert!(rec.digest.is_some());
    }
    let Ok(LibraryCommand::RescanPaths(saved)) = lib_rx.try_recv() else {
        panic!("the library was not asked to re-read")
    };
    assert_eq!(saved.len(), 2);
}
