//! Streaming render pipeline, proxy-to-full relinking and dip/wipe transitions.

use nle::{
    AssetMediaVariant, AudioMixer, Fade, FadeCurve, FrameAudioSink, FrameCache, FrameSource,
    NleTimeline, ProxyAssetRegistry, RelinkError, RenderedFrame, ResolutionTier, StereoF32,
    StreamingPreview, StreamingRenderPipeline, TrackKind, TransitionKind, VariantDecoder,
    compose_transition_srgb8, dissolve_srgb8, wipe_split_column,
};
use std::{collections::BTreeMap, sync::Arc, thread, time::Duration};

const FPS: u64 = 24;
/// 44.1 kHz * 16: a frame is 29 400 ticks and a sample is 16 ticks.
const TPS: u64 = 705_600;
const STEP: u64 = TPS / FPS;
const RATE: u32 = 44_100;

/// Every pixel of (media, frame) carries the same code, so a delivered picture
/// identifies exactly which media and frame were decoded.
fn code(media: u64, frame: u64) -> [u8; 4] {
    [
        (frame % 251) as u8,
        ((frame / 251) % 251) as u8,
        (media * 37 % 256) as u8,
        255,
    ]
}

/// Plain frame source keyed by asset id.
struct Plain {
    frames: BTreeMap<u32, u64>,
}

impl FrameSource for Plain {
    fn frame_count(&self, asset_id: u32) -> Option<u64> {
        self.frames.get(&asset_id).copied()
    }
    fn decode(&mut self, asset: u32, frame: u64, w: u32, h: u32) -> Result<Vec<u8>, String> {
        Ok(code(u64::from(asset), frame).repeat(w as usize * h as usize))
    }
}

/// Variant decoder keyed by media id; counts decodes per media.
#[derive(Default)]
struct Media {
    decodes: BTreeMap<u64, u64>,
    delay: Option<Duration>,
}

impl VariantDecoder for Media {
    fn decode_variant(
        &mut self,
        v: &AssetMediaVariant,
        frame: u64,
        w: u32,
        h: u32,
    ) -> Result<Vec<u8>, String> {
        assert_eq!((v.width, v.height), (w, h));
        *self.decodes.entry(v.media_id).or_default() += 1;
        if let Some(d) = self.delay {
            thread::sleep(d);
        }
        Ok(code(v.media_id, frame).repeat(w as usize * h as usize))
    }
}

/// Records everything; optionally keeps pictures.
#[derive(Default)]
struct Recorder {
    keep_pixels: bool,
    pixels: Vec<Vec<u8>>,
    sizes: Vec<(u32, u32)>,
    first_px: Vec<[u8; 4]>,
    transitions: Vec<Option<TransitionKind>>,
    gaps: Vec<bool>,
    audio_first: Vec<u64>,
    audio: Vec<StereoF32>,
}

impl FrameAudioSink for Recorder {
    fn write_frame(&mut self, f: &RenderedFrame<'_>) -> Result<(), String> {
        assert_eq!(f.index, self.sizes.len() as u64, "frames arrive in order");
        assert_eq!(f.rgba.len(), f.width as usize * f.height as usize * 4);
        let first: [u8; 4] = f.rgba[..4].try_into().unwrap();
        let last: [u8; 4] = f.rgba[f.rgba.len() - 4..].try_into().unwrap();
        if f.transition.is_none() {
            assert_eq!(first, last, "uniform picture outside transitions");
        }
        if self.keep_pixels {
            self.pixels.push(f.rgba.to_vec());
        }
        self.sizes.push((f.width, f.height));
        self.first_px.push(first);
        self.transitions.push(f.transition);
        self.gaps.push(f.incoming.is_none());
        assert_eq!(f.audio_first_sample, self.audio.len() as u64);
        self.audio_first.push(f.audio_first_sample);
        self.audio.extend_from_slice(f.audio);
        Ok(())
    }
}

fn px(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = (y as usize * width as usize + x as usize) * 4;
    rgba[i..i + 4].try_into().unwrap()
}

