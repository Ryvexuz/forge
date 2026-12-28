//! What a player decides about the picture: how good it is, and how long the GPU may take for it.

use std::str::FromStr;

use gpu::scene::{Quality, SceneRenderer, Smoothing};

/// Half of the time that a picture has at 60 Hz, so that the other half of the GPU stays free.
pub(super) const GPU_MS: f64 = 8.0;

/// What a player says about blur. Where they say nothing, the quality does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Blurs {
    /// Of what moves.
    pub motion: Option<bool>,
    /// Of what a camera is not focused at.
    pub focus: Option<bool>,
}

/// What a player says about the picture when starting a game. The menus of the game can change it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Looks {
    pub quality: Option<Quality>,
    /// Otherwise the quality says it.
    pub smoothing: Option<Smoothing>,
    pub blurs: Blurs,
    /// See [`super::Game::gpu_ms`]. The inner `None` is no limit.
    pub gpu_ms: Option<Option<f64>>,
    /// Shows in a corner what the game costs.
    pub stats: bool,
}

/// Milliseconds, or `unlimited`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuTime(pub Option<f64>);

impl FromStr for GpuTime {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let ms = match text {
            "unlimited" => None,
            text => Some(text.parse().map_err(|_| {
                format!("`{text}` is neither a number of milliseconds nor `unlimited`")
            })?),
        };
        checked(ms).map(Self)
    }
}

/// The way to smooth edges with this name.
pub fn smoothing(name: &str) -> Result<Smoothing, String> {
    Smoothing::named(name).ok_or_else(|| {
        let known = Smoothing::WAYS.map(|(name, _)| name).join(" or ");
        format!("unknown smoothing `{name}` (expected {known})")
    })
}

pub(super) fn checked(ms: Option<f64>) -> Result<Option<f64>, String> {
    match ms {
        Some(ms) if !(1.0..=1000.0).contains(&ms) => Err(format!(
            "the GPU can have from 1 to 1000 ms for a picture, not {ms}"
        )),
        ms => Ok(ms),
    }
}

/// Lets the GPU take this long for a picture, or as long as it needs with all pixels.
pub(super) fn keep_to(renderer: &mut SceneRenderer, ms: Option<f64>) {
    match ms {
        Some(ms) => renderer.set_budget(ms),
        None => renderer.set_scale(1.0),
    }
}
