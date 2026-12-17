//! Bounded LRU streaming frame cache and codec-agnostic streaming preview.
//!
//! The legacy [`crate::Preview`] (1280x720, 16 frames) and [`crate::MovieQueue`]
//! (512 MiB decoded reels) keep their caps. This module is a separate path for
//! long 1080p/4K sequences: frames are pulled on demand from a [`FrameSource`]
//! and held in a cache bounded by both entry count and resident bytes, so a
//! multi-minute stream never holds more than the configured budget.

use crate::{NleTimeline, ResolutionTier, ResolvedSample, TransitionKind};
use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

/// Largest supported streaming frame edge (8K DCI width, 4320p height).
pub const MAX_STREAM_WIDTH: u32 = 8192;
pub const MAX_STREAM_HEIGHT: u32 = 4320;

/// Cache key: one decoded source frame of one asset at one resolution tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameKey {
    pub asset_id: u32,
    pub tier: ResolutionTier,
    pub frame: u64,
}

/// Counters for [`FrameCache`]. `resident_bytes` and `peak_bytes` are payload bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub resident_bytes: usize,
    pub peak_bytes: usize,
}

/// Least-recently-used frame cache bounded by entry count and payload bytes.
pub struct FrameCache {
    max_entries: usize,
    max_bytes: usize,
    entries: HashMap<FrameKey, (u64, Arc<[u8]>)>,
    order: BTreeMap<u64, FrameKey>,
    clock: u64,
    stats: StreamCacheStats,
}

impl FrameCache {
    /// Both limits must be non-zero.
    pub fn new(max_entries: usize, max_bytes: usize) -> Result<Self, String> {
        if max_entries == 0 || max_bytes == 0 {
            return Err("frame cache needs non-zero entry and byte limits".into());
        }
        Ok(Self {
            max_entries,
            max_bytes,
            entries: HashMap::new(),
            order: BTreeMap::new(),
            clock: 0,
            stats: StreamCacheStats::default(),
        })
    }

    #[must_use]
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn stats(&self) -> StreamCacheStats {
        self.stats
    }

