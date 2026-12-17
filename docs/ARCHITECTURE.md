# Melatonin architecture

This is the authoritative design. `Specification.md` says *what*. This file says *how*, and records every decision the spec delegated (§22).

## 1. Technology decisions

| Area | Choice | Why (and what was rejected) |
|---|---|---|
| Language | Rust 2024 edition | Spec preference. Memory safety for a long-running daemon-like app. |
| UI | GTK 4 (≥ 4.16) + libadwaita (≥ 1.6), **plain gtk4-rs** (no Relm4) | Native Linux integration, accessibility (AT-SPI), virtualised list and grid views for 100k-track libraries, and CSS that can be generated from theme TOML and hot-reloaded. libadwaita ≥ 1.6 exposes its colors as CSS custom properties, so themes recolor the whole stack. Rejected: Relm4 (macro-heavy, churn), iced and Slint (weak list virtualisation and a11y), Electron (forbidden). |
| Audio | GStreamer 1.x via gstreamer-rs (`playbin`) | The only mature option that covers WavPack + FLAC + MP3 + M4A + WAV + everything else, gapless (`about-to-finish`), ReplayGain (`rgvolume`/`rglimiter`), PipeWire, ALSA and Pulse sinks, and device enumeration including Bluetooth and USB (`GstDeviceMonitor`). Rejected: symphonia + cpal (no WavPack, weak device and Bluetooth enumeration, gapless and RG all hand-written), Tauon's PHAzOR (C, Python-bound, FFmpeg subprocess fallback), mpv/libmpv (playlist-centric, awkward sample tap). Details in `AUDIO.md`. |
| Tags | `lofty` (read-only) | Pure Rust, multi-value aware, all priority formats. Write APIs are never called. |
| DB | SQLite via `rusqlite` (bundled) + `rusqlite_migration`, WAL | Spec requirement. Bundled build means no system dependency. |
| FS watching | `notify` + `notify-debouncer-full` (inotify) | Standard. Polling fallback for network mounts and when the watch limit is hit. |
| Images | `image` crate (decode + resize thumbnails off the UI thread) | Decode limits guard against hostile embedded art. |
| FFT | `rustfft` | Pure Rust, replaces FFTW used by ddb_musical_spectrum. |
| HTTP | `ureq` (blocking, on worker threads) | No async runtime needed (no tokio). |
| MPRIS | `mpris-server` (zbus) | Ready-made MPRIS2 implementation. |
| Config | `toml` + `toml_edit` (comment-preserving override writes) | Spec requirement. |
| Concurrency | std threads + `crossbeam-channel`; UI receives `async_channel` events on the GLib main loop | No async runtime. Every thread has one clear owner. |
| License | **GPL-3.0-or-later** | ddb_musical_spectrum is GPL-2.0-*or-later* (verified: notice in `utils.c`/`config.c` headers and `plugin.copyright`), so it is compatible with GPLv3. Tauon is GPLv3. The opossalite fork also states GPL-2.0-or-later. All Rust deps are MIT/Apache/BSD/Zlib-compatible. |

Packaging: native first (cargo, then AUR and RPM). Flatpak later. It needs `--filesystem=host` and has to deal with XDG remapping, which conflicts with the spec's fixed paths.

## 2. Crate map (workspace `crates/`)

```
melatonin-core        pure logic, no GTK/GStreamer/SQLite/network
  ├─ paths            XDG resolution (§17)
  ├─ config           layered TOML, override writer, embedded documented defaults
  ├─ fs_safety        AppFs: the ONLY filesystem mutation gate (§18)
  ├─ model            Track/Album/PlaybackSource/… types
  ├─ text             fold() normalization, artist splitting
  ├─ grouping         deterministic album grouping (§5)
  ├─ artwork          cover-file precedence rules (§6)
  ├─ m3u              M3U/M3U8 parse/serialize/resolve (§7)
  ├─ queue            queue semantics (§8)
  ├─ lyrics           LRC parsing, active-line lookup (§10)
  ├─ search           in-memory ranked search (§14)
  └─ theme            theme TOML → Theme → CSS (§16)
melatonin-storage     SQLite schema + repository methods
melatonin-library     lofty metadata, scanner, watcher, regroup, artwork thumbnails
melatonin-playlists   discovery tree, managed edits, overrides, conflicts, PLS import
melatonin-lyrics      local/embedded/online resolution, cache, providers (LRCLIB …)
melatonin-audio       GStreamer engine, devices, spectrum DSP, sample tap, waveform
melatonin-tagedit     tag editing: native tag read/write per format (lofty), audio payload comparison,
                      embedded checksums, the verified save pipeline (docs/TAGGING_PLAN.md)
melatonin-mpris       MPRIS2 bridge (stub)
melatonin-service     background threads wiring everything. UI-toolkit-agnostic API
melatonin-app         binary `melatonin`: CLI + GTK UI only
```

