//! Layer-3 Studio audio playback wrapper.
//!
//! Preserves `live_link::WinmmAudioOut` unchanged on Windows (and non-Linux fallback targets)
//! while using `audio_device::backend::Playback` (SDL3 audio backend) on Linux.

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

        pub fn non_zero_samples_submitted(&self) -> u64 {
            self.non_zero_samples_submitted
        }

        pub fn is_active(&self) -> bool {
            true
        }

        pub fn finish(self, timeout: Duration) -> Result<PlaybackEvidence, String> {
            self.inner.finish(timeout)
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use live_link::WinmmAudioOut;

    pub struct StudioAudioOut {
        inner: WinmmAudioOut,
        non_zero_samples_submitted: u64,
    }

    impl StudioAudioOut {
        pub fn try_open(sample_rate: u32, channels: u16) -> Result<Self, String> {
            let inner = WinmmAudioOut::try_open(sample_rate, channels)?;
            Ok(Self {
                inner,
                non_zero_samples_submitted: 0,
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
            let ok = self.inner.write_pcm16(samples);
            if ok {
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
    use super::StudioAudioOut;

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
