//! Audio input and output behind the DAW v2 workspace: WAV sample-rate
//! conversion, microphone recording, and background bounce and export jobs.
//!
//! [`crate::daw_workspace::DawWorkspace`] owns the song and calls into this
//! module. Nothing here blocks the UI thread except [`Recorder::finish`], which
//! waits for the input device to close.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use daw::project::{Bounce, Project};
use timeline::time::Time;

use crate::background_jobs::BackgroundComputePool;
use crate::daw_workspace::{
    BounceExportSummary, DAW_SAMPLE_RATE, WavImportReport, render_song, write_bounce_wavs,
};

/// App-side DAW audio state.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// Publish the master to the asset database once the bounce finishes.
    pub(crate) publish_master: bool,
    /// Follows the window, even when a queued export outlives its workspace.
    pub(crate) sources: SharedSources,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SharedSources(Arc<Mutex<crate::media_import::ExportSources>>);

impl SharedSources {
    pub(crate) fn current(&self) -> MutexGuard<'_, crate::media_import::ExportSources> {
        lock(&self.0)
    }
}

/// What a WAV import with sample-rate conversion placed on the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResampledImportReport {
    /// The placed take. `frames` counts 48 kHz frames.
    pub take: WavImportReport,
    pub source_rate: u32,
}

/// State of the current or most recent background bounce.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BounceState {
    /// The song has no bounce, or changed since the last one.
    #[default]
    Idle,
    /// Queued, rendering or writing files.
    Running,
    Finished,
    Failed(String),
}

impl BounceState {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed(_) => "failed",
        }
    }
}

/// State of a recording from the default input device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RecordState {
    #[default]
    Idle,
    /// Opening the input device.
    Starting,
    Recording {
        frames: usize,
    },
    /// Capture ended and the take waits for `finish_recording`.
    Stopped {
        frames: usize,
    },
    /// Nothing was captured, for example without an input device.
    Failed(String),
}

impl RecordState {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Recording { .. } => "recording",
            Self::Stopped { .. } => "stopped",
            Self::Failed(_) => "failed",
        }
    }
}

/// What a finished recording added to the song.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordReport {
    pub track: String,
    pub frames: usize,
    /// Frames lost because the recording thread fell behind the device.
    pub dropped_frames: u64,
    /// True when the song was lengthened so the whole take fits.
    pub extended_song: bool,
    /// Why capture ended early. The audio up to that point is kept.
    pub device_error: Option<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// --- Sample-rate conversion -------------------------------------------------

/// Sinc zero crossings on each side of the kernel centre.
const KERNEL_ZEROS: usize = 64;
/// Table entries per zero crossing. Linear interpolation errs below -100 dB.
const KERNEL_STEPS: usize = 512;
/// Kaiser shape for about 90 dB of stopband rejection.
const KERNEL_BETA: f64 = 9.0;
/// Cutoff as a fraction of the lower Nyquist rate, so the stopband starts there.
const KERNEL_CUTOFF: f64 = 0.955;
/// Output frames that justify another conversion thread.
const RESAMPLE_FRAMES_PER_THREAD: usize = 65_536;

