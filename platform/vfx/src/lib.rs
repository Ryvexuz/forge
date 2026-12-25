//! Particle effects: fire, smoke, sparks, rain, magic.
//!
//! An [`EffectDef`] is the plain data of an effect and is saved as JSON; see `docs/EFFECTS.md`.
//! [`Effect::new`] checks it and prepares its curves, once for all places that show it. Each of
//! those has a [`Running`] effect, which [`Running::step`] moves on in fixed steps. The same
//! steps with the same seed always give the same particles.
//!
//! Nothing here draws. [`Running::batches`] hands out particles for a renderer, at any moment
//! between the last two steps.

mod curve;
mod def;
mod file;
mod noise;
mod random;
mod run;

pub use curve::{Curve, Gradient};
pub use def::{
    After, Blend, Burst, EffectDef, EmitterDef, Facing, Frames, Hits, Lamp, Look, MAX_EMITTERS,
    MAX_PARTICLES, Shape, Span, Swirl, Trail, Turbulence, When,
};
pub use file::{EFFECT_FORMAT, EFFECT_VERSION, MAX_FILE_BYTES};
pub use run::{Air, Batch, Drawn, Effect, LampAt, Place, RibbonPoint, Running, Solid, Tuning};

/// Effects to begin with, as the text of their files.
pub const READY_MADE: [(&str, &str); 6] = [
    (
        "Campfire",
        include_str!("../examples/effects/campfire.bsfx"),
    ),
    ("Dust", include_str!("../examples/effects/dust.bsfx")),
    (
        "Explosion",
        include_str!("../examples/effects/explosion.bsfx"),
    ),
    ("Magic", include_str!("../examples/effects/magic.bsfx")),
    ("Rain", include_str!("../examples/effects/rain.bsfx")),
    ("Sparks", include_str!("../examples/effects/sparks.bsfx")),
];
