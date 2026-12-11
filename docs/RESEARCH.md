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

## Lollypop (GNOME)
Not yet inspected in this session. Phase 7 task: study `lollypop/view_albums_box.py` (album grid), `container_*.py` (navigation stack, back/forward) and the album detail view, for navigation structure only (Python + GTK3, no code reuse).

## Strawberry
Not yet inspected in this session. Phase 8 task: skim its feature list for small high-value items that fit the non-goals. Candidates: "Stop after this track", queue "Play next" semantics, collection filters by availability, CUE sheet support (probably out of scope for v1, note it).
