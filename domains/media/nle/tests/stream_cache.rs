//! Bounded LRU streaming cache over multi-minute 1080p and 4K edits.

use nle::{
    FrameCache, FrameKey, FrameSource, NleTimeline, ResolutionTier, StreamingPreview,
    dissolve_srgb8,
};
use std::{collections::BTreeMap, sync::Arc};

const FPS: u64 = 24;
const TPS: u64 = 48_000;
const STEP: u64 = TPS / FPS;

/// Deterministic generator: every pixel of (asset, frame) has the same RGB code,
/// so a presented picture identifies exactly which source frame was decoded.
struct Generator {
    frames: BTreeMap<u32, u64>,
    decodes: u64,
}

fn code(asset: u32, frame: u64) -> [u8; 3] {
    [
        (frame % 251) as u8,
        ((frame / 251) % 251) as u8,
        (asset * 40) as u8,
    ]
}

impl FrameSource for Generator {
    fn frame_count(&self, asset_id: u32) -> Option<u64> {
        self.frames.get(&asset_id).copied()
    }
    fn decode(&mut self, asset: u32, frame: u64, w: u32, h: u32) -> Result<Vec<u8>, String> {
        self.decodes += 1;
        let [r, g, b] = code(asset, frame);
        Ok([r, g, b, 255].repeat(w as usize * h as usize))
    }
}

fn key(frame: u64) -> FrameKey {
    FrameKey {
        asset_id: 1,
        tier: ResolutionTier::Full4K,
        frame,
    }
}

#[test]
fn frame_cache_is_true_lru_and_bounded_by_bytes_and_entries() {
    let mut cache = FrameCache::new(3, 100).unwrap();
    for f in 0..3 {
        cache.insert(key(f), Arc::from(vec![f as u8; 30])).unwrap();
    }
    assert_eq!(cache.stats().resident_bytes, 90);
    // Touch 0 so 1 becomes least recently used.
    assert_eq!(cache.get(&key(0)).unwrap()[0], 0);
    cache.insert(key(3), Arc::from(vec![3u8; 30])).unwrap();
    assert!(cache.contains(&key(0)) && !cache.contains(&key(1)));
    assert_eq!(cache.stats().evictions, 1);
    // A 60 byte frame forces two more evictions (2 then 0) to stay under 100 bytes.
    cache.insert(key(4), Arc::from(vec![4u8; 60])).unwrap();
    assert!(!cache.contains(&key(2)) && !cache.contains(&key(0)));
    assert!(cache.contains(&key(3)) && cache.contains(&key(4)));
    assert_eq!(cache.stats().resident_bytes, 90);
    assert!(cache.stats().peak_bytes <= 100);
    assert!(cache.insert(key(9), Arc::from(vec![0u8; 101])).is_err());
    // Replacing an entry does not double count.
    cache.insert(key(4), Arc::from(vec![5u8; 10])).unwrap();
    assert_eq!(cache.stats().resident_bytes, 40);
    cache.invalidate_asset(1);
    assert!(cache.is_empty());
    assert_eq!(cache.stats().resident_bytes, 0);
    assert!(FrameCache::new(0, 1).is_err() && FrameCache::new(1, 0).is_err());
}

#[test]
fn unbounded_byte_budget_does_not_overflow_on_insert() {
    let mut cache = FrameCache::new(2, usize::MAX).unwrap();
    cache.insert(key(0), Arc::from(vec![1u8; 64])).unwrap();
    cache.insert(key(1), Arc::from(vec![2u8; 64])).unwrap();
    // Entry limit still evicts the least recently used frame.
    cache.insert(key(2), Arc::from(vec![3u8; 64])).unwrap();
    assert!(!cache.contains(&key(0)) && cache.contains(&key(1)) && cache.contains(&key(2)));
    assert_eq!(cache.stats().resident_bytes, 128);
    assert_eq!(cache.stats().evictions, 1);
}

fn long_edit(minutes: u64, assets: &[(u32, u64)]) -> NleTimeline {
    let mut edit = NleTimeline::new(TPS, FPS, 4, 64);
    let v1 = edit.add_track("V1").unwrap();
    let mut at = 0;
    let total = minutes * 60 * FPS;
    let mut i = 0;
    while at < total {
        let (asset, frames) = assets[i % assets.len()];
        let len = frames.min(total - at);
        edit.add_clip(v1, asset, at * STEP, len * STEP, 0, frames * STEP)
            .unwrap();
        at += len;
        i += 1;
    }
    assert_eq!(edit.total_duration_ticks(), total * STEP);
    edit
}

