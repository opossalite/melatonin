Melatonin — Metadata, Artwork, and Audio Integrity Specification

Document type: Feature and implementation specification
Project: Melatonin
Status: Requirements established; implementation pending
Implementation plan and the decisions that refine this spec (e.g. 4.2 singles, 8.5 verification schedule): docs/TAGGING_PLAN.md

---

1. Overview

1.1 Purpose

Melatonin is a Rust-based music player with a GTK interface. This specification defines an expansion of its metadata management capabilities, incorporating functionality from the Mersik command-line project and introducing a comprehensive metadata and artwork editing system.

The goal is to provide a flexible, format-aware metadata editor that respects the user's existing conventions rather than imposing a universal metadata standard.

The system must support:

- Arbitrary metadata editing within the capabilities of each audio format.
- Library-specific metadata profiles.
- Album identification and organization.
- Multi-disc album organization and track numbering.
- Batch metadata editing.
- Embedded and external artwork management.
- ReplayGain 2.0 analysis and metadata writing.
- Audio-stream integrity verification.
- Safe, transactional file modification.
- A clear distinction between metadata storage and metadata interpretation.

The most important requirement is that audio content must remain untouched during metadata and artwork operations.

Artwork preservation is the next priority. Ordinary text metadata is important, but its loss is less consequential because it can generally be recreated.

1.2 Design philosophy

Melatonin must not impose a canonical metadata schema.

Different users organize their music differently, and different audio formats support different metadata structures. Melatonin should accommodate these differences rather than forcing files into a uniform representation.

The system must distinguish between:

1. Metadata storage: The actual tags, frames, identifiers, values, and artwork stored in files.
2. Metadata interpretation: How Melatonin understands those entries, groups tracks into albums, determines numbering, and presents information.
3. Metadata presentation: How information is displayed in the user interface.

Changing interpretation or presentation must not automatically modify the underlying files.

1.3 Existing architecture

The implementation must integrate with Melatonin's existing architecture rather than unnecessarily replacing it.

The project already uses:

- Rust.
- GTK.
- SQLite for library data.
- A separation between the library database, audio engine, UI, and metadata/artwork services.
- Existing playback normalization controls.
- Existing synchronized and embedded lyrics functionality.
- Existing playlist functionality.

The implementation should extend these components through clearly defined interfaces.

Metadata editing should remain a dedicated subsystem rather than being scattered throughout the playback interface.

---

2. Supported Audio Formats

The initial implementation should target:

1. FLAC
2. MP3
3. M4A/MP4
4. Ogg Vorbis
5. Opus
6. WavPack

Additional formats can be considered later.

2.1 Format adapters

Implement format-specific metadata adapters behind a common internal interface.

Each adapter must understand the actual capabilities and limitations of its format.

The system must not pretend that every format supports the same metadata structures.

Examples:

- FLAC and Ogg Vorbis use Vorbis comments.
- WavPack commonly uses APEv2 metadata.
- MP3 uses ID3 frames.
- M4A/MP4 uses its atom-based metadata structure.
- Opus uses OpusTags.

The adapters should preserve metadata that Melatonin does not actively manage.

2.2 Format capability matrix

Maintain a capability matrix documenting the capabilities of every supported format.

At minimum, document:

- Arbitrary tag identifiers.
- Multiple values per identifier.
- Duplicate values.
- Tag naming and capitalization behavior.
- Unknown metadata preservation.
- Embedded artwork support.
- Multiple embedded images.
- Artwork descriptions and picture types.
- Embedded audio integrity information.
- Disc and track numbering representation.
- ReplayGain 2.0 metadata representation.
- Any relevant limitations on metadata editing.

The interface should use this information to expose supported functionality accurately.

---

3. Metadata Storage and Editing

3.1 Arbitrary metadata

Expose as much metadata freedom as the underlying format allows.

Users must be able to:

- Add arbitrary tag identifiers where supported.
- Add arbitrary values.
- Add multiple values to one identifier.
- Edit individual values.
- Remove individual values.
- Reorder values where ordering is supported.
- Preserve literal duplicate values where the format permits them.
- Inspect existing metadata that is not part of Melatonin's standard editor fields.

