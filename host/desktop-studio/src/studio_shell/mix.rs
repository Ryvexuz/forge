//! Print the Audio Studio channel controls into a self-contained offline mix.
use super::{AudioMasterFx, AudioPatternState, StudioMode, StudioWorkspace};
use daw::project::{Point, Project, Strip};
use timeline::time::Time;

/// One stereo PCM16 take at 48 kHz, with a non-destructive source trim.
/// The full recording (including handles) must fit the project duration.
pub struct Recording<'a> {
    pub frames: &'a [[i16; 2]],
    pub start: Time,
    pub source_in: Time,
    pub length: Time,
    pub strip: Strip,
}

impl StudioWorkspace {
    /// Takes are in pad order (KCK, SNR, BAS, LED). Faders scale direct
    /// automation, leaving pre-fader sends live. Mute silences both paths.
    /// The pattern sequencer is not replayed on top of recorded performances.
    pub fn record_mix(&self, duration: Time, takes: [Recording<'_>; 4]) -> Result<Project, String> {
        let mixer = &self.interactive.audio;
        if self.active_mode != StudioMode::Audio
            || !mixer.stereo_export
            || mixer.master_fx != AudioMasterFx::Clean
        {
            return Err("recording requires Audio Studio with a clean stereo master".into());
        }
        let mut project = Project::new(duration)?;
        for (i, take) in takes.into_iter().enumerate() {
            let gain = f64::from(mixer.track_gain[i]);
            if !(0.0..=1.5).contains(&gain) {
                return Err("invalid channel fader".into());
            }
            let name = AudioPatternState::track_name(i);
            project.record(name, Time(0), take.frames)?;
            project.place(name, take.start, take.source_in, take.length)?;
            let mut strip = take.strip;
            strip.mute |= mixer.track_muted[i];
            if strip.gain.is_empty() {
                strip.gain.push(Point {
                    tick: 0,
                    value: gain,
                });
            } else {
                for point in &mut strip.gain {
                    if !(0.0..=4.0).contains(&point.value) {
                        return Err("invalid gain automation".into());
                    }
                    point.value *= gain;
                }
            }
            project.set_strip(name, strip)?;
        }
        Ok(project)
    }
}
