//! Playback, transport position and capture overdub on the selected audio backend.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use audio_device::backend::{Inventory, enumerate_devices};
use audio_dsp::sink::NullSink;
use daw::project::{Bounce, Project};
use daw::transport::Transport;
use timeline::time::Time;

#[cfg(target_os = "linux")]
use super::AudioSampleBuffer;
use super::{DAW_SAMPLE_RATE, DawWorkspace, RenderInserts, render_song, samples_to_time};
#[cfg(target_os = "linux")]
use crate::daw_io;

/// Frames handed to the audio device per write during song playback (~43 ms).
const SONG_CHUNK_FRAMES: usize = 2_048;
/// How often the playback thread refills the device and checks for a stop request.
const SONG_POLL: Duration = Duration::from_millis(5);
/// Playback fails when the device accepts no audio for this long.
const SONG_STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound on draining the last queued audio after the song end.
const SONG_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Report from a live `DeviceSink` or offline `NullSink` transport playback run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePlayReport {
    pub blocks: u64,
    pub frames: u64,
    pub xruns: u64,
    pub driver: String,
    pub ring_underflows: u64,
    pub clean_continuity: bool,
}

/// State of non-blocking song playback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SongState {
    #[default]
    Idle,
    /// Rendering the song or opening the audio device on the playback thread.
    Starting,
    Playing,
    /// Reached the song end.
    Finished,
    Stopped,
    /// Rendering or audio output failed, for example without an audio device.
    Failed(String),
}

impl SongState {
    /// True from the start request until the song ends, stops or fails.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Playing)
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Playing => "playing",
            Self::Finished => "finished",
            Self::Stopped => "stopped",
            Self::Failed(_) => "failed",
        }
    }
}

impl DawWorkspace {
    #[must_use]
    pub fn last_live_report(&self) -> Option<&LivePlayReport> {
        self.last_live_report.as_ref()
    }

    /// Enumerates host audio devices via `audio_device::backend::enumerate_devices`.
    pub fn enumerate_audio_devices() -> Result<Inventory, String> {
        enumerate_devices()
    }

    fn ensure_transport(&mut self, block_frames: usize) -> Result<&mut Transport, String> {
        if block_frames == 0 {
            return Err("block_frames must be > 0".into());
        }
        self.poll_playback();
        self.poll_bounce();
        if self.last_bounce.is_none() {
            let _ = self.bounce()?;
        }
        if self.transport.is_none() || self.transport_block_frames != block_frames {
            let prev_pos = self.transport.as_ref().map(Transport::position);
            let bounce = self.last_bounce.as_ref().ok_or("missing bounced master")?;
            let mut transport = Transport::from_bounce(bounce, block_frames)?;
            if let Some(pos) = prev_pos {
                let _ = transport.seek(pos);
            }
            self.transport = Some(transport);
            self.transport_block_frames = block_frames;
        }
        Ok(self.transport.as_mut().expect("transport initialized"))
    }

    /// Moves the transport playhead to `at`. A playing song continues from there.
    pub fn seek(&mut self, at: Time) -> Result<(), String> {
        let block = self.transport_block_frames;
        self.ensure_transport(block)?.seek(at)?;
        if self.is_song_playing() {
            self.play_song()?;
        }
        Ok(())
    }

    /// Starts playing the song from the playhead to its end and returns at once.
    ///
    /// A playback thread renders the song if needed, opens the default output
    /// (SDL on Linux, [`crate::studio_audio::StudioAudioOut`] elsewhere) and
    /// streams to it. Later failures, such as a missing audio device, are
    /// reported by [`Self::song_state`]. Playing again restarts the song, and
    /// any edit to the song stops it.
    pub fn play_song(&mut self) -> Result<(), String> {
        self.stop_song();
        self.poll_bounce();
        if self.project.strips().next().is_none() {
            return Err("nothing to play: add an audio take or MIDI clip first".into());
        }
        let source = match &self.last_bounce {
            Some(bounce) => SongSource::Bounced(Arc::clone(bounce)),
            None => SongSource::Render(Arc::clone(&self.project), self.capture_inserts()?),
        };
        let start = self.transport.as_ref().map_or(Time(0), Transport::position);
        let start = if start.0 >= self.project.duration().0 {
            Time(0)
        } else {
            start
        };
        let start_frame = start
            .to_samples(i64::from(DAW_SAMPLE_RATE))
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("invalid playhead position")?;
        self.playback = Some(SongPlayback::spawn(source, start_frame)?);
        Ok(())
    }

