//! How characters of a game decide what to do.
//!
//! A [`MindDef`] is a tree of what to do and when, saved as JSON; see `docs/MINDS.md`. A [`Mind`]
//! goes through it for one character. What it knows and what it can do is the business of a
//! [`Body`]. [`Senses`] finds out whom somebody sees and hears, and [`best_spot`] where it is good
//! to stand.
//!
//! Nothing here knows of physics, ways or scripts.

mod check;
mod def;
mod edit;
mod file;
mod run;
mod senses;
mod spots;
mod test;

pub use def::{Again, Does, Goal, Join, MindDef, NodeDef, Score, Service, Shape, Turns, Value};
pub use edit::Taken;
pub use file::{MAX_FILE_BYTES, MIND_FORMAT, MIND_VERSION};
pub use run::{Body, Mind, Plan, Shown, Status};
pub use senses::{Hearing, Known, LOOKS, News, Noise, Seen, Senses, SensesDef, Sight};
pub use spots::{Spot, SpotsDef, best_spot};
pub use test::{Measure, Op, Test};
