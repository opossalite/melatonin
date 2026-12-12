//! Scan benchmark (plan 8.6, and the READ_THREADS choice of 3.3).
//!
//! `cargo run --release -p melatonin-library --example bench_scan -- <dir> [tracks]`
//!
//! Builds `tracks` small tagged FLAC files under `<dir>/music` (once; reused afterwards), then
//! times a first scan with 1, 2, 4 and 8 tag-reading threads (each into a new database), a
//! rescan with nothing changed, and the album grouping. The files stay in the page cache after
//! the first build, so this measures the CPU side; for a cold disk, drop caches first
//! (`echo 3 | sudo tee /proc/sys/vm/drop_caches`) and run with one thread count at a time.
#![allow(clippy::disallowed_methods)] // benchmark fixtures in a folder the user chose

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use melatonin_core::grouping::GroupingOptions;
use melatonin_library::regroup::regroup_library;
use melatonin_library::scanner::{ScanOptions, scan_root};
use melatonin_storage::Db;
use melatonin_testkit::TinyFlac;

const PER_ALBUM: usize = 12;

fn build(music: &Path, tracks: usize) {
    let marker = music.join(format!(".built-{tracks}"));
    if marker.exists() {
        return;
    }
    let t = Instant::now();
    for i in 0..tracks {
        let album = i / PER_ALBUM;
        let artist = album / 4;
        let path = music.join(format!(
            "Artist {artist:04}/Album {album:05}/{:02} Track.flac",
            i % PER_ALBUM + 1
        ));
        TinyFlac::new()
            .tags(&[
                ("TITLE", &format!("Track {i}")),
                ("ARTIST", &format!("Artist {artist:04}")),
                ("ALBUMARTIST", &format!("Artist {artist:04}")),
                ("ALBUM", &format!("Album {album:05}")),
                ("TRACKNUMBER", &format!("{}", i % PER_ALBUM + 1)),
                ("DATE", "2001"),
                ("GENRE", "Test"),
            ])
            .write(&path);
    }
    std::fs::write(&marker, b"").unwrap();
    println!("built {tracks} files in {:.1} s", t.elapsed().as_secs_f64());
}

fn peak_rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmHWM:")).map(str::to_string))
        .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
        .map_or(0.0, |kb| kb / 1024.0)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().expect("usage: bench_scan <dir> [tracks]"));
    let tracks: usize = args.next().map_or(50_000, |n| n.parse().expect("a number"));
    let music = dir.join("music");
    build(&music, tracks);

    for threads in [1, 2, 4, 8] {
        let db_path = dir.join(format!("bench-{threads}.sqlite3"));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
        let mut db = Db::open(&db_path).unwrap();
        db.upsert_root(&music).unwrap();
        let root = db.roots().unwrap().remove(0);
        let opts = ScanOptions {
            read_threads: threads,
            ..Default::default()
        };
        let t = Instant::now();
        scan_root(&mut db, &root, &opts, &AtomicBool::new(false), |_| {}).unwrap();
        let first = t.elapsed().as_secs_f64();
        let t = Instant::now();
        scan_root(&mut db, &root, &opts, &AtomicBool::new(false), |_| {}).unwrap();
        let again = t.elapsed().as_secs_f64();
        let t = Instant::now();
        let albums = regroup_library(
            &mut db,
            &GroupingOptions {
                compilation_artist: "Various Artists".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let group = t.elapsed().as_secs_f64();
        println!(
            "threads {threads}: first scan {first:.2} s, unchanged rescan {again:.2} s, grouping {group:.2} s ({albums} albums)"
        );
    }
    println!("peak memory {:.0} MB", peak_rss_mb());
}