#[test]
fn transition_kinds_default_to_dissolve_and_survive_undo() {
    let mut tl = NleTimeline::new(TPS, FPS, 4, 16);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 1, 0, 10 * STEP, 0, 20 * STEP).unwrap();
    let b = tl
        .add_clip(v, 2, 10 * STEP, 10 * STEP, 0, 20 * STEP)
        .unwrap();
    assert_eq!(tl.transition(b), None);
    tl.set_dissolve(b, 3).unwrap();
    assert_eq!(tl.transition(b), Some((TransitionKind::CrossDissolve, 3)));
    tl.set_transition(b, 5, TransitionKind::HorizontalWipe)
        .unwrap();
    assert_eq!(tl.transition(b), Some((TransitionKind::HorizontalWipe, 5)));
    tl.undo().unwrap();
    assert_eq!(tl.transition(b), Some((TransitionKind::CrossDissolve, 3)));
    tl.redo().unwrap();
    assert_eq!(
        tl.state().transition_kind(b),
        TransitionKind::HorizontalWipe
    );
    // set_dissolve keeps its meaning: it always places a cross dissolve.
    tl.set_dissolve(b, 2).unwrap();
    assert_eq!(tl.transition(b), Some((TransitionKind::CrossDissolve, 2)));
    tl.set_transition(b, 4, TransitionKind::DipToBlack).unwrap();
    // Same handle rules as dissolves: 11 frames exceed the outgoing handle.
    assert!(
        tl.set_transition(b, 11, TransitionKind::DipToBlack)
            .is_err()
    );
    tl.set_transition(b, 0, TransitionKind::DipToBlack).unwrap();
    assert_eq!(tl.transition(b), None);
    tl.set_dissolve(b, 2).unwrap();
    assert_eq!(tl.transition(b), Some((TransitionKind::CrossDissolve, 2)));
}

#[test]
fn compose_dip_and_wipe_curves_are_pixel_exact() {
    let (w, h) = (40u32, 2u32);
    let out = [255u8, 255, 255, 200].repeat((w * h) as usize);
    let inc = [255u8, 0, 0, 100].repeat((w * h) as usize);
    let dip = |weight| {
        compose_transition_srgb8(TransitionKind::DipToBlack, &out, &inc, w, weight).unwrap()
    };
    // Linear 0.5 of full white is sRGB 188; alpha follows the showing picture.
    assert_eq!(px(&dip(0.25), w, 7, 1), [188, 188, 188, 200]);
    assert_eq!(px(&dip(0.5), w, 7, 1), [0, 0, 0, 100]);
    assert_eq!(px(&dip(0.75), w, 0, 0), [188, 0, 0, 100]);
    assert_eq!(px(&dip(0.0), w, 0, 0), [255, 255, 255, 200]);
    assert_eq!(px(&dip(1.0), w, 0, 0), [255, 0, 0, 100]);
    // Brightness falls to black then rises, never jumping back.
    let luma: Vec<u8> = (0..=20).map(|i| dip(i as f32 / 20.)[0]).collect();
    assert!(luma[..=10].windows(2).all(|p| p[0] >= p[1]));
    assert!(luma[10..].windows(2).all(|p| p[0] <= p[1]));
    assert_eq!(luma[10], 0);

    let mut last = 0;
    for i in 0..=8 {
        let weight = i as f32 / 8.;
        let split = wipe_split_column(w, weight);
        assert_eq!(split, i * 5);
        let pic = compose_transition_srgb8(TransitionKind::HorizontalWipe, &out, &inc, w, weight)
            .unwrap();
        for y in 0..h {
            for x in 0..w {
                let want = if x < split {
                    [255, 0, 0, 100]
                } else {
                    [255, 255, 255, 200]
                };
                assert_eq!(px(&pic, w, x, y), want, "wipe w={weight} x={x}");
            }
        }
        assert!(split >= last);
        last = split;
    }
    assert_eq!(
        compose_transition_srgb8(TransitionKind::CrossDissolve, &out, &inc, w, 0.3).unwrap(),
        dissolve_srgb8(&out, &inc, 0.3)
    );
    assert!(compose_transition_srgb8(TransitionKind::DipToBlack, &out, &inc[4..], w, 0.5).is_err());
    assert!(compose_transition_srgb8(TransitionKind::HorizontalWipe, &out, &inc, 7, 0.5).is_err());
    assert!(
        compose_transition_srgb8(TransitionKind::HorizontalWipe, &out, &inc, w, f32::NAN).is_err()
    );
}