    /// Stops song playback and releases the audio device. Returns whether the
    /// song was playing. The playhead returns to where playback started.
    pub fn stop_song(&mut self) -> bool {
        let stopped = self.playback.as_mut().is_some_and(SongPlayback::stop);
        self.poll_playback();
        stopped
    }

    /// State of the current or most recent song playback.
    #[must_use]
    pub fn song_state(&self) -> SongState {
        self.playback
            .as_ref()
            .map_or(SongState::Idle, SongPlayback::state)
    }

    /// True while the song is starting or playing.
    #[must_use]
    pub fn is_song_playing(&self) -> bool {
        self.song_state().is_active()
    }

    /// Collects the render and the report produced by the playback thread.
    pub(super) fn poll_playback(&mut self) {
        let Some(playback) = &self.playback else {
            return;
        };
        let mut progress = playback.shared.progress();
        if let Some(bounce) = progress.bounce.take() {
            self.last_bounce = Some(bounce);
        }
        if let Some(report) = progress.report.take() {
            self.last_live_report = Some(report);
        }
    }

    /// Current playhead position: live while the song plays, otherwise the
    /// transport position (zero before first bounce/seek).
    #[must_use]
    pub fn playhead_position(&self) -> Time {
        if let Some(playback) = &self.playback
            && playback.state() == SongState::Playing
            && let Ok(at) = samples_to_time(playback.shared.progress().frame as i64)
        {
            return at;
        }
        self.transport.as_ref().map_or(Time(0), Transport::position)
    }

    /// Streams `frames` from the playhead through the offline `NullSink` (all platforms).
    pub fn play_offline(
        &mut self,
        frames: usize,
        block_frames: usize,
    ) -> Result<LivePlayReport, String> {
        let transport = self.ensure_transport(block_frames)?;
        let mut sink = NullSink::new(DAW_SAMPLE_RATE, block_frames).map_err(|e| e.to_string())?;
        let report = transport.play(&mut sink, frames)?;
        let summary = LivePlayReport {
            blocks: report.blocks,
            frames: report.frames,
            xruns: report.xruns,
            driver: "null".to_string(),
            ring_underflows: 0,
            clean_continuity: report.xruns == 0,
        };
        self.last_live_report = Some(summary.clone());
        Ok(summary)
    }

    /// Streams `frames` from the playhead through Linux `audio_dsp::sink::DeviceSink`
    /// (`SDL_AUDIO_DRIVER` / `SDL_AUDIODRIVER`, e.g. `dummy`, `disk`, `pipewire`).
    #[cfg(target_os = "linux")]
    pub fn play_live_device(
        &mut self,
        frames: usize,
        block_frames: usize,
    ) -> Result<LivePlayReport, String> {
        use audio_dsp::sink::DeviceSink;
        self.stop_song();
        let transport = self.ensure_transport(block_frames)?;
        let mut sink = DeviceSink::open_default(DAW_SAMPLE_RATE, 2, block_frames)
            .map_err(|e| e.to_string())?;
        let report = transport.play(&mut sink, frames)?;
        let ev = sink.finish().map_err(|e| e.to_string())?;
        let summary = LivePlayReport {
            blocks: report.blocks,
            frames: report.frames,
            xruns: report.xruns.max(ev.ring_underflows),
            driver: ev.driver.clone(),
            ring_underflows: ev.ring_underflows,
            clean_continuity: ev.transport_continuity().is_clean(),
        };
        self.last_live_report = Some(summary.clone());
        Ok(summary)
    }

    /// Live `DeviceSink` transport stub for non-Linux targets (keeps Windows cross-builds clean).
    #[cfg(not(target_os = "linux"))]
    pub fn play_live_device(
        &mut self,
        _frames: usize,
        _block_frames: usize,
    ) -> Result<LivePlayReport, String> {
        Err("live DeviceSink transport is supported on Linux only".into())
    }

