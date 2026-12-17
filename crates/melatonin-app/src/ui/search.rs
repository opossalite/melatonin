//! The search index (plan 7.9). Built from the library DB and the playlist tree on a worker
//! thread, because a big library has tens of thousands of tracks: the UI thread only receives the
//! finished index. It is rebuilt lazily: library and playlist changes just mark it stale, and the
//! next search that needs it starts a rebuild (results from the old index show meanwhile).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use melatonin_core::model::{Album, AlbumId};
use melatonin_core::search::{DocKind, Field, SearchDoc, SearchIndex};
use melatonin_playlists::PlaylistNode;
use melatonin_playlists::discovery::NodeKind;
use melatonin_service::ServiceHandle;
use melatonin_storage::Db;

/// A track as the results list needs it.
#[derive(Debug, Clone)]
pub struct TrackHit {
    pub path: PathBuf,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<AlbumId>,
    pub album_title: String,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct PlaylistHit {
    pub path: PathBuf,
    pub name: String,
    pub is_folder: bool,
}

/// The index and the side tables its handles point into.
#[derive(Default)]
pub struct SearchData {
    pub index: SearchIndex,
    pub albums: Vec<Album>,
    pub tracks: Vec<TrackHit>,
    pub playlists: Vec<PlaylistHit>,
}

/// Build everything. Pure, so it is tested without a window.
pub fn build_data(db: &Db, tree: &[PlaylistNode]) -> SearchData {
    let mut data = SearchData::default();
    let albums = db
        .albums(
            melatonin_core::model::AlbumSort::Title,
            melatonin_core::model::SortDirection::Ascending,
        )
        .unwrap_or_default();
    for (i, a) in albums.iter().enumerate() {
        let mut fields = vec![(Field::Title, a.title.as_str())];
        fields.extend(a.artists.iter().map(|x| (Field::AlbumArtist, x.as_str())));
        data.index.insert(SearchDoc {
            kind: DocKind::Album,
            handle: i as u64,
            fields,
        });
    }
    let titles: std::collections::HashMap<&AlbumId, &str> = albums.iter().map(|a| (&a.id, a.title.as_str())).collect();
    // Album order (album, disc, track, title): equally good hits are listed in the order they insert, and the
    // database's own order put "Track 3" before "Track 1".
    let mut all = db.all_tracks().unwrap_or_default();
    all.sort_by_cached_key(|t| {
        let album = t
            .album_id
            .as_ref()
            .and_then(|id| titles.get(id).copied())
            .or(t.meta.album.as_deref())
            .unwrap_or_default()
            .to_lowercase();
        (
            album,
            t.meta.disc_number.unwrap_or(1),
            t.meta.track_number.unwrap_or(u32::MAX),
            t.display_title().to_lowercase(),
        )
    });
    for t in all {
        let title = t.display_title();
        let album_title = t
            .album_id
            .as_ref()
            .and_then(|id| titles.get(id).copied())
            .or(t.meta.album.as_deref())
            .unwrap_or_default()
            .to_string();
        let file_name = t
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut fields = vec![(Field::Title, title.as_str()), (Field::Album, album_title.as_str())];
        fields.extend(t.meta.artists.iter().map(|x| (Field::Artist, x.as_str())));
        fields.extend(t.meta.genres.iter().map(|x| (Field::Genre, x.as_str())));
        fields.extend(t.meta.composers.iter().map(|x| (Field::Composer, x.as_str())));
        fields.push((Field::FileName, file_name.as_str()));
        data.index.insert(SearchDoc {
            kind: DocKind::Track,
            handle: data.tracks.len() as u64,
            fields,
        });
        data.tracks.push(TrackHit {
            path: t.path.clone(),
            title,
            artists: t.meta.artists.clone(),
            album: t.album_id.clone(),
            album_title,
            duration_ms: t.meta.audio.duration_ms,
        });
    }
    fn walk(nodes: &[PlaylistNode], data: &mut SearchData) {
        for n in nodes {
            let is_folder = n.kind == NodeKind::Folder;
            data.index.insert(SearchDoc {
                kind: if is_folder {
                    DocKind::PlaylistFolder
                } else {
                    DocKind::Playlist
                },
                handle: data.playlists.len() as u64,
                fields: vec![(Field::Title, n.name.as_str())],
            });
            data.playlists.push(PlaylistHit {
                path: n.path.clone(),
                name: n.name.clone(),
                is_folder,
            });
            walk(&n.children, data);
        }
    }
    walk(tree, &mut data);
    data.albums = albums;
    data
}

type Listener = Box<dyn FnMut() -> bool>;

/// UI-thread handle: starts rebuilds and tells listeners when a new index is ready.
#[derive(Clone, Default)]
pub struct SearchModel(Rc<Inner>);

#[derive(Default)]
struct Inner {
    data: RefCell<Option<Rc<SearchData>>>,
    stale: Cell<bool>,
    building: Cell<bool>,
    listeners: RefCell<Vec<Listener>>,
}

impl SearchModel {
    /// Something a search result depends on changed.
    pub fn mark_stale(&self) {
        self.0.stale.set(true);
    }

