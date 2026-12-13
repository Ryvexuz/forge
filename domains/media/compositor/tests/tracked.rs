use compositor::{CompGraph, CompOp, ImageRgba, TrackBox, track_patch_ncc};

fn pair(bg: ImageRgba, fg: ImageRgba, dx: f64, dy: f64) -> (CompGraph, u64) {
    let mut g = CompGraph::new(4);
    let bg = g.add_node(CompOp::Source(bg)).unwrap();
    let fg = g.add_node(CompOp::Source(fg)).unwrap();
    let over = g
        .add_node(CompOp::TransformOver { bg, fg, dx, dy })
        .unwrap();
    (g, over)
}

#[test]
fn half_pixel_shift_does_not_bleed_keyed_green() {
    let bg = ImageRgba::filled(34, 18, 64, [0., 0., 1., 1.]).unwrap();
    let mut fg = ImageRgba::filled(34, 18, 64, [0., 1., 0., 0.]).unwrap();
    fg.pixels[15 * 34 + 15] = [1., 0., 0., 1.];
    let (mut graph, root) = pair(bg, fg, 0.5, 0.5);
    let img = graph.eval(root).unwrap();
    let fused = graph.eval_fused(root).unwrap();
    let (_, _, rgba) = graph.eval_fused_rgba8(root).unwrap();
    for y in 15..=16 {
        for x in 15..=16 {
            // One quarter opaque red coverage on blue, three hidden green neighbors.
            assert_eq!(img.get(x, y), [0.25, 0., 0.75, 1.]);
            assert_eq!(fused.get(x, y), [0.25, 0., 0.75, 1.]);
            assert_eq!(rgba[y * 34 + x], [64, 0, 191, 255]);
        }
    }
    assert_eq!(img.get(17, 16), [0., 0., 1., 1.]);
}

#[test]
fn source_over_returns_straight_rgba_for_partial_background() {
    let bg = ImageRgba::filled(2, 1, 64, [0., 0., 1., 0.5]).unwrap();
    let fg = ImageRgba::filled(2, 1, 64, [1., 0., 0., 0.5]).unwrap();
    let (mut graph, root) = pair(bg, fg, 0., 0.);
    // C_out = (1/2 R + 1/4 B)/(3/4)
    let expected = [2. / 3., 0., 1. / 3., 0.75];
    assert_eq!(graph.eval(root).unwrap().get(1, 0), expected);
    assert_eq!(graph.eval_fused(root).unwrap().get(1, 0), expected);
    assert_eq!(
        graph.eval_fused_rgba8(root).unwrap().2[0],
        [170, 0, 85, 191]
    );
}

fn patterned() -> ImageRgba {
    let mut image = ImageRgba::filled(19, 21, 64, [0., 0., 0., 1.]).unwrap();
    for (i, p) in image.pixels.iter_mut().enumerate() {
        p[0] = ((i * i + 13 * i) % 97) as f32 / 97.;
        p[1] = (i % 83) as f32 / 83.;
    }
    image
}
const ROI: TrackBox = TrackBox {
    x0: 5,
    y0: 6,
    width: 7,
    height: 9,
};

#[test]
fn exact_ncc_maximum_keeps_its_coordinates() {
    let img = patterned();
    let result = track_patch_ncc(&img, &img, ROI, 4).unwrap();
    assert_eq!((result.dx, result.dy), (0., 0.));
    assert!((result.score - 1.).abs() < 1e-12);
}

#[test]
fn flat_search_has_no_valid_ncc_denominator() {
    let flat = ImageRgba::filled(19, 21, 64, [0.5, 0.5, 0.5, 1.]).unwrap();
    assert!(track_patch_ncc(&patterned(), &flat, ROI, 4).is_none());
    assert!(track_patch_ncc(&flat, &patterned(), ROI, 4).is_none());
}

