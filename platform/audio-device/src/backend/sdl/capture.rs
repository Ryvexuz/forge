//! Default-input capture. SDL calls the drain callback on its device thread
//! whenever converted input is available. The callback copies whole frames
//! into a preallocated SPSC ring and never allocates, locks or waits. A full
//! ring drops the whole chunk and counts one overflow.

use super::{AUDIO_F32, Audio, DEFAULT_RECORDING, Get, Spec, Stream, last_error};
use crate::backend::{Backend, Request, select};
use crate::config::AudioDeviceConfig;
use crate::evidence::CaptureEvidence;
use crate::ring::{SpscConsumer, SpscProducer, SpscRing, StreamLifecycle};
use std::ffi::{CStr, c_int, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Counters {
    lifecycle: StreamLifecycle,
    callbacks: AtomicU64,
    captured: AtomicU64,
    dropped: AtomicU64,
    overflows: AtomicU64,
    first_ns: AtomicU64,
    last_ns: AtomicU64,
}

struct Callback {
    output: SpscProducer<f32>,
    scratch: Vec<f32>,
    channels: usize,
    get: Get,
    counters: Arc<Counters>,
    origin: Instant,
}

unsafe extern "C" fn drain(data: *mut c_void, stream: Stream, additional: c_int, _: c_int) {
    // SAFETY: SDL holds the stream lock across every invocation. Only this
    // callback accesses the box until DestroyAudioStream unbinds the device.
    let cb = unsafe { &mut *data.cast::<Callback>() };
    let counts = &cb.counters;
    let Some(_active) = counts.lifecycle.enter_callback() else {
        return;
    };
    let now = cb.origin.elapsed().as_nanos() as u64;
    if counts.callbacks.load(Ordering::Relaxed) == 0 {
        counts.first_ns.store(now, Ordering::Relaxed);
    }
    counts.last_ns.store(now, Ordering::Relaxed);
    let frame_bytes = cb.channels * size_of::<f32>();
    let mut frames = additional.max(0) as usize / frame_bytes;
    let chunk = cb.scratch.len() / cb.channels;
    while frames > 0 {
        let want = frames.min(chunk) * cb.channels;
        // SAFETY: The scratch buffer holds `want` f32 samples, bounded by the
        // validated ring profile to a positive C int byte count.
        let got = unsafe {
            (cb.get)(
                stream,
                cb.scratch.as_mut_ptr().cast(),
                (want * size_of::<f32>()) as c_int,
            )
        };
        if got < 0 {
            counts.lifecycle.signal_device_loss();
            return;
        }
        let whole = got as usize / frame_bytes;
        if whole == 0 {
            break;
        }
        if cb.output.try_push_slice(&cb.scratch[..whole * cb.channels]) {
            counts.captured.fetch_add(whole as u64, Ordering::Release);
        } else {
            counts.dropped.fetch_add(whole as u64, Ordering::Relaxed);
            counts.overflows.fetch_add(1, Ordering::Relaxed);
        }
        frames = frames.saturating_sub(whole);
    }
    counts.callbacks.fetch_add(1, Ordering::Release);
}

/// Default Linux input. Open and drop on the SDL owner thread. The stream
/// opens paused; call [`Capture::start`], then drain with [`Capture::read`].
pub struct Capture {
    audio: Audio,
    stream: Stream,
    callback: *mut Callback,
    counters: Arc<Counters>,
    input: SpscConsumer<f32>,
    read: u64,
    started: Option<Instant>,
    stopped: bool,
    origin: Instant,
    shutdown: Duration,
    backend: Backend,
}

impl Capture {
    /// Select the default input only and open paused. No output or measurement
    /// endpoint is accessed.
    pub fn open(cfg: &AudioDeviceConfig) -> Result<Self, String> {
        let backend = select(cfg, Request::Capture).map_err(|e| e.to_string())?;
        let audio = Audio::init()?;
        let spec = Spec {
            format: AUDIO_F32,
            channels: i32::from(backend.channels),
            freq: backend.sample_rate as i32,
        };
        let channels = usize::from(backend.channels);
        let (output, input) = SpscRing::new(backend.ring_capacity_frames * channels).into_split();
        let counters = Arc::new(Counters::default());
        let origin = Instant::now();
        let callback = Box::into_raw(Box::new(Callback {
            output,
            channels,
            counters: counters.clone(),
            get: audio.api.get,
            origin,
            scratch: vec![0.0; backend.buffer_frames as usize * channels],
        }));
        // SAFETY: SDL copies spec, starts paused and retains the stable callback
        // pointer only for the lifetime of the returned stream.
        let stream = unsafe { (audio.api.open)(DEFAULT_RECORDING, &spec, drain, callback.cast()) };
        if stream.is_null() {
            // SAFETY: No stream was created so SDL cannot call drain.
            unsafe { drop(Box::from_raw(callback)) };
            return Err(audio.failure("SDL_OpenAudioDeviceStream(recording)"));
        }
        Ok(Self {
            audio,
            stream,
            callback,
            counters,
            input,
            read: 0,
            started: None,
            stopped: false,
            origin,
            shutdown: Duration::from_millis(cfg.shutdown_grace_ms),
            backend,
        })
    }

    /// True once the input has been started, including after a terminal stop.
    #[must_use]
    pub fn has_started(&self) -> bool {
        self.started.is_some()
    }

    /// Resumes the input device. Repeated calls while running do nothing.
    pub fn start(&mut self) -> Result<(), String> {
        if self.is_device_lost() {
            return Err("SDL audio capture failed".into());
        }
        if self.stopped {
            return Err("capture already stopped".into());
        }
        if self.started.is_some() {
            return Ok(());
        }
        let start = Instant::now();
        // SAFETY: The initialized stream is paused.
        if !unsafe { (self.audio.api.resume)(self.stream) } {
            self.counters.lifecycle.signal_device_loss();
            return Err(self.audio.failure("SDL_ResumeAudioStreamDevice"));
        }
        self.started = Some(start);
        Ok(())
    }

    /// Whole frames waiting in the ring.
    #[must_use]
    pub fn available_frames(&self) -> usize {
        self.input.len() / usize::from(self.backend.channels)
    }

    /// Frames the device callback has published to the ring so far.
    #[must_use]
    pub fn frames_captured(&self) -> u64 {
        self.counters.captured.load(Ordering::Acquire)
    }

    /// Frames the device delivered while the ring was full.
    #[must_use]
    pub fn frames_dropped(&self) -> u64 {
        self.counters.dropped.load(Ordering::Relaxed)
    }

    /// Ring publications rejected because the consumer fell behind.
    #[must_use]
    pub fn overflows(&self) -> u64 {
        self.callback_overflows()
    }

    /// True after SDL failed a read or a resume.
    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.counters.lifecycle.is_device_lost()
    }

    /// The validated route and stream profile.
    #[must_use]
    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    /// Copies up to `dst.len()` samples, rounded down to whole frames, and
    /// returns the frame count. Never blocks. Asking for more than is queued
    /// returns what is there and counts one ring underflow.
    pub fn read(&mut self, dst: &mut [f32]) -> Result<usize, String> {
        if self.is_device_lost() {
            return Err("SDL audio capture failed".into());
        }
        let channels = usize::from(self.backend.channels);
        let whole = dst.len() / channels * channels;
        let got = self.input.pop_slice(&mut dst[..whole]);
        let frames = got / channels;
        self.read += frames as u64;
        Ok(frames)
    }

    /// Reads exactly `dst.len() / channels` frames, sleeping between polls,
    /// or fails after `timeout`. Never counts an underflow.
    pub fn read_exact(&mut self, dst: &mut [f32], timeout: Duration) -> Result<(), String> {
        let channels = usize::from(self.backend.channels);
        if !dst.len().is_multiple_of(channels) {
            return Err("expected whole capture frames".into());
        }
        let wait = Instant::now();
        let mut filled = 0;
        while filled < dst.len() {
            let ready = (self.available_frames() * channels).min(dst.len() - filled);
            if ready > 0 {
                filled += self.read(&mut dst[filled..filled + ready])? * channels;
                continue;
            }
            if self.is_device_lost() {
                return Err("SDL audio capture failed".into());
            }
            if self.stopped {
                return Err("not enough pending frames after capture stopped".into());
            }
            if wait.elapsed() >= timeout {
                return Err("SDL capture timed out".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    /// Ends acquisition permanently. Pending input can still be read before
    /// [`finish`](Self::finish) collects the counters. Safe to repeat.
    pub fn stop(&mut self) -> Result<(), String> {
        if self.stopped {
            return Ok(());
        }
        self.started.ok_or("capture never started")?;
        // SAFETY: The live stream stays bound until drop.
        if !unsafe { (self.audio.api.pause)(self.stream) } {
            self.counters.lifecycle.signal_device_loss();
            return Err(self.audio.failure("SDL_PauseAudioStreamDevice"));
        }
        if !self.counters.lifecycle.shutdown_and_wait(self.shutdown) {
            return Err("SDL capture callback still active after pause".into());
        }
        if self.counters.lifecycle.is_device_lost() {
            return Err("SDL audio capture failed".into());
        }
        self.stopped = true;
        Ok(())
    }

    /// Stops acquisition and reports what the transport observed. Unread
    /// frames remain counted as pending, including when stopped earlier.
    pub fn finish(mut self) -> Result<CaptureEvidence, String> {
        self.stop()?;
        let start = self.started.ok_or("capture never started")?;
        let mut spec = Spec::default();
        let mut frames = 0;
        // SAFETY: Stream is live; out pointers have SDL_AudioSpec and int layout.
        // Copy SDL-owned names before teardown.
        let (driver, device) = unsafe {
            let id = (self.audio.api.device)(self.stream);
            if id == 0 || !(self.audio.api.format)(id, &mut spec, &mut frames) {
                return Err(self.audio.failure("SDL_GetAudioDeviceFormat"));
            }
            let name = (self.audio.api.name)(id);
            let driver = (self.audio.api.driver)();
            if name.is_null() || driver.is_null() {
                return Err(last_error(self.audio.api.error, "SDL device query"));
            }
            (
                CStr::from_ptr(driver).to_string_lossy().into_owned(),
                CStr::from_ptr(name).to_string_lossy().into_owned(),
            )
        };
        let c = &self.counters;
        let offset = start.duration_since(self.origin).as_nanos() as u64;
        Ok(CaptureEvidence {
            driver,
            device,
            device_rate: spec.freq.max(0) as u32,
            device_buffer_frames: frames.max(0) as u32,
            sample_rate: self.backend.sample_rate,
            channels: self.backend.channels,
            frames_captured: c.captured.load(Ordering::Acquire),
            frames_dropped: c.dropped.load(Ordering::Relaxed),
            frames_read: self.read,
            frames_pending: self.available_frames() as u64,
            callbacks: c.callbacks.load(Ordering::Acquire),
            first_callback_ns: c.first_ns.load(Ordering::Relaxed).saturating_sub(offset),
            last_callback_ns: c.last_ns.load(Ordering::Relaxed).saturating_sub(offset),
            ring_underflows: self.input.underflows(),
            ring_overflows: self.callback_overflows(),
        })
    }

    fn callback_overflows(&self) -> u64 {
        self.counters.overflows.load(Ordering::Relaxed)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.counters.lifecycle.shutdown_and_wait(self.shutdown);
        // SAFETY: Destroy synchronizes with the device and unbinds the stream
        // even on a grace timeout. Only then reclaim the unique callback box.
        unsafe {
            (self.audio.api.destroy)(self.stream);
            drop(Box::from_raw(self.callback));
        }
    }
}
