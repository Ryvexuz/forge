//! Short-form picture preview. Decoded source cache entries are never edit results.
//! A seek re-resolves the timeline, including trims, undo, overlays and dissolves.
pub(crate) mod media;

use crate::{NleTimeline, ResolutionTier, ResolvedSample};
use ::timeline::time::{Rate, Time};
use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    sync::Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewFrame {
    pub sample: ResolvedSample,
    pub outgoing: Option<ResolvedSample>,
    /// Straight sRGB8 RGBA, row major. The SDR movie sources are opaque.
    pub rgba: Vec<u8>,
}

struct Entry {
    hash: String,
    tier: ResolutionTier,
    frame: u64,
    pixels: Arc<[u8]>,
}

pub struct Preview {
    fps: u32,
    sizes: [(u32, u32); 2],
    capacity: usize,
    media: BTreeMap<u32, [media::Source; 2]>,
    cache: VecDeque<Entry>,
    stats: CacheStats,
}

impl Preview {
    /// Set actual full and proxy dimensions. The legacy enum labels identify
    /// tiers only. This short preview supports at most 1280x720 and 16 cached frames.
    pub fn new(
        fps: u32,
        full: (u32, u32),
        proxy: (u32, u32),
        capacity: usize,
    ) -> Result<Self, String> {
        let sizes = [full, proxy];
        if !(1..=120).contains(&fps)
            || Rate::new(i64::from(fps), 1).is_err()
            || !(1..=16).contains(&capacity)
            || !sizes.iter().all(|&(w, h)| {
                (16..=1280).contains(&w) && (16..=720).contains(&h) && w % 2 == 0 && h % 2 == 0
            })
            || proxy.0 >= full.0
            || proxy.0 * full.1 != proxy.1 * full.0
        {
            return Err("invalid preview clock, dimensions or cache capacity".into());
        }
        Ok(Self {
            fps,
            sizes,
            capacity,
            media: BTreeMap::new(),
            cache: VecDeque::new(),
            stats: CacheStats::default(),
        })
    }

    /// Attach or explicitly replace a tagged CFR H.264 source and its preview.
    /// Verify every PTS and compare each pair at 8x8 before changing the edit.
    pub fn bind(&mut self, asset_id: u32, full: &Path, proxy: &Path) -> Result<(), String> {
        let pair = media::pair([full, proxy], self.sizes, self.fps)?;
        if let Some(old) = self.media.insert(asset_id, pair) {
            self.cache
                .retain(|e| old.iter().all(|src| src.hash != e.hash));
        }
        Ok(())
    }

    /// A move or rename must retain the exact bytes of the original proxy.
    pub fn relink_proxy(&mut self, asset_id: u32, path: &Path) -> Result<(), String> {
        self.media.get_mut(&asset_id).ok_or("unbound asset")?[1].relink(path)
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    fn read(
        &mut self,
        sample: &ResolvedSample,
        tier: ResolutionTier,
        total_ticks: u64,
        step: u64,
    ) -> Result<Arc<[u8]>, String> {
        let src = &self.media.get(&sample.asset_id).ok_or("unbound asset")?
            [usize::from(tier == ResolutionTier::Proxy720p)];
        if Some(total_ticks) != step.checked_mul(src.frames as u64)
            || sample.source_frame >= src.frames as u64
        {
            return Err("clip source duration mismatch".into());
        }
        // Check even on a hit. A missing/replaced movie must not be concealed by a stale thumbnail.
        src.verify()?;
        if let Some(i) = self
            .cache
            .iter()
            .position(|e| e.hash == src.hash && e.tier == tier && e.frame == sample.source_frame)
        {
            let entry = self.cache.remove(i).unwrap();
            let pixels = entry.pixels.clone();
            self.cache.push_back(entry);
            self.stats.hits += 1;
            return Ok(pixels);
        }
        let pixels = Arc::<[u8]>::from(src.rgba(sample.source_frame)?);
        self.stats.misses += 1;
        if self.cache.len() == self.capacity {
            self.cache.pop_front();
            self.stats.evictions += 1;
        }
        self.cache.push_back(Entry {
            hash: src.hash.clone(),
            tier,
            frame: sample.source_frame,
            pixels: pixels.clone(),
        });
        Ok(pixels)
    }

    /// Present the video frame containing the requested common-clock tick.
    /// Gaps, unavailable links and inconsistent clocks are errors.
    pub fn seek(
        &mut self,
        edit: &NleTimeline,
        at: Time,
        tier: ResolutionTier,
    ) -> Result<PreviewFrame, String> {
        let state = edit.state();
        if at.0 < 0 || state.fps != u64::from(self.fps) {
            return Err("invalid seek time or frame rate".into());
        }
        let step = state.frame_ticks().ok_or("invalid timeline clock")?;
        let rate = Rate::new(i64::from(self.fps), 1).map_err(|_| "invalid preview rate")?;
        let frame = at.to_frames(rate).map_err(|_| "invalid seek time")? as u64;
        let tick = frame.checked_mul(step).ok_or("seek overflow")?;
        let [full, proxy] = self.sizes.map(|(w, h)| (w as usize, h as usize));
        let mix = edit
            .resolve_mix_at_tick(tick, tier, full, proxy)
            .ok_or("no active picture")?;
        let mut read = |s: &ResolvedSample| {
            self.read(s, tier, state.clips[&s.clip_id].source_total_ticks, step)
        };
        let mut rgba = read(&mix.incoming)?.to_vec();
        if let Some(ref old) = mix.outgoing {
            let outgoing = read(old)?;
            let w = mix.incoming_weight as f32;
            let linear = |v: u8| srgb_to_linear_f32(f32::from(v) / 255.);
            for (dst, src) in rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(outgoing.as_chunks::<4>().0)
            {
                for c in 0..3 {
                    dst[c] = linear_to_srgb_u8(linear(src[c]) * (1. - w) + linear(dst[c]) * w);
                }
            }
        }
        Ok(PreviewFrame {
            sample: mix.incoming,
            outgoing: mix.outgoing,
            rgba,
        })
    }
}