Do not enforce a fixed set of tags or a universal naming convention.

Do not automatically normalize capitalization, rename identifiers, or migrate tags into a preferred schema.

For example, users may freely use identifiers such as:

- ORIGIN
- ERA
- CUSTOM_RATING
- RELEASE_ARTIST
- COLLECTION

The exact identifiers must be preserved according to the capabilities of the underlying format.

3.2 Native identifiers and human-readable labels

The editor must display native metadata identifiers alongside human-readable descriptions when known.

Examples:

Native identifier| Human-readable description
TIT2| Title
TPE1| Lead performer / Artist
TALB| Album
TRCK| Track number
TPOS| Disc number
©nam| Title
©ART| Artist
©alb| Album
aART| Album artist
trkn| Track number
disk| Disc number

These descriptions are presentation aids only.

The original identifier must remain visible and editable. Displaying a human-readable name must never change the underlying metadata.

Unknown identifiers must remain accessible without requiring a known human-readable description.

Custom human-readable label overrides are not required.

3.3 Unknown metadata preservation

Unknown or unsupported metadata must:

- Be preserved by default.
- Be exposed in an advanced/raw metadata editor where possible.
- Remain untouched unless the user explicitly edits or removes it.
- Trigger a warning if a particular operation could discard or alter it.

The implementation should favor format libraries and writing methods that preserve unknown metadata.

If preservation cannot be guaranteed for a particular operation, inform the user before committing changes.

3.4 Advanced metadata editor

Provide a dedicated advanced metadata editor exposing the underlying metadata structures.

Where technically possible, users should be able to inspect:

- Native identifiers.
- Raw values.
- Multiple values.
- Format-specific frames or atoms.
- Picture metadata.
- Unknown entries.

The advanced editor must not silently normalize or reinterpret data.

3.5 Metadata profiles

Metadata profiles define how Melatonin interprets and presents metadata.

Profiles must be associated with individual libraries.

A profile should configure:

- Which tags appear in the standard editor.
- The display order of tags.
- Which tags are album-wide, disc-specific, or track-specific.
- Album identification rules.
- Single identification rules.
- Disc and track numbering conventions.
- Multi-value interpretation.
- Format-specific metadata mappings.
- Artwork identification and selection rules.
- Artwork synchronization rules.
- Other relevant metadata interpretation behavior.

Profiles must be stored in Melatonin's configuration.

A dedicated in-app profile import/export interface is not required. Users can inspect, copy, and export the configuration themselves.

Library association

The interface should visually show the source folders associated with each library and the metadata profile assigned to them.

Different libraries may use different profiles.

Nested directories should inherit their parent library's profile unless explicitly configured otherwise.

The implementation should make profile assignments understandable and visible.

Storage versus interpretation

Changing a metadata profile must not automatically rewrite existing audio files.

For example, a user can change their album-artist interpretation from ALBUMARTIST to RELEASE_ARTIST without changing any tags on disk.

Profile changes may cause albums to regroup, singles to be reclassified, or fields to appear differently in the editor.

---

4. Album Identification and Organization

4.1 Album signatures

Album membership must be determined by configurable metadata signatures.

A profile may use multiple tags together to identify an album.

For example:

Identifier| Purpose
ALBUM| Release title
ALBUMARTIST| Release artist
DATE| Release date
EDITION| Edition
CATALOGNUMBER| Release identifier

This is illustrative only. Users determine which identifiers participate in album identification.

Multiple identifiers should be combinable so that releases with identical titles and artists can still be distinguished.

The album-identification system must not require users to rename or migrate their existing tags.

4.2 Singles

Tracks without album information should become individual singles.

A single should be a first-class library entity rather than an ordinary track forced into an artificial album.

The profile should also allow Melatonin to interpret release-type information where available.

Single identification must not rely exclusively on track count.

4.3 Missing and inconsistent metadata

Melatonin should detect relevant missing or mismatching metadata.

Examples include:

- Missing album identifiers.
- Different album-identification values among tracks that otherwise appear related.
- Missing artist information.
- Missing or inconsistent numbering information.

These issues should be communicated unobtrusively through the existing notification system.