    /// Plays the current bounced mix over `DeviceSink` while capturing stereo 48 kHz input
    /// through `audio_device::backend::Capture`, then commits the captured take to the v2 project.
    #[cfg(target_os = "linux")]
    pub fn record_capture_overdub(
        &mut self,
        take_name: &str,
        at: Time,
        frames: usize,
        block_frames: usize,
        timeout: Duration,
    ) -> Result<LivePlayReport, String> {
        use audio_dsp::sink::DeviceSink;

        self.stop_song();
        // Opened first, so a missing input is reported before anything plays.
        let mut capture = daw_io::open_input()?;
        let transport = self.ensure_transport(block_frames)?;
        transport.seek(at)?;
        let mut sink = DeviceSink::open_default(DAW_SAMPLE_RATE, 2, block_frames)
            .map_err(|e| e.to_string())?;
        let (report, pcm) = transport.record(&mut sink, &mut capture, frames, timeout)?;
        let cap_ev = capture.finish()?;
        let play_ev = sink.finish().map_err(|e| e.to_string())?;
        self.project_mut()?.record(take_name, at, &pcm)?;
        let buffer = AudioSampleBuffer::from_frames(pcm);
        self.record_added_take(
            take_name,
            at,
            buffer,
            self.arrangement.duration,
            self.arrangement.duration,
        )?;
        self.invalidate_render();
        let summary = LivePlayReport {
            blocks: report.blocks,
            frames: report.frames,
            xruns: report.xruns.max(play_ev.ring_underflows),
            driver: play_ev.driver.clone(),
            ring_underflows: play_ev.ring_underflows,
            clean_continuity: play_ev.transport_continuity().is_clean()
                && cap_ev.transport_continuity().is_clean(),
        };
        self.last_live_report = Some(summary.clone());
        Ok(summary)
    }

    /// Capture overdub stub for non-Linux targets (keeps Windows cross-builds clean).
    #[cfg(not(target_os = "linux"))]
    pub fn record_capture_overdub(
        &mut self,
        _take_name: &str,
        _at: Time,
        _frames: usize,
        _block_frames: usize,
        _timeout: Duration,
    ) -> Result<LivePlayReport, String> {
        Err("live audio-device capture recording is supported on Linux only".into())
    }
}

/// Default output for song playback. Opened, fed and dropped on one thread.
#[cfg(target_os = "linux")]
struct SongOutput {
    inner: audio_device::backend::Playback,
    scratch: Vec<f32>,
}

#[cfg(target_os = "linux")]
impl SongOutput {
    /// Four chunks, ~171 ms.
    const RING_FRAMES: usize = 4 * SONG_CHUNK_FRAMES;

    fn open() -> Result<Self, String> {
        let mut cfg = audio_device::config::default_profile().map_err(|e| e.to_string())?;
        cfg.sample_rate = DAW_SAMPLE_RATE;
        cfg.channels = 2;
        cfg.ring_capacity_frames = Self::RING_FRAMES;
        Ok(Self {
            inner: audio_device::backend::Playback::open(&cfg)?,
            scratch: Vec::new(),
        })
    }

    /// Queues `frames`, or returns `false` while the device queue is full.
    fn try_write(&mut self, frames: &[[i16; 2]]) -> Result<bool, String> {
        if self.inner.is_device_lost() {
            return Err("the audio device was lost".into());
        }
        if self.inner.writable_frames() < frames.len() {
            return Ok(false);
        }
        self.scratch.clear();
        self.scratch.extend(
            frames
                .as_flattened()
                .iter()
                .map(|&v| f32::from(v) / 32_768.0),
        );
        self.inner.write_paused(&self.scratch)?;
        Ok(true)
    }

    /// Starts the device once the first chunks are queued.
    fn start(&mut self) -> Result<(), String> {
        self.inner.start()
    }

    fn played_frames(&self) -> u64 {
        self.inner.frames_written()
    }

    fn driver(&self) -> String {
        "sdl3".into()
    }

    fn underflows(&self) -> u64 {
        self.inner.underflows()
    }

    /// Plays out the queue, then returns the driver name and underflow count.
    fn finish(self) -> Result<(String, u64), String> {
        let evidence = self.inner.finish(SONG_DRAIN_TIMEOUT)?;
        Ok((evidence.driver, evidence.ring_underflows))
    }
}

