use std::path::Path;

use compositor::{
    ChromaKeyParams, ColorWheelsGrade, CompGraph, CompOp, CompositorConfig, GraphError, ImageError,
    ImageRgba, MergeMode, NodeId,
};
use foundation::jobs::ThreadPool;

const WORKER_COUNTS: [usize; 4] = [1, 2, 4, 8];

fn load_cfg() -> CompositorConfig {
    CompositorConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn assert_bit_exact_rgba(actual: &ImageRgba, expected: &ImageRgba, label: &str) {
    assert_eq!(actual.width, expected.width, "{label}: width mismatch");
    assert_eq!(actual.height, expected.height, "{label}: height mismatch");
    assert_eq!(
        actual.pixels.len(),
        expected.pixels.len(),
        "{label}: pixel count mismatch"
    );
    for (idx, (a, e)) in actual.pixels.iter().zip(expected.pixels.iter()).enumerate() {
        for c in 0..4 {
            assert_eq!(
                a[c].to_bits(),
                e[c].to_bits(),
                "{label}: pixel {idx} channel {c} mismatch (actual={}, expected={})",
                a[c],
                e[c]
            );
        }
    }
}

fn synthetic_layer(w: usize, h: usize, max_dim: usize, seed: u32) -> ImageRgba {
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let mut v = (x as u32)
                .wrapping_mul(374_761_393)
                .wrapping_add((y as u32).wrapping_mul(668_265_263))
                .wrapping_add(seed.wrapping_mul(2_246_822_519));
            v ^= v >> 13;
            v = v.wrapping_mul(1_274_126_177);
            v ^= v >> 16;
            let r = (v & 0xFF) as f32 / 255.0;
            let g = ((v >> 8) & 0xFF) as f32 / 255.0;
            let b = ((v >> 16) & 0xFF) as f32 / 255.0;
            let a = 0.25 + 0.75 * (((v >> 24) & 0xFF) as f32 / 255.0);
            pixels.push([r, g, b, a]);
        }
    }
    ImageRgba::from_pixels(w, h, max_dim, pixels).unwrap()
}

fn chroma_screen_layer(w: usize, h: usize, max_dim: usize, seed: u32) -> ImageRgba {
    let mut img = synthetic_layer(w, h, max_dim, seed);
    for y in 0..h {
        for x in 0..w {
            if (x + y + seed as usize).is_multiple_of(3) {
                img.pixels[y * w + x] = [0.06, 0.88, 0.14, 1.0];
            }
        }
    }
    img
}

fn build_multi_layer_fused_graph(w: usize, h: usize) -> (CompGraph, NodeId) {
    let cfg = load_cfg();
    let bg = synthetic_layer(w, h, cfg.max_dim, 1);
    let mid = chroma_screen_layer(w, h, cfg.max_dim, 2);
    let fg = chroma_screen_layer(w, h, cfg.max_dim, 3);
    let accent = synthetic_layer(w, h, cfg.max_dim, 4);

    let grade_warm = ColorWheelsGrade {
        lift: [0.015, -0.008, -0.012],
        gamma: [1.12, 0.98, 0.91],
        gain: [1.18, 0.96, 0.88],
        saturation: 1.22,
        exposure_stops: 0.25,
    };
    let grade_cool = ColorWheelsGrade {
        lift: [-0.01, 0.005, 0.02],
        gamma: [0.94, 1.03, 1.08],
        gain: [0.92, 1.04, 1.15],
        saturation: 0.87,
        exposure_stops: -0.15,
    };
    let grade_final = ColorWheelsGrade {
        lift: [0.003, 0.002, -0.004],
        gamma: [1.0, 1.05, 0.97],
        gain: [1.05, 0.99, 1.02],
        saturation: 1.08,
        exposure_stops: 0.05,
    };

    let mut graph = CompGraph::new(cfg.max_nodes);
    let bg_id = graph.add_node(CompOp::Source(bg)).unwrap();
    let mid_id = graph.add_node(CompOp::Source(mid)).unwrap();
    let fg_id = graph.add_node(CompOp::Source(fg)).unwrap();
    let accent_id = graph.add_node(CompOp::Source(accent)).unwrap();

    let bg_graded = graph
        .add_node(CompOp::ColorGrade {
            input: bg_id,
            grade: grade_cool,
        })
        .unwrap();
    let mid_keyed = graph
        .add_node(CompOp::ChromaKey {
            input: mid_id,
            params: ChromaKeyParams::default(),
        })
        .unwrap();
    let mid_graded = graph
        .add_node(CompOp::ColorGrade {
            input: mid_keyed,
            grade: grade_warm,
        })
        .unwrap();
    let comp_1 = graph
        .add_node(CompOp::TransformOver {
            bg: bg_graded,
            fg: mid_graded,
            dx: 2.375,
            dy: -1.625,
        })
        .unwrap();

    let fg_keyed = graph
        .add_node(CompOp::ChromaKey {
            input: fg_id,
            params: ChromaKeyParams {
                screen_rgb: [0.06, 0.88, 0.14],
                tolerance_low: 0.15,
                tolerance_high: 0.45,
                spill_suppress: 0.65,
            },
        })
        .unwrap();
    let fg_graded = graph
        .add_node(CompOp::ColorGrade {
            input: fg_keyed,
            grade: grade_warm,
        })
        .unwrap();
    let comp_2 = graph
        .add_node(CompOp::TransformOver {
            bg: comp_1,
            fg: fg_graded,
            dx: -3.25,
            dy: 4.125,
        })
        .unwrap();

    // Third transform layer crosses tile boundaries and exercises out-of-range tiles on narrow edges.
    let comp_3 = graph
        .add_node(CompOp::TransformOver {
            bg: comp_2,
            fg: accent_id,
            dx: 5.5,
            dy: -2.25,
        })
        .unwrap();
    let root = graph
        .add_node(CompOp::ColorGrade {
            input: comp_3,
            grade: grade_final,
        })
        .unwrap();
    (graph, root)
}