The album tab should provide an appropriate location for these notifications.

Metadata inconsistencies must not automatically be classified as audio-integrity failures.

4.4 Manual album grouping

Manual album splitting and combining are outside the initial scope.

If album signatures match, the tracks belong to the same album according to the configured profile.

If signatures differ, they are treated as separate releases.

4.5 Multi-disc albums

A multi-disc release must appear as one album.

Discs should be visually distinguished within the album interface, but:

- Discs are not independently browsable entities.
- Discs are not expandable or collapsible sections.
- Discs should simply have enough visual separation to make their boundaries clear.

Verify whether existing Melatonin album presentation already provides this behavior before implementing redundant UI changes.

---

5. Track Ordering and Numbering

5.1 Independent ordering

Track ordering must be independent of filesystem order and filename order.

The album editor should maintain an explicit track order.

Users should be able to drag and drop tracks to rearrange them.

Users should also be able to move tracks between discs.

Changing track order must not require renaming files.

5.2 Automatic numbering

Automatic numbering should be the default behavior.

The system should generate numbering according to the assigned metadata profile.

Manual numbering overrides must also be supported.

5.3 Configurable numbering conventions

Users must be able to configure:

- Separate disc and track identifiers.
- Combined disc and track identifiers.
- The formatting of combined values.
- Whether total track counts are included.
- Whether total disc counts are included.
- Whether numbering restarts at track 1 for each disc.
- Whether numbering continues across discs.
- Automatic numbering versus manual overrides.
- Format-specific numbering representations.

For example, a user may choose:

Separate identifiers:

"DISCNUMBER=2"

"TRACKNUMBER=03"

Or a combined representation such as:

"TRACKNUMBER=02-03"

The latter is merely an example. The user determines the actual representation.

The same logical numbering configuration may need different storage mappings for different formats.

For example, MP3's native ID3 structures may represent disc and track information differently from FLAC's Vorbis comments.

The profile should define how Melatonin translates the user's numbering preferences into each format's native representation.

5.4 Reordering behavior

Dragging tracks must update the internal album order.

Automatic numbering should be recalculated accordingly.

Manual overrides must be respected.

The user should be able to preview all resulting numbering changes before saving.

---

6. Metadata Editor Interface

6.1 Dedicated editor

Metadata editing should take place in a dedicated editor.

Inline editing directly from ordinary album and track views is not required.

The editor should support:

- Individual track editing.
- Album-wide editing.
- Multi-track selection.
- Shared metadata fields.
- Track-specific metadata fields.
- Disc-specific metadata fields.
- Advanced/raw metadata inspection.
- Artwork editing.
- Track ordering and numbering.

6.2 Shared and individual metadata

The metadata profile determines whether a field is:

- Album-wide.
- Disc-specific.
- Track-specific.

The editor should visually separate these categories.

The user should be able to select multiple tracks and apply shared values across them.

Batch editing must support both:

- Checkboxes or explicit activation controls indicating which fields will be modified.
- Drag-and-drop organization of metadata fields where appropriate.

The profile defines the default field classification.

6.3 Mixed values

When multiple selected tracks have different values for a field, the editor should display a mixed or indeterminate state.

It must not silently choose one track's value.

The user must explicitly activate or change a field before Melatonin applies a common value across the selection.

6.4 Batch operations

Support multi-track selection and album-wide metadata operations.

Reusable batch-edit presets may be stored in the configuration, but a dedicated preset-management interface is not required.

General-purpose transformation tools such as arbitrary find-and-replace, capitalization conversion, tag splitting/combining, and filename transformation are outside the initial scope.

Automatic track numbering is included.

6.5 Change preview

Before saving, provide a complete preview of the pending changes.

The preview must identify:

- Files affected.
- Metadata identifiers and values being changed.
- Artwork being added, replaced, or removed.
- Track-order changes.
- Disc and track numbering changes.
- Files that may be affected by format limitations.
- Potential metadata preservation problems.
- Available verification information.

The user must explicitly confirm the Save operation.

---

7. Safe Metadata Modification

7.1 Fundamental requirement

The audio stream must remain untouched under all circumstances.

