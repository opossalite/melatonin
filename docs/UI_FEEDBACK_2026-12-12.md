# UI feedback and bugs, 2026-12-12: findings and implementation plan

The user reported these after trying the app. The previous agent wrote them down; a second pass (this version) looked at the
screenshots and the code and found the **cause** of each one. **Nothing here is fixed yet.** Work through the phases in order. Each item
says what the user saw, the cause, what to change, and how to know it is done.

**Screenshots** are in `screenshots/` at the repo root. They are git-ignored and the user deletes them later; do not commit them.
`2.png` Queue · `3.png` lyrics header (synced) · `4.png` lyrics header ("None") · `5.png` album card · `6.png` playlist title ·
`7.png` playlist table · `8.png` whole window (playlist, side panel, spectrum, playback bar) · `10.png` the real DeaDBeeF spectrum ·
`11.png` album page *greenhouse* · `12.png` settings, artist separator · `13.png` ours (top) above the original plugin (bottom)
with its hover readout · `14.png` the original plugin's settings dialog. Open them with the Read tool.

**Rules** (from `AGENTS.md`): no hardcoded colors in the UI (use `mel-*` classes or `Theme` fields), no blocking work on the UI thread,
new config keys need a struct field, a `Default` and a commented entry in `default_config.toml` (a test enforces it), pure-logic bug fixes get
a regression test, `cargo fmt` with max_width 120. Do **not** modify anything under `~/Nextcloud/Documents/Music/` (reading is fine).

