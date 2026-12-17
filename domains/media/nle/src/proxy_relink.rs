//! Proxy-to-full media relinking for the streaming preview and renderer.
//!
//! An edit is cut against proxies and finished against full-resolution media.
//! [`ProxyAssetRegistry`] binds each timeline asset to one media variant per
//! [`ResolutionTier`] and is itself a [`FrameSource`], so a
//! [`StreamingPreview`] or [`crate::StreamingRenderPipeline`] picks the right
//! variant from the requested picture size.
//!
//! The registry fails closed: an asset must be declared with its exact frame
//! count before it can be linked, every variant must match that frame count
//! and the registry frame rate, and a request for a tier without bound media
//! is an error. It never substitutes a placeholder picture. Relinking or
//! bumping an asset's source revision drops its cached pictures.

use crate::{
    FrameCache, FrameSource, NleTimeline, ResolutionTier, StreamingPreview, TrackKind,
    cache::{MAX_STREAM_HEIGHT, MAX_STREAM_WIDTH},
};
use std::{collections::BTreeMap, fmt};

/// One encoded rendition of an asset. `media_id` is the caller's handle for the
/// file or stream behind it and is passed back to the [`VariantDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AssetMediaVariant {
    pub media_id: u64,
    pub frame_count: u64,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
}

/// Decodes pictures of a bound media variant. Returns straight sRGB8 RGBA rows of
/// exactly `width * height * 4` bytes, like [`FrameSource::decode`].
pub trait VariantDecoder {
    fn decode_variant(
        &mut self,
        variant: &AssetMediaVariant,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelinkError {
    /// The asset was never declared, so its frame count is unknown.
    UnknownAsset(u32),
    /// A declaration or variant disagrees with the asset's frame count.
    FrameCountMismatch {
        asset_id: u32,
        expected: u64,
        found: u64,
    },
    /// The variant's frame rate differs from the registry's.
    FpsMismatch {
        asset_id: u32,
        expected: u32,
        found: u32,
    },
    /// Variant dimensions are zero, odd, too large, or clash with the other tier.
    InvalidDimensions(u32, &'static str),
    /// The timeline has an unusable frame clock or a clip not on frame boundaries.
    InvalidTimeline(&'static str),
}

impl fmt::Display for RelinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownAsset(id) => write!(f, "asset {id} is not declared"),
            Self::FrameCountMismatch {
                asset_id,
                expected,
                found,
            } => write!(
                f,
                "asset {asset_id} has {found} frames, expected exactly {expected}"
            ),
            Self::FpsMismatch {
                asset_id,
                expected,
                found,
            } => write!(
                f,
                "asset {asset_id} runs at {found} fps, expected {expected}"
            ),
            Self::InvalidDimensions(id, why) => write!(f, "asset {id} dimensions: {why}"),
            Self::InvalidTimeline(why) => write!(f, "timeline: {why}"),
        }
    }
}

impl std::error::Error for RelinkError {}

/// Result of a successful relink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelinkReport {
    pub asset_id: u32,
    pub tier: ResolutionTier,
    /// The variant that was bound to this tier before, if any.
    pub previous: Option<AssetMediaVariant>,
    /// Source revision after the relink. Every relink bumps it.
    pub revision: u64,
    /// Cached pictures of the asset that were dropped.
    pub invalidated_frames: usize,
}

#[derive(Debug, Clone, Default)]
struct Binding {
    frame_count: u64,
    revision: u64,
    full: Option<AssetMediaVariant>,
    proxy: Option<AssetMediaVariant>,
}

impl Binding {
    fn slot(&mut self, tier: ResolutionTier) -> &mut Option<AssetMediaVariant> {
        match tier {
            ResolutionTier::Full4K => &mut self.full,
            ResolutionTier::Proxy720p => &mut self.proxy,
        }
    }

    fn get(&self, tier: ResolutionTier) -> Option<&AssetMediaVariant> {
        match tier {
            ResolutionTier::Full4K => self.full.as_ref(),
            ResolutionTier::Proxy720p => self.proxy.as_ref(),
        }
    }
}

fn other(tier: ResolutionTier) -> ResolutionTier {
    match tier {
        ResolutionTier::Full4K => ResolutionTier::Proxy720p,
        ResolutionTier::Proxy720p => ResolutionTier::Full4K,
    }
}

/// [`ProxyAssetRegistry::declare_asset`] against an asset map.
fn declare_into(
    assets: &mut BTreeMap<u32, Binding>,
    asset_id: u32,
    frame_count: u64,
) -> Result<(), RelinkError> {
    if frame_count == 0 {
        return Err(RelinkError::FrameCountMismatch {
            asset_id,
            expected: 1,
            found: 0,
        });
    }
    match assets.get(&asset_id) {
        Some(b) if b.frame_count != frame_count => Err(RelinkError::FrameCountMismatch {
            asset_id,
            expected: b.frame_count,
            found: frame_count,
        }),
        Some(_) => Ok(()),
        None => {
            assets.insert(
                asset_id,
                Binding {
                    frame_count,
                    ..Binding::default()
                },
            );
            Ok(())
        }
    }
}