/// Ten-frame shots on V1: A | cut | B | dissolve(3) C | dip(3) D | wipe(7) E,
/// a gap, then two audio tracks running two frames past the video.
fn mixed_edit() -> (NleTimeline, BTreeMap<u32, u64>) {
    let mut tl = NleTimeline::new(TPS, FPS, 4, 16);
    let v = tl.add_track("V1").unwrap();
    let a1 = tl.add_track_kind("music", TrackKind::Audio).unwrap();
    let a2 = tl.add_track_kind("dialog", TrackKind::Audio).unwrap();
    let mut frames = BTreeMap::new();
    let mut ids = Vec::new();
    for (i, asset) in (1..=5u32).enumerate() {
        frames.insert(asset, 30);
        // Each shot starts 10 frames into a 30-frame source: handles both sides.
        ids.push(
            tl.add_clip(
                v,
                asset,
                i as u64 * 10 * STEP,
                10 * STEP,
                10 * STEP,
                30 * STEP,
            )
            .unwrap(),
        );
    }
    tl.set_dissolve(ids[2], 3).unwrap();
    tl.set_transition(ids[3], 3, TransitionKind::DipToBlack)
        .unwrap();
    tl.set_transition(ids[4], 7, TransitionKind::HorizontalWipe)
        .unwrap();
    // Audio clips on even frames so both ends land on whole samples.
    tl.add_clip(a1, 100, 0, 52 * STEP, 0, 52 * STEP).unwrap();
    tl.add_clip(a2, 200, 20 * STEP, 20 * STEP, 0, 20 * STEP)
        .unwrap();
    (tl, frames)
}

fn mixed_mixer(tl: &NleTimeline) -> AudioMixer {
    let samples = |frames: u64| (frames * u64::from(RATE) / FPS) as usize;
    let mut sources = BTreeMap::new();
    sources.insert(100, Arc::from(vec![[0.25f32, -0.25]; samples(52)]));
    sources.insert(200, Arc::from(vec![[0.5f32, 0.5]; samples(20)]));
    let ids: Vec<_> = tl.state().clips.keys().copied().collect();
    let (music, dialog) = (ids[5], ids[6]);
    let mut fades = BTreeMap::new();
    fades.insert(music, (Fade::new(4410, FadeCurve::Linear), Fade::NONE));
    fades.insert(
        dialog,
        (
            Fade::new(1000, FadeCurve::EqualPower),
            Fade::new(2000, FadeCurve::Linear),
        ),
    );
    let mut gains = BTreeMap::new();
    gains.insert(dialog, -6.0);
    AudioMixer::from_timeline(tl, RATE, &sources, &fades, &gains).unwrap()
}

