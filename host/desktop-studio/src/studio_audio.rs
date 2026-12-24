//! Layer-3 Studio audio playback wrapper.
//!
//! Preserves `live_link::WinmmAudioOut` unchanged on Windows (and non-Linux fallback targets)
//! while using `audio_device::backend::Playback` (SDL3 audio backend) on Linux.

/// Progress at the nearest observable output stage. Neither backend reports
/// a physical speaker timestamp or a hardware underrun counter.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackPosition {
    /// No output clock is available (for example, offline processing).
    #[default]
    Unavailable,
    /// Frames the device callback has actually copied to SDL.
    Callback(u64),
    /// Frames estimated from elapsed time and the occupied WinMM queue.
    Estimated(u64),
}

impl PlaybackPosition {
    #[must_use]
    pub fn frames(self) -> Option<u64> {
        match self {
            Self::Unavailable => None,
            Self::Callback(n) | Self::Estimated(n) => Some(n),
        }
    }
}

/// Application submissions and output progress for one playback stream.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackCounters {
    pub submitted_frames: u64,
    pub position: PlaybackPosition,
    /// Short reads at the SDL playback ring, if the backend observes them.
    pub ring_underflows: Option<u64>,
}

#[cfg(target_os = "linux")]
impl PlaybackCounters {
    pub(crate) fn from_sdl(stream: &audio_device::backend::Playback) -> Self {
        Self {
            submitted_frames: stream.frames_submitted(),
            position: PlaybackPosition::Callback(stream.frames_written()),
            ring_underflows: Some(stream.underflows()),
        }
    }

    pub(crate) fn from_evidence(ev: &audio_device::evidence::PlaybackEvidence) -> Self {
        Self {
            submitted_frames: ev.frames_submitted,
            position: PlaybackPosition::Callback(ev.frames_written),
            ring_underflows: Some(ev.ring_underflows),
        }
    }
}

// WinmmAudioOut owns four slots. Successful submissions displace older
// writes. Keep their actual sizes so partial blocks bound the estimate too.
#[cfg(any(not(target_os = "linux"), test))]
pub(crate) const WINMM_SLOTS: usize = 4;

#[cfg(any(not(target_os = "linux"), test))]
#[derive(Default)]
struct QueueClock {
    origin: Option<std::time::Instant>,
    base: u64,
    recent: [u64; WINMM_SLOTS],
}

#[cfg(any(not(target_os = "linux"), test))]
impl QueueClock {
    fn accepted(&mut self, now: std::time::Instant, rate: u32, before: u64, frames: u64) {
        if frames == 0 {
            return;
        }
        if self.estimate(now, rate, before) == before {
            // Time spent idle cannot be charged to a later submission.
            self.origin = Some(now);
            self.base = before;
        }
        self.recent.rotate_right(1);
        self.recent[0] = frames;
    }

    fn estimate(&self, now: std::time::Instant, rate: u32, submitted: u64) -> u64 {
        let elapsed = self
            .origin
            .map_or(0.0, |at| now.duration_since(at).as_secs_f64());
        let queued = self.recent.iter().sum();
        self.base
            .saturating_add((elapsed * f64::from(rate)) as u64)
            .clamp(submitted.saturating_sub(queued), submitted)
    }

    fn counters(&self, now: std::time::Instant, rate: u32, submitted: u64) -> PlaybackCounters {
        PlaybackCounters {
            submitted_frames: submitted,
            position: match self.origin {
                Some(_) => PlaybackPosition::Estimated(self.estimate(now, rate, submitted)),
                None => PlaybackPosition::Unavailable,
            },
            ring_underflows: None,
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use audio_device::backend::Playback;
    use audio_device::config::AudioDeviceConfig;
    use audio_device::evidence::PlaybackEvidence;
    use std::time::Duration;

    fn validate_stream_spec(sample_rate: u32, channels: u16) -> Result<(), String> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(format!(
                "invalid PCM sample_rate {sample_rate}: expected 8000..=192000"
            ));
        }
        if !(1..=2).contains(&channels) {
            return Err(format!(
                "invalid PCM channel count {channels}: expected 1 or 2"
            ));
        }
        Ok(())
    }

