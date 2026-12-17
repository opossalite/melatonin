# Audio engine: decision record and real capabilities

## Decision: GStreamer (`playbin`) via gstreamer-rs

| Criterion | GStreamer | symphonia + cpal | libmpv | Tauon PHAzOR |
|---|---|---|---|---|
| WAV/FLAC/MP3/M4A | yes | yes | yes | yes (+ FFmpeg fallback) |
| **WavPack** | yes (`wavpackdec`) | **no** | yes | yes |
| Other formats | everything (gst-libav) | limited | everything | via FFmpeg |
| Gapless | `about-to-finish` | hand-written | yes | hand-written |
| ReplayGain | `rgvolume` + `rglimiter` (track/album, pre-amp, fallback, peak-aware) | hand-written | yes | hand-written |
| PipeWire native | `pipewiresink` | via ALSA plugin | yes | yes (phazor-pw) |
| Device enumeration incl. BT/USB | `GstDeviceMonitor` (PipeWire provider) | ALSA-level only | limited | custom |
| Sample tap for the spectrum | tee + appsink in `audio-filter` | trivial | awkward | custom |
| Maintenance | very active (1.28) | active | active | single project |

GStreamer is not chosen for popularity. It is the only option meeting every hard requirement (WavPack + gapless + RG + PipeWire device listing) without writing an audio stack from scratch. The cost is a C dependency that the user installs from distro packages: gstreamer, gst-plugins-base, gst-plugins-good (rgvolume, flac, wavpack, pulse), gst-libav (AAC/ALAC/…), and gst-plugin-pipewire. The native PipeWire output (`pwout.rs`) links libpipewire directly: building needs the pipewire headers and **clang** (bindgen uses libclang). A sink override exists for debugging and tests: `MELATONIN_AUDIO_SINK=fakesink`.

`playbin3` was considered. `playbin` (v2) is used because its gapless behaviour is the long-proven path (Rhythmbox, Quod Libet). The element name is isolated in `engine.rs` if this ever needs changing.

## Pipeline

```
playbin (flags: audio+soft-volume | audio+native-audio in bit-perfect)
  audio-filter: [rgvolume ! rglimiter !] tee ─┬─► playsink → audio-sink
                                             └─► queue(leaky, 300 ms) ! audioconvert ! F32 ! appsink(sync=false, async=false)
  audio-sink:   shared output (default, PipeWire nodes): audioconvert ! audioresample ! F32 48 kHz stereo ! appsink
                  → ring buffer → our own PipeWire stream (pwout.rs)
                fallback / exclusive: GstDevice.create_element() (alsasink hw:…) | pulsesink | autoaudiosink
```

### The native PipeWire output (2026-12-17)

Modeled on Tauon's PHAzOR, the player the user hears no pops with. GStreamer still decodes (formats, gapless, ReplayGain);
the last step is ours: a `pw_stream` (F32, AUTOCONNECT | MAP_BUFFERS | RT_PROCESS, `node.latency` 256/48000) whose
real-time callback reads a 300 ms ring (`rtrb`) filled by the appsink.
- **Pause** closes a gain gate (raised cosine over `fade_ms`, at least 3 ms) and then stops reading the ring; the rest
  stays queued and GStreamer blocks on the full ring. The call returns at once; silence is audible ~15-20 ms later.
  **Resume** ramps up from the next sample. No flush, no seek-back, nothing lost.
- **The stream stays open** while paused or stopped, sending silence, so the DAC never sleeps between tracks and pauses.
  After `keep_device_awake_secs` of silence it is deactivated so the device may sleep.
- **Seek/stop/load**: ramp down, flush GStreamer; a pad probe on the appsink resets the ring at FLUSH_STOP. Starting from
  silence waits for ~21 ms of samples, and a ring that runs dry fades over its last samples instead of cutting.
- **Position, track start, end**: each written buffer carries its stream time; the callback counts frames handed to the
  device, minus PipeWire's reported delay. `TrackStarted` fires when the new track's first sample is heard, EOS when the
  ring has played out.
- **Volume** and the **spectrum tap** are fed from the callback (volume glides over 30 ms).
- Used unless: exclusive or bit-perfect, `MELATONIN_AUDIO_SINK` set (tests), `MELATONIN_AUDIO_OUTPUT=gst`, an ALSA-only
  device, or PipeWire is not running. Those use the GStreamer sinks with `fade.rs` (hold, seek-back) and `keepawake.rs`.

Measured on the user's Modius (`examples/pause_probe.rs`, 2026-12-17): every start, pause, resume (also after 8 s and
after the device slept), seek and stop at 0.002-0.007 (a clean tone), pause silent after 14-18 ms, resume audible after
10-14 ms, nothing of a track's opening lost, no glitches.