#[test]
fn renders_cuts_dissolve_dip_wipe_and_aligned_multitrack_audio() {
    let (tl, frames) = mixed_edit();
    let mixer = mixed_mixer(&tl);
    let (full, proxy) = ((64, 32), (32, 16));
    let budget = 64 * 32 * 4 * 6;
    let mut preview = StreamingPreview::new(Plain { frames }, 24, full, proxy, budget).unwrap();
    let mut sink = Recorder {
        keep_pixels: true,
        ..Recorder::default()
    };
    let report = StreamingRenderPipeline::new(ResolutionTier::Full4K)
        .render(&tl, &mut preview, Some(&mixer), &mut sink)
        .unwrap();

    // 50 video frames then 2 audio-only frames rendered black.
    assert_eq!(report.frames, 52);
    assert_eq!((report.width, report.height), full);
    assert_eq!(report.gap_frames, 2);
    assert_eq!(sink.gaps, [vec![false; 50], vec![true; 2]].concat());
    assert_eq!(sink.first_px[51], [0, 0, 0, 255]);
    // Exact video/audio alignment at a non-integer 1837.5 samples per frame.
    assert_eq!(report.audio_samples, report.frames * u64::from(RATE) / FPS);
    assert_eq!(sink.audio.len() as u64, report.audio_samples);
    for (i, &first) in sink.audio_first.iter().enumerate() {
        assert_eq!(first, i as u64 * u64::from(RATE) / FPS);
    }
    assert_eq!(report.transition_frames, 3 + 3 + 7);
    let kinds: Vec<_> = sink.transitions.iter().flatten().copied().collect();
    assert_eq!(
        kinds,
        [
            vec![TransitionKind::CrossDissolve; 3],
            vec![TransitionKind::DipToBlack; 3],
            vec![TransitionKind::HorizontalWipe; 7]
        ]
        .concat()
    );

    // Hard cut at frame 10: last A frame, first B frame (source frame 10).
    assert_eq!(sink.first_px[9], code(1, 19));
    assert_eq!(sink.first_px[10], code(2, 10));
    // Dissolve into C: outgoing B continues past its cut (source frame 20+j).
    for j in 0..3u64 {
        let f = 20 + j as usize;
        let want = dissolve_srgb8(&code(2, 20 + j), &code(3, 10 + j), (j + 1) as f32 / 4.);
        assert_eq!(sink.first_px[f], want[..4]);
    }
    // Dip into D: weights 1/4, 2/4, 3/4; the midpoint frame is exactly black.
    assert_eq!(sink.first_px[31], [0, 0, 0, 255]);
    let dip_out = compose_transition_srgb8(
        TransitionKind::DipToBlack,
        &code(3, 20),
        &code(4, 10),
        1,
        0.25,
    )
    .unwrap();
    assert_eq!(sink.first_px[30], dip_out[..4]);
    assert!(sink.first_px[30][2] < code(3, 20)[2]);
    // Wipe into E: split column 64 * (j+1)/8 moves strictly left to right.
    let mut prev = 0;
    for j in 0..7u32 {
        let f = 40 + j as usize;
        let split = wipe_split_column(64, (j + 1) as f32 / 8.);
        assert_eq!(split, 8 * (j + 1));
        assert!(split > prev);
        prev = split;
        let pic = &sink.pixels[f];
        for y in [0, 31] {
            for x in 0..64 {
                let want = if x < split {
                    code(5, 10 + u64::from(j))
                } else {
                    code(4, 20 + u64::from(j))
                };
                assert_eq!(px(pic, 64, x, y), want, "wipe frame {j} column {x}");
            }
        }
    }
    // Every rendered picture equals what the preview shows for that frame.
    for f in [0, 10, 21, 31, 43, 49] {
        let shown = preview.seek_frame(&tl, f, ResolutionTier::Full4K).unwrap();
        assert_eq!(&shown.rgba[..], &sink.pixels[f as usize][..], "frame {f}");
    }

    // Audio: music fades in linearly over 4410 samples; dialog at -6 dB fades in
    // equal-power over 1000 samples from sample 36750 and out linearly at its end.
    let a = &sink.audio;
    assert_eq!(a[0], [0.0, 0.0]);
    assert!((a[2205][0] - 0.125).abs() < 1e-6 && (a[2205][1] + 0.125).abs() < 1e-6);
    assert!((a[10_000][0] - 0.25).abs() < 1e-6);
    let dialog_gain = 10f32.powf(-6.0 / 20.0) * 0.5;
    let start = 20 * u64::from(RATE) as usize / 24;
    assert_eq!(start, 36_750);
    assert!((a[start - 1][0] - 0.25).abs() < 1e-6);
    let eq = (0.5f32 * std::f32::consts::FRAC_PI_2).sin() * dialog_gain;
    assert!((a[start + 500][0] - (0.25 + eq)).abs() < 1e-6);
    assert!((a[start + 5000][1] - (-0.25 + dialog_gain)).abs() < 1e-6);
    let end = 40 * u64::from(RATE) as usize / 24;
    assert!((a[end - 1000][0] - (0.25 + 0.5 * dialog_gain)).abs() < 1e-6);
    assert!((a[end][0] - 0.25).abs() < 1e-6);
    assert_eq!(report.audio_clipped, 0);
    assert_eq!(report.audio_non_finite, 0);
    assert!((report.audio_peak - (0.25 + dialog_gain)).abs() < 1e-6);

    // A partial render keeps the same alignment relative to its first frame.
    let mut part = Recorder::default();
    let r = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
        .with_range(19..33)
        .render(&tl, &mut preview, Some(&mixer), &mut part)
        .unwrap();
    assert_eq!((r.frames, (r.width, r.height)), (14, proxy));
    assert_eq!(r.audio_samples, 33 * 44_100 / 24 - 19 * 44_100 / 24);
    assert_eq!(&part.audio[..], &a[19 * 44_100 / 24..33 * 44_100 / 24]);
    assert_eq!(
        part.first_px[12],
        [0, 0, 0, 255],
        "dip midpoint at proxy size"
    );
    assert!(
        StreamingRenderPipeline::new(ResolutionTier::Full4K)
            .with_range(40..53)
            .render(&tl, &mut preview, None, &mut Recorder::default())
            .is_err()
    );
}

fn variant(media_id: u64, frames: u64, (width, height): (u32, u32)) -> AssetMediaVariant {
    AssetMediaVariant {
        media_id,
        frame_count: frames,
        fps: 24,
        width,
        height,
    }
}