Metadata editing must never intentionally transcode, normalize, re-encode, or otherwise modify audio content.

Artwork and metadata changes must be isolated from audio data.

7.2 Staged changes

No file modifications should occur while the user is editing.

All changes remain staged in the editor until the user explicitly presses Save.

This applies to:

- Individual metadata changes.
- Album-wide metadata changes.
- Batch edits.
- Artwork additions and replacements.
- Artwork removals.
- Track-number changes.
- Disc-number changes.

7.3 Temporary-file workflow

Each affected file must be processed independently.

The required workflow is:

1. Inspect the original file.
2. Perform pre-edit audio verification.
3. Record the original audio baseline.
4. Create a temporary working copy.
5. Reopen the latest version of the original file.
6. Apply only the explicitly staged metadata modifications.
7. Preserve all untouched metadata, including externally modified metadata.
8. Write the modified file to the temporary location.
9. Reopen and validate the temporary file.
10. Verify that its audio stream matches the original baseline.
11. Verify image payloads where artwork was modified.
12. Commit the temporary file only if all required checks pass.
13. Reopen the committed file and perform final integrity checks.
14. Report the result.

The original file must remain intact if any required operation fails.

Use an atomic replacement mechanism where supported.

Temporary files must be cleaned up safely after success or failure.

7.4 External modifications

Melatonin does not need a general-purpose metadata conflict-resolution system.

At save time, the implementation should operate on the latest version of the original file.

Only identifiers explicitly modified in the current editing session should be overwritten.

Examples:

- If an untouched tag changed externally, preserve its latest external value.
- If a touched tag changed externally, overwrite it with the staged value.
- Unknown and unrelated metadata should remain untouched.

However, the audio stream must still match the baseline established before editing.

If the audio content has changed externally, Melatonin must not silently replace the file. It should report the problem and require the user to reopen or re-evaluate the file.

7.5 Multi-file operations

A batch operation must not require an all-or-nothing transaction across every affected file.

Each file is independently processed, verified, and committed.

If one file fails:

- Successfully verified files may still be committed.
- The failed file remains untouched.
- Other files continue processing where safe.
- The final report identifies every successful and failed file.
- The user receives an understandable explanation of each failure.

Do not attempt to roll back already successful files simply because another file failed.

7.6 No history or persistent backups

The initial implementation does not require:

- Persistent backups.
- Previous-version retention.
- Tag history.
- Artwork history.
- Undo/redo for committed changes.

The user can manage their own backups.

The priority is preventing audio corruption and artwork loss before changes are committed.

---

8. Audio Integrity Verification

8.1 Purpose

The verification system exists to ensure that audio content remains unchanged and that files remain readable.

Whole-file hashes are not required.

The system is concerned with the audio stream itself.

8.2 Internal integrity mechanisms

When a format provides embedded audio integrity information, Melatonin should inspect and use it.

Examples include embedded audio checksums such as FLAC's STREAMINFO MD5.

However, embedded checksums must never be treated as sufficient proof on their own.

A checksum may be missing, incorrect, stale, or otherwise unreliable.

8.3 Full audio-stream comparison

Melatonin must also perform a full comparison of the original and modified audio.

The comparison should use the strongest practical method available:

1. Compare the encoded audio payload directly, byte-for-byte, when the format and container adapter allow it.
2. Where direct encoded-payload comparison is not practical, decode both streams using a consistent decoding implementation and compare the resulting audio samples exactly.

A cryptographic fingerprint of the audio data may be used as an optimization or record of identity, but must not replace the actual verification comparison.

The goal is to detect any change in audio content, even when embedded checksums claim that everything is fine.

The comparison must not be limited to a small sample of the file.

8.4 Verification statuses

The interface should distinguish:

- Verified: Available embedded integrity checks passed, and the full audio comparison passed.
- Verified by comparison: No usable embedded checksum was available, but the full audio comparison passed.
- Unverified: There was insufficient information to complete a meaningful comparison.
- Verification failed: An embedded check failed, the audio comparison differed, or the file was found to be corrupted or unreadable.

A missing embedded checksum is not automatically a failure.

8.5 Verification timing

Verification should occur:

