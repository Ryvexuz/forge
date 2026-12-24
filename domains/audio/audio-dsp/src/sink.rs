use crate::block::Block;
use crate::processor::DspError;
use std::time::Duration;

/// Audio output sink receiving finished master blocks.
pub trait Sink {
    fn write_block(&mut self, block: &Block) -> Result<(), DspError>;
    /// Submit the last block of a finite segment. Unbuffered sinks handle it
    /// just like any other block. Buffered sinks must release a short prefill.
    fn write_final_block(&mut self, block: &Block) -> Result<(), DspError> {
        self.write_block(block)
    }
    fn xruns(&self) -> u64;
}

/// Offline null sink tracking block/frame counts, xruns, and block render timings.
#[derive(Debug, Clone)]
pub struct NullSink {
    blocks_written: u64,
    frames_written: u64,
    xruns: u64,
    block_durations_ns: Vec<u64>,
    block_duration_ns: f64,
}

impl NullSink {
    pub fn new(sample_rate: u32, block_frames: usize) -> Result<Self, DspError> {
        Self::with_capacity(sample_rate, block_frames, 0)
    }

    pub fn with_capacity(
        sample_rate: u32,
        block_frames: usize,
        expected_blocks: usize,
    ) -> Result<Self, DspError> {
        if sample_rate == 0 || block_frames == 0 {
            return Err(DspError::InvalidConfig(
                "NullSink sample_rate and block_frames must be > 0".into(),
            ));
        }
        let block_duration_ns = (block_frames as f64 / sample_rate as f64) * 1_000_000_000.0;
        Ok(Self {
            blocks_written: 0,
            frames_written: 0,
            xruns: 0,
            block_durations_ns: Vec::with_capacity(expected_blocks),
            block_duration_ns,
        })
    }

    /// Records the measured wall-clock time spent rendering one block.
    pub fn record_render_time(&mut self, elapsed: Duration) {
        let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
        if (ns as f64) > self.block_duration_ns {
            self.xruns += 1;
        }
        self.block_durations_ns.push(ns);
    }

    /// Nearest-rank 99th-percentile render time ratio (`elapsed_ns / block_duration_ns`).
    pub fn render_ratio_p99(&self) -> f64 {
        let n = self.block_durations_ns.len();
        if n == 0 {
            return 0.0;
        }
        let mut sorted = self.block_durations_ns.clone();
        sorted.sort_unstable();
        let rank_1_based = (99u128 * (n as u128)).div_ceil(100) as usize;
        let idx = rank_1_based.saturating_sub(1).min(n - 1);
        (sorted[idx] as f64) / self.block_duration_ns
    }

    pub fn blocks_written(&self) -> u64 {
        self.blocks_written
    }

    pub fn frames_written(&self) -> u64 {
        self.frames_written
    }

    pub fn block_duration_ns(&self) -> f64 {
        self.block_duration_ns
    }
}

impl Sink for NullSink {
    fn write_block(&mut self, block: &Block) -> Result<(), DspError> {
        self.blocks_written += 1;
        self.frames_written += block.frames() as u64;
        Ok(())
    }

    fn xruns(&self) -> u64 {
        self.xruns
    }
}

#[cfg(target_os = "linux")]
pub use device::DeviceSink;

#[cfg(target_os = "linux")]
mod device {
    use super::Sink;
    use crate::block::Block;
    use crate::processor::DspError;
    use audio_device::backend::Playback;
    use audio_device::config::{AudioDeviceConfig, default_profile};
    use audio_device::evidence::PlaybackEvidence;
    use std::time::{Duration, Instant};

    /// Live sink on the default output, backed by `audio_device`'s SDL3
    /// [`Playback`]. `write_block` copies one block into the preallocated
    /// SPSC ring and waits (sleeping, never spinning on the device thread)
    /// while the ring is full, so the caller renders at device pace.
    ///
    /// Nothing on the steady-state path allocates: neither `write_block` nor
    /// the SDL callback that drains the ring. The first `prefill_frames` are
    /// queued while the stream is paused so the first callback finds audio.
    /// An xrun is a device callback that found the ring short.
    pub struct DeviceSink {
        playback: Playback,
        sample_rate: u32,
        channels: usize,
        prefill_frames: usize,
        stall_timeout: Duration,
        blocks_written: u64,
        frames_written: u64,
    }

