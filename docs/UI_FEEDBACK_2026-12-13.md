# UI feedback and bugs, 2026-12-13: decisions and implementation plan

Second round of hands-on feedback. Opus discussed it with the user, recorded the decisions (§0), and split the work.
**Part A** is the core work Opus does itself (tag system core, exclusive output, the audio glitch hunt). **Part B** is for Sonnet.
B items marked **needs A1** or **needs A2** wait for that Part A item to land; everything else can start now.

**Screenshots** are in `screenshots/` (git-ignored; never commit them). `14.png` the original spectrum plugin's settings dialog ·
`15.png` whole window: the undotted "i" in "Amanatı", stray marks above the lyrics · `16.png` settings, Music folders · `17.png`
artist-delimiter chip list (odd highlight) · `18.png` a dropdown with cut-off text · `19.png` singles-folder chips (odd highlight) ·
`20.png` the confusing cover-sources chip list · `21.png` spectrum with no visible top edge. Open them with the Read tool.

**Rules** (`AGENTS.md`): no hardcoded colors, no blocking work on the UI thread, new config keys need a struct field, a `Default` and a
commented entry in `default_config.toml`, pure-logic fixes get a regression test, `cargo fmt` (max_width 120). Never write to
`~/.config/melatonin`. Never modify anything under `~/Nextcloud/Documents/Music/` (reading is fine). All file creation goes through `AppFs`.

**Checks after every item:** `cargo fmt`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, then run
the app isolated against a fixture library (`AGENTS.md`, "Run isolated") and look at what you changed. Say plainly in your report which
UI changes you could not look at.

The user's current overrides (`~/.local/share/melatonin/overrides/config.toml`, read only) include `[interface] spectrum_height = 160`,
`[library] roots = [".../Nextcloud/Documents/Music"]`, `exclude_hidden = false`, and in `[spectrum]`: `gaps = true`, `gap_px = 4`,
`spacing_px = 0`, `bar_width_px = 0`. Their PipeWire runs at a fixed 48 kHz (`clock.allowed-rates = [ 48000 ]`). Their output device
is the system default, a Schiit Modius USB DAC.

---

## 0. Decisions (user, 2026-12-13)

**Libraries and tag systems**
- **D1. One library = one folder** (and all its subfolders). Multi-folder libraries and per-subfolder profiles are dropped.
  "Libraries", "Profiles" and "Music folders" become **one list** in Settings → Library. Each row is a folder (clickable, so the path
  can be changed), with an "Edit tag system" button next to the remove button.
- **D2. Tag systems.** There is one **default tag system**, editable on the same page. Each library has its own tag system, stored as
  **overrides** of the default. An overridden option shows a small **"Override" tag** next to it (like Noctalia's settings: a label, not a
  colored highlight), with a way to reset it to the default. Changing a tag system **never changes files**: it only changes how Melatonin
  reads and displays the library, which album warnings appear, and what the tag editor offers.
- **D3. Sections:** Artists · Track and disc numbers · Albums · Album covers · Tag editor fields · Tag names (MP3 and M4A) ·
  Import/Export. Everything in today's `Profile` that is not listed in §A1 is dropped.