- Before metadata editing.
- After metadata changes have been applied to a temporary file.
- After the resulting file has been committed.
- Periodically outside the metadata editor.
- When the user manually requests verification.

Periodic verification should be configurable to avoid unnecessary disk activity.

8.6 Failure behavior

A failed or missing verification result should:

- Generate a notification through Melatonin's shared notification system.
- Be visible in the relevant album and track views.
- Be retained in the library database.
- Explain whether the problem was a missing checksum, checksum mismatch, audio difference, or file-integrity problem.

Verification warnings must not automatically:

- Prevent playback.
- Remove tracks from the library.
- Prevent the user from opening the metadata editor.
- Prevent all modifications.

Users may proceed with warnings, but Melatonin must never silently replace an original file after a failed required audio comparison.

8.7 Album integrity presentation

The album tab should present an unobtrusive summary of track integrity.

It should distinguish:

- Tracks verified successfully.
- Tracks verified by comparison only.
- Tracks not yet verified.
- Tracks with missing embedded checksums.
- Tracks with failed verification.
- Tracks that cannot be read.

Album status must be derived from individual track results.

Do not imply that every track has the same verification capabilities.

Metadata completeness and consistency warnings must remain separate from audio-integrity status.

8.8 Database storage

Store verification results in the SQLite library database.

Retain enough information to show:

- Last verification time.
- Verification outcome.
- Whether embedded checksums were available.
- Whether embedded checksums passed.
- Whether the full audio comparison passed.
- Relevant failure information.

Verification records should be updated when a file is successfully rechecked.

---

9. Artwork Management

9.1 Artwork as metadata

Artwork must be treated as another form of metadata, not as a rigid special-purpose cover-image feature.

Different formats support different image structures and capabilities.

The implementation must expose these differences accurately.

Examples include:

- Embedded pictures with native picture types.
- Image descriptions.
- Multiple images in one audio file.
- Artwork entries without names or descriptions.
- External artwork files.

Preserve native artwork metadata wherever possible.

9.2 External artwork as virtual metadata entries

External artwork files should be representable as virtual metadata entries.

For example:

- "cover.jpg"
- "cover.png"
- "front.jpg"
- "back.jpg"
- "artist.jpg"

These names are examples, not mandatory conventions.

The user should be able to configure how Melatonin recognizes external artwork.

A file such as "cover.jpg" can be treated as an album-level artwork entry that is conceptually shared across the album.

The system should support both embedded and external artwork.

A centralized artwork directory outside the music library is not required initially.

9.3 Artwork selection

Album artwork selection and track artwork selection must be configurable independently.

The user should be able to define:

- Which embedded image types are eligible.
- Which external artwork filenames are eligible.
- The priority of competing artwork sources.
- How artwork is associated with albums.
- How artwork is associated with individual tracks.
- What fallback behavior is used when preferred artwork is unavailable.

Manual artwork selection must be supported and should override automatic selection rules.

9.4 Artwork synchronization

Artwork synchronization must always be user-prompted.

Configured synchronization rules define which entries should match, but do not grant Melatonin permission to modify artwork automatically.

When a mismatch is detected:

1. Identify the differing artwork entries.
2. Show the affected tracks and external files.
3. Explain what synchronization would change.
4. Ask the user to approve or reject the operation.
5. Stage approved changes.
6. Include them in the normal save preview.
7. Apply changes through the protected temporary-file workflow.

Do not silently overwrite artwork.

Examples:

- An album's "cover.jpg" differs from embedded front covers.
- One track has a different embedded front cover.
- A new track is added to an album with configured shared artwork.
- Several tracks contain different versions of a supposedly synchronized image.

Synchronization must never remove unrelated artwork entries.

9.5 Supported artwork operations

Support:

- Adding images.
- Replacing existing images.
- Removing images.
- Extracting images.

Replacing an image must affect only the selected artwork entry unless the user explicitly requests broader synchronization.

Bulk artwork extraction is not required.

9.6 Image transformations

Melatonin must not resize, convert, recompress, or otherwise transform imported images.

An image imported into an audio file should retain its original binary payload.

For example, importing a PNG must not silently convert it to JPEG.

