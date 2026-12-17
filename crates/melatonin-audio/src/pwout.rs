//! Native PipeWire output (docs/UI_FEEDBACK_2026-12-13.md A4, the "Tauon" design).
//!
//! GStreamer decodes (every format, gapless, ReplayGain) into an `appsink`; its samples go into a ring buffer that this
//! module owns, and a PipeWire stream pulls from the ring in its real-time callback. Everything that used to pop happens
//! at that last step, where nothing downstream can drop or delay samples:
//! - **pause** ramps the gain to zero over `fade_ms` and then stops taking samples from the ring (the rest stays queued);
//!   the call returns at once. **Resume** ramps up from the exact next sample. No flush, no seek-back.
//! - the stream **stays open** while paused or stopped, sending silence, so the device never sleeps between tracks or
//!   pauses (a sleeping USB DAC cuts the start of the next sound). The engine deactivates it after
//!   `keep_device_awake_secs` of silence so the device may sleep then.
//! - **seek/stop/load** ramp down, then [`PwOutput::reset`] discards what the ring holds; new samples ramp in.
//! - **position** is exact: every sample written carries its stream time ([`Timeline`]), and the callback counts what
//!   it hands to the device, minus PipeWire's reported delay.
//! - **volume** is applied here too (smoothed), so it reacts within one cycle instead of after the ring.
//!
//! Format: F32 interleaved stereo at [`RATE`]; GStreamer converts and resamples before the appsink.
//!
//! STATUS: done (2026-12-17), the default shared output. Pure parts tested ([`Mixer`], [`Timeline`]); measured on the
//! user's DAC with `examples/pause_probe.rs` (no pops, pause silent in ~15-20 ms, nothing cut). Not covered by the test
//! suite's engine tests, which use `fakesink`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pipewire as pw;
use pw::{properties::properties, spa};

use crate::tap::SpectrumTap;

/// Output sample rate (PipeWire's usual graph rate; it resamples if the graph runs at another).
pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Ring length: what GStreamer may decode ahead of the device. Pause and seek do not depend on it.
const RING_MS: u32 = 300;
/// Requested PipeWire quantum (frames): ~5 ms.
const QUANTUM: u32 = 256;
/// Starting from silence waits until the ring holds this much (frames, ~21 ms): right after a seek the decoder has
/// only a few ms ready, and running dry mid-ramp cut the sound (measured: a 0.03 jump on every seek).
const PREFILL: usize = 1024;
/// The shortest gate ramp, even with fades off (`fade_ms = 0`): a hard cut to silence clicks. ~3 ms is inaudible as
/// a fade (Tauon uses ~5).
const MIN_RAMP_MS: u32 = 3;
/// Volume changes glide over this long (no zipper noise).
const VOLUME_GLIDE_MS: f32 = 30.0;

/// Raised cosine: zero slope at both ends, so a ramp adds no click of its own.
fn shape(pos: f32) -> f32 {
    0.5 - 0.5 * (std::f32::consts::PI * pos.clamp(0.0, 1.0)).cos()
}

/// The per-sample gain stage of the callback: the play/pause gate (with its ramp) and the volume. Pure: it reads from
/// the ring's slices and writes the device buffer.
#[derive(Debug, Clone)]
pub struct Mixer {
    /// Gate position 0..=1 (0 = silent); applied through [`shape`].
    gate: f32,
    gate_step: f32,
    volume: f32,
    volume_step: f32,
}

/// What one [`Mixer::render`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rendered {
    /// Frames taken from the ring (to commit).
    pub consumed: usize,
    /// Of the output, the frames that carried ring audio (the rest is silence).
    pub audible: usize,
}

impl Mixer {
    pub fn new(fade_ms: u32, volume: f32) -> Self {
        let mut m = Self {
            gate: 0.0,
            gate_step: 1.0,
            volume,
            volume_step: 1.0 / (RATE as f32 * VOLUME_GLIDE_MS / 1000.0),
        };
        m.set_fade_ms(fade_ms);
        m
    }

    pub fn set_fade_ms(&mut self, fade_ms: u32) {
        self.gate_step = if fade_ms == 0 {
            1.0
        } else {
            1.0 / (RATE as f32 * fade_ms as f32 / 1000.0)
        };
    }