**Checks after every phase:** `cargo fmt`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`.
Then run the app isolated against a fixture library (`AGENTS.md`, "Run isolated") and look at every page you touched. In the final
report, say plainly which UI changes you could not look at.

The user's real settings (`~/.local/share/melatonin/overrides/config.toml`, read only): theme `purple-dark`, `spectrum_height = 160`,
`replaygain = "off"`, `clipping_prevention = false`, `[spectrum] colors = "theme"`, `gaps = true`. Bit-perfect and exclusive are **off**.
`interface.artist_separator` is **not** overridden, so the default `", "` is in effect.

---

## Phase 1: logic fixes (small, testable)

### 1.1 Album year = latest; per-track fields may differ (no issue)
**User:** tracks of one album can come out at different times, so different years, covers, track artists and genres are normal. Do not
enforce one year; use the latest as the album year. `11.png` shows the info bar *"Tags: The year differs: "2021" (1 track), "2024"
(6 tracks)."* on *greenhouse*.

**Cause:**
- `melatonin-core/src/grouping.rs:503` picks the album year with `mode_by` (the most common value).
- `melatonin-core/src/issues.rs` reports `InconsistentAlbumField` for the album title, the year **and the genre**. The album page shows every issue in its
  info bar (`album_detail.rs`, `problems_bar`), and the card badge counts it (`issues::album_badge_state`).

**Change:**
1. `grouping.rs`: `year = members.filter_map(year).max()`. Add a test: tracks with 2021 and 2024 (2024 the minority) → album year 2024.
   Update the module comment ("Year differences NEVER split an album" stays true).
2. `issues.rs`: stop reporting year and genre. Keep the album-title spelling check (differently spelled album titles that grouping
   merged *are* worth a look). Update the doc comment of `InconsistentAlbumField` to "the album title is spelled differently" and the tests.
   The stored issues refresh on the next regroup, so nothing else is needed.
3. Search the editor for anything that equalizes per-track fields (`ui/tagedit.rs`, `edit_session.rs`): there should be none (the
   editor only stages what the user types). Confirm it, do not change it.
4. `docs/TAGGING_PLAN.md`: in D11/T4.4 text, note that year and genre are per-track and not issues; the album year is the latest.

**Done when:** the new test passes, `issues` tests are updated, and *greenhouse* shows year 2024 with no info bar.

### 1.2 Sidebar tab highlighted only on the tab's main view
**User:** the Albums tab should stop being highlighted after opening an album; the same for Playlists. A tab is highlighted only while
its principal view is shown.

**Cause:** `ui/nav.rs:32-37`, `Route::sidebar_row()` maps `Album(_)` to the Albums row and `Playlist(_)` and `Playlists(_)` to the Playlists row.
The window already does the right thing with `None` (`window.rs:157-160` calls `sidebar.unselect_all()` while `syncing` is set, so no
navigation fires). Clicking a row with nothing selected emits `row-selected`, and `row-activated` (`window.rs:185`) covers clicks on the
selected row, so the tab still navigates in both cases.

**Change:** return a row only for `Route::Albums`, `Route::Playlists(None)` and `Route::Queue`. `Album(_)`, `Playlist(_)`,
`Playlists(Some(_))` (a folder inside the tab) and `Search(_)` return `None`. Update the test
`sidebar_rows_round_trip_and_the_section_page_is_reachable_from_a_detail_page` and add one asserting that detail routes give `None`.
Check that a click on a tab after the highlight was cleared navigates only **once** (both `row-selected` and `row-activated` fire on a
click; `router.go` of the same route must be a no-op, or guard it).

### 1.3 Artist tags that hold several names in one value ("aldn; glaive")
**User (`11.png`, `12.png`):** the separator setting says `, ` but track 7 of *greenhouse* shows `aldn; glaive`. The user thought the
`, ` setting joined two artist entries for display and did not know the file had both names in **one** tag value. They want a
configurable list of separators that split such a value, and they want the difference to be **obvious** in the app.

**Cause:** the file has `ARTIST=aldn; glaive` as one value (`ALBUMARTIST=aldn`). There are two different settings, and nothing in the
UI explains the difference:
- `interface.artist_separator` (`", "`, settings → Window → "Between several artists") is display only: it is put between artists that
  are **separate values** already.
- `library.artist_split_separators` (`[]` by default, **no UI**) splits one value into several when reading files. It exists and works:
  `text::split_multi` (`melatonin-core/src/text.rs:95`, it trims parts and drops empty ones), applied in `metadata.rs::fill_from_tag:123`
  to ARTIST, ALBUMARTIST, GENRE and COMPOSER. If the file also has a real multi-value ARTISTS/ALBUMARTISTS tag (Picard), that wins.
- Changing `artist_split_separators` today triggers `RescanAll` (`library.rs:193-200`), but the scan **skips files whose size and mtime did
  not change** (`scanner.rs:222-229`), so a new separator has no effect until the files change.
- The tag editor makes the two cases look identical: `ui/tagedit.rs` `join_values` shows several values joined with `"; "`, and
  `split_values` splits the text on `;` when saving. So "aldn; glaive" in the editor can be two values or one value that contains a semicolon,
  and touching the field silently turns one value into two.

**Change:**
1. **Default:** the split list is `[";"]`. **Where it lives: the profile, not `[library]`** (see 1.6; the global
   `artist_split_separators` becomes a deprecated fallback). `";"` also covers `"; "` because parts
   are trimmed. Keep `&`, `/`, `,`, ` x `, `feat.` out of the default: they occur inside real names ("Simon & Garfunkel", "AC/DC",
   "Tyler, the Creator"; "And And x AKMTE" is in this library). Update the comment: what this does, that it applies to artist, album
   artist, genre and composer, and why those characters are not defaults. Update the config default test.
2. **Settings UI** (`ui/settings.rs`, next to "Between several artists"): move both settings into one group named **"Artists"** with a
   short description, so their difference is in front of the user:
   - **"Split one tag into several artists"**: an editable list of separators (an `adw::ExpanderRow` or a row of removable chips plus an
     entry with Add, like the Libraries page lists folders). Subtitle: *"Some files put several names in one tag, like "A; B". These
     characters split them. Your files are not changed."* Show separators visibly: render a space as `␣` in the chip label so `"; "` and
     `";"` are distinguishable. It edits the split list of the profile (1.6). With one library this group sits on the main settings
     page; with several, each profile's subpage has it, and the main page links to them.
   - **"Show between artists"** (the current entry, renamed). Subtitle: *"Only for display. Used between artists that are separate
     entries, or were split above."* Also show the separator visibly (a live example under it, e.g. "Example: aldn, glaive").
3. **Re-read on change:** when `ConfigChanged` sees a different `artist_split_separators` (or `library.*` that affects reading tags), do a
   **forced** re-read of every file instead of `RescanAll` (use `rescan_paths_forced` over each root, or add a `force` flag to
   `scan_root` that ignores the size/mtime shortcut). Show it as a normal scan with progress. Regroup afterwards (album artists can change
   grouping). Test in `melatonin-service` or `scanner.rs`: a scanned file with `ARTIST=a; b`, change the separators, rescan, and the DB has
   two artists without the file changing.
4. **Make the stored form visible where it matters:**
   - **Tag editor (`ui/tagedit.rs`)**: show multi-value fields (artist, album artist, genre, composer…) as **one entry per value**
     (chips or a small list with + and ×), not as one text joined by `"; "`. A value that *contains* a split separator gets a hint
     under it: *"This is one tag value that contains "; ". Melatonin shows it as 2 artists. [Split into separate values]"*; the button
     stages the split as real separate values (a normal staged edit, shown in the review). Remove the silent `;` split in `split_values`
     for these fields, and update its tests: what the user sees must be what is saved. The **Raw tags** page shows each stored value on
     its own line (it should already; check, and mark the count, e.g. "ARTIST (1 value)").
   - **Track/album info** (wherever full tag info is shown, e.g. the track ⋮ → Properties if it exists, otherwise skip): list artists
     one per line with "from one tag, split at ";"" where applicable.
   - Optional, only if cheap: an issue kind `JoinedArtistValue` ("Artist tag holds several names in one value") so the album page info
     bar can point at it with "Edit tags…". Keep it **off by default** if added (most users never care).
4b. **How the editor WRITES several values: per file type, configurable** (user decisions 2026-12-12). The user prefers separate tag
   entries (no ambiguity) and wants them fully supported wherever the format allows; where players handle them badly, the user chooses.

   **What each format can store** (checked in lofty 0.26 and our `formats/`):
   | Format | Separate values | How | Already in our save code? |
   |---|---|---|---|
   | FLAC, Ogg Vorbis, Opus | yes, the format's norm | repeated `ARTIST=` comments | yes (`formats/vorbis.rs`) |
   | WavPack (APE tag) | yes | NUL-separated item | yes (`formats/ape.rs`) |
   | MP3, **ID3v2.4** | yes, part of the standard | one `TPE1` frame, values NUL-separated (lofty `V4_MULTI_VALUE_SEPARATOR`, `id3/v2/tag.rs:39`) | yes: `formats/id3.rs:145` joins with `\0` |
   | MP3, **ID3v2.3** | **no** | the standard has no multi-value frames; lofty silently turns `\0` into **`/`** when writing v2.3 (`id3/v2/tag.rs:43-47`) | **bug**: `id3.rs:145` passes `\0`-joined text for v2.3 too, so two artists are saved as `"aldn/glaive"` (ambiguous with names like "AC/DC", and our split list does not split `/`) |
   | M4A/MP4 | yes, technically | several `data` atoms inside one `©ART` atom (`formats/mp4.rs:211` already writes them) | yes, but Apple Music/iTunes and many other players read only the **first** `data` atom: the other artists silently disappear there |
   | all formats | a compatible extra | the MusicBrainz Picard convention: the normal artist field holds a **joined display string** ("aldn; glaive"), and a separate **`ARTISTS`** field holds the real list (Vorbis `ARTISTS=` repeated, ID3 `TXXX:ARTISTS`, MP4 `----:com.apple.iTunes:ARTISTS` with several `data` atoms; `ALBUMARTISTS` likewise). lofty maps both to `ItemKey::TrackArtists`/`AlbumArtists` (`tag/item.rs:196,297`), and our reader already prefers the `ARTISTS` list when the artist field holds one value (`metadata.rs:133-141`) | no |

   **Setting** (in the **profile**, `melatonin-core/src/profile.rs`, next to `NumberingProfile`; tagging conventions are per library).
   One enum `MultiValueStyle`:
   - `separate`: one entry per value, as in the table.
   - `joined`: one entry, values joined by `joined_with`.
   - `joined_with_list` (the Picard style): the field gets the joined display string **and** the `ARTISTS`/`ALBUMARTISTS` list gets the
     separate values. Players that read one value show "aldn; glaive"; Melatonin, foobar2000, Picard, beets and others see two artists.
     Applies to artist and album artist only (other fields have no list counterpart; they fall back to `joined` for that format).
   ```toml
   [profiles.default.multi_value]
   # How several artists (and other multi-value fields) are WRITTEN when you save in the tag editor:
   # "separate" (one tag entry per value), "joined" (one entry, joined with `joined_with`), or
   # "joined_with_list" (a joined artist entry for simple players plus an ARTISTS list with each name).
   flac = "separate"
   ogg = "separate"            # Ogg Vorbis
   opus = "separate"
   wavpack = "separate"
   mp3 = "separate"            # ID3v2.4 stores separate values; ID3v2.3 files follow `id3v23` below
   mp4 = "joined_with_list"    # M4A: many players show only the first of several values, so the list goes into ARTISTS
   joined_with = "; "
   # ID3v2.3 cannot store separate values. "joined": keep v2.3 and use `mp3_v23_style` below.
   # "upgrade": save those files as ID3v2.4 (very old players and car stereos may not read v2.4).
   id3v23 = "joined"
   mp3_v23_style = "joined_with_list"   # "joined" or "joined_with_list" (the list goes into TXXX:ARTISTS, also joined in v2.3)
   ```
   Keys map to `AudioFormat` (`melatonin-core/src/tagmodel.rs:16`); serde defaults so old configs load. The defaults are the user's
   preference (separate) wherever the format and common players handle it, and the Picard style for M4A. `id3v23 = "upgrade"` changes
   the existing rule "ID3v2.3 files stay v2.3" (`TAGGING_PLAN.md:42`, `formats/mod.rs:209,281`): only when the user picks it, and the save
   preview must say "This file will be saved as ID3v2.4" per file.

   **Rules:**
   - **Fix the v2.3 bug first**, with a regression test: saving two artists to an ID3v2.3 file must never produce `/`. It writes what the
     style says (`joined_with` or the Picard pair), and `id3.rs::make_frames` must refuse a `\0` in v2.3 text instead of letting lofty
     turn it into `/`.
   - **Capabilities win:** where `capabilities.rs` says `multi_value = false` (ID3v2.3 unless upgraded, ID3v1), the editor uses the
     joined form, and the save preview says so ("ID3v2.3 cannot store separate values; saved as "aldn; glaive"").
   - **Reading must round-trip:** a joined value must split again when Melatonin reads it, so the trimmed `joined_with` must be in
     `artist_split_separators`. If not, settings shows a warning with "Add "; " to the split list". (With `joined_with_list` the list is
     read first anyway.) Test: write each style, read back with the default config, get the same artists.
   - **Where:** when building the write payload (`melatonin-tagedit/src/save/`, where `EditOp`s become per-format writes), from the edited
     value **list** (step 4), the file's format and ID3 version, and the profile setting. Only fields the user changed are written in the
     new style; untouched fields and untouched files are never rewritten. With `joined_with_list`, the `ARTISTS` field is written or
     updated together with the artist field (and removed if the user leaves only one artist). Tests per format in `formats/tests.rs`:
     separate → N entries read back; joined → one entry `"a; b"`; joined_with_list → one joined entry and an `ARTISTS` list of N; v2.3 →
     never `/`; v2.3 with `upgrade` → v2.4 with NUL-separated values.
   - **Converting existing files:** a multi-value field whose stored form differs from the setting for that file's type shows a hint
     ("Stored as one value "aldn; glaive"; your setting for FLAC is separate entries. [Store as separate entries]"), and the editor's ⋮
     menu has "Store artists as set for each file type", which stages the conversion for all loaded files (shown in the review, nothing
     written until Save). This replaces the plain "Split into separate values" button of step 4: the button follows the setting.
   - **Settings UI:** in the Libraries page per profile (or in the "Artists" group of step 2 when only the default profile exists): a small
     table "When saving several artists", one row per file type with a Separate / Joined / Joined + ARTISTS list dropdown, the
     `joined_with` entry, and the ID3v2.3 choice (keep v2.3 / upgrade to v2.4) with a one-line explanation of each.
   - Update `docs/TAGGING_PLAN.md` (capabilities for ID3v2.3 and MP4, the "v2.3 stays v2.3" rule, the editor's chips, the profile section),
     `docs/TAG_FORMATS.md` if it exists (the limitations column), and `default_config.toml` (comments as above; a test enforces
     documented keys).
5. **Tests (pure):** `split_multi("aldn; glaive", &[";"])` → `["aldn","glaive"]`; `"Simon & Garfunkel"` unchanged; `"AC/DC"` unchanged;
   a separator list with `"; "` and `" / "`; the editor's value list round-trips (one value with a `;` stays one value unless split
   explicitly); the settings TOML for the separator list round-trips (like `libraries_item`).

**Done when:** *greenhouse* track 7 shows "aldn, glaive" after the forced re-read (with the user's `, ` setting), "glaive" exists as its own
artist, the settings page explains both settings, and the tag editor shows that the file holds one value with a button to store it as the FLAC setting says (separate entries), an
ID3v2.4 MP3 saves two artists as two values, an ID3v2.3 MP3 never gets a `/`, and an M4A gets "aldn; glaive" plus an ARTISTS list.

### 1.4 Lyrics header: no "None"
**User (`4.png`):** "None" before "Source" is pointless.

**Cause:** `ui/nowplaying.rs:266` creates `sync_label` with "None"; the update at `nowplaying.rs:635-643` shows it for
`SyncIndicator::None` too.

**Change:** hide `sync_label` for `SyncIndicator::None` (`set_visible(false)`); show it only for `Unsynced`/`Synced`. Keep the
`sync_indicator` tests; add one if the visibility rule moves into a pure function.

### 1.5 American spelling
**User:** no British spellings: `-ise/-isation` → `-ize/-ization`, `-our` → `-or`, no `oe` spellings; also `centre` → `center`, `grey` → `gray`,
`analyse` → `analyze`, `catalogue` → `catalog`, `licence` → `license`.

**Where:** all user-visible strings first, then comments and docs. Known: `ui/tagedit.rs` ("Analyse ReplayGain", "Measure loudness…"),
`ui/spectrum.rs:103,197,223-226` (`colours` menu: "Colours", "Theme colours"), `window.rs:398` ("maximised"), `nowplaying.rs:737`
("centre"), `default_config.toml:126`, `melatonin-core/themes/spectrum-classic.toml` comments, `theme.rs`, `AGENTS.md` ("hardcoded
colours", fine to change). Find the rest with
`grep -rniE 'colour|is(e|ed|es|ing|ation)\b|ys(e|ed|ing)\b|centre|grey|favour|behaviour|catalogue|licence|honour|neighbour' crates docs AGENTS.md`
and read each hit (many `-ise` words are correct in American English too: "otherwise", "precise", "promise", "exercise", "raise", "noise").
**Never rename** config keys, serialized values, CSS class names, file names or API names in this pass (`mel-*` classes, `colors = "theme"`
are already American; struct fields like `colours` would break saved data or other code only if serialized: rename Rust identifiers only
where they are private and not serialized). Leave text that comes from users' tags alone.

### 1.6 All tagging settings live in the profile; a profile editor; copy between profiles
**User decision (2026-12-12):** every tagging setting is configured **per profile**, so each library (set of music root folders) can
differ. Users can **copy settings from one profile to another** in the UI. **No import/export**: the config file is the
interchange format (`[profiles.<name>]` in `overrides/config.toml`).

**Today** (`melatonin-core/src/profile.rs`, `config.rs:43-180`):
- `[profiles.<name>]` holds `editor_fields`, `album_fields`, `disc_fields`, `grouping` (including `multi_value_separators`, which **nothing
  reads yet**), `numbering`, `artwork`, `fields`.
- A library picks a profile (`LibraryDef.profile`), and sub-folders can use another one (`folder_profiles`, the longest match wins).
  `Config::profile_for(path)` resolves it. Without `[[libraries]]`, all roots form one library with profile `default`.
- The settings UI can only **pick** a profile per library (`settings.rs:164-300`). It cannot edit profiles, and there is no way to create
  one except editing the file.
- Tagging-related keys outside the profile: `library.artist_split_separators` (global, used by the scanner) and `interface.artist_separator`
  (display only).

**Change:**
1. **One home per setting.**
   - The read-side split list becomes the profile's `grouping.multi_value_separators` (rename it to a top-level `profile.split_separators`
     if clearer; it has no users yet, so renaming is free). Default `[";"]` (from 1.3).
   - The scanner resolves it **per file**: `cfg.profile_for(path)` (cache per directory; `profile_for` walks the libraries, so do not
     call it per file in a hot loop without caching). `ScanOptions.split_separators` becomes a resolver or a precomputed
     `Vec<(PathBuf prefix, Vec<String>)>`.
   - `library.artist_split_separators` stays **readable** for old configs (`deny_unknown_fields` would reject the file otherwise): if set and
     the profile does not set its own, it is used as the default profile's list. Mark it "deprecated: use [profiles.default]
     split_separators" in `default_config.toml`; the settings UI never writes it.
   - The write-side setting from 1.3 step 4b (`[profiles.<name>.multi_value]`) is already in the profile.
   - `interface.artist_separator` stays **global**: it is a display preference, not a tagging convention (say so in its settings subtitle).
2. **Profile editor** (settings → Libraries). Each library row gets "Edit profile "<name>"…", which pushes a subpage
   (`adw::PreferencesDialog::push_subpage`) for that profile. There is also a **Profiles** group listing all profiles (`default` first),
   each with Edit, plus "New profile…".
   The subpage has these groups, one per profile section, each row writing `["profiles", name, …]` through the existing `Writer::set`
   (`config::write_override`):
   - **Used by:** the libraries and folders that use this profile. Editing affects all of them: say so at the top.
   - **Reading tags:** split separators (the chip list from 1.3 step 2, with `␣` for spaces).
   - **Saving several values:** the per-file-type table, `joined_with`, the ID3v2.3 choice (1.3 step 4b), and the round-trip warning.
   - **Numbering:** layout, combined format, digits, totals, restart each disc, automatic.
   - **Albums (grouping):** signature fields, untagged mode, singles rules, release types.
   - **Artwork:** sources, external patterns and extensions, sync rules.
   - **Editor fields:** the `editor_fields` / `album_fields` / `disc_fields` lists (reorderable chip lists) and custom `fields` (name →
     native ids). This last one can be a plain list with add/remove; keep it simple.
   Lists of strings share one reusable "chip list" widget (`ui/settings.rs` or a new `ui/chiplist.rs`), used by the separators, fields
   and patterns. Pure helpers that turn a profile into the TOML item get round-trip tests, like `libraries_item`.
3. **Writing a profile.** Write the **whole** `[profiles.<name>]` table on each change (serialize the edited `Profile`), not single keys.
   A profile in the file with only some keys gets the remaining ones from `Profile::default()`, **not** from the `default` profile. Writing
   the full table keeps what the user sees equal to what is in effect. `default` is written as `[profiles.default]` only once the user
   changes something.
4. **Copy settings.** In the profile subpage, a "Copy from…" button opens a small dialog:
   - choose a source profile;
   - choose which sections to copy (checkboxes: Reading tags, Saving several values, Numbering, Albums, Artwork, Editor fields; all ticked
     by default);
   - Copy.
   It replaces those sections in the target with the source's values and writes the target table (step 3). "New profile…" offers
   "Start from: Default settings / <existing profile>" (a copy of all sections). Renaming and deleting a profile:
   - Delete is allowed only when no library or folder uses it. Otherwise say which ones do.
   - Rename updates `LibraryDef.profile` and `folder_profiles` references in the same write.
   Pure function `copy_sections(src: &Profile, dst: &Profile, sections: &[Section]) -> Profile` with a test per section.
5. **Effects of a change.** After a profile is written, the library worker gets `ConfigChanged`:
   - Grouping or split-separator changes need the **forced** tag re-read from 1.3 step 3, limited to files whose profile changed, and a
     regroup.
   - Numbering, artwork, editor fields and saving settings only affect the editor (it reads the profile when it opens). An open editor
     window keeps the profile it opened with. Say so in a subtitle if it matters.
   - `roots_changed` already compares `profiles` (`library.rs:194-196`). Make it distinguish "needs re-read" from "needs regroup only" so
     a numbering change does not rescan anything.
6. **Docs:** `default_config.toml` (the `[profiles]` block documents every key, including the new ones; the deprecated key is marked);
   `docs/TAGGING_PLAN.md` (T4.5 gains the profile editor and copy; D-decisions: tagging settings are per profile, no import/export;
   update the T7.2 note); ARCHITECTURE §11 row: "Profile only sets some keys → the rest are defaults, not the default profile's; the
   editor writes full tables".

**Done when:**
- Two libraries with different profiles can have different split separators, saving styles and numbering, all set in the UI.
- "Copy from…" copies the chosen sections.
- Editing a profile's separators re-reads only that profile's files.
- The config file shows `[profiles.<name>]` tables that match the UI.

---

## Phase 2: layout fixes

### 2.1 Table columns do not line up (Queue `2.png`, playlist `7.png`/`8.png`)
**User:** misaligned columns in the Queue and the playlist page.

**Cause** (`ui/views/table.rs`): the header and the rows size their columns differently.
- Album column: header = a plain `caption-heading` label with `width_chars(18)`; row = a **flat button** (padding on both sides)
  around a **bold body-size** label with `width_chars(18)`. Character widths depend on the font, so the row cell is ~50 px wider than the header
  cell. Because the title column takes the remaining width (`hexpand`), every extra pixel on the right pushes the row's album cell **left** of
  its header (`7.png`: header "Album" at x≈897, cells at x≈848).
- Time: `width_chars(6)` in caption font (header) vs body `numeric` font (row): same problem, smaller.
- Queue "From" column (`2.png` shows only a disc icon and "…"): the row's `inner` box has `set_halign(Start)`, so it takes its natural
  width, and the label inside has `max_width_chars(1)`, so its natural width is one character → it is always ellipsized to "…". The header
  "From" is a label with `size_request(SOURCE_W)`, the row is a button (with padding) with `size_request(SOURCE_W)`.

**Change:** give every fixed column a **pixel** width shared by header and row, independent of fonts and button padding:
- Define the widths once (e.g. `ALBUM_W`, `SOURCE_W`, `TIME_W` in px; `INDEX_W`, `ART`, `MORE_W` exist). In the row, set the width on the
  outer widget of each column (`album` button, `source` button, `dur` label) with `set_size_request(W, -1)` **and** stop their contents from
  asking for more: labels inside get `max_width_chars(1)` + `ellipsize(End)` + `hexpand(true)`, and the containers in between use
  `halign(Fill)`. In the header, wrap each label in a box of the same width (or set the same size request). Remove `width_chars` for these columns.
- Queue "From": `inner.set_halign(Fill)` (or remove the line) so the label gets the column width.
- Check that the index cell (`IndexCell`) is exactly `INDEX_W` wide in the row (`header()` assumes it), and that the hover-only ⋯ button
  (`mel-row-hover`) keeps its space when hidden (it must not collapse, or rows and header differ). It should use opacity, not visibility.
- Album page rows (`album_detail.rs`) are a separate `ListBox` design; leave them unless they also misalign.

**Done when:** in the Queue (with and without "From"), a playlist and the search page (`views/search.rs` if it uses the table), the left edges
of "Album", "From", "Time" are exactly above their cells at several window widths. Compare by eye or screenshot.

### 2.2 Playback bar (`8.png`)
**User:** the track title shows as "…" (only the artist "And And" is visible), the waveform seekbar is off center, and the play button touches the
seekbar.

**Cause** (`ui/playbar.rs:86-205`):
- **Title "…":** the title is a `Button` with `halign(Start)` holding a label with `max_width_chars(1)`. A Start-aligned button gets its
  natural width, and the label's natural width is one character, so it always ellipsizes to "…". (Same bug class as the Queue "From"
  column.) The label's `hexpand(true)` does not help inside a Start-aligned parent.
- **Off center:** the bar is a horizontal `gtk::Box` (left info, `center` with `hexpand`, right controls). That label's `hexpand(true)`
  **propagates** up through the button to `info`, so `info` also expands and splits the free space with `center`; the center column
  ends up shifted right (in `8.png` the transport is at x≈1078 in a 1669 px window). Even without that, a Box only centers the middle
  part if the left and right parts are equally wide, and they are not.
- **Play button touches the seekbar:** `center` is a vertical box with spacing 0, and the round play button is taller than the others.

**Change:**
- Make `root` a `gtk::CenterBox`: start = cover + info, center = transport + seek row, end = right controls. The center widget is then
  centered in the window regardless of the sides. Give the center a sensible width (for example `set_size_request(min(…), -1)` or
  let the seek bar `hexpand` inside a center box with a max width) so it does not overlap the sides; check the narrowest window size.
- Title: `title` button `halign(Fill)`, `hexpand(false)` on the label (set the width on `info`, which already has `size_request(220)`;
  let info be up to ~30% of the width). Make sure nothing in `info` has `hexpand` that propagates into the CenterBox start slot. Title text
  may be CJK (`426 残忍な殺害`): check it renders.
- Spacing: `center` vertical spacing 4–6 px, or a top margin on the seek row.
- The seek row: `elapsed` is a label (`width_chars(6)`, xalign 1) and `time_btn` is a flat button (padding) around a label: the two sides
  differ in width, so the waveform is off center inside the row too. Give both sides the same pixel width (`set_size_request`), using
  the same font.

**Done when:** title and artist both show (ellipsized only when really too long); the play button center and the seekbar center are at
the window's horizontal center at several widths (also with the side panel open, if the playbar spans the window); there is a gap between
the play button and the waveform.

### 2.3 Lyrics header spacing (`3.png`)
**User:** cramped.

**Cause:** `nowplaying.rs:260` header `Box` spacing 4, `margin_top(8)`, no bottom margin; the lyrics list starts right under it; the
toggle, source button and ⋮ sit tight against each other.

**Change:** header spacing 8, `margin_bottom(8)` (or a top margin on the lyrics stack), a little extra space between the "Lyrics" heading
group and the controls. Check `.mel-lyrics` row padding/line spacing in `theme.rs` (`to_css`): the lyric lines in `3.png` have almost no
space between wrapped lines and between entries; add a small row padding (theme spacing, not a hardcoded color).

### 2.4 Album card with two highlights (`5.png`)
**User:** cards have two highlights around them.

**Cause:** two things draw a hover background: the card itself (`.mel-card:hover`, `theme.rs:518-522`) and GTK's `gridview > child`
(Adwaita gives grid children padding, rounded corners and a hover/focus/selected background). The outer rectangle is the grid child, the
inner one the card. The `GridView` also gets `.mel-content` (`albums.rs`), which paints a background and radius on the whole grid.

**Change:** in `to_css`, neutralize the grid child for our grids:
`gridview.mel-content > child, gridview.mel-content > child:hover, gridview.mel-content > child:selected { background: none; box-shadow: none; padding: 0; }`
and keep one highlight (the card's). Keep a visible **keyboard focus** indication (`> child:focus-visible` outline, or move it to the
card). The search page uses the same cards (`views/search.rs:108`): check it too.

### 2.5 Playlist title stuck in edit mode (`6.png`)
**User:** a caret stays in the title "test" and cannot be dismissed.

**Cause:** the title is a `gtk::EditableLabel` (`playlist_detail.rs:132`). It leaves edit mode on Enter, Escape, or when it **loses
focus**, but clicking empty space does not move keyboard focus in GTK, so it never loses it. It may also receive the page's initial focus.

**Change:** keep inline renaming, but:
- add a `GestureClick` (capture phase) on the page root that, when a click lands outside the editable label while it is editing, calls
  `name.stop_editing(true)` (commit; decided: matches file-manager behavior, Escape still reverts);
- make sure the label is not the initial focus of the page (set focus to the list or nothing after building the page);
- Escape reverts, Enter commits (already the default; check).
Alternative if this stays fragile: a plain label plus "Rename…" in the ⋮ menu and a double-click on the title opening `dialogs::ask_text`.

### 2.6 Per-track ⋮ button on the album page (`11.png`)
**User:** "I don't see a three-button icon on the album view."

**Cause:** the playlist/queue rows (`table.rs`) have a ⋯ button (shown on hover); the album page rows (`album_detail.rs`, `track_row`) only
have a right-click menu (`track_menu::attach`). The album header does have a ⋮ next to shuffle.

**Change:** add the same ⋯ button to album page rows (end of the row, after the duration, hover/focus-visible like `table.rs`, with
`MORE_W`), opening `track_menu::popup` for that track. Decided: same behavior as the playlist rows (shown on hover and keyboard focus), for consistency. If the user later
wants it always visible, that is a one-line change.

---

## Phase 3: features

### 3.1 Playlist filter as a search icon (`7.png`, `8.png`)
**User:** the search field should be an icon that opens when clicked.

**Change** (`playlist_detail.rs:220`, `filter` `SearchEntry`, `connect_search_changed` at ~347): put a search `ToggleButton`
(`system-search-symbolic`, tooltip "Filter this playlist") next to the sort dropdown, and a `gtk::SearchBar` (or a `Revealer`) holding the entry.
Toggling it on focuses the entry; toggling off or Escape clears the filter and hides it; Ctrl+F on the page opens it. The filter keeps
working as today. Same pattern later for other pages.

### 3.2 Spectrum: match the original plugin (colors, hover readout, grid, keys, bar styles)
**User:** the "classic" colors do not match the original (`10.png`, `13.png` bottom half), and they want the original's features:
**hover to see the note, frequency and level** (`13.png`: a box "784 Hz (G5) / -47.51 dB" at the pointer), adjustable **spacing between
bars**, and **non-bar styles**. `14.png` is the original's settings dialog. The bar count is fine as it is (one bar per semitone, 126 bars;
**do not** add a bars-per-note option). The original's **left and right dB-label columns are not wanted** (the user: different use case,
our spectrum spans the window above the playback bar).

**Source of truth:** the user's own standalone build of the plugin is on disk at `~/Projects/musical_spectrum` (C, GTK3; read only, it
is another project). Port behavior from it, not from memory:
- `src/config.c:38-90`: every option and its default, colors included;
- `src/render.c`: `spectrum_draw_cairo_static` (keys, octave grid, dB grid, hover octave grid), `spectrum_draw_cairo_bars` (gaps,
  spacing, LED, fill), `spectrum_draw_cairo` (solid style), `spectrum_draw_peaks`, `spectrum_draw_labels_freq` / `_db`,
  `spectrum_bar_width_get`, `get_align_pos`, `spectrum_draw_tooltip`, `spectrum_get_render_ctx`;
- `src/utils.c:95-130` (`get_num_notes`, `create_frequency_table`), `src/draw_utils.c` (gradient pattern, vertical or horizontal),
  `src/main.c:33` (`spectrum_notes`, names "C0" … with sharps), `main.c:197-220` (enter/leave/motion).
- Constants: `DB_GRID_DISTANCE = 10` dB. **Do not port `TOP_EXTRA_SPACE`** (10 px left empty above 0 dB): bars and peaks are clamped to
  `amp_max_db` in both programs (`spectrum_band_set` in the original, `bars()`/`peaks()` clamp to 0..1 in ours), so nothing is ever drawn
  there. The user asked to keep the full height; the 0 dB grid line sits at the top edge (draw it at y = 0.5 so it is visible).

**Correction to the earlier measurement of `10.png`:** the gray columns there are not a gray background. They are the **white keys**:
the original fills, behind each *natural* note (C D E F G A B), a column `note_width - 1` wide in the white-key color `#282828`
(`10240/65535`), on a **black** background. Black keys (sharps) are off by default. So our classic `background = "#000000"` was right.

