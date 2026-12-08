use crate::processor::DspError;

/// Musical-time MIDI note event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiNote {
    pub track: u32,
    pub tick: u64,
    pub length: u64,
    pub key: u8,
    pub velocity: u8,
}

/// Sample-time scheduled MIDI note span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleNoteEvent {
    pub track: u32,
    pub start_sample: u64,
    pub end_sample: u64,
    pub key: u8,
    pub velocity: u8,
}

/// Converts a MIDI tick position to an exact nearest-rounded sample index using `u128` rational math.
///
/// Formula: `round(tick * 60 * sample_rate / (bpm * ppqn))`.
pub fn tick_to_sample(
    tick: u64,
    ppqn: u32,
    bpm: u32,
    sample_rate: u32,
) -> Result<u64, DspError> {
    if ppqn == 0 {
        return Err(DspError::InvalidConfig("ppqn must be > 0".into()));
    }
    if bpm == 0 {
        return Err(DspError::InvalidConfig("bpm must be > 0".into()));
    }
    if sample_rate == 0 {
        return Err(DspError::InvalidConfig("sample_rate must be > 0".into()));
    }

    let num = 60u128 * (sample_rate as u128);
    let den = (bpm as u128) * (ppqn as u128);
    let prod = (tick as u128)
        .checked_mul(num)
        .ok_or_else(|| DspError::InvalidConfig("tick_to_sample multiplication overflow".into()))?;
    let rounded = prod
        .checked_add(den / 2)
        .ok_or_else(|| DspError::InvalidConfig("tick_to_sample rounding overflow".into()))?
        / den;
    u64::try_from(rounded)
        .map_err(|_| DspError::InvalidConfig("tick_to_sample result overflows u64".into()))
}

/// Converts a slice of `MidiNote`s to sample-accurate `SampleNoteEvent`s sorted by start sample.
pub fn schedule_notes(
    notes: &[MidiNote],
    ppqn: u32,
    bpm: u32,
    sample_rate: u32,
) -> Result<Vec<SampleNoteEvent>, DspError> {
    let mut events = Vec::with_capacity(notes.len());
    for n in notes {
        let start_sample = tick_to_sample(n.tick, ppqn, bpm, sample_rate)?;
        let end_tick = n
            .tick
            .checked_add(n.length)
            .ok_or_else(|| DspError::InvalidConfig("note end tick overflows u64".into()))?;
        let end_sample = tick_to_sample(end_tick, ppqn, bpm, sample_rate)?;
        events.push(SampleNoteEvent {
            track: n.track,
            start_sample,
            end_sample,
            key: n.key,
            velocity: n.velocity,
        });
    }
    events.sort_by_key(|e| (e.start_sample, e.track, e.key));
    Ok(events)
}
