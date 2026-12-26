//! Cutscenes and other things that go by a common time: who moves where, which clips play, what
//! the camera shows, and what is heard.
//!
//! A [`SequenceDef`] is the plain data of a sequence and is saved as JSON; see `docs/SEQUENCES.md`.
//! It names roles, and a game says who plays them. [`Sequence::new`] checks it. After that
//! [`Sequence::part`] says at any time how each role is, whether time runs forwards, backwards or
//! jumps, and [`Sequence::between`] what begins or happens on the way from one time to another.
//!
//! Nothing here knows a game.

mod curve;
mod def;
mod file;
mod run;

pub use curve::{Curve, Ease, Handle, Key, Past, Then};
pub use def::{
    Blend, ClipDef, CutDef, Ends, FileUse, Fill, HoldDef, LineDef, MAX_KEYS, MAX_SECONDS, MarkDef,
    Moves, NoteDef, RoleDef, RoleTrack, SequenceDef, ShotDef, SoundDef, Track, ValueDef,
};
pub use file::{MAX_FILE_BYTES, SEQUENCE_FORMAT, SEQUENCE_VERSION};
pub use run::{ClipNow, Happening, Held, PartNow, Playhead, Sequence, SoundNow, View};