**What the original does that we do not** (our draw function is `ui/spectrum.rs:95-145`; it only paints the background, gradient bars and
one-color peaks):

| Feature (original option) | Default in the original | Ours today |
|---|---|---|
| White keys / black keys columns behind the bars | white on (`#282828`), black off (`#000000`) | none |
| Horizontal grid every 10 dB (`#555555`) | on | none (`colors.grid` is defined but never drawn) |
| Vertical grid at every C (octave boundary, `#555555`) | on | none |
| Octave grid on hover (red `#A40000` lines one octave apart, aligned to the hovered note) | off | none |
| Hover readout: frequency of the band under the pointer, its note name, the bar's level in dB, in a box near the pointer, clamped inside the spectrum | on | none |
| Peaks in the **gradient** color (one fixed color only if "Peaks color" is ticked) | gradient | always one fixed color `#A40000` |
| Gaps: 1 px between bars (only if bar width > 1) | on | on (same) |
| Spacing: 1 px more on each side of a bar (only if bar width > 4) | on | none |
| Bar width: Auto (width / bands, clamped 2–100) or a fixed px; with a fixed width the spectrum is narrower and aligned left/center/right | auto, center | auto |
| LED style: bars drawn as horizontal segments every 2 px | off | none |
| Fill: filled bars or outlines only | filled | filled |
| Solid style: one band per pixel drawn as a **line** (or a filled area under it), not bars | musical | `style = "solid"` exists but is drawn as 1-px bars |
| Gradient orientation vertical or horizontal | vertical | vertical |
| Note labels (bottom/top): octave names "C4" on each C at full alpha, natural notes at 75 %, sharps at 50 %, each only if it fits | bottom on | none |
| dB labels left/right | on | **not wanted** |
| Custom gradient colors and the other colors | editable | theme or classic |
| Channels, fonts, max height, vertical align | — | not needed now |