#[test]
fn three_minute_1080p_stream_stays_within_budget() {
    let assets = [(1, 1800), (2, 1500), (3, 2000)];
    let edit = long_edit(3, &assets);
    let frames_src = Generator {
        frames: assets.into_iter().collect(),
        decodes: 0,
    };
    let full = (1920, 1080);
    let frame = 1920 * 1080 * 4;
    let budget = 48 * frame;
    let mut preview =
        StreamingPreview::new(frames_src, FPS as u32, full, (960, 540), budget).unwrap();
    let total = 3 * 60 * FPS;
    for i in 0..total {
        let shown = preview
            .seek_frame(&edit, i, ResolutionTier::Full4K)
            .unwrap();
        assert_eq!((shown.width, shown.height), full);
        assert_eq!(shown.rgba.len(), frame);
        let expect = code(shown.sample.asset_id, shown.sample.source_frame);
        assert_eq!(&shown.rgba[..3], &expect);
        assert_eq!(&shown.rgba[frame - 4..frame - 1], &expect);
        let stats = preview.stats();
        assert!(stats.resident_bytes <= budget, "frame {i}: {stats:?}");
        assert!(preview.cache().len() <= 48);
    }
    let stats = preview.stats();
    assert_eq!(stats.misses, total);
    assert_eq!(stats.hits, 0);
    assert_eq!(stats.evictions, total - 48);
    assert_eq!(stats.peak_bytes, budget);
    assert_eq!(preview.source_mut().decodes, total);

    // Looping the last two seconds of playback is served entirely from cache.
    let before = preview.stats();
    for i in total - 48..total {
        preview
            .seek_frame(&edit, i, ResolutionTier::Full4K)
            .unwrap();
    }
    let after = preview.stats();
    assert_eq!(after.hits - before.hits, 48);
    assert_eq!(after.misses, before.misses);
    assert_eq!(preview.source_mut().decodes, total);

    // Scrubbing back to the start misses and evicts, never growing beyond budget.
    preview
        .seek_frame(&edit, 0, ResolutionTier::Full4K)
        .unwrap();
    assert_eq!(preview.stats().misses, total + 1);
    assert!(preview.stats().resident_bytes <= budget);
}

#[test]
fn two_minute_4k_stream_with_proxy_tier_shares_one_budget() {
    let assets = [(1, 1440), (2, 1440)];
    let edit = long_edit(2, &assets);
    let frames_src = Generator {
        frames: assets.into_iter().collect(),
        decodes: 0,
    };
    let full = (3840, 2160);
    let full_bytes = 3840 * 2160 * 4;
    let budget = 6 * full_bytes;
    let mut preview =
        StreamingPreview::new(frames_src, FPS as u32, full, (1280, 720), budget).unwrap();
    let total = 2 * 60 * FPS;
    // Play every 4th frame at 4K, then every frame at the 720p proxy tier.
    for i in (0..total).step_by(4) {
        let shown = preview
            .seek_frame(&edit, i, ResolutionTier::Full4K)
            .unwrap();
        assert_eq!(shown.rgba.len(), full_bytes);
        assert!(preview.stats().resident_bytes <= budget);
    }
    assert!(preview.cache().len() <= 6);
    for i in 0..total {
        let shown = preview
            .seek_frame(&edit, i, ResolutionTier::Proxy720p)
            .unwrap();
        assert_eq!((shown.width, shown.height), (1280, 720));
        assert_eq!(
            &shown.rgba[..3],
            &code(shown.sample.asset_id, shown.sample.source_frame)
        );
        assert!(preview.stats().resident_bytes <= budget);
    }
    // Proxy frames are 1/9 of a 4K frame, so the same budget holds 54 of them.
    assert_eq!(preview.cache().len(), 54);
    assert_eq!(preview.stats().peak_bytes, budget);
}

#[test]
fn streaming_preview_dissolve_matches_linear_light_blend_and_rejects_bad_media() {
    let mut edit = NleTimeline::new(TPS, FPS, 2, 8);
    let v1 = edit.add_track("V1").unwrap();
    let a = edit.add_clip(v1, 1, 0, 48 * STEP, 0, 96 * STEP).unwrap();
    let b = edit
        .add_clip(v1, 2, 48 * STEP, 48 * STEP, 0, 96 * STEP)
        .unwrap();
    edit.set_dissolve(b, 3).unwrap();
    assert!(a < b);
    let frames_src = Generator {
        frames: [(1, 96), (2, 96)].into_iter().collect(),
        decodes: 0,
    };
    let mut preview = StreamingPreview::new(frames_src, 24, (64, 36), (32, 18), 1 << 20).unwrap();
    let shown = preview
        .seek_frame(&edit, 49, ResolutionTier::Full4K)
        .unwrap();
    let out = shown.outgoing.clone().expect("inside dissolve");
    assert_eq!((out.asset_id, out.source_frame), (1, 49));
    assert_eq!((shown.sample.asset_id, shown.sample.source_frame), (2, 1));
    let old = vec![code(1, 49)[0], code(1, 49)[1], code(1, 49)[2], 255];
    let new = vec![code(2, 1)[0], code(2, 1)[1], code(2, 1)[2], 255];
    let expect = dissolve_srgb8(&old, &new, 2.0 / 4.0);
    assert_eq!(&shown.rgba[..4], &expect[..]);
    // The blend is in linear light, so a 50% mix of 0 and 200 is brighter than 100.
    let mid = dissolve_srgb8(&[0, 0, 0, 255], &[200, 200, 200, 255], 0.5);
    assert!(mid[0] > 100 && mid[0] < 200);

    // A source whose length disagrees with the clip is rejected, not shown.
    preview.source_mut().frames.insert(2, 95);
    assert!(
        preview
            .seek_frame(&edit, 60, ResolutionTier::Full4K)
            .is_err()
    );
    // Bad configuration is rejected.
    let frames_src = || Generator {
        frames: BTreeMap::new(),
        decodes: 0,
    };
    assert!(StreamingPreview::new(frames_src(), 24, (1920, 1080), (960, 540), 1000).is_err());
    assert!(StreamingPreview::new(frames_src(), 24, (1920, 1080), (1000, 540), 1 << 30).is_err());
    assert!(StreamingPreview::new(frames_src(), 24, (9000, 4320), (900, 432), 1 << 30).is_err());
    assert!(
        StreamingPreview::new(frames_src(), 30, (64, 36), (32, 18), 1 << 20)
            .unwrap()
            .seek_frame(&edit, 0, ResolutionTier::Full4K)
            .is_err()
    );
}