/// Count the cached pictures of `asset_id`, drop them, and return the count.
fn invalidate(cache: &mut FrameCache, asset_id: u32) -> usize {
    let before = cache.len();
    cache.invalidate_asset(asset_id);
    before - cache.len()
}

/// Per-asset proxy and full media bindings with revision stamps.
pub struct ProxyAssetRegistry<D> {
    decoder: D,
    fps: u32,
    assets: BTreeMap<u32, Binding>,
}

impl<D: VariantDecoder> ProxyAssetRegistry<D> {
    pub fn new(decoder: D, fps: u32) -> Result<Self, RelinkError> {
        if !(1..=240).contains(&fps) {
            return Err(RelinkError::InvalidTimeline("frame rate outside 1..=240"));
        }
        Ok(Self {
            decoder,
            fps,
            assets: BTreeMap::new(),
        })
    }

    #[must_use]
    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn decoder_mut(&mut self) -> &mut D {
        &mut self.decoder
    }

    /// Declare an asset and its exact source frame count. Declaring a known
    /// asset again with the same count is a no-op; a different count is refused.
    pub fn declare_asset(&mut self, asset_id: u32, frame_count: u64) -> Result<(), RelinkError> {
        declare_into(&mut self.assets, asset_id, frame_count)
    }

    /// Declare every asset used on the edit's video tracks, with frame counts
    /// taken from the clips' source lengths. Clips sharing an asset must agree.
    pub fn declare_from_timeline(&mut self, edit: &NleTimeline) -> Result<(), RelinkError> {
        let state = edit.state();
        if state.fps != u64::from(self.fps) {
            return Err(RelinkError::InvalidTimeline(
                "timeline and registry frame rates differ",
            ));
        }
        let step = state
            .frame_ticks()
            .ok_or(RelinkError::InvalidTimeline("invalid frame clock"))?;
        // Validate every clip against a scratch copy so a failure leaves the
        // registry unchanged.
        let mut assets = self.assets.clone();
        for clip in state.clips.values() {
            if state.track_kind(clip.track_id) != Some(TrackKind::Video) {
                continue;
            }
            if !clip.source_total_ticks.is_multiple_of(step) {
                return Err(RelinkError::InvalidTimeline(
                    "source length not a whole number of frames",
                ));
            }
            declare_into(&mut assets, clip.asset_id, clip.source_total_ticks / step)?;
        }
        self.assets = assets;
        Ok(())
    }

    /// Bind `variant` as the `tier` media of `asset_id`, replacing any previous
    /// binding, bumping the source revision and dropping the asset's cached
    /// pictures from `cache`. Nothing changes when validation fails.
    pub fn relink_tier(
        &mut self,
        asset_id: u32,
        tier: ResolutionTier,
        variant: AssetMediaVariant,
        cache: &mut FrameCache,
    ) -> Result<RelinkReport, RelinkError> {
        let fps = self.fps;
        let binding = self
            .assets
            .get_mut(&asset_id)
            .ok_or(RelinkError::UnknownAsset(asset_id))?;
        if variant.frame_count != binding.frame_count {
            return Err(RelinkError::FrameCountMismatch {
                asset_id,
                expected: binding.frame_count,
                found: variant.frame_count,
            });
        }
        if variant.fps != fps {
            return Err(RelinkError::FpsMismatch {
                asset_id,
                expected: fps,
                found: variant.fps,
            });
        }
        let (w, h) = (variant.width, variant.height);
        if !(16..=MAX_STREAM_WIDTH).contains(&w)
            || !(16..=MAX_STREAM_HEIGHT).contains(&h)
            || !w.is_multiple_of(2)
            || !h.is_multiple_of(2)
        {
            return Err(RelinkError::InvalidDimensions(
                asset_id,
                "must be even and within 16x16..=8192x4320",
            ));
        }
        if let Some(o) = binding.get(other(tier)) {
            let (full, proxy) = match tier {
                ResolutionTier::Full4K => ((w, h), (o.width, o.height)),
                ResolutionTier::Proxy720p => ((o.width, o.height), (w, h)),
            };
            if proxy.0 >= full.0 || proxy.1 >= full.1 {
                return Err(RelinkError::InvalidDimensions(
                    asset_id,
                    "proxy must be smaller than full media",
                ));
            }
            if u64::from(proxy.0) * u64::from(full.1) != u64::from(proxy.1) * u64::from(full.0) {
                return Err(RelinkError::InvalidDimensions(
                    asset_id,
                    "proxy and full media differ in aspect ratio",
                ));
            }
        }
        let previous = binding.slot(tier).replace(variant);
        binding.revision += 1;
        let revision = binding.revision;
        Ok(RelinkReport {
            asset_id,
            tier,
            previous,
            revision,
            invalidated_frames: invalidate(cache, asset_id),
        })
    }

