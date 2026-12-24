//! Playback, transport position and capture overdub on the selected audio backend.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::studio_audio::{PlaybackCounters, PlaybackPosition};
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
    /// Valid song frames, excluding final block padding. On WinMM this is
    /// estimated while playing. The null sink counts processed frames.
    pub frames: u64,
    /// Legacy numeric counters remain zero if the backend has no xrun
    /// observation. See [`DawWorkspace::playback_clock`] for availability.
    pub xruns: u64,
    pub driver: String,
    pub ring_underflows: u64,
    /// True only for an observed, completed, clean application transport.
    /// No backend measures physical speaker continuity.
    pub clean_continuity: bool,
}

/// Playback progress independent of the edit cursor, which returns to its
/// cue on stop. Position and loop count use the output observation (callback
/// or estimate), never the number of blocks queued ahead of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaybackClock {
    pub output: PlaybackCounters,
    /// Absolute song position after the observed frames, if available.
    pub position: Option<Time>,
    /// Half-open song range being repeated.
    pub loop_range: Option<std::ops::Range<Time>>,
    pub completed_loops: u64,
}

impl PlaybackClock {
    pub(super) fn position_label(&self) -> String {
        let Some(at) = self.position else {
            return "position unavailable".into();
        };
        let source = match self.output.position {
            PlaybackPosition::Callback(_) => "callback",
            PlaybackPosition::Estimated(_) => "estimated",
            PlaybackPosition::Unavailable => return "position unavailable".into(),
        };
        let seconds = at.0 as f64 / timeline::time::TICKS_PER_SECOND as f64;
        format!("{source} {seconds:.2} s")
    }
}

/// Whole-frame range of one run. A seek can start partway through a loop.
#[derive(Clone, Copy)]
struct SongRange {
    first: usize,
    end: usize,
    repeat_from: Option<usize>,
}

fn frame_at(at: Time) -> Result<usize, String> {
    at.to_samples(i64::from(DAW_SAMPLE_RATE))
        .ok()
        .filter(|&frame| samples_to_time(frame) == Ok(at))
        .and_then(|frame| usize::try_from(frame).ok())
        .ok_or_else(|| "invalid playhead position".to_owned())
}

impl SongRange {
    fn clock(self, output: PlaybackCounters) -> PlaybackClock {
        let mut clock = PlaybackClock {
            output,
            ..PlaybackClock::default()
        };
        if let Some(start) = self.repeat_from {
            clock.loop_range = Some(
                samples_to_time(start as i64).expect("validated loop start")
                    ..samples_to_time(self.end as i64).expect("validated loop end"),
            );
        }
        if let Some(frames) = output.position.frames() {
            let first_pass = (self.end - self.first) as u64;
            let position = if frames < first_pass {
                self.first + frames as usize
            } else if let Some(start) = self.repeat_from {
                let length = (self.end - start) as u64;
                let repeated = frames - first_pass;
                clock.completed_loops = 1 + repeated / length;
                start + (repeated % length) as usize
            } else {
                self.end
            };
            clock.position = samples_to_time(position as i64).ok();
        }
        clock
    }

    /// Pack short loops into whole output chunks, including wraps inside a
    /// chunk. Queueing never advances the observed song position.
    fn fill(self, pcm: &[[i16; 2]], next: &mut usize, dst: &mut [[i16; 2]]) -> usize {
        let mut filled = 0;
        while filled < dst.len() {
            if *next == self.end {
                let Some(start) = self.repeat_from else { break };
                *next = start;
            }
            let n = (self.end - *next).min(dst.len() - filled);
            dst[filled..filled + n].copy_from_slice(&pcm[*next..*next + n]);
            filled += n;
            *next += n;
        }
        filled
    }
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