/// Zeroth-order modified Bessel function of the first kind.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let mut k = 1.0;
    while term > sum * 1e-17 {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

/// Right half of the Kaiser-windowed sinc, with a zero past its end.
fn kernel_table() -> Vec<f64> {
    let len = KERNEL_ZEROS * KERNEL_STEPS;
    let norm = bessel_i0(KERNEL_BETA);
    let mut table: Vec<f64> = (0..=len)
        .map(|i| {
            let x = std::f64::consts::PI * KERNEL_CUTOFF * i as f64 / KERNEL_STEPS as f64;
            let sinc = if i == 0 { 1.0 } else { x.sin() / x };
            let edge = i as f64 / len as f64;
            let window = bessel_i0(KERNEL_BETA * (1.0 - edge * edge).max(0.0).sqrt()) / norm;
            KERNEL_CUTOFF * sinc * window
        })
        .collect();
    table.push(0.0);
    table
}

/// Converts full-scale ±1 stereo audio at `rate` to 48 kHz PCM16.
///
/// Output frame `n` is the band-limited input at exactly `n / 48000` seconds, so
/// pitch, length and alignment are kept. Peaks past full scale are clipped.
pub(crate) fn resample_to_project_rate(source: &[[f64; 2]], rate: u32) -> Vec<[i16; 2]> {
    if source.is_empty() || rate == 0 {
        return Vec::new();
    }
    let (from, to) = (u64::from(rate), u64::from(DAW_SAMPLE_RATE));
    let frames = ((source.len() as u64 * to + from / 2) / from).max(1) as usize;
    let table = kernel_table();
    // Lowering the rate also lowers the cutoff, which widens the kernel.
    let ratio = (to as f64 / from as f64).min(1.0);
    let reach = (KERNEL_ZEROS as f64 / ratio).ceil() as usize;
    let table_end = (KERNEL_ZEROS * KERNEL_STEPS) as f64;
    let at = |n: usize| {
        let position = n as u64 * from;
        let base = (position / to) as usize;
        let fraction = (position % to) as f64 / to as f64;
        let first = (base + 1).saturating_sub(reach);
        let last = (base + reach + 1).min(source.len());
        let mut sum = [0.0; 2];
        for (k, frame) in source.iter().enumerate().take(last).skip(first) {
            let distance = (k as f64 - base as f64 - fraction).abs();
            let x = distance * ratio * KERNEL_STEPS as f64;
            if x < table_end {
                let i = x as usize;
                let weight = table[i] + (table[i + 1] - table[i]) * (x - i as f64);
                sum[0] += frame[0] * weight;
                sum[1] += frame[1] * weight;
            }
        }
        sum.map(|v| (v * ratio * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16)
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8)
        .min(frames.div_ceil(RESAMPLE_FRAMES_PER_THREAD));
    let mut out = vec![[0_i16; 2]; frames];
    let share = frames.div_ceil(threads);
    std::thread::scope(|scope| {
        for (i, chunk) in out.chunks_mut(share).enumerate() {
            let at = &at;
            scope.spawn(move || {
                for (j, frame) in chunk.iter_mut().enumerate() {
                    *frame = at(i * share + j);
                }
            });
        }
    });
    out
}

// --- Background bounce ------------------------------------------------------

/// Where a background export writes, and the song file to write with it.
pub(crate) struct ExportTarget {
    pub(crate) dir: PathBuf,
    pub(crate) song: Option<Vec<u8>>,
    pub(crate) sources: Option<SharedSources>,
}

/// The audio a background job starts from.
pub(crate) enum BounceSource {
    Bounced(Arc<Bounce>),
    Render(Arc<Project>, Vec<PathBuf>),
}

pub(crate) struct BounceOutput {
    pub(crate) bounce: Arc<Bounce>,
    pub(crate) export: Option<BounceExportSummary>,
}

type BounceResult = Result<BounceOutput, String>;

/// One bounce or export on the shared background pool.
///
/// The worker holds only a weak reference to the result slot, so dropping the
/// job abandons a bounce, and a worker that ended without a result is noticed.
pub(crate) struct BounceJob {
    slot: Arc<Mutex<Option<BounceResult>>>,
    pub(crate) exporting: bool,
    /// The song changed after the job started. Its audio is no longer current.
    pub(crate) stale: bool,
}

impl BounceJob {
    /// Returns the job and its background-pool id.
    pub(crate) fn spawn(
        pool: &mut BackgroundComputePool,
        source: BounceSource,
        export: Option<ExportTarget>,
    ) -> Result<(Self, u64), String> {
        let slot = Arc::new(Mutex::new(None));
        let out = Arc::downgrade(&slot);
        let exporting = export.is_some();
        let label = if exporting {
            "DAW WAV export"
        } else {
            "DAW bounce"
        };
        let id = pool.spawn_job(label, move |ctx| {
            // An export was promised to disk, so it outlives edits and the workspace.
            if !exporting && out.strong_count() == 0 {
                return Err("the song changed before the bounce started".into());
            }
            let run = || -> BounceResult {
                let bounce = match source {
                    BounceSource::Bounced(bounce) => bounce,
                    BounceSource::Render(project, insert_paths) => {
                        ctx.set_progress(0.05, "rendering");
                        Arc::new(render_song(&project, &insert_paths)?)
                    }
                };
                if ctx.is_cancelled() {
                    return Err("cancelled".into());
                }
                let export = match export {
                    Some(target) => {
                        ctx.set_progress(0.7, "writing WAV files");
                        Some(write_bounce_wavs(
                            &bounce,
                            target.song.as_deref(),
                            &target.dir,
                            target.sources.as_ref(),
                        )?)
                    }
                    None => None,
                };
                Ok(BounceOutput { bounce, export })
            };
            let result = run();
            let summary = match &result {
                Ok(output) => Ok(format!(
                    "master {} B, {} stems",
                    output.bounce.master.len(),
                    output.bounce.stems.len()
                )),
                Err(error) => Err(error.clone()),
            };
            if let Some(slot) = out.upgrade() {
                *lock(&slot) = Some(result);
            }
            summary
        })?;
        let job = Self {
            slot,
            exporting,
            stale: false,
        };
        Ok((job, id))
    }

    pub(crate) fn state(&self) -> BounceState {
        // Read the worker's presence first: it stores its result before leaving.
        let running = Arc::weak_count(&self.slot) > 0;
        match &*lock(&self.slot) {
            Some(Ok(_)) => BounceState::Finished,
            Some(Err(error)) => BounceState::Failed(error.clone()),
            None if running => BounceState::Running,
            None => BounceState::Failed(ENDED_WITHOUT_RESULT.into()),
        }
    }

    /// The result, once the worker has ended.
    pub(crate) fn take(&self) -> Option<BounceResult> {
        let running = Arc::weak_count(&self.slot) > 0;
        let result = lock(&self.slot).take();
        if result.is_none() && !running {
            return Some(Err(ENDED_WITHOUT_RESULT.into()));
        }
        result
    }
}

const ENDED_WITHOUT_RESULT: &str = "the bounce was cancelled or ended unexpectedly";

// --- Recording --------------------------------------------------------------

/// Audio captured from the input device, not yet part of the song.
pub(crate) struct CapturedTake {
    pub(crate) start: Time,
    pub(crate) frames: Vec<[i16; 2]>,
    pub(crate) dropped_frames: u64,
    pub(crate) device_error: Option<String>,
}

#[derive(Default)]
struct RecordShared {
    stop: AtomicBool,
    state: Mutex<RecordState>,
}

/// Handle to one recording thread. Dropping it discards the recording.
pub(crate) struct Recorder {
    shared: Arc<RecordShared>,
    worker: Option<JoinHandle<Result<CapturedTake, String>>>,
}

impl Recorder {
    /// Starts recording up to `max_frames` for the timeline position `start`.
    /// The device is opened on the recording thread, so a missing one is
    /// reported by [`Self::state`] and [`Self::finish`].
    pub(crate) fn spawn(start: Time, max_frames: usize) -> Result<Self, String> {
        if cfg!(not(target_os = "linux")) {
            return Err("recording from an input device is supported on Linux only".into());
        }
        let shared = Arc::new(RecordShared::default());
        *lock(&shared.state) = RecordState::Starting;
        let thread_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("daw-record".into())
            .spawn(move || {
                let result = capture_take(&thread_shared, start, max_frames);
                *lock(&thread_shared.state) = match &result {
                    Ok(take) => RecordState::Stopped {
                        frames: take.frames.len(),
                    },
                    Err(error) => RecordState::Failed(error.clone()),
                };
                result
            })
            .map_err(|e| format!("cannot start the recording thread: {e}"))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    pub(crate) fn state(&self) -> RecordState {
        // Read the thread status first: a finished thread has stored its state.
        let ended = self.worker.as_ref().is_none_or(JoinHandle::is_finished);
        let state = lock(&self.shared.state).clone();
        match state {
            RecordState::Starting | RecordState::Recording { .. } if ended => {
                RecordState::Failed(RECORDER_CRASHED.into())
            }
            state => state,
        }
    }

    /// Stops the device and returns everything captured so far.
    pub(crate) fn finish(mut self) -> Result<CapturedTake, String> {
        self.shared.stop.store(true, Ordering::Release);
        self.worker
            .take()
            .ok_or(RECORDER_CRASHED)?
            .join()
            .map_err(|_| RECORDER_CRASHED)?
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

const RECORDER_CRASHED: &str = "the recording thread ended unexpectedly";

/// Opens the default input paused, at 48 kHz stereo.
#[cfg(target_os = "linux")]
pub(crate) fn open_input() -> Result<audio_device::backend::Capture, String> {
    /// About 171 ms, so a late poll loses nothing.
    const RING_FRAMES: usize = 8_192;
    let mut cfg = audio_device::config::default_profile().map_err(|e| e.to_string())?;
    cfg.sample_rate = DAW_SAMPLE_RATE;
    cfg.channels = 2;
    cfg.ring_capacity_frames = RING_FRAMES;
    audio_device::backend::Capture::open(&cfg)
        .map_err(|e| format!("no audio input device is available: {e}"))
}

#[cfg(target_os = "linux")]
fn capture_take(
    shared: &RecordShared,
    start: Time,
    max_frames: usize,
) -> Result<CapturedTake, String> {
    use std::time::{Duration, Instant};
    const POLL: Duration = Duration::from_millis(5);
    const STALL_TIMEOUT: Duration = Duration::from_secs(5);

    let mut input = open_input()?;
    input.start()?;
    *lock(&shared.state) = RecordState::Recording { frames: 0 };
    let mut frames: Vec<[i16; 2]> = Vec::new();
    let mut scratch: Vec<f32> = Vec::new();
    let mut last_audio = Instant::now();
    let mut device_error = None;
    while frames.len() < max_frames {
        // Read the request first, so audio queued before it is still kept.
        let stopping = shared.stop.load(Ordering::Acquire);
        let ready = input.available_frames().min(max_frames - frames.len());
        if ready > 0 {
            scratch.resize(ready * 2, 0.0);
            match input.read(&mut scratch) {
                Ok(got) => frames.extend(
                    scratch[..got * 2]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|frame| frame.map(capture_to_pcm16)),
                ),
                Err(error) => {
                    device_error = Some(error);
                    break;
                }
            }
            *lock(&shared.state) = RecordState::Recording {
                frames: frames.len(),
            };
            last_audio = Instant::now();
        }
        if stopping || frames.len() == max_frames {
            break;
        }
        if input.is_device_lost() {
            device_error = Some("the audio input device was lost".into());
            break;
        }
        if last_audio.elapsed() >= STALL_TIMEOUT {
            device_error = Some("the audio input device stopped delivering audio".into());
            break;
        }
        std::thread::sleep(POLL);
    }
    let observed = input.frames_dropped();
    let dropped_frames = match input.finish() {
        Ok(evidence) => evidence.frames_dropped,
        Err(error) => {
            device_error.get_or_insert(error);
            observed
        }
    };
    if frames.is_empty() {
        return Err(device_error
            .unwrap_or_else(|| "the recording was stopped before any audio arrived".into()));
    }
    Ok(CapturedTake {
        start,
        frames,
        dropped_frames,
        device_error,
    })
}

#[cfg(target_os = "linux")]
fn capture_to_pcm16(v: f32) -> i16 {
    (f64::from(v) * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

#[cfg(not(target_os = "linux"))]
fn capture_take(_: &RecordShared, _: Time, _: usize) -> Result<CapturedTake, String> {
    Err("recording from an input device is supported on Linux only".into())
}
