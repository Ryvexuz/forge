//! Window-owned Media transport. Keep clock arithmetic in source samples:
//! a late render can miss pictures but must never move the cut or skip audio.
use super::{DesktopStudioApp, LiveMedia, MediaWorkspaceConfig};
use crate::studio_audio::{PlaybackCounters, StudioAudioOut};
use nle::audio_mix::AudioMixer;
use std::{
    sync::{Arc, Weak},
    time::Duration,
};

/// Snapshot at the start of a preview frame. The output counters describe
/// callback delivery (or WinMM queue progress), never a speaker timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaPlaybackReport {
    pub sample_rate: u32,
    /// Current zero-based sample in the loop.
    pub sample: u64,
    /// Total advance since play, seek or a change to the source mix.
    pub advanced: u64,
    /// How far the window clock has advanced over the same interval.
    pub elapsed_samples: u64,
    pub output: PlaybackCounters,
}

/// Keep one player with the window. The output is opened only for a playing
/// timeline with actual audio. A failed device leaves picture playback usable.
#[derive(Default)]
pub struct MediaPlayback {
    enable_output: bool,
    run: Option<Run>,
}

struct Run {
    origin: Duration,
    first: u64,
    length: u64,
    rate: u32,
    last_sec: f32,
    epoch: Option<Weak<()>>,
    output: Option<Output>,
    report: MediaPlaybackReport,
    fallback: Option<(Duration, u64)>,
    problem: Option<String>,
}

struct Output {
    device: StudioAudioOut,
    mix: AudioMixer,
}

fn sample_at(sec: f32, rate: u32) -> u64 {
    (f64::from(sec) * f64::from(rate)).round() as u64
}

fn elapsed_samples(interval: Duration, rate: u32) -> u64 {
    let whole = interval.as_nanos() * u128::from(rate) / 1_000_000_000;
    u64::try_from(whole).unwrap_or(u64::MAX)
}

fn loop_position(first: u64, advanced: u64, length: u64) -> u64 {
    ((u128::from(first) + u128::from(advanced)) % u128::from(length)) as u64
}

impl MediaPlayback {
    /// Clocked picture playback without opening an output device.
    pub fn silent() -> Self {
        Self::default()
    }

    /// Attempt normal Studio playback. No input endpoint is accessed.
    pub fn with_output() -> Self {
        Self {
            enable_output: true,
            run: None,
        }
    }

    pub fn report(&self) -> Option<MediaPlaybackReport> {
        self.run.as_ref().map(|run| run.report)
    }

    pub fn output_error(&self) -> Option<&str> {
        self.run.as_ref()?.problem.as_deref()
    }

    /// Cancel queued samples, including on a window or project transition.
    pub fn stop(&mut self) {
        self.run = None;
    }

    pub(crate) fn advance(&mut self, app: &mut DesktopStudioApp, now: Duration) {
        if !app.media_studio_active()
            || app.showing_cut()
            || !app.workspace.interactive.media.playing
        {
            self.stop();
            return;
        }
        if app.media_workspace.is_some()
            && let Err(reason) = app.refresh_media_workspace()
        {
            self.stop();
            app.mode_status = format!("Media playback unavailable: {reason}");
            return;
        }
        let live = app.media_workspace.as_deref();
        let media = &mut app.workspace.interactive.media;
        let sec = media.playhead_sec;
        let rate = live.map_or(MediaWorkspaceConfig::LIVE.sample_rate, |l| {
            l.ws.config.sample_rate
        });
        // A workspace loops its playable range. Don't wait on its last frame
        // for unused space at the right of the editor ruler.
        let ruler = sample_at(media.timeline_len_sec, rate).max(1);
        let length = live.map_or(ruler, |l| l.ws.edit.total_duration_ticks().clamp(1, ruler));
        let restart = self.run.as_ref().is_none_or(|run| {
            sec != run.last_sec
                || now < run.origin
                || length != run.length
                || rate != run.rate
                || match (&run.epoch, live) {
                    (Some(old), Some(l)) => !old.ptr_eq(&Arc::downgrade(&l.mix_epoch)),
                    (None, None) => false,
                    _ => true,
                }
        });
        if restart {
            self.stop();
            let first = live
                .and_then(|l| l.at_sample)
                .filter(|(at, _)| *at == sec)
                .map_or_else(|| sample_at(sec, rate), |(_, sample)| sample)
                % length;
            let mut run = Run {
                origin: now,
                first,
                length,
                rate,
                last_sec: sec,
                epoch: live.map(|l| Arc::downgrade(&l.mix_epoch)),
                output: None,
                report: MediaPlaybackReport {
                    sample_rate: rate,
                    sample: first,
                    advanced: 0,
                    elapsed_samples: 0,
                    output: PlaybackCounters::default(),
                },
                fallback: None,
                problem: None,
            };
            if self.enable_output
                && let Some(l) = live
            {
                match Output::open(l) {
                    Ok(out) => run.output = out,
                    Err(error) => run.problem = Some(error),
                }
            }
            self.run = Some(run);
        }
        let run = self.run.as_mut().expect("started");
        let had_problem = !restart && run.problem.is_some();
        run.update(now);
        if !had_problem && let Some(msg) = &run.problem {
            app.mode_status = format!("Media playing without audio: {msg}");
        }
        run.last_sec = (run.report.sample as f64 / f64::from(rate)) as f32;
        media.playhead_sec = run.last_sec;
        if let Some(live) = &mut app.media_workspace {
            live.at_sample = Some((run.last_sec, run.report.sample));
        }
        app.sync_timeline_playhead_from_media();
    }
}