    fn playback_config(
        sample_rate: u32,
        channels: u16,
        ring_capacity_frames: usize,
    ) -> AudioDeviceConfig {
        AudioDeviceConfig {
            round_trip_limit_ns: 10_000_000,
            soak_seconds: 3600,
            allowed_dropouts: 0,
            warmup_seconds: 5,
            test_timeout_seconds: 120,
            latency_timeout_seconds: 120,
            soak_timeout_seconds: 3720,
            shutdown_grace_ms: 250,
            sample_rate,
            channels,
            sample_format: "f32".to_string(),
            buffer_frames: 64,
            ring_capacity_frames: ring_capacity_frames.max(4096),
            probe_seed: 20_261_121,
            probe_level: 0.25,
            min_probes: 16,
            drift_ppm_max: 150,
            corr_min_ratio: 0.85,
            telemetry_capacity: 4096,
            capture_max_bytes: 67_108_864,
            cpu_ceiling_pct: 80,
            fixture_dir: "tests/fixtures".to_string(),
            backend: "wasapi-exclusive".to_string(),
            input_endpoint: "unassigned-loopback-in".to_string(),
            output_endpoint: "unassigned-loopback-out".to_string(),
        }
    }

    /// Default Linux SDL3 ring capacity in frames.
    ///
    /// Sized to hold the largest single Studio audio submission without spurious overflow:
    /// - Habit PIE `due()` accepts up to 250 ms before suspending (15 ticks x 735 = 11,025 frames at 44.1 kHz).
    /// - Studio PIE chimes and 40 BPM sequencer steps emit up to ~8,270 frames at 22.05 kHz.
    ///
    /// Matches Windows `WinmmAudioOut`'s dynamically sized PCM16 slot behavior while remaining
    /// bounded (128 KiB for stereo f32, well within `PLAYBACK_RING_MAX_BYTES`).
    const DEFAULT_STUDIO_RING_FRAMES: usize = 16_384;

    pub struct StudioAudioOut {
        inner: Playback,
        sample_rate: u32,
        channels: u16,
        frames_submitted: u64,
        non_zero_samples_submitted: u64,
    }

    impl StudioAudioOut {
        pub fn try_open(sample_rate: u32, channels: u16) -> Result<Self, String> {
            Self::try_open_with_ring_frames(sample_rate, channels, DEFAULT_STUDIO_RING_FRAMES)
        }

        pub fn try_open_with_ring_frames(
            sample_rate: u32,
            channels: u16,
            ring_capacity_frames: usize,
        ) -> Result<Self, String> {
            validate_stream_spec(sample_rate, channels)?;
            let cfg = playback_config(sample_rate, channels, ring_capacity_frames);
            let inner = Playback::open(&cfg)?;
            Ok(Self {
                inner,
                sample_rate,
                channels,
                frames_submitted: 0,
                non_zero_samples_submitted: 0,
            })
        }

        pub fn write_pcm16(&mut self, samples: &[i16]) -> bool {
            if samples.is_empty() {
                return true;
            }
            if self.inner.write_pcm16(samples) {
                let ch = usize::from(self.channels).max(1);
                self.frames_submitted += (samples.len() / ch) as u64;
                self.non_zero_samples_submitted +=
                    samples.iter().filter(|&&s| s != 0).count() as u64;
                true
            } else {
                false
            }
        }

        pub fn flush_finished(&mut self) {}

        pub fn sample_rate(&self) -> u32 {
            self.sample_rate
        }

        pub fn channels(&self) -> u16 {
            self.channels
        }

        pub fn frames_submitted(&self) -> u64 {
            self.frames_submitted
        }

        #[must_use]
        pub fn playback_counters(&self) -> super::PlaybackCounters {
            super::PlaybackCounters::from_sdl(&self.inner)
        }

        pub fn non_zero_samples_submitted(&self) -> u64 {
            self.non_zero_samples_submitted
        }

        pub fn is_active(&self) -> bool {
            !self.inner.is_device_lost()
        }