**Plan.** Most of the logic is pure math; put it in `crates/melatonin-audio/src/spectrum.rs` (next to `frequency_table`) or a new
`spectrum_layout.rs` there, with unit tests, and keep `ui/spectrum.rs` to drawing and events.

1. **Layout (pure, tested).** `fn layout(width: f64, bands: usize, opts) -> Layout { x0, band_w, bar_offset, bar_w, total_w }` reproducing
   `spectrum_bar_width_get` + `get_align_pos` + the gap/spacing rules of `spectrum_draw_cairo_bars`: auto width = `width / bands`; gap 1 px when
   `gaps` and `band_w > 1`; spacing 1 px each side when `spacing` and the remaining bar width > 4. The user asked for **adjustable** spacing:
   use `gap_px` (pixels between bars, 0–8, default 1, replacing the effect of `gaps`) and keep `gaps` as the on/off switch the menu already
   has, so existing configs keep working. Tests: 126 bands in 1669 px; gap 0/1/3; a fixed bar width with left/center/right alignment;
   very narrow widths (bars never < 1 px).
2. **Hover readout (pure part tested).** `fn hover(layout, x, note_min, note_max) -> Option<(band, note)>`, `fn note_name(note) -> String`
   ("C0", "C#0", … "A4" at 57, "G5" at 67, up to note 143), and the text `format!("{:.0} Hz ({})\n{:.2} dB", freq, name, db)` where
   `db = bar_value + amp_min_db`, or `"-inf dB"` when the bar is empty, exactly like `spectrum_draw_tooltip`. Test: note 67 at 440 Hz pitch →
   "784 Hz (G5)". In the UI: `gtk::EventControllerMotion` on the drawing area stores the pointer and requests redraws; the box is drawn
   in cairo after the bars (it must update live while the music plays, which a GTK tooltip cannot do), offset +20 px from the pointer, clamped
   inside the area, with a 2 px border in the text color on the background color. Leave removes it. Font: the theme's small font (Pango), not
   hardcoded.
