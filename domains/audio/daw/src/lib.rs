//! Node 3.18: Multitrack DAW session, MIDI piano-roll, Standard MIDI File I/O, sample-accurate automation, bus routing, and WAV export.

pub mod automation;
pub mod config;
pub mod midi;
pub mod project;
pub mod session;
pub mod smf;
pub mod transport;

pub use automation::{AutoError, AutoPoint, AutomationLane};
pub use config::{ConfigError, DawConfig};
pub use midi::{MidiClip, MidiError, MidiNote};
pub use session::{
    decode_pcm16_wav, encode_pcm16_wav, AuxBus, BusSend, DawSession, DawTrack, MixStats,
    SessionError, MASTER_BUS,
};
pub use smf::{Smf, SmfError, SmfFormat, SmfReport, SmfTrack, TempoChange};