#[test]
fn proxy_to_4k_relink_changes_resolution_and_fails_closed() {
    const FULL: (u32, u32) = (3840, 2160);
    const PROXY: (u32, u32) = (1280, 720);
    let mut tl = NleTimeline::new(TPS, FPS, 2, 4);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 7, 0, 3 * STEP, 0, 6 * STEP).unwrap();
    tl.add_clip(v, 8, 3 * STEP, 3 * STEP, 0, 3 * STEP).unwrap();

    let mut registry = ProxyAssetRegistry::new(Media::default(), 24).unwrap();
    registry.declare_from_timeline(&tl).unwrap();
    assert_eq!(registry.frame_count(7), Some(6));
    assert_eq!(registry.missing(ResolutionTier::Proxy720p), vec![7, 8]);
    let budget = 3840 * 2160 * 4 * 3;
    let mut preview = StreamingPreview::new(registry, 24, FULL, PROXY, budget).unwrap();

    // Unknown assets, wrong frame counts, frame rates and sizes never bind.
    let err = |r: Result<_, RelinkError>| r.unwrap_err();
    assert_eq!(
        err(preview.relink_tier(9, ResolutionTier::Proxy720p, variant(1, 6, PROXY))),
        RelinkError::UnknownAsset(9)
    );
    assert_eq!(
        err(preview.relink_tier(7, ResolutionTier::Proxy720p, variant(1, 5, PROXY))),
        RelinkError::FrameCountMismatch {
            asset_id: 7,
            expected: 6,
            found: 5
        }
    );
    let mut wrong_rate = variant(1, 6, PROXY);
    wrong_rate.fps = 25;
    assert!(matches!(
        err(preview.relink_tier(7, ResolutionTier::Proxy720p, wrong_rate)),
        RelinkError::FpsMismatch { found: 25, .. }
    ));
    assert!(matches!(
        err(preview.relink_tier(7, ResolutionTier::Proxy720p, variant(1, 6, FULL))),
        RelinkError::InvalidDimensions(7, _)
    ));
    assert_eq!(
        preview.source_mut().declare_asset(7, 9).unwrap_err(),
        RelinkError::FrameCountMismatch {
            asset_id: 7,
            expected: 6,
            found: 9
        }
    );
    assert_eq!(preview.source_mut().revision(7), Some(0));

    // Rendering with no media bound fails rather than inventing pictures.
    let proxy_render = StreamingRenderPipeline::new(ResolutionTier::Proxy720p);
    let full_render = StreamingRenderPipeline::new(ResolutionTier::Full4K);
    let e = proxy_render
        .render(&tl, &mut preview, None, &mut Recorder::default())
        .unwrap_err();
    assert!(e.contains("no media bound at 1280x720"), "{e}");

    let r7 = preview
        .relink_tier(7, ResolutionTier::Proxy720p, variant(70, 6, PROXY))
        .unwrap();
    assert_eq!(
        (r7.previous, r7.revision, r7.invalidated_frames),
        (None, 1, 0)
    );
    preview
        .relink_tier(8, ResolutionTier::Proxy720p, variant(80, 3, PROXY))
        .unwrap();
    let mut sink = Recorder::default();
    let report = proxy_render
        .render(&tl, &mut preview, None, &mut sink)
        .unwrap();
    assert_eq!(report.frames, 6);
    assert!(sink.sizes.iter().all(|&s| s == PROXY));
    assert_eq!(sink.first_px[1], code(70, 1));
    assert_eq!(sink.first_px[4], code(80, 1));
    assert_eq!(preview.cache().len(), 6);

    // Full resolution is not linked yet: a 4K render fails closed.
    assert_eq!(
        preview.source_mut().missing(ResolutionTier::Full4K),
        vec![7, 8]
    );
    let e = full_render
        .render(&tl, &mut preview, None, &mut Recorder::default())
        .unwrap_err();
    assert!(e.contains("no media bound at 3840x2160"), "{e}");

    // A regenerated proxy relinks: stale proxy pictures go, new media shows.
    let again = preview
        .relink_tier(7, ResolutionTier::Proxy720p, variant(71, 6, PROXY))
        .unwrap();
    assert_eq!(again.previous, Some(variant(70, 6, PROXY)));
    assert_eq!((again.revision, again.invalidated_frames), (2, 3));
    assert_eq!(preview.cache().len(), 3);
    let mut sink = Recorder::default();
    proxy_render
        .render(&tl, &mut preview, None, &mut sink)
        .unwrap();
    assert_eq!(sink.first_px[1], code(71, 1));
    assert_eq!(sink.first_px[4], code(80, 1), "asset 8 served from cache");
    assert_eq!(preview.source_mut().decoder_mut().decodes[&80], 3);

    // Same frames on disk changed: a revision bump drops cached pictures too.
    assert_eq!(preview.bump_revision(8).unwrap(), 2);
    assert_eq!(preview.cache().len(), 3);
    proxy_render
        .render(&tl, &mut preview, None, &mut Recorder::default())
        .unwrap();
    assert_eq!(preview.source_mut().decoder_mut().decodes[&80], 6);

    // Link the 4K masters: the same edit now renders at 3840x2160.
    preview
        .relink_tier(7, ResolutionTier::Full4K, variant(700, 6, FULL))
        .unwrap();
    assert!(
        preview
            .relink_tier(8, ResolutionTier::Full4K, variant(800, 4, FULL))
            .is_err()
    );
    assert_eq!(
        preview.source_mut().variant(8, ResolutionTier::Full4K),
        None
    );
    preview
        .relink_tier(8, ResolutionTier::Full4K, variant(800, 3, FULL))
        .unwrap();
    assert!(
        preview
            .source_mut()
            .missing(ResolutionTier::Full4K)
            .is_empty()
    );
    let mut sink = Recorder::default();
    let report = full_render
        .render(&tl, &mut preview, None, &mut sink)
        .unwrap();
    assert_eq!((report.width, report.height), FULL);
    assert!(sink.sizes.iter().all(|&s| s == FULL));
    assert_eq!(sink.first_px[2], code(700, 2));
    assert_eq!(sink.first_px[5], code(800, 2));
    assert!(report.peak_cache_bytes <= budget);

    // A timeline whose source length disagrees with bound media is refused.
    let mut longer = tl.clone();
    let v2 = longer.add_track("V2").unwrap();
    longer.add_clip(v2, 8, 0, STEP, 0, 4 * STEP).unwrap();
    assert!(preview.source_mut().declare_from_timeline(&longer).is_err());
    let e = full_render
        .render(&longer, &mut preview, None, &mut Recorder::default())
        .unwrap_err();
    assert!(e.contains("mismatch"), "{e}");
}