3. **Static layer.** In this order, like the original: background; white/black key columns (`note % 12` in {0,2,4,5,7,9,11} is white);
   vertical octave lines at each C; horizontal lines every 10 dB from `amp_max_db` (top edge) down to `amp_min_db`
   (bottom edge), over the full height as today; then the hover octave grid. Each part has a
   config switch. Draw the static layer into a cached `cairo::ImageSurface` and redraw it only on resize or a config/theme change, so the
   per-frame cost stays as it is.
4. **Bars and styles.** Musical bars with the layout above; `led = true` draws 1-px horizontal segments every 2 px; `fill = false` strokes
   outlines; `style = "solid"` draws the polyline through every band (antialiased), filled down to the bottom when `fill`. Peaks: 1-px line per
   band, in the gradient (set the same `LinearGradient` as source) unless `peak_color` is on. Gradient orientation vertical (default) or
   horizontal.
5. **Colors.** Extend the spectrum palette (`theme.rs` `SpectrumColors`, the theme files, `themes/spectrum-classic.toml`) with
   `white_keys`, `black_keys`, `vgrid`, `hgrid` (rename the existing `grid` only if not serialized in user themes; otherwise keep `grid`
   as hgrid and add `vgrid`), `ogrid`, `text`, and make `peak` optional ("use the gradient"). Classic = the original's defaults:
   background `#000000`, text `#FFFFFF`, white keys `#282828`, black keys `#000000`, grids `#555555`, octave grid `#A40000`, peaks gradient
   (fixed `#A40000` when `peak_color` is on), gradient as today (it already matches: verified from `10.png`). Theme schemes take these
   from the theme; give every built-in theme sensible values (subtle keys, grid near the background), and keep user theme files valid
   (new fields need serde defaults; `deny_unknown_fields` is on, so adding fields is fine but removing is not).