    pub fn data(&self) -> Option<Rc<SearchData>> {
        self.0.data.borrow().clone()
    }

    /// Call `f` whenever a new index arrives, until it returns `false`.
    pub fn on_ready(&self, f: impl FnMut() -> bool + 'static) {
        self.0.listeners.borrow_mut().push(Box::new(f));
    }

    /// Start a rebuild if there is no index yet or it is stale (and none is running).
    pub fn ensure(&self, handle: &ServiceHandle, tree: Vec<PlaylistNode>) {
        let inner = &self.0;
        if inner.building.get() || (inner.data.borrow().is_some() && !inner.stale.get()) {
            return;
        }
        let Ok(db) = handle.open_reader() else { return };
        inner.building.set(true);
        inner.stale.set(false);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("melatonin-search-index".into())
            .spawn(move || {
                let _ = tx.send_blocking(build_data(&db, &tree));
            })
            .ok();
        let this = self.clone();
        gtk::glib::spawn_future_local(async move {
            if let Ok(data) = rx.recv().await {
                *this.0.data.borrow_mut() = Some(Rc::new(data));
                let mut ls = std::mem::take(&mut *this.0.listeners.borrow_mut());
                ls.retain_mut(|f| f());
                let mut cur = this.0.listeners.borrow_mut();
                ls.append(&mut cur);
                *cur = ls;
            }
            this.0.building.set(false);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_testkit::build_library;

    #[test]
    fn index_finds_albums_tracks_and_playlists() {
        let t = tempfile::tempdir().unwrap();
        let lib = build_library(&t.path().join("music"));
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_root(&lib.root).unwrap();
        let root = db.roots().unwrap().remove(0);
        melatonin_library::scanner::scan_root(
            &mut db,
            &root,
            &Default::default(),
            &std::sync::atomic::AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        melatonin_library::regroup::regroup_library(
            &mut db,
            &melatonin_core::grouping::GroupingOptions {
                compilation_artist: "Various Artists".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let tree = vec![PlaylistNode {
            path: "/p/Road Trip.m3u8".into(),
            name: "Road Trip".into(),
            kind: NodeKind::Playlist,
            root_kind: melatonin_playlists::discovery::RootKind::Managed,
            duplicate_name: false,
            location_hint: String::new(),
            children: vec![],
        }];
        let d = build_data(&db, &tree);

        let r = d.index.search("album one", 10);
        assert_eq!(d.albums[r.albums[0].handle as usize].title, "Album One");
        // Regression (2026-12-17): equally good track hits came in the database's order ("3, 2, 1").
        let titles: Vec<&str> = r
            .tracks
            .iter()
            .map(|h| d.tracks[h.handle as usize].title.as_str())
            .collect();
        assert_eq!(&titles[..3], ["One", "Two", "Three"], "{titles:?}");
        // Accent- and case-insensitive artist search finds the tracks of that artist.
        let r = d.index.search("ARTIST a", 50);
        assert!(r.tracks.len() >= 3, "{r:?}");
        let r = d.index.search("mp3 song", 10);
        let hit = &d.tracks[r.tracks[0].handle as usize];
        assert_eq!(
            (hit.title.as_str(), hit.album_title.as_str()),
            ("Mp3 Song", "Mp3 Album")
        );
        let r = d.index.search("road", 10);
        assert_eq!(d.playlists[r.playlists[0].handle as usize].name, "Road Trip");
        assert!(d.index.search("zzzz-nothing", 10).tracks.is_empty());
    }
}