    /// Silent and staying silent: paused (or stopped) and the fade-out is complete.
    pub fn is_silent(&self, playing: bool) -> bool {
        !playing && self.gate <= 0.0
    }

    /// Fill `out` (interleaved stereo) from the ring's readable slices `a` then `b`. While `playing`, the gate opens
    /// and samples are consumed; when not, it closes and consumption stops the moment it reaches zero, so the samples
    /// after the fade stay in the ring for the resume.
    ///
    /// Starting from silence waits for [`PREFILL`] frames (unless `draining`: the end of the last track, play what is
    /// left). When this call cannot be filled (the ring runs dry), the gate closes over the last samples there are, so
    /// even an underrun fades instead of clicking; the next samples ramp in.
    pub fn render(
        &mut self,
        out: &mut [f32],
        a: &[f32],
        b: &[f32],
        playing: bool,
        volume: f32,
        draining: bool,
    ) -> Rendered {
        self.render_tapped(out, &mut [], a, b, playing, volume, draining)
    }

    /// [`Mixer::render`], and the same samples without the volume into `tap` (when it is as long as `out`): what the
    /// spectrum shows. It follows the pause/resume fade like the sound, but not the volume slider (user, 2026-12-17).
    #[allow(clippy::too_many_arguments)]
    pub fn render_tapped(
        &mut self,
        out: &mut [f32],
        tap: &mut [f32],
        a: &[f32],
        b: &[f32],
        playing: bool,
        volume: f32,
        draining: bool,
    ) -> Rendered {
        let tapped = tap.len() >= out.len();
        let frames = out.len() / CHANNELS;
        let available = (a.len() + b.len()) / CHANNELS;
        if self.gate <= 0.0 && available < PREFILL.min(frames.max(1) * 4) && !draining {
            out.fill(0.0);
            return Rendered {
                consumed: 0,
                audible: 0,
            };
        }
        let starving = available < frames;
        let mut consumed = 0;
        let mut audible = 0;
        for f in 0..frames {
            if !playing && self.gate <= 0.0 {
                out[f * CHANNELS..].fill(0.0);
                break;
            }
            if consumed >= available {
                self.gate = 0.0;
                out[f * CHANNELS..].fill(0.0);
                break;
            }
            // Running dry: close in time to reach zero on the last sample there is.
            let left = available - consumed;
            let closing = !playing || (starving && (left as f32) <= self.gate / self.gate_step + 1.0);
            self.gate = if !closing {
                (self.gate + self.gate_step).min(1.0)
            } else {
                (self.gate - self.gate_step).max(0.0)
            };
            self.volume = if self.volume < volume {
                (self.volume + self.volume_step).min(volume)
            } else {
                (self.volume - self.volume_step).max(volume)
            };
            let fade = shape(self.gate);
            let g = fade * self.volume;
            for c in 0..CHANNELS {
                let i = consumed * CHANNELS + c;
                let s = if i < a.len() { a[i] } else { b[i - a.len()] };
                out[f * CHANNELS + c] = s * g;
                if tapped {
                    tap[f * CHANNELS + c] = s * fade;
                }
            }
            consumed += 1;
            audible += 1;
        }
        Rendered { consumed, audible }
    }
}

/// Maps ring positions (absolute frame counts since the output started) to stream time (ns into the track).
#[derive(Debug, Default)]
pub struct Timeline {
    /// (first frame of a written buffer, its stream time). Ascending by frame.
    marks: VecDeque<(u64, u64)>,
}

impl Timeline {
    pub fn mark(&mut self, frame: u64, stream_ns: u64) {
        self.marks.push_back((frame, stream_ns));
        // Bounded: a 300 ms ring of 10 ms buffers needs ~30; old ones are pruned on query too.
        if self.marks.len() > 4096 {
            self.marks.pop_front();
        }
    }

    pub fn clear(&mut self) {
        self.marks.clear();
    }

    /// Stream time (ns) of ring frame `frame`, and drop the marks it has passed. Before the first mark (a seek whose
    /// new samples are not out yet), the first mark's time: that is where playback is about to continue.
    pub fn stream_ns_at(&mut self, frame: u64) -> Option<u64> {
        while self.marks.len() > 1 && self.marks[1].0 <= frame {
            self.marks.pop_front();
        }
        let &(start, ns) = self.marks.front()?;
        let past = frame.saturating_sub(start);
        Some(ns + past * 1_000_000_000 / u64::from(RATE))
    }
}