6. **Config** (`[spectrum]`, each with struct field, `Default`, commented entry in `default_config.toml`; names follow the original's
   where possible): `white_keys = true`, `black_keys = false`, `hgrid = true`, `vgrid = true`, `octave_grid_on_hover = false`,
   `tooltip = true`, `note_labels = "none" | "bottom" | "top"` (default `"none"`: our spectrum is short; the user can turn them on),
   `gap_px = 1`, `spacing = false` (default off for us, because our bars are wide; say so in the comment), `bar_width = 0` (0 = auto),
   `alignment = "center"`, `led = false`, `fill = true`, `gradient_orientation = "vertical"`, `peak_color = false`.
   `style = "musical" | "solid"` exists.
7. **Menu.** The right-click menu (`ui/spectrum.rs:184-256`) grows sections: *Style* (Bars / Line / Filled line; LED), *Bars* (Gaps;
   spacing 0/1/2/3 px; bar width Auto), *Background* (White keys, Black keys, Grid, Octave lines on hover), *Labels* (None/Bottom/Top),
   *Hover readout*, plus the existing Colors / Peaks / Height. Every item writes the override file through the existing action setup and
   `sync_menu_state`. A full settings page (like `14.png`) can come later; the menu covers the common switches.
8. **Tests:** layout, hover, note names, gridline positions (`fn db_lines(amp_min, amp_max, height) -> Vec<(f64 y, i32 db)>`), the config
   defaults test, the classic palette test at `theme.rs:677`. Then look at it: classic scheme next to `13.png`, hover over a bar, each
   style and spacing, with a playing track.