    #[must_use]
    pub fn contains(&self, key: &FrameKey) -> bool {
        self.entries.contains_key(key)
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Look up a frame and mark it most recently used. Counts a hit or a miss.
    pub fn get(&mut self, key: &FrameKey) -> Option<Arc<[u8]>> {
        let stamp = self.tick();
        let Some((old, pixels)) = self.entries.get_mut(key) else {
            self.stats.misses += 1;
            return None;
        };
        self.order.remove(old);
        *old = stamp;
        self.order.insert(stamp, *key);
        self.stats.hits += 1;
        Some(pixels.clone())
    }

    fn remove(&mut self, key: &FrameKey) -> Option<Arc<[u8]>> {
        let (stamp, pixels) = self.entries.remove(key)?;
        self.order.remove(&stamp);
        self.stats.resident_bytes -= pixels.len();
        Some(pixels)
    }

    /// Insert or replace a frame, evicting least recently used entries until both
    /// limits hold. A payload larger than the byte budget is rejected.
    pub fn insert(&mut self, key: FrameKey, pixels: Arc<[u8]>) -> Result<(), String> {
        if pixels.len() > self.max_bytes {
            return Err("frame larger than cache byte budget".into());
        }
        self.remove(&key);
        while self.entries.len() >= self.max_entries
            || self.stats.resident_bytes > self.max_bytes - pixels.len()
        {
            let (_, oldest) = self.order.pop_first().expect("non-empty while over budget");
            let (_, evicted) = self.entries.remove(&oldest).expect("ordered entry");
            self.stats.resident_bytes -= evicted.len();
            self.stats.evictions += 1;
        }
        let stamp = self.tick();
        self.stats.resident_bytes += pixels.len();
        self.stats.peak_bytes = self.stats.peak_bytes.max(self.stats.resident_bytes);
        self.order.insert(stamp, key);
        self.entries.insert(key, (stamp, pixels));
        Ok(())
    }

    /// Return a cached frame or load, insert and return it.
    pub fn get_or_load(
        &mut self,
        key: FrameKey,
        load: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<Arc<[u8]>, String> {
        if let Some(hit) = self.get(&key) {
            return Ok(hit);
        }
        let pixels = Arc::<[u8]>::from(load()?);
        self.insert(key, pixels.clone())?;
        Ok(pixels)
    }

    /// Drop every frame of `asset_id`, for example after a relink or replacement.
    pub fn invalidate_asset(&mut self, asset_id: u32) {
        let keys: Vec<_> = self
            .entries
            .keys()
            .filter(|k| k.asset_id == asset_id)
            .copied()
            .collect();
        for key in keys {
            self.remove(&key);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.stats.resident_bytes = 0;
    }
}

/// Decoder-agnostic picture provider. Implementations return straight sRGB8
/// RGBA rows of exactly `width * height * 4` bytes. Hardware or software video
/// decoders plug in here without the cache knowing about codecs.
pub trait FrameSource {
    /// Number of source frames of `asset_id`, or `None` when the asset is unknown.
    fn frame_count(&self, asset_id: u32) -> Option<u64>;
    fn decode(
        &mut self,
        asset_id: u32,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String>;

    /// Decode `frame` for the `tier` picture of a [`StreamingPreview`]. The
    /// default ignores the tier and calls [`FrameSource::decode`]; sources that
    /// bind media per tier override it so a request never falls back to media
    /// of another tier.
    fn decode_tier(
        &mut self,
        asset_id: u32,
        tier: ResolutionTier,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        let _ = tier;
        self.decode(asset_id, frame, width, height)
    }
}

/// One presented frame of a [`StreamingPreview`].
#[derive(Debug, Clone, PartialEq)]
pub struct StreamFrame {
    pub sample: ResolvedSample,
    pub outgoing: Option<ResolvedSample>,
    pub width: u32,
    pub height: u32,
    /// Straight sRGB8 RGBA, row major.
    pub rgba: Arc<[u8]>,
}

/// Timeline preview over a bounded [`FrameCache`], for long and high-resolution edits.
pub struct StreamingPreview<S: FrameSource> {
    source: S,
    fps: u32,
    sizes: [(u32, u32); 2],
    cache: FrameCache,
}

fn tier_index(tier: ResolutionTier) -> usize {
    usize::from(tier == ResolutionTier::Proxy720p)
}

fn frame_bytes((w, h): (u32, u32)) -> usize {
    w as usize * h as usize * 4
}

impl<S: FrameSource> StreamingPreview<S> {
    /// Even full and proxy dimensions from 16x16 up to 8192x4320, same aspect,
    /// proxy no larger than full. The cache holds at most `max_bytes` of decoded
    /// pictures and must fit at least one full-resolution frame.
    pub fn new(
        source: S,
        fps: u32,
        full: (u32, u32),
        proxy: (u32, u32),
        max_bytes: usize,
    ) -> Result<Self, String> {
        let sizes = [full, proxy];
        if !(1..=240).contains(&fps)
            || !sizes.iter().all(|&(w, h)| {
                (16..=MAX_STREAM_WIDTH).contains(&w)
                    && (16..=MAX_STREAM_HEIGHT).contains(&h)
                    && w.is_multiple_of(2)
                    && h.is_multiple_of(2)
            })
            || proxy.0 > full.0
            || u64::from(proxy.0) * u64::from(full.1) != u64::from(proxy.1) * u64::from(full.0)
        {
            return Err("invalid streaming preview clock or dimensions".into());
        }
        let largest = frame_bytes(full);
        if max_bytes < largest {
            return Err("cache budget below one full-resolution frame".into());
        }
        let cache = FrameCache::new(max_bytes / frame_bytes(proxy), max_bytes)?;
        Ok(Self {
            source,
            fps,
            sizes,
            cache,
        })
    }

    #[must_use]
    pub fn cache(&self) -> &FrameCache {
        &self.cache
    }

    #[must_use]
    pub fn stats(&self) -> StreamCacheStats {
        self.cache.stats()
    }

    /// Frame rate the preview was built for; edits must match it.
    #[must_use]
    pub fn fps(&self) -> u32 {
        self.fps
    }

    #[must_use]
    pub fn size(&self, tier: ResolutionTier) -> (u32, u32) {
        self.sizes[tier_index(tier)]
    }

    pub fn source_mut(&mut self) -> &mut S {
        &mut self.source
    }

    /// Replace the media behind an asset. Cached pictures of it are dropped.
    pub fn invalidate_asset(&mut self, asset_id: u32) {
        self.cache.invalidate_asset(asset_id);
    }

    fn read(
        &mut self,
        edit: &NleTimeline,
        sample: &ResolvedSample,
        tier: ResolutionTier,
        step: u64,
    ) -> Result<Arc<[u8]>, String> {
        let total = edit
            .state()
            .clips
            .get(&sample.clip_id)
            .ok_or("missing clip")?
            .source_total_ticks;
        let frames = self
            .source
            .frame_count(sample.asset_id)
            .ok_or("unbound asset")?;
        if Some(total) != step.checked_mul(frames) || sample.source_frame >= frames {
            return Err("clip source duration mismatch".into());
        }
        let (w, h) = self.size(tier);
        let key = FrameKey {
            asset_id: sample.asset_id,
            tier,
            frame: sample.source_frame,
        };
        let source = &mut self.source;
        self.cache.get_or_load(key, || {
            let px = source.decode_tier(sample.asset_id, tier, sample.source_frame, w, h)?;
            if px.len() != frame_bytes((w, h)) {
                return Err("decoded frame has wrong size".into());
            }
            Ok(px)
        })
    }

    pub(crate) fn source_and_cache_mut(&mut self) -> (&mut S, &mut FrameCache) {
        (&mut self.source, &mut self.cache)
    }

    /// Present the frame at a timeline tick. Dissolves blend in linear light like
    /// [`crate::Preview`]; dips and wipes follow [`compose_transition_srgb8`].
    pub fn seek_tick(
        &mut self,
        edit: &NleTimeline,
        tick: u64,
        tier: ResolutionTier,
    ) -> Result<StreamFrame, String> {
        let state = edit.state();
        if state.fps != u64::from(self.fps) {
            return Err("timeline and preview frame rates differ".into());
        }
        let step = state.frame_ticks().ok_or("invalid timeline clock")?;
        let tick = tick / step * step;
        let [full, proxy] = self.sizes.map(|(w, h)| (w as usize, h as usize));
        let mix = edit
            .resolve_mix_at_tick(tick, tier, full, proxy)
            .ok_or("no active picture")?;
        let incoming = self.read(edit, &mix.incoming, tier, step)?;
        let rgba = match &mix.outgoing {
            None => incoming,
            Some(old) => {
                let outgoing = self.read(edit, old, tier, step)?;
                let (w, _) = self.size(tier);
                Arc::from(compose_transition_srgb8(
                    state.transition_kind(mix.incoming.clip_id),
                    &outgoing,
                    &incoming,
                    w,
                    mix.incoming_weight as f32,
                )?)
            }
        };
        let (width, height) = self.size(tier);
        Ok(StreamFrame {
            sample: mix.incoming,
            outgoing: mix.outgoing,
            width,
            height,
            rgba,
        })
    }

    /// Present the `index`th output frame of the edit.
    pub fn seek_frame(
        &mut self,
        edit: &NleTimeline,
        index: u64,
        tier: ResolutionTier,
    ) -> Result<StreamFrame, String> {
        let step = edit.state().frame_ticks().ok_or("invalid timeline clock")?;
        self.seek_tick(edit, index.checked_mul(step).ok_or("seek overflow")?, tier)
    }
}

/// Linear-light blend of straight sRGB8 RGBA pictures. Alpha follows the incoming picture.
#[must_use]
pub fn dissolve_srgb8(outgoing: &[u8], incoming: &[u8], incoming_weight: f32) -> Vec<u8> {
    let w = incoming_weight.clamp(0.0, 1.0);
    let lut: [f32; 256] = std::array::from_fn(|v| srgb_to_linear_f32(v as f32 / 255.));
    let mut out = incoming.to_vec();
    for (dst, src) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(outgoing.as_chunks::<4>().0)
    {
        for c in 0..3 {
            dst[c] = linear_to_srgb_u8(
                lut[usize::from(src[c])] * (1. - w) + lut[usize::from(dst[c])] * w,
            );
        }
    }
    out
}

/// Compose one transition frame of straight sRGB8 RGBA pictures `width` pixels
/// wide. `incoming_weight` is the timeline's [`crate::VideoMix::incoming_weight`].
///
/// * [`TransitionKind::CrossDissolve`] equals [`dissolve_srgb8`].
/// * [`TransitionKind::DipToBlack`] scales the outgoing picture by `1 - 2w` for
///   `w < 0.5` and the incoming picture by `2w - 1` from `w >= 0.5`, in linear
///   light, so the frame at `w == 0.5` is exactly black. Alpha follows the
///   picture that is showing.
/// * [`TransitionKind::HorizontalWipe`] shows incoming pixels in columns
///   `x < round(w * width)` and outgoing pixels elsewhere, so the split moves
///   monotonically left to right as the weight rises.
pub fn compose_transition_srgb8(
    kind: TransitionKind,
    outgoing: &[u8],
    incoming: &[u8],
    width: u32,
    incoming_weight: f32,
) -> Result<Vec<u8>, String> {
    let row = (width as usize).checked_mul(4).unwrap_or(0);
    if outgoing.len() != incoming.len()
        || row == 0
        || incoming.is_empty()
        || !incoming.len().is_multiple_of(row)
    {
        return Err("transition pictures differ in size or width".into());
    }
    if incoming_weight.is_nan() {
        return Err("transition weight is not a number".into());
    }
    let w = incoming_weight.clamp(0.0, 1.0);
    Ok(match kind {
        TransitionKind::CrossDissolve => dissolve_srgb8(outgoing, incoming, w),
        TransitionKind::DipToBlack => {
            let (picture, gain) = if w < 0.5 {
                (outgoing, 1.0 - 2.0 * w)
            } else {
                (incoming, 2.0 * w - 1.0)
            };
            let lut: [u8; 256] = std::array::from_fn(|v| {
                linear_to_srgb_u8(srgb_to_linear_f32(v as f32 / 255.) * gain)
            });
            let mut out = picture.to_vec();
            for px in out.as_chunks_mut::<4>().0 {
                for c in &mut px[..3] {
                    *c = lut[usize::from(*c)];
                }
            }
            out
        }
        TransitionKind::HorizontalWipe => {
            let split = wipe_split_column(width, w) as usize * 4;
            let mut out = outgoing.to_vec();
            for (dst, src) in out.chunks_exact_mut(row).zip(incoming.chunks_exact(row)) {
                dst[..split].copy_from_slice(&src[..split]);
            }
            out
        }
    })
}

/// First column still showing the outgoing picture during a horizontal wipe.
#[must_use]
pub fn wipe_split_column(width: u32, incoming_weight: f32) -> u32 {
    let w = incoming_weight.clamp(0.0, 1.0);
    ((f64::from(w) * f64::from(width)).round() as u32).min(width)
}
