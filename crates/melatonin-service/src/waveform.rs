//! Waveform service (spec §9): peak data for the seek bar.
//!
//! The player calls [`WaveformClient::prepare`] whenever the current or next track may have
//! changed. One worker thread decodes the current track first, then the next one (so the
//! next waveform is ready at the gapless transition), caches each result on disk and sends
//! `Event::Waveform` for the current track only. Tracks that cannot be decoded produce no
//! event (the UI keeps a plain slider). The UI should clear its waveform on `TrackChanged`.
//!
//! Cancellation: `prepare` runs on the caller's thread and, if the job in flight is no longer
//! wanted (track skipped), flips its cancel flag at once, so skipping through an album does
//! not queue up minutes of decoding. A job that is still wanted (the "next" track became the
//! current one) is left running.
//!
//! Cache: `~/.cache/melatonin/waveforms/<hash(path,size,mtime)>.bin`, written through AppFs.
//! Editing or replacing a file changes the key. Stale entries are not purged yet (they are
//! 1.2 KB each).
//! TODO: lower the thread's CPU/IO priority.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crossbeam_channel::{Receiver, Sender, select};
use melatonin_audio::waveform::{DEFAULT_BUCKETS, Waveform, WaveformError, generate};
use melatonin_core::fs_safety::AppFs;
use melatonin_core::m3u::content_hash;
use melatonin_core::paths::AppPaths;
use melatonin_storage::Db;
use parking_lot::Mutex;

use crate::{Event, EventSink, ServiceError};

type Generator = Box<dyn Fn(&Path, Option<u64>, &AtomicBool) -> Result<Waveform, WaveformError> + Send>;

#[derive(Default)]
struct Shared {
    /// `[current, next]` as last requested.
    wanted: Mutex<Vec<PathBuf>>,
    /// Bumped by every `prepare`.
    generation: AtomicU64,
    /// The job in flight and its cancel flag.
    running: Mutex<Option<(PathBuf, Arc<AtomicBool>)>>,
}

/// Cheap to clone; safe to call from any thread.
#[derive(Clone)]
pub struct WaveformClient {
    shared: Arc<Shared>,
    wake: Sender<()>,
}