#[test]
fn six_hundred_frame_4k_stream_stays_inside_the_cache_budget() {
    const FULL: (u32, u32) = (3840, 2160);
    let frame_bytes = 3840 * 2160 * 4;
    let budget = frame_bytes * 4;
    let mut tl = NleTimeline::new(TPS, FPS, 4, 8);
    let v = tl.add_track("V1").unwrap();
    let a = tl.add_track_kind("mix", TrackKind::Audio).unwrap();
    let mut frames = BTreeMap::new();
    for (i, asset) in (1..=3u32).enumerate() {
        frames.insert(asset, 220);
        let clip = tl
            .add_clip(
                v,
                asset,
                i as u64 * 200 * STEP,
                200 * STEP,
                10 * STEP,
                220 * STEP,
            )
            .unwrap();
        if i == 2 {
            tl.set_transition(clip, 4, TransitionKind::HorizontalWipe)
                .unwrap();
        }
    }
    tl.add_clip(a, 50, 0, 600 * STEP, 0, 600 * STEP).unwrap();
    let mut sources = BTreeMap::new();
    sources.insert(50, Arc::from(vec![[0.1f32, -0.1]; 600 * 44_100 / 24]));
    let mixer =
        AudioMixer::from_timeline(&tl, RATE, &sources, &BTreeMap::new(), &BTreeMap::new()).unwrap();
    let mut preview =
        StreamingPreview::new(Plain { frames }, 24, FULL, (1920, 1080), budget).unwrap();
    // Real time is one frame period. Unoptimised test builds get one second per
    // 4K frame; the dropped-frame counter itself is proven in the next test.
    let deadline = if cfg!(debug_assertions) {
        Duration::from_secs(1)
    } else {
        Duration::from_secs(1) / 24
    };
    let mut sink = Recorder::default();
    let report = StreamingRenderPipeline::new(ResolutionTier::Full4K)
        .with_frame_deadline(deadline)
        .render(&tl, &mut preview, Some(&mixer), &mut sink)
        .unwrap();
    assert_eq!(report.frames, 600);
    assert_eq!(report.audio_samples, 600 * 44_100 / 24);
    assert_eq!(
        report.dropped_frames, 0,
        "slowest {:?}",
        report.slowest_frame
    );
    assert_eq!(report.cache_budget_bytes, budget);
    assert!(report.peak_cache_bytes <= budget);
    assert_eq!(report.peak_cache_bytes, budget, "cache fills to its budget");
    // 600 distinct pictures plus 4 outgoing wipe pictures through a 4-frame cache.
    assert_eq!(report.cache_misses, 604);
    assert_eq!(report.cache_evictions, 600);
    assert_eq!(preview.cache().len(), 4);
    assert_eq!(report.transition_frames, 4);
    assert_eq!(sink.first_px[0], code(1, 10));
    assert_eq!(sink.first_px[399], code(2, 209));
    assert_eq!(sink.first_px[599], code(3, 209));
    assert!((report.audio_peak - 0.1).abs() < 1e-6);
}