#[test]
fn parallel_parity_multi_layer_fused_and_edge_tiles() {
    // Includes exact multiples, partial edge tiles for 8/16/32,
    // tall frames (band-parallel path: tiles_y >= workers),
    // and short wide frames (tile-parallel fallback path: tiles_y < workers).
    let dims = [
        (1, 1),
        (7, 1),
        (1, 7),
        (17, 17),
        (33, 35),
        (53, 37),
        (137, 73),
        (192, 11),
        (65, 257),
    ];

    for (w, h) in dims {
        let (mut graph, root) = build_multi_layer_fused_graph(w, h);
        let reference = graph.eval(root).unwrap();
        let ref_u8 = reference.to_rgba8();
        let seq_fused = graph.eval_fused(root).unwrap();
        let (sw, sh, seq_u8) = graph.eval_fused_rgba8(root).unwrap();
        assert_eq!((sw, sh), (w, h));
        assert_bit_exact_rgba(
            &seq_fused,
            &reference,
            &format!("{w}x{h} eval_fused vs eval"),
        );
        assert_eq!(seq_u8, ref_u8, "{w}x{h} eval_fused_rgba8 vs eval.to_rgba8");

        let pool_1 = ThreadPool::new(1);
        let single_worker_f32 = graph.eval_fused_with_pool(root, &pool_1).unwrap();
        let (w1, h1, single_worker_u8) = graph.eval_fused_rgba8_with_pool(root, &pool_1).unwrap();
        assert_eq!((w1, h1), (w, h));
        assert_bit_exact_rgba(
            &single_worker_f32,
            &seq_fused,
            &format!("{w}x{h} 1w vs seq"),
        );
        assert_eq!(single_worker_u8, seq_u8, "{w}x{h} 1w rgba8 vs seq");

        for workers in WORKER_COUNTS {
            let pool = ThreadPool::new(workers);
            let par_f32 = graph.eval_fused_with_pool(root, &pool).unwrap();
            let (pw, ph, par_u8) = graph.eval_fused_rgba8_with_pool(root, &pool).unwrap();
            assert_eq!((pw, ph), (w, h));
            assert_bit_exact_rgba(
                &par_f32,
                &single_worker_f32,
                &format!("{w}x{h} {workers}w vs 1w"),
            );
            assert_eq!(par_u8, single_worker_u8, "{w}x{h} {workers}w rgba8 vs 1w");
        }
    }
}