    /// Mark the media behind an asset as changed on disk (for example a
    /// regenerated proxy): bump the revision and drop its cached pictures.
    pub fn bump_revision(
        &mut self,
        asset_id: u32,
        cache: &mut FrameCache,
    ) -> Result<u64, RelinkError> {
        let binding = self
            .assets
            .get_mut(&asset_id)
            .ok_or(RelinkError::UnknownAsset(asset_id))?;
        binding.revision += 1;
        let revision = binding.revision;
        invalidate(cache, asset_id);
        Ok(revision)
    }

    #[must_use]
    pub fn revision(&self, asset_id: u32) -> Option<u64> {
        self.assets.get(&asset_id).map(|b| b.revision)
    }

    #[must_use]
    pub fn variant(&self, asset_id: u32, tier: ResolutionTier) -> Option<AssetMediaVariant> {
        self.assets.get(&asset_id)?.get(tier).copied()
    }

    /// Whether any asset tier is bound to `media_id`.
    #[must_use]
    pub fn binds_media(&self, media_id: u64) -> bool {
        self.assets.values().any(|b| {
            [b.full, b.proxy]
                .iter()
                .flatten()
                .any(|v| v.media_id == media_id)
        })
    }

    /// Declared assets that lack media at `tier`, in id order. Empty means a
    /// render at that tier will not fail for want of media.
    #[must_use]
    pub fn missing(&self, tier: ResolutionTier) -> Vec<u32> {
        self.assets
            .iter()
            .filter(|(_, b)| b.get(tier).is_none())
            .map(|(&id, _)| id)
            .collect()
    }
}

impl<D: VariantDecoder> FrameSource for ProxyAssetRegistry<D> {
    fn frame_count(&self, asset_id: u32) -> Option<u64> {
        self.assets.get(&asset_id).map(|b| b.frame_count)
    }

    /// Picks the variant whose size equals the requested size. A request that
    /// matches no bound variant fails; no other variant is scaled in its place.
    fn decode(
        &mut self,
        asset_id: u32,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        let binding = self
            .assets
            .get(&asset_id)
            .ok_or_else(|| RelinkError::UnknownAsset(asset_id).to_string())?;
        let variant = [binding.full, binding.proxy]
            .into_iter()
            .flatten()
            .find(|v| (v.width, v.height) == (width, height))
            .ok_or_else(|| format!("asset {asset_id} has no media bound at {width}x{height}"))?;
        if frame >= variant.frame_count {
            return Err(format!("asset {asset_id} frame {frame} out of range"));
        }
        self.decoder.decode_variant(&variant, frame, width, height)
    }

    /// Serves only the media bound at `tier`, and only at its bound size. An
    /// unbound tier fails even when the other tier has media of that size.
    fn decode_tier(
        &mut self,
        asset_id: u32,
        tier: ResolutionTier,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        let binding = self
            .assets
            .get(&asset_id)
            .ok_or_else(|| RelinkError::UnknownAsset(asset_id).to_string())?;
        let variant = *binding
            .get(tier)
            .filter(|v| (v.width, v.height) == (width, height))
            .ok_or_else(|| {
                format!("asset {asset_id} has no media bound at {width}x{height} for {tier:?}")
            })?;
        if frame >= variant.frame_count {
            return Err(format!("asset {asset_id} frame {frame} out of range"));
        }
        self.decoder.decode_variant(&variant, frame, width, height)
    }
}

impl<D: VariantDecoder> StreamingPreview<ProxyAssetRegistry<D>> {
    /// [`ProxyAssetRegistry::relink_tier`] against this preview's cache. The
    /// variant size must equal the preview size of `tier`.
    pub fn relink_tier(
        &mut self,
        asset_id: u32,
        tier: ResolutionTier,
        variant: AssetMediaVariant,
    ) -> Result<RelinkReport, RelinkError> {
        if (variant.width, variant.height) != self.size(tier) {
            return Err(RelinkError::InvalidDimensions(
                asset_id,
                "variant size differs from the preview size of its tier",
            ));
        }
        let (registry, cache) = self.source_and_cache_mut();
        registry.relink_tier(asset_id, tier, variant, cache)
    }

    /// [`ProxyAssetRegistry::bump_revision`] against this preview's cache.
    pub fn bump_revision(&mut self, asset_id: u32) -> Result<u64, RelinkError> {
        let (registry, cache) = self.source_and_cache_mut();
        registry.bump_revision(asset_id, cache)
    }
}