9.7 Image integrity verification

Use cryptographic checksums, such as SHA-256, to verify image payload preservation.

For an import operation:

1. Read the original image bytes.
2. Calculate a checksum.
3. Embed the original payload without transformation.
4. Extract the image from the resulting audio file.
5. Calculate a checksum of the extracted payload.
6. Compare the checksums.

The checksums must match.

The same principle applies to extraction and later export.

9.8 Automated artwork tests

Implement unit and integration tests that verify:

- Importing an image preserves its exact bytes.
- Exporting an embedded image reproduces the original bytes.
- Replacing one image does not alter unrelated images.
- Multiple artwork entries are preserved.
- Picture descriptions and types are preserved where supported.
- Unsupported operations fail safely rather than silently modifying images.
- Each supported format's artwork adapter behaves according to its documented capabilities.

Artwork payload integrity is a strict requirement.

---

10. ReplayGain 2.0

10.1 Scope

Support ReplayGain 2.0 exclusively.

Do not implement traditional ReplayGain 1.0 analysis as a separate supported mode.

The system must support both:

- Track gain.
- Album gain.

10.2 Analysis

Analysis must be manually initiated.

Users should be able to analyze individual tracks and complete albums.

Album analysis must preserve relative loudness differences between tracks.

Do not calculate album gain by independently normalizing every track.

10.3 Metadata representation

Implement ReplayGain 2.0 using the appropriate metadata representation for each supported format.

Account for differences between:

- ReplayGain metadata conventions.
- R128-related metadata conventions.
- Format-specific storage requirements.

Do not assume that similarly named gain values are interchangeable or use identical reference levels.

The implementation must use the correct ReplayGain 2.0 measurement and calculation behavior and must not silently interpret traditional ReplayGain 1.0 values as equivalent.

10.4 Playback integration

Melatonin already has playback normalization controls. Do not unnecessarily replace or reimplement this functionality.

Preserve the existing behavior for:

- Track gain.
- Album gain.
- Automatic selection based on playback context.
- Enabling and disabling normalization.

Additionally, allow the user to manually boost or reduce playback volume relative to the compensated ReplayGain volume.

This playback adjustment must not modify stored ReplayGain metadata.

10.5 Writing

ReplayGain metadata writes must use the same protected temporary-file workflow as ordinary metadata edits.

Audio verification is mandatory before and after writing.

---

11. Playlist and Lyrics File Management

11.1 General direction

Playlist and lyrics management should remain separate from audio metadata editing.

These systems may use similar library configuration and file-management infrastructure, but they should not be treated as audio tags.

The existing functionality must remain intact.

11.2 Playlist directories

Allow playlist directories to be configured independently for each library.

Preserve existing playlist requirements:

- M3U8 support.
- Nested playlists.
- External playlist-file monitoring.
- Configurable playlist directories.
- Automatic discovery of conventional directories:
  - "playlist/"
  - "playlists/"
  - "Playlist/"
  - "Playlists/"
- Persistent playlist overrides.
- Navigation to the appropriate original or override file location.

Do not automatically create missing directories.

Playlist editing and management improvements are planned after the metadata editor.

11.3 Lyrics

Existing synchronized and embedded lyrics functionality must remain intact.

Lyrics directories should be configurable independently for each library.

Lyrics editing is deferred for a future design discussion.

Do not automatically create missing lyrics directories.

---

12. Import and Export

12.1 Initial scope

General metadata import/export is not required for the initial implementation.

However, the architecture should allow it to be added later without redesigning the metadata adapters.

12.2 Future JSON support

JSON should be the primary planned metadata interchange format.

It should eventually support arbitrary metadata structures, including:

- Native identifiers.
- Multiple values.
- Duplicate values where supported.
- Format-specific metadata.
- Artwork descriptions and types.
- Track ordering.
- Album and disc organization.

JSON should preserve enough information to represent metadata that does not fit a conventional flat tag schema.

12.3 Future CSV support

CSV import/export is also planned for a later phase.

Potential capabilities include:

- Exporting selected tracks or albums.
- Importing metadata from CSV.
- Mapping columns to native identifiers.
- Matching rows to files.
- Previewing changes before application.

