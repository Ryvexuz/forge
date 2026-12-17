use std::collections::BTreeSet;

use raster::brush_engine::dab::RoundDab;
use raster::brush_engine::lag::{LagError, LagRecorder};
use raster::brush_engine::pressure::TiltEllipse;
use raster::brush_engine::smudge::smudge_stroke;
use raster::brush_engine::stabilizer::Stabilizer;
use raster::brush_engine::tiles::{DirtyTiles, TileCoord, TileRect, iter_tile_clips};
use raster::layer::{BlendMode, Document, Layer, composite_document};
use raster::mask::Mask;
use raster::paint::{
    BrushOptions, PaintError, PaintSurface, PressureDab, StrokeStabilizer, StylusDab, TiltDab,
    smudge_tiles, stabilize_stylus_dabs, stamp_tilt_dabs, stamp_tilt_dabs_clipped,
};
use raster::tile::{TILE_PIXEL_COUNT, TILE_SIZE, Tile, TileStore};

const MIB: usize = 1 << 20;
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

fn make_surface(width: u32, height: u32, layers: usize, history: usize) -> PaintSurface {
    let mut doc = Document::new(width, height).unwrap();
    for _ in 0..layers {
        doc.push_layer(Layer::new(TileStore::new(), 1.0, BlendMode::Normal, None).unwrap());
    }
    PaintSurface::new(doc, history)
}

fn pixel_at(store: &TileStore, x: u32, y: u32) -> [f32; 4] {
    let side = TILE_SIZE as u32;
    store
        .tile_at((x / side) as i32, (y / side) as i32)
        .map_or([0.0; 4], |t| {
            t.pixel((x % side) as usize, (y % side) as usize).unwrap()
        })
}

fn fill_region(
    width: u32,
    height: u32,
    mut color_fn: impl FnMut(u32, u32) -> [f32; 4],
) -> TileStore {
    let side = TILE_SIZE as u32;
    let mut store = TileStore::new();
    for ty in 0..height.div_ceil(side) {
        for tx in 0..width.div_ceil(side) {
            let mut pixels = vec![[0.0; 4]; TILE_PIXEL_COUNT];
            let left = tx * side;
            let top = ty * side;
            for v in 0..TILE_SIZE {
                let y = top + v as u32;
                if y >= height {
                    continue;
                }
                for u in 0..TILE_SIZE {
                    let x = left + u as u32;
                    if x >= width {
                        continue;
                    }
                    pixels[v * TILE_SIZE + u] = color_fn(x, y);
                }
            }
            let tile = Tile::from_pixels(pixels).unwrap();
            store.write_tile(tx as i32, ty as i32, tile);
        }
    }
    store
}

fn layer_channel_sums(store: &TileStore, width: u32, height: u32) -> [f64; 4] {
    let mut sums = [0.0f64; 4];
    for y in 0..height {
        for x in 0..width {
            let p = pixel_at(store, x, y);
            for c in 0..4 {
                sums[c] += f64::from(p[c]);
            }
        }
    }
    sums
}

fn assert_all_pixels_valid_premultiplied(store: &TileStore, width: u32, height: u32) {
    for y in 0..height {
        for x in 0..width {
            let p = pixel_at(store, x, y);
            assert!(
                p.iter().all(|c| c.is_finite()),
                "non-finite pixel at ({x}, {y}): {p:?}"
            );
            assert!(
                (0.0..=1.0).contains(&p[3]),
                "alpha out of range at ({x}, {y}): {p:?}"
            );
            for (c, &val) in p[..3].iter().enumerate() {
                assert!(
                    val >= 0.0 && val <= p[3] + 1e-6,
                    "channel {c} violates premultiplied invariant at ({x}, {y}): {p:?}"
                );
            }
        }
    }
}

