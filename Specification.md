# Melatonin — Project Specification

*Consolidated specification, December 2026. Supersedes the earlier draft and its list of outstanding decisions.*

## 1. Project overview

Melatonin is a Linux desktop music player that offers a polished, modern, Spotify-inspired library experience without the complexity, unnecessary features, or service dependency of a streaming platform. It works with the user's existing local music collection.

It combines:

- Spotify's album, playlist, and playback presentation.
- Tauon Music Box's audio features, now-playing panel, and visualizations.
- Lollypop's navigation and library-browsing experience.
- Useful features from Strawberry where appropriate.

### Core principles

1. The user's original music files are never modified.
2. Playlists are accessible as ordinary files.
3. The application is modular and maintainable.
4. The interface is simple by default but customizable.
5. Library scanning and background work never interrupt playback.
6. Configuration is human-readable and easy to manage.
7. Unnecessary features that complicate the interface are avoided.

### License

The target license is GPLv3. Before committing, the implementation AI must verify the license of ddb\_musical\_spectrum. If it is GPLv2-only, Melatonin uses GPLv2-or-later instead. All other dependencies must be compatible with the chosen license.

## 2. Reference projects and research

The implementation AI must study these projects before making major architectural decisions.

- **Tauon Music Box** (https://github.com/Taiko2k/Tauon): audio playback architecture, lyrics integration and providers, output-device handling, album and playlist presentation, now-playing interface, visualizations, and other adaptable features.
- **Lollypop** (https://gitlab.gnome.org/World/lollypop): library navigation, album browsing, playlist presentation, and interface organization.
- **Strawberry**: study its feature set and identify useful functionality that fits Melatonin.
- **DeaDBeeF Musical Spectrum**: the original (https://github.com/cboxdoerfer/ddb\_musical\_spectrum) is the primary reference. Incorporate useful UI improvements and audio-source modifications from the fork (https://github.com/opossalite/musical\_spectrum).

### Research requirements

Do not rely on screenshots or feature descriptions. Inspect the source and document:

- Which features or components can be reused.
- Which should be reproduced independently.
- Which dependencies are worth adopting.
- Licensing and compatibility considerations.
- Important architectural differences between the reference projects.

Do not copy large sections of code without evaluating their suitability.

## 3. User interface and layout

The primary interface is a three-panel layout.

- **Left panel, navigation:** Albums, Playlists, Queue.
- **Middle panel, main content:** the selected library view, album and playlist details, and playlist folders and their contents.
- **Right panel, now playing:** current track artwork, track information, lyrics.
- **Bottom panel, persistent playback controls:** playback controls, seekbar, volume, output device selection, shuffle and repeat.
- **Above the bottom panel:** the persistent musical spectrum.
- **Top panel:** back and forward navigation, global search, settings.

### Resizing and visibility

- All three main panels are independently resizable.
- The right now-playing panel and the left navigation panel are hideable.
- Panel dimensions and visibility persist between sessions.
- The interface adapts sensibly to different window sizes.

### General design

Inspired by Spotify without directly copying it. Favor dark themes, clear visual hierarchy, attractive artwork presentation, consistent spacing, smooth transitions, and minimal unnecessary controls.

## 4. Navigation and library views

The left panel has three sections: Albums, Playlists, and Queue. Selecting one changes the middle panel.

The application supports navigating into albums, playlists, and nested playlist folders, with back and forward navigation. There are no artist pages or artist images.

## 5. Album library

Albums are generated automatically from the user's files and metadata.

### Library scanning

- Users can configure multiple music-library roots.
- Scanning runs in the background and is incremental.
- Configured directories are monitored for filesystem changes.
- A manual rescan option is provided.
- Scanning never interrupts playback.
- If a root becomes unavailable (for example, a disconnected drive), its entries are kept and marked unavailable, and are restored when the root returns. Removable drives are recognized when reconnected where the desktop environment allows.
- Directory exclusions are supported, with sensible defaults such as `lost+found`, hidden directories, and playlist folders.
- Mounted network directories (NFS, SMB, and so on) work as ordinary directories. No dedicated streaming subsystem is needed.

### Album grouping

The primary rule is album title AND matching list of album artists. Albums are never grouped solely by title.

- Support multiple album artists and multi-valued metadata fields.
- Account for tracks released as singles before appearing on an album.
- Do not split albums because of incidental metadata differences.
- Different editions (original, deluxe, remastered) appear separately when metadata distinguishes them.
- When metadata is insufficient, fall back to folder hierarchy.
- Compilations group by the shared album artist (for example, "Various Artists") and display the individual track artists.
- MusicBrainz IDs and similar identifiers may be used when present to help distinguish releases, but no external service is required.
- **No manual corrections:** albums come from the tags and folders only (a manual split/merge feature was removed; editing tags is planned for a later phase).

The implementation AI designs and documents deterministic rules for edition identification and for precedence when folder hierarchy and metadata disagree.

### Album organization and sorting

- Tracks are grouped by disc number. Show album title, album artist names, and year.
- The Albums tab initially shows all albums.
- Sort by album name, album artist(s), or year, each ascending or descending.
- There is no "recently played" or "date added" sorting, and no database fields exist only to support them.

### Album detail view

A Spotify-inspired presentation with artwork, title, album artist(s), release year, and the track listing grouped by disc. It does not include an album search button, an album column, or an album-renaming feature.

The user can open an album's directory in their file manager. Original files stay untouched.

## 6. Artwork management

Artwork for albums and for the currently playing track is resolved independently.

### Album artwork precedence

1. An application-owned artwork override, if the user set one.
2. `cover.jpg` or `cover.png` in the album directory.
3. Embedded artwork in the album's tracks.
4. Generic placeholder.

Support multiple common image formats. If both `cover.jpg` and `cover.png` exist, the implementation AI defines and documents a deterministic precedence rule.

### Now-playing artwork precedence

1. Embedded artwork of the currently playing track.
2. Album artwork.
3. Generic placeholder.

The now-playing artwork may therefore differ from the album's artwork.

Clicking the artwork in the bottom panel opens an enlarged view in the center of the screen. Original artwork files are never modified. Manual artwork replacement is stored as an application-owned override.

## 7. Playlist library

Playlists are managed manually by the user. Nothing is generated from listening history, genres, or other criteria.

### Storage

- Playlists are real M3U8 files. The default managed directory is `~/.local/share/melatonin/playlists/`, and the user may configure another. By default it lies outside the music library.
- Import and export of other formats (M3U, PLS) is supported where practical.
- Paths in playlists are relative to the playlist file's location where possible, with absolute paths as a fallback.
- A track missing from disk stays in the playlist, visibly marked unavailable, until the user removes it.
- Melatonin-specific M3U8 directives are kept to a minimum and added only when necessary.

### Hierarchy

The directory structure defines the hierarchy. Each M3U8 file is a playlist, and each subdirectory is a playlist folder. Nested folders are supported.

```
playlists/
├── Favorites.m3u8
├── Driving.m3u8
├── Electronic/
│   ├── Workout.m3u8
│   └── Chill.m3u8
└── Rock/
    ├── Classic Rock.m3u8
    └── Progressive.m3u8
```

### Discovery

- Multiple playlist roots are supported: the managed directory plus any external directories the user configures.
- When scanning a music-library root, automatically look for directories named `playlist`, `playlists`, `Playlist`, or `Playlists`.
- Directory hierarchy is preserved when presenting nested playlists.
- All configured playlist directories are monitored recursively for new, deleted, renamed, moved, and modified playlists and folders, and the interface updates automatically.
- Malformed or unsupported playlists are handled gracefully, without crashing or disturbing other playlists.

### External playlists and overrides

External playlists found inside the music library are read-only at the filesystem level. Melatonin never modifies the original file automatically. To make external playlists as smooth to use as managed ones, the application keeps an internal override.

Overrides:

- Are real M3U8 files stored in `~/.local/share/melatonin/playlist-overrides/`, separate from the original.
- Persist between sessions and support all normal editing operations.
- Keep a reference to the original playlist.
- Can be copied back to the original file explicitly, or saved as a new managed playlist.
- Can be discarded to return to the original.

The interface shows when an external playlist has unapplied changes, without emphasizing its external or read-only status.

If the original changes externally while an override exists, Melatonin detects the change, does not silently overwrite the override or discard the external change, and provides a way to reconcile the conflict.

### Presentation

- The Playlists tab shows all playlists from all roots together. Managed and external playlists are not visually distinguished at first glance, and playlists with identical names are never silently merged or overwritten.
- Each playlist shows its name and generated artwork built from its first four tracks in custom order, presented like Spotify's playlist artwork. Artwork updates automatically when the custom order changes. The user may also set an application-owned artwork override.
- Folders show a folder icon and are clearly distinct from playlists. Clicking one opens its contents in the same view, with a back button at the top left of the middle panel.
- The user can open the playlist's file location in the file manager. The location depends on current backing storage: the managed file, the original external file (no override), or the override file (when an override exists). The reference to the original is always preserved.

### Playlist detail view

Large artwork, a large editable name, a play/pause control, a shuffle toggle, a search button, and the track listing.

- Sort by custom order, title, or artist, each ascending or descending.
- **Sorting never overwrites the custom order.** Switching back to Custom restores the original arrangement.
- Track rows show index, artwork, title, artists, album, and duration, in a Spotify-inspired layout.

### Playlist editing

Supported: drag-and-drop rearrangement, adding and removing tracks, renaming playlists, creating folders, moving playlists between folders, and nested folders. Managed playlists write changes directly to their M3U8 files. External playlists write changes to their overrides.

## 8. Queue and playback context

The queue is independent of playlists, persistent, and reachable from the Queue tab.

### Presentation

The queue resembles the playlist listing: index, artwork, title, artists, **source** (instead of album), and duration. The queue supports drag-and-drop reordering and removal of individual entries.

### Source tracking

Every queued track keeps its origin context: an album or a playlist. A track queued from search results uses the album it belongs to as its source. Where a track can be queued by different routes, each queue entry keeps the appropriate source.

Clicking the current track's title or artist names in the bottom panel navigates to the source it was queued from, regardless of what else is in the queue.

### Queue semantics

- **Play** (album or playlist): replaces the queue and starts playback.
- **Play a single track** (anywhere): replaces the queue with that track's album or playlist and starts at that track.
- **Play Next:** inserts immediately after the current track, without destroying the queue.
- **Add to Queue:** appends to the end, without destroying the queue. Collections can be added the same way.
- When the queue ends, playback stops.
- **Repeat modes:** off, repeat queue, repeat current track.
- **Shuffle:** applies to the queue, and the original order can be restored.
- On launch, the queue and playback position are restored, but playback does not resume automatically unless the user enables that.

## 9. Playback interface

The playback panel stays visible at the bottom of the application.

- **Left section:** artwork and the track title above the artist names. Clicking the title or artists navigates to the source context. Clicking the artwork opens the enlarged view.
- **Center section:** previous, play/pause, and next. Shuffle and repeat are not in this cluster.
- **Seekbar:** a waveform-style bar that visibly distinguishes played from unplayed portions. Clicking or dragging seeks. Waveform data is generated in the background from decoded audio and cached, never regenerated on every playback.
- **Duration:** clicking the displayed time toggles between elapsed and remaining.
- **Right section:** stop, shuffle, repeat, output device selector, and volume.
- **Output device selector:** Tauon-inspired. It lists local outputs, Bluetooth devices, USB DACs, and other outputs exposed by the chosen backend, and only advertises capabilities the backend and device actually support. The last used device is remembered, with a sensible fallback if it disappears.

## 10. Lyrics

The right now-playing panel shows lyrics beneath the artwork and track information, by default whenever lyrics are available.

### Sources and retrieval

When a song starts, check in this order:

1. Embedded lyrics in the audio file's metadata.
2. Local `.lrc` files.
3. Online providers, with results cached.

Embedded and local lyrics are preferred over online results. Genius must be supported, and the implementation AI investigates the providers Tauon uses and supports them where practical. Providers that need API keys are supported through optional user-supplied credentials, alongside providers that work without keys. Lyrics are fetched when playback starts, not prefetched in the background.

The user can refresh lyrics manually. If several online results exist, the user can pick the correct one. The user can also set an application-owned lyric override. Source files are never edited.

### Synchronized lyrics

- Prefer synchronized lyrics when available, with a switch between synchronized and unsynchronized.
- Highlight the current line as playback progresses.
- Clicking a line seeks to its timestamp.

Lyrics are cached locally, with a way to refresh cached entries. Original music files are never modified.

## 11. Musical spectrum

Implement the DeaDBeeF Musical Spectrum visualization directly above the bottom playback panel. The original implementation is the foundation, with useful interface improvements and audio-source modifications from the fork.

The spectrum reacts to the currently playing audio, integrates visually with Melatonin's themes, and avoids unnecessary dependencies and excessive resource use. The implementation AI investigates how to integrate it with the chosen audio engine without creating an inefficient or fragile audio pipeline.

## 12. Audio engine and supported formats

The implementation AI chooses the audio engine after research, and does not choose one merely because it is popular or easy to integrate.

### Requirements

- Output support: PipeWire, ALSA, Bluetooth audio, USB DACs, and other available devices. PulseAudio is not a priority but may be included for compatibility.
- **Gapless playback is mandatory.**
- ReplayGain in track and album modes, with a configurable preamp and clipping prevention.
- Optional bit-perfect playback where technically possible. Bit-perfect mode disables ReplayGain and any DSP, and this limitation is documented.
- Optional exclusive output mode where supported, with its limitations (such as blocking other applications) clearly communicated.
- Priority formats: WAV, WavPack, FLAC, MP3, M4A. Other formats are supported wherever practical through a mature, free, well-maintained decoding library.

### Deferred

Crossfade and an equalizer are out of scope for v1. The audio pipeline should not make adding either later difficult.

### Engine research

Compare options on format support, output backends, device switching, bit-perfect capability, ReplayGain, latency, performance, maintenance activity, and integration with Rust and the chosen UI framework. Document the decision and tradeoffs before implementation. Do not claim bit-perfect support or output compatibility unless the chosen implementation actually provides it.

## 13. Metadata handling

Metadata handling is flexible and preserves the user's original information.

- Support multiple values for ARTIST, ALBUMARTIST, GENRE, COMPOSER, and other relevant fields, which is especially important for FLAC and WavPack.
- Do not assume all formats share tag conventions. Preserve unknown fields and format-specific differences. Do not enforce capitalization rules, and do not discard metadata that is not currently displayed.
- Multi-valued display formatting is configurable, for example the separator between multiple artists.
- Metadata is read-only. There is no tag editing.

## 14. Global search

A global search bar in the top panel searches the library.

- Scope: track titles, artists and album artists, album titles, genres, composers, and playlist and playlist folder names. Filenames and directory names are a low-priority fallback.
- Results appear on a Spotify-style page with separate sections for Albums, Tracks, and Playlists (including folders).
- No advanced filters in v1.
- The implementation AI proposes the matching behavior (for example, case and diacritic insensitivity and ranking).
- A track queued from search results uses its original album as its source.

## 15. Desktop integration and interaction

### Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| Space | Play/pause |
| Ctrl+F | Focus search |
| Ctrl+, | Settings |
| Ctrl+Left | Previous track |
| Ctrl+Right | Next track |
| Ctrl+O | Add music directory |
| Escape | Close overlay or exit search |
| Delete | Remove the selected playlist track or queue entry |

### Integration

- MPRIS and media keys are required, including track information for desktop controls.
- Drag-and-drop between albums, playlists, and the queue is supported wherever the operation is unambiguous, and never moves or modifies original music files.

### Proposed defaults (not yet reviewed)

- Closing the window does not stop playback. A tray icon is optional where the desktop provides one, and a separate Quit action fully terminates the app.
- Track-change desktop notifications are optional.
- Accessibility baseline: keyboard navigation, screen-reader labels, sufficient contrast, and scalable interface elements.
- Single window only in v1.
- All user data is independently accessible as ordinary files, so no proprietary backup format is needed.

## 16. Themes and appearance

- Switchable themes, with dark as the default.
- Initial themes: a Spotify-inspired dark theme, a Gruvbox-inspired orange/brown dark theme, a purple dark theme, and one or two light themes.
- Themes are TOML files covering colors, typography, spacing, and basic shape properties such as corner radius. There is no graphical theme editor in v1.
- Built-in themes are not editable. Users duplicate them to get editable copies, which are saved to `~/.local/share/melatonin/themes/`. Hand-written themes live in `~/.config/melatonin/themes/`, and the GUI offers to copy a duplicate there for version control.
- **Theme changes take effect immediately.** Themes are hot-reloaded when files change and when the user switches in the GUI, with no restart.
- No colors are hardcoded. All components inherit from theme definitions.

## 17. Configuration, overrides, and storage

### Principles

All configuration is TOML, human-readable, documented, and suitable for version control and dotfile managers. The user's config directory is never written to by the program, so it can safely be read-only or symlinked.

### Locations

- `~/.config/melatonin/` belongs to the user. Melatonin only reads it and never writes there, and creates no files on first run.
  - `config.toml`
  - `themes/` for hand-written themes
- `~/.local/share/melatonin/` holds everything the program writes:
  - `overrides/`: program-managed config overrides.
  - `playlist-overrides/`: external playlist overrides (M3U8).
  - `playlists/`: managed playlists (M3U8).
  - `themes/`: themes duplicated through the GUI.
  - The SQLite database and other persistent application data.
- `~/.cache/melatonin/` holds the lyrics cache, generated artwork, and waveform cache.
- The application honors `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and `XDG_CACHE_HOME`.

### Overrides

- Override files use the same filenames and TOML keys as the main config, so they are easy to read, edit, and migrate.
- Precedence: built-in defaults, then `config.toml`, then overrides. Overrides win.
- Changes made in the settings GUI are written to overrides.
- Settings provides "Open overrides folder" and "Copy to config" (shown as a diff). `melatonin --paths` prints every location in use, and `melatonin --print-default-config` dumps a fully documented default config.
- The implementation AI documents the exact layout and migration guidance.

### Reloading

Config and theme changes apply immediately. Only backend changes such as switching the audio engine may require a restart.

### Database

SQLite is used for application data, separating library metadata and indexing, playback state, queue state, playlist-override bookkeeping, and other application metadata. Managed playlists remain real M3U8 files and do not exist only in the database. Persisted state includes the queue, playlist overrides, library database, lyrics cache, generated artwork, and relevant playback and UI state.

## 18. File safety (critical requirement)

Melatonin never modifies the user's original music files or original image files. This is a hard architectural constraint, not a UI preference.

Playback, scanning, verification and every other subsystem only read source media. The single exception is the tag editor (`docs/TAGGING_SPEC.md`, `docs/TAGGING_PLAN.md`): after the user explicitly confirms a preview and presses Save, it may change tags and artwork (embedded, and external image files such as `cover.jpg`). It writes to a temporary copy, verifies that the audio is unchanged (TAGGING_SPEC §7–8), and only then replaces the original. Audio streams are never re-encoded, and a file is replaced only after its audio payload was verified identical. Removed external images go to the desktop Trash. Music files are never deleted, moved or renamed. Application-owned data may be created, modified, and deleted as needed.

External playlists inside the music library are also read-only on disk. Changes are stored as overrides until the user explicitly copies them back. Exceptions require explicit user authorization and a separate review.

## 19. Technology and architecture

- **Platform:** Linux only for the initial release, with distro-independent implementation and packaging where practical. Keep future cross-platform support in mind without implementing it.
- **Language:** Rust preferred. The implementation AI may choose another language if research shows a compelling reason, and documents it.
- **UI framework:** GTK is acceptable, and another native framework may be chosen if it gives a better result. No Electron. Prioritize native desktop integration, responsiveness, visual polish, maintainability, and reasonable resource use.
- **Architecture:** keep subsystems separate, at minimum: UI, library scanning and indexing, metadata parsing, artwork resolution, audio engine, playback and queue management, playlist management, playlist filesystem monitoring, lyrics providers and caching, configuration and themes, and persistent storage. The UI is not tightly coupled to the audio engine or filesystem. Platform-independent logic is built as reusable components.
- **Background work:** scanning, metadata parsing, and artwork processing run in the background. The UI stays responsive and playback is never interrupted by library operations.

## 20. Development process

The implementation AI does not generate the application in one pass. It follows these phases.

1. **Research and planning:** inspect the reference projects, compare audio engines, Rust UI frameworks, metadata and decoding libraries, filesystem monitoring approaches, and playlist format compatibility. Establish the architecture, document dependencies and tradeoffs, and produce an implementation plan for review.
2. **Core architecture:** project structure, configuration loading, SQLite database, logging and error handling, core data models, and modular subsystem interfaces.
3. **Library management:** directory configuration, background scanning, metadata extraction, album grouping, artwork resolution, filesystem monitoring, incremental updates. Verify that original files are never modified.
4. **Playlist management:** M3U8 parsing and writing, managed directories, nested folders, external discovery, playlist monitoring, overrides, conflict handling, import and export, playlist artwork.
5. **Audio and playback:** engine integration, output selection, playback controls, persistent queue, source tracking, ReplayGain, waveform seekbar, spectrum integration, MPRIS.
6. **User interface:** three-panel layout, navigation, album, playlist, and queue views, now-playing panel, lyrics, artwork enlargement, themes, resizable and hideable panels.
7. **Integration and polish:** global search, keyboard shortcuts, settings interface, configuration overrides, error handling, performance, packaging and installation instructions.
8. **Testing:** audio formats, output backends, device switching, ReplayGain, album grouping edge cases (multiple album artists, multiple discs, editions, compilations), nested playlists, external playlist modifications and override conflicts, queue persistence, filesystem changes (including unavailable drives), missing or malformed metadata, missing artwork, lyrics retrieval and synchronization, and configuration loading and overrides. Include automated tests for core logic and regression tests for the filesystem-safety guarantees.

## 21. Non-goals

Unless later requested, do not implement:

- Artist pages or artist images.
- Ratings or liked songs.
- Automatic playlists.
- "Recently played" or "date added" sorting.
- Streaming-service integration.
- Music-file tag editing, deletion, moving, or renaming.
- A graphical theme editor.
- Crossfade or an equalizer (deferred past v1).
- Social features.
- Electron-based UI.

The application is primarily a local music player and library manager.

## 22. Decisions delegated to the implementation AI

- Audio engine selection, and the actual limits of bit-perfect playback and output-device support.
- Deterministic edition-identification rules, and precedence when folder hierarchy and metadata disagree.
- Whether custom M3U8 directives are needed.
- Search matching and ranking behavior.
- Responsive behavior for narrow windows, and which additional panels or controls are hideable.
- Shortcuts beyond the table above.
- The deterministic precedence between `cover.jpg` and `cover.png`.

## 23. Acceptance criteria

The application is complete when all of these hold:

1. A user can scan a local music library and browse automatically grouped albums.
2. Album grouping accounts for title, album artists, and and distinguishable editions.
3. The user can create, edit, sort, and organize playlists.
4. Playlists are real M3U8 files in a Melatonin-managed location.
5. Nested playlist folders work.
6. External playlists are discovered and displayed alongside managed ones.
7. External playlists stay read-only on disk while supporting overrides stored as M3U8.
8. External playlist changes are monitored and conflicts are handled safely.
9. Playlist custom order survives temporary sorting.
10. Queue entries retain their source context, and queued tracks never destroy the existing queue.
11. Album and playlist playback behave consistently, and playing any track replaces the queue.
12. Playback supports the required formats and available output devices, and is gapless.
13. Lyrics can be retrieved, cached, displayed, and synchronized.
14. Artwork resolution follows the independent album and track precedence rules.
15. The musical spectrum responds to playback.
16. The UI is resizable, hideable, and persistent across sessions.
17. Themes and configuration are human-readable TOML, theme changes apply immediately, and the program never writes to `~/.config/melatonin/`.
18. MPRIS and media keys work.
19. The application remains responsive during background work.
20. Original music and artwork files are never modified.
21. The project has documented installation, configuration, and development instructions.

---

**Final guiding principle:** build a polished, reliable local music player with a straightforward interface and a flexible underlying architecture. Prefer mature, well-maintained dependencies over reinventing infrastructure, but do not introduce unnecessary complexity merely to support hypothetical future features.