impl Run {
    fn update(&mut self, now: Duration) {
        let elapsed = elapsed_samples(now.saturating_sub(self.origin), self.rate);
        self.report.elapsed_samples = elapsed;
        if let Some(out) = &mut self.output {
            match out.fill(self.first, self.length) {
                Ok(counters) => self.report.output = counters,
                Err(error) => {
                    // Continue from the final observable sample. Switching
                    // clocks must not jump over an earlier output stall.
                    self.fallback = Some((now, self.report.advanced));
                    self.output = None;
                    self.report.output = PlaybackCounters::default();
                    self.problem = Some(error);
                }
            }
        }
        let advanced = self.report.output.position.frames().unwrap_or_else(|| {
            self.fallback.map_or(elapsed, |(at, start)| {
                start.saturating_add(elapsed_samples(now.saturating_sub(at), self.rate))
            })
        });
        self.report.advanced = advanced;
        self.report.sample = loop_position(self.first, advanced, self.length);
    }
}

impl Output {
    // Match the Studio song transport's chunk and ring sizes. Fill only
    // available whole chunks. Never synthesize a render's worth of silence
    // to catch up, or consume an unaccepted chunk from the source.
    const CHUNK: usize = 2048;
    const RING: usize = 4 * Self::CHUNK;

    fn open(live: &LiveMedia) -> Result<Option<Self>, String> {
        let mix = live.ws.mixer()?;
        if mix.clips().is_empty() {
            return Ok(None);
        }
        let device = StudioAudioOut::try_open_with_ring_frames(mix.sample_rate(), 2, Self::RING)?;
        Ok(Some(Self { device, mix }))
    }

    fn fill(&mut self, first: u64, length: u64) -> Result<PlaybackCounters, String> {
        if !self.device.is_active() {
            return Err("audio device disconnected".into());
        }
        let snapshot = self.device.playback_counters();
        let played = snapshot.position.frames().ok_or("no audio output clock")?;
        let mut queued = snapshot.submitted_frames.saturating_sub(played);
        while queued + Self::CHUNK as u64 <= Self::RING as u64 {
            let start = loop_position(first, self.device.frames_submitted(), length);
            let mut pcm = Vec::with_capacity(Self::CHUNK);
            let mut cursor = start;
            while pcm.len() < Self::CHUNK {
                let n = (length - cursor).min((Self::CHUNK - pcm.len()) as u64);
                let (part, stats) = self.mix.mix_pcm16(cursor, n as usize);
                if stats.non_finite > 0 {
                    return Err("audio mix produced non-finite samples".into());
                }
                pcm.extend(part);
                cursor = 0;
            }
            if !self.device.write_pcm16(pcm.as_flattened()) {
                // An estimated WinMM queue may still have four busy slots.
                if queued != 0 && self.device.is_active() {
                    break;
                }
                return Err("audio device refused playback".into());
            }
            queued += Self::CHUNK as u64;
        }
        Ok(self.device.playback_counters())
    }
}