JSON takes priority over CSV.

---

13. User Interface and Notifications

13.1 Metadata editor

The metadata editor should provide:

- Album-level metadata.
- Disc-level metadata.
- Track-level metadata.
- Batch editing.
- Mixed-value states.
- Drag-and-drop track ordering.
- Automatic and manual numbering.
- Artwork management.
- Advanced/raw metadata inspection.
- Save previews.

The interface should remain consistent with Melatonin's existing GTK design.

13.2 Notifications

Use Melatonin's shared notification system for:

- Missing or inconsistent album metadata.
- Missing embedded audio checksums.
- Failed embedded audio checksums.
- Audio comparison failures.
- File corruption or unreadability.
- Artwork synchronization discrepancies.
- Metadata preservation warnings.
- Save failures.

Notifications should be informative without unnecessarily interrupting normal playback or library navigation.

13.3 Keyboard accessibility

Comprehensive keyboard-oriented editing is not a strict initial requirement.

However, consider keyboard navigation, shortcuts, multi-selection, and other efficient editing workflows during implementation.

---

14. Development Phases

The implementation should be divided into phases so that each subsystem can be developed and tested independently.

The order below represents the recommended development sequence, not a requirement that every phase be released separately.

Phase 1 — Metadata foundation and file safety

Implement:

- Format adapter architecture.
- Initial support for FLAC, MP3, M4A/MP4, Ogg Vorbis, Opus, and WavPack.
- Arbitrary metadata inspection and editing.
- Multiple values and duplicates where supported.
- Unknown metadata preservation.
- Native identifier and human-readable label display.
- Raw/advanced metadata inspection.
- Library-specific metadata profiles.
- Format capability matrix.
- Temporary-file writing.
- Audio-stream verification.
- Per-file commit behavior.
- Verification results in SQLite.
- Save previews and failure reporting.

Acceptance criteria:

- Arbitrary supported tags can be edited without imposing a canonical schema.
- Untouched metadata survives edits.
- Unknown metadata is preserved where the format permits.
- No original file is replaced before verification succeeds.
- Audio content is compared across the complete stream.
- Failed files remain untouched.
- Successful files in a batch can still be committed independently.

Phase 2 — Album organization and editing

Implement:

- Configurable album signatures.
- Multiple identifiers contributing to album identity.
- Single identification and standalone singles.
- Metadata discrepancy notifications.
- Album-wide, disc-specific, and track-specific fields.
- Mixed-value editing.
- Batch operations.
- Drag-and-drop track ordering.
- Disc organization.
- Automatic numbering.
- Manual numbering overrides.
- Configurable disc and track storage representations.
- Complete numbering previews.

Acceptance criteria:

- Albums group according to their assigned metadata profiles.
- Tracks without album metadata become individual singles.
- Multi-disc albums appear as one album.
- Track ordering is independent of filesystem order.
- Numbering respects the selected profile and disc conventions.
- No changes are written until Save.

Phase 3 — Artwork management

Implement:

- Embedded artwork inspection.
- External artwork discovery.
- Virtual artwork metadata entries.
- Multiple artwork entries where supported.
- Artwork replacement and removal.
- Artwork extraction.
- Album and track artwork selection rules.
- Manual artwork selection.
- User-prompted synchronization.
- Byte-for-byte image verification.
- Automated round-trip tests.

Acceptance criteria:

- Images survive import and extraction without binary modification.
- Multiple artwork entries remain intact.
- Replacing an image does not remove unrelated images.
- Artwork synchronization never occurs without user approval.
- Artwork changes use the same safe file-writing workflow.

Phase 4 — ReplayGain 2.0

Implement:

- Manual track analysis.
- Manual album analysis.
- ReplayGain 2.0 measurement and calculation.
- Format-specific metadata writing.
- Track and album gain support.
- Peak metadata where applicable.
- Existing playback normalization integration.
- Independent playback boost/cut relative to compensated volume.

Acceptance criteria:

- Track and album analyses produce appropriate results.
- Album-relative dynamics are preserved.
- Metadata is written using the correct format-specific conventions.
- Playback adjustments do not alter stored metadata.
- Every metadata write passes audio verification.

