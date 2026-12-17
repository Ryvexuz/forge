//! Scene-linear `RGBA32F` timeline preview and display-transform path backed by `color::ColorPipeline`.
//!
//! Preserves all existing `Preview` / `MovieQueue` codec paths untouched while enabling
//! HDR / scene-linear frames to be resolved through `NleTimeline` (including linear-light
//! cross-dissolves) and transformed to display `RGBA8` through a shared `ColorPipeline`.

use std::collections::BTreeMap;

use ::timeline::time::{Rate, Time};
use color::ColorPipeline;

use crate::{NleTimeline, ResolutionTier, ResolvedSample};

/// Validated scene-linear straight `RGBA32F` video frame.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 4]>,
}

impl LinearFrame {
    /// Constructs a validated scene-linear `RGBA32F` frame (`width * height == pixels.len()`,
    /// all samples finite, alpha in `[0.0, 1.0]`).
    pub fn new(width: u32, height: u32, pixels: Vec<[f32; 4]>) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("linear frame dimensions must be non-zero".into());
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "linear frame dimension overflow".to_string())?;
        if pixels.len() != expected {
            return Err(format!(
                "linear frame pixel count {} != {}x{} ({expected})",
                pixels.len(),
                width,
                height
            ));
        }
        for (i, px) in pixels.iter().enumerate() {
            if !px.iter().all(|c| c.is_finite()) {
                return Err(format!("non-finite sample at pixel {i}"));
            }
            if !(0.0..=1.0).contains(&px[3]) {
                return Err(format!("alpha out of [0, 1] at pixel {i}: {}", px[3]));
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }
}

/// Output of resolving an [`NleTimeline`] at a frame time through [`LinearPreview`] and [`ColorPipeline`].
#[derive(Debug, Clone, PartialEq)]
pub struct LinearDisplayFrame {
    pub sample: ResolvedSample,
    pub outgoing: Option<ResolvedSample>,
    pub width: u32,
    pub height: u32,
    /// Scene-linear `RGBA32F` pixels after timeline resolution & any linear-light cross-dissolve.
    pub linear_rgba: Vec<[f32; 4]>,
    /// Display-referred straight `RGBA8` pixels produced by `ColorPipeline`.
    pub display_rgba8: Vec<[u8; 4]>,
}

/// Transforms a single scene-linear `RGBA32F` frame to display `RGBA8` through `pipeline`.
pub fn render_linear_frame_to_display(
    frame: &LinearFrame,
    pipeline: &ColorPipeline,
) -> Result<Vec<[u8; 4]>, String> {
    pipeline
        .transform_to_rgba8(frame.width, frame.height, &frame.pixels)
        .map_err(|e| format!("NLE linear color transform failed: {e}"))
}

/// In-memory scene-linear `RGBA32F` timeline evaluator backed by `color::ColorPipeline`.
pub struct LinearPreview {
    fps: u32,
    width: u32,
    height: u32,
    assets: BTreeMap<u32, Vec<LinearFrame>>,
}

impl LinearPreview {
    /// Creates a scene-linear timeline previewer for the given frame rate and dimensions.
    pub fn new(fps: u32, width: u32, height: u32) -> Result<Self, String> {
        if !(1..=120).contains(&fps) || Rate::new(i64::from(fps), 1).is_err() {
            return Err("invalid linear preview frame rate".into());
        }
        if width == 0 || height == 0 {
            return Err("invalid linear preview dimensions".into());
        }
        Ok(Self {
            fps,
            width,
            height,
            assets: BTreeMap::new(),
        })
    }

    /// Binds a sequence of scene-linear `RGBA32F` frames to `asset_id`.
    pub fn bind_frames(&mut self, asset_id: u32, frames: Vec<LinearFrame>) -> Result<(), String> {
        if frames.is_empty() {
            return Err("cannot bind empty linear frame sequence".into());
        }
        for (idx, frame) in frames.iter().enumerate() {
            if frame.width != self.width || frame.height != self.height {
                return Err(format!(
                    "asset {asset_id} frame {idx} size {}x{} != preview {}x{}",
                    frame.width, frame.height, self.width, self.height
                ));
            }
        }
        self.assets.insert(asset_id, frames);
        Ok(())
    }

    fn read_frame(
        &self,
        sample: &ResolvedSample,
        total_ticks: u64,
        step: u64,
    ) -> Result<&LinearFrame, String> {
        let frames = self
            .assets
            .get(&sample.asset_id)
            .ok_or_else(|| format!("unbound linear asset {}", sample.asset_id))?;
        if Some(total_ticks) != step.checked_mul(frames.len() as u64)
            || sample.source_frame >= frames.len() as u64
        {
            return Err("clip source duration mismatch for linear asset".into());
        }
        Ok(&frames[sample.source_frame as usize])
    }

    /// Resolves `edit` at `at`, performs any active cross-dissolve in scene-linear light,
    /// and applies `pipeline` to produce display-referred `RGBA8`.
    pub fn render_at(
        &self,
        edit: &NleTimeline,
        at: Time,
        tier: ResolutionTier,
        pipeline: &ColorPipeline,
    ) -> Result<LinearDisplayFrame, String> {
        let state = edit.state();
        if at.0 < 0 || state.fps != u64::from(self.fps) {
            return Err("invalid seek time or frame rate".into());
        }
        let step = state.frame_ticks().ok_or("invalid timeline clock")?;
        let rate = Rate::new(i64::from(self.fps), 1).map_err(|_| "invalid preview rate")?;
        let frame_idx = at.to_frames(rate).map_err(|_| "invalid seek time")? as u64;
        let tick = frame_idx.checked_mul(step).ok_or("seek overflow")?;
        let dims = (self.width as usize, self.height as usize);
        let mix = edit
            .resolve_mix_at_tick(tick, tier, dims, dims)
            .ok_or("no active picture")?;

        let inc_clip = state
            .clips
            .get(&mix.incoming.clip_id)
            .ok_or("missing incoming clip")?;
        let mut linear_rgba = self
            .read_frame(&mix.incoming, inc_clip.source_total_ticks, step)?
            .pixels
            .clone();

        if let Some(ref out_sample) = mix.outgoing {
            let out_clip = state
                .clips
                .get(&out_sample.clip_id)
                .ok_or("missing outgoing clip")?;
            let outgoing = self.read_frame(out_sample, out_clip.source_total_ticks, step)?;
            let w = mix.incoming_weight as f32;
            let inv_w = 1.0 - w;
            for (dst, src) in linear_rgba.iter_mut().zip(outgoing.pixels.iter()) {
                for ch in 0..4 {
                    dst[ch] = src[ch] * inv_w + dst[ch] * w;
                }
            }
        }

        let display_rgba8 = pipeline
            .transform_to_rgba8(self.width, self.height, &linear_rgba)
            .map_err(|e| format!("NLE linear color transform failed: {e}"))?;

        Ok(LinearDisplayFrame {
            sample: mix.incoming,
            outgoing: mix.outgoing,
            width: self.width,
            height: self.height,
            linear_rgba,
            display_rgba8,
        })
    }
}
