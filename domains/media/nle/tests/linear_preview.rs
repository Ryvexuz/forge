use color::ColorPipeline;
use color::ocio::WorkingSpace;
use color::reference::PATCHES;
use nle::{LinearFrame, LinearPreview, NleTimeline, ResolutionTier};
use timeline::time::{Rate, Time};

#[test]
fn linear_preview_resolves_timeline_and_matches_ocio_native_patches() {
    let fps = 24_u32;
    let tps = 48_000_u64;
    let step = tps / u64::from(fps);

    let mut tl = NleTimeline::new(tps, u64::from(fps), 4, 16);
    let v1 = tl.add_track("V1").unwrap();
    tl.add_clip(v1, 1, 0, step * 2, 0, step * 2).unwrap();

    let pixels: Vec<[f32; 4]> = PATCHES.iter().map(|p| p.input()).collect();
    let frame = LinearFrame::new(PATCHES.len() as u32, 1, pixels).unwrap();

    let mut lp = LinearPreview::new(fps, PATCHES.len() as u32, 1).unwrap();
    lp.bind_frames(1, vec![frame.clone(), frame]).unwrap();

    let pipeline = ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb)
        .expect("init native OCIO ACES 2.0 pipeline");
    let rate = Rate::new(i64::from(fps), 1).unwrap();
    let out = lp
        .render_at(
            &tl,
            Time::from_frames(0, rate).unwrap(),
            ResolutionTier::Full4K,
            &pipeline,
        )
        .unwrap();

    for (i, patch) in PATCHES.iter().enumerate() {
        let exp = patch.display_codes();
        for ch in 0..3 {
            assert!(
                out.display_rgba8[i][ch].abs_diff(exp[ch]) <= 1,
                "patch {i} ch {ch}: got={} exp={}",
                out.display_rgba8[i][ch],
                exp[ch]
            );
        }
        assert_eq!(out.display_rgba8[i][3], (patch.alpha * 255.0).round() as u8);
    }
}

#[test]
fn linear_preview_dissolves_in_scene_linear_light_before_ocio_display() {
    let fps = 24_u32;
    let tps = 48_000_u64;
    let step = tps / u64::from(fps);

    let mut tl = NleTimeline::new(tps, u64::from(fps), 4, 16);
    let v1 = tl.add_track("V1").unwrap();
    // Clip 1: frames 0..4 (source has 6 frames so 2 handle frames exist beyond cut)
    tl.add_clip(v1, 1, 0, step * 4, 0, step * 6).unwrap();
    // Clip 2: frames 4..8 with 2-frame dissolve
    let c2 = tl.add_clip(v1, 2, step * 4, step * 4, 0, step * 4).unwrap();
    tl.set_dissolve(c2, 2).unwrap();

    let dark = LinearFrame::new(2, 1, vec![[0.0, 0.0, 0.0, 1.0]; 2]).unwrap();
    let bright = LinearFrame::new(2, 1, vec![[1.0, 1.0, 1.0, 1.0]; 2]).unwrap();

    let mut lp = LinearPreview::new(fps, 2, 1).unwrap();
    lp.bind_frames(1, vec![dark; 6]).unwrap();
    lp.bind_frames(2, vec![bright; 4]).unwrap();

    let pipeline = ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb).unwrap();
    let rate = Rate::new(i64::from(fps), 1).unwrap();
    let at_mid = Time::from_frames(4, rate).unwrap();
    let out = lp
        .render_at(&tl, at_mid, ResolutionTier::Full4K, &pipeline)
        .unwrap();
    assert!(out.outgoing.is_some());
    // Linear dissolve weight at first frame of 2-frame dissolve is strictly between 0 and 1.
    assert!(out.linear_rgba[0][0] > 0.05 && out.linear_rgba[0][0] < 0.95);
    let direct = pipeline.transform_to_rgba8(2, 1, &out.linear_rgba).unwrap();
    assert_eq!(out.display_rgba8, direct);
}