---

## Phase 4: audio bug — loud white noise on the left channel at a track change

**Report:** in playlist "test", when track 4 ends and track 5 starts (gapless), there is loud white noise on the left side.

**Files** (read only):
- track 4: `~/Nextcloud/Documents/Music/albums/And And & AKMTE - 426 Split EP/01 And And - 426 残忍な殺害.flac`
- track 5: `~/Nextcloud/Documents/Music/albums/Artemas - getting up to no good/Artemas - getting up to no good - 01 - you're always on my mind.flac`

| | Track 4 | Track 5 |
|---|---|---|
| Codec | FLAC | FLAC |
| Channels | 2 (FL, FR) | 2 (FL, FR) |
| Rate | 44100 | 44100 |
| **Bit depth** | **24** | **16** |
| ReplayGain/R128 tags | none | none |

The only difference is the **sample format, 24 → 16 bit**. ReplayGain is off and bit-perfect is off, so the main path is: `playbin` (flags
`audio+soft-volume`) → our `audio-filter` bin (`engine.rs:394-470`: optional rgvolume/rglimiter, then a `tee`; branch 1 is the playback
output, branch 2 is `queue(leaky) ! audioconvert ! F32 ! appsink` for the spectrum) → playsink's own convert/volume → `audio-sink`
(`pipewiresink` from `engine.rs:548`, or a device element).