Why `pipewiresink` was not enough (A3, A4 in docs/UI_FEEDBACK_2026-12-13.md): it is a GStreamer sink, so pause and seek
still go through GStreamer's flush and state changes, and on PipeWire 1.6 it dropped ~90 ms at each stream start and
popped at pause/seek/stop. pulsesink (through pipewire-pulse) was smoother, which is why it became the default first.
The pops were never PipeWire's: they came from stopping and starting the stream.

- The filter bin's ghost pads **must be named `sink` and `src`**. playsink links the filter by pad name (found the hard way).
- The analysis branch can never stall playback: leaky queue, unsynced appsink, `drop=true`.
- Verified by `crates/melatonin-audio/tests/gapless.rs`: two files play back to back through the full chain, `TrackStarted` fires for each, then `EndOfStream`, and the tap receives samples.

## Spectrum timing

The tap stores samples with their pipeline **running time**. The UI asks for the window ending at `current_running_time − sink latency` (the audio actually audible), so bars stay in sync even with Bluetooth latency. The spectrum maths is a Rust port of ddb_musical_spectrum (see `spectrum.rs` header and deviations). The opossalite fork's audio-source change (PulseAudio monitor capture via `@DEFAULT_MONITOR@`) is **not** needed: Melatonin owns the pipeline and taps it directly, which is lighter and exact. The fork's UI ideas worth porting are the silence auto-clear (3 s, `silence_timeout_ms`) and vertical alignment/max height (`interface.spectrum_height`).

## ReplayGain

`rgvolume` reads RG tags from the stream (FLAC/Vorbis comments, ID3v2 TXXX, APEv2 for WavPack, iTunes atoms in MP4), so gain switches exactly at the gapless boundary.
- `album-mode`: config `replaygain = "album"` (falls back to track gain when album gain is missing).
- `pre-amp`: `replaygain_preamp_db`. `fallback-gain`: `replaygain_fallback_db`.
- Clipping prevention: `headroom = 0` makes rgvolume cap the gain by the tagged peak. `rglimiter` also catches untagged peaks. Disabled → `headroom = 60`, limiter off.
- Known gap: files with RG tags lofty can read but GStreamer cannot (rare MP4 variants) get the fallback gain. If this matters, phase 5 can swap rgvolume for a `volume` element driven by DB values on a `STREAM_START` pad probe.

## Bit-perfect: what is actually guaranteed

| Output | What Melatonin guarantees | What can still alter samples |
|---|---|---|
| ALSA `hw:` device, **exclusive** | No RG, no soft volume, no conversion (`native-audio`). Samples go to the DAC unchanged if the device accepts the format and rate | Nothing in software. If the device rejects the format, playback fails with an error rather than converting silently |
| PipeWire node | Same as above inside Melatonin | **PipeWire may resample and mix** unless `default.clock.allowed-rates` includes the track's rate, no other stream plays, and the node volume is 100%. Melatonin cannot guarantee this, so it is shown as "conditional" |
| Bluetooth | Not bit-perfect: the codec (SBC/AAC/aptX/LDAC) re-encodes | Always |

In bit-perfect mode the volume slider is disabled (set volume on the DAC or amplifier). ReplayGain is off. Crossfade and EQ (future) will also be off. These limits are shown in Settings next to the toggle.

**Exclusive mode** opens the ALSA hardware device directly and **blocks every other application** from using that device until playback stops. If PipeWire currently holds the card, opening fails. Phase 5 TODO: request the card via the `org.freedesktop.ReserveDevice1` D-Bus protocol so PipeWire releases it. Until then, tell the user what happened.

## Output devices

Listed from `GstDeviceMonitor("Audio/Sink")`. With PipeWire running, its provider hides the Pulse and ALSA providers, so each node (built-in, HDMI, USB DAC, Bluetooth) appears once. ALSA hw devices are listed separately as "(exclusive)" entries. Ids: `pw:<node.name>`, `alsa:hw:<card>`, `default`. The last used id is stored in the DB. If it is missing at start or disappears during playback, the engine falls back to the default output, keeps the position and notifies the UI.

## Deferred: crossfade and EQ

- EQ: insert `equalizer-10bands` into the filter bin before the tee. This is a pure filter-bin change.
- Crossfade: needs two decoding chains mixed with `audiomixer` (or two playbins and a volume ramp). The engine API (`set_next`, `TrackStarted`) does not assume playbin internals beyond `engine.rs`, so this can be added without touching the service layer.
