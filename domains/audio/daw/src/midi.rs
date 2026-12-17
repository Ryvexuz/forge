//! MIDI piano-roll clip, quantization, transpose, and polyphonic synthesis.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiNote {
    pub pitch: u8,
    pub velocity: u8,
    pub start_tick: u64,
    pub duration_ticks: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiError {
    InvalidNote(&'static str),
    InvalidGrid,
}

impl fmt::Display for MidiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidNote(m) => write!(f, "invalid MIDI note: {m}"),
            Self::InvalidGrid => write!(f, "invalid quantize grid step"),
        }
    }
}

impl std::error::Error for MidiError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiClip {
    pub ticks_per_beat: u32,
    pub notes: Vec<MidiNote>,
}

impl MidiClip {
    #[must_use]
    pub fn new(ticks_per_beat: u32) -> Self {
        Self {
            ticks_per_beat,
            notes: Vec::new(),
        }
    }

    pub fn add_note(&mut self, note: MidiNote) -> Result<(), MidiError> {
        if note.pitch > 127 || note.velocity == 0 || note.velocity > 127 || note.duration_ticks == 0
        {
            return Err(MidiError::InvalidNote(
                "pitch/velocity/duration out of range",
            ));
        }
        self.notes.push(note);
        Ok(())
    }

    pub fn quantize(&mut self, grid_ticks: u64) -> Result<(), MidiError> {
        if grid_ticks == 0 {
            return Err(MidiError::InvalidGrid);
        }
        for n in &mut self.notes {
            let rem = n.start_tick % grid_ticks;
            n.start_tick = if rem * 2 >= grid_ticks {
                n.start_tick - rem + grid_ticks
            } else {
                n.start_tick - rem
            };
        }
        Ok(())
    }

    /// Tick just past the last sounding note (0 when empty).
    #[must_use]
    pub fn end_tick(&self) -> u64 {
        self.notes
            .iter()
            .map(|n| n.start_tick.saturating_add(n.duration_ticks))
            .max()
            .unwrap_or(0)
    }

    pub fn transpose(&mut self, semitones: i32) {
        for n in &mut self.notes {
            let shifted = (i32::from(n.pitch) + semitones).clamp(0, 127);
            n.pitch = shifted as u8;
        }
    }

    /// Synthesizes polyphonic stereo samples `[L, R]` at `sample_rate` and `bpm`.
    #[must_use]
    pub fn render_stereo(&self, total_frames: usize, sample_rate: u32, bpm: f64) -> Vec<[f64; 2]> {
        let mut out = vec![[0.0_f64; 2]; total_frames];
        let ticks_per_sec = f64::from(self.ticks_per_beat) * (bpm / 60.0);
        let sr = f64::from(sample_rate);
        for n in &self.notes {
            let s0 = ((n.start_tick as f64 / ticks_per_sec) * sr).round() as usize;
            let s1 =
                (((n.start_tick + n.duration_ticks) as f64 / ticks_per_sec) * sr).round() as usize;
            let freq = 440.0 * 2.0_f64.powf((f64::from(n.pitch) - 69.0) / 12.0);
            let amp = (f64::from(n.velocity) / 127.0) * 0.25;
            let len = s1.saturating_sub(s0).max(1);
            let atk = (sr * 0.005) as usize;
            let rel = (sr * 0.015) as usize;
            for (idx, s) in (s0..s1.min(total_frames)).enumerate() {
                let t = idx as f64 / sr;
                let mut env = 1.0_f64;
                if idx < atk.max(1) {
                    env *= idx as f64 / atk.max(1) as f64;
                }
                let tail = len.saturating_sub(idx);
                if tail < rel.max(1) {
                    env *= tail as f64 / rel.max(1) as f64;
                }
                let sig = ((std::f64::consts::TAU * freq * t).sin()
                    + 0.3 * (std::f64::consts::TAU * 2.0 * freq * t).sin())
                    * 0.77
                    * amp
                    * env;
                out[s][0] += sig;
                out[s][1] += sig;
            }
        }
        out
    }
}
