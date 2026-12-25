//! SDL owns the device thread and any sample rate conversion. The producer
//! publishes whole interleaved frames, and the callback never waits for data.
mod capture;
mod loader;

pub use capture::Capture;

use super::{AudioDeviceBackend, Backend, DeviceDirection, DeviceInfo, Inventory, Request, select};
use crate::config::{AudioDeviceConfig, parse_config_str};
use crate::evidence::PlaybackEvidence;
use crate::ring::{SpscConsumer, SpscProducer, SpscRing, StreamLifecycle};
use foundation::dynlib::DynLib;
pub use loader::{sdl3_files, sdl3_library_file};
use loader::{SDL_INIT_LOCK, load_sdl3};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const INIT_AUDIO: u32 = 0x10;
const DEFAULT_PLAYBACK: u32 = 0xffff_ffff;
const DEFAULT_RECORDING: u32 = 0xffff_fffe;
const AUDIO_F32: u32 = if cfg!(target_endian = "little") {
    0x8120
} else {
    0x9120
};

#[repr(C)]
#[derive(Default)]
struct Spec {
    format: u32,
    channels: c_int,
    freq: c_int,
}

type Stream = *mut c_void;
type Feed = unsafe extern "C" fn(*mut c_void, Stream, c_int, c_int);
type Put = unsafe extern "C" fn(Stream, *const c_void, c_int) -> bool;
type Get = unsafe extern "C" fn(Stream, *mut c_void, c_int) -> c_int;
type DeviceList = unsafe extern "C" fn(*mut c_int) -> *mut u32;

struct SdlAudioApi {
    _lib: DynLib,
    init: unsafe extern "C" fn(u32) -> bool,
    quit: unsafe extern "C" fn(u32),
    error: unsafe extern "C" fn() -> *const c_char,
    driver: unsafe extern "C" fn() -> *const c_char,
    open: unsafe extern "C" fn(u32, *const Spec, Feed, *mut c_void) -> Stream,
    device: unsafe extern "C" fn(Stream) -> u32,
    name: unsafe extern "C" fn(u32) -> *const c_char,
    format: unsafe extern "C" fn(u32, *mut Spec, *mut c_int) -> bool,
    resume: unsafe extern "C" fn(Stream) -> bool,
    put: Put,
    flush: unsafe extern "C" fn(Stream) -> bool,
    queued: unsafe extern "C" fn(Stream) -> c_int,
    destroy: unsafe extern "C" fn(Stream),
    get: Get,
    pause: unsafe extern "C" fn(Stream) -> bool,
    free: unsafe extern "C" fn(*mut c_void),
    playback_devices: DeviceList,
    recording_devices: DeviceList,
    physical: unsafe extern "C" fn(u32) -> bool,
    driver_count: unsafe extern "C" fn() -> c_int,
    driver_at: unsafe extern "C" fn(c_int) -> *const c_char,
}

// Hold the confined SDL3 library handle process-wide (like window-input's
// video runtime) so audio-only Playback teardown calls SDL_QuitSubSystem
// without dlclose-ing SDL3 without SDL_Quit. Failed loads are never cached.
static SDL_AUDIO_API: OnceLock<SdlAudioApi> = OnceLock::new();