/// Shared between the engine, the appsink (producer) and the PipeWire callback (consumer).
struct Shared {
    playing: AtomicBool,
    /// The callback's report: the fade-out is complete and nothing is being taken from the ring.
    silent: AtomicBool,
    /// Frames ever written to the ring.
    written: AtomicU64,
    /// Frames ever taken from the ring (played or discarded).
    consumed: AtomicU64,
    /// Ring audio handed to the device, ever (the output's own timeline, for the spectrum).
    played: AtomicU64,
    /// Frames up to here are discarded instead of played ([`PwOutput::reset`]).
    discard_to: AtomicU64,
    /// Frames between the callback and the speaker (PipeWire's delay plus its resampler).
    delay: AtomicU64,
    volume_bits: AtomicU32,
    fade_ms: AtomicU32,
    /// The producer returns at once while set (a GStreamer flush is under way).
    flushing: AtomicBool,
    /// No more samples will come (end of the last track): play what is left without waiting for [`PREFILL`].
    draining: AtomicBool,
    timeline: Mutex<Timeline>,
    tap: Arc<SpectrumTap>,
    /// When the output last went silent (for letting the device sleep), as ms since `epoch`.
    silent_since_ms: AtomicU64,
    epoch: Instant,
}

enum Cmd {
    SetActive(bool),
    Quit,
}

/// The output stream. Create with [`PwOutput::start`]; dropping it closes the stream.
pub struct PwOutput {
    shared: Arc<Shared>,
    producer: Mutex<rtrb::Producer<f32>>,
    cmd: pw::channel::Sender<Cmd>,
    thread: Option<JoinHandle<()>>,
    active: AtomicBool,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PwError(String);

/// The producer was told to stop: a flush is under way.
#[derive(Debug)]
pub struct Flushing;

impl PwOutput {
    /// Connect a stream to `target` (a PipeWire node name; `None` = the default output). Fails when there is no
    /// PipeWire, so the engine can fall back to a GStreamer sink.
    pub fn start(target: Option<String>, fade_ms: u32, tap: Arc<SpectrumTap>) -> Result<Self, PwError> {
        let cap = (RATE * RING_MS / 1000) as usize * CHANNELS;
        let (producer, consumer) = rtrb::RingBuffer::<f32>::new(cap);
        let shared = Arc::new(Shared {
            playing: AtomicBool::new(false),
            silent: AtomicBool::new(true),
            written: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
            played: AtomicU64::new(0),
            discard_to: AtomicU64::new(0),
            delay: AtomicU64::new(0),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            fade_ms: AtomicU32::new(fade_ms.max(MIN_RAMP_MS)),
            flushing: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            timeline: Mutex::new(Timeline::default()),
            tap,
            silent_since_ms: AtomicU64::new(0),
            epoch: Instant::now(),
        });
        let (cmd_tx, cmd_rx) = pw::channel::channel::<Cmd>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("melatonin-pw".into())
            .spawn(move || {
                if let Err(e) = run(thread_shared, consumer, target, cmd_rx, &ready_tx) {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| PwError(e.to_string()))?;
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                shared,
                producer: Mutex::new(producer),
                cmd: cmd_tx,
                thread: Some(thread),
                active: AtomicBool::new(true),
            }),
            Ok(Err(e)) => Err(PwError(e)),
            Err(_) => Err(PwError("PipeWire did not answer".into())),
        }
    }

