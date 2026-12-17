//! GStreamer playback engine (spec §12). Decision record: docs/AUDIO.md.
//!
//! Pipeline: `playbin` (video/text/vis disabled) with
//!
//! ```text
//! audio-filter = [rgvolume ! rglimiter !] tee ─┬─► (to playsink / audio-sink)
//!                                              └─► queue(leaky) ! audioconvert ! F32 ! appsink → SpectrumTap
//! audio-sink   = shared outputs (default, PipeWire devices): audioconvert ! audioresample ! F32 48 kHz ! appsink,
//!                feeding our own PipeWire stream (`pwout.rs`, the Tauon design: fades, pause and volume at the
//!                device edge, the stream stays open). Fallbacks, and exclusive mode: pulsesink (through
//!                pipewire-pulse; pipewiresink stutters at each stream start) or the GstDevice's own element
//!                (alsasink hw:… for exclusive, …)
//! ```
//!
//! With the PipeWire output, playbin runs (PLAYING) whenever a track is loaded: pause closes the output's gate and
//! GStreamer simply waits on the full ring. The engine keeps its own [`PlayState`] for that path.
//!
//! Gapless: the controller keeps the NEXT file registered with [`Engine::set_next`]. On
//! playbin's `about-to-finish` (streaming thread) the engine sets it as the new `uri`.
//! When the new stream actually starts (`STREAM_START`), [`EngineEvent::TrackStarted`]
//! is emitted and the controller advances its queue. If nothing is registered, playback
//! ends with [`EngineEvent::EndOfStream`].
//!
//! Fades: pause, stop, seek and manual starts fade over `fade_ms`, in the PipeWire output's gate (`pwout.rs`) or, on
//! the fallback sinks, in a probe at the sink's input (`fade.rs`); gapless transitions do not.
//!
//! Bit-perfect mode: no fades, no rgvolume/rglimiter, `native-audio` flag (no audioconvert or
//! audioresample inside playsink), no soft volume, volume locked at 100%.
//!
//! Threading: all methods may be called from any thread. Bus messages are handled on
//! the engine's own thread and forwarded as [`EngineEvent`]s over a channel.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;
use melatonin_core::config::{PlaybackConfig, ReplayGainMode};
use parking_lot::Mutex;

use crate::devices::{self, DEFAULT_DEVICE_ID, DeviceWatcher, OutputDevice};
use crate::fade::Fade;
use crate::pwout::PwOutput;
use crate::tap::SpectrumTap;

#[derive(Debug, Clone, PartialEq)]
pub struct EngineSettings {
    pub replaygain: ReplayGainMode,
    pub preamp_db: f64,
    pub fallback_db: f64,
    pub clipping_prevention: bool,
    pub bit_perfect: bool,
    pub exclusive: bool,
    /// Fade length in ms for pause, stop, seek and manual starts (0 = off). Not applied in bit-perfect mode.
    pub fade_ms: u32,
    /// Length of the sound server stream's buffer in ms (0 = the sink's default, 200 ms). A shorter buffer makes
    /// pausing and seeking react sooner; too short can crackle.
    pub output_buffer_ms: u32,
    /// Keep the shared output awake this many seconds after a pause or stop, and at launch (`keepawake.rs`).
    pub keep_device_awake_secs: u32,
}

