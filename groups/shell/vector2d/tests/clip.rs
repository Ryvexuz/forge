use vector2d::clip::apply_clip;
use vector2d::image::Mask;

#[test]
fn clip_masks_known_pixels() {
    let mut base = Mask::new(4, 4);
    base.coverage = vec![0.8_f32; 16];
    base.coverage[0] = 1.0;

    let mut clip_a = Mask::new(4, 4);
    // (0,0)=0.0 outside, (1,0)=1.0 inside, (2,0)=0.5 edge
    clip_a.coverage[0] = 0.0;
    clip_a.coverage[1] = 1.0;
    clip_a.coverage[2] = 0.5;

    let mut clip_b = Mask::new(4, 4);
    clip_b.coverage[1] = 0.25;
    clip_b.coverage[2] = 0.5;

    let once = apply_clip(&base, &clip_a);
    assert!((once.get(0, 0) - 0.0).abs() < 1e-6);
    assert!((once.get(1, 0) - 0.8).abs() < 1e-6);
    assert!((once.get(2, 0) - 0.4).abs() < 1e-6);

    // Nested clip multiplies coverages
    let nested = apply_clip(&once, &clip_b);
    assert!((nested.get(1, 0) - 0.2).abs() < 1e-6);
    assert!((nested.get(2, 0) - 0.2).abs() < 1e-6);

    // Empty clip zeros everything
    let empty_clip = Mask::new(4, 4);
    let zeroed = apply_clip(&base, &empty_clip);
    assert!(zeroed.coverage.iter().all(|&c| c == 0.0));
}