impl WaveformClient {
    /// The current and next track changed (either may be absent).
    pub fn prepare(&self, current: Option<PathBuf>, next: Option<PathBuf>) {
        let wanted: Vec<PathBuf> = current.into_iter().chain(next).collect();
        {
            let running = self.shared.running.lock();
            if let Some((path, cancel)) = running.as_ref()
                && !wanted.contains(path)
            {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        *self.shared.wanted.lock() = wanted;
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.wake.try_send(()); // a pending wake-up already covers this one
    }
}

pub fn spawn(
    paths: AppPaths,
    fs: AppFs,
    sink: EventSink,
    shutdown: Receiver<()>,
) -> Result<WaveformClient, ServiceError> {
    let db = Db::open(&paths.database_file())?;
    let (wake_tx, wake_rx) = crossbeam_channel::bounded::<()>(1);
    let shared = Arc::new(Shared::default());
    let mut worker = Worker {
        db,
        paths,
        fs,
        sink,
        shared: shared.clone(),
        generate: Box::new(|path, duration, cancel| generate(path, duration, DEFAULT_BUCKETS, cancel)),
    };
    std::thread::Builder::new()
        .name("melatonin-waveform".into())
        .spawn(move || {
            loop {
                select! {
                    recv(wake_rx) -> w => if w.is_ok() { worker.work() } else { return },
                    recv(shutdown) -> _ => return,
                }
            }
        })
        .map_err(|e| ServiceError::Other(e.to_string()))?;
    Ok(WaveformClient { shared, wake: wake_tx })
}

struct Worker {
    db: Db,
    paths: AppPaths,
    fs: AppFs,
    sink: EventSink,
    shared: Arc<Shared>,
    generate: Generator,
}

impl Worker {
    /// Process the wanted list until it stops changing.
    fn work(&mut self) {
        loop {
            let generation = self.shared.generation.load(Ordering::SeqCst);
            let jobs = self.shared.wanted.lock().clone();
            for path in jobs {
                if self.shared.generation.load(Ordering::SeqCst) != generation {
                    break; // wanted list changed: start over with the new one
                }
                self.process(&path);
            }
            if self.shared.generation.load(Ordering::SeqCst) == generation {
                return;
            }
        }
    }

    fn is_current(&self, path: &Path) -> bool {
        self.shared.wanted.lock().first().is_some_and(|p| p == path)
    }

    /// Cache file for a track, keyed by path + size + mtime. `None` if the file is unreadable.
    fn cache_file(&self, path: &Path) -> Option<PathBuf> {
        let meta = std::fs::metadata(path).ok()?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let mut key = path.as_os_str().as_encoded_bytes().to_vec();
        key.extend_from_slice(format!("\0{}\0{mtime}\0{DEFAULT_BUCKETS}\0rms2", meta.len()).as_bytes());
        Some(
            self.paths
                .waveform_cache_dir()
                .join(format!("{}.bin", &content_hash(&key)[..32])),
        )
    }

    fn process(&mut self, path: &Path) {
        let Some(cache) = self.cache_file(path) else {
            return tracing::debug!(path = %path.display(), "waveform: file not readable");
        };
        let cached = std::fs::read(&cache).ok().and_then(|b| Waveform::from_bytes(&b));
        let wave = match cached {
            Some(w) => w,
            None => {
                let cancel = Arc::new(AtomicBool::new(false));
                *self.shared.running.lock() = Some((path.to_path_buf(), cancel.clone()));
                // A prepare() between the check in work() and registering above could not
                // cancel this job: re-check that it is still wanted.
                if !self.shared.wanted.lock().iter().any(|p| p == path) {
                    cancel.store(true, Ordering::Relaxed);
                }
                let duration = self
                    .db
                    .track_by_path(path)
                    .ok()
                    .flatten()
                    .and_then(|t| t.meta.audio.duration_ms);
                let result = (self.generate)(path, duration, &cancel);
                *self.shared.running.lock() = None;
                match result {
                    Ok(w) => {
                        let saved = self
                            .fs
                            .create_dir_all(&self.paths.waveform_cache_dir())
                            .and_then(|()| self.fs.write_atomic(&cache, &w.to_bytes()));
                        if let Err(e) = saved {
                            tracing::warn!("waveform cache write failed: {e}");
                        }
                        w
                    }
                    Err(WaveformError::Cancelled) => return,
                    Err(e) => return tracing::debug!(path = %path.display(), "waveform failed: {e}"),
                }
            }
        };
        if self.is_current(path) {
            self.sink.send(Event::Waveform {
                path: path.to_path_buf(),
                peaks: wave.peaks,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    use super::*;

    struct Fx {
        _t: tempfile::TempDir,
        w: Worker,
        ui: async_channel::Receiver<Event>,
        client: WaveformClient,
        music: PathBuf,
    }

    fn fx(generate: Generator) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        let fs = AppFs::new(&paths);
        fs.create_dir_all(&paths.data_dir).unwrap();
        let (utx, ui) = async_channel::unbounded();
        let (wake, _wake_rx) = crossbeam_channel::bounded(1);
        let shared = Arc::new(Shared::default());
        let music = t.path().join("music");
        std::fs::create_dir_all(&music).unwrap();
        let w = Worker {
            db: Db::open(&paths.database_file()).unwrap(),
            paths,
            fs,
            sink: EventSink(utx),
            shared: shared.clone(),
            generate,
        };
        Fx {
            _t: t,
            w,
            ui,
            client: WaveformClient { shared, wake },
            music,
        }
    }

    fn drain(rx: &async_channel::Receiver<Event>) -> Vec<(PathBuf, Vec<u8>)> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|e| match e {
                Event::Waveform { path, peaks } => Some((path, peaks)),
                _ => None,
            })
            .collect()
    }

    fn file(f: &Fx, name: &str) -> PathBuf {
        let p = f.music.join(name);
        std::fs::write(&p, b"audio").unwrap();
        p
    }

    fn fake(counter: Arc<AtomicUsize>) -> Generator {
        Box::new(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(Waveform { peaks: vec![1, 2, 3] })
        })
    }

    #[test]
    fn current_is_emitted_next_is_only_cached() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut f = fx(fake(calls.clone()));
        let (a, b) = (file(&f, "a.flac"), file(&f, "b.flac"));
        f.client.prepare(Some(a.clone()), Some(b.clone()));
        f.w.work();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(drain(&f.ui), vec![(a.clone(), vec![1, 2, 3])]);

        // The next track becomes current: served from the cache, no decoding.
        f.client.prepare(Some(b.clone()), None);
        f.w.work();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(drain(&f.ui), vec![(b, vec![1, 2, 3])]);
    }

    #[test]
    fn cache_is_keyed_by_content_and_survives_corruption() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut f = fx(fake(calls.clone()));
        let a = file(&f, "a.flac");
        f.client.prepare(Some(a.clone()), None);
        f.w.work();
        drain(&f.ui);

        // A cache hit is used as is.
        let cache = f.w.cache_file(&a).unwrap();
        std::fs::write(&cache, Waveform { peaks: vec![9] }.to_bytes()).unwrap();
        f.client.prepare(Some(a.clone()), None);
        f.w.work();
        assert_eq!(drain(&f.ui)[0].1, vec![9]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Garbage in the cache is regenerated, not trusted.
        std::fs::write(&cache, b"junk").unwrap();
        f.client.prepare(Some(a.clone()), None);
        f.w.work();
        assert_eq!(drain(&f.ui)[0].1, vec![1, 2, 3]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // A changed file gets a new key.
        std::fs::write(&a, b"different audio now").unwrap();
        assert_ne!(f.w.cache_file(&a).unwrap(), cache);
        // Cache files live only in the cache dir.
        assert!(cache.starts_with(f.w.paths.waveform_cache_dir()));
    }

    #[test]
    fn failures_and_missing_files_emit_nothing() {
        let mut f = fx(Box::new(|_, _, _| Err(WaveformError::Gst("boom".into()))));
        let a = file(&f, "a.flac");
        f.client.prepare(Some(a), Some(f.music.join("missing.flac")));
        f.w.work();
        assert!(drain(&f.ui).is_empty());
        assert!(f.w.shared.running.lock().is_none(), "no job left registered");
    }

    #[test]
    fn skipping_cancels_the_running_job_and_drops_its_result() {
        let started = Arc::new(AtomicBool::new(false));
        let started2 = started.clone();
        // The generator for the first track blocks until it is cancelled.
        let mut f = fx(Box::new(move |path, _, cancel| {
            if path.ends_with("a.flac") {
                started2.store(true, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(10);
                while !cancel.load(Ordering::Relaxed) {
                    assert!(Instant::now() < deadline, "never cancelled");
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Err(WaveformError::Cancelled);
            }
            Ok(Waveform { peaks: vec![7] })
        }));
        let (a, b) = (file(&f, "a.flac"), file(&f, "b.flac"));
        f.client.prepare(Some(a), None);

        let client = f.client.clone();
        let started3 = started.clone();
        let skipper = std::thread::spawn(move || {
            while !started3.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            client.prepare(Some(b), None); // the user skipped to b
        });
        f.w.work();
        skipper.join().unwrap();

        // Only b's waveform was produced, in the same work() call.
        let out = drain(&f.ui);
        assert_eq!(out.len(), 1);
        assert!(out[0].0.ends_with("b.flac"));
    }

    #[test]
    fn a_wanted_job_is_not_cancelled_when_next_becomes_current() {
        let f = fx(fake(Arc::new(AtomicUsize::new(0))));
        let (a, b) = (file(&f, "a.flac"), file(&f, "b.flac"));
        let cancel = Arc::new(AtomicBool::new(false));
        *f.client.shared.running.lock() = Some((b.clone(), cancel.clone()));
        f.client.prepare(Some(b), None); // b was "next", is now current
        assert!(!cancel.load(Ordering::Relaxed));
        f.client.prepare(Some(a), None); // now b is unwanted
        assert!(cancel.load(Ordering::Relaxed));
    }

    /// End to end with the real decoder: a generated WAV yields a plausible waveform.
    #[test]
    fn real_decode_of_a_wav_file() {
        let mut f = fx(Box::new(|p, d, c| generate(p, d, 50, c)));
        let wav = f.music.join("tone.wav");
        let rate = 8000u32;
        // 1 s of silence then 1 s of a loud tone: the second half must peak higher.
        let data: Vec<u8> = (0..rate * 2)
            .flat_map(|i| {
                let v = if i < rate {
                    0i16
                } else {
                    ((i as f32 * 0.3).sin() * 20000.0) as i16
                };
                v.to_le_bytes()
            })
            .collect();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        for v in [16u32, 0x0001_0001, rate, rate * 2, 0x0010_0002] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        std::fs::write(&wav, out).unwrap();

        f.client.prepare(Some(wav), None);
        f.w.work();
        let peaks = drain(&f.ui).pop().expect("waveform event").1;
        assert_eq!(peaks.len(), 50);
        assert!(peaks[..20].iter().all(|p| *p < 5), "silent half: {peaks:?}");
        assert!(peaks[30..].iter().any(|p| *p > 100), "loud half: {peaks:?}");
    }
}
