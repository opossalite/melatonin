# Tagging, artwork, verification and ReplayGain: implementation plan

The requirements are in `docs/TAGGING_SPEC.md` (cited below as "TS §n"). This plan turns them into ordered tasks, and the
user's decisions in §0 override the spec where they differ. Work through the phases in order. Within a phase, do the
tasks in order unless a task says otherwise. Each task lists its files, its steps, its tests and a **Done when**. Tick
each task (⬜ → ✅) and update the `STATUS:` header of each module you touch, exactly as in `IMPLEMENTATION_PLAN.md`.

Paths are relative to `crates/`, and `ui/` means `melatonin-app/src/ui/`. Read `AGENTS.md` first. T0.1 changes two of
its hard rules, and nothing in this plan may write to an audio or image file before T0.1 is done.

**Prerequisite:** finish the open Phase 10 items in `IMPLEMENTATION_PLAN.md` first, or at least don't leave them
half-done in files this plan also touches (`table.rs`, `album_detail.rs`, `settings.rs`).


## Implementation status (2026-12-12)

The whole backend is built and tested. What is left is **UI and profiles**. ✅ = done, 🟡 = partly done (see the
note under the task), ⬜ = not started. **Read this before starting.**

What exists (`cargo test --workspace`):

- `melatonin-core`: `tagmodel`, `tagedit` (EditOp, `apply`, `diff`, shared-value states, external-art ops),
  `verify_model` (statuses, `VerifyRecord`, album summary), `tag_labels`, `issues` (detection + badge state),
  `replaygain` (`rg_ops`), `grouping` (singles, `AlbumKind`), `fs_safety` (`replace_verified` and friends), config
  keys `[tag_editor]`, `[verification]` and the singles keys in `[library]`.
- `melatonin-tagedit`: read/write for FLAC, MP3, MP4, Ogg Vorbis, Opus and WavPack; payload digests; decoded
  comparison and the FLAC MD5 check; the safe save pipeline (`save_file`, `save_batch`, `apply_external_art`);
  capability matrix (`docs/TAG_FORMATS.md`).
- `melatonin-audio::loudness`: EBU R128 analysis (track and album).
- `melatonin-storage`: migration v2; `verification.rs` (records, due query, album integrity); `issues.rs`;
  `albums.kind`.
- `melatonin-library`: Opus R128 gains and MP4 raw tags are read; `regroup_library` stores issues;
  `rescan_paths_forced`.
- `melatonin-service`: threads `melatonin-verify` and `melatonin-tagedit`; `LibraryCommand::RescanPaths`;
  commands `TagEditCommand::{Open, Save, AnalyzeReplayGain}` and `VerifyCommand::{Library, Album, Tracks,
  AcceptBaseline, Cancel}`; events `TagEditOpened`, `TagSaveProgress`, `TagSaveFinished`, `ReplayGainProgress`,
  `ReplayGainAnalyzed`, `VerifyProgress`, `VerifyFinished`.

