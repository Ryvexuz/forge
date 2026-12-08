use crate::block::Block;
use crate::processor::{DspError, Processor};

/// Audio track with gain, pan, and sequential processor chain.
pub struct Track {
    pub id: u32,
    pub name: String,
    pub gain: f32,
    pub pan: f32,
    effects: Vec<Box<dyn Processor>>,
}

impl Track {
    /// Creates a new validated track.
    pub fn new(id: u32, name: impl Into<String>, gain: f32, pan: f32) -> Result<Self, DspError> {
        let name = name.into();
        if name.is_empty() {
            return Err(DspError::InvalidConfig("track name cannot be empty".into()));
        }
        if !gain.is_finite() {
            return Err(DspError::InvalidConfig("track gain must be finite".into()));
        }
        if !pan.is_finite() || !(-1.0..=1.0).contains(&pan) {
            return Err(DspError::InvalidConfig(
                "track pan must be finite and in [-1.0, 1.0]".into(),
            ));
        }
        Ok(Self {
            id,
            name,
            gain,
            pan,
            effects: Vec::new(),
        })
    }

    /// Appends a processor to the track's insert chain.
    pub fn add_effect(&mut self, effect: Box<dyn Processor>) {
        self.effects.push(effect);
    }

    /// Returns a shared slice of effects on this track.
    pub fn effects(&self) -> &[Box<dyn Processor>] {
        &self.effects
    }

    /// Returns a mutable slice of effects on this track.
    pub fn effects_mut(&mut self) -> &mut [Box<dyn Processor>] {
        &mut self.effects
    }

    /// Prepares all track effects for the given stream format.
    pub fn prepare(&mut self, sample_rate: u32, max_frames: usize) -> Result<(), DspError> {
        for effect in &mut self.effects {
            effect.prepare(sample_rate, max_frames)?;
        }
        Ok(())
    }

    /// Processes a block through all track effects and applies track gain.
    pub fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        if !self.gain.is_finite() {
            return Err(DspError::InvalidConfig("track gain must be finite".into()));
        }
        for effect in &mut self.effects {
            effect.process(block)?;
        }
        if self.gain != 1.0 {
            let g = self.gain;
            for sample in block.samples_mut() {
                *sample *= g;
            }
        }
        Ok(())
    }
}

/// Sums multiple track blocks into a single output block.
#[derive(Debug, Default, Clone, Copy)]
pub struct TrackMixer;

impl TrackMixer {
    pub fn new() -> Self {
        Self
    }

    /// Mixes `inputs` with unit gain into `output` (clears `output` first).
    pub fn mix_blocks(&self, inputs: &[&Block], output: &mut Block) -> Result<(), DspError> {
        for &input in inputs {
            output.check_compatible(input)?;
        }
        output.clear();
        let out = output.samples_mut();
        for &input in inputs {
            let src = input.samples();
            for (dst, &s) in out.iter_mut().zip(src.iter()) {
                *dst += s;
            }
        }
        Ok(())
    }

    /// Mixes `(block, gain)` pairs into `output` (clears `output` first).
    pub fn mix_weighted(
        &self,
        inputs: &[(&Block, f32)],
        output: &mut Block,
    ) -> Result<(), DspError> {
        for &(input, gain) in inputs {
            if !gain.is_finite() {
                return Err(DspError::InvalidConfig("mix gain must be finite".into()));
            }
            output.check_compatible(input)?;
        }
        output.clear();
        let out = output.samples_mut();
        for &(input, gain) in inputs {
            let src = input.samples();
            if gain == 1.0 {
                for (dst, &s) in out.iter_mut().zip(src.iter()) {
                    *dst += s;
                }
            } else {
                for (dst, &s) in out.iter_mut().zip(src.iter()) {
                    *dst += s * gain;
                }
            }
        }
        Ok(())
    }

    /// Mixes a slice of owned `Block`s using the corresponding `Track` gains into `output`.
    pub fn mix_tracks(
        &self,
        tracks: &[Track],
        blocks: &[Block],
        output: &mut Block,
    ) -> Result<(), DspError> {
        if tracks.len() != blocks.len() {
            return Err(DspError::InvalidConfig(format!(
                "track count ({}) does not match block count ({})",
                tracks.len(),
                blocks.len()
            )));
        }
        for (track, block) in tracks.iter().zip(blocks.iter()) {
            if !track.gain.is_finite() {
                return Err(DspError::InvalidConfig("track gain must be finite".into()));
            }
            output.check_compatible(block)?;
        }
        output.clear();
        let out = output.samples_mut();
        for (track, block) in tracks.iter().zip(blocks.iter()) {
            let gain = track.gain;
            let src = block.samples();
            if gain == 1.0 {
                for (dst, &s) in out.iter_mut().zip(src.iter()) {
                    *dst += s;
                }
            } else {
                for (dst, &s) in out.iter_mut().zip(src.iter()) {
                    *dst += s * gain;
                }
            }
        }
        Ok(())
    }
}