impl SdlAudioApi {
    fn load() -> Result<Self, String> {
        let lib = load_sdl3()?;
        macro_rules! symbol {
            ($name:literal) => {{
                // SAFETY: Types below follow SDL3's SDL_init.h, SDL_error.h and
                // SDL_audio.h. SDL_AUDIO_API keeps the library alive for the process.
                unsafe { lib.symbol($name) }.map_err(|e| e.to_string())?
            }};
        }
        let init = symbol!(c"SDL_InitSubSystem");
        let error = symbol!(c"SDL_GetError");
        // Resolve everything before storing the library handle or acquiring audio.
        let quit = symbol!(c"SDL_QuitSubSystem");
        let driver = symbol!(c"SDL_GetCurrentAudioDriver");
        let open = symbol!(c"SDL_OpenAudioDeviceStream");
        let device = symbol!(c"SDL_GetAudioStreamDevice");
        let name = symbol!(c"SDL_GetAudioDeviceName");
        let format = symbol!(c"SDL_GetAudioDeviceFormat");
        let resume = symbol!(c"SDL_ResumeAudioStreamDevice");
        let put = symbol!(c"SDL_PutAudioStreamData");
        let flush = symbol!(c"SDL_FlushAudioStream");
        let queued = symbol!(c"SDL_GetAudioStreamQueued");
        let destroy = symbol!(c"SDL_DestroyAudioStream");
        let get = symbol!(c"SDL_GetAudioStreamData");
        let pause = symbol!(c"SDL_PauseAudioStreamDevice");
        let free = symbol!(c"SDL_free");
        let playback_devices = symbol!(c"SDL_GetAudioPlaybackDevices");
        let recording_devices = symbol!(c"SDL_GetAudioRecordingDevices");
        let physical = symbol!(c"SDL_IsAudioDevicePhysical");
        let driver_count = symbol!(c"SDL_GetNumAudioDrivers");
        let driver_at = symbol!(c"SDL_GetAudioDriver");
        Ok(Self {
            _lib: lib,
            init,
            quit,
            error,
            driver,
            open,
            device,
            name,
            format,
            resume,
            put,
            flush,
            queued,
            destroy,
            get,
            pause,
            free,
            playback_devices,
            recording_devices,
            physical,
            driver_count,
            driver_at,
        })
    }
}

struct Audio {
    api: &'static SdlAudioApi,
}

impl Audio {
    fn init() -> Result<Self, String> {
        let _guard = SDL_INIT_LOCK
            .lock()
            .map_err(|_| "SDL initialization lock poisoned")?;
        let api = match SDL_AUDIO_API.get() {
            Some(api) => api,
            None => {
                let loaded = SdlAudioApi::load()?;
                let _ = SDL_AUDIO_API.set(loaded);
                SDL_AUDIO_API
                    .get()
                    .ok_or("SDL3 audio library failed to store in OnceLock")?
            }
        };
        // SAFETY: Serialized with video initialization. No global SDL_Quit.
        if !unsafe { (api.init)(INIT_AUDIO) } {
            return Err(last_error(api.error, "SDL_InitSubSystem(audio)"));
        }
        Ok(Self { api })
    }

    fn failure(&self, operation: &str) -> String {
        last_error(self.api.error, operation)
    }
}

fn last_error(error: unsafe extern "C" fn() -> *const c_char, operation: &str) -> String {
    // SAFETY: SDL_GetError returns a non-null thread-local string, copied immediately.
    let message = unsafe { CStr::from_ptr(error()) };
    format!("{operation} failed: {}", message.to_string_lossy())
}

impl Drop for Audio {
    fn drop(&mut self) {
        let _guard = SDL_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: Exactly one successful initialization, all streams destroyed.
        unsafe { (self.api.quit)(INIT_AUDIO) };
    }
}

#[derive(Default)]
struct Counters {
    lifecycle: StreamLifecycle,
    finishing: AtomicBool,
    callbacks: AtomicU64,
    written: AtomicU64,
    underflows: AtomicU64,
    first_ns: AtomicU64,
    last_ns: AtomicU64,
}

struct Callback {
    input: SpscConsumer<f32>,
    scratch: Vec<f32>,
    channels: usize,
    put: Put,
    counters: Arc<Counters>,
    origin: Instant,
}

unsafe extern "C" fn feed(data: *mut c_void, stream: Stream, additional: c_int, _: c_int) {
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
    let mut needed = (additional.max(0) as usize).div_ceil(frame_bytes) * cb.channels;
    while needed > 0 {
        let mut n = needed.min(cb.scratch.len());
        // A final short block is intentional. During streaming, let the ring
        // count a short read and SDL fill the unserved remainder with silence.
        if counts.finishing.load(Ordering::Acquire) {
            n = n.min(cb.input.len());
        }
        let got = cb.input.pop_slice(&mut cb.scratch[..n]);
        if got > 0 {
            // SAFETY: SDL copies these initialized samples before returning.
            // The validated ring bounds the byte count to a positive C int.
            if !unsafe {
                (cb.put)(
                    stream,
                    cb.scratch.as_ptr().cast(),
                    (got * size_of::<f32>()) as c_int,
                )
            } {
                counts.lifecycle.signal_device_loss();
                return;
            }
            counts
                .written
                .fetch_add((got / cb.channels) as u64, Ordering::Release);
        }
        if got < n || got == 0 {
            break;
        }
        needed -= got;
    }
    counts
        .underflows
        .store(cb.input.underflows(), Ordering::Relaxed);
    counts.callbacks.fetch_add(1, Ordering::Release);
}