#[test]
fn frames_over_the_deadline_are_counted_as_dropped() {
    let mut tl = NleTimeline::new(TPS, FPS, 2, 4);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 1, 0, 4 * STEP, 0, 4 * STEP).unwrap();
    let mut registry = ProxyAssetRegistry::new(
        Media {
            delay: Some(Duration::from_millis(20)),
            ..Media::default()
        },
        24,
    )
    .unwrap();
    registry.declare_from_timeline(&tl).unwrap();
    let mut preview =
        StreamingPreview::new(registry, 24, (64, 32), (32, 16), 64 * 32 * 4 * 8).unwrap();
    preview
        .relink_tier(1, ResolutionTier::Full4K, variant(1, 4, (64, 32)))
        .unwrap();
    let render = StreamingRenderPipeline::new(ResolutionTier::Full4K)
        .with_frame_deadline(Duration::from_millis(5));
    let slow = render
        .render(&tl, &mut preview, None, &mut Recorder::default())
        .unwrap();
    assert_eq!((slow.frames, slow.dropped_frames), (4, 4));
    assert!(slow.slowest_frame >= Duration::from_millis(20));
    // Second pass is served from the cache with no decode delay.
    let cached = StreamingRenderPipeline::new(ResolutionTier::Full4K)
        .with_frame_deadline(Duration::from_secs(1))
        .render(&tl, &mut preview, None, &mut Recorder::default())
        .unwrap();
    assert_eq!((cached.cache_hits, cached.cache_misses), (4, 0));
    assert_eq!(cached.dropped_frames, 0);
}

#[test]
fn an_unbound_tier_never_borrows_media_from_the_other_tier() {
    // Full and proxy share a size, so only the tier can tell them apart.
    const SIZE: (u32, u32) = (64, 32);
    let mut tl = NleTimeline::new(TPS, FPS, 2, 4);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 7, 0, 2 * STEP, 0, 2 * STEP).unwrap();
    let mut registry = ProxyAssetRegistry::new(Media::default(), 24).unwrap();
    registry.declare_from_timeline(&tl).unwrap();
    let mut preview = StreamingPreview::new(registry, 24, SIZE, SIZE, 64 * 32 * 4 * 8).unwrap();
    preview
        .relink_tier(7, ResolutionTier::Proxy720p, variant(70, 2, SIZE))
        .unwrap();
    assert_eq!(
        preview.source_mut().missing(ResolutionTier::Full4K),
        vec![7]
    );

    let e = StreamingRenderPipeline::new(ResolutionTier::Full4K)
        .render(&tl, &mut preview, None, &mut Recorder::default())
        .unwrap_err();
    assert!(e.contains("no media bound at 64x32 for Full4K"), "{e}");
    assert_eq!(preview.cache().len(), 0, "nothing cached under Full4K");
    assert!(!preview.source_mut().decoder_mut().decodes.contains_key(&70));

    // The bound tier still renders its own media.
    let mut sink = Recorder::default();
    StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
        .render(&tl, &mut preview, None, &mut sink)
        .unwrap();
    assert_eq!(sink.first_px, vec![code(70, 0), code(70, 1)]);

    // Reverse: media linked directly as Full4K at the proxy size is not served
    // for a proxy request.
    let mut registry = ProxyAssetRegistry::new(Media::default(), 24).unwrap();
    registry.declare_from_timeline(&tl).unwrap();
    let mut scratch = FrameCache::new(4, 1 << 20).unwrap();
    registry
        .relink_tier(
            7,
            ResolutionTier::Full4K,
            variant(700, 2, (32, 16)),
            &mut scratch,
        )
        .unwrap();
    let e = registry
        .decode_tier(7, ResolutionTier::Proxy720p, 0, 32, 16)
        .unwrap_err();
    assert!(e.contains("no media bound at 32x16 for Proxy720p"), "{e}");
    // A bound tier asked for a size other than its own fails too.
    assert!(
        registry
            .decode_tier(7, ResolutionTier::Full4K, 0, 64, 32)
            .is_err()
    );
    assert_eq!(
        registry.decode_tier(7, ResolutionTier::Full4K, 1, 32, 16),
        Ok(code(700, 1).repeat(32 * 16))
    );
    let mut preview = StreamingPreview::new(registry, 24, (64, 32), (32, 16), 1 << 20).unwrap();
    let e = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
        .render(&tl, &mut preview, None, &mut Recorder::default())
        .unwrap_err();
    assert!(e.contains("for Proxy720p"), "{e}");
    // Only the direct Full4K decode above touched the media.
    assert_eq!(
        preview.source_mut().decoder_mut().decodes,
        BTreeMap::from([(700, 1)])
    );
}