- **D4. Filetype exceptions** exist only for **Artists, Track and disc numbers, Album covers**. Below each of those sections:
  "Add a filetype exception" (pick one or more file types, then that section's settings for them). Exceptions can be added, edited and
  removed. Albums and editor fields have no exceptions: a folder mixing FLAC and MP3 must not be grouped two ways.
- **D5. Duplicates.** Wherever a tag may appear only once (album-defining tags, editor fields, number tags, tag-name mappings), a
  duplicate does not block editing. Melatonin shows an alert ("<TAG> is used twice; these options use the default settings until this is
  fixed") and the affected options fall back to the default tag system's values (to the built-in defaults if the default system itself
  has the duplicate).
- **D6. Tag names.** The user writes tags by readable, Vorbis-style names (`ALBUMARTIST`, `TRACKNUMBER`). A **Tag names** section maps each
  name to its MP3 (ID3v2) frame and M4A atom (and APE key for WavPack). Sensible defaults are built in, the user can override them, and the UI
  helps: a searchable list of known ID3 frames and MP4 atoms with descriptions, plus "custom" (which builds `TXXX:<NAME>` or
  `----:com.apple.iTunes:<NAME>`). Names without a mapping use the custom form automatically.
- **D7. Artists: the delimiter is for reading and display only.** "Store several artists in one tag entry" plus its delimiter tells Melatonin
  how to **split** Artist and Album Artist when **reading**. It never affects saving: the tag editor writes exactly what the user enters. In
  one-entry mode, a file with several Artist entries displays only the first entry. The editor shows a non-blocking note when the user enters
  several entries in a one-entry library ("This library stores several artists in one tag value; Melatonin will only show the first entry"),
  and a different delimiter in a value is allowed without comment. Only Artist and Album Artist are affected (genre and composer are not
  displayed). The old write-side settings (`multi_value`: per-format styles, `joined_with`, the Picard `ARTISTS` list style, the
  ID3v2.3 policy) are **removed**.
- **D8. Numbering:** "separate index and total tags" (`TRACKNUMBER` + `TRACKTOTAL`) or "one combined tag" (`TRACKNUMBER=3/12`, format
  editable). This **replaces** today's `{disc}-{track}` combined layout. A **missing total is a warning**. Say in the UI that the layout does
  not apply to MP3 and M4A: their tag formats always store number and total together (`TRCK`/`TPOS`, `trkn`/`disk`).
- **D9. Albums from folders:**
  - **Singles:** files directly in the library folder, plus folders whose name matches a "singles folders" list (default `single`, `singles`,
    case ignored). The UI says both.
  - **Disc folders** (`CD1`, `Disc 2`, `disk-3 bonus`) merge into their parent folder as one album. `grouping.rs` already detects these
    names (its module header, rule 1); reuse that.
  - Every other folder holding audio is one album named after the folder.
  - *Open:* the user does not use this layout. If they later want the disc-folder names configurable, add a list like the singles one.
- **D10. Albums from tags:** "Tracks with these values for the Album tag are singles: [list]". An **empty Album tag is always a single**.
  With "Base singles on another tag" on (one tag, e.g. `RELEASETYPE`), the list holds that tag's values and an empty value in that tag
  does **not** make a single (otherwise every track without `RELEASETYPE` would be one); an empty Album tag still does. The user is
  retagging their singles to Album = "Single", so the default list is `["Single"]` (compare case-insensitively).
- **D11. Editor fields:** an ordered list of tags (each entry can be changed to another tag; no duplicates). Display names come from the
  Tag names section.
- **D12. Import/Export** = copy settings **between libraries inside the app** ("Import tagging settings from another library…" /
  "Export … to another library…"), with one checkbox per section. No files.

**Interface and playback**
- **D13. Right-panel menu:** the right-panel toggle in the header bar becomes a menu button. The menu has the panel's display options
  (cover, title, tech info, **lyrics**) and "Hide panel" (what the toggle does today). The ⋮ menu in the lyrics header goes away.
- **D14. Lyrics download:** synced lyrics save as `<audio file stem>.lrc`. Plain lyrics save as `.txt` by default; a Lyrics setting
  allows `.lrc` without timestamps instead. Saving uses the save dialog, which opens in the song's folder and asks before overwriting.
- **D15. Spectrum settings window** modeled on the original's dialog (`14.png`), with a "Use Melatonin theme colors" option over the custom
  colors. Keep the **dB labels (left/right)** as options. Drop max height, vertical align and width. Gaps, spacing and the pixel bar width
  become one **bar width %** (1–100). The right-click menu becomes just "Spectrum settings…".
- **D16. Exclusive output replaces bit-perfect.** The Output group gets an **Exclusive output** selector: "Off" first, then every
  hardware output that supports it. Choosing one greys out the normal **Output device** selector (which is also added to Settings, today it
  is only in the playbar popover). Back to "Off", the normal selector works again. The bit-perfect toggle is removed.
- **D17. Config renames** are migrated automatically in the overrides file. Unknown keys no longer stop the config from loading; they are
  listed as warnings in Advanced.
- **D18.** "Keep playing when the window is closed" is removed for now (closing quits). When the tray applet (L.3) exists, re-adding it will
  force the applet on, but the applet can be enabled on its own.

---

## Part A: Opus

### A1. Tag system core (blocks B8, B11 and part of B9)
New module `melatonin-core/src/tagsystem.rs`, replacing `profile.rs` (port what callers need, then delete `Profile`). Shape:

```rust
pub struct TagSystem {                    // fully resolved, every field set
    pub artists: ArtistsSection,          // storage: OneEntry{tag_delimiter} | SeparateEntries; display_delimiter; exceptions
    pub numbering: NumberingSection,      // layout Separate{index_tag,total_tag per track/disc} | Combined{tag per track/disc, format};
                                          // track_digits, disc_digits, restart_each_disc; exceptions
    pub albums: AlbumsSection,            // Tags{album_tags, separate_directories, single_values, single_tag: Option<String>}
                                          // | Folders{singles_folders}
    pub covers: CoversSection,            // album_sources: Vec<CoverSource>, track_covers: bool, track_sources; exceptions
    pub editor_fields: Vec<String>,
    pub tag_names: Vec<TagName>,          // name -> id3v2 / mp4 / ape
}
pub enum CoverSource { Tag(PictureKind /* Front, Back, Any */), File(String /* glob, e.g. "cover.*" */) }
pub struct Exception<T> { pub formats: Vec<AudioFormat>, pub settings: T }
pub struct TagSystemOverrides { /* same tree, every leaf Option<_>: None = inherit */ }
```

- **Config:** `[tag_system]` is the default (sparse over the built-in defaults). `[[libraries]]` entries are `{ path, tag_system = { … sparse } }`.
  Granularity of an override: each scalar option on its own; each list as a whole; each section's exception list as a whole;
  each tag-name row on its own.
- **API for the UI:** `Config::tag_system_for(path) -> Arc<TagSystem>` (cached per library), `resolve(default, overrides)`,
  `is_overridden(lib, OptionPath)`, `validate(&TagSystem) -> Vec<Problem>` (duplicates, D5) plus the effective system with fallbacks applied,
  `TagSystem::for_format(AudioFormat)` (applies exceptions), and writer helpers that set or clear one option for the default or for one
  library, plus `copy_sections(from, to, &[Section])` (D12).
- **Migration** (one-time, overrides file only): `library.roots` + old `[[libraries]]` become one library per folder; the profile in use is
  converted (split separator → tag delimiter, signature → album tags, numbering, artwork sources); `interface.artist_separator` → default
  `artists.display_delimiter`; `library.artist_split_separators` → default delimiter. Old keys in a user's own `~/.config` file are still
  read (it must not be rewritten) and are listed in Advanced as "renamed".
- **Wiring:** scanner (artist splitting per library), `grouping.rs` (tags vs folders, singles D9/D10, `separate_directories` = the
  existing collision split), artwork lookup (cover sources, track covers), `issues.rs` (new album warnings listed in B11), the tag editor and
  `edit_session`/`numbering` (number tags and format, editor fields, tag names). Re-read rules from 1.6 step 5 of the 12-12 doc still hold:
  an Artists change forces a tag re-read of that library; an Albums change only regroups; the rest affects only the editor and warnings.

### A2. Exclusive output (blocks B10)
- Config: `playback.exclusive_device = ""` (empty = off; else an `alsa:hw:<card>` id). `bit_perfect` and `exclusive` are migrated
  (`exclusive = true` with an `alsa:hw:` device → that id; otherwise off) and removed.
- Engine: exclusive means `alsasink` on the hw device, reservation through `org.freedesktop.ReserveDevice1`, `native-audio` (no
  conversion), no soft volume, no ReplayGain. Today, exclusive with the default device silently does nothing (`engine.rs:568`, a log line):
  that path goes away because exclusive is now always a specific device.
- At a gapless boundary where the format or rate changes in exclusive mode, restart the output cleanly instead of renegotiating mid-stream.
- `Command`/`Event` for the list of exclusive-capable devices, for the settings selector.

### A3. Glitch at the start of every song ✅ cause found and fixed (2026-12-13)
**Result of the test session:** plain `gst-play-1.0` with `pipewiresink` stutters at start; with `pulsesink` it does not. Melatonin
with `MELATONIN_AUDIO_SINK=pulsesink` is clean. `pw-top` ERR: 0 with pulsesink, 3 and 9 per start with pipewiresink. Pause/resume
did not glitch in plain GStreamer. **Fix:** the default output and PipeWire devices (`pw:<node.name>`) now use `pulsesink` (through
`pipewire-pulse`, `device` = node name) whenever a Pulse server is reachable (`devices::pulse_server_available`); `pipewiresink` is
the fallback. Exclusive (ALSA hw) is unchanged. Waiting for the user to confirm in daily use, including pause/resume and the
one-ear issue below.

**Follow-up (same day): pops on pause, stop and manual starts** of songs with sound right at the start (none on songs starting in
silence): the audio was cut mid-waveform. Fixed with a 15 ms fade (`fade.rs`, `playback.fade_ms`, 0 = off) on the audio sink's
input. Pause waits until the faded silence is audible (~ the sink's buffer), then seeks back to it, so resume skips nothing. Found while
testing it: `playbin`'s position came from the spectrum appsink, about 1 s **ahead** of the output, so synced lyrics, the seek bar and
MPRIS were early. `Engine::position_ms` now asks the audio sink. Ask the user whether lyrics now line up (they may have been early by up to 1 s).

**Second follow-up:** a few pops remained. The fade-in was armed before the flush, so the old stream's last buffers were faded back
up (a blip of old audio): now `Fade::fade_in_after_flush` keeps the output silent until the new stream's segment event reaches the sink.

**Spectrum timing restored to the pre-fade behavior (user's choice).** A spectrum "silence from the fade point" marker and a partial-window
change in `SpectrumAnalyzer::process` were tried and **reverted**. What actually fixes pause/resume: (1) the tap keeps its history across
the pause's seek-back (`SpectrumTap::continue_after`), so paused bars hold the pause moment and resume continues; (2) the analysis queue
holds 2 s instead of 300 ms: while paused the appsink blocks in preroll, and the short leaky queue dropped the audio queued for after the
resume (the spectrum went blank ~0.8 s after every resume, an older bug the seek-back made constant); (3) `audible_running_time` comes from
the output's position (identical during playback, measured; correct while paused, when the pipeline's running time is stale).

**User verdict (end of 2026-12-13):** start-of-song glitches are gone since the switch to pulsesink. Synced lyrics are in time. Pops are
much rarer but still happen occasionally; the user can live with them for now. **Next implementation day (open):**
1. ~~Spectrum on pause/resume~~: restored to the pre-fade behavior the same day (see above). Ask the user to confirm it looks right.
2. **Occasional pops.** Ask which action pops (pause, resume, stop, skipping mid-song, seek). Things to check: debug-log every
   `fade-out: gave up waiting` (a timeout means a hard cut). PipeWire/DAC delay that the pulsesink clock does not report would end the
   wait before the silence is really heard: try a margin (20–50 ms) after the sink position passes the silence point. Starting a track
   while *paused* has no fade-out (nothing audible, but check). Tauon (own engine, small buffer, fades in its own buffer) is the reference
   if GStreamer cannot get there.

The original notes follow.

#### Original notes
User report: a stutter or dropout, a little scratchy, no speed wobble. It happens on **every song started by hand and after pause/resume**,
through the default PipeWire output (Schiit Modius), with PipeWire fixed at 48 kHz. Gapless transitions are not reported. So it is
something that happens whenever the stream starts. `load()` → `Ready` closes the PipeWire stream every time (`engine.rs:218`).

Test session, each step a yes/no from the user:
1. `gst-launch-1.0 playbin uri=file://<a 44.1 kHz FLAC> audio-sink=pipewiresink`: does the plain GStreamer path glitch at start?
2. Same with `audio-sink=pulsesink`.
3. Melatonin with `MELATONIN_AUDIO_SINK=pulsesink` (start, pause/resume).
4. Melatonin release build with waveforms off (to rule out CPU load at start).
5. `pw-top` during a start: look for ERR/xrun counts on the Modius node and Melatonin's stream.
6. If it is the stream start: keep the sink open across manual starts (`Paused` instead of `Ready`, or flush-seek on a new `uri`), and/or
   set the stream's latency or buffer properties on `pipewiresink`.
Possibly the same cause: **one-ear playback** ("aldn – dog eat dog", while clicking between tracks of one album; all its files are 44.1 kHz,
16-bit stereo, so this is not the 12-12 format bug). If it happens again, the user runs `pw-link -l | grep -A3 -i melatonin` during it.

### A4. Fades on pause, stop and resume: make pausing snappy and pop-free (done 2026-12-16, measured)

> **Result (2026-12-16, Opus, measured on the user's Modius with `crates/melatonin-audio/examples/pause_probe.rs`):**
> - Pause lag is the output buffer: 200 ms → silent after ~150 ms; 100 → ~110; 60 → ~85; 40 → ~50-70. No dropouts at any
>   size. Default is now `output_buffer_ms = 50` (pause silent in ~50-80 ms). The play button flips at once anyway.
> - Fade-outs (pause, stop) were always clean (jump 0.006). The pops were all at **fade-in**: after a flush the sink dropped
>   the first ms of the new stream, ramp included, and sound came back mid-waveform. Fix: after the flush of a pause or a
>   seek the fade holds silence for about the buffer length, then ramps, and the engine seeks back by the same amount, so
>   the silence covers audio already heard (`fade.rs` `held_seek`). Track starts get no hold: measured, nothing of a
>   track's opening is lost (user: "rather 50 ms of lag than 50 ms cut out of a song"). Sink `sync=false` was tried and
>   rejected (resume clean, but pause/seek/stop popped).
> - After a pause longer than PipeWire's idle timeout (~5 s), the DAC slept and woke ~110 ms late, mid-waveform. Fix
>   (Tauon's approach: it keeps its stream running with silence and lets go after 60 s): `keepawake.rs`, a silent stream to
>   the same device for `playback.keep_device_awake_secs` (60) after pause/stop/end and at launch.
> - After both fixes: every start, pause, resume (also after 8 s), seek and stop measures 0.006-0.007 (a clean tone).
> - Option 4 (pause without blocking the player thread) is still open; the UI no longer waits on it.
>
> **Superseded (2026-12-17, Opus): native PipeWire output** (`pwout.rs`, docs/AUDIO.md). Why pulse had been chosen:
> pipewiresink, like any GStreamer sink, starts and stops the stream on every pause, seek and track start, and on
> PipeWire 1.6 it lost ~90 ms at each start and popped at pause/seek/stop (retested 2026-12-16). Tauon avoids this by
> owning the stream: it never stops it, it fades in its own buffer. We now do the same: pause returns at once and is
> silent in ~15-20 ms, every action measures 0.002-0.007 (no pops), nothing is cut, option 4 is done. pulsesink with
> the fixes above stays as the fallback (no PipeWire, exclusive/bit-perfect, `MELATONIN_AUDIO_OUTPUT=gst`).


> **Progress (2026-12-13, Sonnet):** option 1 is built as an experiment, off by default: `playback.output_buffer_ms` (0 = sink default 200 ms; `tune_sink` sets `buffer-time` and `latency-time` on `pulsesink`). Nothing was measured, because measuring needs real sound on the user's DAC. Next step for whoever picks this up: write `examples/pause_probe.rs`, try 40 / 60 / 100 and read the `fade-out audible waited_ms` trace plus `pw-top` ERR counts for each; pick the smallest value with no new errors, then make it the default.
**State (2026-12-13):** a 15 ms fade on the sink's input (`fade.rs`) removed most pops, but **pausing feels laggy**: `pause()` waits until
the faded-out silence is audible, i.e. for everything buffered between our probe and the speaker (pulsesink buffer, PipeWire quantum, DAC),
then seeks back (a flush) so resume loses nothing. Some pops remain. The current design does not work well enough. Redo it by
**measuring first**, then choosing from the options below.

**What other players do** (web search 2026-12-13; implementation details are thin, treat as leads):
- Players that fade: foobar2000 (component), Rhythmbox (open bug asks for a 50-100 ms fade on pause), Plex (a brief fade that cannot be
  disabled), Roon (fade on pause/stop/skip, user-configurable). None document waiting for the buffer: they fade in their own mix buffer
  (small, ~20-50 ms) and pause right after, which is why they feel instant. VLC has no pause fade.
- Many pops are not from the player at all: **PipeWire pops when a stream or node starts and stops** (freedesktop pipewire issues #2547,
  #3421, #394, #1243). The node goes idle/suspends, the DAC powers down/up, and the hardware pops. mpv's workaround is
  **`--audio-stream-silence=yes`: keep the stream open and feed it silence while paused** so the device never changes state. Reported
  knobs: `node.pause-on-idle = false` and `session.suspend-timeout-seconds = 0` in WirePlumber, and `pulse.idle.timeout`.
- Tauon (user: perfect, no pops) uses its own engine with a small output buffer and fades in it.

**Why ours lags:** the wait equals the sink's total buffering. The probe sits at the sink's input, so the silence has to travel the whole
path before we may pause. Anything that shortens that path shortens the lag.

**Measure first (no guessing).** Write an example `crates/melatonin-audio/examples/pause_probe.rs` (temporary, delete after) or a script that:
1. plays a loud 1 kHz sine through the real `pulsesink`, records the sink's monitor with `parec -d <sink>.monitor --format=float32le`
   (or `pw-record`), and presses pause at a known wall time;
2. reports (a) **pause latency**: from the `pause()` call to the first fully silent monitor sample; (b) **the largest sample-to-sample jump**
   around the pause and around resume (a pop is a jump near full scale; a clean fade has small steps); (c) the same for start, stop, seek.
3. repeats with different `buffer-time`/`latency-time` on `pulsesink`, and with the keep-alive stream (below), so each option has numbers.
Acceptance: pause audible-silent within **~60 ms** of the click, largest jump below **0.05 FS** at pause, resume, start, stop and seek.

**Options, cheapest first** (try in this order, keep what the numbers justify):
1. **Smaller output buffer.** `pulsesink` `buffer-time` (default 200 ms) and `latency-time` (default 10 ms); try 40-80 ms. Lag shrinks by the
   same amount. Risk: underruns when the system is busy (check `pw-top` ERR). Also `PULSE_LATENCY_MSEC` and the pipewire-pulse `pulse.default.req`.
2. **Keep-alive silence stream.** A second tiny pipeline (`audiotestsrc wave=silence is-live=true ! pulsesink`, same device) runs while
   Melatonin has a track loaded, so PipeWire never idles/suspends the node or DAC between songs and pauses. Targets the start/stop pops
   that no fade can hide (mpv's `--audio-stream-silence`). Make it a setting (`playback.keep_device_awake`, default on) and stop it after N
   minutes of idle so the DAC can sleep. The most promising fix for the remaining pops.
3. **Fade closer to the device.** Apply the fade where the buffer is short: put the fade in a custom `GstBaseTransform` element right before
   `pulsesink` and set the sink's own buffer small, or ramp the **server-side stream volume** (`pulsesink` `volume`/`mute`) for the 15 ms ramp,
   which acts at the server's next quantum instead of after the whole buffer.
4. **Pause without waiting:** fade out, pause at once, and let the sink's buffered tail play the fade (it already contains the ramp). The
   stream then needs to resume from where the ramp ended: remember the stream position of the silence point (`Fade::silent_from_ns`)
   and seek there on resume (the flush then happens at resume, not at pause, and the old tail is silent). Pause latency becomes ~0 (the
   buffer drains the ramp while the UI already shows "paused"). Cost: the audible stop happens up to one buffer later; with a small buffer (1) that is imperceptible.
5. **Last resort:** a native PipeWire output (`pipewiresink` stutters at start, see A3; a `pw_stream` of our own with a ~20 ms quantum), or
   Tauon-style own mixer. Only if 1-4 fail.

**Also decide (ask the user after measuring):** fade length (10/15/25 ms), whether pause/resume fade differently (resume fade-in can be
longer), and a setting to turn fades off (`playback.fade_ms = 0` exists).

**Done when:** the measurements above pass on the user's Modius, the user agrees pause feels instant, and `tests/gapless.rs` still passes
(the pure parts, `fade.rs` and `tap.rs`, keep their tests). Update ARCHITECTURE §11 and the A3 notes.

---

## Part B: Sonnet

### B1. Config cleanup ✅ done
1. **Move** `interface.spectrum_height` → `spectrum.height`. **Rename** `library.exclude_hidden` → `library.show_hidden` with the value
   **inverted** (default `show_hidden = false`).
2. **Migration helper** `config::migrate_overrides()` (run at startup, before load; `toml_edit`, keeps comments): applies the renames above
   and any others added later (A1 and A2 add theirs to the same table of renames), and writes through `config::write_override`'s file path
   only. It must be idempotent. Old names in a user's own `~/.config/melatonin/config.toml` are still accepted as aliases (we never write
   there) and reported in Advanced (step 4). Tests: each rename, inversion, idempotence, a file with both old and new key (new wins).
3. **Remove** `interface.close_to_background` (D18): closing the window quits. Remove the settings row and the hide-on-close branch
   (`ui/window.rs:518-530`). The key goes in the rename table as "removed" so old files still load. Add a note to `IMPLEMENTATION_PLAN.md` L.3.
4. **Unknown keys don't break loading.** Replace `deny_unknown_fields` on config structs with collection of ignored keys (the
   `serde_ignored` crate, or a manual walk of the `toml::Value` against the defaults). `Config::load` returns `(Config, Vec<ConfigNotice>)`
   with `Unknown { file, key }` and `Renamed { file, old, new }`. Advanced shows them in a group "Problems in your settings files" (hidden
   when empty), one row per key with the file it is in. Theme files keep `deny_unknown_fields` (they have their own error path). Tests.
5. **Clear caches** (Advanced): a button with a subtitle that lists **what is in the cache**: look in the code for everything under
   `XDG_CACHE_HOME/melatonin` (artwork thumbnails, waveforms, lyrics, …) and name each. Confirm with an `AlertDialog` that says it does not
   touch music, playlists or settings. Delete through `AppFs` on a worker, never the UI thread. Show the size before clearing if cheap.
6. Spelling: "Volume levelling" → "Volume leveling" (`settings.rs:698`). Grep the UI strings for other British spellings.

### B2. Small UI fixes ✅ done except 2.4 (the missing dot; waiting for the font hinting test)
1. **Window never resizes itself** (e.g. opening an album with a long name, **or changing the lyrics source** in the lyrics header: the
   source button's label or the lyrics text widens the panel). Find the widgets whose natural width grows with content (album
   title `Label`s without `ellipsize`/`wrap`, the right panel). Give long labels `ellipsize = End` or `wrap = true` + `wrap_mode = WordChar`,
   set `width_chars`/`max_width_chars`, and set a fixed minimum window size (`set_size_request`, 900×600 or what the layout really needs). The
   window may only change size when the user drags it. Check: open the longest-titled album in the fixture library and in a real-sized
   window; the size must not change.
2. **Backdrop click closes dialogs** (settings, cover zoom, alerts, the spectrum settings window), **not** the tag editor (it is an
   `adw::Window`, so it is not affected). The handler exists (`ui/window.rs:197-240`) but does not work for the user. Debug it in the
   running app: log what `window.pick(x, y)` returns for a backdrop click (likely the dialog's host/dimming widget counts as "inside"). The
   check should be "inside the dialog's *child* bounds". Once it works, **remove the close button** from the cover zoom dialog
   (`ui/artwork.rs:196`, from 10.1.3).
3. **Cut-off text in dropdowns** (`18.png`). The `adw::ComboRow` list items ellipsize. Give combo rows a list factory whose labels do not
   ellipsize (or `wrap`), and shorten the option texts. Check every `ComboRow`/`DropDown` in settings, the spectrum window and the tag editor.
   (The specific row in `18.png` goes away with B8, but the fix is general.)
4. ✅ (2026-12-17) Cause: Inter is not installed, so the theme fell back to Cantarell, whose "i" dot is a single dim pixel at
   the small size. The font list now has Adwaita Sans before Cantarell. Rendering and hinting were compared pixel by pixel and are
   not the cause. Original note: **Missing dot on "i", stray dots near text** (the tag is a plain ASCII "i"; `GSK_RENDERER=gl` and `=cairo` both still show it, cairo slightly better. Next: check other GTK 4 apps, and try `font-hinting none`. If hinting is the cause, set Melatonin's own `gtk::Settings` hint style instead of the desktop's) (`15.png`: "Amanatı" in the album header, panel and playbar; marks above the lyrics). This
   is likely the GSK glyph cache (renderer issue), not our code. Ask the user to run with `GSK_RENDERER=gl`, then `GSK_RENDERER=cairo`, and
   say whether it disappears. If one renderer fixes it, do not force a renderer in code; tell the user and note the GTK version
   (4.24) in ARCHITECTURE §11. Rule out our CSS first: `letter-spacing`, `opacity`, transforms or `line-height` on those labels.
5. **Chip highlights** (`17.png`, `19.png`): `ui/chiplist.rs` `FlowBox` children show the selection/focus style. Set
   `selection_mode = None`, make the children non-focusable (the remove button keeps focus), and drop the child background in CSS. Most
   chip lists are replaced by vertical lists in B8. Fix the widget anyway for any that remain.

### B3. Spectrum ✅ done (Apply button omitted: changes preview live, Cancel reverts)
Source of truth: the user's build of the original, `~/Projects/musical_spectrum/src` (read only). Our port: `melatonin-audio/src/spectrum.rs`
(math) and `melatonin-app/src/ui/spectrum.rs` (drawing).

1. **Port the interpolation exactly** (the cause of the blocky bass and the stepped "continuous curve"). Today `band_value` only
   interpolates when a band's bin range is empty, linearly, and `interpolate` defaults to **false**. The original (`render.c`
   `spectrum_bands_fill`, `utils.c` `create_frequency_table` + `hermite_interpolate`):
   - `create_frequency_table` computes `low_res_end` (the last band whose key equals the previous band's key) and `low_res_indices`: each
     band ≤ `low_res_end` where the key changes, plus the next 3 bands after `low_res_end`.
   - `spectrum_bands_fill`: `y[i] = spectrum[keys[x[i]]]`; for each segment `i` between consecutive `low_res_indices`, every band from
     `x[i]` to `x[i+1]` gets `hermite_interpolate(y, mu, i-1, tension 0.35, bias 0)` with `mu = (band - x[i]) / (x[i+1] - x[i])`; the
     remaining bands use `spectrum_get_value`.
   - Port `hermite_interpolate` as is, including its `start < 0` extrapolation of `y0`.
   - Default `interpolate = true` (original default). Keep it as an option in the settings window.
   - Also apply it to the **solid** style (it is band-count independent).
   Tests: with interpolation, the bass bands of a 60 Hz sine form a smooth hump (no two equal neighbors across a run of shared bins); a
   pure port check: feed a fixed spectrum array and compare with values computed by hand from the C formula.
2. **Match the remaining small differences** (the user asked for the same behavior):
   - Gravity order (`render.c` `spectrum_band_gravity`): when falling, the original first subtracts `velocity * refresh`, **then** adds the
     acceleration, and it holds while `delay >= 0` (so it holds `delay + 1` ticks). Ours holds `delay` ticks and accelerates before
     subtracting (`spectrum.rs` `gravity`). Make ours identical; update the existing gravity tests.
   - `spectrum_get_value` uses `band = MAX(band, 1)`: band 0 takes band 1's value.
   - Everything else matches: FFT, Hann ×2 / Blackman-Harris ×2.7, `10·log10(4·|X|²/N²)`, frequency table, max over the bins between the
     midpoints. Write this down in the module header (replace the "DEVIATION" note).
3. **Bar width %** replaces `gaps`, `gap_px`, `spacing`, `spacing_px`, `bar_width_px`, and `width` if present (migrated by B1's table:
   drop them, and set `bar_width_percent = 100` when the old gap was 0, else 80). `bar_width_percent` (1–100, default 80): each bar is that
   percentage of its slot, centered. **Snap bar edges to whole pixels** (`x_left = round(x0 + i*pitch + inset)`, `x_right = round(...)`,
   antialias off) so 100% has no hairline gaps. `Layout` (`spectrum.rs:~285`) gets this; update its tests (100% → bars touch, sum of widths
   = total width; 1% → at least 1 px).
4. **Grid lines must not create gaps between bars.** Draw order is the original's: background → key columns → grid lines → **bars on
   top** → peaks → labels → hover readout. Check that "line at every C" and the other grids are drawn before the bars, and that key columns do
   not punch through. At 100% bar width there must be no visible gap anywhere.
5. **Hover readout:** only the **note name** ("G5"), drawn just **below the pointer** (centered horizontally, clamped inside the area),
   not in a corner. Keep the octave grid on hover.
6. **Top edge** (`21.png`): the spectrum needs a visible boundary with the content above. Draw a 1 px line in the theme's border/separator
   color at the top (a `mel-*` class or `Theme` field, not a literal), or give the area a top border in CSS. Check with several themes.
7. **dB labels** (left/right, `spectrum_draw_labels_db`) as options (`labels_left`, `labels_right`, default off for us). Note labels exist.
8. **Settings window** (D15): an `adw::Dialog` (closes on backdrop click via B2.2) laid out like `14.png`, three columns (they can stack
   in a narrow window):
   - *Processing:* notes min–max, amplitude min–max dB, channels, interval ms, FFT size, pitch, transpose, window, interpolate; *Peaks*
     (on, hold, gravity) and *Bar gravity* (on, hold, gravity).
   - *Styles:* left/right/bottom/top labels, horizontal/vertical/octave grid lines, white keys, black keys, fill, tooltip (the hover note),
     fonts (tooltip, labels: `gtk::FontDialogButton`), style (bars/solid), alignment, bar width %, LED.
   - *Colors:* "Use Melatonin theme colors" (default on; the rows below are then insensitive and show the theme's values), else text,
     background, white/black keys, peaks (with its on/off), the three grid colors, gradient orientation and the gradient stops (add,
     remove, reverse). These are stored in `[spectrum.custom_colors]`; theme colors stay the fallback.
   - Apply / Cancel / OK at the bottom, like the original. Changes preview live; Cancel restores.
   - The right-click menu becomes only "Spectrum settings…". Remove the old menu sections (`ui/spectrum.rs:184-256`).
   New keys follow the config rules. Remove the `[spectrum]` keys that no longer exist from `default_config.toml` and add them to the
   rename table.

### B4. Right panel ✅ done
1. **Stable size and layout while switching tracks.** The panel resizes or jumps while content reloads. Give the cover a fixed square
   size (from the panel width, not the image), keep the title/artist labels' height fixed (one line each, ellipsized), and keep the old
   content until the new content is ready instead of clearing first (or use a crossfade `gtk::Stack`). No widget may become hidden and
   visible again during a track change. Check by skipping quickly through tracks with and without covers/lyrics.
2. **Header menu** (D13): the right toggle (`ui/window.rs:78`) becomes a `gtk::MenuButton` (same icon) with: Show cover, Show title,
   Show technical info, **Show lyrics**, then "Hide panel" / "Show panel". The panel's own view ⋮ menu (`nowplaying.rs:251`) is removed;
   the lyrics header keeps Synced/Unsynced and the source picker. Keep the keyboard shortcut for toggling the panel if there is one.
3. **Show lyrics** is the same key as the Lyrics settings tab's "Show lyrics" toggle: both read and write it, and each updates when the
   other changes (live config reload already exists; make sure the menu's check state follows it).

### B5. Lyrics download ✅ done
In the lyrics header, a "Save lyrics…" action (in the source menu or a small button): `gtk::FileDialog::save` with the initial folder =
the playing song's folder and the initial name = `<audio stem>.lrc` (synced) or `<audio stem>.txt` (plain; `.lrc` without timestamps when
the new `lyrics.plain_extension = "txt" | "lrc"` says so, default `"txt"`). Synced output is a valid LRC (`[mm:ss.xx]` lines, plus
`[ti:]`/`[ar:]`/`[al:]` headers). Plain output is the text only. Writing is a **new file the user chose**: add an `AppFs` method for that
(e.g. `write_user_chosen`), which writes to a temp file next to the target and renames it. It must refuse paths that are audio or image files
(never overwrite music or images, AGENTS hard rule 1); the dialog's overwrite confirmation covers other existing files. Never log the
lyrics text. Tests: LRC formatting, name derivation, refusal on `.flac`/`.jpg` targets.

### B6. Tag editor (`ui/tagedit.rs`) 🟡 buttons, drop line and ID3v2.3 banner done; selector, 6.3, 6.5 open
1. **Buttons:** remove the window's close (X) button (`HeaderBar` `show_end_title_buttons = false`), add **Cancel** to the left of the save
   button, and rename "Review and save…" to **"Review and save"**. Cancel and Escape ask for confirmation only when there are unsaved edits.
2. **Drag-and-drop indicator:** while dragging tracks to reorder, show a **horizontal line between rows** where the track will land (above or
   below the hovered row, by pointer y vs the row's middle), not a highlight on the hovered row. CSS class `mel-drop-line` with a theme color;
   `ui/dnd.rs` is shared, so check other reorderable lists use the same indicator.
3. **"Tag settings for this library"** button (**needs A1/B8**): opens Settings → Library → that library's tag system subpage.
4. **ID3v2.3 or older** (MP3): always show a warning banner in the editor for those files ("This file uses ID3v2.3, which cannot store
   several values per tag and is older than ID3v2.4"). Add a per-file **ID3 version** selector (2.3 / 2.4) for MP3 files, applied on save.
   Check that the save pipeline can write both directions (`melatonin-tagedit/src/formats/`, lofty `WriteOptions`; upgrading exists, check
   downgrading), and say in the review/preview when a file's version changes. With 2.3 and several entries in one field, the preview shows
   they will be joined with `/` (the ID3v2.3 convention).
5. **Several artists note** (D7, **needs A1**): non-blocking note under Artist/Album Artist when several entries are entered in a one-entry
   library. Nothing else changes in saving.

### B7. Albums tab: edit tags from the album grid ✅ done
(Done already: album cards open on **double-click** or Enter, not a single click, `views/albums.rs`.)
Right-click (and long-press) on an album card opens a menu with "Edit tags…" (same as the album page's button,
`views/album_detail.rs:297-328`), plus Play / Add to queue if not already there. Reuse `views/track_menu.rs` patterns.

### B8. Settings → Library: libraries and tag systems (needs A1)
1. **One list** (D1, `16.png`): each row = one library folder. Click the path to change it (folder chooser), "Edit tag system" button,
   "−" to remove. "Add a library…" below. Replaces the "Music folders", "Libraries" and "Profiles" groups and `ui/profiles.rs`.
2. **Default tag system** row at the top of the group ("Default tag system: libraries use these unless they override them"), opening the same
   subpage without Override tags.
3. **Tag system subpage** (`push_subpage`), sections in this order, with the texts below. Each option in a library's page shows an
   **"Override"** tag when it differs from the default, and a reset button. A note at the top: "These settings never change your files. They
   change how Melatonin reads and shows this library, and which warnings appear."
   - **Artists:** "Store several artists in one tag entry" / "as individual tag entries". If one entry: "Artists tag delimiter" (what separates
     artists in the Artist and Album Artist tags; Melatonin uses it only to read and display, never when saving). "Artists display delimiter"
     (how Melatonin shows several artists, whatever the tags hold).
   - **Track and disc numbers:** "Separate number and total tags" / "One combined tag". Combined: "Format" (`{index}/{total}` style, with a
     live example). "Tag names" for track and disc (two each when separate, one each when combined). "Track number digits", "Disc number
     digits", "Restart numbering on each disc". Note: "MP3 and M4A always store number and total together; this choice does not apply to them."
   - **Albums:** "Group albums by tags" / "Group albums by folders".
     - Tags: "Tracks with the same values for all these tags form one album: [list]". "Keep the same album in different folders apart" (toggle).
       "Tracks with these Album values are singles: [list]", with "A track without an Album tag is always a single." "Base singles on another
       tag" (toggle + tag; the list then holds that tag's values).
     - Folders: "Each folder is an album, named after the folder. Disc folders (CD1, Disc 2) join their parent album." "Files directly in the
       library folder are singles." "Folders with these names also hold singles: [list]".
   - **Album covers:** "Album cover sources (first found wins)": a **vertical, reorderable list** (drag handle + up/down for keyboard),
     each row "Tag: front cover" / "Tag: any picture" / "File: cover.*", editable in place (type + value), add and remove. "Show a cover per
     track" (toggle). If on, "Track cover sources" (same list). This replaces the chip list of `20.png`.
   - **Tag editor fields:** "Fields the tag editor shows by default": vertical reorderable list, each row a tag (changeable through the tag
     picker), no duplicates.
   - **Tag names:** a list of mappings: readable name → MP3 frame, M4A atom, APE key. A picker for each with known frames/atoms and short
     descriptions, plus "Custom". Reset per row.
   - **Import tagging settings from another library…** / **Export tagging settings to another library…** (D12): pick the library, tick
     sections, confirm.
   - Below Artists, Track and disc numbers, Album covers: **"Add a filetype exception"**. Each exception is a row ("MP3, M4A: one combined
     tag") that opens a small dialog: file types (multi-select), then that section's settings. Edit and remove. An exception in a library that
     differs from the default shows the Override tag.
   - **Duplicates** (D5): an `adw::Banner` or a warning row at the top of the section with the duplicate and "using default settings until fixed".
4. All lists use one shared **vertical list widget** (reorderable, editable rows, no-duplicate check, add/remove), replacing `chiplist.rs`
   for these uses. Test its pure helpers (move, duplicate detection).

### B9. Album warnings (most need A1)
Add to `melatonin-core/src/issues.rs`, each with a test:
- **Single whose Artist and Album Artist differ** (album artist set and not equal to the artist, compared after splitting with the
  library's delimiter).
- **ID3v2.3 or older** MP3 files in the album (does not need A1).
- Numbering vs the tag system: **missing total**, layout mismatch (combined values in a separate-tags library or the reverse), digit count,
  numbering not restarting per disc when it should (or the reverse).
- Artists: several Artist entries in a one-entry library ("only the first is shown").
- Covers: none of the cover sources found.
Warnings use plain language and name the setting that causes them ("This library expects…").

### B10. Settings → Playback → Output (needs A2)
- **Output device** selector (same list and command as the playbar popover, `ui/playbar.rs:309`): the user did not know it existed.
- **Exclusive output** selector (D16): "Off", then the exclusive-capable devices. When not Off, the Output device row is insensitive with
  a subtitle "Exclusive output is on".
- Explanation (subtitle or an info popover), plain and accurate: "Normal output goes through the system's sound server (PipeWire). It mixes
  Melatonin with other apps and converts every track to the system's sample rate (on this computer: 48 kHz, so 44.1 kHz music is resampled).
  Exclusive output sends the file's audio to the device unchanged: no resampling, no mixing, no volume or ReplayGain in Melatonin. Other apps
  can't play sound on that device meanwhile; set the volume on your DAC or amplifier." Read the real allowed rates from PipeWire if it is
  cheap (`pw-metadata` settings via the engine); otherwise keep the sentence general.
- Remove the Bit-perfect and old Exclusive toggles (`settings.rs:733-750`). While exclusive is on, the volume slider and ReplayGain rows
  are insensitive with a reason.

---

## Order
1. **Now, in parallel:** Opus does A1 (tag system core), then A2. A3 is a session with the user.
   Sonnet does B1 → B2 → B3 → B4 → B5 → B6 (except 3 and 5) → B7.
2. **After A1:** B8, B6.3, B6.5, B9. **After A2:** B10.
3. Keep `docs/IMPLEMENTATION_PLAN.md` (add a Phase 11 pointing here), `docs/TAGGING_PLAN.md` (profiles → tag systems; the write-side
   multi-value settings are gone, D7) and ARCHITECTURE §11 current. Update the `STATUS:` headers you touch.