    /// Current output observation or the final one from the most recent
    /// playback, available even before Studio polls a completed thread.
    #[must_use]
    pub fn playback_clock(&self) -> PlaybackClock {
        self.playback
            .as_ref()
            .and_then(|p| p.shared.progress().clock.clone())
            .unwrap_or_else(|| self.last_playback_clock.clone())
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

    /// Moves the transport playhead to `at`. A playing song continues from
    /// there, keeping its loop when the new cue is inside that range.
    pub fn seek(&mut self, at: Time) -> Result<(), String> {
        let block = self.transport_block_frames;
        self.ensure_transport(block)?.seek(at)?;
        if let Some(playback) = &self.playback
            && playback.state().is_active()
        {
            let first = frame_at(at)?;
            let range = playback.range;
            if range
                .repeat_from
                .is_some_and(|start| (start..range.end).contains(&first))
            {
                self.start_song(SongRange { first, ..range })?;
            } else {
                self.play_song()?;
            }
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
        let at = self.transport.as_ref().map_or(Time(0), Transport::position);
        let end = frame_at(self.project.duration())?;
        let first = frame_at(at)?;
        self.start_song(SongRange {
            first: if first >= end { 0 } else { first },
            end,
            repeat_from: None,
        })
    }

    /// Play the half-open interval `start..end` repeatedly until stopped.
    /// Both boundaries must be whole sample positions inside the song.
    /// An invalid range leaves any current playback and edit cue alone.
    pub fn play_song_looped(&mut self, start: Time, end: Time) -> Result<(), String> {
        let first = frame_at(start)?;
        let end = frame_at(end)?;
        if first >= end || end > frame_at(self.project.duration())? {
            return Err("loop must be a nonempty range within the song".into());
        }
        self.start_song(SongRange {
            first,
            end,
            repeat_from: Some(first),
        })
    }

    fn start_song(&mut self, range: SongRange) -> Result<(), String> {
        self.stop_song();
        self.poll_bounce();
        if self.project.strips().next().is_none() {
            return Err("nothing to play: add an audio take or MIDI clip first".into());
        }
        let source = match &self.last_bounce {
            Some(bounce) => SongSource::Bounced(Arc::clone(bounce)),
            None => SongSource::Render(Arc::clone(&self.project), self.capture_inserts()?),
        };
        self.playback = Some(SongPlayback::spawn(source, range)?);
        self.last_live_report = None;
        self.last_playback_clock = PlaybackClock::default();
        Ok(())
    }

    /// Stops song playback and releases the audio device. Returns whether the
    /// song was playing. The edit playhead returns to its cue. The output
    /// position remains available via [`Self::playback_clock`].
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
        if !progress.state.is_active()
            && let Some(clock) = progress.clock.take()
        {
            self.last_playback_clock = clock;
        }
    }

    /// Current playhead position: live while the song plays, otherwise the
    /// transport position (zero before first bounce/seek).
    #[must_use]
    pub fn playhead_position(&self) -> Time {
        if let Some(playback) = &self.playback {
            let progress = playback.shared.progress();
            if progress.state == SongState::Playing
                && let Some(at) = progress.clock.as_ref().and_then(|clock| clock.position)
            {
                return at;
            }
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
            clean_continuity: false,
        };
        self.last_playback_clock = PlaybackClock {
            output: PlaybackCounters {
                submitted_frames: sink.frames_written(),
                ..PlaybackCounters::default()
            },
            ..PlaybackClock::default()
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
        self.last_live_report = None;
        self.last_playback_clock = PlaybackClock::default();
        let transport = self.ensure_transport(block_frames)?;
        let mut sink = DeviceSink::open_default(DAW_SAMPLE_RATE, 2, block_frames)
            .map_err(|e| e.to_string())?;
        let report = transport.play(&mut sink, frames)?;
        let ev = sink.finish().map_err(|e| e.to_string())?;
        self.last_playback_clock = PlaybackClock {
            output: PlaybackCounters::from_evidence(&ev),
            position: Some(transport.position()),
            ..PlaybackClock::default()
        };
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

        self.project().validate_record(take_name, at, frames)?;
        if block_frames == 0 {
            return Err("block_frames must be > 0".into());
        }
        self.stop_song();
        self.last_live_report = None;
        self.last_playback_clock = PlaybackClock::default();
        // Opened first, so a missing input is reported before anything plays.
        let mut capture = daw_io::open_input()?;
        // Validate the device ring before allocating the transport block.
        let mut sink = DeviceSink::open_default(DAW_SAMPLE_RATE, 2, block_frames)
            .map_err(|e| e.to_string())?;
        let transport = self.ensure_transport(block_frames)?;
        transport.seek(at)?;
        let (report, pcm) = transport.record(&mut sink, &mut capture, frames, timeout)?;
        let end = transport.position();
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
        self.last_playback_clock = PlaybackClock {
            output: PlaybackCounters::from_evidence(&play_ev),
            position: Some(end),
            ..PlaybackClock::default()
        };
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

struct OutputEnd {
    output: PlaybackCounters,
    driver: String,
    stopped: bool,
    clean_continuity: bool,
}

/// Default output for song playback. Opened, fed and dropped on one thread.
#[cfg(target_os = "linux")]
struct SongOutput {
    inner: audio_device::backend::Playback,
    scratch: Vec<f32>,
    started: bool,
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
            started: false,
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
        self.inner.start()?;
        self.started = true;
        Ok(())
    }

    fn counters(&self) -> PlaybackCounters {
        PlaybackCounters::from_sdl(&self.inner)
    }

    fn finish(self, shared: &SongShared, range: SongRange) -> Result<OutputEnd, String> {
        if !self.started {
            // Stopped during prefill. No callback has received this queue.
            return Ok(OutputEnd {
                output: PlaybackCounters {
                    submitted_frames: self.inner.frames_submitted(),
                    ..PlaybackCounters::default()
                },
                driver: "sdl3".into(),
                stopped: true,
                clean_continuity: false,
            });
        }
        let mut stopped = false;
        let ev = self.inner.finish_while(SONG_DRAIN_TIMEOUT, |stream| {
            shared.observe(range, PlaybackCounters::from_sdl(stream));
            stopped = shared.stop_requested();
            !stopped
        })?;
        Ok(OutputEnd {
            output: PlaybackCounters::from_evidence(&ev),
            clean_continuity: !stopped && ev.transport_continuity().is_clean(),
            driver: ev.driver,
            stopped,
        })
    }
}

/// Default output for song playback. Opened, fed and dropped on one thread.
#[cfg(not(target_os = "linux"))]
struct SongOutput {
    inner: crate::studio_audio::StudioAudioOut,
}

#[cfg(not(target_os = "linux"))]
impl SongOutput {
    fn open() -> Result<Self, String> {
        let inner = crate::studio_audio::StudioAudioOut::try_open(DAW_SAMPLE_RATE, 2)?;
        if !inner.is_active() {
            return Err("this platform has no audio output backend".into());
        }
        Ok(Self { inner })
    }

    /// Queues `frames`, or returns `false` while the device queue is full.
    fn try_write(&mut self, frames: &[[i16; 2]]) -> Result<bool, String> {
        Ok(self.inner.write_pcm16(frames.as_flattened()))
    }

    /// The first write already started the device.
    fn start(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn counters(&self) -> PlaybackCounters {
        self.inner.playback_counters()
    }

    /// Plays out the queue. Once a full queue of silence has been accepted,
    /// every song chunk ahead of it has left the device.
    fn finish(mut self, shared: &SongShared, range: SongRange) -> Result<OutputEnd, String> {
        use crate::studio_audio::WINMM_SLOTS;
        let submitted = self.inner.frames_submitted();
        let silence = [[0_i16; 2]; SONG_CHUNK_FRAMES];
        let begun = Instant::now();
        let mut queued = 0;
        loop {
            let mut output = self.counters();
            output.submitted_frames = submitted;
            if let PlaybackPosition::Estimated(frame) = output.position {
                output.position = PlaybackPosition::Estimated(frame.min(submitted));
            }
            shared.observe(range, output);
            let stopped = shared.stop_requested();
            if queued == WINMM_SLOTS || stopped {
                return Ok(OutputEnd {
                    output,
                    driver: "winmm".into(),
                    stopped,
                    clean_continuity: false,
                });
            }
            if self.try_write(&silence)? {
                queued += 1;
            } else {
                if begun.elapsed() >= SONG_DRAIN_TIMEOUT {
                    return Err("the audio device did not finish playing".into());
                }
                std::thread::sleep(SONG_POLL);
            }
        }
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
    /// The latest callback or host estimate, retained through stop and failure.
    clock: Option<PlaybackClock>,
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

    fn observe(&self, range: SongRange, output: PlaybackCounters) {
        let mut progress = self.progress();
        progress.state = SongState::Playing;
        progress.clock = Some(range.clock(output));
    }
}

/// Handle to one playback thread. Dropping it stops playback.
pub(super) struct SongPlayback {
    shared: Arc<SongShared>,
    range: SongRange,
    worker: Option<JoinHandle<()>>,
}

impl SongPlayback {
    /// Latest report still awaiting collection by the workspace.
    pub(super) fn pending_report(&self) -> Option<LivePlayReport> {
        self.shared.progress().report.clone()
    }

    fn spawn(source: SongSource, range: SongRange) -> Result<Self, String> {
        let shared = Arc::new(SongShared::default());
        *shared.progress() = SongProgress {
            state: SongState::Starting,
            rendering: matches!(source, SongSource::Render(..)),
            clock: Some(range.clock(PlaybackCounters::default())),
            ..SongProgress::default()
        };
        let thread_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("daw-song".into())
            .spawn(move || {
                let end = play_song_source(&thread_shared, source, range);
                let mut progress = thread_shared.progress();
                progress.state = match end {
                    Ok(state) => state,
                    Err(error) => SongState::Failed(error),
                };
            })
            .map_err(|e| format!("cannot start the playback thread: {e}"))?;
        Ok(Self {
            shared,
            range,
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
    range: SongRange,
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
    if range.first >= range.end || range.end > pcm.len() {
        return Err("playback range exceeds the rendered song".into());
    }
    if shared.stop_requested() {
        return Ok(SongState::Stopped);
    }
    let output =
        SongOutput::open().map_err(|e| format!("no audio output device is available: {e}"))?;
    stream_song(shared, output, &pcm, range)
}

fn stream_song(
    shared: &SongShared,
    mut output: SongOutput,
    song: &[[i16; 2]],
    range: SongRange,
) -> Result<SongState, String> {
    let mut blocks = 0;
    let mut next = range.first;
    let mut chunk = [[0_i16; 2]; SONG_CHUNK_FRAMES];
    let mut last_progress = Instant::now();
    'feed: loop {
        let count = range.fill(song, &mut next, &mut chunk);
        if count == 0 {
            break;
        }
        loop {
            if shared.stop_requested() {
                break 'feed;
            }
            if output.try_write(&chunk[..count])? {
                blocks += 1;
                last_progress = Instant::now();
                break;
            }
            // The queue is full, so the device has a cushion to start with.
            output.start()?;
            shared.observe(range, output.counters());
            if last_progress.elapsed() >= SONG_STALL_TIMEOUT {
                return Err("the audio device stopped accepting audio".into());
            }
            std::thread::sleep(SONG_POLL);
        }
    }
    if !shared.stop_requested() {
        output.start()?;
    }
    let end = output.finish(shared, range)?;
    let mut progress = shared.progress();
    progress.clock = Some(range.clock(end.output));
    let underflows = end.output.ring_underflows.unwrap_or_default();
    progress.report = Some(LivePlayReport {
        blocks,
        frames: end.output.position.frames().unwrap_or_default(),
        xruns: underflows,
        driver: end.driver,
        ring_underflows: underflows,
        clean_continuity: end.clean_continuity,
    });
    Ok(if end.stopped {
        SongState::Stopped
    } else {
        SongState::Finished
    })
}
