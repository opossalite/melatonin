# Implementation plan

For the implementation AI continuing this project. Read `AGENTS.md` (rules), then `docs/ARCHITECTURE.md` (design), then this file. Work **top to bottom**: one task at a time, `cargo test` and `cargo clippy` green after each, and tick the box in this file when done.

Legend: ✅ done · 🟡 partial (read the notes) · ⬜ todo

---

## Phase 1: Research & planning ✅
- ✅ Engine, UI, tag, DB, watcher and FFT choices (ARCHITECTURE §1, AUDIO.md)
- ✅ License check: ddb_musical_spectrum is GPL-2.0-or-later → Melatonin GPL-3.0-or-later (RESEARCH.md)
- ✅ Tauon lyrics/audio, musical_spectrum + fork (RESEARCH.md)
- ✅ Lollypop navigation study (RESEARCH.md): offloaded history entries applied to 7.1
- ✅ Strawberry feature skim (RESEARCH.md; changelog/FAQ-based): small features in "Later", pitfalls mapped to 3.2, 5.5, 8.2, 8.4

## Phase 2: Core architecture ✅
- ✅ Workspace and crates, lints, `clippy.toml` file-safety ban
- ✅ `core::paths`, `core::config` (layered, override writer, documented defaults, `--paths`, `--print-default-config`)
- ✅ `core::fs_safety::AppFs` + tests
- ✅ `core::model`, `core::text`
- ✅ `storage` schema v1 + repository + tests
- ✅ Logging (`tracing`, `MELATONIN_LOG=debug`)
- ✅ 2.1 Log to file as well: `~/.cache/melatonin/logs/melatonin.log.<date>` (daily files, 3 kept, via `tracing-appender`; dir created through `AppFs`; stderr logging unchanged). Size-based rotation was not done: tracing-appender only rotates by time.

## Phase 3: Library ✅ (cold-disk scan timing still to measure on real hardware)
Done: metadata (`library::metadata`), scanner (incremental, availability, playlist-dir discovery), watcher, regroup, artwork resolution and thumbnails, library worker thread (`service::library`).
- ✅ 3.1 **Raw tag capture.** `metadata::capture_native_tags` re-reads FLAC/Vorbis/Opus (Vorbis comments), WavPack/APE (APE items) and MP3 (ID3v2 `TXXX:<desc>` + text frames, APE) through the concrete types and fills `raw_tags`. Tested on a hand-built FLAC. Not covered yet: MP4/M4A atoms (`----:` freeform), WMA, DSF, Speex. Add them when a fixture exists. The second read skips properties and pictures.
- 🟡 3.2 **Test fixtures** (`crates/melatonin-testkit`, dev-dependency only). Done differently from the original plan: files are built in Rust, not with a `gst-launch` script, so tests need no external tools and never use lofty's write APIs. `TinyFlac` (Vorbis comments, embedded picture, claimed length, no audio frames), `TinyMp3` (ID3v2.4 + `TXXX`), `wav_bytes` (really decodable), `solid_png/jpeg`, `snapshot(dir)` (size + hash of every file), and `build_library(root)`: multi-value artists, `CD1/CD2` discs, a compilation without ALBUMARTIST, two MusicBrainz editions with one title, untagged FLAC, MP3 with a custom frame, embedded art + `cover.jpg`, ReplayGain, embedded lyrics, an external playlist. Scanned and checked in `library/tests/fixture_library.rs`. **Still missing:** Ogg/Opus/M4A/WavPack fixtures (no encoder in the box; needs `gst-launch` or small binary blobs) and real-world messy tag sets. **Added:** `Encoded` writes real, tagged MP3/Vorbis/Opus/AAC/ALAC/WavPack/FLAC files with GStreamer (skips a format whose encoder is missing); `library/tests/formats.rs` checks tags + duration for every format and that damaged files (empty, random bytes, cut in half, untagged) are still listed with a file-name title and never modified.
- ✅ 3.3 **Parallel metadata reads.** The scan collects changed files into batches of 256, reads their tags with 4 threads (`std::thread::scope`, order kept), then writes the batch on the scanning thread. Tested with 296 files: each file keeps its own tags, and an unreadable file is still indexed with one warning. **Not benchmarked:** the plan asked to measure 10k files on HDD and SSD and keep the pool only if faster. Tag reads mostly wait on the disk, so 4 threads should help on SSDs and network shares, but on a spinning disk it may add seeks. Measure in 8.6 with 50k tracks and set `READ_THREADS` to 1 if an HDD is slower. **Measured** (`cargo run --release -p melatonin-library --example bench_scan -- <dir> 50000`, files on tmpfs, so CPU only): first scan of 50,000 tracks 2.4 s with 1 thread, 1.8 s with 2, 1.6 s with 4, 1.5 s with 8; unchanged rescan 0.3 s; grouping 0.7 s (4,167 albums); peak 177 MB. 4 threads stays. A cold HDD/SSD run is still to be done on real hardware (`ScanOptions::read_threads` lets the benchmark vary it).
- ✅ 3.4 **Idle I/O priority.** The library thread sets `IOPRIO_CLASS_IDLE` for itself (`ioprio` crate, no unsafe in our code; it pulls in the old `nix 0.21`, replace it if that becomes a nuisance). Tested by reading the priority back from the thread. It only has an effect with an I/O scheduler that honors priorities (BFQ); failure is logged at debug level.
- ✅ 3.5 **Removable drives.** `LibraryCommand::CheckAvailability`; the app connects `gio::VolumeMonitor` `mount-added`/`mount-removed` to it (`ui/window.rs`). Tested: renaming the root away marks it unavailable and keeps its tracks, renaming it back makes it available again. **Not tried with a real USB drive:** do that with the manual matrix (5.7).
- ✅ 3.6 **Album corrections API.** `regroup::{merge_albums, split_album, reset_album}` (ids `merge-<hash>` / `split-<hash>`) with `LibraryCommand::{MergeAlbums{albums}, SplitAlbum{album, track_paths}, ResetAlbum{album}}` (replaces the old path-based `MergeAlbums`/`ClearCorrections`). Tested on an in-memory DB. UI entry points are in phase 7.3.
- ✅ 3.7 **Thumbnail worker** (`service/src/artwork.rs`). `handle.artwork().request(ArtworkTarget::{Album(id)|Track(path)|Playlist(path)}, size)` → `Event::Artwork { target, size, path: Option<PathBuf> }` (`None` = draw the placeholder). 2 threads, newest request first (a scrolled grid gets the visible cards first), duplicates dropped. Album: override → cover file → embedded. Track: embedded → album. Thumbnails are never upscaled (a 300 px cover stays 300 px at size 384). The app already asks for the playing track's 384 px art, which feeds `mpris:artUrl`. **UI side still to do (phase 7):** the LRU of `gdk::Texture` (~500), requesting sizes by widget. `set_library_config` is refreshed by `config_changed`. Open: lower the worker threads' CPU priority; purge old cache files.
- ✅ 3.8 **Safety regression tests.** `library/tests/fixture_library.rs::scanning_does_not_modify_any_file` (scan twice) and `service/src/safety_tests.rs`, which runs the real library, artwork (all sizes, album and track), lyrics (local `.lrc`) and waveform (decoding a WAV) services and asserts the music folder is identical afterwards, with no new files. The playlists and import paths are covered by their own tests (external originals untouched).

## Phase 4: Playlists ✅ (UI is 7.4/7.5)
Done: `playlists::{io, discovery, manager}` (parse, encodings, PLS, tree, managed CRUD, overrides, copy-back, conflicts) with 9 tests.
- ✅ 4.1 **Service wiring** (`service/src/playlists.rs`, thread `melatonin-playlists`, own DB connection). `ServiceHandle::playlists(PlaylistCommand)`: `Refresh`, `Load`, `Save`, `Create`, `CreateFolder`, `Rename`, `Move`, `Delete`, `DiscardOverride`, `CopyBack` (the only place a `UserAuthorization` is built), `ResolveConflict{keep_mine}`, `SaveAsManaged`, `Import{source, folder}` (m3u/m3u8/pls → new managed playlist, name made unique), `SetLibraryDirs`, `ConfigChanged`. Override changes are persisted to the DB. Events: `PlaylistsTree`, `PlaylistLoaded(PlaylistView{playlist, available})`, `PlaylistCreated`, `PlaylistChanged`, `PlaylistConflict`. **Not done: `Export`** (needs `AppFs::write_user_chosen(path, bytes, UserAuthorization)`, restricted to playlist extensions, refusing to overwrite non-playlist files). Add it with the UI's export dialog.
- ✅ 4.2 **Roots.** Managed dir + `playlists.extra_roots` + dirs from the library scan (`LibraryWorker` sends `SetLibraryDirs` after each successful root scan; remembered in the DB so they appear at startup). Roots nested inside another root are dropped so nothing is listed twice. One recursive watcher (300 ms debounce) over all roots; the tree is rebuilt 300 ms after the last change. Known gap: a `Playlists/` dir created later inside a library root is only noticed at the next full scan, not by the incremental watcher path.
- ✅ 4.3 **Self-write suppression.** Each of our writes records (path → content signature); watcher events matching it within 3 s are ignored. Atomic-write temp files (`.name.melatonin-tmp-…`) and other hidden files are always ignored.
- ✅ 4.4 **Conflict detection.** After every tree rebuild and after commands, overridden originals are checked. `PlaylistConflict` is sent once per conflict until it is resolved.
- ✅ 4.5 **Availability marks.** `PlaylistView.available[i]` is false for missing files and remote streams.
- ✅ 4.6 **Playlist artwork** (service side). `ArtworkClient::request_playlist(path, track_paths, size)`: override (`artwork_override("playlist", path)`) → 2×2 mosaic of the first four distinct album covers in playlist order → one cover if fewer than four → none. Tested. The UI sets the override from the playlist page (7.5) and passes the track paths of the loaded playlist.
- ✅ 4.7 Tests. Added a malformed-file test (binary junk, Latin-1, empty, broken `.pls`, a directory named like a playlist, very long lines): discovery still lists the good playlist and loading never panics. Rename while an override exists is covered by the external-override test (the original never renames, only `#PLAYLIST:` changes); folder moves by the managed test.