Dependency direction: `app → service → {library, playlists, lyrics, audio, storage} → core`. The UI never touches GStreamer, the scanner or the filesystem directly.

## 3. Threads and data flow

```
GTK main thread ──PlayerCommand──► melatonin-player thread (Queue + Engine + DB conn)
      ▲          ──LibraryCommand─► melatonin-library thread (scanner, watcher, regroup, DB conn)
      │                              GStreamer bus thread ──EngineEvent──► player thread
      └──────── async_channel<Event> ◄── all service threads
UI reads directly (thread-safe, per frame): Engine position / running time (PlaybackClock),
SpectrumTap. The UI opens its own read-only DB connection for view queries.
```

Rules:
- One SQLite connection per thread. WAL lets readers run during scans.
- The UI thread never does file I/O beyond small DB reads. Thumbnails, waveforms and lyrics are produced on workers and delivered as file paths.
- Scanning runs on the library thread and never touches the audio pipeline. GStreamer's streaming threads are independent. TODO: idle I/O priority for the library thread.

## 4. File safety (§18): enforced, not promised

1. `melatonin_core::fs_safety::AppFs` is the only code allowed to write, rename, delete or create directories. `clippy.toml` bans the raw `std::fs` mutators everywhere else, and `cargo clippy` fails on violations (verified).
2. AppFs only allows targets under app-owned roots: data dir, cache dir (unrestricted), and managed playlist dirs (playlist files and folders only, so a managed dir inside the music library can never touch audio or images). Paths are canonicalised (symlink escapes refused), `..` is refused, and symlink targets are never written or deleted.
3. External playlists are written only through `overwrite_external_playlist`, which needs a `UserAuthorization` token. Only the "Copy changes to original" action creates one. It only overwrites existing playlist files.
4. The config dir is never an allowed root, so the program cannot write there even by mistake.
5. lofty writes only in `melatonin-tagedit/src/formats/` (banned elsewhere by `clippy.toml`), on a temp copy inside `AppFs::replace_verified`, which renames it over the original only when the verify closure (payload comparison) says the audio is identical. Library roots are a separate `RootKind::LibraryTagWrites` used only by `replace_verified`, `create_library_file` and `trash_library_file`. Otherwise lofty is only used to read. Regression tests: `fs_safety` tests, `thumbnail_generation_writes_only_to_cache`, and `external_edits_go_to_override_and_original_is_untouched`. Phase 9 adds a whole-library before/after hash test.

## 4b. Tag editing (docs/TAGGING_PLAN.md)

```
UI (ui/tagedit, edits an EditSession in memory) ──TagEditCommand::Save──► tagedit worker (service)
  → melatonin_tagedit::save::save_batch → per file: read latest tags → AppFs::replace_verified(
        write  = formats::write(temp, latest, ops),
        verify = re-read == tagedit::apply(latest, ops) && payload::compare(original, temp) == Same)
  → FileReport events → rescan saved paths
```
Pure logic (`tagmodel`, `tagedit::apply`, verification statuses) is in `melatonin-core`; format I/O is in `melatonin-tagedit`.

## 5. Album grouping (deterministic rules; spec §5, §22)

Implemented in `core/src/grouping.rs` (14 tests). Order:

0. **No manual corrections** (removed in Phase 10): grouping comes from tags and folders only. The `album_assignments` table remains in the schema (migrations are append-only) but is no longer read or written.
1. **Album directory** = parent dir. Disc folders (`CD1`, `Disc 2`, `disk-3`, `DVD1`, `Disc 1 - Bonus`) collapse into their parent.
2. **Title** = ALBUM tag. Missing or blank → **folder fallback**: album = directory, keyed by path, never merged with anything.
3. **Album artists** = ALBUMARTIST (multi-value). If missing: COMPILATION=1 → compilation artist. Else adopt siblings' (same dir and title) album artist if they agree. Else, if the siblings' *primary* artists differ ("A feat. B" → "A"), it is a compilation. Else the primary artist. Compared as an order-insensitive folded set.
4. **Candidate** = (folded title, artist set). Never title alone.
5. **MusicBrainz split**: more than one distinct `MUSICBRAINZ_ALBUMID` in a candidate → split by id. Tracks without an id join the partition sharing their directory, else the largest.
6. **Collision split**: a candidate spanning several directories where two directories hold the same (disc, track) slot is several copies or editions → split by directory. Otherwise merge (an album spread over folders).