/// Default SDL3 output (Linux and Windows). Open and drop on the SDL owner
/// thread. Dropping cancels pending output. Use finish for a finite clip.
pub struct Playback {
    audio: Audio,
    stream: Stream,
    callback: *mut Callback,
    counters: Arc<Counters>,
    output: SpscProducer<f32>,
    pcm: Vec<f32>,
    submitted: u64,
    started: Option<Instant>,
    origin: Instant,
    shutdown: Duration,
    backend: Backend,
}

impl Playback {
    /// PCM16 adapter for interactive game audio.
    pub fn try_open(sample_rate: u32, channels: u16) -> Result<Self, String> {
        let mut cfg =
            parse_config_str(include_str!("../../broadsword.toml")).map_err(|e| e.to_string())?;
        cfg.sample_rate = sample_rate;
        cfg.channels = channels;
        Self::open(&cfg)
    }

    /// Select output only and open paused. No input endpoint is accessed.
    pub fn open(cfg: &AudioDeviceConfig) -> Result<Self, String> {
        let backend = select(cfg, Request::Playback).map_err(|e| e.to_string())?;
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
            input,
            channels,
            counters: counters.clone(),
            put: audio.api.put,
            origin,
            scratch: vec![0.0; backend.buffer_frames as usize * channels],
        }));
        // SAFETY: SDL copies spec, starts paused and retains the stable callback
        // pointer only for the lifetime of the returned stream.
        let stream = unsafe { (audio.api.open)(DEFAULT_PLAYBACK, &spec, feed, callback.cast()) };
        if stream.is_null() {
            // SAFETY: No stream was created so SDL cannot call feed.
            unsafe { drop(Box::from_raw(callback)) };
            return Err(audio.failure("SDL_OpenAudioDeviceStream"));
        }
        Ok(Self {
            audio,
            stream,
            callback,
            counters,
            output,
            pcm: Vec::new(),
            submitted: 0,
            started: None,
            origin,
            shutdown: Duration::from_millis(cfg.shutdown_grace_ms),
            backend,
        })
    }

    pub fn writable_frames(&self) -> usize {
        (self.output.capacity() - self.output.len()) / usize::from(self.backend.channels)
    }

    /// Nonblocking, all-or-nothing submission of interleaved f32 frames.
    pub fn write(&mut self, samples: &[f32]) -> Result<(), String> {
        self.queue(samples)?;
        if !samples.is_empty() {
            self.start()?;
        }
        Ok(())
    }

    /// Like [`Playback::write`] but leaves a paused stream paused, so a caller
    /// can prime the ring before the first device callback. Call
    /// [`Playback::start`] afterwards.
    pub fn write_paused(&mut self, samples: &[f32]) -> Result<(), String> {
        self.queue(samples)
    }

    /// Whether the stream has actually resumed and is still available.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.started.is_some() && !self.is_device_lost()
    }

    /// Resumes the device once queued audio exists. Later calls do nothing.
    pub fn start(&mut self) -> Result<(), String> {
        if self.is_device_lost() {
            return Err("SDL audio submission failed".into());
        }
        if self.started.is_some() {
            return Ok(());
        }
        if self.submitted == 0 {
            return Err("no audio submitted".into());
        }
        let start = Instant::now();
        // SAFETY: The initialized stream is paused and has queued input.
        if !unsafe { (self.audio.api.resume)(self.stream) } {
            self.counters.lifecycle.signal_device_loss();
            return Err(self.audio.failure("SDL_ResumeAudioStreamDevice"));
        }
        self.started = Some(start);
        Ok(())
    }

    /// All frames in the current segment have been submitted. Resume even a
    /// short segment, allowing the device to ask for a partial last block.
    /// Subsequent submissions return to normal underrun accounting.
    pub fn start_drain(&mut self) -> Result<(), String> {
        if self.submitted == 0 {
            return Err("no audio submitted".into());
        }
        self.counters.finishing.store(true, Ordering::Release);
        self.start()
    }

    /// Callback reads that found fewer queued frames than the device asked
    /// for, counted so far. Each is an audible gap (a playback xrun).
    #[must_use]
    pub fn underflows(&self) -> u64 {
        self.counters.underflows.load(Ordering::Relaxed)
    }

    /// Frames copied to SDL by the device callback so far.
    #[must_use]
    pub fn frames_written(&self) -> u64 {
        self.counters.written.load(Ordering::Acquire)
    }

    /// Frames accepted by `write`/`write_paused` so far.
    #[must_use]
    pub fn frames_submitted(&self) -> u64 {
        self.submitted
    }

    /// True after SDL rejected a callback submission or a resume.
    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.counters.lifecycle.is_device_lost()
    }

    /// The validated route and stream profile.
    #[must_use]
    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    fn queue(&mut self, samples: &[f32]) -> Result<(), String> {
        let channels = usize::from(self.backend.channels);
        if !samples.len().is_multiple_of(channels) || samples.iter().any(|s| !s.is_finite()) {
            return Err("expected complete finite audio frames".into());
        }
        if self.counters.lifecycle.is_device_lost() {
            return Err("SDL audio submission failed".into());
        }
        if samples.is_empty() {
            return Ok(());
        }
        if !self.output.try_push_slice(samples) {
            return Err("audio ring full".into());
        }
        if self.counters.finishing.load(Ordering::Relaxed) {
            self.counters.finishing.store(false, Ordering::Release);
        }
        self.submitted += (samples.len() / channels) as u64;
        Ok(())
    }

    pub fn write_pcm16(&mut self, samples: &[i16]) -> bool {
        if samples.len() > self.output.capacity() {
            return false;
        }
        let mut pcm = std::mem::take(&mut self.pcm);
        pcm.clear();
        pcm.extend(samples.iter().map(|&v| f32::from(v) / 32768.0));
        let ok = self.write(&pcm).is_ok();
        self.pcm = pcm;
        ok
    }

    /// Drain through an additional device request. This observes delivery to
    /// SDL, not the time at which the DAC renders the last sample.
    pub fn finish(self, timeout: Duration) -> Result<PlaybackEvidence, String> {
        self.finish_while(timeout, |_| true)
    }

    /// Drain like [`Self::finish`] while the owner wants to continue. The
    /// observer runs on the calling thread outside the real-time callback.
    /// Returning false stops draining. Either way, freeze callback counters
    /// before returning the evidence, including any unwritten queued frames.
    pub fn finish_while(
        self,
        timeout: Duration,
        mut keep_playing: impl FnMut(&Self) -> bool,
    ) -> Result<PlaybackEvidence, String> {
        let start = self.started.ok_or("no audio submitted")?;
        let counts = &self.counters;
        counts.finishing.store(true, Ordering::Release);
        let wait = Instant::now();
        let mut flushed_at = None;
        loop {
            if counts.lifecycle.is_device_lost() {
                return Err("SDL audio submission failed".into());
            }
            if !keep_playing(&self) {
                break;
            }
            let callbacks = counts.callbacks.load(Ordering::Acquire);
            if let Some(at) = flushed_at {
                // SAFETY: The live stream stays bound until drop.
                let queued = unsafe { (self.audio.api.queued)(self.stream) };
                if queued < 0 {
                    return Err(self.audio.failure("SDL_GetAudioStreamQueued"));
                }
                if queued == 0 && callbacks > at {
                    break;
                }
            } else if counts.written.load(Ordering::Acquire) == self.submitted {
                // SAFETY: The final block was copied to this live stream.
                if !unsafe { (self.audio.api.flush)(self.stream) } {
                    return Err(self.audio.failure("SDL_FlushAudioStream"));
                }
                flushed_at = Some(counts.callbacks.load(Ordering::Acquire));
            }
            if wait.elapsed() >= timeout {
                return Err("SDL playback drain timed out".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // Freeze the callback counters before reading the final snapshot.
        if !counts.lifecycle.shutdown_and_wait(self.shutdown) {
            return Err("SDL callback still active after drain".into());
        }
        if counts.lifecycle.is_device_lost() {
            return Err("SDL audio submission failed".into());
        }
        self.evidence(start)
    }

    fn evidence(&self, start: Instant) -> Result<PlaybackEvidence, String> {
        let mut spec = Spec::default();
        let mut frames = 0;
        // SAFETY: Stream is live and the output pointers have SDL_AudioSpec
        // and int layout. Copy SDL-owned names before teardown.
        let (driver, device) = unsafe {
            let id = (self.audio.api.device)(self.stream);
            if id == 0 || !(self.audio.api.format)(id, &mut spec, &mut frames) {
                return Err(self.audio.failure("SDL_GetAudioDeviceFormat"));
            }
            let name = (self.audio.api.name)(id);
            if name.is_null() {
                return Err(self.audio.failure("SDL_GetAudioDeviceName"));
            }
            let device = CStr::from_ptr(name).to_string_lossy().into_owned();
            let driver = (self.audio.api.driver)();
            if driver.is_null() {
                return Err(self.audio.failure("SDL_GetCurrentAudioDriver"));
            }
            (
                CStr::from_ptr(driver).to_string_lossy().into_owned(),
                device,
            )
        };
        let c = &self.counters;
        let offset = start.duration_since(self.origin).as_nanos() as u64;
        Ok(PlaybackEvidence {
            driver,
            device,
            device_rate: spec.freq as u32,
            device_buffer_frames: frames as u32,
            sample_rate: self.backend.sample_rate,
            channels: self.backend.channels,
            frames_submitted: self.submitted,
            frames_written: c.written.load(Ordering::Acquire),
            callbacks: c.callbacks.load(Ordering::Acquire),
            first_callback_ns: c.first_ns.load(Ordering::Relaxed).saturating_sub(offset),
            last_callback_ns: c.last_ns.load(Ordering::Relaxed).saturating_sub(offset),
            ring_underflows: c.underflows.load(Ordering::Relaxed),
            ring_overflows: self.output.overflows(),
        })
    }
}

impl Drop for Playback {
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

/// Copies an SDL-owned C string; `None` for null.
///
/// # Safety
/// `text` must be null or a valid NUL-terminated string that outlives this call.
unsafe fn owned(text: *const c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: Non-null, and the caller guarantees a live NUL-terminated string.
    let text = unsafe { CStr::from_ptr(text) };
    Some(text.to_string_lossy().into_owned())
}

fn describe(
    api: &SdlAudioApi,
    id: u32,
    direction: DeviceDirection,
    fallback: &str,
) -> Result<DeviceInfo, String> {
    let mut spec = Spec::default();
    let mut frames = 0;
    // SAFETY: Audio is initialized; the out pointers have SDL_AudioSpec and int layout.
    if !unsafe { (api.format)(id, &mut spec, &mut frames) } {
        return Err(last_error(api.error, "SDL_GetAudioDeviceFormat"));
    }
    // SAFETY: SDL returns null or a string valid until the device list changes.
    let name = unsafe { owned((api.name)(id)) }.unwrap_or_else(|| fallback.to_string());
    let default = id == DEFAULT_PLAYBACK || id == DEFAULT_RECORDING;
    Ok(DeviceInfo {
        id,
        name,
        direction,
        // SAFETY: Any ID is accepted; logical and unknown IDs return false.
        physical: !default && unsafe { (api.physical)(id) },
        sample_rate: spec.freq.max(0) as u32,
        channels: u16::try_from(spec.channels.max(0)).unwrap_or(u16::MAX),
        buffer_frames: frames.max(0) as u32,
    })
}

fn list(
    api: &SdlAudioApi,
    devices: DeviceList,
    direction: DeviceDirection,
    call: &str,
) -> Result<Vec<DeviceInfo>, String> {
    let mut count = 0;
    // SAFETY: Audio is initialized; SDL allocates a zero-terminated ID array.
    let ids = unsafe { devices(&mut count) };
    if ids.is_null() {
        return Err(last_error(api.error, call));
    }
    // SAFETY: SDL reports `count` valid entries; freed exactly once below.
    let copied = unsafe { std::slice::from_raw_parts(ids, count.max(0) as usize) }.to_vec();
    // SAFETY: The array came from SDL's allocator.
    unsafe { (api.free)(ids.cast()) };
    copied
        .into_iter()
        .map(|id| describe(api, id, direction, "unnamed"))
        .collect()
}

/// SDL3 behind [`AudioDeviceBackend`]. Driver choice follows SDL
/// (`SDL_AUDIO_DRIVER`), and the library is the confined Broadsword SDK.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sdl3Backend;

impl AudioDeviceBackend for Sdl3Backend {
    type Playback = Playback;
    type Capture = Capture;

    fn name(&self) -> &'static str {
        "sdl3"
    }

    fn enumerate(&self) -> Result<Inventory, String> {
        let audio = Audio::init()?;
        let api = audio.api;
        // SAFETY: Pure queries on the initialized subsystem; strings copied at once.
        let compiled = unsafe {
            (0..(api.driver_count)())
                .filter_map(|i| owned((api.driver_at)(i)))
                .collect()
        };
        // SAFETY: Initialized above.
        let driver = unsafe { owned((api.driver)()) }
            .ok_or_else(|| last_error(api.error, "SDL_GetCurrentAudioDriver"))?;
        let mut devices = list(
            api,
            api.playback_devices,
            DeviceDirection::Playback,
            "SDL_GetAudioPlaybackDevices",
        )?;
        devices.extend(list(
            api,
            api.recording_devices,
            DeviceDirection::Recording,
            "SDL_GetAudioRecordingDevices",
        )?);
        // A driver may lack a default in one direction. Record only those present.
        let defaults = [
            (
                DEFAULT_PLAYBACK,
                DeviceDirection::Playback,
                "default playback",
            ),
            (
                DEFAULT_RECORDING,
                DeviceDirection::Recording,
                "default recording",
            ),
        ]
        .into_iter()
        .filter_map(|(id, dir, name)| describe(api, id, dir, name).ok())
        .collect();
        Ok(Inventory {
            backend: "sdl3",
            driver,
            compiled_drivers: compiled,
            devices,
            defaults,
        })
    }

    fn open_playback(&self, cfg: &AudioDeviceConfig) -> Result<Playback, String> {
        Playback::open(cfg)
    }

    fn open_capture(&self, cfg: &AudioDeviceConfig) -> Result<Capture, String> {
        Capture::open(cfg)
    }
}

#[cfg(test)]
mod playback_clock {
    use super::*;

    #[test]
    fn final_drain_reports_timeout_and_device_loss_even_during_stop() {
        const CASE: &str = "backend::sdl::playback_clock::final_drain_reports_timeout_and_device_loss_even_during_stop";
        const CHILD: &str = "FORGE_SDL_DRAIN_CHILD";
        if std::env::var(CHILD).as_deref() != Ok(CASE) {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", CASE, "--nocapture"])
                .env(CHILD, CASE)
                .env_remove("SDL_DYNAMIC_API")
                .env_remove("SDL3_DYNAMIC_API")
                .env("SDL_AUDIO_DRIVER", "dummy")
                .env("SDL_AUDIODRIVER", "dummy")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains("1 passed"),
                "{stdout}{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        assert_eq!(std::env::var("SDL_AUDIO_DRIVER").unwrap(), "dummy");
        assert_eq!(std::env::var("SDL_AUDIODRIVER").unwrap(), "dummy");
        let fixture =
            include_bytes!("../../../mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
        assert_eq!(&fixture[36..40], b"data");
        let pcm = fixture[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|word| i16::from_le_bytes(*word))
            .collect::<Vec<_>>();
        let start = || {
            let mut output = Playback::try_open(48_000, 2).unwrap();
            assert!(output.write_pcm16(&pcm));
            output
        };
        let timeout = start().finish(Duration::ZERO).unwrap_err();
        assert!(timeout.contains("timed out"), "{timeout}");
        let error = start()
            .finish_while(Duration::from_secs(2), |output| {
                // A failing callback and an owner stop can race. Exercise the
                // same lifecycle transition as a failed SDL submission.
                output.counters.lifecycle.signal_device_loss();
                false
            })
            .unwrap_err();
        assert!(error.contains("SDL audio submission failed"), "{error}");
    }
}