        pub fn finish(self, timeout: Duration) -> Result<PlaybackEvidence, String> {
            self.inner.finish(timeout)
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use live_link::WinmmAudioOut;
    use std::time::Instant;

    pub struct StudioAudioOut {
        inner: WinmmAudioOut,
        non_zero_samples_submitted: u64,
        clock: super::QueueClock,
    }

    impl StudioAudioOut {
        pub fn try_open(sample_rate: u32, channels: u16) -> Result<Self, String> {
            let inner = WinmmAudioOut::try_open(sample_rate, channels)?;
            Ok(Self {
                inner,
                non_zero_samples_submitted: 0,
                clock: super::QueueClock::default(),
            })
        }

        pub fn try_open_with_ring_frames(
            sample_rate: u32,
            channels: u16,
            _ring_capacity_frames: usize,
        ) -> Result<Self, String> {
            Self::try_open(sample_rate, channels)
        }

        pub fn write_pcm16(&mut self, samples: &[i16]) -> bool {
            let before = self.inner.frames_submitted();
            let ok = self.inner.write_pcm16(samples);
            if ok {
                self.clock.accepted(
                    Instant::now(),
                    self.inner.sample_rate(),
                    before,
                    self.inner.frames_submitted().saturating_sub(before),
                );
                self.non_zero_samples_submitted +=
                    samples.iter().filter(|&&s| s != 0).count() as u64;
            }
            ok
        }

        pub fn flush_finished(&mut self) {
            self.inner.flush_finished();
        }

        pub fn sample_rate(&self) -> u32 {
            self.inner.sample_rate()
        }

        pub fn channels(&self) -> u16 {
            self.inner.channels()
        }

        pub fn frames_submitted(&self) -> u64 {
            self.inner.frames_submitted()
        }

        #[must_use]
        pub fn playback_counters(&self) -> super::PlaybackCounters {
            self.clock
                .counters(Instant::now(), self.sample_rate(), self.frames_submitted())
        }

        pub fn non_zero_samples_submitted(&self) -> u64 {
            self.non_zero_samples_submitted
        }

        pub fn is_active(&self) -> bool {
            self.inner.is_active()
        }
    }
}

pub use imp::StudioAudioOut;

#[cfg(test)]
mod tests {
    use super::{PlaybackPosition, QueueClock, StudioAudioOut};

    #[test]
    fn winmm_estimate_stays_inside_the_real_queue_and_excludes_idle_time() {
        use std::time::{Duration, Instant};
        let mut clock = QueueClock::default();
        let now = Instant::now();
        let rate = 48_000;
        assert_eq!(
            clock.counters(now, rate, 0).position,
            PlaybackPosition::Unavailable
        );
        let mut submitted = 0;
        for frames in [950, 60, 90, 10, 70] {
            clock.accepted(now, rate, submitted, frames);
            submitted += frames;
        }
        let progress = clock.counters(now, rate, submitted);
        assert_eq!(progress.position, PlaybackPosition::Estimated(950));
        assert_eq!(progress.ring_underflows, None);
        let later = now + Duration::from_secs(1);
        assert_eq!(clock.estimate(later, rate, submitted), submitted);
        clock.accepted(later, rate, submitted, 120);
        assert_eq!(clock.estimate(later, rate, submitted + 120), submitted);
        assert_eq!(
            clock.estimate(later + Duration::from_millis(1), rate, submitted + 120),
            submitted + 48
        );
    }

    #[test]
    fn rejects_invalid_sample_rate_and_channels() {
        let err_low = StudioAudioOut::try_open(4_000, 1).err().unwrap_or_default();
        assert!(err_low.contains("sample_rate"), "got: {err_low}");

        let err_high = StudioAudioOut::try_open(384_000, 2)
            .err()
            .unwrap_or_default();
        assert!(err_high.contains("sample_rate"), "got: {err_high}");

        let err_ch0 = StudioAudioOut::try_open(44_100, 0)
            .err()
            .unwrap_or_default();
        assert!(err_ch0.contains("channel"), "got: {err_ch0}");

        let err_ch6 = StudioAudioOut::try_open(44_100, 6)
            .err()
            .unwrap_or_default();
        assert!(err_ch6.contains("channel"), "got: {err_ch6}");
    }
}