**Most likely cause:** nothing in our main path fixes the sample format, so on the gapless switch the new caps (S16) travel all the way to the sink, which
must renegotiate mid-stream. If the sink (pipewiresink, or the PipeWire stream behind it) keeps the old format for some buffers, 16-bit
stereo data is read as 24-in-32-bit samples: full-scale noise, and with the frame size halved the garbage lands mostly on one channel.
This is a known weak spot of mid-stream renegotiation in PipeWire's GStreamer sink.

**Plan:**
1. **Reproduce in a test** (`crates/melatonin-audio/tests/`, next to `gapless.rs`): make a 24-bit FLAC (a sine) then a 16-bit FLAC with
   the testkit (check that `Encoded`/`TinyFlac` can set bit depth; add it if not), play them gaplessly with a sink override that records
   what reaches the sink: the caps events and the samples (an `appsink`, or a bin with a pad probe). Assert:
   (a) after the fix, the sink sees **one** caps (one format) for the whole session, and (b) the samples around the boundary are the
   expected sines (no full-scale values; RMS of the second track matches its sine). Run it before the fix to see whether caps change.
2. **Fix (non-bit-perfect only):** end the playback branch of the filter bin with `audioconvert ! capsfilter caps="audio/x-raw,format=F32LE"`
   (put it **before** the `tee`, so the spectrum branch gets F32 as well and its own convert becomes a no-op). F32 holds 24-bit samples
   exactly, and soft volume works in float. Do not fix the rate here (resampling every 48 kHz file would be a quality change); a rate
   change still renegotiates. If the test shows rate changes also break, open a follow-up and tell the user.
3. **Bit-perfect mode** must stay untouched (no conversion). There a format change is unavoidable: on a format or rate change at a gapless
   boundary, it is safer to do a short, clean restart of the output (drain, set the new caps, continue) than to let the sink guess. Note it in
   ARCHITECTURE §11 if you do not implement it now.
4. Check that the waveform/spectrum and `latency_ns` logic still work, and run the existing `gapless.rs` and `formats.rs` tests.
5. Ask the user to listen to tracks 4→5 again; also try 16 → 24 (reverse order) and a 44.1 → 48 kHz pair.

Add a row to ARCHITECTURE §11: "Gapless switch between files of different sample formats → noise | the playback branch converts to F32
before the sink, so the sink format never changes".

---

## Suggested order and size

1. Phase 1 (1.1–1.6): do 1.6 step 1 (one home per setting) before 1.3, and 1.3 before the rest of 1.6. 1.3 and 1.6 are the biggest (settings UI, forced re-read, editor value lists); the rest is small. All testable.
2. Phase 2 (2.1–2.6): the shared `table.rs` fix fixes both Queue and playlists; `playbar.rs` to a `CenterBox`; CSS fixes.
3. Phase 4 (the noise) before Phase 3 if time is short: the user hears it.
4. Phase 3 (search icon, then the spectrum; the spectrum is the largest single item, split it along its numbered steps).

Keep `docs/TAGGING_PLAN.md` and ARCHITECTURE §11 current as you go, and update the `STATUS:` headers of the modules you touch.
