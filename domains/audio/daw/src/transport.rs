//! Live transport over a bounced master. `play` streams blocks from the
//! playhead into any `audio_dsp::sink::Sink` (on Linux, the device-backed
//! `DeviceSink`). `record` (Linux) plays while capturing the default input
//! and returns the captured frames for `Project::record` or `punch`.
//!
//! The streaming loops reuse one preallocated block and never allocate, so a
//! live run reports the sink's xruns and nothing else.

use crate::project::Bounce;
use crate::session::decode_pcm16_wav;
use audio_dsp::block::Block;
use audio_dsp::sink::Sink;
use timeline::time::Time;

const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
type Result<T> = std::result::Result<T, String>;

/// What one `play` or `record` call streamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayReport {
    pub blocks: u64,
    pub frames: u64,
    /// Sink xruns that occurred during this call.
    pub xruns: u64,
}

/// A playhead over a rendered stereo master at 48 kHz.
pub struct Transport {
    master: Vec<f32>,
    block: Block,
    cursor: usize,
}

impl Transport {
    /// Plays the bounced master exactly as written (PCM16 codes / 32768).
    pub fn from_bounce(bounce: &Bounce, block_frames: usize) -> Result<Self> {
        if block_frames == 0 {
            return Err("transport requires a nonempty block".into());
        }
        let (rate, pcm) = decode_pcm16_wav(&bounce.master).map_err(|e| e.to_string())?;
        if rate != RATE {
            return Err("expected a 48000 Hz master".into());
        }
        let master = pcm
            .iter()
            .flatten()
            .map(|&v| f32::from(v) / 32768.)
            .collect();
        Ok(Self {
            master,
            block: Block::new(block_frames, CHANNELS, RATE).map_err(|e| e.to_string())?,
            cursor: 0,
        })
    }

    /// Song length in frames.
    pub fn frames(&self) -> usize {
        self.master.len() / CHANNELS
    }

    /// Interleaved master samples, as played.
    pub fn master(&self) -> &[f32] {
        &self.master
    }

    pub fn position(&self) -> Time {
        Time::from_samples(self.cursor as i64, RATE.into()).expect("in-range playhead")
    }

    /// Moves the playhead to a whole sample inside the song.
    pub fn seek(&mut self, at: Time) -> Result<()> {
        let n = at
            .to_samples(RATE.into())
            .ok()
            .filter(|&n| Time::from_samples(n, RATE.into()) == Ok(at))
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n <= self.frames())
            .ok_or("seek outside the song")?;
        self.cursor = n;
        Ok(())
    }

    /// Streams up to `frames` from the playhead in whole blocks; the block
    /// past the song end is padded with silence. Returns early at the end.
    pub fn play<S: Sink>(&mut self, sink: &mut S, frames: usize) -> Result<PlayReport> {
        let before = sink.xruns();
        let end = self.cursor.saturating_add(frames).min(self.frames());
        let mut report = PlayReport {
            blocks: 0,
            frames: 0,
            xruns: 0,
        };
        while self.cursor < end {
            let n = self.fill(end);
            sink.write_block(&self.block).map_err(|e| e.to_string())?;
            self.cursor += n;
            report.blocks += 1;
            report.frames += n as u64;
        }
        report.xruns = sink.xruns() - before;
        Ok(report)
    }

    /// Copies the next block (zero-padded past `end`) and returns its valid frames.
    fn fill(&mut self, end: usize) -> usize {
        let len = self.block.frames();
        let n = len.min(end - self.cursor);
        let out = self.block.samples_mut();
        out[..n * CHANNELS]
            .copy_from_slice(&self.master[self.cursor * CHANNELS..(self.cursor + n) * CHANNELS]);
        out[n * CHANNELS..].fill(0.);
        n
    }
}

#[cfg(target_os = "linux")]
mod live {
    use super::{CHANNELS, PlayReport, Result, Transport};
    use audio_device::backend::Capture;
    use audio_dsp::sink::Sink;
    use std::time::Duration;

    impl Transport {
        /// Plays `frames` from the playhead while recording stereo PCM16.
        /// The full take must fit between the playhead and song end.
        /// Supply a freshly opened, unstarted input. Capture starts before the
        /// first output block is queued and begins with the first input callback.
        /// Output prefill and device latency are uncompensated.
        /// Acquisition ends when the take fills, before conversion or output
        /// drain. Call `capture.finish()` for evidence, including any drops.
        pub fn record<S: Sink>(
            &mut self,
            sink: &mut S,
            capture: &mut Capture,
            frames: usize,
            timeout: Duration,
        ) -> Result<(PlayReport, Vec<[i16; 2]>)> {
            if usize::from(capture.backend().channels) != CHANNELS
                || capture.backend().sample_rate != super::RATE
            {
                return Err("capture must be 48 kHz stereo".into());
            }
            if capture.has_started() {
                return Err("overdub needs an unstarted capture".into());
            }
            if frames == 0 || frames > self.frames().saturating_sub(self.cursor) {
                return Err("overdub must fit the remaining song".into());
            }
            // frames is bounded by the decoded stereo master.
            let mut raw = vec![0.0_f32; frames * CHANNELS];
            capture.start()?;
            let result = self.record_into(sink, capture, &mut raw, timeout);
            // Stop before PCM conversion and evidence collection. Even a
            // failed output or timed-out read must give up the input device.
            let report = match (result, capture.stop()) {
                (Err(error), Err(stop)) => return Err(format!("{error}, stopping input: {stop}")),
                (Err(error), _) | (_, Err(error)) => return Err(error),
                (Ok(report), Ok(())) => report,
            };
            let pcm = raw
                .as_chunks::<CHANNELS>()
                .0
                .iter()
                .map(|f| [pcm16(f[0]), pcm16(f[1])])
                .collect();
            Ok((report, pcm))
        }

        fn record_into<S: Sink>(
            &mut self,
            sink: &mut S,
            capture: &mut Capture,
            raw: &mut [f32],
            timeout: Duration,
        ) -> Result<PlayReport> {
            let frames = raw.len() / CHANNELS;
            let before = sink.xruns();
            let end = self.cursor + frames;
            let mut report = PlayReport {
                blocks: 0,
                frames: 0,
                xruns: 0,
            };
            let mut filled = 0;
            while self.cursor < end {
                let n = self.fill(end);
                if self.cursor + n == end {
                    sink.write_final_block(&self.block)
                } else {
                    sink.write_block(&self.block)
                }
                .map_err(|e| e.to_string())?;
                self.cursor += n;
                report.blocks += 1;
                report.frames += n as u64;
                if filled < raw.len() {
                    let ready = (capture.available_frames() * CHANNELS).min(raw.len() - filled);
                    filled += capture.read(&mut raw[filled..filled + ready])? * CHANNELS;
                    if filled == raw.len() {
                        capture.stop()?;
                    }
                }
            }
            capture.read_exact(&mut raw[filled..], timeout)?;
            report.xruns = sink.xruns() - before;
            Ok(report)
        }
    }

    fn pcm16(v: f32) -> i16 {
        (f64::from(v) * 32768.).round().clamp(-32768., 32767.) as i16
    }
}
