# Reference-project research (spec §2)

Summaries from inspecting the sources (December 2026). Re-verify before copying any code.

## DeaDBeeF Musical Spectrum (cboxdoerfer/ddb_musical_spectrum)
- **License: GPL-2.0-or-later.** The LICENSE file is the GPLv2 text. The "or (at your option) any later version" grant is in the `utils.c`/`config.c` headers and `plugin.copyright` in `spectrum.c`. So it is compatible with GPLv3, and Melatonin is GPL-3.0-or-later.
- FFTW r2c, default size 8192 (512 to 32768). Hann window ×2 by default (Blackman-Harris ×2.7 optional). `mag = 10·log10(4·|X|²/N²)`, max over channels.
- One band per semitone (notes 0..125, C0 to F10), `f = pitch·2^((i − a4pos)/12)`, A4 index 57, pitch 440. Bin `round(f·N/sr)`. Band = max over bins between the midpoints to the neighbouring keys. Optional Hermite interpolation for low bands.
- dB range −60..0. Gravity with delay and accelerating fall for bars (off by default) and peaks (on, 500 ms delay). Refresh every 25 ms.
- Drawing: bars with 1 px gaps, vertical gradient of 6 colours, peaks, octave and dB grids, white/black key shading, labels, hover tooltip "Hz (note) dB".
- **Reused**: the maths, ported to Rust in `melatonin-audio/src/spectrum.rs` (not copied: rewritten). **Reproduced independently**: the GTK4 drawing. **Not adopted**: the FFTW dependency (rustfft instead).

## opossalite/musical_spectrum (the "fork")
- A standalone GTK3 app (4 commits, GPL-2.0-or-later). The new `capture.c` reads the PulseAudio/PipeWire monitor (`@DEFAULT_MONITOR@`, F32 stereo, 1024-frame reads) instead of DeaDBeeF's callback.
- UI additions: `max_height`, vertical alignment (top/center/bottom), and clearing after 3 s of silence (state derived from signal level), plus right-click menu, F11 and always-on-top.
- **Adopted**: silence timeout (`spectrum.silence_timeout_ms`) and height and alignment ideas. **Not adopted**: monitor capture. Melatonin taps its own pipeline, which is exact, sample-synchronised and does not pick up other apps' audio.

## Tauon Music Box (Taiko2k/Tauon), GPL-3.0
- Lyrics (`t_modules/t_lyrics.py`): only **lyrics.ovh** (plain, no key), **LRCLIB** (`/api/get` and `/api/v2/search` with duration ±2 s matching, synced, word-sync via an enhanced-LRC conversion) and **lrcmux** (`api.lrcmux.dev/get`, synced, honours Retry-After). No Genius in that module. Melatonin implements LRCLIB now. lrcmux and lyrics.ovh are planned. lrcmux uses Genius as one of its upstream sources, so a direct Genius scraper is deferred to a later, optional task.
- Audio: PHAzOR, a native library driven from Python via ctypes. `phazor-pw` variant for PipeWire. FFmpeg subprocess for streams and fallback. Gapless handover about 5 s before the end. ReplayGain computed in Python and passed as a multiplier. Visualiser data via `get_spectrum` from the native side. **Not reused**: architecture tied to Python and C. Ideas taken: device list with "Default" first, and remembering the device.
- Worth a later look for UI: now-playing panel layout and the lyrics panel behaviour.

## Lollypop (GNOME), GPL-3.0: navigation study (done, from a shallow clone of the source)
Read only for structure (Python + GTK3: no code reuse). Sources: `container*.py`, `view*.py`, `helper_adaptive.py`, `define.py`.
- **Views**: albums grid (`view_albums_box`), artists, genres, decades/years, suggestions, current-albums (the queue), playlists + playlists manager, smart playlists, search, lyrics, information, equalizer, one `AlbumView` per album. Views live in one `Gtk.Stack` (`container_stack.py`).
- **History** (`container_history.py`): a list of `(view, class, args, sidebar_id, selection_ids, scroll position)`. Only the last 4 views stay alive. Older entries are **offloaded** to their `(class, args, position)` and rebuilt when the user goes back, with the scroll position restored. The last 50 entries are saved to disk. **Adopted for `ui/nav.rs`**: a route is a small value (`Route`) plus saved scroll offset, widgets of older entries are dropped and rebuilt, so memory does not grow with browsing. (Lollypop pickles its history. We store routes as JSON in the DB `state` table, ignoring entries that no longer parse or point at deleted albums/playlists.)
- **Lazy loading**: album and list views populate in batches (`view_lazyloading.py`) so large libraries open instantly. Our GridView/ListView are virtualised already.
- **Album view**: header (cover, title, artists, year, play/add buttons) + disc-grouped track lists, re-populated when the scanner reports changes. Same layout as plan 7.3.
- **Cover sizes** (`define.py ArtSize`): 50 / 100 / 150 / 200 / 300 / 400, and 900 for MPRIS. Ours: 64 / 192 / 384 / 768 (MPRIS uses 384).
- **Adaptive layout** is a helper mixin that rearranges panes by width. Ours: `adw::Breakpoint`s (plan 7.10).
- Not studied: its search, smart playlists, device sync.

## Strawberry, GPL-3.0: feature survey (done; changelog/FAQ-based, see limits)
Sources read: project site, GitHub README, the `Changelog` on master (top part verbatim, the rest summarised by the reader), the wiki FAQ. Not read: wiki pages for playlists/collection/queue/gapless, the issue tracker, the forum. The complaint list below therefore comes from changelog and FAQ entries only.
- **Fits our non-goals and worth considering** (added to the plan's "Later" list, none is v1):
  - *Stop after this track* (finish an album cleanly).
  - *Undo for playlist edits* (Strawberry needed many fixes there, so people use it).
  - *Smart/dynamic playlists with a rules editor.*
  - *CUE sheet support* (needs encoding detection and seek to the track start; not planned for v1).
  - *Album/grouping shuffle modes.*
  - *Collection filter with a rating filter.*
- **Pitfalls to avoid** (each mapped to something we already do or must test):
  - Queue index drift after removing the current track (many shuffle/repeat/undo fixes in their 1.2.31): our `Queue::remove` returns a `RemoveOutcome` and has tests. Keep adding cases.
  - Missing file hanging playback, deadlock on error, buffering near the end of a track: our error streak and EOS fallback (tests exist).
  - **DAC warm-up clips the start of songs**: they added a configurable 500 ms default delay. TODO for exclusive/bit-perfect mode: a short silent lead-in or delayed start when the device was idle (added to plan 5.5).
  - **Device identification**: they moved to the volume UUID; hide exclusive mode when unsupported. Our device ids are stable node/card names; hide the exclusive toggle when no `alsa:hw` device exists (plan 8.2).
  - ALSA hw locks the device for other apps (FAQ): already documented in AUDIO.md.
  - Slow rescans (they rewrote the collection model), albums split or merged wrongly across compilations, duplicate artists from sort tags: our incremental scanner and grouping tests target exactly these. Add real-world fixtures (3.2).
  - Notifications disabled on Wayland: use `gio::Notification`, not libnotify (plan 8.4).