#[test]
fn brush_engine_reexport_exposes_dynamics_types() {
    let ellipse = TiltEllipse::from_degrees(60.0, 0.0, 0.0).unwrap();
    assert_eq!(ellipse.major_axis, 1.0);
    assert!((ellipse.minor_axis - 0.5).abs() < 1e-6);

    let mut stabilizer = Stabilizer::new();
    let _ = stabilizer
        .push(raster::brush_engine::stabilizer::Point { x: 1.0, y: 2.0 })
        .unwrap();
    assert_eq!(
        stabilizer.pen_up(),
        Some(raster::brush_engine::stabilizer::Point { x: 1.0, y: 2.0 })
    );

    let dab = RoundDab::new(4.0, 1.0, 1.0, 1.0).unwrap();
    let mut buf = vec![0u8; 8 * 8 * 4];
    let left = smudge_stroke(&dab, &mut buf, 8, 8, &[[4, 4]]).unwrap();
    assert_eq!(left, [0; 4]);
}

#[test]
fn tilt_ellipse_orientation_elongates_along_expected_axis_and_differs_orthogonally() {
    let mut surface = make_surface(256, 256, 4, 16 * MIB);

    // Layer 0: Horizontal tilt (azimuth 0 deg, inclination 60 deg -> minor/major = cos(60) = 0.5)
    let horiz = StylusDab::new([128.0, 128.0], 1.0, 60.0, 0.0, 0.0);
    surface.stroke_tilt(0, &[horiz], RED, 1.0).unwrap();

    // Layer 1: Orthogonal vertical tilt (azimuth 90 deg, inclination 60 deg)
    let vert = StylusDab::new([128.0, 128.0], 1.0, 0.0, 60.0, 0.0);
    surface.stroke_tilt(1, &[vert], RED, 1.0).unwrap();

    // Layer 2: Diagonal +45 deg via barrel rotation
    let diag_pos = StylusDab::new([128.0, 128.0], 1.0, 60.0, 0.0, 45.0);
    surface.stroke_tilt(2, &[diag_pos], RED, 1.0).unwrap();

    // Layer 3: Orthogonal diagonal +135 deg via barrel rotation
    let diag_neg = StylusDab::new([128.0, 128.0], 1.0, 60.0, 0.0, 135.0);
    surface.stroke_tilt(3, &[diag_neg], RED, 1.0).unwrap();

    let measure_footprint = |layer: usize| {
        let store = surface.document().layers()[layer].tiles();
        let mut min_x = u32::MAX;
        let mut max_x = 0u32;
        let mut min_y = u32::MAX;
        let mut max_y = 0u32;
        let mut sum_xx = 0.0f64;
        let mut sum_yy = 0.0f64;
        let mut sum_xy = 0.0f64;
        let mut weight = 0.0f64;
        for y in 0..256 {
            for x in 0..256 {
                let a = f64::from(pixel_at(store, x, y)[3]);
                if a > 0.0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    let dx = f64::from(x) - 128.0;
                    let dy = f64::from(y) - 128.0;
                    sum_xx += a * dx * dx;
                    sum_yy += a * dy * dy;
                    sum_xy += a * dx * dy;
                    weight += a;
                }
            }
        }
        assert!(weight > 100.0, "expected substantial painted footprint");
        (
            max_x - min_x + 1,
            max_y - min_y + 1,
            sum_xx / weight,
            sum_yy / weight,
            sum_xy / weight,
        )
    };

    let (hw, hh, h_xx, h_yy, h_xy) = measure_footprint(0);
    let (vw, vh, v_xx, v_yy, v_xy) = measure_footprint(1);

    // At pressure 1.0, diameter = 64 -> major radius = 32, minor radius = 16.
    // Width/height ratio should be ~2:1 for horizontal and ~1:2 for vertical.
    assert!(
        f64::from(hw) / f64::from(hh) > 1.85,
        "horizontal tilt should elongate along X: width={hw}, height={hh}"
    );
    assert!(
        f64::from(vh) / f64::from(vw) > 1.85,
        "vertical tilt should elongate along Y: width={vw}, height={vh}"
    );
    assert_eq!(hw, vh, "orthogonal tilts should have symmetric major span");
    assert_eq!(hh, vw, "orthogonal tilts should have symmetric minor span");
    // Variance ratio for 2:1 ellipse is 4:1.
    assert!(h_xx > 3.5 * h_yy, "h_xx={h_xx}, h_yy={h_yy}");
    assert!(v_yy > 3.5 * v_xx, "v_xx={v_xx}, v_yy={v_yy}");
    assert!(h_xy.abs() < 1e-6 && v_xy.abs() < 1e-6);

    // Direct pixel checks on major vs minor axes.
    let s0 = surface.document().layers()[0].tiles();
    let s1 = surface.document().layers()[1].tiles();
    assert_eq!(pixel_at(s0, 128 + 28, 128), RED);
    assert_eq!(pixel_at(s0, 128, 128 + 28), [0.0; 4]);
    assert_eq!(pixel_at(s1, 128, 128 + 28), RED);
    assert_eq!(pixel_at(s1, 128 + 28, 128), [0.0; 4]);

    // Diagonal +45 vs +135 covariance sign & diagonal pixel probes.
    let (_, _, _, _, d45_xy) = measure_footprint(2);
    let (_, _, _, _, d135_xy) = measure_footprint(3);
    assert!(
        d45_xy > 50.0,
        "+45 deg tilt must have strongly positive xy covariance, got {d45_xy}"
    );
    assert!(
        d135_xy < -50.0,
        "+135 deg tilt must have strongly negative xy covariance, got {d135_xy}"
    );
    let s2 = surface.document().layers()[2].tiles();
    let s3 = surface.document().layers()[3].tiles();
    // (20, 20) has distance 28.28 along +45 deg major axis (< 32) and 0 along minor axis.
    assert_eq!(pixel_at(s2, 128 + 20, 128 + 20), RED);
    assert_eq!(pixel_at(s2, 128 + 20, 128 - 20), [0.0; 4]);
    assert_eq!(pixel_at(s3, 128 + 20, 128 - 20), RED);
    assert_eq!(pixel_at(s3, 128 + 20, 128 + 20), [0.0; 4]);

    // Zero tilt matches RoundDab / PaintSurface::stroke bit-for-bit.
    let mut round_ref = make_surface(256, 256, 1, 4 * MIB);
    let mut tilt_zero = make_surface(256, 256, 1, 4 * MIB);
    let ink = [0.6, 0.2, 0.1, 0.8];
    round_ref
        .stroke(
            0,
            &[PressureDab {
                center: [120.25, 110.75],
                pressure: 0.75,
            }],
            ink,
            0.4,
        )
        .unwrap();
    tilt_zero
        .stroke_tilt(
            0,
            &[StylusDab::from_pressure(PressureDab {
                center: [120.25, 110.75],
                pressure: 0.75,
            })],
            ink,
            0.4,
        )
        .unwrap();
    assert_eq!(
        round_ref.document().layers()[0].tiles().tile_at(0, 0),
        tilt_zero.document().layers()[0].tiles().tile_at(0, 0)
    );
}

