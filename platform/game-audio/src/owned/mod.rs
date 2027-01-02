//! In-house game-audio decoders.
//!
//! These sit beside Symphonia. Differential tests compare the two on the same
//! files. WAV already has an owned path in `mediaio` and in the streamer;
//! this module adds FLAC, Ogg, Vorbis, and (behind `owned-mp3`) MP3.

pub mod bits;
pub mod flac;
pub mod mdct;
pub mod ogg;
pub mod vorbis;
pub mod vorbis_tables;

#[cfg(feature = "owned-mp3")]
pub mod mp3;
#[cfg(feature = "owned-mp3")]
pub mod mp3_tables;

#[cfg(test)]
mod compare;