Phase 5 — Playlist file management

Implement planned playlist improvements:

- Per-library playlist directories.
- Directory discovery.
- External playlist monitoring.
- Playlist editing.
- Nested playlist support.
- Override handling.
- Original/override navigation.

Preserve existing functionality.

Phase 6 — Future interchange and additional capabilities

Consider:

- JSON metadata import/export.
- CSV metadata import/export.
- Additional interchange formats.
- General-purpose metadata transformations.
- More advanced keyboard workflows.
- Additional audio formats.
- Other improvements discovered during implementation.

Lyrics editing remains a separate future discussion.

---

15. Testing Requirements

Testing is especially important because metadata libraries may silently discard unsupported structures or modify audio data.

15.1 Format adapter tests

For every supported format, test:

- Reading native identifiers.
- Writing native identifiers.
- Arbitrary tag names where supported.
- Multiple values.
- Duplicate values where supported.
- Unknown metadata preservation.
- Tag capitalization preservation.
- Artwork preservation.
- Format-specific numbering.
- ReplayGain 2.0 metadata representation.

15.2 Audio integrity tests

Include:

- Files with valid embedded checksums.
- Files with missing checksums.
- Files with deliberately incorrect checksums.
- Files with corrupted audio.
- Files with valid metadata but damaged audio.
- Metadata-only changes.
- Artwork-only changes.
- Combined metadata and artwork changes.
- External modifications during an editing session.
- Failed temporary writes.
- Failed final replacement.

Verify that no failed operation damages the original audio.

15.3 Artwork tests

Include:

- JPEG and PNG images.
- Different image dimensions.
- Large image payloads.
- Multiple embedded images.
- Different picture types.
- Image descriptions.
- Images without descriptions.
- Replacement operations.
- Extraction and round-trip verification.

Compare the original and extracted image payloads using cryptographic checksums.

15.4 Batch operation tests

Test:

- Multiple successful files.
- One failed file among many successful files.
- Multiple failed files.
- Permission failures.
- Unreadable files.
- Temporary-file failures.
- External metadata changes.
- External audio changes.

Ensure successful files can be committed independently while failed files remain untouched.

15.5 Profile tests

Test:

- Different profiles assigned to different libraries.
- Nested directory inheritance.
- Format-specific metadata mappings.
- Multiple album-identification tags.
- Profile changes causing album regrouping.
- Single identification.
- Disc numbering conventions.
- Track numbering conventions.
- Artwork selection priorities.

---

16. Explicit Non-Goals and Deferred Features

The following are not required for the initial implementation:

- Persistent backups.
- Undo/redo after committed edits.
- Tag or artwork history.
- Manual album splitting and combining.
- General-purpose tag transformation suites.
- Custom human-readable tag-label overrides.
- Dedicated metadata profile export/import UI.
- Bulk artwork extraction.
- Artwork resizing.
- Artwork conversion.
- Artwork recompression.
- Centralized external artwork directories.
- Automatic artwork synchronization.
- Automatic ReplayGain analysis.
- ReplayGain 1.0 analysis.
- CSV or JSON import/export in the initial release.
- Inline metadata editing from ordinary track and album views.
- A dedicated lyrics editor.
- Automatic creation of missing playlist or lyrics directories.
- Immediate expansion to additional audio formats beyond the initial target list.

These decisions should not prevent the architecture from accommodating future improvements.

---

17. Final Design Priorities

The implementation must respect the following priorities, in order:

1. Audio integrity: Never silently alter or corrupt the audio stream.
2. Artwork integrity: Preserve image payloads exactly through import, storage, and extraction.
3. Metadata flexibility: Respect the capabilities of each format and the user's conventions.
4. Data preservation: Preserve unknown and untouched metadata.
5. Predictable editing: Stage all changes and require explicit Save confirmation.
6. Transparency: Clearly report limitations, missing checksums, integrity failures, and unsuccessful operations.
7. Usability: Make complex metadata structures understandable without hiding their underlying representations.

The result should be a metadata system that adapts to the user's music collection, rather than forcing the collection to adapt to Melatonin.
