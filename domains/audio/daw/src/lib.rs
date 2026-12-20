//! Node 3.18: Multitrack DAW session, MIDI piano-roll, Standard MIDI File I/O, sample-accurate automation, bus routing, WAV export, and opt-in FLAC-in-Matroska file export.

pub mod automation;
pub mod clip_fades;
pub mod config;
pub mod metering;
pub mod midi;
pub mod project;
pub mod session;
pub mod smf;
pub mod tempo_map;
pub mod transport;

pub use automation::{AutoError, AutoPoint, AutomationLane};
pub use config::{ConfigError, DawConfig};
pub use metering::{
    measure_pcm16, measure_stereo, normalize_to_lufs, normalize_to_true_peak, BiquadCoefficients,
    KWeightFilter, LoudnessReport, MeterError, TruePeakDetector,
};
pub use midi::{MidiClip, MidiError, MidiNote};
pub use session::{
    decode_pcm16_wav, encode_pcm16_wav, AuxBus, BusSend, DawSession, DawTrack, MixStats,
    SessionError, MASTER_BUS,
};
pub use smf::{Smf, SmfError, SmfFormat, SmfReport, SmfTrack, TempoChange};
pub use tempo_map::{
    BarBeatTick, MetronomeConfig, TempoEntry, TempoError, TempoMap, TempoSegment, TimeSignature,
    TimeSignatureChange, quantize_with_swing, render_click_track, render_midi_with_tempo_map,
};
