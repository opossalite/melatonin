# Tag formats: what the editor can store

This mirrors `crates/melatonin-tagedit/src/capabilities.rs`. A test checks that every format is listed here. When you change one, change the other.

## Matrix

| Format | Tag kinds (primary first) | Multi-value | Pictures | Picture type / description | Numbers | ReplayGain | Audio checksum |
|---|---|---|---|---|---|---|---|
| FLAC | Vorbis comments + PICTURE blocks; ID3v2 (read-only) | yes | many | yes / yes | `TRACKNUMBER` text | `REPLAYGAIN_*` | STREAMINFO MD5 |
| MP3 | ID3v2.3 / v2.4; APEv2; ID3v1 (read-only) | v2.4 yes, v2.3 no | many (APIC) | yes / yes | `TRCK` `n/t` | `TXXX:REPLAYGAIN_*` | none |
| MP4 | `ilst` atoms | yes (several `data`) | many (`covr`) | no / no | `trkn` binary pair | `----:com.apple.iTunes:REPLAYGAIN_*` | none |
| Ogg Vorbis | Vorbis comments | yes | many (`METADATA_BLOCK_PICTURE`) | yes / yes | text | `REPLAYGAIN_*` | none |
| Opus | Vorbis comments | yes | many | yes / yes | text | `R128_*_GAIN` (Q7.8, −23 LUFS, no peaks) | none |
| WavPack | APEv2; ID3v1 (read-only) | yes (NUL-separated) | one per type (`Cover Art (Front)`) | yes / file name | `Track` text | `REPLAYGAIN_*` | MD5 block (not checked yet) |

## Native ids

The editor shows and writes native ids. It never uses lofty's generic `ItemKey`.

- **Vorbis and APE:** the key as stored. Matching ignores case, and a write keeps the existing spelling.
- **ID3v2:** the frame id. Where several frames may share an id, the distinguishing part is appended:
  - `TXXX:<description>`
  - `COMM:<lang>:<description>`
  - `USLT:<lang>:<description>`
  - `WXXX:<description>`
  - `POPM:<email>`

  Frames that are not text are read-only entries that hold a hash. These include PRIV, UFID, GEOB, chapters and unknown frames. A write keeps them.
- **MP4:** the four-character code as Latin-1 (`©nam`, `aART`), or `----:<mean>:<name>` for freeform atoms.

## Limitations

Each limitation is pinned by a test, so a lofty upgrade that changes the behaviour is noticed.

- **Vorbis `TRACKNUMBER`/`DISCNUMBER` key spelling.** lofty upper-cases these two keys when it reads them. A write therefore turns `tracknumber=3` into `TRACKNUMBER=3`. The value is unchanged, and the comparison ignores Vorbis key case. Test: `KNOWN_LIMITATION_vorbis_tracknumber_spelling_is_upper_cased`.
- **MP4 tags stored per track (`moov.trak.udta`).** GStreamer's mp4mux writes them, but lofty 0.26 handles them wrongly: a save would write a second copy at `moov.udta`. Such files are read-only, with a reason shown. Test: `mp4_track_level_tags_are_read_only`.
- **MP4 numbers.** `trkn`/`disk` are binary pairs, so `03`, `02-03` and text cannot be stored there.
- **MP4 pictures.** They have no type and no description. Every one is shown as a front cover.
- **ID3v2.3.** It has no multi-value text frames, so the editor offers one value per frame (use several `TXXX` instead). A file stays v2.3 when it is saved.
- **ID3v1.** It is shown read-only. lofty rewrites it from its own fields when the file is saved; its content is unchanged.
- **APE pictures.** There is one per picture type, because APE keys are unique.
- **Opus.** It has no peak tags. ReplayGain is stored as `R128_*` gains relative to −23 LUFS.
- **FLAC pictures inside the Vorbis comments** (`METADATA_BLOCK_PICTURE` in the comment block instead of a PICTURE block) are not shown. lofty keeps them.
- **Ogg `COVERART`** (the old base64 picture field) is converted to `METADATA_BLOCK_PICTURE` by lofty when the file is saved.
- **Damaged tags.** A file whose tags only parse leniently gets a `preservation_warning`. A save keeps what was read and drops what could not be. The preview must show the warning.
