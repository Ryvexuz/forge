//! Marks on the things of a game: bullet holes, burns, posters, puddles, the tracks of tyres.
//!
//! A [`DecalDef`] says what a mark looks like, on what it goes and how long it stays, and is saved
//! as JSON; see `docs/DECALS.md`. [`DecalDef::mark`] works out how one of them lies, and
//! [`Track`] collects what a wheel or a foot leaves behind.
//!
//! Nothing here draws or keeps the marks of a game.

mod def;
mod mark;
mod ready;
mod track;

pub use def::{DECAL_FORMAT, DECAL_VERSION, DecalDef, MAX_FILE_BYTES, MAX_MARKS, On};
pub use mark::{Mark, Spot, left};
pub use ready::{READY_MADE, ReadyMade};
pub use track::{Piece, Track, TrackPoint};
