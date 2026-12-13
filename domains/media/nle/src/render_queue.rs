//! Index-only schedule hash and lookup deadline probe (no media output) for Node 3.16.

use std::fmt;
use std::time::Instant;

use crate::config::NleConfig;
use crate::timeline::{NleTimeline, ResolutionTier};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderReport {
    pub frames_rendered: u64,
    pub dropped_frames: u64,
    pub max_frame_us: u64,
    pub manifest_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    EmptyTimeline,
    InvalidClock,
    DurationLimit,
    FramesDropped { dropped: u64, first_frame: u64 },
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DurationLimit => write!(f, "timeline exceeds configured probe duration"),
            Self::InvalidClock => {
                write!(f, "timeline and queue need the same integral frame clock")
            }
            Self::EmptyTimeline => write!(f, "cannot render empty timeline"),
            Self::FramesDropped {
                dropped,
                first_frame,
            } => {
                write!(
                    f,
                    "index probe missed {dropped} deadlines (first at frame {first_frame})"
                )
            }
        }
    }
}

impl std::error::Error for RenderError {}

pub fn execute_render_queue(
    tl: &NleTimeline,
    cfg: &NleConfig,
    tier: ResolutionTier,
    budget_us_override: Option<u64>,
    injected_stall_us: u64,
) -> Result<RenderReport, RenderError> {
    let total_ticks = tl.total_duration_ticks();
    if total_ticks == 0 {
        return Err(RenderError::EmptyTimeline);
    }
    if tl.state().ticks_per_sec != cfg.ticks_per_sec || tl.state().fps != cfg.fps {
        return Err(RenderError::InvalidClock);
    }
    let ticks_per_frame = tl.state().frame_ticks().ok_or(RenderError::InvalidClock)?;
    let total_frames = total_ticks.div_ceil(ticks_per_frame);
    if total_frames
        > cfg
            .duration_sec
            .checked_mul(cfg.fps)
            .ok_or(RenderError::DurationLimit)?
    {
        return Err(RenderError::DurationLimit);
    }
    let budget_us = budget_us_override.unwrap_or(cfg.frame_budget_us);

    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut dropped = 0_u64;
    let mut first_drop = None;
    let mut max_frame_us = 0_u64;

    for frame in 0..total_frames {
        let t0 = Instant::now();
        let tick = frame * ticks_per_frame;
        if let Some(mix) = tl.resolve_mix_at_tick(
            tick,
            tier,
            (cfg.width_4k, cfg.height_4k),
            (cfg.width_proxy, cfg.height_proxy),
        ) {
            let sample = mix.incoming;
            let mut h = sample.clip_id ^ ((sample.asset_id as u64) << 32) ^ sample.source_frame;
            if let Some(old) = mix.outgoing {
                h = h.rotate_left(17)
                    ^ old.clip_id
                    ^ (u64::from(old.asset_id) << 32)
                    ^ old.source_frame
                    ^ mix.incoming_weight.to_bits();
            }
            h = h.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            hash ^= h ^ (frame.wrapping_mul(0x517c_c1b7_2722_0a95));
        } else {
            hash ^= 0xffff_u64 ^ frame;
        }
        hash = hash.wrapping_mul(0x0100_0000_01b3);

        let elapsed_us = (t0.elapsed().as_micros() as u64).saturating_add(injected_stall_us);
        max_frame_us = max_frame_us.max(elapsed_us);
        if elapsed_us > budget_us {
            dropped += 1;
            if first_drop.is_none() {
                first_drop = Some(frame);
            }
        }
    }

    if dropped > 0 {
        return Err(RenderError::FramesDropped {
            dropped,
            first_frame: first_drop.unwrap_or(0),
        });
    }

    Ok(RenderReport {
        frames_rendered: total_frames,
        dropped_frames: 0,
        max_frame_us,
        manifest_hash: hash,
    })
}