#[test]
fn parallel_parity_single_transform_16x16_and_point_chain() {
    let cfg = load_cfg();
    let (w, h) = (149, 131);
    let bg = synthetic_layer(w, h, cfg.max_dim, 10);
    let fg = chroma_screen_layer(w, h, cfg.max_dim, 11);
    let grade = ColorWheelsGrade {
        lift: [0.02, -0.01, 0.0],
        gamma: [1.1, 1.0, 0.9],
        gain: [1.15, 0.95, 0.9],
        saturation: 1.15,
        exposure_stops: 0.2,
    };

    let mut graph = CompGraph::new(cfg.max_nodes);
    let bg_id = graph.add_node(CompOp::Source(bg)).unwrap();
    let fg_id = graph.add_node(CompOp::Source(fg)).unwrap();
    let keyed = graph
        .add_node(CompOp::ChromaKey {
            input: fg_id,
            params: ChromaKeyParams::default(),
        })
        .unwrap();
    let graded = graph
        .add_node(CompOp::ColorGrade {
            input: keyed,
            grade,
        })
        .unwrap();
    let over = graph
        .add_node(CompOp::TransformOver {
            bg: bg_id,
            fg: graded,
            dx: -1.75,
            dy: 2.35,
        })
        .unwrap();

    // Pure point-op chain (depth 0, 16x16 tiles).
    let chain_expected = graph.eval(graded).unwrap();
    // Single TransformOver (depth 1, 16x16 tiles).
    let over_expected = graph.eval(over).unwrap();

    // Also test shift that puts entire edge tiles outside fg bounds.
    let shifted_far = graph
        .add_node(CompOp::TransformOver {
            bg: bg_id,
            fg: graded,
            dx: 60.5,
            dy: -40.25,
        })
        .unwrap();
    let far_expected = graph.eval(shifted_far).unwrap();

    for (label, root, expected) in [
        ("point_chain", graded, &chain_expected),
        ("single_transform", over, &over_expected),
        ("shifted_far", shifted_far, &far_expected),
    ] {
        let pool_1 = ThreadPool::new(1);
        let one_f32 = graph.eval_fused_with_pool(root, &pool_1).unwrap();
        let (_, _, one_u8) = graph.eval_fused_rgba8_with_pool(root, &pool_1).unwrap();
        assert_bit_exact_rgba(&one_f32, expected, &format!("{label} 1w vs eval"));
        assert_eq!(one_u8, expected.to_rgba8(), "{label} 1w rgba8 vs eval");

        for workers in [2, 4, 8] {
            let pool = ThreadPool::new(workers);
            let par_f32 = graph.eval_fused_with_pool(root, &pool).unwrap();
            let (_, _, par_u8) = graph.eval_fused_rgba8_with_pool(root, &pool).unwrap();
            assert_bit_exact_rgba(&par_f32, &one_f32, &format!("{label} {workers}w vs 1w"));
            assert_eq!(par_u8, one_u8, "{label} {workers}w rgba8 vs 1w");
        }
    }
}

#[test]
fn parallel_parity_unfused_merge_fallback() {
    let cfg = load_cfg();
    let (w, h) = (75, 59);
    let bg = synthetic_layer(w, h, cfg.max_dim, 21);
    let fg = chroma_screen_layer(w, h, cfg.max_dim, 22);
    let grade = ColorWheelsGrade {
        lift: [0.01, -0.02, 0.015],
        gamma: [1.05, 0.95, 1.0],
        gain: [1.1, 1.02, 0.93],
        saturation: 1.12,
        exposure_stops: 0.1,
    };

    let mut graph = CompGraph::new(cfg.max_nodes);
    let bg_id = graph.add_node(CompOp::Source(bg)).unwrap();
    let fg_id = graph.add_node(CompOp::Source(fg)).unwrap();
    let graded = graph
        .add_node(CompOp::ColorGrade {
            input: fg_id,
            grade,
        })
        .unwrap();
    let merged = graph
        .add_node(CompOp::Merge {
            bg: bg_id,
            fg: graded,
            mode: MergeMode::Multiply,
            mix: 0.72,
        })
        .unwrap();

    let expected = graph.eval(merged).unwrap();
    let expected_u8 = expected.to_rgba8();

    for workers in WORKER_COUNTS {
        let pool = ThreadPool::new(workers);
        let got = graph.eval_fused_with_pool(merged, &pool).unwrap();
        let (gw, gh, got_u8) = graph.eval_fused_rgba8_with_pool(merged, &pool).unwrap();
        assert_eq!((gw, gh), (w, h));
        assert_bit_exact_rgba(&got, &expected, &format!("unfused merge {workers}w"));
        assert_eq!(got_u8, expected_u8, "unfused merge rgba8 {workers}w");
    }
}

#[test]
fn parallel_fused_propagates_graph_errors() {
    let cfg = load_cfg();
    let mut graph = CompGraph::new(cfg.max_nodes);
    let bg = ImageRgba::filled(37, 29, cfg.max_dim, [0.2, 0.3, 0.4, 1.0]).unwrap();
    let bad_fg = ImageRgba::filled(16, 16, cfg.max_dim, [0.5, 0.5, 0.5, 1.0]).unwrap();
    let bg_id = graph.add_node(CompOp::Source(bg)).unwrap();
    let bad_id = graph.add_node(CompOp::Source(bad_fg)).unwrap();
    let bad_over = graph
        .add_node(CompOp::TransformOver {
            bg: bg_id,
            fg: bad_id,
            dx: 0.0,
            dy: 0.0,
        })
        .unwrap();

    for workers in WORKER_COUNTS {
        let pool = ThreadPool::new(workers);
        assert_eq!(
            graph.eval_fused_with_pool(bad_over, &pool),
            Err(GraphError::Image(ImageError::InvalidDimensions))
        );
        assert_eq!(
            graph.eval_fused_rgba8_with_pool(bad_over, &pool),
            Err(GraphError::Image(ImageError::InvalidDimensions))
        );
        assert_eq!(
            graph.eval_fused_with_pool(999, &pool),
            Err(GraphError::MissingNode(999))
        );
    }
}