- **Year never splits** (singles released earlier keep their own year). Album year = most common year.
- **Editions**: distinguished when the metadata distinguishes them: a different title ("(Deluxe)") separates naturally, as does a different MB release id or colliding copies in different folders. Two editions with identical tags in one folder cannot be told apart until their tags differ.
- **Folder vs metadata precedence**: tags win whenever ALBUM is present. Folders are used only for the fallback (2), for disc-folder collapsing (1), for attaching id-less tracks (5) and for collision splitting (6).
- **Display values** (title, artist list, year, directory) = most common value. Ties go to the smallest value.
- **Album id** = xxh3-128 of the grouping key. Split discriminators (`mb:`, `d:`) are appended only when a split happened, so a lone album's id survives tagging changes. Queue entries also store an album title snapshot, so a vanished id degrades gracefully.

## 6. Artwork (§6, §22)

- Album: override → cover file in album dir (then disc dirs) → embedded art of the first track (album order) that has any → placeholder.
- Now playing: track's embedded art → album art → placeholder.
- **Cover file precedence**: name rank (`cover` < `folder` < `front` < `album`), then extension rank (`jpg` < `jpeg` < `png` < `webp` < `avif` < `gif` < `bmp`), then exact-case before other casing, then byte order. So `cover.jpg` beats `cover.png`. Both lists are configurable.
- Thumbnails (64/192/384/768 px squares) are cached as PNG under `~/.cache/melatonin/artwork/`. The key includes the source path, size and mtime.
- Playlist art = 2×2 mosaic of the first four *distinct* album covers in custom order, or a single cover if there are fewer than four. It regenerates when the order changes, because its key is the list of the four sources.

## 7. Playlists (§7)

- Identity = path of the original file. Display name = file stem (or `#PLAYLIST:` in an override after an external rename).
- **Managed** (under the managed dir): edited in place via atomic writes. Paths are relative to the playlist dir, absolute when only `/` is shared. Non-UTF-8 paths are written as `file://` percent-encoded URIs.
- **External** (library `Playlists/` dirs and `playlists.extra_roots`): never written automatically. The first edit creates an override `playlist-overrides/<stem>-<hash12>.m3u8` with absolute paths and the header directives `#MELATONIN-ORIGIN:<path>` and `#MELATONIN-BASE:<xxh3 of original bytes>`. The DB mirrors this (`playlist_overrides`). **These two directives are the only custom M3U8 directives (§22). They appear only in override files.**
- **Conflict** = current hash of the original ≠ base. Resolutions: *Keep mine* (rebase), *Take theirs* (discard override), *Save mine as new managed playlist*. Copy-back is refused while conflicted. Copy-back keeps the original's relative or absolute style.
- Missing tracks stay in the list, marked unavailable (resolved path does not exist). Remote URLs are kept and never played.
- Sorting is a view projection. Saving always writes the custom order. Drag-and-drop is disabled while a non-custom sort is active.
- Identical names are never merged: nodes are keyed by path, and duplicates at one level get `duplicate_name = true` plus a location subtitle.
- Deleting: managed playlists, and managed folders only when empty. External playlists can only have their override discarded.

## 8. Queue & playback (§8)

Pure semantics in `core/src/queue.rs` (9 tests). The controller is `service/src/player.rs`.

- Entries have unique ids (duplicates allowed). Each stores `PlaybackSource` (album id plus title snapshot, or original playlist path plus name). Search results use the track's album.
- Gapless: the controller always registers `peek_next(Automatic)` with the engine. On `TrackStarted` it advances to that entry. Race handling is documented in `player.rs`.
- Repeat Track applies only to automatic advance. Previous restarts the track after 3 s (configurable).
- Five consecutive unplayable tracks → stop (prevents a skip storm when a drive disappears).
- Persisted after every change (`state` table, JSON) and the position every 5 s and on pause. At launch the queue is restored, but the device is not opened until Play (unless `resume_on_launch`).