## Phase 5: Audio & playback 🟡 (left: DAC lead-in and real-hardware checks of 5.5, the manual half of 5.7)
Done: engine (gapless verified by test, RG chain, bit-perfect flags, device monitor + fallback, sink override), spectrum DSP (tests), sample tap (tests), waveform generator, player controller (queue ↔ engine, persistence, error streak).
- ✅ 5.1 **Player controller tests** (`player.rs` tests: real engine + `fakesink`, generated WAVs, a harness that pumps engine events): gapless order, PlayNext during playback, removing the pending next, repeat-track, end of queue, error streak (5), queue restore. They found a real bug (fixed): EOS with entries left now continues instead of stopping. Not covered: seek/restore-position audio check, shuffle through the controller, race of editing the queue exactly at a transition (needs a controllable engine fake).
- ✅ 5.2 **Waveform service** (`service/src/waveform.rs`, thread `melatonin-waveform`). The player calls `WaveformClient::prepare(current, next)` from `sync_next` (every queue change and track start). The worker decodes the current track first, then the next, caches each at `waveforms/<hash(path,size,mtime,buckets)>.bin` via AppFs, and sends `Event::Waveform{path, peaks}` (1200 buckets, 0..=255) for the **current** track only. A job that is no longer wanted is cancelled immediately by `prepare` (skipping through an album does not queue decoding). Corrupt cache files are regenerated. Undecodable files produce no event: the UI must clear its waveform on `TrackChanged` and fall back to a plain slider. Open: lower the thread's CPU/IO priority; purge cache entries of files that no longer exist (1.2 KB each, low priority). Bug found and fixed on the way: `waveform::generate` assumed `gst::init()` had run.
- ✅ 5.3 **Live settings.** `PlayerCommand::ConfigChanged(PlaybackConfig)` applies `engine.set_settings(..)` (rebuild + resume at the same position) and the restart threshold; failures toast. `ServiceHandle::config_changed(&Config)` fans a new config out to the player, library, playlists and lyrics services: **call it from the config reload (8.1) and the settings window (8.2)**. Tested: bit-perfect locks the volume live and unlocks again.
- ✅ 5.4 **MPRIS** (`melatonin-mpris`, glue in `app/src/ui/mpris.rs`). Pure model (`model.rs`: snapshot → advertised state, seek maths, `Seeked` detection) + D-Bus glue over `mpris_server::Player` (Rc-based: single thread, spawned on the GLib main context; the crate stays GTK-free via `Hooks` closures). Implemented: play/pause/toggle/stop/next/previous, relative and absolute seek (track id checked), volume/shuffle/loop set by clients, metadata (title, artists, album, album artists, genre, track/disc number, length, per-queue-entry track id), `Raise` (also from the hidden window), `Quit`, `Position` pushed every 500 ms, `Seeked` on jumps, instance-name fallback `melatonin.instance<pid>`. Verified by `tests/dbus.rs` (an MPRIS client over a **private** bus: `distrobox-enter -n diamond -- env MELATONIN_TEST_DBUS=1 dbus-run-session -- cargo test -p melatonin-mpris --test dbus`; it skips itself otherwise) and by driving the real app with `busctl` (registers, Identity, `Quit` exits). Not yet tried: GNOME/KDE media keys and `playerctl` on a real desktop session. Do this once the UI can start playback. Open: `CanGoNext/Previous` are "a track exists" (the snapshot has no queue length), `OpenUri`. `mpris:artUrl` is now supported: the app requests the 384 px thumbnail of the playing track and the bridge adds `file://…` to the metadata when it arrives (tested on the private bus).
- 🟡 5.5 **Exclusive mode device reservation** (`audio/src/reserve.rs`). ✅ `org.freedesktop.ReserveDevice1` over zbus: before opening `alsa:hw:N` in exclusive mode the engine takes `org.freedesktop.ReserveDevice1.AudioN` (asks the owner, e.g. PipeWire, to release it with priority 10, then replaces it), keeps it while the card is in use (reopening the same card reuses it), refuses to give it away, and hands it back when leaving exclusive mode. If the owner refuses: fall back to the default output with the toast reason “the device is in use by another application”. No session bus: open the card anyway. Tested on a private bus (pretend sound server gives way; a second player cannot take it; release frees it; a stubborn owner keeps it). **Not done:** the silent lead-in for DACs that clip the start (needs hardware to tune), and a run against real PipeWire with a USB DAC.
- ✅ 5.6 **Duration fallback.** `Player::library_duration` (from the DB) is shown as soon as a track loads or a gapless transition happens, and replaces a missing engine duration. The engine's own value wins when present. Tested.
- 🟡 5.7 Test matrix. **Automated** (`audio/tests/formats.rs`): WAV, FLAC 16/44.1 and 24/96, MP3 CBR and VBR (Xing), Vorbis, Opus (48 kHz), WavPack, AAC and ALAC in M4A are encoded on the fly and each neighboring pair plays gaplessly through the engine (so every change of format, rate and depth is covered) with a duration within 150 ms of the truth. **Still manual** (record in `docs/TESTING.md`): Bluetooth sink, USB DAC, HDMI, unplug during playback, RG with a known −10 dB file, listening for gaps by ear.

## Phase 6: Lyrics ✅ (UI is 7.7)
Done: resolution order, cache, LRCLIB provider, LRC parser (core).
- ✅ 6.1 Providers: `lrcmux` and `lyrics.ovh` (see `providers/mod.rs`). Default order: lrclib → lrcmux → lyrics.ovh. Implemented with fixture-tested parsing. lrcmux's schema is unpublished: it follows what Tauon reads (line start assumed to be milliseconds), so **verify once against the live API** (`curl 'https://api.lrcmux.dev/get?artist=…&title=…&format=json'`) and fix `providers/lrcmux.rs` if the units or fields differ. lrcmux aggregates several sources including Genius, so it is the Genius path for now. Test response parsing with saved JSON fixtures (no network in tests). A direct Genius provider is **not** part of this phase: see "Later" L.1.
- ✅ 6.2 **Service wiring** (`service/src/lyrics.rs`): thread `melatonin-lyrics` (commands + local lookups) and `melatonin-lyrics-online` (blocking network). The player thread sends `LyricsCommand::TrackChanged(path)` at every track start (no prefetch). `ServiceHandle::lyrics(cmd)`: `Refresh` (re-read local, bypass online cache), `FindOnline` (candidates from all providers, ignoring local sources and the cache), `Choose(Candidate)` (cached for later plays), `SetOverride{track, text}` (`lyric-overrides/<hash>.lrc` via AppFs + DB row; empty text clears; 1 MB limit), `ClearOverride`, `ConfigChanged`. Events: `Event::Lyrics{track, state: Disabled | Searching | Found(FoundLyrics) | NotFound}` and `Event::LyricsCandidates{track, candidates}`. Stale lookups are skipped and late results dropped (generation counter). Online search needs a title and an artist (primary artist, "feat." stripped) from the library metadata. Files outside the library are looked up locally only. Local sources and overrides always beat online results: `Choose` shows the pick now, but a `.lrc` file or override wins again on the next play, so the UI should offer "Edit lyrics…" (override) to make a choice permanent over a local file.
- ✅ 6.3 `prefer_synced` is passed to both the local and the online resolution. The synced/plain view toggle is UI-only state (`state_keys::LYRICS_SYNCED_VIEW`), to be done in 7.7.

## Phase 7: User interface 🟡 (all built; 7.12 needs an Orca pass. None of the pages has been looked at on a real screen)
Skeleton done (plus a `ui/ctx.rs` context with a small event bus that views subscribe to, see `Ctx::subscribe`): window layout with resizable `Paned`s and panel toggles, theme CSS + color scheme, keyboard shortcuts (space, Ctrl+←/→, Ctrl+F, Esc), playbar (transport, volume, shuffle, repeat, time toggle, seek), spectrum widget, album list placeholder, close-to-background.