/// Default output for song playback. Opened, fed and dropped on one thread.
#[cfg(not(target_os = "linux"))]
struct SongOutput {
    inner: crate::studio_audio::StudioAudioOut,
    started: Option<Instant>,
}

#[cfg(not(target_os = "linux"))]
impl SongOutput {
    /// `StudioAudioOut` queues up to four writes and refuses more until one finishes.
    const QUEUED_WRITES: usize = 4;

    fn open() -> Result<Self, String> {
        let inner = crate::studio_audio::StudioAudioOut::try_open(DAW_SAMPLE_RATE, 2)?;
        if !inner.is_active() {
            return Err("this platform has no audio output backend".into());
        }
        Ok(Self {
            inner,
            started: None,
        })
    }

    /// Queues `frames`, or returns `false` while the device queue is full.
    fn try_write(&mut self, frames: &[[i16; 2]]) -> Result<bool, String> {
        let queued = self.inner.write_pcm16(frames.as_flattened());
        if queued {
            self.started.get_or_insert_with(Instant::now);
        }
        Ok(queued)
    }

    /// The first write already started the device.
    fn start(&mut self) -> Result<(), String> {
        Ok(())
    }

    /// Wall-clock estimate, bounded by what the device queue can still hold.
    fn played_frames(&self) -> u64 {
        let submitted = self.inner.frames_submitted();
        let queue = (Self::QUEUED_WRITES * SONG_CHUNK_FRAMES) as u64;
        let elapsed = self.started.map_or(0.0, |at| at.elapsed().as_secs_f64());
        ((elapsed * f64::from(DAW_SAMPLE_RATE)) as u64)
            .clamp(submitted.saturating_sub(queue), submitted)
    }

    fn driver(&self) -> String {
        "winmm".into()
    }

    /// `StudioAudioOut` does not report underflows.
    fn underflows(&self) -> u64 {
        0
    }

    /// Plays out the queue. Once a full queue of silence has been accepted,
    /// every song chunk ahead of it has left the device.
    fn finish(mut self) -> Result<(String, u64), String> {
        let silence = [[0_i16; 2]; SONG_CHUNK_FRAMES];
        let begun = Instant::now();
        for _ in 0..Self::QUEUED_WRITES {
            while !self.try_write(&silence)? {
                if begun.elapsed() >= SONG_DRAIN_TIMEOUT {
                    return Err("the audio device did not finish playing".into());
                }
                std::thread::sleep(SONG_POLL);
            }
        }
        Ok((self.driver(), self.underflows()))
    }
}

/// What the playback thread plays.
enum SongSource {
    Bounced(Arc<Bounce>),
    Render(Arc<Project>, RenderInserts),
}

#[derive(Default)]
struct SongProgress {
    state: SongState,
    /// The thread is in an uninterruptible offline render, with no device open.
    rendering: bool,
    /// Song frame being played.
    frame: usize,
    /// A render made for this playback, for the workspace to keep.
    bounce: Option<Arc<Bounce>>,
    report: Option<LivePlayReport>,
}

#[derive(Default)]
struct SongShared {
    stop: AtomicBool,
    progress: Mutex<SongProgress>,
}

impl SongShared {
    fn progress(&self) -> MutexGuard<'_, SongProgress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// Handle to one playback thread. Dropping it stops playback.
pub(super) struct SongPlayback {
    shared: Arc<SongShared>,
    worker: Option<JoinHandle<()>>,
}

impl SongPlayback {
    /// Latest report still awaiting collection by the workspace.
    pub(super) fn pending_report(&self) -> Option<LivePlayReport> {
        self.shared.progress().report.clone()
    }