## 9. Search (§14, §22)

In-memory index (`core/src/search.rs`), rebuilt from the DB after `LibraryChanged` and patched on playlist changes.
- Fold: case, diacritics, full-width and typographic punctuation insensitive (`Björk` = `bjork`, `’` = `'`).
- All query tokens must match (AND). Whole word 1.0 > word prefix 0.75 > substring 0.35, times field weight: title 1.0, artist 0.8, album artist 0.7, album 0.6, genre/composer 0.4, file/dir name 0.15. Bonus when the whole query equals or prefixes a field.
- Sections: Albums, Tracks, Playlists (+ folders). Default 8/50/8 results. Ties go to the shorter field, then insertion order.

## 10. Configuration & themes (§16, §17)

- Layers: embedded `default_config.toml` < `~/.config/melatonin/config.toml` < `~/.local/share/melatonin/overrides/config.toml`. Tables deep-merge and lists replace. Unknown keys produce warnings, not errors. A malformed file keeps the last good config and shows a toast.
- The GUI writes only the override file, via `toml_edit`, preserving comments. "Copy to config" shows the override file as a diff for the user to paste. The program never writes `~/.config`.
- Themes: `~/.config/melatonin/themes/*.toml` > `~/.local/share/melatonin/themes/*.toml` > built-ins (spotify-dark, gruvbox-dark, purple-dark, paper-light, solar-light). Partial themes inherit (`meta.inherits`, default spotify-dark). CSS goes onto libadwaita variables plus `mel-*` classes. Custom drawing reads `Theme` directly.
- Hot reload: the watcher on the config dir, overrides dir and theme dirs (plus the parent dir of a symlinked config.toml's target) reloads, re-applies CSS and pushes `ConfigChanged` to services. Only audio-backend changes (none in v1) would need a restart.

## 11. Edge cases and mitigations (checklist)

| Risk | Mitigation (where) |
|---|---|
| Unplugged drive or unmounted mount point looks like an empty dir → mass delete | `check_root`: device id differs from the recorded one, equals the parent's device and none of a sample of known tracks exists (btrfs changes st_dev every boot, so the id alone is not enough), or the dir is empty while the DB has tracks → *unavailable*, nothing deleted (scanner.rs, tested) |
| Enlarged cover could not be closed by clicking outside (libadwaita's dialog backdrop swallowed the click; two fixes on the dialog failed) | The cover is no longer an `adw::Dialog`: it is our own widget in the main window's `mel-viewer-layer` overlay, a dimmed backdrop whose own click gesture closes it when press and release are both outside the cover; Escape closes too. Sized with a margin (artwork.rs `show_in_layer`, `viewer_size` tested) |
| A page wider than its pane (long album table) pushed the dividers and resized the side panels | The content side of the right pane may shrink (`shrink_start_child`); dragging is still clamped to `MIN_CONTENT` (window.rs) |
| Focus rings shown after Alt+Tab or around clicked covers and links | Pointer presses and window (de)activation clear `focus-visible`; outlines are transparent app-wide and keyboard focus uses the hover color (window.rs, theme.rs) |
| Playlist custom order with playlists added, removed or renamed later | Unknown paths go after the ordered ones, by name; folders always first (playlists.rs `order_nodes`, tested) |
| (Fallback pulsesink output) Sink drops the first ms of a stream after a flush, fade-in ramp included → pop on resume/seek/start | After a pause or seek flush the fade holds silence ~one buffer, then ramps, and the seek goes back by the hold so no unheard audio is covered; track starts get no hold, so no song loses its opening (fade.rs `held_seek`, tested; measured with examples/pause_probe.rs) |
| (Fallback output; the PipeWire output keeps its own stream open) DAC suspended by PipeWire during a long pause wakes late and cuts in mid-waveform | Silent keep-awake stream to the same device after pause/stop/end and at launch, `keep_device_awake_secs` (keepawake.rs) |
| Native PipeWire output: ring runs dry mid-cycle (after a seek, decoder slower than the device) → cut to zero, click | Starting from silence waits for ~21 ms of samples; a starving cycle closes the gate over its last samples (pwout.rs `Mixer`, tested) |
| Native PipeWire output: `fade_ms = 0` → hard cut on pause | The gate always ramps at least 3 ms (pwout.rs `MIN_RAMP_MS`) |
| Native PipeWire output: playbin runs ahead of the device by the ring, so its events come early | `TrackStarted` waits until the new track's first sample is heard, EOS until the ring has played out; the engine reports its own play state (engine.rs `pw_tick`) |
| Transient I/O or permission error mid-walk | Tracks under failed dirs are kept (scanner.rs) |
| Symlink loops in library | walkdir loop detection, playlist discovery depth cap of 32 |
| Nested library roots | Other roots are skipped during a walk, so each file has exactly one root |
| inotify watch limit | `WatchError::LimitReached` → polling plus a toast suggesting a sysctl |
| NFS/SMB/sshfs (no remote inotify, may hang) | statfs magic → polled every `network_rescan_minutes`. All stat calls happen on the library thread |
| Non-UTF-8 file names | Paths are stored as byte BLOBs. M3U8 gets `file://` URIs (tested) |
| Corrupt tags or huge embedded images | lofty relaxed mode. Unreadable files are still indexed (folder fallback). Image decode limits |
| Malformed playlists, legacy encodings, BOM, CRLF, `\` separators | Tolerant parser, Windows-1252 fallback for `.m3u` (tested) |
| Partial writes and crashes | All writes are atomic (temp file + fsync + rename + dir fsync) |
| Our own writes triggering the watcher | Temp files ignored. Playlist writes are recorded as path → content signature and matching watcher events within 3 s are dropped (a real external edit changes the content, so it is never swallowed) |
| Two shutdown consumers but one shutdown message | `ServiceHandle::shutdown` sends one message per service thread (`SERVICE_THREADS`) with `try_send`, so a repeated call never blocks |
| Gapless race (queue edited while the next file is pre-rolled) | Controller reconciles on `TrackStarted` (player.rs) |
| `about-to-finish` fires before the next file is registered (very short tracks) → engine hits EOS with entries left | `EndOfStream` handler continues with the next entry (a small gap, never silence). Tested (player.rs) |
| Output device unplugged | Device monitor → fall back to the default output, keep the position, toast (engine.rs) |
| Exclusive mode while PipeWire holds the card | Fails with a message. TODO phase 5: `org.freedesktop.ReserveDevice1` |
| Config typo | Last good config kept, toast with file and line |
| Hostile theme name (`../`) | Names containing `/` or a leading `.` are rejected |
| Skipping through the queue starts a lookup per track | One online thread handles requests in order and skips any whose generation is no longer current. Late results for a previous track are dropped (lyrics.rs) |
| Skipping tracks queues up waveform decoding | `WaveformClient::prepare` cancels the in-flight decode at once if its track is no longer current or next (waveform.rs) |
| Desktop "Raise"/"Quit" while the window is hidden | MPRIS `Raise` presents the window, `Quit` stops the services and releases the single background hold (app/ui/mpris.rs) |
| No D-Bus session (containers, minimal setups) | MPRIS fails softly with a log line, the app runs without media keys |
| Small cover art (e.g. 300 px) requested at 768 px | Thumbnails are never upscaled; the UI scales the widget (artwork.rs) |
| Grid scrolled quickly: hundreds of art requests | Newest first, duplicates dropped; stale thumbnails simply land in the cache |
| Album regrouped between request and generation | The album no longer exists: the answer is `path: None` (placeholder), the UI re-requests on `LibraryChanged` |
| Drive unplugged / plugged back in | `CheckAvailability` from the desktop's mount signals; tracks are kept while the root is away |
| Album page for an album that disappeared (regroup, deleted folder) | A status page instead of an empty list; a saved history entry for it is dropped on restore (ui/nav.rs) |
| Grid card recycled while its cover is loading | The late answer is ignored: the art widget's name holds the ticket of what it should show (ui/artwork.rs) |
| Playlist renamed or moved while a page or history entry shows it | `Event::PlaylistRenamed` rewrites the history and rebuilds the page (nav.rs `rewrite_paths`) |
| Drag-and-drop reorder while a filter or sort is active | Dragging is refused: the visible order is not the playlist order (playlist_detail.rs `can_reorder`) |
| Tracks in a playlist that the library does not know | Shown with the playlist's own text (EXTINF or file name); they still play if the file exists |
| Search while the index is still building (first search, huge library) | A "indexing" message, the page fills in when the index arrives; a stale index is used until the new one is ready |
| Window narrower than 1000/700 px | Panels are hidden but the user's choice is kept; widening the window brings them back (layout.rs `effective`) |
| Saved layout from another monitor or edited by hand | Sizes are clamped (`Layout::sanitized`); missing fields use defaults |
| Config file broken while the app runs | The old settings stay, one toast, the problem is not repeated for every file event (reload.rs) |
| Symlinked config.toml (dotfiles repo) | The real target's folder is watched too, because editors replace the target file |
| User picks a cover that is not PNG/JPEG/WebP, or the file vanished | Refused with a toast; the original is only read and never changed (`SetArtwork`) |
| Same cover image chosen for two albums | Stored once by content hash, both overrides point to it |
| Files dropped on the queue that are not audio, or are folders | Ignored (folders would need blocking reads on the UI thread) |
| Lyrics arrive for a track that is no longer current | Ignored by the panel (compared with the current track path) |
| Typing in any text field (settings, dialogs, lyrics editor) | Global shortcuts (Space, Ctrl/Alt+arrows) are not taken while an editable has focus (`window.rs is_typing`) |
| Waveform or lyrics arrive before the player's track change | Kept and applied when the snapshot names that track (playbar `last_waveform`, now-playing `early`) |
| Duplicating a theme under a name that exists | A free name is chosen (`my-theme-2`); nothing is overwritten |
| Exclusive mode: the sound server will not release the card | Fallback to the default output with a toast; no session bus → open the card anyway |
| Exclusive mode reopening the same card (settings change) | The existing reservation is reused, never requested from ourselves |
| Damaged audio files (empty, random bytes, truncated) | Listed with a file-name title, grouped by folder, never modified (`library/tests/formats.rs`) |
| VBR MP3 without a Xing header | `library/duration.rs` counts the frames; a Xing/VBRI header is trusted only if its byte count/bitrate agrees with the file, and LAME delay/padding is subtracted. Tracks store `duration_source`; rows without it are re-read once |
| Dragged tracks dropped on something that takes text | The payload has a prefix and only allows COPY; playlist folders (MOVE) refuse it |
| Stop after this track, then the user skips | The flag belonged to the old entry and no longer applies |
| Hostile online lyrics responses | Timeouts, typed errors, no HTML rendering (plain text only) |
| Waveform cache from before the RMS change | `MWF1` files fail to parse and the cache key has `rms2`, so they are regenerated; bars are scaled per track by the 95th percentile and a 20 dB window |
| Settings change while a track plays | The engine restarts the pipeline with the `restarting` flag so the new `StreamStart` is not treated as a track change; the queued next track is put back |
| Backdrop click on a dialog | A capture-phase click on the window closes the visible dialog only if both press and release were outside it |
| Spectrum colors "classic" | Only the spectrum's own colors change; the seek bar keeps the theme's waveform colors |
| Saved album corrections / lyrics overrides | Corrections are ignored. Lyrics overrides still load read-only until L.4 |
| A profile name in a library does not exist | The `default` profile is used and `Config::unknown_profiles` reports it (shown on the Libraries page) |
| The same album in two libraries with different profiles | Two albums: non-default profiles salt the group key (`GroupingOptions::key_salt`), so ids never collide |
| Editing a field with mixed values | The box is empty with a "‹N different values›" placeholder and nothing is staged until the user types (ui/tagedit.rs) |
| Verifier or tag save blocks scanning or playback | Own threads at idle I/O priority; the verifier waits while a scan runs (`verification.pause_during_scan`) and sleeps `delay_between_files_ms` between files (service/verify.rs) |
| A file's audio is replaced by another program | The first check stores a payload digest as the baseline; a later mismatch is `AudioChangedSinceBaseline` until the user accepts it (service/verify.rs) |
| Untagged tracks in a mixed or "singles" folder were one fake album | They become singles; the album gets an explanatory issue (grouping.rs, regroup.rs). Defaults in `[library]` |
| Saved files look unchanged to the scanner (`preserve_mtime`) | The tag editor asks the library to re-read them with `RescanPaths` (forced) |
| Tag save corrupts audio or loses tags | Temp copy beside the file; commit only if the re-read tags equal `apply(latest, ops)` and the audio payload is byte-identical; re-checked after the commit (`melatonin-tagedit/src/save.rs`, failure-injection tests) |
| Tags damaged so that only lenient parsing works | Read leniently; `FileTags::preservation_warning` tells the user what a save will drop (formats/mod.rs) |
| MP4 tags stored per track (`trak.udta`, GStreamer mp4mux) | lofty would duplicate them on save → file is read-only with a reason (formats/mp4.rs) |
| ID3v2.3 file upgraded to v2.4 on save | The version is taken before ops are applied and passed to `use_id3v23` (formats/mod.rs) |
| Hard-linked, read-only, other-owner or outside-library file | `replace_verified` refuses; the batch reports it and continues (fs_safety.rs) |
| Audio or file changed between opening the editor and Save, or during the save | Payload baseline compared at step 3; size+mtime re-checked before the rename (save.rs, fs_safety.rs) |
| External cover file changed since the editor showed it | Replace/remove compare its SHA-256 first; removal goes to the Trash (save.rs) |
| Album tracks disagree on year or genre | Not an issue: the year and genre belong to each track. The album's year is the latest of its tracks (grouping.rs, issues.rs) |
| One tag value holds several names ("A; B") | Split on the profile's `split_separators` (default `;`) when read. Changing them re-reads the folders that use that profile (`split_rules_applied`, library.rs) |
| Several artists saved to a file | Written as the profile says for the file type: separate values, one joined value, or joined plus a Picard `ARTISTS` list. ID3v2.3 cannot hold separate values, so it joins or (profile `id3v23 = "upgrade"`) becomes v2.4 (edit_session.rs, formats/id3.rs) |
| Profile sets only some keys | The rest are defaults. The profile editor writes the whole table (profile.rs) |
| Gapless change between files of different bit depth | Outside bit-perfect mode the filter bin converts to F32LE before the sink, so the sink sees one format (engine.rs; test `gapless_between_bit_depths_keeps_one_output_format`). The reported noise could not be reproduced with generated files |
| Profile edited in Settings that config.toml also defines | The override table is marked `replace = true` and replaces config.toml's table instead of merging, so removed fields stay removed. A deleted one is marked `deleted = true` (config.rs) |
| Library offline while the split separators change | Its folders keep the old rules in `split_rules_applied` and are read again when it is back (`SplitRules::applied_after_scan`) |
| File already has an ARTISTS list (Picard) | Saving artists updates it under every style, and removes it for one artist or none (edit_session.rs) |
| `pipewiresink` stutters (xruns) each time a stream starts, on a USB DAC | Shared outputs use `pulsesink` through `pipewire-pulse` when a Pulse server is reachable; `pipewiresink` is the fallback (engine.rs `build_sink`/`default_sink`, devices.rs `pulse_device_name`, tested) |
| Pause/stop/seek/manual start cuts audio mid-waveform → pop | `fade.rs`: a 15 ms raised-cosine fade (`playback.fade_ms`) on the audio sink's input; pause waits until the silence is audible, then seeks back to it so nothing is skipped. Gapless and bit-perfect are never faded (engine.rs `fade_out_and_wait`, tests/gapless.rs) |
| `playbin` position = furthest sink, i.e. the spectrum appsink, ~1 s ahead of the output | `Engine::position_ms` asks the audio sink first (engine.rs `sink_position_ns`, regression test in tests/gapless.rs) |
| Fade-in armed before a flush fades the old stream's last buffers back up (a blip) | `Fade::fade_in_after_flush`: silent until the next segment event at the sink, then ramp (fade.rs, tests/gapless.rs checks sound returns after resume, seek, restart) |
| Pause seeks back to the fade's silence point → running time restarts, the spectrum tap would drop its history | `SpectrumTap::continue_after` keeps it and continues the timeline; the analysis queue holds 2 s (more than playsink's ~1 s) so nothing queued for after the resume is dropped while the appsink is blocked in preroll; `audible_running_time` comes from the sink's position (tap.rs, engine.rs, tests) |
| Old spectrum keys (`gaps`, `gap_px`, `spacing_px`, `bar_width_px`, `align`) in a settings file | `config_migrate::migrate_bar_width` turns them into `spectrum.bar_width_percent` (no gap → 100, else 80) and drops them; the Advanced page lists what was changed |
| Bars at fractional pixel positions leave hairline gaps with antialiasing off | `Layout::slot_edges` / `bar_edges` snap every edge to whole pixels; at 100 % each bar ends where the next starts (`full_width_bars_touch_with_no_gap_anywhere`) |
| Spectrum settings window closed with Cancel after a live preview | Every change is written at once (preview); Cancel writes the values from when the window opened back (`spectrum_settings::restore`) |
| `spectrum.colors = "custom"` with fewer than two gradient stops | The theme's gradient is used (`theme::spectrum_colors`) |
| Long title/artist change the panel's height between songs | Both labels always take two lines (`nowplaying::two_lines`), so the lyrics below stay put |
| "Show lyrics" in the panel menu and the settings switch | Same key, `lyrics.enabled`; with lyrics off the lyrics header and list are hidden |
| "Save lyrics…" target is a music or image file | `AppFs::write_user_chosen_lyrics` writes only `.lrc` / `.txt`, only absolute paths without `..`, never through or over a symlink |
| Drop on the lower half of a track row in the tag editor | `DiscLayout::move_after`; the upper half uses `move_before`; a line (`mel-drop-above/below`) shows which |
| ID3v2.3 file in the tag editor | A banner warns (`edit_session::is_id3v23`). Saving as 2.4 is the profile's `id3v23 = "upgrade"`; a per-file selector and downgrading 2.4 → 2.3 are not built |
| Window got ~10 px smaller on every launch | The saved size is `default_size()` (the size asked for), not `width()/height()` (which leave out the decorations) |
| Page wider than the space between the panels | The pages sit in a holder (`ScrolledWindow`, horizontal "External") so the extra is cut on the right, never on the left (titles read "ueue"); the content stack is not homogeneous |
| Album page narrower than cover + title | The header stacks the information under the cover below 680 px (`album_detail::STACK_BELOW_PX`). The switch runs after the allocation (idle), not inside it: a box re-oriented during allocation kept its old height and left a cover-high gap |
| "i" without its dot in small text ("Amanatı") | Not a renderer or hinting bug: Cantarell's dot is one pixel at 12–13 px and disappears in dim secondary text. The themes ask for Inter, then Adwaita Sans (GNOME's Inter, usually installed), and only then Cantarell |
| Queue header narrower than title + actions | `adw::WrapBox`: "Stop after this track" / "Clear queue" wrap onto a second line instead of being cut |
| Cover viewer while it fades out (opacity 0 cannot be clicked) | The backdrop animates its background colour, not opacity; a second viewer is refused while one is open |
| Album/playlist card clicks | `interface.single_click_opens` (read at each click): one click opens; otherwise one click selects and a click on the selected card (or a double-click) opens. A double-click in one-click mode opens once (`Nav::push` ignores the route already shown) |
| Sidebar width saved by older versions | The sidebar is a fixed icon rail (`layout::RAIL_WIDTH`, names in tooltips); the old `sidebar_width` in the saved layout is ignored |
| Volume slider and the spectrum | The spectrum shows the music before the volume: on the PipeWire path the mixer writes the tap's copy with the pause/resume fade but without the volume (`Mixer::render_tapped`); on the GStreamer fallback the tap's tee sits in `audio-filter`, before playbin's volume |
| Spectrum bars on wide windows | `spectrum.density = "auto"` doubles the bars (two per note, a quarter semitone below and above it) once one per note would be wider than `spectrum::DOUBLE_ABOVE_PX` (12 px); the analyzer is rebuilt when the width needs another band count. Key columns, C lines, note names and hover octave lines go per note (`Layout::note_of`, `starts_note`, `note_edges`) |
| Seek bar width as the window changes | Like Spotify: the center column is 40% of the playbar, at most 722 px, centered (`playbar_columns`). It is an `adw::Clamp`'s maximum, set after layout from an invisible probe's width: a size *request* is also a minimum, and the window could then no longer be made narrower |
| Volume slider and seek bar before anything plays | The player announces its snapshot and queue once at launch (`Player::announce`); a restored track that is not loaded gets its library length and its waveform prepared there |
| Dropdown/combo row choice | Combo rows write the choice into the subtitle themselves; the popup check mark follows the owner's `selected` (the list item's own flag is never set there) |
| Equal search hits for tracks | Ordered by album, disc, track number, title before indexing, so ties come in album order |
| Track that cannot be played | Toast in plain language: "Cannot play “name”: missing decoder / moved or deleted / no permission / damaged or unsupported" |