#[test]
fn nonzero_flat_window_is_rejected_independently_of_template_contrast() {
    let (w, h) = (97, 78);
    let roi = TrackBox {
        x0: 26,
        y0: 17,
        width: 37,
        height: 39,
    };
    let mut pattern = ImageRgba::filled(w, h, 100, [0., 0., 0., 1.]).unwrap();
    for (i, pixel) in pattern.pixels.iter_mut().enumerate() {
        let value = ((13 * i + i * i) % 991) as f32 / 991.;
        *pixel = [value, value, value, 1.];
    }
    let mut flat = ImageRgba::filled(w, h, 100, [0.54, 0.72, 0.13, 1.]).unwrap();
    assert!(track_patch_ncc(&pattern, &flat, roi, 4).is_none());
    assert!(track_patch_ncc(&flat, &pattern, roi, 4).is_none());
    // A single next-representable value still leaves far below 1e-12 total variation.
    flat.pixels[25 * w + 33][0] = 0.54_f32.next_up();
    assert!(track_patch_ncc(&pattern, &flat, roi, 4).is_none());
    assert!(track_patch_ncc(&flat, &pattern, roi, 4).is_none());
    flat.pixels[25 * w + 33][0] = 0.8;
    let hit = track_patch_ncc(&flat, &flat, roi, 4).unwrap();
    assert_eq!((hit.dx, hit.dy), (0., 0.));
    assert!((hit.score - 1.).abs() < 1e-12);
}

#[test]
fn invalid_search_bounds_fail_before_allocation() {
    let img = patterned();
    assert!(track_patch_ncc(&img, &img, ROI, -1).is_none());
    assert!(track_patch_ncc(&img, &img, ROI, isize::MAX).is_none());
    assert!(
        track_patch_ncc(
            &img,
            &img,
            TrackBox {
                x0: usize::MAX,
                ..ROI
            },
            4
        )
        .is_none()
    );
    assert!(
        track_patch_ncc(
            &img,
            &img,
            TrackBox {
                height: usize::MAX,
                ..ROI
            },
            4
        )
        .is_none()
    );
    let mut bad = img.clone();
    bad.pixels.clear();
    assert!(track_patch_ncc(&img, &bad, ROI, 4).is_none());
}

#[test]
fn malformed_content_does_not_replace_a_valid_graph() {
    let bg = ImageRgba::filled(2, 1, 64, [0., 0., 1., 1.]).unwrap();
    let fg = ImageRgba::filled(2, 1, 64, [1., 0., 0., 1.]).unwrap();
    let (mut g, root) = pair(bg, fg, 0., 0.);
    let bad = CompOp::TransformOver {
        bg: 1,
        fg: 2,
        dx: f64::NAN,
        dy: 0.,
    };
    assert!(g.set_op(root, bad).is_err());
    let invalid_key = compositor::ChromaKeyParams {
        tolerance_high: 0.01,
        ..Default::default()
    };
    assert!(
        g.set_op(
            root,
            CompOp::ChromaKey {
                input: 2,
                params: invalid_key
            }
        )
        .is_err()
    );
    let invalid_grade = compositor::ColorWheelsGrade {
        gamma: [0., 1., 1.],
        ..Default::default()
    };
    assert!(
        g.set_op(
            root,
            CompOp::ColorGrade {
                input: 2,
                grade: invalid_grade
            }
        )
        .is_err()
    );
    assert!(
        g.set_op(
            2,
            CompOp::Source(ImageRgba {
                width: usize::MAX,
                height: 2,
                pixels: vec![]
            })
        )
        .is_err()
    );
    assert_eq!(g.eval(root).unwrap().get(1, 0), [1., 0., 0., 1.]);
}

#[test]
fn fully_transparent_result_has_no_hidden_color_in_offscreen_tiles() {
    let bg = ImageRgba::filled(33, 17, 64, [1., 0., 0., 0.]).unwrap();
    let fg = ImageRgba::filled(33, 17, 64, [1., 1., 1., 1.]).unwrap();
    let (mut g, root) = pair(bg, fg, 35., 0.);
    assert!(g.eval(root).unwrap().pixels.iter().all(|&p| p == [0.; 4]));
    assert!(
        g.eval_fused(root)
            .unwrap()
            .pixels
            .iter()
            .all(|&p| p == [0.; 4])
    );
    assert!(
        g.eval_fused_rgba8(root)
            .unwrap()
            .2
            .iter()
            .all(|&p| p == [0; 4])
    );
}