    fn spawn(source: SongSource, start_frame: usize) -> Result<Self, String> {
        let shared = Arc::new(SongShared::default());
        *shared.progress() = SongProgress {
            state: SongState::Starting,
            rendering: matches!(source, SongSource::Render(..)),
            frame: start_frame,
            ..SongProgress::default()
        };
        let thread_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("daw-song".into())
            .spawn(move || {
                let end = play_song_source(&thread_shared, source, start_frame);
                let mut progress = thread_shared.progress();
                progress.state = match end {
                    Ok(state) => state,
                    Err(error) => SongState::Failed(error),
                };
            })
            .map_err(|e| format!("cannot start the playback thread: {e}"))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    fn state(&self) -> SongState {
        // Read the thread status first: a finished thread has stored its state.
        let ended = self.worker.as_ref().is_none_or(JoinHandle::is_finished);
        let state = self.shared.progress().state.clone();
        if ended && state.is_active() {
            return SongState::Failed("the playback thread ended unexpectedly".into());
        }
        state
    }

    /// Returns whether playback was active. The device is closed on return.
    fn stop(&mut self) -> bool {
        let active = self.state().is_active();
        self.shared.stop.store(true, Ordering::Release);
        // A render cannot be interrupted. Leave it to end by itself: it sees the
        // stop request before it could open a device.
        let rendering = {
            let mut progress = self.shared.progress();
            if active && progress.rendering {
                progress.state = SongState::Stopped;
            }
            progress.rendering
        };
        if let Some(worker) = self.worker.take()
            && !rendering
            && worker.join().is_err()
        {
            self.shared.progress().state =
                SongState::Failed("the playback thread ended unexpectedly".into());
        }
        active
    }
}

impl Drop for SongPlayback {
    fn drop(&mut self) {
        self.stop();
    }
}

fn play_song_source(
    shared: &SongShared,
    source: SongSource,
    start_frame: usize,
) -> Result<SongState, String> {
    let bounce = match source {
        SongSource::Bounced(bounce) => bounce,
        SongSource::Render(project, inserts) => {
            let rendered = render_song(&project, inserts);
            drop(project);
            let mut progress = shared.progress();
            // `stop` sets its request before taking this lock, so either it is
            // seen here or `stop` sees `rendering == false` and joins.
            if shared.stop_requested() {
                return Ok(SongState::Stopped);
            }
            progress.rendering = false;
            let bounce = Arc::new(rendered?);
            progress.bounce = Some(Arc::clone(&bounce));
            bounce
        }
    };
    let (_, pcm) = daw::decode_pcm16_wav(&bounce.master).map_err(|e| e.to_string())?;
    drop(bounce);
    let song = pcm
        .get(start_frame..)
        .filter(|song| !song.is_empty())
        .ok_or("the playhead is past the song end")?;
    if shared.stop_requested() {
        return Ok(SongState::Stopped);
    }
    let output =
        SongOutput::open().map_err(|e| format!("no audio output device is available: {e}"))?;
    stream_song(shared, output, song, start_frame)
}

fn stream_song(
    shared: &SongShared,
    mut output: SongOutput,
    song: &[[i16; 2]],
    start_frame: usize,
) -> Result<SongState, String> {
    let report = |blocks, frames, driver, underflows| LivePlayReport {
        blocks,
        frames,
        xruns: underflows,
        driver,
        ring_underflows: underflows,
        clean_continuity: underflows == 0,
    };
    let mut chunks = song.chunks(SONG_CHUNK_FRAMES).peekable();
    let mut blocks = 0;
    let mut last_progress = Instant::now();
    while let Some(&chunk) = chunks.peek() {
        if shared.stop_requested() {
            let played = output.played_frames();
            shared.progress().report =
                Some(report(blocks, played, output.driver(), output.underflows()));
            return Ok(SongState::Stopped);
        }
        if output.try_write(chunk)? {
            chunks.next();
            blocks += 1;
            last_progress = Instant::now();
            continue;
        }
        // The queue is full, so the device has a cushion to start with.
        output.start()?;
        {
            let mut progress = shared.progress();
            progress.state = SongState::Playing;
            progress.frame = start_frame + output.played_frames() as usize;
        }
        if last_progress.elapsed() >= SONG_STALL_TIMEOUT {
            return Err("the audio device stopped accepting audio".into());
        }
        std::thread::sleep(SONG_POLL);
    }
    output.start()?;
    shared.progress().state = SongState::Playing;
    let (driver, underflows) = output.finish()?;
    let mut progress = shared.progress();
    progress.frame = start_frame + song.len();
    progress.report = Some(report(blocks, song.len() as u64, driver, underflows));
    Ok(SongState::Finished)
}