Structure to create (`crates/melatonin-app/src/ui/`): `nav.rs` (history stack), `views/albums.rs`, `views/album_detail.rs`, `views/playlists.rs`, `views/playlist_detail.rs`, `views/queue.rs`, `views/search.rs`, `nowplaying.rs`, `artwork.rs` (texture cache + async requests), `waveform.rs`, `devices.rs`, `settings.rs`, `dialogs.rs`.

- ✅ 7.1 **Navigation** (`ui/nav.rs` pure + 8 tests, `ui/router.rs`). History with per-entry scroll offsets; only the entries near the cursor keep their widgets (cursor, one forward, three back), the rest rebuild on demand with the scroll restored. Last 50 routes are saved under `state_keys::NAV` and entries that no longer resolve are dropped on restore; search pages are never restored. Back/forward buttons, mouse buttons 8/9, Alt+←/→, sidebar selection follows the route, typing in search updates one history entry in place, Escape or an empty box leaves search. Not verified by eye: I could not take screenshots of the Wayland window.
- ✅ 7.2 **Album grid** (`ui/views/albums.rs`). `GridView` of cards (192 px cover, title, artists with `artist_separator`, year), sort dropdown + reverse toggle persisted in `state_keys::ALBUM_SORT` (written through the new `ServiceHandle::save_ui_state`, since the UI thread must not write the DB), unavailable albums dimmed, list refreshes on `LibraryChanged` without resetting the scroll if nothing changed. Covers come from `ui/artwork.rs`: a 500-entry LRU of textures in front of the thumbnail service, files read asynchronously, negative results cached until the library changes (tested). Gap: a cover changed on disk shows after a restart.
- ✅ 7.3 **Album detail** (`ui/views/album_detail.rs`). Done: 384 px cover, title, artists, year · tracks · duration, play, shuffle, Open folder (`FileLauncher`), tracks grouped by disc (headers only when there is more than one disc), track artists shown only when they differ from the album's, double-click plays the album from that track (`PlaybackSource::Album`), right-click Play next / Add to queue / Add to playlist… (and the whole album from the ⋯ menu; `dialogs::pick_playlist` uses `PlaylistCommand::Append`), playing track highlighted, unavailable tracks dimmed and skipped, a page for an album that no longer exists. Also done: ⋯ menu Choose cover image… / Use the automatic cover (new `LibraryCommand::SetArtwork` copies the image into `artwork_overrides_dir` via AppFs, tested), shuffle starts at a random track.  **Now also:** ⋯ menu Split album… (tick tracks; only a real split is allowed), Merge with another album… (searchable list, albums with the same title first; `merge_candidates` tested), Undo my corrections (`ResetAlbum`, with confirmation); after a split or merge the page follows the album to its new id.
- ✅ 7.4 **Playlists page** (`views/playlists.rs`). One level of the tree as cards: folders (folder icon) and playlists (cover mosaic, requested once the playlist's tracks are loaded); duplicate names show `location_hint`; the up arrow goes to the parent folder; New playlist (opens it), New folder, Import… (`FileDialog`); right-click Rename / Delete on managed items; drag a managed playlist or folder onto a folder to move it. Library playlists (external) are read-only here. The tree walking is tested (`children_of`, `parent_of`). `PlaylistRenamed` makes the history and open pages follow a rename or move.
- ✅ 7.5 **Playlist page** (`views/playlist_detail.rs`). Cover, editable name (`EditableLabel`, renames managed and external), play/shuffle, filter box, sort (playlist order / title / artist, reversible; tested in `listing.rs`), virtualised rows with cover, title, artists, album, duration, missing files dimmed with a tooltip, drag to reorder (only in playlist order with no filter), Delete removes the selected rows, double-click plays from that row in the order shown. Banners: *changed in Melatonin* (Copy to original after a confirmation, Save as new playlist, Discard changes) and *original changed on disk* (Keep mine, Use theirs, Save mine as new). Menu: Open file location, Save as new playlist…, Delete (managed). Service additions: `PlaylistCommand::Append`, `Event::PlaylistRenamed`. Not verified by eye or by clicking.
- ✅ 7.6 **Queue page** (`views/queue.rs`) on the shared `views/table.rs`. Source column links to the album or playlist, current row highlighted, double-click jumps, drag reorders (`Move`), Delete removes the selection, Clear queue, empty state. Only rebinds (keeps the scroll) when just the current entry moved.
- ✅ 7.7 **Now-playing panel** (`ui/nowplaying.rs`). Cover (384 px), title, artists, album button (to the album page), lyrics list with the active line highlighted and centered by a 100 ms timer that only runs while the panel is mapped, click a line to seek, Synced/plain toggle (remembered in `ui.lyrics_synced`), source line (“From lrcmux”, “Your own lyrics”…), states for off / searching / not found. ⋯ menu: Refresh, Choose another result… (candidates dialog), Edit lyrics… (writes `SetOverride`; `Lyrics::to_lrc` round-trips, tested), Remove my lyrics. Not verified by eye.
- ✅ 7.8 **Playbar** (`ui/playbar.rs`, `ui/waveform.rs`). Cover button opens a 720 px dialog, title (library metadata, not the file name) links to the queue entry's album/playlist, artists below. `SeekBar` draws the peaks as mirrored bars in `waveform_played` / `waveform_unplayed` with a cursor line, falls back to a thin line without peaks, click/drag seeks on release, ←/→ ±5 s, accessible slider with value. Output-device popover lists `Event::Devices` with icons and a ✓ on the current one; “(exclusive)” entries only when exclusive mode is on. Bar maths tested (`bars`, `fraction_at`, `step`). Not verified by eye.
- ✅ 7.9 **Search** (`ui/search.rs` + `views/search.rs`). The index (albums, tracks, playlists and folders) is built on a worker thread, lazily after the library or the playlist tree changed, and delivered to the UI as a finished value. Results page: album cards, track rows (play queues the track's album from it; tracks without an album play alone), playlist and folder rows. The header box debounces (GTK's 150 ms). Tested: the index finds albums, tracks by artist/case, a custom-tag MP3 and playlists.
- ✅ 7.10 **Layout persistence & responsiveness** (`ui/layout.rs`). Window size/maximized, sidebar and now-playing visibility and widths are saved (debounced 600 ms) under `ui.layout` and restored. Under 1000 px the now-playing panel is hidden and under 700 px the sidebar too, without forgetting the user's choice (`Layout::effective`, tested); the playbar is never hidden. Verified: the layout row appears in the DB after a run.
- ✅ 7.11 **Drag and drop** (`ui/dnd.rs`). Album cards (grid and search) and album track rows can be dragged onto the sidebar's Queue entry (appended) or onto a managed playlist card (appended); the payload is prefixed text and the drag offers COPY only, so the playlist-folder drop (MOVE) refuses it and nothing is ever moved (tested). Audio files from a file manager onto the Queue page. The sidebar has no per-playlist rows, so the original “drop on a playlist in the sidebar” became “drop on a playlist card”. Not tried with a mouse.
- 🟡 7.12 **Accessibility.** Every icon-only button has a tooltip (audited with a script) and the playbar buttons also carry explicit accessible labels; the seek bar is a slider with a value; lists are `ListView`s (arrows, Enter). **To do:** one pass with Orca, visible-focus check in every theme.

## Phase 8: Integration & polish 🟡 (left: PKGBUILD/RPM, 60 fps scroll check on a real display)
- ✅ 8.1 **Config & theme hot reload** (`ui/reload.rs`). `gio` directory monitors on the config folder, the folder a symlinked config really lives in, `overrides/` and both theme folders; 300 ms debounce; a broken file keeps the old settings and shows one toast (not repeated); a good one goes to `ServiceHandle::config_changed`, the theme is re-applied and the spectrum picks up visibility/height. Decision logic tested. Verified in a run: a valid edit logged “config reloaded”, a syntax error logged a warning and kept the old config.
- ✅ 8.2 **Settings window** (`ui/settings.rs`, `adw::PreferencesDialog`): Library (folders with add/remove, hidden folders, rescan), Playback (levelling mode, pre-amp, clipping, bit-perfect, exclusive with warning, resume), Interface (theme picker, duplicate theme to `~/.local/share/melatonin/themes/` through AppFs, artist separator, spectrum on/off + height, close to background, notifications), Lyrics (on, online, provider order), Advanced (open overrides folder, read-only view of the overrides with a Copy button). Every change goes through `config::write_override` and is reloaded at once. Pure helpers tested (`roots_with`, `theme_slug`, `parse_list`). Also: skip-folder names and paths (comma separated, so a folder name containing a comma cannot be entered), overrides and config.toml shown side by side. Not opened or clicked by me.
- ✅ 8.3 Ctrl+O add a music folder (folder chooser → override `library.roots`), Ctrl+, settings, Ctrl+Q really quits (`shutdown()` then `app.quit()`).
- ✅ 8.4 Track-change notifications (once per track, when it is really playing, only if the window is not active). The tray icon moved to *Later* (L.3).
- 🟡 8.5 `data/io.github.opossalite.Melatonin.desktop`, metainfo, an SVG icon and README install steps ✅. Not done: PKGBUILD / RPM spec (need a release URL); the metainfo license field is a placeholder until a license is chosen.
- 🟡 8.6 Performance. Scan/grouping numbers: see 3.3. The debug app against the 50k-track library: scanned and grouped about 7 s after the first launch, ~314 MB resident with the album grid of 4,167 albums, no warnings. **Not measured:** album grid scrolling at 60 fps (needs a real display), release-build memory, cold-disk scans.
- ⬜ 8.7 **Install / uninstall script** (`scripts/install.sh`, later). One script with `install` and `uninstall` (and `--prefix`, default `~/.local`, optional `--system`). Install: the release binary to `<prefix>/bin`, the `.desktop` file (with `Exec` rewritten to the installed binary's absolute path), the metainfo, the icons from `data/icons`; then refresh `update-desktop-database`, `gtk-update-icon-cache` and `update-mime-database` when they exist. Uninstall: removes exactly the files the install recorded (keep a manifest in `<prefix>/share/melatonin/install-manifest`), never touches user data (`~/.local/share/melatonin`, config, cache) unless the user passes an explicit `--purge`, which asks for confirmation and lists what it will delete. Also: `--dry-run`, idempotent re-runs, no sudo unless `--system`, and a check that the binary builds in release mode. Must work from the Silverblue host, so the build step runs through the distrobox wrapper while the install step uses host paths. Replace the manual steps in the README once done. Packaging (PKGBUILD/RPM) stays separate in 8.5.

## Phase 9: Testing 🟡 (automated coverage of §20.8 done except device switching; CI written, not yet run on GitHub)
- 🟡 9.1 Spec §20.8 coverage. Grouping edge cases ✅. Queue ✅. Playlists/overrides ✅. Config ✅. Gapless ✅. Audio formats ✅ (5.7). Malformed/missing metadata ✅ (`library/tests/formats.rs`). Unavailable drives: availability follows the drive (service test) ✅, the player skips unplayable files (player tests) ✅. Lyrics sync: LRC parsing/offsets (core), active line (`nowplaying::active_index`) ✅. Exclusive device reservation ✅ (private bus). **Manual only:** device switching and output backends.
- ✅ 9.2 CI: `.github/workflows/ci.yml` on an Arch container: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`. The workspace is clean under those flags locally (the old clippy warnings in core/storage/audio/playlists were fixed). The workflow itself has not been run on GitHub.

## Phase 10: Feedback from first hands-on use 🟨 (mostly implemented 2026-12-12; see the status note)
**Status (2026-12-12):** everything below is implemented and covered by unit tests where the logic is pure, except what is listed here. **Not done:** 10.1.2 (start-of-song glitch, needs hardware); the waveform-decode duration feedback in 10.1.11 (only the MP3 frame scan and VBR-header validation exist; other formats keep lofty's value); the `adw::Clamp` around the now-playing cover (10.1.7); the spectrum "more options" dialog (10.6.2; the right-click menu has colors, peaks, gravity, gaps and height); the `accent_color` override (10.7.1); the `pick_playlist` dialog highlight styling (10.2.6); L.4 and 8.7 are later phases. **Unverified by eye** (no screenshots were possible): backdrop-click closing (10.1.3), the playbar layout, the table header and index cell, the spectrum menu, panel clamps, the new themes' contrast. Existing MP3s are re-read once on the next scan (rows lacking `duration_source`), so VBR lengths correct themselves.
Investigated on 2026-12-12 by reading the code; 10.1.1 was also reproduced in the player harness. File paths are relative to `crates/`; `ui/` means `melatonin-app/src/ui/`. Line numbers are as of commit 73e2cf3 and will drift. Rule 10: every pure-logic fix gets a regression test. Rule 6: no hardcoded colors, so new styles are `mel-*` classes added to `CSS_CLASSES` and `to_css` (`melatonin-core/src/theme.rs`). Rule 8 applies to every new config key.

**Suggested order:** 10.1.1 → 10.1.4 → 10.1.3 → 10.1.5 → 10.1.9 → 10.4.1/10.4.3 → 10.2.x (one UI pass, includes 10.2.8) → 10.3.x (shared table work) → 10.1.10 → 10.5 → 10.6.2 → 10.7 → 10.1.2 (needs hardware) → 10.1.11 (research).

### 10.0 Decisions (made by the user on 2026-12-12)
- **10.1.5:** with fewer than 4 distinct covers, show the first cover (spec 4.6 stays). Only the 4th-cover bug gets fixed.
- **10.4.2:** local lyrics (embedded, `.lrc`, `.txt`) are choosable in the source popover alongside online results. `resolve_local` must return every local source it finds; a local source stays the default.
- **10.4.3:** only a real plain text counts as "Unsynced". A synced result with its timestamps stripped does not.
- **10.7.2:** saved album corrections are ignored after the removal; grouping comes from tags only. The `Specification.md` edits for this are approved.
- **10.7.3:** saved lyrics overrides keep loading, read-only ("Your own lyrics"), until L.4.
- **10.1.11:** subtract the LAME encoder delay/padding from MP3 lengths, to match what GStreamer plays.
- **10.1.3:** the backdrop click closes every dialog, including `ask_text` (no opt-out).
- **10.2.4:** "album view" means the album page (`album_detail.rs`): title/artist alignment in the track rows and the track index sitting too far right.
- **10.3.1:** Spotify-style index cell (see the table in 10.3.1); the "now playing" icon can be static at first.
- **10.2.8:** album grid card text centered under the cover (and playlist cards to match).
- **10.3.3/10.3.4:** right-click works as it does on the album page today and the user likes it: it does **not** select the row, and the menu acts only on the clicked track. The queue and playlist menus (Remove included) and the ⋯ button follow the same rule. Keep the album page's current popover style and behavior when factoring out `track_menu.rs`; only add entries (e.g. Go to album, Remove) and tidy highlight shapes.

### 10.1 Bugs
- ✅ 10.1.1 **Play button dead after a ReplayGain/clipping change. Reproduced, cause known.**
  - **Cause:** `Engine::set_settings` → `reconfigure_preserving_position` (`melatonin-audio/src/engine.rs:567-591`) goes Ready → Paused → seek → Playing. The re-preroll posts a STREAM_START with a *new* group id, so the duplicate check (`engine.rs:655-663`) lets it through, and the engine emits `TrackStarted(current)`. `Player::on_track_started` (`melatonin-service/src/player.rs:450-479`) takes it for a gapless race and calls `queue.advance`.
    - With more tracks: every settings change skips to the next one.
    - On the last track: `advance` returns None → `engine.stop()` but `loaded` stays true. Play then sends Resume → `engine.play()` → another `TrackStarted` → stopped again. That is the dead button.
  - **Same bug, other triggers:** `set_device` and the unplug fallback (`engine.rs:323, 618`).
  - **Fix:**
    1. Engine: `restarting: AtomicBool`, set in `reconfigure_preserving_position`. The StreamStart handler skips `TrackStarted` while it is set and `queued` is None, but still sends `DurationChanged`.
    2. Engine: if the reconfigure happens after `about-to-finish` (`queued` is Some), playbin's `uri` already points at the next file. Restore `uri` from `current` and move `queued` back to `next`.
    3. Player hardening: in the None branch set `loaded = false` after `stop()`. Treat `TrackStarted(path)` equal to the current entry's path, when `pending_next` differs, as a restart, not an advance.
  - **Tests (player harness, like `playback_settings_apply_live`):**
    - `[a 6s, b]`, `ConfigChanged(preamp)` → still on `a`, Playing; pause/play still work.
    - Single track: after `ConfigChanged`, `TogglePlayPause` reaches Playing.
    - Engine test: `set_settings` and `set_device` emit no `TrackStarted`.
- ⬜ 10.1.2 **Glitch at the start of a song.** Not reproduced. Candidates, most likely first:
  1. `load()` sets the pipeline to Ready (`engine.rs:203`), which closes the PipeWire stream on every non-gapless start. The USB DAC relocks and loses the first milliseconds (the open "DAC lead-in" item in Phase 5).
     - Test: gapless same-rate transitions are clean, manual starts glitch.
     - Fix: try Paused instead of Ready so the sink stays open; else a short silent lead-in when the device was idle or the rate changed.
  2. The waveform decode of the current *and* next file runs at full speed at track start (`melatonin-service/src/waveform.rs`, priority TODO at :17). Test: disable waveforms or use a release build.
  3. `rgvolume` uses the fallback gain until tags arrive (a level step), and `rglimiter` compresses above about −6 dBFS. Test: RG off, limiter off.
  4. Underrun in debug builds.
  - **First step:** `GST_DEBUG=pipewiresink:5,audiobasesink:4,rgvolume:5 MELATONIN_LOG=debug`, then compare `MELATONIN_AUDIO_SINK=pulsesink`.
  - **Test:** a pure "should we add a lead-in" decision function, if fix 1 needs one.
- ✅ 10.1.3 **Backdrop click does not close dialogs.** Confirmed: libadwaita 1.10 floating `AdwDialog`s never close on a backdrop click (only bottom sheets do), and there is no API for it.
  - **Fix:** one window-wide `GestureClick` on the `adw::ApplicationWindow` (`ui/window.rs`), capture phase, button 1.
    - On press: note whether `window.pick(x, y)` is outside `window.visible_dialog()`.
    - On release: if both ends were outside, `dlg.close()` and claim the sequence. This stops text-selection drags from closing it.
    - `AlertDialog::close()` already answers "cancel". Popovers have their own surfaces and are unaffected.
  - **Also:** give the enlarged cover dialog (`ui/playbar.rs:259-268`, only a child today, so Escape is the only way out) an `adw::ToolbarView` + `adw::HeaderBar` with a close button.
  - **Decide:** should `ask_text` (`ui/dialogs.rs`) opt out so typed text isn't lost? That needs a per-dialog marker (e.g. a widget name).
- ✅ 10.1.4 **Albums/Playlists tab does nothing while a detail page is open.** Confirmed.
  - **Cause:** navigation only listens to `connect_row_selected` (`ui/window.rs:172`). The router already selects row 0 for `Album(_)` and row 1 for `Playlist(_)` (`ui/nav.rs:32-39`), and clicking an already-selected row emits nothing. It works "sometimes" because after a search no row is selected.
  - **Fix:** also connect `row-activated`, which fires on every click and on Enter. `Nav::push` already ignores the same route, so no duplicate history. Move the index→route closure into `nav.rs` as `Route::sidebar_root(i)`.
  - **Tests:** `sidebar_root(sidebar_row(r))` is the section root for every route; after `push(Album(x))`, `push(Albums)` returns true.
- ✅ 10.1.5 **Playlist mosaic not regenerated when a 4th unique cover is added.** Cause found.
  - **Cause:** the UI texture cache is keyed only by `(Playlist(path), size)` (`ui/artwork.rs:23,79-85`). With 3 covers the service returns the first cover's thumbnail. That is a *positive* entry, and `LibraryChanged` only drops negative ones (`ui/artwork.rs:107-111`). So after a 4th cover, `fill_mosaic` (`ui/views/playlists.rs:222`) and `show_with` (`ui/views/playlist_detail.rs:295`) hit the old texture and never ask the service again. The service would build the mosaic correctly.
  - **Two more bugs in the same path:**
    - `melatonin-service/src/artwork.rs:218` stops after 4 *albums*, counting albums without art, so 5 albums with one art-less one gives only 3 covers.
    - The `pending` dedupe (`service/artwork.rs:99`) drops a new request, and its new track list, while an older one is queued.
  - **Fix:**
    - Keep a hash of each playlist's track list in the cache `State`; when it changes, drop every cached size for that playlist and request again.
    - Count non-placeholder covers instead of albums.
    - When a job is already pending, replace its `tracks`.
  - **Tests:** pure `State` test (changed hash invalidates, same hash hits). Service test: 3 albums → no mosaic, 4 → mosaic, an art-less album among the first four still gives a mosaic.
- ✅ 10.1.6 "Synced" shows before lyrics load: see 10.4.3 (same fix).
- ✅ 10.1.7 / 10.1.8 **Side panels can grow too large.** Confirmed.
  - **Cause:**
    - `main_paned` (`ui/window.rs:217`) leaves `shrink_end_child` true, so the content can be squeezed to nothing.
    - `right_paned` (`ui/window.rs:208`) leaves `shrink_start_child` true.
    - There is no maximum while dragging: `layout.rs` `MAX_PANEL = 700` is only applied when loading.
  - **Fix:**
    - Set `shrink_*_child(false)` and give the content a `width_request` of about 360.
    - Clamp in the existing `notify::position` handler (`ui/window.rs:298`) with a re-entry guard.
    - Pure helpers in `ui/layout.rs`: `clamp_sidebar` (about 160..=360) and `clamp_now_playing` (about 260..=480), both keeping the content's minimum. Use them on restore too (`ui/window.rs:215,323`), and lower `MAX_PANEL`.
  - **Why the right panel's contents misbehave:** `artwork::new_art` (`ui/artwork.rs:159`) sets only a minimum size. Its `Picture` grows to the texture's 384 px and pushes the lyrics down. Wrap it in `adw::Clamp` (or an `AspectFrame`) with a maximum.
  - **Tests:** clamp helpers, including both panels open in a 1000 px window.
- ✅ 10.1.9 **Spectrum far too slow.** Cause found by comparing with ddb_musical_spectrum's `render.c`.
  - **Main cause:** the original applies bar gravity only when `enable_amp` is on, and it is off by default, so bars follow the FFT every frame and only the peaks fall. Our port always applies it (`melatonin-audio/src/spectrum.rs:182`). With `bar_falloff=100` / `bar_delay_ms=100` a bar takes about 1 s to fall 60 dB.
  - Peaks also follow the smoothed bar (`spectrum.rs:196`); the original's follow the raw level.
  - **Also:** the UI throttle `elapsed < refresh_ms` (`ui/spectrum.rs:47`) on a 60 Hz clock ticks every 33 ms instead of 25 ms, so peak gravity runs about 25% slow.
  - **Also:** `Spectrum::apply_config` (`ui/spectrum.rs:138`) never resets the analyzer, so spectrum config changes apply only after a resize.
  - **Fix:**
    - New key `spectrum.bar_gravity = false` (the original's `enable_amp`); gate bar gravity on it.
    - Peak gravity against the raw level.
    - Step the throttle by `last += refresh` and catch up on missed ticks (or pass the real dt).
    - `apply_config` sets `analyzer = None`.
  - **Tests:** with defaults, a loud frame then silence gives bars at 0 while the peaks hold; with `bar_gravity` the bar follows the original formula; peak hold length in ticks.
  - **Check:** the user's fork (opossalite/musical_spectrum) for motion changes.
- ✅ 10.1.10 **Waveform looks brickwalled.** Confirmed.
  - **Cause:** `melatonin-audio/src/waveform.rs:112-114` stores the max |sample| of each of 1200 buckets (about 0.2 s each) as linear u8. Modern masters reach about 0 dBFS in almost every bucket. The UI takes the max again per bar and draws it linearly (`ui/waveform.rs:28,100`). The dynamics are lost in the stored data, so a drawing-only fix is not enough.
  - **Fix:**
    - Accumulate sum of squares and store **RMS in dB** (`u8 = (dB+60)/60·255`, floor −60 dB).
    - Bump the file magic to `MWF2` (`from_bytes` then rejects old files and they regenerate) and add a version to the cache key (`melatonin-service/src/waveform.rs:136`).
    - UI: convert back to linear, normalize by the track's 95th–98th percentile, optional gamma of about 0.7.
  - **Tests:** RMS of a 0.5-amplitude sine is about −9 dB; a loud/quiet fixture gives clearly different bars; MWF1 is rejected; the percentile normalizer.
- ✅ 10.1.11 **Accurate length for VBR MP3 and similar files (research first; don't start without it).**
  - **Today:** lofty 0.26 `properties().duration()` at scan time (`melatonin-library/src/metadata.rs:57-60`) goes into `meta_json` (`AudioProperties.duration_ms`), and album totals are its sum. The player prefers GStreamer's `DurationChanged` (`player.rs:237,433-436`); album, queue and playlist views use the DB value. The waveform buckets are sized from the DB duration (`melatonin-audio/src/waveform.rs:47-74`), so a wrong length also misaligns the wavebar.
  - **Where lofty is wrong:**
    - MP3 without a Xing/VBRI header: stream size ÷ *first frame's* bitrate (its own "TODO: Actually handle VBR"). This is the Audacious bug.
    - MP3 with a header: any frames>0 header is trusted, even a wrong or truncated one; LAME delay/padding is ignored (about 50 ms too long).
    - ADTS AAC: estimate from the first frame.
    - FLAC with 0 total samples: no duration.
    - WavPack with an unknown count: no duration.
    - Accurate already: Ogg Vorbis/Opus, APE, MP4.
  - **Plan:**
    1. New pure-Rust `melatonin-library/src/duration.rs`. It reads the header region, and walks the frames (header → frame length → skip) only when needed:
       - MP3 with no header, or a header whose byte count is more than ~1% off the real stream or implies a bitrate outside 8–320 kbps;
       - a truncated file;
       - ADTS;
       - FLAC/WavPack with an unknown count: scan the tail for the last frame/block instead.
       - Headerless CBR: sample a few frames mid-file and keep lofty's value if they all agree.
    2. Add `duration_source: Option<Header|Scanned|Estimate|Decoded>` to `AudioProperties` with `#[serde(default)]`. It lives in `meta_json`, so **no migration**. Add a one-off background re-read of MPEG/AAC rows with no `duration_source`, because unchanged files are not rescanned.
    3. The waveform worker already decodes the whole file: return the exact sample count and send `LibraryCommand::UpdateDuration { path, ms }` (DB write on the library thread, then album totals regroup).
    4. The player prefers a Scanned/Header/Decoded DB value over GStreamer's, which also estimates headerless VBR.
  - **Cost:** the frame walk reads the whole file (5–10 MB), but only for headerless or suspicious files; most LAME files have a header. Benchmark against the 3.3 numbers.
  - **Fixtures (testkit):** CBR; VBR with Xing; VBR without a header; a truncated file with an over-claiming Xing; LAME delay/padding arithmetic; FLAC with 0 samples; ADTS.

### 10.2 Layout, spacing and selection (one UI pass)
- ✅ 10.2.1 **Times on both sides of the seek bar.** Today `seek_row` is `[seekbar, time_btn "pos / dur"]` (`ui/playbar.rs:123-135,288-292`).
  - New: `[elapsed label, seekbar (hexpand), time_btn]`. Both with `mel-dim` + `numeric` and `width_chars(6)`; the right one keeps the length/remaining toggle.
  - Pure `clock_labels(pos, dur, remaining) -> (String, String)` with a test.
- ✅ 10.2.2 **Play button too large.** `.mel-play-button` is 6u = 48 px (`theme.rs:507`), shared with the album/playlist headers. Add `.mel-playbar .mel-play-button { min-width: 4.5u; min-height: 4.5u; padding: 0 }` (about 36 px) to `to_css`.
- ✅ 10.2.3 **Wider seek bar.** The bar is hexpand but the row is crowded.
  - Crowding: `info.set_width_request(260)` (`ui/playbar.rs:89`) with ellipsized labels whose natural width is the full title; the time button's `width_chars(13)` (:126); 16 px spacing; the right cluster with a 120 px volume slider (:163).
  - Fix: `max_width_chars` on the title/artist labels and about 200–220 px for the info; the split time labels from 10.2.1; volume about 96 px. Or a `gtk::CenterBox` so the center gets all the slack.
- ✅ 10.2.4 **Spacing.**
  - *Playbar title vs artist:* the title is a `flat` Button with Adwaita padding (`ui/playbar.rs:91`), the artist a bare label. Add a `mel-link` class (no padding/min-height/background, hover from `Theme`) and use it there and for any link-style button (now-playing album button, the table Source button).
  - *Album page rows* (`ui/views/album_detail.rs:365-395`):
    - The inset is applied twice: `margin_start(12)` on the row box plus `.mel-row` padding. That and `width_chars(3)` + `xalign(1.0)` push the index right.
    - The text box has no `valign(Center)`, so rows with an artist line misalign.
    - Fix: drop the box margins, `width_chars(2)`, `valign(Center)` on the text, and match the disc header's inset (:71).
    - The user finds both the index *and* the title too far right. After the fix the index column should be only as wide as the play/pause icon of 10.3.1 (about 2 characters, centered in its cell), with the title right after it. Check by eye and tighten the box spacing too if the title still sits too far right.
- ✅ 10.2.5 **Selectable labels.** The only two: album title (`ui/views/album_detail.rs:169`) and now-playing title/artists (`ui/nowplaying.rs:88`). Remove both `set_selectable(true)`.
  - Stays selectable on purpose: the dialog `Entry`, the playlist name `EditableLabel`, the overrides `TextView` in Settings.
  - Check by eye whether `AlertDialog` bodies are selectable in libadwaita 1.10.
- ✅ 10.2.6 **Highlight shapes audit.**
  - *Playbar cover* (`ui/playbar.rs:82`): a flat button with Adwaita padding around a 56 px image. Add `.mel-image-button { padding:0; min-width:0; min-height:0; border-radius: artwork_radius }` and overflow Hidden.
  - *Stop after this track* and *Clear queue* (`ui/views/queue.rs:95,111`): stretched to the height of the `mel-title-xl` heading. Set `valign(Center)`.
  - *Add to playlist picker* (`ui/dialogs.rs:93-110`): a `boxed-list` inside a ScrolledWindow inside an AlertDialog. The scroller clips the card and the overlay scrollbar sits on the rows. Use `navigation-sidebar` styling, or a 1–2 px margin inside the scroller.
  - *Context menus* (`ui/views/album_detail.rs:400+`, the lyrics menu) are stacks of flat buttons in a popover. The user likes the album page's menu, so keep that style; only make sure the button highlights fill the popover width evenly with matching rounding.
  - *Table rows:* a `mel-row` box with its own hover inside the ListView row's hover (two nested highlights); the 160 px Source button highlights wider than its text. See 10.2.7.
  - **Audit rules:**
    - Three classes: `mel-image-button`, `mel-link`, `mel-icon-button`.
    - Every button in a horizontal box gets `valign(Center)`.
    - No nested hover layers.
    - Track menus use the shared `track_menu.rs` popover.
    - Walk every `"flat"` and `Button::builder().child(` with grep.
- ✅ 10.2.7 **Queue/playlist table and column headers.** Today `ui/views/table.rs` is a ListView of Boxes with fixed widths: number 4ch, 40 px art, title/artists hexpand, album 18ch, Source 160 px, duration 6ch. There are no headers, and the row has the nested hover above plus 12 px margins.
  - **Recommended now:** a `Columns` spec shared by `row_widget` and a header box above the scroller (labels `mel-dim` + `caption-heading`). Drop `mel-row` and its margins from the inner box so the ListView row carries the hover. Add a "# / Title / Duration" header to the album page too.
  - **Later, if resizable or sortable columns are wanted:** `gtk::ColumnView`. It costs a factory per column, a row GObject caching `track_by_path`, and drag-and-drop through `ColumnViewRow`.
  - **Test:** the header and row column specs match, with and without the Source column.
- ✅ 10.2.8 **Album grid: center the text under the cover.** `albums::card()` (`ui/views/albums.rs:195`) sets `xalign(0.0)` on the title, artists and year. Use `xalign(0.5)` and `justify(Center)`. The same card is used for album results on the search page (`ui/views/search.rs:106`), which changes with it. Playlist cards (`ui/views/playlists.rs:302`) are left-aligned too; center them as well so both grids match.

### 10.3 Album / playlist / queue rows
Shared work: a `ui/views/track_menu.rs` builder and the index-cell/⋯ widgets built once in `table.rs` `row_widget` (setup, not bind, because rows are recycled; handlers read the row key from the widget name, like the existing Source button and drag source).
- ✅ 10.3.1 **Spotify-style index cell** (replaces the separate "playing icon" and "hover play button" items). The track number slot in album, playlist and queue rows changes with hover and playback state:

  | Row | Not hovered | Hovered (click does) |
  |---|---|---|
  | Not the current track | number | ▶ play (play from this track, like a double-click) |
  | Current track, playing | "now playing" icon, in the playing color | ⏸ pause (pause) |
  | Current track, paused | number, in the playing color | ▶ play (resume) |
  | Current track, stopped or loading | number, in the playing color | ▶ play (play from this track) |

  - **Today:** the playing row only gets the `mel-row-playing` color from `Event::Player` snapshots.
    - Table rows: `ui/views/table.rs:273`. The queue matches the entry id (`ui/views/queue.rs:44-48`); the playlist page matches by path (`ui/views/playlist_detail.rs:51`), so a duplicated track lights up twice. Also match `snap.current.source` there so only the real entry lights.
    - Album rows: `ui/views/album_detail.rs:103-125` (`mark`).
  - **Pure logic:** `index_cell(is_current: bool, state: PlayState, hovered: bool) -> (Cell, Option<CellAction>)` with `Cell = Number | NowPlaying | PlayButton | PauseButton` and `CellAction = PlayFrom | Pause | Resume`. Put it next to the table code (or `ui/nav.rs`-style pure module) and table-test every row above.
  - **Widget:** the number label becomes a fixed-width `gtk::Stack` (pages: number label, now-playing image, play button, pause button), so switching never shifts the row. The buttons use `mel-icon-button` (10.2.6), with tooltips and accessible labels "Play" / "Pause" (7.12).
  - **Hover:** an `EventControllerMotion` on the row (enter/leave) sets a hovered flag and re-evaluates `index_cell`. CSS `:hover` alone can't switch Stack pages. In `table.rs` build the Stack and controller in `row_widget` (setup, not bind, because rows are recycled); the handler reads the row key from the widget name, like the Source button and drag source.
  - **Play/pause updates:** today the queue only rebinds when the current entry moves. Pausing or resuming must also refresh the current row's cell: keep a weak ref to the currently bound "current" row (table and album page) and update just that cell on every `Event::Player` whose state changed.
  - **Icons:** `media-playback-start-symbolic`, `media-playback-pause-symbolic`. For "now playing", start with a static symbolic icon (e.g. a 3-bar equaliser SVG added to `data/icons`, or `audio-volume-high-symbolic`). Animating it (bars moving via CSS keyframes on a small drawn widget) is optional, later; respect `gtk-enable-animations`.
  - **Clicks:** a single click on the cell button does the action; double-click anywhere on the row still plays from it. The cell button must not start a drag or select the row.
- 10.3.2 (hover play button) is now part of 10.3.1.
- ✅ 10.3.3 / 10.3.4 **⋯ button and right-click everywhere.**
  - Today only album rows have a track menu (`ui/views/album_detail.rs:403-448`, flat buttons).
  - **Builder:** `track_menu::build(ctx, anchor, item, extra)` → the same popover style as today's album menu (see 10.0: no row selection, acts on the clicked track only). Common entries: Play next, Add to queue, Add to playlist… (`dialogs::pick_playlist`), Go to album (when `album_id` is set).
    - Queue extra: Remove from queue (`PlayerCommand::Remove`).
    - Playlist extra: Remove from playlist (its `on_delete`).
  - Right-click gesture and ⋯ `MenuButton` added in `row_widget`; `album_detail::attach_menu` becomes a thin caller.
  - **Test:** a pure "menu entries for row kind" function.
- ✅ 10.3.5 **Album name opens the album.** The album column is a plain Label (`ui/views/table.rs:166-173,251`) and `Track.album_id` is available. Make it a `mel-link` button holding `Route::Album(id)` in its widget name, insensitive when there is no album. Applies to the queue too.
- ✅ 10.3.6 **Clickable covers.**
  - Move the viewer (`ui/playbar.rs:259-268`) to `artwork::present_viewer(ctx, anchor, target, playlist_tracks)`. Ask for size 768 so playlist mosaics aren't blurry.
  - Wrap the cover in a `mel-image-button` at `ui/views/album_detail.rs:154`, `ui/views/playlist_detail.rs:97` and `ui/nowplaying.rs:79`.
- ✅ 10.3.7 **Source icon in the queue.** Sidebar icons: `media-optical-symbolic` (albums) and `view-list-symbolic` (playlists) (`ui/window.rs:91-92`). The Source button gets a Box of Image + Label; set the icon in bind from the source kind (add a kind to `TableRow.source` or derive it from the `Route`).
  - **Existing bug:** `bind` never clears the Source button when `row.source` is None (loose entries), so a recycled row shows a stale label and route (`ui/views/table.rs:262-270`). Fix it here, with a test if the bind logic is extracted.

### 10.4 Lyrics
- ✅ 10.4.1 **No popup on song start.** Confirmed.
  - **Cause:** `run_online` in Resolve mode sends `Event::LyricsCandidates` on every online lookup that is not answered from the cache (`melatonin-service/src/lyrics.rs:151-156`), and the panel opens `candidates_dialog` for every one (`ui/nowplaying.rs:293-295`). A default is already chosen and cached by `resolve_online` (`melatonin-lyrics/src/lib.rs:155-171`).
  - **Fix:** add `requested: bool` to `LyricsCandidates` (true only for `FindOnline`). The UI stores candidates and never opens a dialog unprompted. The "No lyrics found online" dialog (`ui/nowplaying.rs:488-496`) becomes an empty row in the popover (10.4.2).
  - **Test:** Resolve emits `requested: false`, Candidates mode emits `true` (extend `online_results_are_dropped_when_the_track_changed`).
- ✅ 10.4.2 **Source button.** Replace the ⋯ menu (`ui/nowplaying.rs:114-134`) and the source label with a `MenuButton` labelled with the current source, modelled on the playbar output button (`ui/playbar.rs:150-161`, `render_devices` :322).
  - Popover: a `navigation-sidebar` ListBox with ✓ on the current source; stored candidates; "Search all providers" (`FindOnline`, sent lazily when the popover opens with no candidates); Refresh. A row sends `Choose(c)`, which already exists.
  - **Gaps to fill:** a cache hit returns no candidates (`melatonin-lyrics/src/lib.rs:141-142`); `resolve_online` stops at the first synced hit (:151); local sources are never listed (pending the decision in 10.0).
- ✅ 10.4.3 **Sync indicator** (also fixes 10.1.6).
  - **Cause:** `synced_toggle` is built active and visible (`ui/nowplaying.rs:108-113`); `render_lyrics` only changes its sensitivity (:401); `show_status` never hides it.
  - **Model gap:** `FoundLyrics` holds one `Lyrics`, so it can't say whether a separate plain version exists. lrclib's plain text is thrown away when synced exists (`melatonin-lyrics/src/providers/lrclib.rs:48-55`), and `resolve_local` keeps only one of embedded/`.lrc`/`.txt` (`lib.rs:115-118`).
  - **Fix:**
    - Add `plain: Option<Lyrics>` to `FoundLyrics` with `#[serde(default)]` (the cache is JSON); fill it from lrclib's `plainLyrics` and from a local `.txt`/embedded plain next to an `.lrc`.
    - Pure `sync_indicator(state, has_synced, has_plain, prefer_synced) -> None | Unsynced | Synced | Both { showing_synced }`, returning None for searching, not found, disabled and no state.
    - UI: a plain label for the single states, two linked toggle buttons for Both. The preference stays in the UI-state key `LYRICS_SYNCED_VIEW`.
  - **Tests:** a table test over every state; the lrclib fixture keeps both versions.
- ✅ 10.4.4 **Active line highlight.** Confirmed broken, a CSS specificity bug.
  - **Cause:** `follow_playback` puts `mel-lyrics-active` on the ListBoxRow (`ui/nowplaying.rs:432,438`), but the label has its own `.mel-lyrics-line { color: text_secondary }` (`theme.rs:520`), which beats the color it would inherit from the row (`theme.rs:525`). So the highlight never shows.
  - **Fix:** selector `.mel-lyrics-active .mel-lyrics-line`, plus a stronger style (accent color or bold, maybe a slight scale). Centring already works (`ui/nowplaying.rs:439-442`).
  - **Regression test:** `to_css` output targets the label.

### 10.5 Right panel (now playing)
- ✅ 10.5.1 **Remove the album:** the `album` button and `album_target` (`ui/nowplaying.rs:46-47,90-99,164,212-218,331-342`).
- ✅ 10.5.2 **Visibility toggles.**
  - **Data already stored (no migration):** `TrackMeta.audio` (duration, sample rate, bit depth, channels, bitrate, codec) and `TrackMeta.replaygain` (track/album gain and peak), both in `meta_json`. File size is in the `tracks.size` column but not on `Track`: add a `Db::track_size` query.
  - **Codec text** today is `format!("{:?}", file_type())` ("Flac", "Mpeg"): add a pure `codec_label` mapper.
  - **Keys** in `[interface]` (named like `show_spectrum`): `now_playing_show_cover = true`, `now_playing_show_title = true`, `now_playing_show_tech = false`.
  - **UI:** check items in the panel menu (through `config::write_override`) and rows in Settings next to `show_spectrum` (`ui/settings.rs:455`).
  - **Tests:** the config doc/default tests (automatic); a pure `tech_lines(&TrackMeta, size) -> Vec<(label, value)>` ("44.1 kHz", "−6.5 dB", missing fields skipped).

### 10.6 Spectrum
- ⬜ 10.6.1 **Restore the original's motion:** the fix is in 10.1.9.
- ✅ 10.6.2 **Right-click menu and more options.**
  - **In config today:** fft_size, window, style, note range, pitch, transpose, amplitude range, interpolate, refresh, peaks, peak/bar falloff and delay, gaps, silence timeout. Settings only exposes on/off and height (`ui/settings.rs:453-464`).
  - **Missing from the original:** `bar_gravity`, `fill`, `bar_mode` (segmented LED bars), `spacing`, `bar_width` (0 = auto), `alignment`, `gradient_orientation`, a peaks color toggle, label positions, the h/v/octave grids, white/black key backgrounds, tooltip, channel mask. Pick the useful subset.
  - **Classic colors:**
    - Gradient top→bottom: `#FF0000 #FF8000 #FFFF00 #80FF78 #0094A0 #002064`.
    - Background `#000000`, peaks `#A40000`, grid `#555555`, white keys `#282828`, text `#FFFFFF`.
    - Ship them as an embedded core asset (`melatonin-core/themes/spectrum-classic.toml` parsed into `SpectrumColors`), not in UI code.
    - Select with `spectrum.colors = "theme" | "classic"`.
    - New theme keys (`white_keys`, `black_keys`, `octave_grid`) go into every bundled theme, because of `deny_unknown_fields`.
    - Our gradient runs bottom→top (`ui/spectrum.rs:106`); the original's runs top→bottom.
  - **Menu:**
    - `GestureClick` button 3 on the DrawingArea opens a `PopoverMenu` from a `gio::Menu` with a stateful `spectrum` action group: color scheme, style, peaks, bar gravity, fill, gaps, labels, height presets, "More options…".
    - "More options…" opens an `adw::PreferencesDialog` page with falloffs, delays, amplitude/note range, FFT size, window. Consider reusing it as a Settings page.
    - Writes go through `config::write_override` + reload, like `ui/settings.rs` `Writer::set`.
    - Note: `write_override` does file I/O on the UI thread (the existing Settings pattern), which strains rule 5. Moving it to a service command is worth a small follow-up.

### 10.7 Themes and removals
- ✅ 10.7.1 **More themes.**
  - **Existing** (`melatonin-core/themes/`, `BUILTIN_THEMES` at `theme.rs:24-29`): spotify-dark, gruvbox-dark, purple-dark, paper-light, solar-light.
  - **Add:** nord-dark, catppuccin-mocha, dracula, tokyo-night, one-dark, high-contrast-dark, high-contrast-light, adwaita-light. The builtin-parse test (`theme.rs:573`) covers them once they are listed.
  - **Also:** `interface.accent_color = ""` (empty = the theme's). It overrides accent/playing/success/waveform_played and derives the hover color. Show it as a few swatches in Settings.
  - **Tests:** the override changes the `to_css` output; an invalid hex falls back.
- ✅ 10.7.2 **Remove Split album / Merge albums / Undo my corrections.** Safe: `LibraryCommand` is not serialized or persisted (`melatonin-service/src/library.rs:26`), so removing variants is not repurposing them.
  - **Remove:**
    - UI: album menu entries and handlers (`ui/views/album_detail.rs:217-262`); `ui/views/corrections.rs` including `merge_candidates` and its test; the module line in `ui/views/mod.rs:5`.
    - Service: `LibraryCommand::{MergeAlbums, SplitAlbum, ResetAlbum}`, their handlers, and `finish_correction` if unused (`melatonin-service/src/library.rs:31-37,191-202,239`).
    - Library: `regroup::{merge_albums, split_album, reset_album, group_id}` and tests (`melatonin-library/src/regroup.rs:34-79`).
    - Storage: `assign_manual_group`, `clear_manual_groups`, `manual_groups` (`melatonin-storage/src/lib.rs:437-476,717`).
    - Core: `GroupInput.manual_group` and the `m:` branch and its test (`melatonin-core/src/grouping.rs:40,141,154,634`).
  - **Keep:** the `album_assignments` table (`melatonin-storage/src/schema.rs:50`, append-only). Stop reading it in `regroup_library` (`regroup.rs:13`) so saved corrections are ignored (pending 10.0); the rows stay inert, with no delete migration.
  - **Side effects for ARCHITECTURE §11:** queue entries and artwork overrides keyed by `merge-*` / `split-*` album ids go stale. The queue falls back to its title snapshot and the "no longer in library" page; the artwork overrides become orphaned rows.
  - **Docs:** ARCHITECTURE (lines ~81 and ~90), plan 3.6 and 7.3, and Specification.md (~105/417/456). The spec change needs the user's OK.
- ✅ 10.7.3 **Remove "Edit lyrics…" and "Remove my lyrics".**
  - **UI (all `ui/nowplaying.rs`):** menu items (:132-134) and wiring (:255-269), `edit_dialog` (:446-485), `clear_button` and its uses (:54,192,360,413), the "or to write your own" text (:369), the header comment (:5-6).
  - **Service:** `SetOverride`/`ClearOverride`, `override_file_for`, `MAX_OVERRIDE_BYTES` and their test (`melatonin-service/src/lyrics.rs:48-53,256-259,328-365,509-547`). Only the UI calls them.
  - **Keep for L.4:** `Lyrics::to_lrc` and its round-trip test (`melatonin-core/src/lyrics.rs:47,204`); the `lyric_overrides` table; `Db::{set_,}lyric_override`; `paths.lyric_overrides_dir`; the read path in `resolve_local` (`melatonin-lyrics/src/lib.rs:90-97`). Existing overrides keep loading as "Your own lyrics", read-only, unless 10.0 decides otherwise (then gate the read path, don't delete it).
  - **Docs:** update 7.7 and ARCHITECTURE.

## Phase 11: Second hands-on feedback (2026-12-13) 🟡
Decisions and the full task list are in `docs/UI_FEEDBACK_2026-12-13.md`. Part A (tag system core, exclusive output, start-of-song glitch) is done by Opus; Part B (B1–B10) is open for the next agent. Work through B in its stated order; B8, B6.3, B6.5, B9 wait for A1 and B10 waits for A2.

**Progress (Sonnet, 2026-12-13):** ✅ B1 config cleanup, ✅ B2 small fixes (2.4 missing "i" dot still open), ✅ B3 spectrum, ✅ B4 right panel, ✅ B5 lyrics download, 🟡 B6 (done: buttons, drop line, ID3v2.3 banner; open: per-file 2.3/2.4 selector, 6.3, 6.5), ✅ B7 album card menu. Open for Opus: A1, A2, A4; then B8, B9, B10. None of the UI work was looked at on a screen (no way to take screenshots here): it needs one pass by eye.

## Phase 12: Seek bar and spectrum vs. window size (user, 2026-12-17) ✅
- ✅ 12.1 (2026-12-17, sized like Spotify's from the user's screenshots: the center column is 40% of the playbar, at most
  722 px, centered; `playbar::playbar_columns`, an `adw::Clamp` whose maximum follows the bar's width) **Waveform seek bar
  size vs. window size.** Look at how wide (and tall) the waveform seek bar is and how it
  changes as the window is resized, from the minimum window (900 px) to wide and maximized windows, with and without the
  side panels. Decide its rules with the user (share of the playbar, minimum and maximum width, bar density), then
  implement and check by screenshot (Xvfb + xdotool, `docs/` notes in ARCHITECTURE §11).
- ✅ 12.2 (2026-12-17: the user liked the density at a 1280 px window, ~10 px per bar, and found wider windows
  stretched. `spectrum.density` = auto / single / double: auto draws two bars per note, a quarter semitone either side
  of it, once one bar would be wider than 12 px; key columns, C lines and note names stay per note. Height unchanged,
  still `spectrum.height`) **Musical spectrum size vs. window size.** The same for the spectrum above the playbar: its height
  (`interface.spectrum_height`), its width, the number of bars / note labels and how they scale as the window changes.
  Settle the behaviour with the user, then implement and check by screenshot.

## Later (after v1, only if needed) ⬜
- 🟡 L.2 Small features seen in Strawberry that fit our non-goals. ✅ *Stop after this track* (`PlayerCommand::StopAfterCurrent`: the engine gets no next file, at the end playback stops with the next entry ready; the flag belongs to the playing entry only; tested with the real engine; toggle on the Queue page). Open: *undo/redo for playlist edits*, album/grouping shuffle modes. Smart playlists and ratings stay out (spec §21 non-goals). CUE sheets only if users ask.
- ⬜ L.1 **Direct Genius provider (web scraping).** Deferred because lrcmux already queries Genius. Do it only if lrcmux misses lyrics that Genius has, or lrcmux becomes unavailable. Plan: search (optional `Authorization: Bearer` token, which means re-adding a `lyrics.genius_token` config key with its default and comment), GET the song page, extract `div[data-lyrics-container="true"]` text with the `scraper` crate, convert `<br>` to newlines, strip annotations. Keep all scraping in `providers/genius.rs`. Test against a saved, trimmed fixture page. Register it as `"genius"` in `providers_from_config`, placed after lrcmux.

- ⬜ L.4 **Tag and file editing phase.** Specified in `docs/TAGGING_SPEC.md` and planned task by task in `docs/TAGGING_PLAN.md` (phases T0–T8, decisions in its §0). Start there after the open Phase 10 items. Its core (T0–T3: read/write for all formats, payload and checksum verification, the verified save pipeline) is built and tested; see its "Implementation status". Lyrics editing stays deferred (TAGGING_PLAN D19).
- ⬜ L.3 **Tray icon** (StatusNotifierItem). Postponed by the user. Notes for later: `ksni` 0.3 brings zbus 5 and an async runtime next to our zbus 6; either wait for a zbus 6 release or write a small StatusNotifierItem with zbus. Needs the "close to tray" setting too.

## Interfaces to respect (do not change casually)
- `melatonin_core::fs_safety::AppFs`: all mutation. Adding a new kind of write means adding a method here, with a test.
- `melatonin_service::{Event, PlayerCommand, LibraryCommand, ServiceHandle}`: the UI ↔ core contract. Add variants. Don't repurpose them.
- `melatonin_storage::schema::MIGRATIONS`: append-only.
- `PlaybackSource` is persisted in the queue JSON. Add fields with `#[serde(default)]`.
- Theme TOML keys are user-facing API (`deny_unknown_fields`). Adding a key means adding it to `spotify-dark.toml` (complete base theme) and to `to_css`.
- Config keys are user-facing API. Adding a key means adding it to the struct, its `Default`, and `default_config.toml` (with a comment). The tests enforce that the last two agree.