    impl DeviceSink {
        /// Opens the default output with the `audio-device` profile at the
        /// given format. The ring holds at least eight blocks.
        pub fn open_default(
            sample_rate: u32,
            channels: usize,
            block_frames: usize,
        ) -> Result<Self, DspError> {
            let mut cfg = default_profile().map_err(|e| sink(e.to_string()))?;
            cfg.sample_rate = sample_rate;
            cfg.channels = u16::try_from(channels)
                .map_err(|_| DspError::InvalidConfig("too many channels".into()))?;
            let ring = block_frames
                .checked_mul(8)
                .ok_or_else(|| DspError::InvalidConfig("device ring size overflow".into()))?;
            cfg.ring_capacity_frames = cfg.ring_capacity_frames.max(ring);
            Self::open(&cfg, block_frames)
        }

        /// Opens the default output with an explicit profile. Prefill is half
        /// the ring, rounded down to whole blocks, and at least one block.
        pub fn open(cfg: &AudioDeviceConfig, block_frames: usize) -> Result<Self, DspError> {
            if block_frames == 0 || block_frames > cfg.ring_capacity_frames / 2 {
                return Err(DspError::InvalidConfig(
                    "device ring must hold two blocks".into(),
                ));
            }
            let playback = Playback::open(cfg).map_err(sink)?;
            let half = cfg.ring_capacity_frames / 2;
            Ok(Self {
                playback,
                sample_rate: cfg.sample_rate,
                channels: usize::from(cfg.channels),
                prefill_frames: (half / block_frames).max(1) * block_frames,
                stall_timeout: Duration::from_secs(cfg.test_timeout_seconds),
                blocks_written: 0,
                frames_written: 0,
            })
        }

        pub fn blocks_written(&self) -> u64 {
            self.blocks_written
        }

        pub fn frames_written(&self) -> u64 {
            self.frames_written
        }

        /// Frames queued before the device starts.
        pub fn prefill_frames(&self) -> usize {
            self.prefill_frames
        }

        /// True once the device is consuming audio.
        pub fn is_running(&self) -> bool {
            self.playback.is_running()
        }

        /// Starts a stream shorter than the prefill. Later calls do nothing.
        pub fn start(&mut self) -> Result<(), DspError> {
            self.playback.start().map_err(sink)
        }

        /// Plays out everything queued and returns the transport evidence.
        /// Its `ring_underflows` are the final xrun count.
        pub fn finish(mut self) -> Result<PlaybackEvidence, DspError> {
            if self.frames_written > 0 {
                self.playback.start_drain().map_err(sink)?;
            }
            let timeout = self.stall_timeout;
            self.playback.finish(timeout).map_err(sink)
        }
    }

    fn sink(e: String) -> DspError {
        DspError::SinkError(e)
    }

    impl DeviceSink {
        fn submit(&mut self, block: &Block, last: bool) -> Result<(), DspError> {
            if block.channels() != self.channels || block.sample_rate() != self.sample_rate {
                return Err(DspError::InvalidConfig(
                    "block format differs from the device stream".into(),
                ));
            }
            let frames = block.frames();
            let mut waited: Option<Instant> = None;
            while self.playback.writable_frames() < frames {
                if self.playback.is_device_lost() {
                    return Err(DspError::SinkError("audio device lost".into()));
                }
                let since = *waited.get_or_insert_with(Instant::now);
                if since.elapsed() >= self.stall_timeout {
                    return Err(DspError::SinkError("audio device stopped consuming".into()));
                }
                std::thread::sleep(Duration::from_micros(250));
            }
            self.playback.write_paused(block.samples()).map_err(sink)?;
            self.blocks_written += 1;
            self.frames_written += frames as u64;
            if last {
                self.playback.start_drain().map_err(sink)?;
            } else if self.frames_written >= self.prefill_frames as u64 {
                self.start()?;
            }
            Ok(())
        }
    }

    impl Sink for DeviceSink {
        fn write_block(&mut self, block: &Block) -> Result<(), DspError> {
            self.submit(block, false)
        }

        fn write_final_block(&mut self, block: &Block) -> Result<(), DspError> {
            self.submit(block, true)
        }

        fn xruns(&self) -> u64 {
            self.playback.underflows()
        }
    }
}