#[test]
fn tilt_validation_rejects_bad_inputs_atomically() {
    let mut surface = make_surface(256, 256, 1, 4 * MIB);
    let good = StylusDab::new([64.0, 64.0], 0.8, 30.0, 10.0, 0.0);

    assert_eq!(
        surface.stroke_tilt(
            0,
            &[good, StylusDab::new([80.0, 80.0], 0.8, 95.0, 0.0, 0.0)],
            RED,
            0.5
        ),
        Err(PaintError::InvalidTilt)
    );
    assert_eq!(
        surface.stroke_tilt(
            0,
            &[good, StylusDab::new([80.0, 80.0], 0.8, 0.0, 0.0, 360.0)],
            RED,
            0.5
        ),
        Err(PaintError::InvalidRotation)
    );
    assert_eq!(
        surface.stroke_stylus(
            0,
            &[good],
            RED,
            BrushOptions {
                size_scale: 0.0,
                ..BrushOptions::default()
            }
        ),
        Err(PaintError::InvalidDiameter)
    );
    assert_eq!(
        surface.stroke_stylus(
            0,
            &[good],
            RED,
            BrushOptions {
                opacity_scale: 1.5,
                ..BrushOptions::default()
            }
        ),
        Err(PaintError::InvalidOpacity)
    );
    assert!(surface.document().layers()[0].tiles().is_empty());
    assert_eq!(surface.history_bytes(), 0);

    // Direct TiltDab validation check
    let bad_ellipse = TiltEllipse {
        major_axis: 1.0,
        minor_axis: 1.5,
        angle_degrees: 0.0,
    };
    assert_eq!(
        TiltDab::new(10.0, 0.5, 1.0, bad_ellipse),
        Err(PaintError::InvalidTilt)
    );
}