impl From<&PlaybackConfig> for EngineSettings {
    fn from(c: &PlaybackConfig) -> Self {
        Self {
            replaygain: c.replaygain,
            preamp_db: c.replaygain_preamp_db,
            fallback_db: c.replaygain_fallback_db,
            clipping_prevention: c.clipping_prevention,
            // Exclusive implies bit-perfect: there is nothing to gain from DSP on a hw device we own.
            bit_perfect: c.bit_perfect || c.exclusive,
            exclusive: c.exclusive,
            fade_ms: c.fade_ms,
            output_buffer_ms: c.output_buffer_ms,
            keep_device_awake_secs: c.keep_device_awake_secs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayState {
    Stopped,
    Paused,
    Playing,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    StateChanged(PlayState),
    /// A file started playing: after `load` or after a gapless transition.
    TrackStarted(PathBuf),
    /// The last file ended and no next file was registered.
    EndOfStream,
    Error {
        path: Option<PathBuf>,
        message: String,
    },
    DurationChanged(Option<u64>),
    DevicesChanged(Vec<OutputDevice>),
    /// The selected device vanished or failed. Playback moved to the default output.
    DeviceFallback {
        requested: String,
        reason: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("GStreamer initialization failed: {0}")]
    Init(String),
    #[error("missing GStreamer element `{0}`. Install the matching gst-plugins package")]
    MissingElement(&'static str),
    #[error("{0}")]
    Gst(String),
}

struct Inner {
    playbin: gst::Element,
    tap: Arc<SpectrumTap>,
    /// The caps (format, rate, channels) the sink received, each new one once. In normal
    /// playback mode this must stay one entry: a format change mid-stream is what made the sink play noise.
    output_formats: Arc<Mutex<Vec<String>>>,
    next: Mutex<Option<PathBuf>>,
    /// Set in about-to-finish, consumed at STREAM_START.
    queued: Mutex<Option<PathBuf>>,
    current: Mutex<Option<PathBuf>>,
    /// Group id of the last announced stream; playbin may post STREAM_START more than once per stream.
    last_group: Mutex<Option<gst::GroupId>>,
    /// Set while the pipeline re-prerolls the *same* file (settings or device change): the STREAM_START
    /// that follows must not be announced as a new track.
    restarting: AtomicBool,
    settings: Mutex<EngineSettings>,
    device_id: Mutex<String>,
    watcher: Mutex<Option<DeviceWatcher>>,
    latency_ns: AtomicU64,
    /// Linear volume the user chose (re-applied when leaving bit-perfect mode).
    user_volume: Mutex<f64>,
    events: Sender<EngineEvent>,
    shutdown: AtomicBool,
    sink_override: Option<String>,
    /// The sound card held for exclusive mode (card number, reservation).
    reservation: Mutex<Option<(String, crate::reserve::Reservation)>>,
    /// Fades around manual transport changes (`fade.rs`); its probe exists only outside bit-perfect mode.
    fade: Arc<Fade>,
    keep_awake: crate::keepawake::KeepAwake,
    /// The native PipeWire output and the node it targets (`None` target = the default output). `None` output = a
    /// GStreamer sink plays (exclusive, bit-perfect, tests, no PipeWire).
    pw: Mutex<Option<(Arc<PwOutput>, Option<String>)>>,
    /// The play state on the PipeWire path (playbin itself stays PLAYING while paused).
    pw_state: Mutex<PlayState>,
    /// EOS reached the appsink; announced once the ring has played out.
    eos_pending: AtomicBool,
    /// A track whose STREAM_START arrived, announced once its first sample is audible: (ring position, path).
    pending_start: Mutex<Option<(u64, Option<PathBuf>)>>,
}

pub struct Engine {
    inner: Arc<Inner>,
    bus_thread: Option<JoinHandle<()>>,
}

fn make(name: &'static str) -> Result<gst::Element, EngineError> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|_| EngineError::MissingElement(name))
}

impl Engine {
    /// Honors `MELATONIN_AUDIO_SINK=<element>` (debugging: e.g. `fakesink`).
    pub fn new(settings: EngineSettings, device_id: &str, events: Sender<EngineEvent>) -> Result<Self, EngineError> {
        Self::with_sink_override(settings, device_id, events, std::env::var("MELATONIN_AUDIO_SINK").ok())
    }

    /// Like [`Engine::new`], but always uses the named sink element (tests).
    pub fn with_sink_override(
        settings: EngineSettings,
        device_id: &str,
        events: Sender<EngineEvent>,
        sink_override: Option<String>,
    ) -> Result<Self, EngineError> {
        gst::init().map_err(|e| EngineError::Init(e.to_string()))?;
        let playbin = make("playbin")?;
        let tap = Arc::new(SpectrumTap::new());
        let fade = Arc::new(Fade::new(settings.fade_ms));
        let inner = Arc::new(Inner {
            playbin,
            tap,
            output_formats: Arc::new(Mutex::new(Vec::new())),
            next: Mutex::new(None),
            queued: Mutex::new(None),
            current: Mutex::new(None),
            last_group: Mutex::new(None),
            restarting: AtomicBool::new(false),
            settings: Mutex::new(settings),
            device_id: Mutex::new(device_id.to_string()),
            watcher: Mutex::new(DeviceWatcher::start()),
            latency_ns: AtomicU64::new(0),
            user_volume: Mutex::new(1.0),
            events,
            shutdown: AtomicBool::new(false),
            sink_override,
            reservation: Mutex::new(None),
            fade,
            keep_awake: Default::default(),
            pw: Mutex::new(None),
            pw_state: Mutex::new(PlayState::Stopped),
            eos_pending: AtomicBool::new(false),
            pending_start: Mutex::new(None),
        });
        inner.configure_pipeline()?;
        // A DAC asleep since before launch would cut the start of the first track.
        inner.keep_device_awake();

        let weak: Weak<Inner> = Arc::downgrade(&inner);
        inner.playbin.connect("about-to-finish", false, move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.on_about_to_finish();
            }
            None
        });

        let thread_inner = Arc::clone(&inner);
        let bus_thread = std::thread::Builder::new()
            .name("melatonin-audio-bus".into())
            .spawn(move || thread_inner.bus_loop())
            .map_err(|e| EngineError::Gst(e.to_string()))?;

        Ok(Self {
            inner,
            bus_thread: Some(bus_thread),
        })
    }

    /// The audio output element, for tests that inspect what reaches it.
    #[doc(hidden)]
    pub fn audio_sink(&self) -> Option<gst::Element> {
        self.inner.playbin.property::<Option<gst::Element>>("audio-sink")
    }

    pub fn spectrum_tap(&self) -> Arc<SpectrumTap> {
        Arc::clone(&self.inner.tap)
    }

    /// The distinct formats the sink received since the engine started, e.g. `"F32LE 44100 Hz 2 ch"`. Outside
    /// bit-perfect mode there is exactly one per rate and channel layout, whatever files play.
    pub fn output_formats(&self) -> Vec<String> {
        self.inner.output_formats.lock().clone()
    }

    /// Load and (optionally) start a file, replacing whatever plays.
    pub fn load(&self, path: &Path, play: bool, start_ms: u64) -> Result<(), EngineError> {
        let i = &self.inner;
        *i.next.lock() = None;
        *i.queued.lock() = None;
        *i.last_group.lock() = None;
        i.restarting.store(false, Ordering::SeqCst);
        if let Some(out) = i.pw_out() {
            return i.pw_load(&out, path, play, start_ms);
        }
        // Fade the old track out before cutting it, and the new one in (both only when something is audible).
        self.fade_out_and_wait();
        *i.current.lock() = Some(path.to_path_buf());
        i.tap.clear();
        let uri = path_to_uri(path)?;
        i.fade.fade_in_after_flush();
        i.playbin
            .set_state(gst::State::Ready)
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        i.playbin.set_property("uri", &uri);
        i.playbin
            .set_state(gst::State::Paused)
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        if start_ms > 0 {
            // Wait for preroll so the seek lands.
            let _ = i.playbin.state(gst::ClockTime::from_seconds(5));
            self.seek(start_ms);
        }
        if play {
            i.playbin
                .set_state(gst::State::Playing)
                .map_err(|e| EngineError::Gst(e.to_string()))?;
        }
        Ok(())
    }

    /// Register (or clear) the file to continue with gaplessly.
    pub fn set_next(&self, path: Option<PathBuf>) {
        *self.inner.next.lock() = path;
    }

    pub fn play(&self) {
        if self.inner.current.lock().is_none() {
            return;
        }
        if let Some(out) = self.inner.pw_out() {
            // After the end of the queue playbin is READY: start the track again from its beginning.
            if self.inner.playbin.current_state() != gst::State::Playing {
                let _ = self.inner.playbin.set_state(gst::State::Playing);
            }
            out.set_playing(true);
            self.inner.set_pw_state(PlayState::Playing);
            return;
        }
        let _ = self.inner.playbin.set_state(gst::State::Playing);
    }

    /// Pause after a short fade-out. The sink still holds audio that was faded to silence, so the stream is
    /// moved back to where the silence starts: resuming loses nothing and fades in from there.
    pub fn pause(&self) {
        let i = &self.inner;
        if let Some(out) = i.pw_out() {
            // Returns at once: the output fades out and keeps the rest queued (pwout.rs).
            out.set_playing(false);
            i.set_pw_state(PlayState::Paused);
            return;
        }
        let silent = self.fade_out_and_wait();
        let _ = i.playbin.set_state(gst::State::Paused);
        i.keep_device_awake();
        if i.fade_enabled() {
            if let Some(t) = silent {
                let cut_rt = i.sink_stream_to_running_ns(t);
                // Back by the silence the fade-in holds after this flush, so the music resumes exactly where
                // it faded out (fade.rs).
                let (to, hold) = i.fade.held_seek(t);
                i.fade.fade_in_after_flush_held(hold);
                let _ = i.playbin.state(gst::ClockTime::from_seconds(2));
                // Keep the spectrum's history across the seek-back (it looks as it did before the fades existed).
                if let Some(rt) = cut_rt {
                    i.tap.continue_after(rt);
                }
                let sought = i.playbin.seek_simple(
                    gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                    gst::ClockTime::from_nseconds(to),
                );
                if sought.is_err() {
                    i.tap.cancel_continue();
                }
            } else {
                i.fade.fade_in();
            }
        }
    }

    /// While playing (outside bit-perfect mode): fade out, then wait until the silence is audible. Returns the
    /// stream time (ns) where the silence starts. Blocks the caller (the player thread) for about the sink's
    /// buffered time; never longer than the ramp plus 800 ms.
    fn fade_out_and_wait(&self) -> Option<u64> {
        let i = &self.inner;
        if !i.fade_enabled() || i.playbin.current_state() != gst::State::Playing {
            return None;
        }
        i.fade.fade_out();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(u64::from(i.fade.ramp_ms()) + 800);
        while Instant::now() < deadline {
            if let Some(silent) = i.fade.silent_from_ns()
                && i.sink_position_ns().is_some_and(|p| p >= silent)
            {
                tracing::trace!(waited_ms = started.elapsed().as_millis() as u64, "fade-out audible");
                return Some(silent);
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        tracing::debug!("fade-out: gave up waiting for the silence to be audible");
        i.fade.silent_from_ns()
    }

    pub fn stop(&self) {
        let i = &self.inner;
        *i.next.lock() = None;
        *i.queued.lock() = None;
        i.restarting.store(false, Ordering::SeqCst);
        if let Some(out) = i.pw_out() {
            out.fade_out_and_wait();
            out.begin_flush();
            let _ = i.playbin.set_state(gst::State::Ready);
            out.reset();
            i.eos_pending.store(false, Ordering::SeqCst);
            *i.pending_start.lock() = None;
            i.set_pw_state(PlayState::Stopped);
            return;
        }
        self.fade_out_and_wait();
        let _ = i.playbin.set_state(gst::State::Ready);
        i.keep_device_awake();
        i.fade.fade_in_after_flush();
        i.tap.clear();
        let _ = i.events.send(EngineEvent::StateChanged(PlayState::Stopped));
    }

    pub fn seek(&self, ms: u64) {
        if let Some(out) = self.inner.pw_out() {
            self.inner.pw_seek(&out, ms);
            return;
        }
        self.fade_out_and_wait();
        // Seek a little earlier and hold silence there, so the music is heard from exactly `ms` (fade.rs).
        let (to, hold) = self.inner.fade.held_seek(ms * 1_000_000);
        self.inner.fade.fade_in_after_flush_held(hold);
        let _ = self.inner.playbin.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::ClockTime::from_nseconds(to),
        );
    }

    /// Position of the audio at the output. Not `playbin`'s answer: that is the furthest sink, and the spectrum's
    /// unsynced appsink runs ahead of the output by playsink's queue (about 1 s), which made lyrics and the seek bar early.
    pub fn position_ms(&self) -> Option<u64> {
        if let Some(out) = self.inner.pw_out()
            && let Some(ns) = out.position_ns()
        {
            return Some(ns / 1_000_000);
        }
        self.inner
            .sink_position_ns()
            .or_else(|| {
                self.inner
                    .playbin
                    .query_position::<gst::ClockTime>()
                    .map(|t| t.nseconds())
            })
            .map(|ns| ns / 1_000_000)
    }

    pub fn duration_ms(&self) -> Option<u64> {
        self.inner
            .playbin
            .query_duration::<gst::ClockTime>()
            .map(|t| t.mseconds())
    }

    pub fn state(&self) -> PlayState {
        if self.inner.pw_out().is_some() {
            return *self.inner.pw_state.lock();
        }
        map_state(self.inner.playbin.current_state())
    }

    /// Running time (ns) of the audio currently coming out of the speakers.
    /// From the output's position when it has one: while paused after the pause's seek-back, the pipeline's own
    /// running time is stale (it resets only on resume), and the frozen spectrum would show a later moment.
    /// During playback both agree to the ms (measured through pulsesink).
    pub fn audible_running_time(&self) -> Option<u64> {
        if let Some(out) = self.inner.pw_out() {
            return Some(out.audible_running_ns());
        }
        if let Some(rt) = self
            .inner
            .sink_position_ns()
            .and_then(|p| self.inner.sink_stream_to_running_ns(p))
        {
            return Some(rt);
        }
        let rt = self.inner.playbin.current_running_time()?.nseconds();
        Some(rt.saturating_sub(self.inner.latency_ns.load(Ordering::Relaxed)))
    }

    /// Volume on a perceptual (cubic) 0..=1 scale, as volume sliders expect.
    /// Ignored in bit-perfect mode.
    pub fn set_volume(&self, cubic: f64) {
        let linear = gst_audio::StreamVolume::convert_volume(
            gst_audio::StreamVolumeFormat::Cubic,
            gst_audio::StreamVolumeFormat::Linear,
            cubic.clamp(0.0, 1.0),
        );
        *self.inner.user_volume.lock() = linear;
        if let Some(out) = self.inner.pw_out() {
            out.set_volume(linear as f32);
        } else if !self.inner.settings.lock().bit_perfect {
            self.inner.playbin.set_property("volume", linear);
        }
    }

    pub fn volume(&self) -> f64 {
        let linear: f64 = *self.inner.user_volume.lock();
        gst_audio::StreamVolume::convert_volume(
            gst_audio::StreamVolumeFormat::Linear,
            gst_audio::StreamVolumeFormat::Cubic,
            linear,
        )
    }

    pub fn volume_locked(&self) -> bool {
        self.inner.settings.lock().bit_perfect
    }

    /// Apply new ReplayGain/bit-perfect/exclusive settings. Rebuilds the pipeline tail
    /// and resumes at the same position.
    pub fn set_settings(&self, settings: EngineSettings) -> Result<(), EngineError> {
        if *self.inner.settings.lock() == settings {
            return Ok(());
        }
        *self.inner.settings.lock() = settings;
        let r = self.inner.reconfigure_preserving_position();
        self.inner.keep_device_awake();
        r
    }

    pub fn devices(&self) -> Vec<OutputDevice> {
        self.inner.list_devices()
    }

    pub fn current_device(&self) -> String {
        self.inner.device_id.lock().clone()
    }

    pub fn set_device(&self, id: &str) -> Result<(), EngineError> {
        *self.inner.device_id.lock() = id.to_string();
        let r = self.inner.reconfigure_preserving_position();
        self.inner.keep_device_awake();
        r
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.inner.shutdown.store(true, Ordering::Relaxed);
        self.inner.keep_awake.stop();
        if let Some(out) = self.inner.pw_out() {
            out.begin_flush();
        }
        let _ = self.inner.playbin.set_state(gst::State::Null);
        *self.inner.pw.lock() = None;
        if let Some(t) = self.bus_thread.take() {
            let _ = t.join();
        }
    }
}

fn path_to_uri(path: &Path) -> Result<String, EngineError> {
    gst::glib::filename_to_uri(path, None)
        .map(|u| u.to_string())
        .map_err(|e| EngineError::Gst(format!("{}: {e}", path.display())))
}

fn map_state(s: gst::State) -> PlayState {
    match s {
        gst::State::Playing => PlayState::Playing,
        gst::State::Paused => PlayState::Paused,
        _ => PlayState::Stopped,
    }
}

impl Inner {
    fn on_about_to_finish(&self) {
        // Called on a streaming thread: no blocking work here.
        let Some(next) = self.next.lock().take() else { return };
        match path_to_uri(&next) {
            Ok(uri) => {
                self.playbin.set_property("uri", &uri);
                *self.queued.lock() = Some(next);
            }
            Err(e) => {
                let _ = self.events.send(EngineEvent::Error {
                    path: Some(next),
                    message: e.to_string(),
                });
            }
        }
    }

    /// (Re)build flags, audio-filter and audio-sink. Pipeline must be in NULL/READY.
    fn configure_pipeline(&self) -> Result<(), EngineError> {
        let s = self.settings.lock().clone();
        if let Some(out) = self.ensure_pw(&s) {
            self.playbin.set_property_from_str("flags", "audio");
            self.playbin
                .set_property("audio-filter", &self.build_filter(&s, false)?);
            let sink = self.build_pw_sink(&out)?;
            self.watch_sink_formats(&sink);
            self.playbin.set_property("audio-sink", &sink);
            self.playbin.set_property("volume", 1.0f64);
            out.set_volume(*self.user_volume.lock() as f32);
            out.set_fade_ms(s.fade_ms);
            self.keep_awake.stop();
            return Ok(());
        }
        let flags = if s.bit_perfect {
            "audio+native-audio"
        } else {
            "audio+soft-volume"
        };
        self.playbin.set_property_from_str("flags", flags);
        self.playbin.set_property("audio-filter", &self.build_filter(&s, true)?);
        let sink = self.build_sink(&s)?;
        self.watch_sink_formats(&sink);
        // The fade runs on the sink's input: upstream of playsink's queue it would be ~1 s ahead of the speakers.
        if !s.bit_perfect
            && s.fade_ms > 0
            && let Some(pad) = sink.static_pad("sink")
        {
            self.install_fade_probe(&pad);
        }
        self.playbin.set_property("audio-sink", &sink);
        let vol = if s.bit_perfect { 1.0 } else { *self.user_volume.lock() };
        self.playbin.set_property("volume", vol);
        Ok(())
    }

    /// Record every distinct caps the sink receives (see `output_formats`).
    fn watch_sink_formats(&self, sink: &gst::Element) {
        let Some(pad) = sink.static_pad("sink") else {
            return;
        };
        let seen = Arc::clone(&self.output_formats);
        pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
            if let Some(gst::PadProbeData::Event(ev)) = &info.data
                && let gst::EventView::Caps(c) = ev.view()
                && let Some(st) = c.caps().structure(0)
            {
                let text = format!(
                    "{} {} Hz {} ch",
                    st.get::<&str>("format").unwrap_or("?"),
                    st.get::<i32>("rate").unwrap_or(0),
                    st.get::<i32>("channels").unwrap_or(0)
                );
                let mut seen = seen.lock();
                if seen.last() != Some(&text) {
                    tracing::debug!("audio sink format: {text}");
                    seen.push(text);
                }
            }
            gst::PadProbeReturn::Ok
        });
    }

    /// Stream position (ns) of the audio output itself. `playbin`'s own position query answers with the
    /// furthest sink, which includes the spectrum's unsynced appsink: that runs ahead of what is audible.
    fn sink_position_ns(&self) -> Option<u64> {
        let sink = self.playbin.property::<Option<gst::Element>>("audio-sink")?;
        sink.query_position::<gst::ClockTime>().map(|t| t.nseconds())
    }

    /// Running time of a stream time at the audio output (both are per-segment; the spectrum tap uses running time).
    fn sink_stream_to_running_ns(&self, stream_ns: u64) -> Option<u64> {
        let sink = self.playbin.property::<Option<gst::Element>>("audio-sink")?;
        let event = sink.static_pad("sink")?.sticky_event::<gst::event::Segment>(0)?;
        let seg = event.segment().downcast_ref::<gst::ClockTime>()?.clone();
        let ts = seg.position_from_stream_time(gst::ClockTime::from_nseconds(stream_ns))?;
        seg.to_running_time(ts).map(|t| t.nseconds())
    }

    fn fade_enabled(&self) -> bool {
        let s = self.settings.lock();
        !s.bit_perfect && s.fade_ms > 0
    }

    /// Apply [`Fade`] to the buffers entering the audio sink. Outside bit-perfect mode the filter bin makes them
    /// F32; any other format is passed through unfaded.
    fn install_fade_probe(&self, pad: &gst::Pad) {
        let fade = Arc::clone(&self.fade);
        pad.add_probe(
            gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM,
            move |pad, info| {
                if let Some(gst::PadProbeData::Event(ev)) = &info.data {
                    if let gst::EventView::Segment(_) = ev.view() {
                        fade.on_segment();
                    }
                    return gst::PadProbeReturn::Ok;
                }
                if !fade.is_active() {
                    return gst::PadProbeReturn::Ok;
                }
                let Some(audio) = pad
                    .current_caps()
                    .and_then(|c| gst_audio::AudioInfo::from_caps(&c).ok())
                    .filter(|a| a.format() == gst_audio::AUDIO_FORMAT_F32)
                else {
                    return gst::PadProbeReturn::Ok;
                };
                let segment = pad.sticky_event::<gst::event::Segment>(0);
                if let Some(gst::PadProbeData::Buffer(buffer)) = &mut info.data {
                    let stream_ns = buffer.pts().map(|pts| {
                        segment
                            .as_ref()
                            .and_then(|e| {
                                e.segment()
                                    .downcast_ref::<gst::ClockTime>()
                                    .and_then(|s| s.to_stream_time(pts))
                            })
                            .unwrap_or(pts)
                            .nseconds()
                    });
                    if let Ok(mut map) = buffer.make_mut().map_writable() {
                        fade.process_f32_bytes(map.as_mut_slice(), audio.channels() as usize, audio.rate(), stream_ns);
                    }
                }
                gst::PadProbeReturn::Ok
            },
        );
    }

    /// `analysis`: add the spectrum's tee branch (the PipeWire output feeds the tap itself, from what it plays).
    fn build_filter(&self, s: &EngineSettings, analysis: bool) -> Result<gst::Element, EngineError> {
        self.fade.set_ramp_ms(s.fade_ms);
        self.fade.set_hold_ms(fade_hold_ms(s));
        let bin = gst::Bin::with_name("melatonin-filter");
        let mut chain: Vec<gst::Element> = Vec::new();
        if !s.bit_perfect && s.replaygain != ReplayGainMode::Off {
            match (make("rgvolume"), make("rglimiter")) {
                (Ok(rg), Ok(limiter)) => {
                    rg.set_property("album-mode", s.replaygain == ReplayGainMode::Album);
                    rg.set_property("pre-amp", s.preamp_db);
                    rg.set_property("fallback-gain", s.fallback_db);
                    // headroom 0 → rgvolume lowers the gain so the tagged peak never exceeds 0 dBFS.
                    rg.set_property("headroom", if s.clipping_prevention { 0.0 } else { 60.0 });
                    limiter.set_property("enabled", s.clipping_prevention);
                    chain.push(rg);
                    chain.push(limiter);
                }
                _ => tracing::warn!("rgvolume/rglimiter unavailable (gst-plugins-good): ReplayGain disabled"),
            }
        }
        if !s.bit_perfect {
            // Always hand the sink 32-bit float, whatever the file's depth (16/24-bit FLAC, MP3, ...). Without
            // this, the format the sink negotiated for one file could be reused for the next file at a gapless
            // boundary. Bit-perfect mode must keep the file's own format, so it is left alone.
            let convert = make("audioconvert")?;
            let caps = gst::ElementFactory::make("capsfilter")
                .property(
                    "caps",
                    gst_audio::AudioCapsBuilder::new_interleaved()
                        .format(gst_audio::AUDIO_FORMAT_F32)
                        .build(),
                )
                .build()
                .map_err(|_| EngineError::MissingElement("capsfilter"))?;
            chain.push(convert);
            chain.push(caps);
        }
        if !analysis {
            let refs: Vec<&gst::Element> = chain.iter().collect();
            bin.add_many(&refs).map_err(|e| EngineError::Gst(e.to_string()))?;
            gst::Element::link_many(&refs).map_err(|e| EngineError::Gst(e.to_string()))?;
            let first = chain.first().and_then(|e| e.static_pad("sink"));
            let last = chain.last().and_then(|e| e.static_pad("src"));
            let (Some(first), Some(last)) = (first, last) else {
                return Err(EngineError::Gst("empty audio filter".into()));
            };
            return finish_filter(bin, &first, &last);
        }
        let tee = make("tee")?;
        chain.push(tee.clone());
        let refs: Vec<&gst::Element> = chain.iter().collect();
        bin.add_many(&refs).map_err(|e| EngineError::Gst(e.to_string()))?;
        gst::Element::link_many(&refs).map_err(|e| EngineError::Gst(e.to_string()))?;

        // Analysis branch (never blocks playback: leaky queue, unsynced appsink).
        let queue = gst::ElementFactory::make("queue")
            .property_from_str("leaky", "downstream")
            .property("max-size-buffers", 0u32)
            .property("max-size-bytes", 0u32)
            // More than playsink's ~1 s queue: while paused the appsink blocks in preroll, and a shorter leaky queue
            // dropped the audio queued for right after the resume (the spectrum went blank for ~0.8 s). Still leaky,
            // so analysis can never stall playback.
            .property("max-size-time", 2_000_000_000u64)
            .build()
            .map_err(|_| EngineError::MissingElement("queue"))?;
        let convert = make("audioconvert")?;
        let caps = gst_audio::AudioCapsBuilder::new_interleaved()
            .format(gst_audio::AUDIO_FORMAT_F32)
            .build();
        let appsink = gst_app::AppSink::builder()
            .caps(&caps)
            .sync(false)
            .max_buffers(16)
            .drop(true)
            .build();
        appsink.set_property("async", false);
        let tap = Arc::clone(&self.tap);
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    push_to_tap(&tap, &sample);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        bin.add_many([&queue, &convert, appsink.upcast_ref()])
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        gst::Element::link_many([&queue, &convert, appsink.upcast_ref()])
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        let tee_analysis = tee
            .request_pad_simple("src_%u")
            .ok_or_else(|| EngineError::Gst("tee pad".into()))?;
        tee_analysis
            .link(&queue.static_pad("sink").expect("queue sink"))
            .map_err(|e| EngineError::Gst(e.to_string()))?;

        let first_sink = chain[0].static_pad("sink").expect("filter sink pad");
        let tee_out = tee
            .request_pad_simple("src_%u")
            .ok_or_else(|| EngineError::Gst("tee pad".into()))?;
        finish_filter(bin, &first_sink, &tee_out)
    }

    fn build_sink(&self, s: &EngineSettings) -> Result<gst::Element, EngineError> {
        if let Some(name) = &self.sink_override {
            let sink = gst::ElementFactory::make(name)
                .build()
                .map_err(|_| EngineError::Gst(format!("MELATONIN_AUDIO_SINK: no element `{name}`")))?;
            if sink.find_property("sync").is_some() {
                sink.set_property("sync", true);
            }
            return Ok(sink);
        }
        let wanted = self.device_id.lock().clone();
        if wanted != DEFAULT_DEVICE_ID {
            let candidates = if s.exclusive {
                devices::alsa_hw_devices()
            } else {
                self.watcher.lock().as_ref().map(|w| w.devices()).unwrap_or_default()
            };
            if let Some((info, dev)) = candidates.iter().find(|(d, _)| d.id == wanted) {
                if s.exclusive
                    && let Err(reason) = self.reserve_card(&wanted, &info.name)
                {
                    self.fallback(&wanted, &reason);
                    return self.default_sink();
                }
                // Shared outputs go through pulsesink when possible (see `devices::pulse_server_available`).
                if !s.exclusive
                    && let Some(name) = devices::pulse_device_name(&wanted)
                    && devices::pulse_server_available()
                    && let Ok(e) = make("pulsesink")
                {
                    e.set_property("device", name);
                    *self.reservation.lock() = None;
                    tune_sink(&e, s.output_buffer_ms);
                    return Ok(e);
                }
                match dev.create_element(None) {
                    Ok(e) => {
                        if !s.exclusive {
                            *self.reservation.lock() = None;
                        }
                        tune_sink(&e, s.output_buffer_ms);
                        return Ok(e);
                    }
                    Err(e) => self.fallback(&wanted, &e.to_string()),
                }
            } else {
                self.fallback(&wanted, "device not found");
            }
        } else if s.exclusive {
            tracing::warn!("exclusive mode needs a specific hardware device; using the default output");
        }
        self.default_sink()
    }

    /// Take the card for exclusive mode (spec §12): ask the sound server to let go of it. Keeps
    /// the reservation when the same card is reopened (settings change), so we never ask
    /// ourselves. A missing session bus is not a reason to refuse.
    fn reserve_card(&self, device_id: &str, device_name: &str) -> Result<(), String> {
        let Some(card) = crate::reserve::card_of(device_id) else {
            return Ok(());
        };
        let mut held = self.reservation.lock();
        if held.as_ref().is_some_and(|(c, _)| *c == card) {
            return Ok(());
        }
        *held = None;
        match crate::reserve::reserve(&card, device_name) {
            Ok(r) => {
                tracing::info!(card, "sound card reserved for exclusive playback");
                *held = Some((card, r));
                Ok(())
            }
            Err(e @ crate::reserve::ReserveError::InUse) => Err(e.to_string()),
            Err(e) => {
                tracing::warn!(card, "could not reserve the sound card, opening it anyway: {e}");
                Ok(())
            }
        }
    }

    /// The system's output. Leaving exclusive mode hands the card back to the sound server.
    fn default_sink(&self) -> Result<gst::Element, EngineError> {
        *self.reservation.lock() = None;
        // pulsesink first: pipewiresink stutters at every stream start (`devices::pulse_server_available`).
        let sink = if devices::pulse_server_available() {
            make("pulsesink").or_else(|_| make("pipewiresink"))
        } else {
            make("pipewiresink").or_else(|_| make("pulsesink"))
        }
        .or_else(|_| make("autoaudiosink"))?;
        tune_sink(&sink, self.settings.lock().output_buffer_ms);
        Ok(sink)
    }

    fn fallback(&self, requested: &str, reason: &str) {
        tracing::warn!(requested, reason, "output device unavailable, falling back to default");
        *self.device_id.lock() = DEFAULT_DEVICE_ID.to_string();
        let _ = self.events.send(EngineEvent::DeviceFallback {
            requested: requested.to_string(),
            reason: reason.to_string(),
        });
    }

    fn list_devices(&self) -> Vec<OutputDevice> {
        let mut out = vec![devices::default_device()];
        if let Some(w) = self.watcher.lock().as_ref() {
            out.extend(w.devices().into_iter().map(|(d, _)| d));
        }
        out.extend(devices::alsa_hw_devices().into_iter().map(|(d, _)| d));
        out
    }

    // ---- the native PipeWire output (pwout.rs) ----

    fn pw_out(&self) -> Option<Arc<PwOutput>> {
        self.pw.lock().as_ref().map(|(o, _)| Arc::clone(o))
    }

    fn set_pw_state(&self, state: PlayState) {
        let changed = {
            let mut s = self.pw_state.lock();
            std::mem::replace(&mut *s, state) != state
        };
        if changed {
            let _ = self.events.send(EngineEvent::StateChanged(state));
        }
    }

    /// The PipeWire node a shared output plays to: `Some(None)` = the default output, `None` = not a PipeWire
    /// output (exclusive, bit-perfect, a test sink, an ALSA device, or `MELATONIN_AUDIO_OUTPUT=gst`).
    fn pw_target(&self, s: &EngineSettings) -> Option<Option<String>> {
        if self.sink_override.is_some()
            || s.exclusive
            || s.bit_perfect
            || std::env::var("MELATONIN_AUDIO_OUTPUT").is_ok_and(|v| v == "gst")
        {
            return None;
        }
        let id = self.device_id.lock().clone();
        if id == DEFAULT_DEVICE_ID {
            return Some(None);
        }
        devices::pulse_device_name(&id).map(|n| Some(n.to_string()))
    }

    /// Open (or keep) the PipeWire output for the current device. `None` when a GStreamer sink must play instead.
    fn ensure_pw(&self, s: &EngineSettings) -> Option<Arc<PwOutput>> {
        let Some(target) = self.pw_target(s) else {
            *self.pw.lock() = None;
            return None;
        };
        let mut pw = self.pw.lock();
        if let Some((out, t)) = pw.as_ref()
            && *t == target
        {
            return Some(Arc::clone(out));
        }
        *pw = None;
        match PwOutput::start(target.clone(), s.fade_ms, Arc::clone(&self.tap)) {
            Ok(out) => {
                let out = Arc::new(out);
                *pw = Some((Arc::clone(&out), target));
                Some(out)
            }
            Err(e) => {
                tracing::warn!("PipeWire output unavailable, using a GStreamer sink: {e}");
                None
            }
        }
    }

    /// convert ! resample ! F32 stereo 48 kHz ! appsink, whose samples go to the PipeWire output. A FLUSH_STOP
    /// reaching the appsink resets the output's ring, in order with the data: nothing from after a seek is lost.
    fn build_pw_sink(&self, out: &Arc<PwOutput>) -> Result<gst::Element, EngineError> {
        let bin = gst::Bin::with_name("melatonin-pw-sink");
        let convert = make("audioconvert")?;
        let resample = make("audioresample")?;
        let caps = gst_audio::AudioCapsBuilder::new_interleaved()
            .format(gst_audio::AudioFormat::F32le)
            .rate(crate::pwout::RATE as i32)
            .channels(crate::pwout::CHANNELS as i32)
            .build();
        let appsink = gst_app::AppSink::builder()
            .caps(&caps)
            .sync(false)
            .max_buffers(1)
            .build();
        let weak = Arc::downgrade(out);
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Flushing)?;
                    let Some(out) = weak.upgrade() else {
                        return Err(gst::FlowError::Flushing);
                    };
                    let Some(buffer) = sample.buffer() else {
                        return Ok(gst::FlowSuccess::Ok);
                    };
                    let stream_ns = buffer.pts().and_then(|pts| {
                        sample
                            .segment()
                            .and_then(|s| s.downcast_ref::<gst::ClockTime>())
                            .and_then(|s| s.to_stream_time(pts))
                            .map(|t| t.nseconds())
                    });
                    let Ok(map) = buffer.map_readable() else {
                        return Ok(gst::FlowSuccess::Ok);
                    };
                    let floats: Vec<f32> = map
                        .as_slice()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c))
                        .collect();
                    // A flush under way: drop these (old) samples; the flush itself stops the stream.
                    let _ = out.write(&floats, stream_ns);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        if let Some(pad) = appsink.static_pad("sink") {
            let weak = Arc::downgrade(out);
            pad.add_probe(gst::PadProbeType::EVENT_FLUSH, move |_, info| {
                if let Some(gst::PadProbeData::Event(ev)) = &info.data
                    && let gst::EventView::FlushStop(_) = ev.view()
                    && let Some(out) = weak.upgrade()
                {
                    out.reset();
                }
                gst::PadProbeReturn::Ok
            });
        }
        bin.add_many([&convert, &resample, appsink.upcast_ref()])
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        gst::Element::link_many([&convert, &resample, appsink.upcast_ref()])
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        let pad = convert.static_pad("sink").expect("audioconvert sink");
        let ghost = gst::GhostPad::builder_with_target(&pad)
            .map_err(|e| EngineError::Gst(e.to_string()))?
            .name("sink")
            .build();
        bin.add_pad(&ghost).map_err(|e| EngineError::Gst(e.to_string()))?;
        Ok(bin.upcast())
    }

    fn pw_load(&self, out: &Arc<PwOutput>, path: &Path, play: bool, start_ms: u64) -> Result<(), EngineError> {
        out.fade_out_and_wait();
        out.begin_flush();
        let uri = path_to_uri(path)?;
        self.playbin
            .set_state(gst::State::Ready)
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        out.reset();
        self.eos_pending.store(false, Ordering::SeqCst);
        *self.pending_start.lock() = None;
        *self.current.lock() = Some(path.to_path_buf());
        self.playbin.set_property("uri", &uri);
        if start_ms > 0 {
            self.playbin
                .set_state(gst::State::Paused)
                .map_err(|e| EngineError::Gst(e.to_string()))?;
            let _ = self.playbin.state(gst::ClockTime::from_seconds(5));
            out.begin_flush();
            let _ = self.playbin.seek_simple(
                gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                gst::ClockTime::from_mseconds(start_ms),
            );
        }
        // Decoding runs even when not playing: the ring fills, and Play is then instant.
        self.playbin
            .set_state(gst::State::Playing)
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        out.set_playing(play);
        self.set_pw_state(if play { PlayState::Playing } else { PlayState::Paused });
        Ok(())
    }

    fn pw_seek(&self, out: &Arc<PwOutput>, ms: u64) {
        let playing = out.is_playing();
        out.fade_out_and_wait();
        out.begin_flush();
        self.eos_pending.store(false, Ordering::SeqCst);
        // The FLUSH_STOP probe resets the ring (build_pw_sink).
        let sought = self.playbin.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::ClockTime::from_mseconds(ms),
        );
        if sought.is_err() {
            out.reset();
        }
        out.set_playing(playing);
    }

    /// Bus-thread housekeeping for the PipeWire path: announce a track once it is audible, the end once the ring has
    /// played out, and let the device sleep after a long silence.
    fn pw_tick(&self, idle_check: bool) {
        let Some(out) = self.pw_out() else { return };
        let due = matches!(&*self.pending_start.lock(), Some((frame, _)) if out.heard_frames() >= *frame);
        if due && let Some((_, path)) = self.pending_start.lock().take() {
            if let Some(p) = path {
                let _ = self.events.send(EngineEvent::TrackStarted(p));
            }
            let _ = self.events.send(EngineEvent::DurationChanged(
                self.playbin.query_duration::<gst::ClockTime>().map(|d| d.mseconds()),
            ));
        }
        if self.eos_pending.load(Ordering::SeqCst) && out.drained() {
            std::thread::sleep(Duration::from_millis(out.delay_ms().min(200)));
            self.eos_pending.store(false, Ordering::SeqCst);
            out.set_playing(false);
            let _ = self.playbin.set_state(gst::State::Ready);
            out.reset();
            self.tap.clear();
            let _ = self.events.send(EngineEvent::EndOfStream);
            self.set_pw_state(PlayState::Stopped);
        }
        if idle_check {
            out.sleep_if_idle(self.settings.lock().keep_device_awake_secs);
        }
    }

    fn reconfigure_preserving_position(&self) -> Result<(), EngineError> {
        if let Some(out) = self.pw_out() {
            // Same as below, with the PipeWire path's own state and position.
            let state = *self.pw_state.lock();
            let pos = out.position_ns().map(gst::ClockTime::from_nseconds);
            out.fade_out_and_wait();
            out.begin_flush();
            let _ = self.playbin.set_state(gst::State::Ready);
            out.reset();
            self.configure_pipeline()?;
            if self.current.lock().is_some() && state != PlayState::Stopped {
                let resume_at = pos.map(|p| p.mseconds()).unwrap_or(0);
                if let Some(queued) = self.queued.lock().take() {
                    *self.next.lock() = Some(queued);
                }
                self.restarting.store(true, Ordering::SeqCst);
                let cur = self.current.lock().clone();
                if let Some(cur) = cur {
                    let next = self.next.lock().clone();
                    // pw_load resets `next`'s owner only through the public load; keep it here.
                    if let Some(new_out) = self.pw_out() {
                        self.pw_load(&new_out, &cur, state == PlayState::Playing, resume_at)?;
                    } else {
                        self.playbin.set_property("uri", path_to_uri(&cur)?);
                        self.playbin
                            .set_state(gst::State::Paused)
                            .map_err(|e| EngineError::Gst(e.to_string()))?;
                        let _ = self.playbin.state(gst::ClockTime::from_seconds(5));
                        let _ = self.playbin.seek_simple(
                            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                            gst::ClockTime::from_mseconds(resume_at),
                        );
                        if state == PlayState::Playing {
                            let _ = self.playbin.set_state(gst::State::Playing);
                        }
                    }
                    *self.next.lock() = next;
                }
            }
            return Ok(());
        }
        let (_, state, _) = self.playbin.state(gst::ClockTime::ZERO);
        let pos = self.playbin.query_position::<gst::ClockTime>();
        self.playbin
            .set_state(gst::State::Ready)
            .map_err(|e| EngineError::Gst(e.to_string()))?;
        self.configure_pipeline()?;
        if self.current.lock().is_some() && matches!(state, gst::State::Playing | gst::State::Paused) {
            // about-to-finish may already have pointed playbin at the next file: go back to the current
            // one (the position we restore belongs to it) and let the next file be queued again.
            if let Some(queued) = self.queued.lock().take() {
                *self.next.lock() = Some(queued);
            }
            if let Some(cur) = self.current.lock().clone()
                && let Ok(uri) = path_to_uri(&cur)
            {
                self.playbin.set_property("uri", &uri);
            }
            // The re-preroll posts a STREAM_START with a new group id for the same file.
            self.restarting.store(true, Ordering::SeqCst);
            self.playbin
                .set_state(gst::State::Paused)
                .map_err(|e| EngineError::Gst(e.to_string()))?;
            let _ = self.playbin.state(gst::ClockTime::from_seconds(5));
            if let Some(p) = pos {
                let _ = self
                    .playbin
                    .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, p);
            }
            if state == gst::State::Playing {
                self.playbin
                    .set_state(gst::State::Playing)
                    .map_err(|e| EngineError::Gst(e.to_string()))?;
            }
        }
        Ok(())
    }

    /// Start or extend the keep-awake stream for the current output, when it is a shared one.
    fn keep_device_awake(&self) {
        if self.pw.lock().is_some() {
            // The PipeWire output stays open itself (pwout.rs).
            self.keep_awake.stop();
            return;
        }
        let s = self.settings.lock().clone();
        if self.sink_override.is_some() || s.exclusive || s.bit_perfect || !devices::pulse_server_available() {
            self.keep_awake.stop();
            return;
        }
        let id = self.device_id.lock().clone();
        let device = if id == DEFAULT_DEVICE_ID {
            None
        } else {
            match devices::pulse_device_name(&id) {
                Some(name) => Some(name.to_string()),
                None => return, // not a Pulse device: nothing to keep awake
            }
        };
        self.keep_awake.hold(device.as_deref(), s.keep_device_awake_secs);
    }

    fn bus_loop(&self) {
        let Some(bus) = self.playbin.bus() else { return };
        let mut last_device_poll = Instant::now();
        while !self.shutdown.load(Ordering::Relaxed) {
            if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(20)) {
                self.handle_message(&msg);
            }
            let second = last_device_poll.elapsed() > Duration::from_secs(1);
            self.pw_tick(second);
            if second {
                last_device_poll = Instant::now();
                self.poll_devices();
                self.keep_awake.tick();
            }
        }
    }

    fn poll_devices(&self) {
        let changed = self.watcher.lock().as_ref().is_some_and(|w| w.poll_changes());
        if !changed {
            return;
        }
        let list = self.list_devices();
        let current = self.device_id.lock().clone();
        let _ = self.events.send(EngineEvent::DevicesChanged(list.clone()));
        if current != DEFAULT_DEVICE_ID && !list.iter().any(|d| d.id == current) {
            // Device unplugged while in use: move to the default output, keep position.
            self.fallback(&current, "device disconnected");
            if let Err(e) = self.reconfigure_preserving_position() {
                let _ = self.events.send(EngineEvent::Error {
                    path: None,
                    message: e.to_string(),
                });
            }
        }
    }

    fn handle_message(&self, msg: &gst::Message) {
        use gst::MessageView;
        match msg.view() {
            MessageView::Eos(_) => {
                if let Some(out) = self.pw_out() {
                    // The ring still holds the end of the track: pw_tick announces it once it has played.
                    out.set_draining();
                    self.eos_pending.store(true, Ordering::SeqCst);
                    return;
                }
                let _ = self.playbin.set_state(gst::State::Ready);
                self.tap.clear();
                self.keep_device_awake();
                let _ = self.events.send(EngineEvent::EndOfStream);
                let _ = self.events.send(EngineEvent::StateChanged(PlayState::Stopped));
            }
            MessageView::Error(e) => {
                let path = self.queued.lock().take().or_else(|| self.current.lock().clone());
                let message = format!(
                    "{} ({})",
                    e.error(),
                    e.debug().map(|d| d.to_string()).unwrap_or_default()
                );
                tracing::error!(?path, %message, "playback error");
                if let Some(out) = self.pw_out() {
                    out.begin_flush();
                    out.set_playing(false);
                }
                let _ = self.playbin.set_state(gst::State::Ready);
                if let Some(out) = self.pw_out() {
                    out.reset();
                    *self.pw_state.lock() = PlayState::Stopped;
                }
                let _ = self.events.send(EngineEvent::Error { path, message });
                let _ = self.events.send(EngineEvent::StateChanged(PlayState::Stopped));
            }
            // With the PipeWire output, playsink has no volume element on purpose (the output applies the volume)
            // and says so once per track: expected, not worth a warning.
            MessageView::Warning(w) if self.pw.lock().is_some() && is_missing_volume_warning(&w.error()) => {
                tracing::trace!("gstreamer: {}", w.error());
            }
            MessageView::Warning(w) => tracing::warn!("gstreamer: {}", w.error()),
            MessageView::StateChanged(sc) => {
                // On the PipeWire path playbin stays PLAYING while paused: the engine reports its own state.
                if msg.src().is_some_and(|s| s == self.playbin.upcast_ref::<gst::Object>())
                    && sc.current() != sc.old()
                    && self.pw.lock().is_none()
                {
                    let _ = self.events.send(EngineEvent::StateChanged(map_state(sc.current())));
                }
            }
            MessageView::StreamStart(ss) => {
                let group = ss.group_id();
                if self.restarting.swap(false, Ordering::SeqCst) {
                    // Same file re-prerolled after a settings/device change: not a new track.
                    *self.last_group.lock() = group;
                    let _ = self.events.send(EngineEvent::DurationChanged(
                        self.playbin.query_duration::<gst::ClockTime>().map(|d| d.mseconds()),
                    ));
                    return;
                }
                {
                    let mut last = self.last_group.lock();
                    if self.queued.lock().is_none() && group.is_some() && *last == group {
                        return; // duplicate STREAM_START for a stream already announced
                    }
                    *last = group;
                }
                let started = match self.queued.lock().take() {
                    Some(q) => {
                        *self.current.lock() = Some(q.clone());
                        Some(q)
                    }
                    None => self.current.lock().clone(),
                };
                if let Some(out) = self.pw_out() {
                    // Announce it when its first sample is heard, not when it is decoded (the ring is ahead).
                    *self.pending_start.lock() = Some((out.written_frames(), started));
                    return;
                }
                if let Some(p) = started {
                    let _ = self.events.send(EngineEvent::TrackStarted(p));
                }
                let _ = self.events.send(EngineEvent::DurationChanged(
                    self.playbin.query_duration::<gst::ClockTime>().map(|d| d.mseconds()),
                ));
            }
            MessageView::DurationChanged(_) => {
                let _ = self.events.send(EngineEvent::DurationChanged(
                    self.playbin.query_duration::<gst::ClockTime>().map(|d| d.mseconds()),
                ));
            }
            MessageView::Latency(_) => {
                if let Some(bin) = self.playbin.downcast_ref::<gst::Bin>() {
                    let _ = bin.recalculate_latency();
                }
                let mut q = gst::query::Latency::new();
                if self.playbin.query(&mut q) {
                    let (_, min, _) = q.result();
                    self.latency_ns.store(min.nseconds(), Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
}

/// playsink's "No volume control found" (a sink without volume, soft-volume off).
fn is_missing_volume_warning(e: &gst::glib::Error) -> bool {
    e.message().contains("No volume control found")
}

/// Expose a filter bin's first sink pad and last src pad. playsink links the filter by pad NAME: they must be
/// called "sink" and "src".
fn finish_filter(bin: gst::Bin, first_sink: &gst::Pad, last_src: &gst::Pad) -> Result<gst::Element, EngineError> {
    let ghost_sink = gst::GhostPad::builder_with_target(first_sink)
        .map_err(|e| EngineError::Gst(e.to_string()))?
        .name("sink")
        .build();
    let ghost_src = gst::GhostPad::builder_with_target(last_src)
        .map_err(|e| EngineError::Gst(e.to_string()))?
        .name("src")
        .build();
    bin.add_pad(&ghost_sink).map_err(|e| EngineError::Gst(e.to_string()))?;
    bin.add_pad(&ghost_src).map_err(|e| EngineError::Gst(e.to_string()))?;
    Ok(bin.upcast())
}

/// Silence held before a fade-in after a flush: the sink can drop up to about its buffer of the new stream's start.
fn fade_hold_ms(s: &EngineSettings) -> u32 {
    match s.output_buffer_ms {
        0 => 200,
        ms => ms.clamp(20, 1000),
    }
}

/// Nice-to-have properties, set only if this sink has them.
fn tune_sink(sink: &gst::Element, buffer_ms: u32) {
    // `pulsesink` buffers `buffer-time` µs; the wait before a pause is audible grows with it (docs A4).
    if buffer_ms > 0 && sink.find_property("buffer-time").is_some() {
        let buffer_us = i64::from(buffer_ms.clamp(20, 1000)) * 1000;
        sink.set_property("buffer-time", buffer_us);
        if sink.find_property("latency-time").is_some() {
            sink.set_property("latency-time", (buffer_us / 4).min(10_000));
        }
    }
    if sink.find_property("client-name").is_some() {
        sink.set_property("client-name", "Melatonin");
    }
    if sink.find_property("stream-properties").is_some()
        && let Ok(s) = "props,media.role=Music,application.name=Melatonin".parse::<gst::Structure>()
    {
        sink.set_property("stream-properties", &s);
    }
}

fn push_to_tap(tap: &SpectrumTap, sample: &gst::Sample) {
    let (Some(buffer), Some(caps)) = (sample.buffer(), sample.caps()) else {
        return;
    };
    let Ok(info) = gst_audio::AudioInfo::from_caps(caps) else {
        return;
    };
    let Some(pts) = buffer.pts() else { return };
    let running = sample
        .segment()
        .and_then(|s| s.downcast_ref::<gst::ClockTime>())
        .and_then(|s| s.to_running_time(pts))
        .unwrap_or(pts);
    let Ok(map) = buffer.map_readable() else { return };
    let floats: Vec<f32> = map
        .as_slice()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_ne_bytes(*c))
        .collect();
    tap.push(&floats, info.channels() as usize, info.rate(), running.nseconds());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_playsinks_missing_volume_warning() {
        gst::init().unwrap();
        let e = gst::glib::Error::new(gst::CoreError::MissingPlugin, "No volume control found");
        assert!(is_missing_volume_warning(&e));
        let other = gst::glib::Error::new(gst::CoreError::Failed, "Internal data stream error.");
        assert!(!is_missing_volume_warning(&other));
    }
}