#[test]
fn a_preview_frame_rate_mismatch_fails_before_any_frame_is_delivered() {
    let mut tl = NleTimeline::new(TPS, FPS, 2, 4);
    let v = tl.add_track("V1").unwrap();
    // Two leading gap frames, then one picture.
    tl.add_clip(v, 1, 2 * STEP, STEP, 0, STEP).unwrap();
    let frames = BTreeMap::from([(1, 1)]);
    let plain = || Plain {
        frames: frames.clone(),
    };
    let mut wrong = StreamingPreview::new(plain(), 25, (64, 32), (32, 16), 1 << 16).unwrap();
    assert_eq!(wrong.fps(), 25);
    let render = StreamingRenderPipeline::new(ResolutionTier::Full4K);
    let mut sink = Recorder::default();
    let e = render.render(&tl, &mut wrong, None, &mut sink).unwrap_err();
    assert!(e.contains("frame rates differ"), "{e}");
    assert!(sink.sizes.is_empty(), "no gap frame reached the sink");

    // A gap-only range is refused too, not silently rendered as black.
    let e = render
        .clone()
        .with_range(0..2)
        .render(&tl, &mut wrong, None, &mut Recorder::default())
        .unwrap_err();
    assert!(e.contains("frame rates differ"), "{e}");

    // At the matching rate the gaps are black and the picture follows.
    let mut right = StreamingPreview::new(plain(), 24, (64, 32), (32, 16), 1 << 16).unwrap();
    let mut sink = Recorder::default();
    render.render(&tl, &mut right, None, &mut sink).unwrap();
    assert_eq!(sink.gaps, vec![true, true, false]);
    assert_eq!(
        sink.first_px,
        vec![[0, 0, 0, 255], [0, 0, 0, 255], code(1, 0)]
    );
}

#[test]
fn declare_from_timeline_is_all_or_nothing() {
    let mut tl = NleTimeline::new(TPS, FPS, 2, 4);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 4, 0, 2 * STEP, 0, 2 * STEP).unwrap();
    tl.add_clip(v, 5, 2 * STEP, 2 * STEP, 0, 4 * STEP).unwrap();
    let mut registry = ProxyAssetRegistry::new(Media::default(), 24).unwrap();
    registry.declare_asset(5, 3).unwrap();
    assert_eq!(
        registry.declare_from_timeline(&tl).unwrap_err(),
        RelinkError::FrameCountMismatch {
            asset_id: 5,
            expected: 3,
            found: 4
        }
    );
    assert_eq!(registry.frame_count(4), None, "earlier clip not declared");
    assert_eq!(registry.missing(ResolutionTier::Full4K), vec![5]);
}

#[test]
fn standalone_relink_refuses_a_proxy_of_another_aspect() {
    let mut registry = ProxyAssetRegistry::new(Media::default(), 24).unwrap();
    registry.declare_asset(1, 2).unwrap();
    let mut cache = FrameCache::new(4, 1 << 20).unwrap();
    registry
        .relink_tier(
            1,
            ResolutionTier::Full4K,
            variant(10, 2, (128, 64)),
            &mut cache,
        )
        .unwrap();
    assert!(matches!(
        registry
            .relink_tier(1, ResolutionTier::Proxy720p, variant(11, 2, (64, 30)), &mut cache)
            .unwrap_err(),
        RelinkError::InvalidDimensions(1, m) if m.contains("aspect")
    ));
    assert_eq!(registry.variant(1, ResolutionTier::Proxy720p), None);
    assert_eq!(registry.revision(1), Some(1));
    registry
        .relink_tier(
            1,
            ResolutionTier::Proxy720p,
            variant(11, 2, (64, 32)),
            &mut cache,
        )
        .unwrap();
}

#[test]
fn compose_rejects_empty_pictures() {
    for kind in [
        TransitionKind::CrossDissolve,
        TransitionKind::DipToBlack,
        TransitionKind::HorizontalWipe,
    ] {
        assert!(compose_transition_srgb8(kind, &[], &[], 4, 0.5).is_err());
    }
}
