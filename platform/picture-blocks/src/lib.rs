//! Pictures as graphics cards keep them: compressed in blocks of 4 by 4 pixels.
//!
//! [`pack`] compresses a picture with all its smaller sizes, [`Store`] keeps the result on the
//! disk, and [`read`] turns blocks back into pixels, also those of DDS and KTX2 files.
//! Nothing here needs a graphics card.

pub mod bc7;
mod file;
mod light;
mod one;
mod pack;
pub mod read;
mod store;

pub use file::{File, Ready};
pub use light::pack_light;
pub use pack::{Care, Kind, Packed, fits, pack, pack_alone, smaller};
pub use store::{Store, Sum};