#[test]
fn stabilizer_dampens_high_frequency_jitter_and_preserves_exact_endpoint() {
    // Build a jittery horizontal path with alternating +/- 12 px noise, ending at a sharp corner.
    let mut raw = Vec::new();
    for i in 0..48 {
        let x = 24.0 + f64::from(i) * 4.0;
        let jitter = if i % 2 == 0 { 12.0 } else { -12.0 };
        raw.push(StylusDab::new([x, 128.0 + jitter], 1.0, 0.0, 0.0, 0.0));
    }
    let true_endpoint = [224.0, 164.0];
    raw.push(StylusDab::new(true_endpoint, 1.0, 0.0, 0.0, 0.0));

    let stabilized = stabilize_stylus_dabs(&raw).unwrap();

    // 1. Interior high-frequency jitter is strongly dampened.
    let raw_rms = (raw[16..48]
        .iter()
        .map(|d| (d.center[1] - 128.0).powi(2))
        .sum::<f64>()
        / 32.0)
        .sqrt();
    let stab_rms = (stabilized[16..48]
        .iter()
        .map(|d| (d.center[1] - 128.0).powi(2))
        .sum::<f64>()
        / 32.0)
        .sqrt();
    assert!(
        stab_rms < raw_rms * 0.4,
        "stabilizer must strongly dampen high-frequency jitter: raw_rms={raw_rms}, stab_rms={stab_rms}"
    );

    // 2. Endpoint fidelity: flushed final dab lands on the exact raw endpoint.
    let final_center = stabilized.last().unwrap().center;
    let endpoint_error =
        (final_center[0] - true_endpoint[0]).hypot(final_center[1] - true_endpoint[1]);
    assert!(
        endpoint_error <= 1e-9,
        "stabilized stroke must flush to exact endpoint; got {final_center:?}, expected {true_endpoint:?}"
    );

    // 3. Interactive StrokeStabilizer matches batch endpoint fidelity and resets cleanly.
    let mut interactive = StrokeStabilizer::new();
    for &sample in &raw {
        let _ = interactive.push(sample).unwrap();
    }
    let flushed = interactive.finish().expect("pen-up must emit endpoint");
    assert_eq!(flushed.center, true_endpoint);
    assert_eq!(interactive.finish(), None);

    // 4. Painted raster layers: stabilized stroke has strictly narrower vertical envelope
    // along the interior segment AND inks the true endpoint pixel.
    let mut surface = make_surface(256, 256, 2, 8 * MIB);
    let raw_opts = BrushOptions {
        size_scale: 0.125, // 8 px diameter at pressure 1.0
        hardness: 1.0,
        opacity_scale: 1.0,
        stabilize: false,
    };
    let stab_opts = BrushOptions {
        stabilize: true,
        ..raw_opts
    };
    surface.stroke_stylus(0, &raw, RED, raw_opts).unwrap();
    let stab_change = surface.stroke_stylus(1, &raw, RED, stab_opts).unwrap();
    assert!(stab_change.tiles.contains(&(0, 0)));

    let vertical_span = |layer: usize| {
        let store = surface.document().layers()[layer].tiles();
        let mut min_y = u32::MAX;
        let mut max_y = 0u32;
        for x in 96..192 {
            for y in 0..256 {
                if pixel_at(store, x, y)[3] > 0.0 {
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        max_y - min_y
    };
    let raw_span = vertical_span(0);
    let stab_span = vertical_span(1);
    assert!(
        stab_span + 8 < raw_span,
        "stabilized raster stroke must be much smoother: raw_span={raw_span}, stab_span={stab_span}"
    );

    // Exact endpoint pixel must be painted on the stabilized layer!
    let stab_store = surface.document().layers()[1].tiles();
    assert_eq!(pixel_at(stab_store, 224, 164), RED);

    // Undo / redo restores cleanly.
    assert_eq!(surface.undo().unwrap(), stab_change);
    assert!(surface.document().layers()[1].tiles().is_empty());
    assert_eq!(surface.redo().unwrap(), stab_change);
    assert_eq!(
        pixel_at(surface.document().layers()[1].tiles(), 224, 164),
        RED
    );
}

#[test]
fn smudge_carries_pigment_across_boundary_and_conserves_mass() {
    // 512x256 canvas with a vertical color boundary right on the tile edge x = 256:
    // left tile (0, 0) is opaque RED, right tile (1, 0) is opaque BLUE.
    let (width, height) = (512, 256);
    let two_tone = fill_region(width, height, |x, _y| if x < 256 { RED } else { BLUE });
    let uniform_color = [0.8, 0.4, 0.2, 1.0]; // exact u8 multiples: [204, 102, 51, 255]
    let uniform = fill_region(width, height, |_x, _y| uniform_color);

    let mut doc = Document::new(width, height).unwrap();
    doc.push_layer(Layer::new(two_tone, 1.0, BlendMode::Normal, None).unwrap());
    doc.push_layer(Layer::new(uniform, 1.0, BlendMode::Normal, None).unwrap());
    let mut surface = PaintSurface::new(doc, 16 * MIB);

    // --- Case A: Two-tone boundary across tile seam (0, 0) -> (1, 0) ---
    let before_two = layer_channel_sums(surface.document().layers()[0].tiles(), width, height);
    let centers: Vec<[f64; 2]> = (224..=288)
        .step_by(2)
        .map(|x| [f64::from(x), 128.0])
        .collect();
    let change = surface.smudge(0, &centers, 24.0, 0.6, 1.0).unwrap();
    assert_eq!(change.layer, 0);
    assert_eq!(change.tiles, BTreeSet::from([(0, 0), (1, 0)]));

    let store0 = surface.document().layers()[0].tiles();
    assert_all_pixels_valid_premultiplied(store0, width, height);

    // Red pigment must be carried into the blue half (x >= 256) and blend with blue.
    let carried_red_sum: f64 = (256..288)
        .map(|x| f64::from(pixel_at(store0, x, 128)[0]))
        .sum();
    let blended_pixels = (256..288)
        .filter(|&x| {
            let p = pixel_at(store0, x, 128);
            p[0] > 0.05 && p[2] > 0.05
        })
        .count();
    assert!(
        carried_red_sum > 2.0,
        "expected red carried across boundary, sum={carried_red_sum}"
    );
    assert!(
        blended_pixels >= 4,
        "expected smooth red+blue blended zone, count={blended_pixels}"
    );

    // Total color & alpha mass across the entire layer must be conserved.
    let after_two = layer_channel_sums(store0, width, height);
    for c in 0..4 {
        let diff = (after_two[c] - before_two[c]).abs();
        assert!(
            diff < 1e-2,
            "two-tone channel {c} mass not conserved: before={}, after={}, diff={diff}",
            before_two[c],
            after_two[c]
        );
    }

    // Undo restores exact pre-smudge state; redo restores smudged state.
    let post_smudge_tile_1 = store0.tile_at(1, 0).cloned();
    assert_eq!(surface.undo().unwrap(), change);
    assert_eq!(
        pixel_at(surface.document().layers()[0].tiles(), 260, 128),
        BLUE
    );
    assert_eq!(surface.redo().unwrap(), change);
    assert_eq!(
        surface.document().layers()[0].tiles().tile_at(1, 0),
        post_smudge_tile_1.as_ref()
    );

    // --- Case B: Uniform opaque region conserves total mass with zero loss/gain ---
    let before_uni = layer_channel_sums(surface.document().layers()[1].tiles(), width, height);
    let _ = surface.smudge(1, &centers, 24.0, 0.6, 1.0).unwrap();
    let store1 = surface.document().layers()[1].tiles();
    assert_all_pixels_valid_premultiplied(store1, width, height);
    let after_uni = layer_channel_sums(store1, width, height);
    for c in 0..4 {
        let diff = (after_uni[c] - before_uni[c]).abs();
        assert!(
            diff < 1e-2,
            "uniform channel {c} mass not conserved: before={}, after={}, diff={diff}",
            before_uni[c],
            after_uni[c]
        );
    }

    // --- Case C: Opaque-to-transparent smudge via direct TileStore API ---
    let mut store = TileStore::new();
    let patch_dab = StylusDab::new([40.0, 40.0], 0.5, 0.0, 0.0, 0.0);
    stamp_tilt_dabs(
        &mut store,
        128,
        128,
        &[patch_dab],
        RED,
        BrushOptions::new(1.0),
    )
    .unwrap();
    let before_trans = layer_channel_sums(&store, 128, 128);
    let drag: Vec<[f64; 2]> = (40..=90).step_by(2).map(|x| [f64::from(x), 40.0]).collect();
    let dirty = smudge_tiles(&mut store, 128, 128, &drag, 16.0, 0.5, 1.0).unwrap();
    assert_eq!(dirty, BTreeSet::from([(0, 0)]));
    assert_all_pixels_valid_premultiplied(&store, 128, 128);
    let carried_into_blank: f64 = (65..90)
        .map(|x| f64::from(pixel_at(&store, x, 40)[3]))
        .sum();
    assert!(
        carried_into_blank > 0.5,
        "expected pigment carried into transparent region, alpha sum={carried_into_blank}"
    );
    let after_trans = layer_channel_sums(&store, 128, 128);
    // Tolerance allows at most 0.5/255 per touched pixel from initial f32->u8 quantization.
    for c in 0..4 {
        let diff = (after_trans[c] - before_trans[c]).abs();
        assert!(
            diff < 1.0,
            "transparent-boundary channel {c} mass drifted: before={}, after={}, diff={diff}",
            before_trans[c],
            after_trans[c]
        );
    }
}

#[test]
fn smudge_validation_rejects_bad_inputs_atomically_and_stabilized_smudge_works() {
    let mut doc = Document::new(256, 256).unwrap();
    let initial = fill_region(256, 256, |x, _y| if x < 128 { RED } else { BLUE });
    doc.push_layer(Layer::new(initial.clone(), 1.0, BlendMode::Normal, None).unwrap());
    let mut surface = PaintSurface::new(doc, MIB);

    assert_eq!(
        surface.smudge(1, &[[100.0, 100.0]], 16.0, 0.5, 1.0),
        Err(PaintError::MissingLayer)
    );
    assert_eq!(
        surface.smudge(0, &[], 16.0, 0.5, 1.0),
        Err(PaintError::EmptyStroke)
    );
    assert_eq!(
        surface.smudge(0, &[[100.0, 100.0], [300.0, 100.0]], 16.0, 0.5, 1.0),
        Err(PaintError::InvalidCenter)
    );
    assert_eq!(
        surface.smudge(0, &[[100.0, 100.0]], 0.0, 0.5, 1.0),
        Err(PaintError::InvalidDiameter)
    );
    assert_eq!(
        surface.smudge(0, &[[100.0, 100.0]], 16.0, 1.5, 1.0),
        Err(PaintError::InvalidHardness)
    );
    assert_eq!(
        surface.smudge(0, &[[100.0, 100.0]], 16.0, 0.5, -0.1),
        Err(PaintError::InvalidOpacity)
    );
    assert_eq!(
        surface.document().layers()[0].tiles().tile_at(0, 0),
        initial.tile_at(0, 0)
    );
    assert_eq!(surface.history_bytes(), 0);

    // Stabilized smudge carries pigment across boundary while conserving mass.
    let before = layer_channel_sums(surface.document().layers()[0].tiles(), 256, 256);
    let mut jittery = Vec::new();
    for i in 0..25 {
        let x = 104.0 + f64::from(i) * 2.0;
        let y = 128.0 + if i % 2 == 0 { 6.0 } else { -6.0 };
        jittery.push([x, y]);
    }
    let change = surface
        .smudge_stabilized(0, &jittery, 16.0, 0.5, 1.0)
        .unwrap();
    assert_eq!(change.tiles, BTreeSet::from([(0, 0)]));
    let store = surface.document().layers()[0].tiles();
    assert_all_pixels_valid_premultiplied(store, 256, 256);
    let after = layer_channel_sums(store, 256, 256);
    for c in 0..4 {
        assert!((after[c] - before[c]).abs() < 1e-2);
    }
}

#[test]
fn tile_clipped_tilt_dabs_match_full_canvas_bit_for_bit_and_mark_dirty_tiles() {
    let (width, height) = (320, 320);
    let dabs = vec![
        StylusDab::new([250.0, 250.0], 0.9, 55.0, 15.0, 25.0),
        StylusDab::new([260.0, 258.0], 0.85, 45.0, -25.0, 10.0),
        StylusDab::new([272.0, 265.0], 0.8, 30.0, 40.0, 90.0),
    ];
    let ink = [0.4, 0.2, 0.6, 0.75];
    let opts = BrushOptions {
        size_scale: 0.75,
        hardness: 0.45,
        opacity_scale: 0.9,
        stabilize: true,
    };

    let mut full = TileStore::new();
    let full_dirty = stamp_tilt_dabs(&mut full, width, height, &dabs, ink, opts).unwrap();
    assert_eq!(full_dirty, BTreeSet::from([(0, 0), (1, 0), (0, 1), (1, 1)]));

    let mut clipped = TileStore::new();
    let clips = iter_tile_clips(width as usize, height as usize, 64).unwrap();
    for clip in clips {
        let _ = stamp_tilt_dabs_clipped(&mut clipped, width, height, &dabs, ink, opts, clip.rect)
            .unwrap();
    }

    // Bit-for-bit equality across every tile.
    assert_eq!(full.len(), clipped.len());
    for coord in &full_dirty {
        assert_eq!(
            full.tile_at(coord.0, coord.1),
            clipped.tile_at(coord.0, coord.1),
            "clipped tile {coord:?} diverged from unclipped"
        );
    }

    // Invalid clip is rejected without mutation.
    assert_eq!(
        stamp_tilt_dabs_clipped(
            &mut clipped,
            width,
            height,
            &dabs,
            ink,
            opts,
            TileRect::new(300, 0, 64, 64)
        ),
        Err(PaintError::InvalidClip)
    );

    // PaintChange::mark_dirty integrates cleanly with brush_engine::tiles::DirtyTiles
    // and brush_engine::lag::LagRecorder is accessible via raster::brush_engine.
    let mut surface = make_surface(width, height, 1, 8 * MIB);
    let change = surface.stroke_stabilized(0, &dabs, ink, 0.5).unwrap();
    let mut dirty_tracker = DirtyTiles::new(width as usize, height as usize, 64).unwrap();
    let marked = change.mark_dirty(&mut dirty_tracker).unwrap();
    assert!(marked > 0);
    assert!(dirty_tracker.contains(TileCoord::new(3, 3)));
    assert!(dirty_tracker.contains(TileCoord::new(4, 4)));

    let mut lag = LagRecorder::new();
    assert_eq!(
        lag.record(100, 90, 120),
        Err(LagError::RasterBeforeInput {
            t0_us: 100,
            t1_us: 90
        })
    );
    lag.record(100, 150, 220).unwrap();
    assert_eq!(lag.stats().unwrap().end_to_end.p50_us, 120);
}

#[test]
fn surface_layers_compose_with_multiply_and_mask() {
    let mut surface = make_surface(128, 128, 1, 8 * MIB);
    let base = StylusDab::new([64.0, 64.0], 1.0, 0.0, 0.0, 0.0);
    surface
        .stroke_tilt(0, &[base], [0.8, 0.6, 0.4, 1.0], 1.0)
        .unwrap();

    // Push a Multiply layer with a half-canvas mask (x >= 64 enabled).
    let mut mask = Mask::new();
    let mut mask_vals = vec![0.0f32; TILE_PIXEL_COUNT];
    for y in 0..128 {
        for x in 64..128 {
            mask_vals[y * TILE_SIZE + x] = 1.0;
        }
    }
    mask.write_tile(0, 0, mask_vals).unwrap();
    surface.push_layer(Layer::new(TileStore::new(), 1.0, BlendMode::Multiply, Some(mask)).unwrap());
    surface
        .stroke_tilt(1, &[base], [0.5, 0.5, 0.5, 1.0], 1.0)
        .unwrap();

    let composed = composite_document(&surface.into_document()).unwrap();
    let left = pixel_at(&composed, 56, 64);
    let right = pixel_at(&composed, 72, 64);
    // Left is unmasked -> stays [0.8, 0.6, 0.4, 1.0]; right is multiplied by 0.5 -> [0.4, 0.3, 0.2, 1.0].
    assert!((left[0] - 0.8).abs() < 1e-5);
    assert!((right[0] - 0.4).abs() < 1e-5);
    assert!((right[1] - 0.3).abs() < 1e-5);
    assert!((right[2] - 0.2).abs() < 1e-5);
}