Findings from the round-trip gate (T1.5), pinned by tests and documented in `TAG_FORMATS.md`: lofty upper-cases
`TRACKNUMBER`/`DISCNUMBER`; MP4 tags stored per track (`trak.udta`, GStreamer's mp4mux) make a file read-only;
lofty's Strict mode rejects common harmless things, so reads are lenient and a Strict failure only sets
`FileTags::preservation_warning` (the preview must show it); ID3v2.3 files stay v2.3.

How to use the backend from the UI:

- Open: `handle.tagedit(TagEditCommand::Open { request, paths })` → `Event::TagEditOpened` (tags, payload baseline,
  last verification record per file).
- Edit: build `EditOp`s; `tagedit::apply(&tags, &ops)` gives the result for the preview, `tagedit::diff` the changes.
- Save: `TagEditCommand::Save { request, jobs: Vec<FileJob>, external }`; pass each file's `baseline` back. Progress
  arrives as `TagSaveProgress`; the end as `TagSaveFinished` with one `FileReport` per file. The worker stores
  verification records and asks the library to re-read the files.
- ReplayGain: `AnalyzeReplayGain` → `ReplayGainAnalyzed`; then `replaygain::rg_ops(&tags, track, album, opts)`
  gives ops to stage with the other edits.
- Integrity: `handle.verify(VerifyCommand::Library)` etc.; read results with `Db::verification`,
  `verifications_for_album`, `album_integrity`; badge with `issues::album_badge_state`.
- `formats::read` and `payload::extract` are blocking: never call them on the UI thread.

Still to do (see the notes under each task): T0.3 rest, T1.6 (a dedicated read-only dialog; the editor's Raw page
covers it), T2.6 (integrity details beyond the badge), T5.5 external artwork files, Extract and sync, T6.4, T7.2/T7.3, T8. T7.1 is done: `libraries[].lyrics_dirs` are searched by `resolve_local_all_in` and
`libraries[].playlist_dirs` are playlist roots. The WavPack MD5 check also remains. **Everything under `ui/` was
written without seeing it on screen: the app starts and scans without errors, but open the editor and look.**

---

## 0. Decisions (2026-12-12, from the user)

| # | Topic | Decision |
|---|---|---|
| D1 | Hard rules | Audio and image files in the library may be changed only by `melatonin-tagedit`, only after the user pressed Save and confirmed the preview, and only through `AppFs::replace_verified` / `AppFs::create_library_file` / `AppFs::trash_library_file` (T3.1). |
| D2 | Hard links | A file with a link count > 1 is listed as "will be skipped (hard-linked)" in the preview and is never written. Symlinks are resolved and the target is edited. |
| D3 | Modification time | Setting `tag_editor.preserve_mtime`, default `false`. When it is on, the service rescans the saved paths explicitly, because the scanner's size + mtime check could miss the change. |
| D4 | External artwork | External image files (`cover.jpg`, `folder.png`, …) are artwork entries like embedded pictures: they can be added, replaced and removed. Replacing uses the temp-copy + verify flow. Removing moves the file to the desktop Trash; it is never unlinked. |
| D5 | Baseline outside the editor | The first verification stores a SHA-256 of the encoded audio payload as the baseline. Later checks do a full decode, check the embedded checksum when there is one, and compare the payload digest with the baseline. |
| D6 | Background verification | On by default and resource-light (one file at a time, idle I/O priority, pauses during scans). It runs every `verification.interval_days` (default 30) and also when a file's size or mtime changed. Manual verification is always available and defaults to **the whole library**; "Verify album" also exists. |
| D7 | Libraries | A library is a named set of roots with one metadata profile, its own playlist and lyrics folders, and per-folder profile overrides. It is editable in Settings, and **every setting also exists in the config file**: the UI writes the same keys through `config::write_override`. `library.roots` keeps working. All libraries still show merged in the Albums tab. |
| D8 | Default profile | It reproduces today's grouping exactly. Upgrading must regroup nothing (golden test in T4.3). |
| D9 | Tracks without ALBUM | They group per folder, as today, **unless** the folder's tracks have conflicting album tags, or the folder name matches `singles_folder_names` (default `["singles", "single", "misc", "loose"]`, case-insensitive). In those cases each untagged track becomes a **single**. Both rules are configurable per profile. The Albums tab gets an All / Albums / Singles / Issues filter. |
| D10 | Release type | A release whose `RELEASETYPE` (or `MUSICBRAINZ_ALBUMTYPE`, `TXXX:MusicBrainz Album Type`, `----:com.apple.iTunes:MusicBrainz Album Type`) contains `single` is a single. This is a default profile rule (`single_release_types = ["single"]`). |
| D11 | Signature matching | Signature values are compared with `text::fold` (case and whitespace insensitive) for grouping only; nothing is written. A track missing a *secondary* signature field joins its group when only one group in its folder fits, and raises an issue. |
| D12 | Issues UI | Album cards get a small clickable badge, which opens a popover listing the issues. The album page gets an info bar. The Albums tab gets an "Issues" filter. Tag issues and audio-integrity problems share the badge and the info bar, in separate sections with different icons. After a scan or a verification run, a single summary toast is shown, never one per album. |
| D13 | Editor | A separate window (`ui/tagedit/`). It opens from "Edit tags…" in the album page header and in the track menu (`track_menu::standard_entries`). One editor window at a time; opening another asks first if there are unsaved changes. |
| D14 | Loudness | GStreamer decode + the `ebur128` crate. Album loudness is gated over all tracks together (`EbuR128::loudness_global_multiple`); it is not an average. |
| D15 | ReplayGain tags | Also write `REPLAYGAIN_REFERENCE_LOUDNESS = "-18.00 LUFS"` (not for Opus). ReplayGain analysis results are **staged tag edits**: they appear in the same preview and are saved with the other changes in one Save. |
| D16 | Mersik | Port `verify`, `replaygain` and `tags` (the editor's raw view covers `tags`). `analyze`, `same` and `patina` are listed in Phase T8 as future work. No external programs (`flac`, `wavpack`, `ffmpeg`) are needed: everything goes through GStreamer and Rust crates. |
| D17 | ID3 version | Keep each MP3's ID3v2 version (v2.3 stays v2.3: `WriteOptions::use_id3v23`). ID3v2.2 tags are upgraded to v2.4 only with a preview warning. ID3v1 and APE tags on MP3s are left alone unless the user edits them. |
| D18 | Identifier spelling | When writing an identifier that already exists with different capitalisation in that file (`replaygain_track_gain` vs `REPLAYGAIN_TRACK_GAIN`), reuse the existing spelling. New identifiers use the profile's mapping. Nothing is ever renamed or re-cased without an explicit edit. |
| D19 | Lyrics | Lyrics editing stays out of scope (TS §11.3). Saved lyrics overrides stay read-only. |

---

## 1. Architecture overview

```
melatonin-core      (no GTK/GStreamer/SQLite/lofty)
  tagmodel.rs       FileTags, TagBlock, NativeEntry, NativePicture, ArtworkEntry: the native, format-faithful model
  tagedit.rs        EditOp, EditSession, mixed values, apply(), preview diff: pure logic, heavily tested
  numbering.rs      automatic numbering from an order + profile
  profile.rs        Profile, LibraryDef, field mappings, profile resolution for a path
  tag_labels.rs     native identifier → human label table
  verify_model.rs   VerifyStatus, VerifyRecord, AlbumIntegrity summary
  issues.rs         AlbumIssue detection (pure)
  fs_safety.rs      + library roots, replace_verified, create_library_file, trash_library_file
  grouping.rs       + profiles, singles, signatures

melatonin-tagedit   NEW crate: everything that reads/writes tag structures or audio payloads
  formats/{flac,mp3,mp4,ogg,wavpack}.rs   read FileTags with lofty native types; write ops onto a temp copy
  capabilities.rs   capability matrix (code), mirrored in docs/TAG_FORMATS.md
  payload/{flac,mp3,mp4,ogg,wavpack}.rs   encoded-audio payload extraction (read-only parsers)
  verify.rs         payload compare, decoded compare (GStreamer), embedded checksums, digest
  save.rs           the per-file save pipeline (TS §7.3), batch runner
  pictures.rs       image sniffing (mime, dimensions) and SHA-256

melatonin-audio     + loudness.rs (ReplayGain 2.0 analysis), + decode.rs (shared "decode to buffers" helper)
melatonin-storage   + migration v2: verification, album_issues, albums.kind
melatonin-library   + profile-aware scan/grouping, MP4 raw tags, Opus R128 read
melatonin-service   + tagedit.rs (editor sessions, save jobs), verify.rs (background verifier), events
melatonin-app       + ui/tagedit/ (editor window), Libraries settings page, badges/filters/info bars
```

Data flow for a save: UI edits a staged `EditSession` (core, pure) → `TagEditCommand::Save` → service worker →
`tagedit::save::save_batch` → for each file `AppFs::replace_verified(original, write_closure, verify_closure)` →
per-file `FileReport` events → UI report dialog → the service rescans the saved paths and updates verification records.

Rules that follow from the existing hard rules:
- The UI thread never reads tags or audio. Everything goes through `TagEditCommand`s and `Event`s (rule 5).
- `melatonin-core` stays free of lofty and GStreamer: the core model types are plain data, and `melatonin-tagedit`
  converts between them and lofty (rule 9).
- `lofty` write APIs (`save_to`, `save_to_path`, `remove_from`, `remove_from_path`) are banned in `clippy.toml` and
  allowed (`#[allow(clippy::disallowed_methods)]`) **only** in `melatonin-tagedit/src/formats/*.rs` and in tests (T0.1).

---

## Phase T0: Rules, scaffolding and prerequisite fixes

- ✅ **T0.1 Rewrite the hard rules (D1).**
  - `AGENTS.md`:
    - Rule 1 becomes: "Never modify user music or image files, except through `melatonin-tagedit`'s save pipeline, after
      an explicit Save confirmed in the preview (see `docs/TAGGING_PLAN.md`). All filesystem mutation still goes
      through `AppFs`."
    - Rule 3 becomes: "lofty write APIs are allowed only in `melatonin-tagedit/src/formats/` and only on a temp copy
      made by `AppFs::replace_verified`."
    - Add to the read order: "for tagging work, `docs/TAGGING_PLAN.md`".
  - `Specification.md` §18: replace the paragraph "The application must not edit tags…" with the D1 rule, a
    reference to `TAGGING_SPEC.md` §7–8, and the sentence: "Audio streams are never re-encoded; a file is replaced
    only after its audio payload was verified identical."
  - `docs/ARCHITECTURE.md`: add `melatonin-tagedit` to the crate map, and add a "Tag editing" section with the data
    flow from §1 above.
  - `clippy.toml`: add `lofty::file::AudioFile::save_to`, `lofty::tag::TagExt::save_to`,
    `lofty::tag::TagExt::save_to_path`, `lofty::tag::TagExt::remove_from`, `lofty::tag::TagExt::remove_from_path`,
    `lofty::tag::Tag::save_to`, `lofty::tag::Tag::save_to_path` with reason "only melatonin-tagedit/src/formats (see
    TAGGING_PLAN)". Check each path compiles as a disallowed-method path; clippy warns about unknown paths.
  - `melatonin-service/src/safety_tests.rs` (existing): keep it passing. It proves that playback/scan never write.
  - **Done when:** docs updated, clippy passes, and a deliberate `save_to_path` call in a scratch test outside
    `formats/` is rejected by clippy (then remove that call).

- ✅ **T0.2 New crate `melatonin-tagedit`.**
  - `cargo new --lib crates/melatonin-tagedit`. Dependencies: `melatonin-core`, `melatonin-audio` (decode helper),
    `lofty` (same version as the library crate), `ogg_pager` (same version lofty uses, 0.8), `sha2`, `thiserror`,
    `tracing`, `gstreamer` (+ `gstreamer-app`, `gstreamer-audio`). Dev: `tempfile`, `melatonin-testkit`.
  - `melatonin-core`: add the `trash` crate (freedesktop Trash, pure Rust) for `AppFs::trash_library_file`. This is
    allowed in core: it is filesystem code, not GTK, GStreamer, SQLite or network.
  - `melatonin-audio`: add `ebur128`.
  - Error type `TagEditError` (thiserror) with variants used later: `Io`, `Unsupported { format, what }`,
    `Parse(String)`, `HardLinked`, `AudioChanged`, `VerifyFailed(String)`, `WriteFailed(String)`, `Cancelled`.
  - **Done when:** the workspace builds and clippy is clean.

- 🟡 **T0.3 Test fixtures for tagging (`melatonin-testkit`).** Everything later depends on good fixtures.
  - `Encoded` (existing) already makes real FLAC/MP3/M4A/Vorbis/Opus/WavPack files with GStreamer. Add:
    - `Encoded::write_with(path, secs, &[(gst tag, value)], pictures: &[(PictureType, mime, bytes, description)])`
      where GStreamer can embed images (FLAC/Vorbis/Opus via `image` tags); for the others, use the builders below.
    - The FLAC builder (existing): multiple PICTURE blocks with types and descriptions; arbitrary Vorbis comments
      including lower-case and mixed-case keys, duplicate keys and duplicate values; a SEEKTABLE, an APPLICATION
      block and a CUESHEET block (unknown-block preservation).
    - The ID3 builder (existing): choose v2.3 or v2.4; `APIC` frames (several, with descriptions), `COMM`, `USLT`,
      `TXXX` (mixed case descriptions), `POPM`, `PRIV`, `UFID`, and one frame with an unknown id (`XYZW`) whose body is
      random bytes; an optional ID3v1 tag and an optional APEv2 tag at the end.
  - `corrupt(path, offset_from_audio_start, byte)` flips one byte inside the audio payload. Find the payload start
    with the same parsers as T2.1 once they exist; until then, use a fixed offset past the metadata.
  - `fixtures_dir()`: write the generated files to a temp dir per test. Never commit binary fixtures unless an
    encoder can't make them. If a GStreamer encoder is missing, the test must skip with a message, like
    `tests/formats.rs` does today.
  - **Done when:** a test generates every fixture kind and `lofty` reads each one back.
  - *Status:* `TinyFlac` has `picture(...)` and `raw_block(...)`. `TinyMp3` has `v23()`, `raw_frame`, `apic`,
    `id3v1` and `mpeg_frames`. `noise_png` exists. `Encoded` writes MP4 tags at movie level (`moov.udta`), and
    `write_track_level_mp4_tags` makes the read-only case. Not done: the `Encoded::write_with` pictures,
    COMM/USLT/POPM/UFID builders, APEv2 on MP3, and `corrupt()`.
- ✅ **T0.4 Prerequisite reader fixes (`melatonin-library/src/metadata.rs`).**
  - **Opus R128.** Read `R128_TRACK_GAIN` and `R128_ALBUM_GAIN`: signed Q7.8 integers in 1/256 dB, relative to
    −23 LUFS. Convert to ReplayGain 2.0 dB with `value / 256.0 + 5.0`. Use them only when no `REPLAYGAIN_*` tags are
    present, because GStreamer's `opusdec` already applies the OpusHead output gain. Add pure `parse_r128(&str) ->
    Option<f64>` with tests (`"-1280"` → 0.0 dB, `"256"` → 6.0, junk → None).
  - **MP4 raw tags.** `capture_native_tags` has no `FileType::Mp4` branch. Add one: fourcc atoms keyed by their
    4-char id (`©nam`, `aART`, …; keep `©` as U+00A9), freeform atoms as `----:<mean>:<name>`, `trkn`/`disk` as
    `"n/total"`. Raw keys stay upper-cased as today, so `----:COM.APPLE.ITUNES:REPLAYGAIN_TRACK_GAIN` is the form
    grouping and lookups use.
  - Tests in `metadata.rs` and `tests/formats.rs`.
  - **Done when:** Opus files with only R128 tags get a `track_gain_db`, and M4A raw tags appear.

---

## Phase T1: Native read model and capabilities (read-only, no writing yet)

- ✅ **T1.1 Core model (`melatonin-core/src/tagmodel.rs`).** These are plain serde types, also the future JSON
  interchange format (TS §12).
  ```rust
  pub enum AudioFormat { Flac, Mp3, Mp4, OggVorbis, Opus, WavPack }
  pub enum TagKind { Vorbis, Id3v2 { minor: u8 /*2,3,4*/ }, Id3v1, Ape, Mp4Ilst }
  pub struct FileTags { pub format: AudioFormat, pub blocks: Vec<TagBlock>, pub external_art: Vec<ArtworkEntry> }
  pub struct TagBlock { pub kind: TagKind, pub entries: Vec<NativeEntry>, pub pictures: Vec<NativePicture>, pub editable: bool }
  pub struct NativeEntry {
      pub id: String,              // EXACT spelling: "TIT2", "TXXX:Mood", "COMM:eng:desc", "©nam", "----:com.apple.iTunes:ISRC", "Artist" (APE), "artist" (Vorbis, case kept)
      pub values: Vec<NativeValue>,// order as stored; duplicates kept
      pub editable: bool,          // false for binary/unknown frames, shown read-only
  }
  pub enum NativeValue { Text(String), Binary { len: usize, sha256: String }, Pair { n: u32, total: Option<u32> } /* trkn/disk */ , Bool(bool), Int(i64) }
  pub struct NativePicture { pub index: usize, pub pic_type: u8 /* ID3/FLAC picture type 0..=20 */, pub mime: String,
      pub description: String, pub width: Option<u32>, pub height: Option<u32>, pub len: usize, pub sha256: String }
  pub struct ArtworkEntry { pub path: PathBuf, pub len: u64, pub sha256: String, pub mime: String, pub width: Option<u32>, pub height: Option<u32> }
  ```
  - Vorbis: one `NativeEntry` per distinct key spelling, with every value. Keep the original field order in a
    separate `order: Vec<(usize /*entry*/, usize /*value*/)>` on `TagBlock`, so a round trip can keep the order.
  - ID3v2 multi-value text frames (v2.4 NUL-separated): one entry, several values.
  - Picture bytes are **not** stored in the model, only their SHA-256. `melatonin-tagedit` reads bytes on demand.
  - Tests: serde round trip, and `FileTags::entry(&self, kind, id)` lookups.
  - **Done when:** types compile with docs and tests.

- ✅ **T1.2 Readers (`melatonin-tagedit/src/formats/*.rs`).** `pub fn read(path: &Path) -> Result<FileTags>`.
  - Open with lofty's **format-specific** types (`FlacFile`, `MpegFile`, `Mp4File`, `VorbisFile`, `OpusFile`,
    `WavPackFile`). Use `ParseOptions::new().implicit_conversions(false).parsing_mode(ParsingMode::Relaxed)
    .read_cover_art(true)`. With conversions on, lofty turns `TRACKNUMBER=03/12` into numbers and upper-cases the
    key. Check this with a test.
  - Never use lofty's generic `Tag`/`ItemKey` here: it loses native ids.
  - ID3v2: each `Frame` variant maps to an id string:
    - text frame → `TIT2`;
    - `UserText` → `TXXX:<description>`;
    - `Comment` → `COMM:<lang>:<description>`;
    - `UnsynchronizedText` → `USLT:<lang>:<description>`;
    - `UserUrl` → `WXXX:<description>`;
    - `Url` → `WOAR` and similar;
    - `Popularimeter` → `POPM:<email>`, shown as text `rating=…, counter=…`, read-only;
    - `Private` / `UniqueFileIdentifier` / `Binary` / any other → `editable: false`, `NativeValue::Binary`.
  - MP4: fourcc and freeform ids; `trkn`/`disk` as `Pair`; `cpil`/`pgap` as `Bool`; integer atoms as `Int`; anything
    with an unknown data type as `Binary`, read-only.
  - Pictures: type, mime, description, size, SHA-256 and dimensions. Sniff dimensions from the bytes (`pictures.rs`:
    read PNG IHDR, JPEG SOF0/SOF2, WebP and GIF headers; no full image decode).
  - External artwork: files in the album directory (`grouping::album_dir`) that match the profile's
    `external_artwork_patterns` (T4.1; until then, use `library.cover_names` × `cover_extensions`).
  - Tests per format using T0.3 fixtures: exact ids, case kept, duplicates kept, pictures listed with correct
    hashes, unknown frames present and read-only.
  - **Done when:** every format reads into `FileTags` and the tests pass.

- ✅ **T1.3 Labels (`melatonin-core/src/tag_labels.rs`).**
  - Contents: `pub fn label(kind: &TagKind, id: &str) -> Option<&'static str>`, a static table of about 80 common
    ids per kind (TS §3.2 table plus Vorbis/APE names such as `ALBUMARTIST` → "Album artist").
  - Lookups are case-insensitive for Vorbis and APE, and exact for ID3 and MP4.
  - Picture types 0–20 get their names ("Front cover", …).
  - Test: a few lookups, and an unknown id returns `None`.
  - **Done when:** the table and tests are in place.

- ✅ **T1.4 Capability matrix (`melatonin-tagedit/src/capabilities.rs` + `docs/TAG_FORMATS.md`).**
  - Code: `pub fn capabilities(f: AudioFormat, k: &TagKind) -> Capabilities` returning a struct with these booleans
    and enums: `arbitrary_ids`, `multi_value`, `duplicate_values`, `case_preserved`, `unknown_preserved`, `pictures`,
    `multiple_pictures`, `picture_descriptions`, `picture_types`, `embedded_audio_checksum` (FLAC MD5; WavPack MD5
    when present), and `numbering`. `numbering` is a `NumberingRepr` enum: `VorbisText`, `Id3Text` (`"3/12"`),
    `Mp4Pair` (no text, no leading zeros), `ApeText`. Add `replaygain` (`ReplayGainRepr`: `VorbisTags`, `Id3Txxx`,
    `Mp4Freeform`, `OpusR128`, `ApeTags`) and `editable` (false until T1.5 has proven the round trip).
  - Doc: one table with the same columns and a "limitations" column, for example:
    - MP4 track numbers are binary pairs, so `03` and `02-03` can't be stored in `trkn`.
    - Opus has no peak tags.
    - ID3v2.3 has no multi-value text frames; lofty joins values with `/`, so the editor writes them as separate
      `TXXX`.
  - Test: every `AudioFormat` × its tag kinds returns a value, and a doc test checks that `TAG_FORMATS.md` lists
    every format (read the file in a test and check that the names appear).
  - **Done when:** the matrix code and doc agree.

- ✅ **T1.5 Round-trip gate (preservation spike).** **Most important task in T1.**
  For each format and fixture: copy to a temp dir, read `FileTags`, write it back with **no edits** through the
  format writer stub (lofty `save_to` on the temp file, with T3.3's write options), and read it again. Assert all of
  these:
  - every entry (id spelling, values, order) is equal, and every picture (type, description, SHA-256) is equal;
  - unknown frames, atoms and FLAC blocks (APPLICATION, CUESHEET, SEEKTABLE) are still there;
  - the ID3v2 minor version is unchanged;
  - the audio payload is byte-identical (use T2.1 once it exists; until then, a whole-file compare of the region
    after the metadata).

  Wherever lofty loses something, record it:
  - as a limitation in `TAG_FORMATS.md`;
  - as `editable: false` (whole format) or a preview warning (single structure);
  - in a test named `KNOWN_LIMITATION_<what>` that pins the current behavior.

  Don't work around lofty with hand-written writers in this phase. Note the gap and ask the user.
  - **Done when:** the gate test suite runs for all six formats, and the matrix reflects its results.

- ⬜ **T1.6 Read-only "Tags" view (first user-visible result).**
  - `TagEditCommand::Inspect(PathBuf)` → `Event::TagsInspected { path, tags: FileTags }`.
  - In the track menu, add "Show tags…": a dialog with one expander per `TagBlock`, rows of native id, label and
    values, a pictures section (type, description, size, dimensions) and a "Read-only" badge on non-editable rows.
  - This is the port of mersik `tags` (D16).
  - **Done when:** the dialog shows tags for all formats.

---

## Phase T2: Audio payload, verification and integrity records

- ✅ **T2.1 Payload extractors (`melatonin-tagedit/src/payload/`).** These are read-only parsers. Each exposes:
  ```rust
  pub trait PayloadSource { fn for_each_chunk(&self, path: &Path, f: &mut dyn FnMut(&[u8]) -> ControlFlow<()>) -> Result<PayloadInfo>; }
  pub struct PayloadInfo { pub kind: PayloadKind, pub bytes: u64, pub extra: Vec<u8> /* format facts that must also match */ }
  ```
  Stream in 1 MiB chunks; never load whole files.
  - **FLAC:** skip `fLaC` and every metadata block until the last-block flag; the payload runs from there to EOF,
    minus a trailing ID3v1 (`TAG`, 128 bytes) or APEv2 footer if present. `extra` is the STREAMINFO block body (sample
    rate, channels, bits, total samples, MD5), which must match too.
  - **MP3:** start at the first real frame. Reuse `melatonin-library/src/duration.rs::first_frame`, and move the frame
    header parser into a shared module so both crates use it (`melatonin-tagedit` may depend on
    `melatonin-library`, or move `duration.rs`'s parser to `melatonin-tagedit::payload::mp3` and have the library
    call it; prefer moving it into tagedit only if the dependency direction stays acyclic, otherwise duplicate the
    40-line header parser with a comment). End before ID3v1 (`TAG`), APEv2 (`APETAGEX` footer: read its size field)
    and Lyrics3v2 (`LYRICS200`). The Xing/LAME frame is part of the payload.
  - **WavPack:** the payload is every `wvpk` block from the file start up to the APEv2/ID3v1 tag at the end. Walk
    blocks by their size field (`ckSize + 8`), and stop at the first non-`wvpk` header.
  - **Ogg (Vorbis and Opus):** read pages with `ogg_pager::Page::read`. Skip the header packets: 3 for Vorbis, 2 for
    Opus (`OpusHead`, `OpusTags`), assembled across pages. The payload is every following packet as a
    length-prefixed record (`u32 len` + bytes). `extra` is the identification header packet (`OpusHead` /
    Vorbis id header) plus the absolute granule position of every audio page and the last page. lofty re-pages only
    the header pages, so CRCs and sequence numbers differ legitimately: they are excluded.
    - If granule lists differ but packets are identical, report `StructureChanged`, which leads to the decoded
      comparison (T2.2) instead of a failure.
    - Vorbis setup header (packet 3) must be identical: put it in `extra`.
  - **MP4:** parse boxes: `moov/trak/mdia/minf/stbl` with `stsd`, `stts`, `stsc`, `stsz`/`stz2`, `stco`/`co64`, and
    `edts/elst` if present. Payload = every sample's bytes in sample order, per audio track, read via the chunk
    offsets (offsets change when `moov` grows; sample bytes don't). `extra` = `stsd` + `stts` + `stsc` + `stsz` + `elst`
    bodies (timing and codec config must match). Only handle `mp4a`/`alac`/`fLaC`/`Opus` sample entries; anything
    else is `Unsupported`.
  - `pub fn payload_digest(path) -> Result<(PayloadKind, [u8; 32])>`: SHA-256 over payload chunks then `extra`.
  - `pub fn compare_payloads(a, b) -> Result<PayloadVerdict>` where `PayloadVerdict = Same | Differs { at_byte } |
    StructureChanged | Unsupported`. It streams both files side by side and compares chunk by chunk; it does not
    compare digests.
  - Tests per format:
    - original vs a copy with different tags (made with lofty in the test, or GStreamer re-tagging) → `Same`;
    - a copy with a flipped payload byte (`testkit::corrupt`) → `Differs`;
    - a copy with only a changed STREAMINFO MD5 → `Differs` (in `extra`);
    - an ID3v2 size change on MP3 → `Same`;
    - `moov` grown on MP4 → `Same`.
  - **Done when:** all six formats pass.

- ✅ **T2.2 Decoded comparison (`verify.rs`), the fallback.**
  - Add to `melatonin-audio/src/decode.rs`: `pub fn decode(path, sink: impl FnMut(&AudioInfo, &[u8]) ->
    ControlFlow<()>) -> Result<DecodeSummary>`. It builds `uridecodebin ! appsink` **without** `audioconvert`
    (native format) and uses `sync=false`. Errors on the bus become `DecodeError` with the message. Move
    `waveform.rs`'s pipeline boilerplate into it and reuse it there.
  - `compare_decoded(a, b) -> Result<DecodedVerdict>`: two decode threads feed two bounded channels; compare
    byte-exact, with caps (rate, channels, format) equal and total sample counts equal. Use this only when T2.1 says
    `StructureChanged` or `Unsupported`.
  - Test: a FLAC re-encoded at another compression level (`flacenc quality=0` vs 8) is `Same` decoded but `Differs`
    as payload.
  - **Done when:** the fallback works and is tested.

- ✅ **T2.3 Embedded checksums (port of mersik `verify`).**
  - **FLAC:** decode (T2.2 helper, `flacdec` outputs S8/S16LE/S24_32LE/S32LE) and MD5 the samples the way libFLAC
    does: interleaved, little-endian, signed, `ceil(bits_per_sample / 8)` bytes per sample. So S24_32LE samples are
    truncated to 3 bytes, and 8-bit samples are 1 byte. Compare with STREAMINFO's MD5. An all-zero MD5 means
    "Missing", not a failure.
  - **WavPack:** read the `ID_MD5_CHECKSUM` metadata sub-block (id `0x26`) from the first block. If present, decode
    and MD5 the same way, using the WavPack header's bytes-per-sample. If absent, the result is "Missing".
  - **Other formats:** `NotApplicable`.
  - A decode error anywhere is `Unreadable { message }`.
  - Results: `EmbeddedCheck = Pass | Fail | Missing | NotApplicable | Unreadable(String)`.
  - Tests:
    - a GStreamer-encoded FLAC (has MD5) → Pass;
    - the same file with one payload byte flipped → Fail or Unreadable (frame CRC);
    - a FLAC with the MD5 zeroed → Missing;
    - a FLAC whose STREAMINFO MD5 is altered → Fail;
    - WavPack with and without MD5 (`wavpackenc md5=true/false`).
  - **Done when:** all of the above pass.
  - *Status:* FLAC MD5 done (`verify::embedded_check`). WavPack MD5 not done.
  - *Status:* FLAC MD5 done. WavPack's MD5 block is not checked yet (it is skipped, so WavPack gets `NotApplicable` and a full decode instead).
- ✅ **T2.4 Records (`melatonin-core/src/verify_model.rs` + storage migration v2).**
  - Core types:
    ```rust
    pub enum VerifyStatus { Verified, VerifiedByComparison, Unverified, Failed }   // TS §8.4
    pub enum FailureKind { ChecksumMismatch, AudioDiffers, Unreadable, AudioChangedSinceBaseline }
    pub struct VerifyRecord { pub path: PathBuf, pub checked_at: i64, pub status: VerifyStatus, pub embedded: EmbeddedCheck,
        pub comparison: Option<bool>, pub failure: Option<FailureKind>, pub detail: Option<String>,
        pub digest: Option<[u8;32]>, pub digest_kind: Option<String>, pub file_size: u64, pub file_mtime_ns: i64 }
    pub struct AlbumIntegrity { pub verified: u32, pub by_comparison: u32, pub not_checked: u32, pub missing_checksum: u32, pub failed: u32, pub unreadable: u32 }
    ```
  - Status rules (pure function `status(embedded, comparison, digest_matches)`, table-tested):
    - embedded Pass and comparison passed → Verified;
    - embedded Missing or NotApplicable and comparison passed → VerifiedByComparison;
    - nothing to compare against and embedded not Pass → Unverified;
    - any Fail, Unreadable or differing comparison → Failed.

    For periodic checks (D5), the "comparison" is the stored digest; the first check records the digest. A FLAC with
    MD5 Pass on its first check is Verified. A first check with no checksum is VerifiedByComparison only after a
    second check matched the stored digest; until then it is Unverified ("baseline recorded").
  - `melatonin-storage/src/schema.rs`: **append** migration v2 (never edit v1):
    ```sql
    CREATE TABLE verification (
      path BLOB PRIMARY KEY, checked_at INTEGER NOT NULL, status TEXT NOT NULL, embedded TEXT NOT NULL,
      comparison INTEGER, failure TEXT, detail TEXT, digest BLOB, digest_kind TEXT,
      file_size INTEGER NOT NULL, file_mtime_ns INTEGER NOT NULL);
    CREATE TABLE album_issues (album_id TEXT NOT NULL, kind TEXT NOT NULL, detail TEXT NOT NULL);
    CREATE INDEX album_issues_album ON album_issues(album_id);
    ALTER TABLE albums ADD COLUMN kind TEXT NOT NULL DEFAULT 'album';
    ```
  - Storage API: `upsert_verification`, `verification(path)`, `verifications_for_album(album_id)`,
    `due_for_verification(now, interval_secs, limit)` (never checked, older than the interval, or size/mtime differ
    from the stored stamp: join with `tracks`), `album_integrity(album_id) -> AlbumIntegrity`.
  - Tests: the migration applies on a v1 DB created by the old code (test opens the v1 SQL, inserts rows, then
    migrates), and the due-query edge cases.
  - **Done when:** the migration and API are tested.
  - *Status:* the model (`verify_model.rs`) is done. Storage migration v2 is not done.

  - *Status:* done: `VerifyRecord`, migration v2 (`verification`, `album_issues`, `albums.kind`), `melatonin-storage/src/verification.rs` and `issues.rs`.
- ✅ **T2.5 Background verifier (`melatonin-service/src/verify.rs`), D6.**
  - Config: a new `[verification]` table:
    - `enabled = true`;
    - `interval_days = 30`;
    - `check_changed_files = true`;
    - `pause_during_scan = true`;
    - `delay_between_files_ms = 200`.

    Follow rule 8: struct field + `Default` + `default_config.toml` comment.
  - Worker thread with idle I/O priority (copy the scanner's `ioprio` helper). Loop:
    1. ask storage for a batch of due files;
    2. for each: digest (T2.1) and embedded check (T2.3), compute the status, upsert, then sleep for the delay;
    3. stop for scans, config changes and shutdown;
    4. when nothing is due, sleep until the next due time (cap 1 h).
  - Commands: `VerifyCommand::Library` (all tracks, manual, ignores the interval), `VerifyCommand::Album(AlbumId)`,
    `VerifyCommand::Tracks(Vec<PathBuf>)`, `VerifyCommand::AcceptBaseline(PathBuf)` (D5: after a reported "audio
    changed since baseline", the user accepts the new audio as the baseline), `VerifyCommand::Cancel`.
  - Events: `Event::VerifyProgress { done, total }`, `Event::VerifyFinished { checked, problems }`, which leads to
    one summary toast (D12) when `problems > 0` or the run was manual.
  - When the scanner reports changed files (size/mtime), queue them if `check_changed_files` is on. A file whose tags
    changed but whose payload digest is the same stays Verified. This catches external tag editors that damage
    audio.
  - Verification **never** blocks playback, scanning or editing, and never removes tracks (TS §8.6).
  - Tests (service harness, as in `player.rs` tests):
    - a manual library run verifies all fixture files;
    - a corrupted file gets Failed and a summary event;
    - a tag-only change keeps Verified;
    - an audio change gives `AudioChangedSinceBaseline`, and AcceptBaseline clears it;
    - cancel stops the run.
  - **Done when:** the worker and its tests pass.

  - *Status:* worker, manual runs, cancel, baseline acceptance and tests done. Not done: queuing the scanner's changed files explicitly (the due query already notices a changed size/mtime), and the UI.
- ⬜ **T2.6 Integrity in the UI.** The badge and filter themselves come in T4.6; here, add the data and the
  per-track display.
  - On album page rows, show a small status icon next to the duration **only for problems** (Failed, Unreadable,
    AudioChanged), with a tooltip explaining it in plain language. Verified tracks show nothing (unobtrusive).
  - Settings → Library: a "Verify library now" button, a progress row and the last run's time and result. The album
    page's ⋯ menu gets "Verify album".
  - **Done when:** these are in place and checked by eye.

---

## Phase T3: The safe write pipeline

- ✅ **T3.1 `AppFs` extensions (`melatonin-core/src/fs_safety.rs`).** This is the only new place that touches
  library files.
  - `RootKind::LibraryTagWrites`, registered with `set_library_roots(&[PathBuf])`. The service calls it on start and
    on config change, like `set_managed_playlist_dirs`.
  - The new operations:
    ```rust
    pub enum Verdict { Same, Differs(String) }
    pub struct ReplaceOptions { pub preserve_mtime: bool }
    /// D1/D2: copy `original` to a hidden temp file beside it, let `write` change the temp, let `verify` compare
    /// original and temp, and only on Verdict::Same rename the temp over the original. Removes the temp on every failure.
    pub fn replace_verified(&self, original: &Path, opts: ReplaceOptions,
        write: impl FnOnce(&Path) -> Result<(), String>,
        verify: impl FnOnce(&Path /*original*/, &Path /*temp*/) -> Result<Verdict, String>) -> Result<ReplaceOutcome>;
    pub fn create_library_file(&self, path: &Path, bytes: &[u8]) -> Result<()>;   // new external artwork; no clobber
    pub fn trash_library_file(&self, path: &Path) -> Result<()>;                 // D4: `trash` crate, never unlink
    pub fn write_user_chosen(&self, path: &Path, bytes: &[u8], auth: UserAuthorization) -> Result<()>; // artwork extract to a file-chooser path
    ```
  - What `replace_verified` does:
    1. **Resolve.** `canonicalize`, so a symlink is followed and its target edited. The target must be inside a
       library root (`check_writable` → `LibraryTagWrites`).
    2. **Hard links.** `metadata.nlink() > 1` → `Err(HardLinked)`; the file is skipped (D2).
    3. **Temp copy.** The temp path is `<dir>/.<file name>.melatonin-<pid>-<counter>.tmp`: hidden, and no audio
       extension, so the scanner and watcher ignore it. Add a scanner test that proves this. Create it with
       `create_new`, then copy the contents with `std::fs::copy`, which reflinks on btrfs and is cheap. The copy
       keeps the permission bits; ownership stays the user's.
    4. **Write, then verify.** Call `write(temp)`, fsync the temp, then call `verify(original, temp)`.
    5. **Commit.** On `Same`:
       - if `preserve_mtime`, set the temp's mtime to the original's (`File::set_times`);
       - rename the temp over the original, fsync the directory;
       - return `ReplaceOutcome { new_size, new_mtime_ns }`.
    6. **Failure.** On any error or `Differs`: remove the temp (a `Drop` guard does this even on panic) and return
       the error. The original is never opened for writing.
    7. **Extended attributes.** If the original has any (`listxattr`), the copy drops them: return a warning in
       `ReplaceOutcome.warnings`. The preview (T5.5) detects this in advance via `has_xattrs(path)`.
  - Tests (core, with tempdirs):
    - success replaces the file;
    - `Differs` leaves the original byte-identical and no temp is left;
    - a `write` error and a `verify` error each leave the original untouched and no temp;
    - a panic in `write` leaves no temp;
    - hard-linked → error and untouched;
    - a symlink → the target is changed and the link is kept;
    - a path outside library roots → refused;
    - a read-only directory → error and untouched;
    - `preserve_mtime` keeps the mtime;
    - `create_library_file` refuses to clobber;
    - `trash_library_file` moves to a test trash dir (the `trash` crate honors `XDG_DATA_HOME`; set it to the
      tempdir).
  - Update `safety_tests.rs`: playback, scan, verification and inspect still make no writes.
  - **Done when:** all of the above tests pass.

- ✅ **T3.2 Edit operations (`melatonin-core/src/tagedit.rs`), pure.**
  ```rust
  pub enum EditOp {
      SetValues { block: TagKind, id: String, values: Vec<String> },   // replaces every value of `id` (D18 spelling resolved at apply time)
      RemoveId { block: TagKind, id: String },
      AddPicture { block: TagKind, pic_type: u8, mime: String, description: String, source: ImageSource },
      ReplacePicture { block: TagKind, match_sha256: String, match_index: usize, pic_type: u8, description: String, source: ImageSource },
      RemovePicture { block: TagKind, match_sha256: String, match_index: usize },
      // External artwork is per directory, not per file: kept on the session, applied once per directory.
  }
  pub enum ExternalArtOp { Add { dir: PathBuf, file_name: String, source: ImageSource }, Replace { path: PathBuf, source: ImageSource }, Remove { path: PathBuf } }
  pub enum ImageSource { File(PathBuf), Extracted { from: PathBuf, sha256: String } }
  pub fn apply(tags: &FileTags, ops: &[EditOp]) -> Result<FileTags, ApplyError>;  // the expected result, used for preview AND post-write check
  pub fn touched(ops: &[EditOp]) -> BTreeSet<(TagKind, String /*folded id*/)>;
  ```
  - **External modifications (TS §7.4).** Ops are applied to the *latest* tags read at save time, never to the
    snapshot from when the editor opened. Since ops are per-id "set all values" or "remove", untouched ids keep
    their latest external values automatically. Pictures are matched by SHA-256 + index. If the matched picture no
    longer exists, the file fails with "artwork changed outside Melatonin, reopen the editor".
  - **D18 spelling.** In `apply`, `SetValues` on Vorbis/APE finds an existing entry case-insensitively and keeps its
    spelling. ID3 and MP4 ids are exact.
  - **Format limits.** `apply` returns `ApplyError::Unsupported` for things the capability matrix forbids (e.g.
    `SetValues` on `trkn` with a non-numeric value, a second picture on a format without multiple pictures). The UI
    prevents most of these; this is the backstop.
  - Tests (table-driven):
    - set/remove/add on each `TagKind`;
    - spelling reuse;
    - duplicates kept when the user enters duplicates;
    - external change to an untouched id preserved;
    - external change to a touched id overwritten;
    - picture matched by hash after a reorder;
    - unsupported ops rejected.
  - **Done when:** `apply` and its tests are done.

- ✅ **T3.3 Writers (`melatonin-tagedit/src/formats/*.rs`).**
  `pub fn write(temp: &Path, latest: &FileTags, ops: &[EditOp], images: &dyn Fn(&ImageSource) -> Result<Vec<u8>>) -> Result<()>`.
  - Open the temp with the same lofty format type and parse options as T1.2.
  - Change **only** the touched entries on the native lofty tag (`VorbisComments`, `Id3v2Tag`, `Ilst`, `ApeTag`):
    - Vorbis: remove all items whose key folds equal, then push the new values with the resolved spelling. Order:
      the first new value goes where the first old one was, if the API allows; otherwise append, and note the order
      change in the preview.
    - ID3v2: build the matching `Frame` (`TextInformationFrame`, `ExtendedTextFrame` for `TXXX:`, `CommentFrame`
      for `COMM:`…).
    - MP4: `Atom` with `AtomIdent::Fourcc` or `Freeform { mean, name }`.
  - Write options: `WriteOptions::new().remove_others(false).preferred_padding(<keep lofty default>)
    .use_id3v23(latest has ID3v2.3).lossy_text_encoding(false)`. ID3v2.3 has no UTF-8, so lofty must pick UTF-16:
    test with non-Latin text.
  - Pictures: image bytes are inserted **exactly as read from the source** (TS §9.6). Never decode or re-encode
    them.
  - This module is the only one with `#[allow(clippy::disallowed_methods)]` for lofty saves (T0.1).
  - Tests: for every format, apply each kind of op, write, re-read and compare with `tagedit::apply(latest, ops)`;
    they must be equal. This is also the runtime check in T3.4 step 9.
  - **Done when:** all formats pass, or a format is marked `editable: false` with a `KNOWN_LIMITATION_` test and a
    note to the user.

- ✅ **T3.4 Per-file save pipeline (`melatonin-tagedit/src/save.rs`), TS §7.3 step by step.**
  `pub fn save_file(fs: &AppFs, job: &FileJob, opts: &SaveOptions, cancel: &AtomicBool) -> FileReport`
  1. **Inspect:** `read(original)` → `latest: FileTags`.
  2. **Pre-edit verification:** embedded check (T2.3). `Fail`/`Unreadable` fails this file unless
     `job.proceed_despite_warning` was set by the user in the preview. A missing checksum is fine.
  3. **Baseline:** `payload_digest(original)`. If `job.baseline` (taken when the editor opened, T5.1) exists and
     differs → `AudioChanged`: "the audio of this file changed since you opened the editor; reopen it". Don't write.
  4–8. `fs.replace_verified(original, …, write = |tmp| formats::write(tmp, &latest, &job.ops, &images), verify = …)`.
     `replace_verified` makes the temp copy (step 4); `latest` was re-read in step 1 (step 5); the writer changes only
     the ops (steps 6–7); it writes to the temp (step 8).
  9. In `verify`: re-read the temp; it must equal `apply(&latest, &job.ops)` (metadata check).
  10. In `verify`: `compare_payloads(original, temp)`; on `StructureChanged`/`Unsupported` → `compare_decoded`. Must
      be Same.
  11. In `verify`: for each picture an op added or replaced, extract it from the temp; its SHA-256 must equal the
      source bytes' SHA-256 (TS §9.7). Every untouched picture's SHA-256 must be unchanged.
  12. `replace_verified` commits only when `verify` returned `Same`.
  13. Reopen the committed file: `payload_digest` must equal the step-3 baseline, and the embedded check must not
      newly fail. If this fails after the commit (should be impossible), report "Verification failed after saving"
      loudly and store a Failed record. Don't try to restore anything (TS §7.6).
  14. Return `FileReport { path, outcome: Saved { status } | Skipped(reason) | Failed(plain-language reason),
      warnings }` and upsert the verification record (Verified/VerifiedByComparison, new digest = same digest, new
      size/mtime).
  - External artwork ops run per directory after the audio files of that directory. Add → `create_library_file`.
    Replace → `replace_verified` with `verify` = the temp's SHA-256 equals the source's. Remove → `trash_library_file`.
  - **Batch** (TS §7.5): `save_batch(jobs) -> Vec<FileReport>`. Files are independent; one failure never stops or
    rolls back the others. Cancel is checked between files, never mid-file. Send progress after every file.
  - Tests (TS §15.2/15.4), each asserting the original stays byte-identical on failure:
    - metadata-only, artwork-only and combined changes succeed and keep the payload;
    - a write failure (inject via a test hook that makes `write` fail);
    - a verify failure (inject a `Differs`);
    - external audio change between open and save → AudioChanged, untouched;
    - external tag change to an untouched id → preserved;
    - a permission-denied file in a batch of 3 → 2 saved, 1 failed;
    - an unreadable (truncated) file;
    - a hard-linked file → skipped;
    - a FLAC with a bad MD5 → refused without the override, saved with it;
    - a picture round trip of PNG and JPEG of several sizes (including a 5 MB PNG): extracted bytes are identical.

    Use test hooks (`#[cfg(test)]` injection closures), never real disk-full conditions.
  - **Done when:** all pass.

- ✅ **T3.5 Service wiring (`melatonin-service/src/tagedit.rs`).**
  - The worker thread owns sessions and runs saves.
  - Commands:
    - `TagEditCommand::Open { paths }`;
    - `Inspect(path)`;
    - `Save { session_id, jobs, external, proceed: BTreeSet<PathBuf> }`;
    - `Cancel`;
    - `AnalyzeReplayGain { … }` (T6).
  - Events:
    - `Event::TagEditOpened(Box<EditSnapshot>)`;
    - `Event::TagEditBaseline { path, ok }`;
    - `Event::TagSaveProgress { done, total, current }`;
    - `Event::TagSaveFinished(Vec<FileReport>)`.
  - After a save, call the scanner's `rescan_paths` for the saved files (D3) and send `LibraryChanged`.
  - **Done when:** a service test edits a fixture album end to end without the UI.

---

## Phase T4: Profiles, libraries, grouping, singles and issues

  - *Status:* done, with an end-to-end test. `ServiceHandle::{tagedit, verify, cancel_tag_save}`; the service registers the library roots with `AppFs` at start and on config change.
- ✅ **T4.1 Config schema (`melatonin-core/src/config.rs`, `profile.rs`, `default_config.toml`), D7.**
  ```toml
  # Libraries: named sets of music folders, each with a metadata profile. When empty, library.roots is used
  # as one library called "Library" with the "default" profile.
  # [[libraries]]
  # name = "Main"
  # roots = ["~/Music"]
  # profile = "default"
  # playlist_dirs = []       # extra playlist folders for this library (never created automatically)
  # lyrics_dirs = []         # extra lyrics folders for this library (never created automatically)
  # folder_profiles = { "~/Music/Classical" = "classical" }   # sub-folders using another profile (inherited below)
  libraries = []

  [profiles.default]
  # Standard editor fields, in display order. Names are profile fields (see [profiles.default.fields]).
  editor_fields = ["title", "artist", "album", "albumartist", "date", "genre", "composer", "tracknumber", "discnumber", "comment"]
  album_fields = ["album", "albumartist", "date", "genre", "label", "catalognumber", "compilation"]
  disc_fields = ["discsubtitle"]
  # Fields not listed above are per track.

  [profiles.default.grouping]
  signature = ["album", "albumartist"]   # fields that together identify an album (D11)
  musicbrainz_split = true
  collision_split = true
  untagged = "folder"                    # "folder" | "single" (D9)
  conflicting_album_tags_make_singles = true
  singles_folder_names = ["singles", "single", "misc", "loose"]
  single_release_types = ["single"]      # D10
  multi_value_separators = []            # extra in-value separators to split (e.g. "; "); empty = keep values as stored

  [profiles.default.numbering]
  layout = "separate"                    # "separate" (DISCNUMBER + TRACKNUMBER) | "combined" (one field)
  combined_format = "{disc}-{track}"     # used when layout = "combined"
  track_digits = 2                       # zero padding where the format can store text (not MP4 trkn)
  disc_digits = 1
  include_track_total = false
  include_disc_total = false
  restart_each_disc = true               # false = numbering continues across discs
  automatic = true                       # false = never renumber unless asked

  [profiles.default.artwork]
  album_sources = ["external:cover.*", "external:folder.*", "external:front.*", "embedded:front", "embedded:any"]
  track_sources = ["embedded:front", "embedded:any", "album"]
  external_patterns = ["cover.*", "folder.*", "front.*", "back.*", "artist.*"]
  external_extensions = ["jpg", "jpeg", "png", "webp"]
  sync_rules = []                        # e.g. ["external:cover.* = embedded:front"]: checked and offered, never applied silently (TS §9.4)

  [profiles.default.fields]
  # Profile field → native identifier per tag kind. Users can add their own fields (e.g. edition, era).
  title        = { vorbis = "TITLE", id3v2 = "TIT2", mp4 = "©nam", ape = "Title" }
  artist       = { vorbis = "ARTIST", id3v2 = "TPE1", mp4 = "©ART", ape = "Artist" }
  # … one line per built-in field, see profile.rs BUILTIN_FIELDS
  replaygain_track_gain = { vorbis = "REPLAYGAIN_TRACK_GAIN", id3v2 = "TXXX:REPLAYGAIN_TRACK_GAIN", mp4 = "----:com.apple.iTunes:replaygain_track_gain", ape = "REPLAYGAIN_TRACK_GAIN", opus = "R128_TRACK_GAIN" }

  [tag_editor]
  preserve_mtime = false                 # D3
  ```
  - `Profile` and its sub-structs use `#[serde(default)]`. A user profile `[profiles.mine]` therefore needs only the
    keys that differ; missing keys come from `Profile::default()`, which is the `default` profile.
  - `LibraryDef { name, roots, profile, playlist_dirs, lyrics_dirs, folder_profiles }`.
  - `Config::libraries_resolved()` returns `libraries`, or a synthesised "Library" from `library.roots` when
    `libraries` is empty. Every existing user of `library.roots` (scanner, AppFs, settings, watcher) switches to
    `libraries_resolved().flat_map(roots)`.
  - `profile_for(path) -> &Profile`: the longest matching `folder_profiles` prefix wins, then the library's profile,
    then `default`. An unknown profile name gives a warning and `default`.
  - The rule-8 test (config keys documented) must accept maps and arrays: check `[profiles.default]` keys against
    `Profile` fields.
  - Tests:
    - the old config with only `library.roots` gives one library;
    - nested folder inheritance;
    - an unknown profile → default plus a warning;
    - a partial user profile inherits the rest;
    - default_config parses into exactly `Config::default()`.
  - **Done when:** all pass.

  - *Status:* only the flat part is built: `[library]` keys `untagged_as_single`, `conflicting_album_tags_make_singles`, `singles_folder_names`, `single_release_types`, plus `[tag_editor]` and `[verification]`. **Not built:** `[[libraries]]`, `[profiles.*]`, `profile_for`, `libraries_resolved`. When profiles arrive, move those four keys into the profile's `grouping` table.
  - *Status:* done: `Config::{libraries, profiles}`, `LibraryDef`, `libraries_resolved`, `all_roots`, `profile_for`, `profile_name_for`, `unknown_profiles`; all documented in `default_config.toml` (the old flat singles keys moved into `[profiles.<name>.grouping]`).
- ✅ **T4.2 Field resolution (`profile.rs`).**
  - `field_values(meta: &TrackMeta, profile, field) -> Vec<String>` looks up the field's native ids (all tag kinds,
    in order) in `meta.raw_tags`, case-insensitively for Vorbis and APE.
  - `native_id(profile, field, kind) -> Option<&str>` serves the editor and the writers.
  - Tests per tag kind; MP4 needs T0.4.
  - **Done when:** both functions are tested.

  - *Status:* done: `profile.rs` with built-in fields, `field_ids`, `native_id`, `field_values`, `field_names`, tested.
- 🟡 **T4.3 Grouping with profiles (`melatonin-core/src/grouping.rs`).**
  - `GroupInput` gains `profile: &Profile`. Pass `GroupingOptions` per profile; tracks of different profiles never
    group together.
  - The candidate key becomes the folded values of `grouping.signature`. With the default signature `["album",
    "albumartist"]`, the existing steps 2–6 run unchanged. Keep the existing album-artist inference (step 3), which
    applies to the field named `albumartist`.
  - **Secondary fields** (D11, every signature field after the first): a track missing one joins the unique group
    in its directory that matches on the fields it has. Otherwise it is its own group. Either way, record an issue.
  - **Untagged tracks** (D9). The first signature field is missing or blank:
    - if `untagged = "single"`, or the album dir name matches `singles_folder_names` (folded), or (when
      `conflicting_album_tags_make_singles`) the folder also holds tracks with ≥ 2 different album values → each
      track is a single;
    - otherwise → the folder group, as today.
  - **Release-type singles** (D10): every track of a group carries a release type in `single_release_types`
    (folded, substring) → the group is a single, even with several tracks (a single with B-sides).
  - `AlbumGroup.kind: AlbumKind { Album, Single }`. A single's id = hash of `"single:" + path` for untagged tracks;
    for release-type singles, the normal group key.
  - **Golden test (D8)**: build the testkit fixture library, group with the old code's expected output (copy the
    current album ids and titles into a fixture JSON *before* changing grouping), group with the default profile,
    and assert ids, titles and track order are identical.
  - Tests:
    - each D9 case: singles folder, conflicting album tags, "single" mode;
    - release type;
    - a secondary field missing → joins plus an issue;
    - a custom signature (album + date splits two same-titled releases);
    - a profile change regroups without touching files (assert the fixture files' snapshot is unchanged).
  - **Done when:** all pass.

  - *Status:* singles are built (D9, D10) with `GroupingOptions::singles`, `AlbumKind` and tests. **Not built:** per-profile grouping, custom signature fields, secondary-field joining. Note that D8 ("upgrading regroups nothing") only holds for libraries without untagged tracks in a folder named like `singles_folder_names` or with conflicting album tags: D9's defaults regroup those on purpose.
  - *Status:* profiles regroup per profile (`regroup_library_with_profiles`, salted ids for non-default profiles), custom signature fields work (`extra_signature`), and the D8 golden test passes for libraries without singles-style folders. Not done: secondary-field joining (D11) and `multi_value_separators` in the scanner.
- *Update:* year and genre are per track (D11 covers the album signature only); an album's year is the latest of its tracks, and differing years or genres raise no issue. Several artists are saved per file type from the profile (`multi_value`), the profile editor is in Settings, and a profile can copy sections from another profile.
- ✅ **T4.4 Issue detection (`melatonin-core/src/issues.rs`), pure.**
  - `detect(group: &AlbumGroup, tracks: &[&Track], profile) -> Vec<AlbumIssue>` with `AlbumIssue { kind, detail }`.
    Kinds:
    - `MissingAlbumIdentifier` (a signature field missing on some tracks);
    - `InconsistentAlbumField` (an `album_fields` field differs between tracks; detail lists the values and counts);
    - `MissingArtist`;
    - `MissingNumbers`, `DuplicateNumbers`, `NumberGaps` (per disc);
    - `DiscTotalMismatch`.
  - Folder-level: `ConflictingAlbumTagsInFolder`, which explains why tracks became singles (D9).
  - The library crate's `regroup` stores issues in `album_issues` and `kind` in `albums` (T2.4 migration).
  - Detail strings are plain language, e.g. "Track 3 has no album artist", "Two tracks are numbered 5 on disc 1".
  - Tests per kind.
  - **Done when:** detection and storage are tested.

  - *Status:* done: `issues::detect` and `folder_conflict`; `regroup_library` stores the result in `album_issues` (`Db::album_issues`, `album_issue_counts`).
- 🟡 **T4.5 Libraries settings page (`ui/settings.rs`).**
  - Replace the "Music folders" group with "Libraries". Each library is an `AdwExpanderRow` containing:
    - name;
    - roots (add/remove, reuse `add_music_folder`);
    - profile (a dropdown of `config.profiles` keys);
    - playlist folders and lyrics folders (add/remove, never created automatically);
    - folder overrides (path → profile).
  - Buttons: "Add library" and "Remove library" (asks first; files untouched).
  - **Every change writes the same config keys** through the existing `Writer` (`config::write_override`).
    `libraries` is an array of tables: write the whole array (`toml_edit` `ArrayOfTables`). The first time a user who
    only has `library.roots` edits libraries, write `libraries` with that root list and also write
    `library.roots = []`.
  - A "Profiles" group lists the profiles with "Open config folder" and "Reload". In-app profile editing is limited
    to the grouping basics: signature fields (an editable list), untagged mode, singles folder names and numbering
    layout. Everything else is config-only. This keeps the UI small, and the config remains the single source (D7).
  - **Done when:** checked by eye, and the override file contains the expected TOML (unit-test the TOML building
    function).

  - *Status:* `ui/settings.rs` has a Libraries page: list, add, remove, profile per library, add folder. Profiles themselves, per-folder profiles and the playlist/lyrics folders are edited in the config file. Not checked by eye.
- 🟡 **T4.6 Albums tab: kinds, badges, filter, info bar (D9, D12).**
  - Filter chips above the grid: All · Albums · Singles · Issues. Store the selection in `state_keys`.
  - Singles show a "Single" caption under the title.
  - Card badge (bottom-right overlay on the cover, `mel-badge` class): a warning icon if the album has tag issues or
    integrity problems. Clicking it opens a popover with two sections, "Tags" (issue details) and "Audio integrity"
    (`AlbumIntegrity` counts plus failed track names), and buttons "Edit tags…" and "Verify album".
  - The album page gets an `AdwBanner`-style info bar with the same content summarized, and a "Details" popover.
  - **Done when:** checked by eye, and the data functions (`album_badge_state(issues, integrity) -> BadgeState`) are
    unit-tested.

---

## Phase T5: The editor

  - *Status:* only the data is built: `AlbumKind` on `Album`, issue counts and `issues::album_badge_state`. No UI yet.
  - *Status:* Albums tab: filter (All / Singles / Needs attention), `Single` and `⚠ n` in the card's year line with a tooltip listing the issues, an info bar on the album page with "Edit tags…". Not done: clickable badge popover, the summary toast after a scan. Not checked by eye.
- ✅ **T5.1 Session (`melatonin-core/src/tagedit.rs` + service).**
  - `EditSession { files: Vec<SessionFile>, order: Vec<SlotRef>, discs: Vec<DiscInfo>, staged: BTreeMap<PathBuf,
    Vec<EditOp>>, external: Vec<ExternalArtOp>, numbering_overrides: BTreeMap<PathBuf, (Option<u32>, Option<u32>)>,
    replaygain: BTreeMap<PathBuf, RgResult> }`, where `SessionFile { path, tags: FileTags, profile_name, baseline:
    Option<[u8;32]>, embedded: EmbeddedCheck, capabilities }`.
  - The session lives in the **UI** as plain data; the UI edits it in memory. Nothing is written until Save (TS
    §7.2). The service only loads it (`Open`) and saves it (`Save`).
  - `Open` sends `TagEditOpened` as soon as the tags are read, then computes baselines and embedded checks in the
    background (`TagEditBaseline` per file). The editor shows a spinner per file until its baseline arrives. Save
    waits for the pending baselines.
  - Pure helpers, all unit-tested:
    - `shared_value(session, selection, field) -> FieldState { Same(values) | Mixed(n_distinct) | Absent }` (TS §6.3);
    - `stage_field(session, selection, field, values)`, which expands to per-file `SetValues` through the profile's
      `native_id` for each file's tag kind;
    - `stage_remove`, `unstage`, `pending_count`.
  - **Done when:** the helpers are tested.

  - *Status:* `edit_session.rs`: `EditSession`, `locate`, `field_state`, `stage_field`, `unstage`, `preview`. The session lives in the UI; tested.
- 🟡 **T5.2 Editor window skeleton and fields (`ui/tagedit/{mod,window,fields}.rs`).**
  - Layout: `AdwWindow` with a header bar showing the title "Edit tags: <album>", the pending-changes count and the
    buttons "Review and save…" and "Close" (asks if anything is pending).
  - Left pane: track list (a multi-select `ListView`, with disc separators), columns # (new number, old number struck
    through when it changes), title, file name, format and a verification spinner/icon.
  - Right pane: an `AdwViewStack` with pages Album · Disc · Tracks · Artwork · Raw · ReplayGain.
  - Album, Disc and Tracks pages show the profile's fields of that category for the current selection. Each row has:
    - an **activation checkbox** (TS §6.2): off by default, it turns on when the user types, and only active fields
      are staged;
    - the native id under the label in small dim text, e.g. "Album artist · TPE2" (TS §3.2);
    - a mixed state shown as the placeholder "‹N different values›" with an empty entry (TS §6.3);
    - multi-value fields: chips with add, remove and drag-reorder.

    The Album page applies to all tracks, the Disc page to the tracks of the chosen disc, and the Tracks page to the
    selection.
  - "Add field…" adds any profile field, or a free native id (a dialog with the id typed exactly; the tag kind comes
    from the selected files).
  - **Done when:** checked by eye, and staging produces the expected ops (unit test on the helper, not the widget).

  - *Status:* `ui/tagedit.rs`: one window with the track list, a Fields page for the profile's `editor_fields` (mixed values are a placeholder) and a Raw page. Not done: Disc and Artwork pages, activation checkboxes, chips, "Add field…", Ctrl+E. Not checked by eye.
- 🟡 **T5.3 Raw page (`ui/tagedit/raw.rs`), TS §3.4.**
  - One section per file (selection > 1 → a file dropdown) and per tag block.
  - Rows: native id, label, values. Values can be added, edited, removed and reordered where `multi_value`.
  - Rows with `editable: false` are grayed out, with a tooltip "Binary or unknown data, kept as is".
  - "Add identifier…" and "Remove identifier".
  - **Done when:** checked by eye.

  - *Status:* the Raw page is read-only. Editing and adding raw ids is not built.
- 🟡 **T5.4 Ordering and numbering (`melatonin-core/src/numbering.rs` + `ui/tagedit/tracks.rs`), TS §5.**
  - `fn renumber(order: &[SlotRef], discs, profile: &NumberingProfile, overrides) -> BTreeMap<PathBuf,
    NumberValues>`. `NumberValues` holds the native values per field, e.g. `TRACKNUMBER = "03"` and `DISCNUMBER =
    "2"`, or the combined `TRACKNUMBER = "2-03"`; for MP4, `trkn = Pair(3, Some(12))`.
  - Rules: restart vs continue across discs; zero padding; totals; manual overrides win and stay fixed while the
    others are renumbered around them.
  - Formats that can't store the representation: on MP4, `combined` falls back to `trkn` + `disk` pairs, with a
    preview warning ("MP4 can't store '2-03'; disc and track are stored separately").
  - Tests: separate, combined, padding, totals, continue across discs, overrides, MP4 fallback, a single disc.
  - UI: drag rows to reorder; drag onto a disc separator to move between discs; "Add disc", "Remove empty disc";
    a lock toggle per row for a manual number (an editable cell). Every reorder re-runs `renumber` and stages
    `SetValues` for the numbering fields of the changed files only.
  - **Done when:** the numbering tests pass, and drag and drop is checked by eye.

  - *Status:* `numbering::renumber` and `for_kind` are done and tested. UI: up/down buttons and "Number by list order". No drag and drop, no discs or lock toggle.
  - *Status:* discs live in the same list as the tracks (decision from the user, 2026-12-12): `DiscLayout` (tested) holds tracks grouped into discs; up/down (also across disc edges), drag and drop onto a row or a disc header, "Add disc", "Remove empty discs". Every change calls `apply_numbering`, which stages only the tracks whose disc or track number changed (and clears them again when a track is put back). "Renumber all" forces every file. No lock toggle for manual numbers yet.
- 🟡 **T5.5 Artwork page (`ui/tagedit/artwork.rs`), TS §9.**
  - For the selection, a grid of picture cards (thumbnail, type, description, mime, dimensions, size, short SHA-256)
    grouped by "Embedded in N tracks" when the SHA-256 is identical across tracks.
  - "External files" section: virtual entries for the album directory's artwork files.
  - Actions:
    - **Add image…** (file chooser; set type and description; adds to the selected tracks, or adds an external file
      with a chosen name);
    - **Replace…** (only that entry, TS §9.5);
    - **Remove**;
    - **Extract…** (save-as through `write_user_chosen`, byte-exact).

    Each is staged as an op.
  - **Sync (TS §9.4):** evaluate the profile's `sync_rules` (pure function in core: `sync_mismatches(session,
    rules) -> Vec<SyncProposal>`, unit-tested). Show the proposals in an info bar: "cover.jpg differs from the
    front cover embedded in 3 tracks", with "Review…". That opens a dialog listing the affected tracks and files and
    what would change, with **Approve** (stages the ops) or **Dismiss**. Nothing is staged without Approve. Sync
    never removes unrelated pictures.
  - Images are never resized, converted or recompressed. Thumbnails for display are made in the cache like today's
    artwork thumbnails, from the bytes, and never written back.
  - **Done when:** checked by eye, and sync proposals are unit-tested.

  - *Status:* the Fields page shows the cover of the first selected track with "Choose cover…" and "Remove cover" (for the selected tracks, or all tracks if none is selected); the Artwork page lists every embedded picture of the selection grouped by content, with Replace…, Remove/Undo and "Add image…" by type. Staging helpers are in `edit_session.rs` (tested). Not done: external files (`cover.jpg`…), Extract, sync proposals, thumbnails of the other pictures.
- 🟡 **T5.6 Preview dialog (`ui/tagedit/preview.rs`), TS §6.5.**
  - Built from a pure `preview(session) -> Preview` (core, unit-tested). For each file:
    - every id: old values → new values;
    - pictures added, replaced and removed (thumbnail, type, size);
    - the number change;
    - warnings: a format limitation, an order change in Vorbis comments, ID3v2.2 upgrade (D17), hard-linked → will
      be skipped (D2), extended attributes will be lost, embedded checksum failed (offer the per-file "Save anyway"
      checkbox, sets `proceed`), baseline still pending;
    - the verification that will run: "Byte-for-byte audio comparison" or "Decoded comparison" plus the embedded
      checksum when available.
  - External artwork changes are listed per directory, and removals say "moved to Trash".
  - Buttons: "Cancel" and "Save N files" (explicit confirmation, TS §6.5).
  - **Done when:** checked by eye, and `preview()` is tested.

  - *Status:* `edit_session::preview` is tested; the dialog shows text. No thumbnails or the verification description.
- 🟡 **T5.7 Save progress and report.**
  - A progress dialog (file N of M, Cancel = stop after the current file). Then a report listing saved, skipped and
    failed files with plain-language reasons (TS §7.5). The successful files' staged ops are cleared; failed ones
    stay staged so the user can retry.
  - A toast summary in the main window.
  - **Done when:** checked by eye, and a service-level test covers a mixed-result batch.

  - *Status:* progress in the banner, then a per-file result dialog; saved files are re-read, failed ones stay staged.
- 🟡 **T5.8 Entry points (D13).**
  - Album page header ⋯ → "Edit tags…" (the whole album).
  - Track menu (`track_menu::standard_entries`) → "Edit tags…" (that track, with its album's other tracks listed
    but unselected so numbering works).
  - The Issues popover → "Edit tags…".
  - Keyboard: Ctrl+E on a selected album card.
  - Optional (TS §13.3): Ctrl+S = Review and save, Escape = close, Ctrl+A in the track list.
  - **Done when:** all entry points open the editor.

---

## Phase T6: ReplayGain 2.0 (port of mersik `replaygain`)

  - *Status:* album page menu, the info bar and the track menu open the editor.
- ✅ **T6.1 Analysis (`melatonin-audio/src/loudness.rs`).**
  - `analyze_track(path) -> Result<TrackLoudness { integrated_lufs, true_peak, rate, channels, ebu: EbuR128 }>`:
    `decode` (T2.2) with `audioconvert` to F32 interleaved at the native rate, into `EbuR128::new(channels, rate,
    Mode::I | Mode::TRUE_PEAK)`. The true peak is the maximum over channels (linear).
  - `analyze_album(tracks) -> AlbumLoudness` uses `EbuR128::loudness_global_multiple` over the tracks' states. If the
    channel counts differ, there is no album result, with reason "tracks have different channel layouts"
    (mersik's behavior).
  - Silence (≤ −70 LUFS) and tracks shorter than 0.4 s are unmeasurable and get an error result.
  - Gain = −18 − loudness (ReplayGain 2.0 reference, −18 LUFS). Opus R128 = round((−23 − loudness) × 256) as Q7.8.
  - Tests (synthetic, from `testkit::wav_bytes`-style generators; make a sine generator):
    - EBU Tech 3341 case: a 1 kHz stereo sine at −23 dBFS gives −23.0 ± 0.1 LUFS;
    - a 20 s track and a quieter 20 s track: the album gain is between the two track gains and equals the analysis
      of the concatenation (± 0.05 dB);
    - silence → error;
    - true peak of a full-scale sine ≈ 1.0.

    Optionally cross-check against mersik's outputs on the same generated files, recorded once as constants in the
    test.
  - Runs on the tagedit worker (cancellable, idle I/O priority).
  - **Done when:** all tests pass.

  - *Status:* done: `melatonin_audio::loudness::{analyze_track, analyze_album}`, tested (EBU 3341 at −23 LUFS, true peak, album gating, silence, cancel).
- ✅ **T6.2 Staging the results (D15).** `rg_ops(file: &SessionFile, profile, track: &TrackLoudness, album:
  Option<&AlbumLoudness>) -> Vec<EditOp>`, pure and in core, using the profile fields `replaygain_*`:
  - Vorbis, FLAC, WavPack (APE), MP3 (TXXX) and MP4 (freeform):
    - `REPLAYGAIN_TRACK_GAIN = format!("{:.2} dB", gain)`;
    - `_TRACK_PEAK = format!("{:.6}", peak)`;
    - `_ALBUM_GAIN` and `_ALBUM_PEAK` (album peak = max track peak);
    - `REPLAYGAIN_REFERENCE_LOUDNESS = "-18.00 LUFS"`.
  - Opus: `R128_TRACK_GAIN` and `R128_ALBUM_GAIN` (integers), no peaks, no reference tag. Remove any
    `REPLAYGAIN_*` on Opus only if the user ticks "Remove old ReplayGain tags" (off by default; it is shown in the
    preview).
  - D18 spelling reuse applies, e.g. existing lowercase `replaygain_track_gain` keeps its case.
  - Tests per format, including the spelling reuse.
  - **Done when:** all pass.

  - *Status:* done: `melatonin_core::replaygain::rg_ops` for every format, with spelling reuse. The service answers `TagEditCommand::AnalyzeReplayGain` with `Event::ReplayGainAnalyzed`.
- 🟡 **T6.3 Editor page (`ui/tagedit/replaygain.rs`).**
  - Buttons: "Analyze selected tracks" (track gain only), "Analyze album" (track + album gain for every track). A
    progress row.
  - A results table: track, loudness, gain, peak, current tags. Current tags of unknown origin are labelled "version
    unknown": there is no `REPLAYGAIN_REFERENCE_LOUDNESS` and they weren't written by us.
  - "Stage results" adds the ops, and they appear in the preview.
  - **Done when:** checked by eye.

  - *Status:* "Analyze ReplayGain" on the Fields page stages the results as edits. The volume-popover slider (T6.4) is not built.
- ⬜ **T6.4 Playback check.**
  - `playback.replaygain_preamp_db` already provides TS §10.4's boost/cut relative to the compensated volume. Add it
    as a slider in the playbar's volume popover next to the ReplayGain mode, labelled "Volume levelling
    adjustment", writing the same config key.
  - Confirm that the playback tests still pass and that saving new ReplayGain tags updates playback after the
    rescan (service test).
  - **Done when:** both are confirmed.

---

## Phase T7: Per-library playlist and lyrics folders (TS §11, outline; detail it before starting)

- 🟡 T7.1 The playlist discovery (`melatonin-playlists/src/discovery.rs`) and the lyrics resolver
  (`melatonin-lyrics`) read the `playlist_dirs` and `lyrics_dirs` of the library that owns a track or root (T4.1),
  plus the existing global settings. Missing folders are reported and never created.
- ⬜ T7.2 Settings UI from T4.5 already writes these keys; show their availability (missing → warning row).
- ⬜ T7.3 Playlist editing improvements: listed in TS §11.2. Plan them with the user when T1–T6 are done.

## Phase T8: Future (don't start without the user)
- JSON metadata import/export, from the `FileTags` serde form (TS §12.2). Then CSV (TS §12.3).
- From mersik (D16): `analyze` (lossy-origin screening), `same` (decoded equality of two files or folders; T2.2
  already has the engine), `patina` (minimal verified lossless copies). These suit a CLI; reconsider as a
  `melatonin-cli` binary.
- General transformations (find/replace, case conversion, split/join), keyboard-heavy workflows, more formats
  (ALAC-in-MP4 is already covered by MP4; WAV/AIFF ID3 chunks; Musepack; APE), and lyrics editing (D19, TS §11.3).

---

## Test plan summary (TS §15)

| TS § | Where |
|---|---|
| 15.1 format adapters | T1.2 read tests, T1.5 round-trip gate, T3.3 writer tests, T6.2 ReplayGain mapping |
| 15.2 audio integrity | T2.1 payload, T2.2 decoded, T2.3 checksums, T3.4 pipeline failure tests |
| 15.3 artwork | T3.4 picture round trips (PNG/JPEG, sizes, 5 MB, multiple, types, descriptions), T5.5 sync proposals |
| 15.4 batch | T3.4 batch tests, T3.5 service test, T5.7 mixed-result batch |
| 15.5 profiles | T4.1 config, T4.3 grouping (golden, singles, signatures, regroup without writes), T5.4 numbering |

Every test that writes uses a tempdir; no test touches the user's files or the network. GStreamer encoders that
are missing make a test skip with a message, never fail.

## Suggested order and checkpoints

T0 → T1 (stop after T1.5 and report the round-trip results to the user) → T2 → T3 (stop after T3.4 and show the
user the failure-injection results) → T4 → T5 → T6 → T7. T2.5/T2.6 (background verification) can ship before the
editor because they write nothing to music files.
