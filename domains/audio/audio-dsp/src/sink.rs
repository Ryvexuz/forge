use crate::block::Block;
use crate::processor::DspError;
use std::time::Duration;

/// Audio output sink receiving finished master blocks.
pub trait Sink {
    fn write_block(&mut self, block: &Block) -> Result<(), DspError>;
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