    /// Queue samples (interleaved stereo F32 at [`RATE`]) whose first frame is at `stream_ns`. Blocks while the ring
    /// is full (that is GStreamer's back-pressure), and returns early when a flush starts.
    pub fn write(&self, samples: &[f32], stream_ns: Option<u64>) -> Result<(), Flushing> {
        let mut producer = self.producer.lock();
        if self.shared.flushing.load(Ordering::Acquire) {
            return Err(Flushing);
        }
        if let Some(ns) = stream_ns {
            self.shared
                .timeline
                .lock()
                .mark(self.shared.written.load(Ordering::Acquire), ns);
        }
        let mut rest = samples;
        while !rest.is_empty() {
            if self.shared.flushing.load(Ordering::Acquire) {
                return Err(Flushing);
            }
            let n = producer.slots().min(rest.len()) / CHANNELS * CHANNELS;
            if n == 0 {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            if let Ok(chunk) = producer.write_chunk_uninit(n) {
                let written = chunk.fill_from_iter(rest[..n].iter().copied());
                self.shared
                    .written
                    .fetch_add((written / CHANNELS) as u64, Ordering::AcqRel);
                rest = &rest[written..];
            }
        }
        Ok(())
    }

    /// Open (`true`) or close the gate. Returns at once; the callback ramps.
    pub fn set_playing(&self, playing: bool) {
        if playing {
            self.set_active(true);
        }
        self.shared.playing.store(playing, Ordering::Release);
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    /// Close the gate and wait until the fade-out is complete (at most `ramp + 100 ms`). For seek, stop and load,
    /// which then discard the ring.
    pub fn fade_out_and_wait(&self) {
        self.shared.playing.store(false, Ordering::Release);
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        let deadline =
            Instant::now() + Duration::from_millis(u64::from(self.shared.fade_ms.load(Ordering::Relaxed)) + 100);
        while !self.shared.silent.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Start of a flush: the producer stops waiting for room and drops what it gets.
    pub fn begin_flush(&self) {
        self.shared.flushing.store(true, Ordering::Release);
    }

    /// After the flush: discard everything queued so far, forget its times, and take new samples again.
    pub fn reset(&self) {
        {
            // Holding the producer: nothing is half-written.
            let _p = self.producer.lock();
            let written = self.shared.written.load(Ordering::Acquire);
            self.shared.discard_to.store(written, Ordering::Release);
            self.shared.timeline.lock().clear();
            self.shared.tap.clear();
        }
        self.shared.draining.store(false, Ordering::Release);
        self.shared.flushing.store(false, Ordering::Release);
    }

    /// The decoder reached the end: what is queued is all there will be.
    pub fn set_draining(&self) {
        self.shared.draining.store(true, Ordering::Release);
    }

    /// Everything written has been handed to the device (or discarded). What is still between the callback and the
    /// speaker is a few ms ([`PwOutput::delay_ms`]).
    pub fn drained(&self) -> bool {
        self.shared.consumed.load(Ordering::Acquire) >= self.shared.written.load(Ordering::Acquire)
    }

    /// Frames ever written (the ring position the next sample will have).
    pub fn written_frames(&self) -> u64 {
        self.shared.written.load(Ordering::Acquire)
    }

    /// Ring position of the sample at the speaker now.
    pub fn heard_frames(&self) -> u64 {
        self.shared
            .consumed
            .load(Ordering::Acquire)
            .saturating_sub(self.shared.delay.load(Ordering::Acquire))
    }

    /// Time between the callback and the speaker.
    pub fn delay_ms(&self) -> u64 {
        self.shared.delay.load(Ordering::Acquire) * 1000 / u64::from(RATE)
    }

    /// Stream time (ns) of what is audible now.
    pub fn position_ns(&self) -> Option<u64> {
        let heard = self
            .shared
            .consumed
            .load(Ordering::Acquire)
            .saturating_sub(self.shared.delay.load(Ordering::Acquire))
            .max(self.shared.discard_to.load(Ordering::Acquire));
        self.shared.timeline.lock().stream_ns_at(heard)
    }

    /// The output's own timeline (ns) at the speaker, for the spectrum tap.
    pub fn audible_running_ns(&self) -> u64 {
        let played = self
            .shared
            .played
            .load(Ordering::Acquire)
            .saturating_sub(self.shared.delay.load(Ordering::Acquire));
        played * 1_000_000_000 / u64::from(RATE)
    }

    pub fn set_volume(&self, linear: f32) {
        self.shared
            .volume_bits
            .store(linear.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }

    pub fn set_fade_ms(&self, ms: u32) {
        self.shared.fade_ms.store(ms.max(MIN_RAMP_MS), Ordering::Release);
    }

    /// Let the device sleep after `secs` of silence (paused or stopped); 0 = as soon as it is silent.
    pub fn sleep_if_idle(&self, secs: u32) {
        if self.is_playing() || !self.shared.silent.load(Ordering::Acquire) {
            return;
        }
        let now = self.shared.epoch.elapsed().as_millis() as u64;
        let since = self.shared.silent_since_ms.load(Ordering::Acquire);
        if now.saturating_sub(since) >= u64::from(secs) * 1000 {
            self.set_active(false);
        }
    }

    fn set_active(&self, active: bool) {
        if self.active.swap(active, Ordering::AcqRel) != active {
            tracing::debug!(active, "PipeWire stream active");
            let _ = self.cmd.send(Cmd::SetActive(active));
        }
    }
}

impl Drop for PwOutput {
    fn drop(&mut self) {
        self.shared.flushing.store(true, Ordering::Release);
        let _ = self.cmd.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The PipeWire thread: a main loop with one playback stream.
fn run(
    shared: Arc<Shared>,
    mut consumer: rtrb::Consumer<f32>,
    target: Option<String>,
    cmd_rx: pw::channel::Receiver<Cmd>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| e.to_string())?;
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::AUDIO_CHANNELS => "2",
        *pw::keys::APP_NAME => "Melatonin",
        *pw::keys::NODE_NAME => "melatonin",
        *pw::keys::MEDIA_NAME => "Music",
        *pw::keys::NODE_LATENCY => format!("{QUANTUM}/{RATE}"),
    };
    if let Some(t) = &target {
        props.insert(*pw::keys::TARGET_OBJECT, t.as_str());
    }
    let stream = pw::stream::StreamRc::new(core, "Melatonin", props).map_err(|e| e.to_string())?;

    let mut mixer = Mixer::new(shared.fade_ms.load(Ordering::Relaxed), 1.0);
    let mut scratch: Vec<f32> = Vec::with_capacity(8192);
    // What the spectrum gets: the same samples before the volume.
    let mut tap_scratch: Vec<f32> = Vec::with_capacity(8192);
    let cb_shared = Arc::clone(&shared);
    let _listener = stream
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let s = &cb_shared;
            if let Ok(t) = stream.time() {
                let rate = t.rate();
                let delay_frames = if rate.denom > 0 {
                    (t.delay().max(0) as u64 * u64::from(rate.num) * u64::from(RATE)) / u64::from(rate.denom)
                } else {
                    0
                } + t.buffered();
                s.delay.store(delay_frames, Ordering::Release);
            }
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else { return };
            let stride = CHANNELS * std::mem::size_of::<f32>();
            let frames = match data.data() {
                Some(bytes) => {
                    let max = bytes.len() / stride;
                    let frames = if requested > 0 { requested.min(max) } else { max };
                    // Discard what a reset left behind.
                    let consumed = s.consumed.load(Ordering::Acquire);
                    let discard = s.discard_to.load(Ordering::Acquire).saturating_sub(consumed) as usize;
                    if discard > 0 {
                        let n = (consumer.slots() / CHANNELS).min(discard);
                        if let Ok(chunk) = consumer.read_chunk(n * CHANNELS) {
                            chunk.commit_all();
                        }
                        s.consumed.fetch_add(n as u64, Ordering::AcqRel);
                    }
                    mixer.set_fade_ms(s.fade_ms.load(Ordering::Relaxed));
                    let playing = s.playing.load(Ordering::Acquire);
                    let volume = f32::from_bits(s.volume_bits.load(Ordering::Acquire));
                    let draining = s.draining.load(Ordering::Acquire);
                    scratch.clear();
                    scratch.resize(frames * CHANNELS, 0.0);
                    tap_scratch.clear();
                    tap_scratch.resize(frames * CHANNELS, 0.0);
                    let still_discarding = s.discard_to.load(Ordering::Acquire) > s.consumed.load(Ordering::Acquire);
                    let readable = if still_discarding {
                        0
                    } else {
                        consumer.slots() / CHANNELS
                    };
                    let rendered = match consumer.read_chunk(readable * CHANNELS) {
                        Ok(chunk) => {
                            let (a, b) = chunk.as_slices();
                            let r =
                                mixer.render_tapped(&mut scratch, &mut tap_scratch, a, b, playing, volume, draining);
                            chunk.commit(r.consumed * CHANNELS);
                            r
                        }
                        Err(_) => {
                            mixer.render_tapped(&mut scratch, &mut tap_scratch, &[], &[], playing, volume, draining)
                        }
                    };
                    for (dst, v) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(scratch.iter()) {
                        *dst = v.to_le_bytes();
                    }
                    if rendered.consumed > 0 {
                        let start = s.played.fetch_add(rendered.audible as u64, Ordering::AcqRel);
                        s.consumed.fetch_add(rendered.consumed as u64, Ordering::AcqRel);
                        s.tap.try_push(
                            &tap_scratch[..rendered.audible * CHANNELS],
                            CHANNELS,
                            RATE,
                            start * 1_000_000_000 / u64::from(RATE),
                        );
                    }
                    let silent = mixer.is_silent(playing);
                    if silent && !s.silent.load(Ordering::Relaxed) {
                        s.silent_since_ms
                            .store(s.epoch.elapsed().as_millis() as u64, Ordering::Release);
                    }
                    s.silent.store(silent, Ordering::Release);
                    frames
                }
                None => 0,
            };
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = stride as i32;
            *chunk.size_mut() = (stride * frames) as u32;
        })
        .register()
        .map_err(|e| e.to_string())?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(CHANNELS as u32);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let pod = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Format,
            id: spa::sys::SPA_PARAM_EnumFormat,
            properties: info.into(),
        }),
    )
    .map_err(|e| format!("{e:?}"))?
    .0
    .into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&pod).ok_or("bad format pod")?];
    stream
        .connect(
            spa::utils::Direction::Output,
            None,
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )
        .map_err(|e| e.to_string())?;

    let _cmds = cmd_rx.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        let stream = stream.clone();
        move |cmd| match cmd {
            Cmd::SetActive(a) => {
                let _ = stream.set_active(a);
            }
            Cmd::Quit => mainloop.quit(),
        }
    });
    let _ = ready.send(Ok(()));
    tracing::info!(?target, "PipeWire output open");
    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|_| [1.0, 1.0]).collect()
    }

    #[test]
    fn plays_with_a_ramp_in_and_consumes_what_it_plays() {
        let mut m = Mixer::new(1, 1.0); // 48 frames ramp
        let src = tone(100);
        let mut out = vec![0.0; 200];
        let r = m.render(&mut out, &src, &[], true, 1.0, true);
        assert_eq!(
            r,
            Rendered {
                consumed: 100,
                audible: 100
            }
        );
        assert!(out[0] < 0.01, "starts near zero: {}", out[0]);
        assert!(
            out.chunks(2)
                .take(48)
                .map(|f| f[0])
                .collect::<Vec<_>>()
                .windows(2)
                .all(|w| w[1] >= w[0])
        );
        assert!((out[2 * 60] - 1.0).abs() < 1e-6, "full after the ramp");
    }

    #[test]
    fn pause_fades_out_then_keeps_the_rest_in_the_ring() {
        let mut m = Mixer::new(1, 1.0);
        let src = tone(1000);
        let mut out = vec![0.0; 200];
        m.render(&mut out, &src, &[], true, 1.0, true);
        // Pause: ~48 frames of ramp are consumed, then nothing more.
        let mut out = vec![0.0; 400];
        let r = m.render(&mut out, &src, &[], false, 1.0, true);
        assert!(r.consumed > 40 && r.consumed <= 49, "{r:?}");
        assert!(out[2 * r.consumed..].iter().all(|v| *v == 0.0));
        assert!(m.is_silent(false));
        // Still paused: consumes nothing.
        let r = m.render(&mut out, &src, &[], false, 1.0, true);
        assert_eq!(r.consumed, 0);
        // Resume ramps in again from silence.
        let r = m.render(&mut out, &src, &[], true, 1.0, true);
        assert_eq!(r.consumed, 200);
        assert!(out[0] < 0.01);
    }

    #[test]
    fn running_out_of_samples_closes_the_gate_so_the_next_ones_ramp_in() {
        let mut m = Mixer::new(1, 1.0);
        let mut out = vec![0.0; 200];
        m.render(&mut out, &tone(200), &[], true, 1.0, true);
        let r = m.render(&mut out, &tone(10), &[], true, 1.0, true);
        assert_eq!(r.consumed, 10);
        assert!(out[20..].iter().all(|v| *v == 0.0));
        m.render(&mut out, &tone(100), &[], true, 1.0, true);
        assert!(out[0] < 0.01, "ramps in after an underrun: {}", out[0]);
    }

    #[test]
    fn starting_waits_for_a_prefill_unless_draining() {
        let mut m = Mixer::new(1, 1.0);
        let mut out = vec![0.0; 512];
        // 300 frames queued after a seek: not enough to start.
        let r = m.render(&mut out, &tone(300), &[], true, 1.0, false);
        assert_eq!(r.consumed, 0);
        assert!(out.iter().all(|v| *v == 0.0));
        // Enough: starts.
        let r = m.render(&mut out, &tone(2000), &[], true, 1.0, false);
        assert_eq!(r.consumed, 256);
        // At the end of the last track the rest plays even if short.
        let mut m = Mixer::new(1, 1.0);
        let r = m.render(&mut out, &tone(300), &[], true, 1.0, true);
        assert_eq!(r.consumed, 256);
    }

    /// Regression (2026-12-17, measured): running dry mid-cycle cut the sound from 0.04 to zero on every seek.
    #[test]
    fn running_dry_fades_instead_of_cutting() {
        let mut m = Mixer::new(1, 1.0); // 48-frame ramp
        let mut out = vec![0.0; 512];
        m.render(&mut out, &tone(5000), &[], true, 1.0, false);
        // Only 100 frames left for a 256-frame cycle.
        let r = m.render(&mut out, &tone(100), &[], true, 1.0, false);
        assert_eq!(r.consumed, 100);
        let last = out[2 * 99];
        assert!(last.abs() < 0.01, "faded to ~0 at the last sample: {last}");
        let jumps = out
            .windows(2)
            .step_by(2)
            .map(|w| 0.0f32.max((w[0] - w[1]).abs()))
            .fold(0.0, f32::max);
        assert!(jumps < 0.1, "no step: {jumps}");
    }

    #[test]
    fn reads_across_the_ring_wrap() {
        let mut m = Mixer::new(0, 1.0);
        let a: Vec<f32> = vec![0.1, 0.1, 0.2, 0.2];
        let b: Vec<f32> = vec![0.3, 0.3];
        let mut out = vec![0.0; 6];
        let r = m.render(&mut out, &a, &b, true, 1.0, true);
        assert_eq!(r.consumed, 3);
        assert_eq!(out, vec![0.1, 0.1, 0.2, 0.2, 0.3, 0.3]);
    }

    #[test]
    fn volume_glides() {
        let mut m = Mixer::new(0, 1.0);
        let mut out = vec![0.0; 20];
        m.render(&mut out, &tone(10), &[], true, 0.0, true);
        assert!(out[0] > 0.9 && out[18] < out[0], "{out:?}");
    }

    #[test]
    fn spectrum_tap_ignores_the_volume() {
        // Regression (user, 2026-12-17): the spectrum shrank with the volume slider.
        let mut m = Mixer::new(0, 0.1);
        let (mut out, mut tap) = (vec![0.0; 40], vec![0.0; 40]);
        let r = m.render_tapped(&mut out, &mut tap, &tone(20), &[], true, 0.1, true);
        assert_eq!(r.audible, 20);
        assert!(tap.iter().any(|v| *v > 0.5), "{tap:?}");
        for (o, t) in out.iter().zip(&tap) {
            assert!((o - t * 0.1).abs() < 1e-6, "out {o} tap {t}");
        }
    }

    #[test]
    fn timeline_maps_frames_to_stream_time() {
        let mut t = Timeline::default();
        t.mark(0, 10_000_000_000);
        t.mark(480, 10_010_000_000);
        assert_eq!(t.stream_ns_at(0), Some(10_000_000_000));
        assert_eq!(t.stream_ns_at(240), Some(10_005_000_000));
        assert_eq!(t.stream_ns_at(960), Some(10_020_000_000));
        // After a reset, before the new samples are out: where playback continues.
        t.clear();
        t.mark(5000, 42_000_000_000);
        assert_eq!(t.stream_ns_at(4000), Some(42_000_000_000));
    }
}
