use std::collections::{BTreeMap, BTreeSet};

use nodegraph::autolayout::{
    Direction, Layout, LayoutError, LayoutInput, LayoutOptions, NodeBox, count_crossings, layout,
};

fn box_node(id: u64, w: f32, h: f32) -> NodeBox {
    NodeBox { id, w, h }
}

fn uniform_nodes(ids: impl IntoIterator<Item = u64>, w: f32, h: f32) -> Vec<NodeBox> {
    ids.into_iter().map(|id| box_node(id, w, h)).collect()
}

/// Deterministic SplitMix64 PRNG for reproducible property tests across platforms.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.gen_range(i + 1);
            slice.swap(i, j);
        }
    }
}

/// Check core layout invariants:
/// - All and only input node ids appear in `positions` and `layers`.
/// - All coordinates are finite (no NaN or Inf).
/// - Every post-reversal edge strictly increases layer index.
/// - No two node boxes overlap anywhere in 2D space.
/// - Adjacent nodes within each layer respect `node_gap`.
fn assert_layout_invariants(input: &LayoutInput, options: &LayoutOptions, out: &Layout) {
    let boxes: BTreeMap<u64, NodeBox> = input.nodes.iter().map(|&n| (n.id, n)).collect();
    assert_eq!(out.positions.len(), boxes.len());

    let mut seen = BTreeSet::new();
    let mut layer_of = BTreeMap::new();
    for (layer_idx, layer) in out.layers.iter().enumerate() {
        assert!(!layer.is_empty(), "output layers must not be empty");
        for &id in layer {
            assert!(
                boxes.contains_key(&id),
                "unexpected node id {id} (possible leaked dummy)"
            );
            assert!(seen.insert(id), "duplicate node id {id} in output layers");
            layer_of.insert(id, layer_idx);
        }
    }
    assert_eq!(seen.len(), boxes.len());

    // Finite coordinates (no NaN or Inf).
    for (&id, &[x, y]) in &out.positions {
        assert!(boxes.contains_key(&id));
        assert!(x.is_finite(), "non-finite x for node {id}: {x}");
        assert!(y.is_finite(), "non-finite y for node {id}: {y}");
    }

    // Every edge goes from a lower layer to a higher layer after applying reversals.
    let mut rev_counts: BTreeMap<(u64, u64), usize> = BTreeMap::new();
    for &edge in &out.reversed_edges {
        *rev_counts.entry(edge).or_insert(0) += 1;
    }
    for &(u, v) in &input.edges {
        let directed = if let Some(c) = rev_counts.get_mut(&(u, v)) {
            if *c > 0 {
                *c -= 1;
                (v, u)
            } else {
                (u, v)
            }
        } else {
            (u, v)
        };
        assert!(
            layer_of[&directed.0] < layer_of[&directed.1],
            "edge {directed:?} does not go from lower to higher layer ({} -> {})",
            layer_of[&directed.0],
            layer_of[&directed.1]
        );
    }
    for (edge, rem) in rev_counts {
        assert_eq!(rem, 0, "reported reversed edge {edge:?} not found in input");
    }

    // Within-layer spacing check.
    let eps = 1e-3_f32;
    for layer in &out.layers {
        for pair in layer.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let pa = out.positions[&a];
            let pb = out.positions[&b];
            let ba = boxes[&a];
            match options.direction {
                Direction::LeftToRight => {
                    assert!(
                        pb[1] + eps >= pa[1] + ba.h + options.node_gap,
                        "within-layer vertical gap violated between {a} and {b}: {} vs {}",
                        pb[1],
                        pa[1] + ba.h + options.node_gap
                    );
                }
                Direction::TopToBottom => {
                    assert!(
                        pb[0] + eps >= pa[0] + ba.w + options.node_gap,
                        "within-layer horizontal gap violated between {a} and {b}: {} vs {}",
                        pb[0],
                        pa[0] + ba.w + options.node_gap
                    );
                }
            }
        }
    }

    // Global 2D AABB non-overlap check across all pairs of nodes.
    let ids: Vec<u64> = boxes.keys().copied().collect();
    for i in 0..ids.len() {
        for j in (i + 1)..ids.len() {
            let a = ids[i];
            let b = ids[j];
            let pa = out.positions[&a];
            let pb = out.positions[&b];
            let ba = boxes[&a];
            let bb = boxes[&b];

            let sep_x = pa[0] + ba.w <= pb[0] + eps || pb[0] + bb.w <= pa[0] + eps;
            let sep_y = pa[1] + ba.h <= pb[1] + eps || pb[1] + bb.h <= pa[1] + eps;
            assert!(
                sep_x || sep_y,
                "nodes {a} ({pa:?}, {}x{}) and {b} ({pb:?}, {}x{}) overlap",
                ba.w,
                ba.h,
                bb.w,
                bb.h
            );
        }
    }
}

#[test]
fn empty_graph() {
    let input = LayoutInput::default();
    let options = LayoutOptions::default();
    let out = layout(&input, &options).expect("empty graph should succeed");

    assert!(out.positions.is_empty());
    assert!(out.layers.is_empty());
    assert_eq!(out.crossings, 0);
    assert!(out.reversed_edges.is_empty());
}

#[test]
fn single_node() {
    let input = LayoutInput {
        nodes: vec![box_node(42, 120.0, 60.0)],
        edges: vec![],
    };
    let options = LayoutOptions::default();
    let out = layout(&input, &options).expect("single node should succeed");

    assert_layout_invariants(&input, &options, &out);
    assert_eq!(out.layers, vec![vec![42]]);
    assert_eq!(out.crossings, 0);
    assert!(out.reversed_edges.is_empty());
    // Centered on Y around 0.0: top-left y = -h/2 = -30.0.
    assert_eq!(out.positions[&42], [0.0, -30.0]);
}

#[test]
fn chain_of_five_gives_five_layers() {
    let input = LayoutInput {
        nodes: uniform_nodes(0..5, 100.0, 40.0),
        edges: vec![(0, 1), (1, 2), (2, 3), (3, 4)],
    };
    let options = LayoutOptions {
        layer_gap: 50.0,
        node_gap: 20.0,
        sweeps: 8,
        direction: Direction::LeftToRight,
    };
    let out = layout(&input, &options).expect("chain should succeed");

    assert_layout_invariants(&input, &options, &out);
    assert_eq!(
        out.layers,
        vec![vec![0], vec![1], vec![2], vec![3], vec![4]]
    );
    assert_eq!(out.crossings, 0);
    assert!(out.reversed_edges.is_empty());

    for i in 0..5u64 {
        let expected_x = (i as f32) * 150.0;
        assert_eq!(out.positions[&i], [expected_x, -20.0]);
    }
}

#[test]
fn diamond_layout() {
    let input = LayoutInput {
        nodes: uniform_nodes(0..4, 100.0, 40.0),
        edges: vec![(0, 1), (0, 2), (1, 3), (2, 3)],
    };
    let options = LayoutOptions {
        layer_gap: 50.0,
        node_gap: 20.0,
        ..LayoutOptions::default()
    };
    let out = layout(&input, &options).expect("diamond should succeed");

    assert_layout_invariants(&input, &options, &out);
    assert_eq!(out.layers, vec![vec![0], vec![1, 2], vec![3]]);
    assert_eq!(out.crossings, 0);
    assert_eq!(out.positions[&0], [0.0, -20.0]);
    // Layer 1 has two 40px nodes with 20px gap => total 100px => [-50, -10] and [10, 50].
    assert_eq!(out.positions[&1], [150.0, -50.0]);
    assert_eq!(out.positions[&2], [150.0, 10.0]);
    assert_eq!(out.positions[&3], [300.0, -20.0]);
}

#[test]
fn k33_complete_bipartite_reaches_known_minimum_crossings() {
    // Every 2-layer drawing of K_{3,3} has exactly C(3,2)*C(3,2) = 9 crossings.
    let mut edges = Vec::new();
    for u in 0..3u64 {
        for v in 3..6u64 {
            edges.push((u, v));
        }
    }
    let input = LayoutInput {
        nodes: uniform_nodes(0..6, 80.0, 40.0),
        edges,
    };
    let options = LayoutOptions::default();
    let out = layout(&input, &options).expect("K3,3 should succeed");

    assert_layout_invariants(&input, &options, &out);
    assert_eq!(out.layers.len(), 2);
    assert_eq!(out.crossings, 9);
    assert_eq!(count_crossings(&out.layers, &input.edges), 9);
}

#[test]
fn k33_minus_two_edges_reaches_known_minimum_crossings() {
    // K_{3,3} minus two disjoint edges (0, 3) and (2, 5):
    // Initial id order [0,1,2] / [3,4,5] has 9 crossings.
    // Reversing layer 1 to [5,4,3] puts missing edges on opposite diagonals,
    // achieving the exact known bipartite minimum of 2 crossings.
    let mut edges = Vec::new();
    for u in 0..3u64 {
        for v in 3..6u64 {
            if (u, v) != (0, 3) && (u, v) != (2, 5) {
                edges.push((u, v));
            }
        }
    }
    let input = LayoutInput {
        nodes: uniform_nodes(0..6, 80.0, 40.0),
        edges,
    };

    let initial = layout(
        &input,
        &LayoutOptions {
            sweeps: 0,
            ..LayoutOptions::default()
        },
    )
    .expect("initial ordering should succeed");
    assert_eq!(initial.crossings, 9);

    let out = layout(&input, &LayoutOptions::default()).expect("bipartite layout should succeed");
    assert_layout_invariants(&input, &LayoutOptions::default(), &out);
    assert_eq!(out.layers.len(), 2);
    assert_eq!(out.crossings, 2);
    assert_eq!(count_crossings(&out.layers, &input.edges), 2);
}

#[test]
fn long_edge_creates_dummies_absent_from_output() {
    // Two 3-node chains (0->2->4, 1->3->5) plus long edge (0->5) spanning L0->L2.
    // Initially the dummy for 0->5 sits after 3 in layer 1, crossing 1->3 (1 crossing).
    // Barycenter sweeps move the dummy between 2 and 3, reducing crossings to 0,
    // and the dummy is removed from final `layers` and `positions`.
    let input = LayoutInput {
        nodes: uniform_nodes(0..6, 90.0, 40.0),
        edges: vec![(0, 2), (2, 4), (1, 3), (3, 5), (0, 5)],
    };
    let options = LayoutOptions::default();

    let initial = layout(
        &input,
        &LayoutOptions {
            sweeps: 0,
            ..options
        },
    )
    .expect("initial long-edge layout should succeed");
    assert_eq!(initial.crossings, 1);

    let out = layout(&input, &options).expect("long-edge layout should succeed");
    assert_layout_invariants(&input, &options, &out);
    assert_eq!(out.layers.len(), 3);
    assert_eq!(out.crossings, 0);
    assert_eq!(out.positions.len(), 6);
    let total_layer_nodes: usize = out.layers.iter().map(Vec::len).sum();
    assert_eq!(total_layer_nodes, 6);
}

#[test]
fn long_edge_multi_layer_span_no_dummies_leaked() {
    let input = LayoutInput {
        nodes: uniform_nodes([10, 20, 30, 40, 50], 100.0, 40.0),
        edges: vec![(10, 20), (20, 30), (30, 40), (40, 50), (10, 50)],
    };
    let options = LayoutOptions::default();
    let out = layout(&input, &options).expect("multi-span long edge should succeed");

    assert_layout_invariants(&input, &options, &out);
    assert_eq!(
        out.layers,
        vec![vec![10], vec![20], vec![30], vec![40], vec![50]]
    );
    assert_eq!(out.positions.len(), 5);
}

#[test]
fn cycle_broken_with_stable_reversed_edge() {
    let base_nodes = uniform_nodes([10, 20, 30], 100.0, 40.0);
    let base_edges = vec![(10, 20), (20, 30), (30, 10)];

    let input_a = LayoutInput {
        nodes: base_nodes.clone(),
        edges: base_edges.clone(),
    };
    let input_b = LayoutInput {
        nodes: vec![base_nodes[2], base_nodes[0], base_nodes[1]],
        edges: vec![(30, 10), (20, 30), (10, 20)],
    };
    let options = LayoutOptions::default();

    let out_a = layout(&input_a, &options).expect("cycle a should succeed");
    let out_b = layout(&input_b, &options).expect("cycle b should succeed");

    assert_layout_invariants(&input_a, &options, &out_a);
    assert_eq!(out_a, out_b);
    assert_eq!(out_a.reversed_edges, vec![(30, 10)]);
    assert_eq!(out_a.layers, vec![vec![10], vec![20], vec![30]]);
}

#[test]
fn two_cycle_and_nested_cycles_broken_deterministically() {
    let input = LayoutInput {
        nodes: uniform_nodes(1..=5, 80.0, 40.0),
        edges: vec![
            (1, 2),
            (2, 1), // 2-cycle
            (2, 3),
            (3, 4),
            (4, 2), // cycle back to 2
            (4, 5),
            (5, 1), // outer cycle back to 1
        ],
    };
    let options = LayoutOptions::default();
    let out = layout(&input, &options).expect("nested cycles should succeed");

    assert_layout_invariants(&input, &options, &out);
    assert_eq!(out.reversed_edges, vec![(2, 1), (4, 2), (5, 1)]);
}

#[test]
fn self_loop_error() {
    let input = LayoutInput {
        nodes: uniform_nodes([1, 2], 80.0, 40.0),
        edges: vec![(1, 2), (2, 2)],
    };
    let err = layout(&input, &LayoutOptions::default()).unwrap_err();
    assert_eq!(err, LayoutError::SelfLoop(2));
}

#[test]
fn unknown_node_error() {
    let input_unknown_dst = LayoutInput {
        nodes: uniform_nodes([1, 2], 80.0, 40.0),
        edges: vec![(1, 99)],
    };
    assert_eq!(
        layout(&input_unknown_dst, &LayoutOptions::default()).unwrap_err(),
        LayoutError::UnknownNode(99)
    );

    let input_unknown_src = LayoutInput {
        nodes: uniform_nodes([1, 2], 80.0, 40.0),
        edges: vec![(77, 2)],
    };
    assert_eq!(
        layout(&input_unknown_src, &LayoutOptions::default()).unwrap_err(),
        LayoutError::UnknownNode(77)
    );

    let input_empty_nodes_with_edge = LayoutInput {
        nodes: vec![],
        edges: vec![(5, 6)],
    };
    assert_eq!(
        layout(&input_empty_nodes_with_edge, &LayoutOptions::default()).unwrap_err(),
        LayoutError::UnknownNode(5)
    );
}

#[test]
fn duplicate_id_error() {
    let input = LayoutInput {
        nodes: vec![
            box_node(3, 80.0, 40.0),
            box_node(1, 80.0, 40.0),
            box_node(3, 100.0, 50.0),
        ],
        edges: vec![],
    };
    let err = layout(&input, &LayoutOptions::default()).unwrap_err();
    assert_eq!(err, LayoutError::DuplicateId(3));
}

#[test]
fn invalid_sizes_options_and_overflow_fail_closed() {
    // Invalid node dimensions: NaN, Inf, -Inf, zero, negative.
    let bad_dims = [
        (f32::NAN, 40.0),
        (80.0, f32::NAN),
        (f32::INFINITY, 40.0),
        (80.0, f32::NEG_INFINITY),
        (0.0, 40.0),
        (80.0, 0.0),
        (-10.0, 40.0),
        (80.0, -1.0),
    ];
    for (w, h) in bad_dims {
        let input = LayoutInput {
            nodes: vec![box_node(1, w, h)],
            edges: vec![],
        };
        let err = layout(&input, &LayoutOptions::default()).unwrap_err();
        assert!(
            matches!(err, LayoutError::InvalidNodeSize { id: 1, .. }),
            "expected InvalidNodeSize for ({w}, {h}), got {err:?}"
        );
    }

    // Invalid options: NaN, Inf, negative gaps.
    let valid_input = LayoutInput {
        nodes: vec![box_node(1, 80.0, 40.0)],
        edges: vec![],
    };
    let bad_gaps = [
        (f32::NAN, 10.0),
        (10.0, f32::NAN),
        (f32::INFINITY, 10.0),
        (10.0, f32::NEG_INFINITY),
        (-1.0, 10.0),
        (10.0, -0.5),
    ];
    for (layer_gap, node_gap) in bad_gaps {
        let opts = LayoutOptions {
            layer_gap,
            node_gap,
            ..LayoutOptions::default()
        };
        let err = layout(&valid_input, &opts).unwrap_err();
        assert!(
            matches!(err, LayoutError::InvalidOptions { .. }),
            "expected InvalidOptions for ({layer_gap}, {node_gap}), got {err:?}"
        );
    }

    // Overflowing finite dimensions fail closed instead of producing Inf/NaN.
    let overflow_input = LayoutInput {
        nodes: vec![
            box_node(1, f32::MAX, 10.0),
            box_node(2, f32::MAX, 10.0),
            box_node(3, f32::MAX, 10.0),
        ],
        edges: vec![(1, 2), (2, 3)],
    };
    let err = layout(&overflow_input, &LayoutOptions::default()).unwrap_err();
    assert_eq!(err, LayoutError::CoordinateOverflow);
}

#[test]
fn permuting_input_order_gives_identical_output() {
    let base = LayoutInput {
        nodes: vec![
            box_node(101, 90.0, 30.0),
            box_node(7, 140.0, 50.0),
            box_node(55, 60.0, 40.0),
            box_node(12, 110.0, 45.0),
            box_node(999, 75.0, 35.0),
            box_node(3, 130.0, 60.0),
            box_node(42, 85.0, 25.0),
            box_node(18, 95.0, 55.0),
        ],
        edges: vec![
            (3, 7),
            (3, 12),
            (7, 42),
            (7, 999),
            (12, 18),
            (12, 55),
            (18, 101),
            (42, 101),
            (55, 999),
            (999, 101),
            (101, 7), // cycle back-edge
            (3, 101), // long edge
        ],
    };
    let options = LayoutOptions::default();
    let baseline = layout(&base, &options).expect("baseline should succeed");
    assert_layout_invariants(&base, &options, &baseline);

    let mut rng = SplitMix64::new(0x5EED_CAFE_1234_5678);
    for _ in 0..25 {
        let mut permuted = base.clone();
        rng.shuffle(&mut permuted.nodes);
        rng.shuffle(&mut permuted.edges);
        let out = layout(&permuted, &options).expect("permuted should succeed");
        assert_eq!(out, baseline);
    }
}

#[test]
fn no_overlap_property_on_30_random_dags_from_fixed_seed() {
    let mut rng = SplitMix64::new(0xD00D_F00D_2026_0030);

    for graph_idx in 0..30 {
        let n = 4 + rng.gen_range(22); // 4..=25 nodes
        let mut nodes = Vec::with_capacity(n);
        for i in 0..n {
            let id = (i as u64) * 7 + (rng.next_u64() % 5) + (graph_idx as u64) * 1000;
            let w = 40.0 + (rng.gen_range(160) as f32);
            let h = 24.0 + (rng.gen_range(80) as f32);
            nodes.push(box_node(id, w, h));
        }

        // Only add forward edges in topological index order -> guaranteed DAG.
        let mut edges = Vec::new();
        let edge_prob = 15 + rng.gen_range(35); // 15%..49%
        for i in 0..n {
            for j in (i + 1)..n {
                if rng.gen_range(100) < edge_prob {
                    edges.push((nodes[i].id, nodes[j].id));
                }
            }
        }

        // Scramble order to also exercise canonicalization.
        rng.shuffle(&mut nodes);
        rng.shuffle(&mut edges);

        let input = LayoutInput { nodes, edges };
        for direction in [Direction::LeftToRight, Direction::TopToBottom] {
            let options = LayoutOptions {
                layer_gap: 32.0 + (rng.gen_range(40) as f32),
                node_gap: 12.0 + (rng.gen_range(24) as f32),
                sweeps: 8,
                direction,
            };
            let initial = layout(
                &input,
                &LayoutOptions {
                    sweeps: 0,
                    ..options
                },
            )
            .expect("initial random DAG layout should succeed");
            let out = layout(&input, &options).expect("random DAG layout should succeed");

            assert_layout_invariants(&input, &options, &out);
            assert!(out.reversed_edges.is_empty(), "DAG must have no reversals");
            assert!(
                out.crossings <= initial.crossings,
                "graph {graph_idx} ({direction:?}): crossings {} exceeded initial {}",
                out.crossings,
                initial.crossings
            );
        }
    }
}

#[test]
fn crossings_never_higher_than_initial_order() {
    let mut rng = SplitMix64::new(0xC001_C0DE_9876_5432);

    for case in 0..20 {
        let layer_count = 2 + rng.gen_range(4); // 2..=5 layers
        let mut layer_nodes: Vec<Vec<u64>> = Vec::new();
        let mut next_id = 1u64;
        let mut nodes = Vec::new();
        for _ in 0..layer_count {
            let k = 3 + rng.gen_range(5); // 3..=7 nodes per layer
            let mut ids = Vec::with_capacity(k);
            for _ in 0..k {
                ids.push(next_id);
                nodes.push(box_node(next_id, 80.0, 40.0));
                next_id += 1;
            }
            layer_nodes.push(ids);
        }

        let mut edges = Vec::new();
        for l in 0..(layer_count - 1) {
            for &u in &layer_nodes[l] {
                for &v in &layer_nodes[l + 1] {
                    if rng.gen_range(100) < 45 {
                        edges.push((u, v));
                    }
                }
            }
        }

        let input = LayoutInput { nodes, edges };
        let initial = layout(
            &input,
            &LayoutOptions {
                sweeps: 0,
                ..LayoutOptions::default()
            },
        )
        .expect("0-sweep layout should succeed");

        for sweeps in [1, 2, 4, 8, 16] {
            let out = layout(
                &input,
                &LayoutOptions {
                    sweeps,
                    ..LayoutOptions::default()
                },
            )
            .expect("sweep layout should succeed");
            assert!(
                out.crossings <= initial.crossings,
                "case {case}, sweeps {sweeps}: {} > initial {}",
                out.crossings,
                initial.crossings
            );
        }
    }
}

#[test]
fn top_to_bottom_versus_left_to_right_axis_swap() {
    // 1. Square nodes: TopToBottom is an exact (x, y) <-> (y, x) swap of LeftToRight.
    let square_input = LayoutInput {
        nodes: uniform_nodes(0..5, 64.0, 64.0),
        edges: vec![(0, 1), (0, 2), (1, 3), (2, 3), (2, 4)],
    };
    let ltr_opts = LayoutOptions {
        layer_gap: 40.0,
        node_gap: 16.0,
        sweeps: 8,
        direction: Direction::LeftToRight,
    };
    let ttb_opts = LayoutOptions {
        direction: Direction::TopToBottom,
        ..ltr_opts
    };

    let ltr = layout(&square_input, &ltr_opts).expect("LTR should succeed");
    let ttb = layout(&square_input, &ttb_opts).expect("TTB should succeed");
    assert_layout_invariants(&square_input, &ltr_opts, &ltr);
    assert_layout_invariants(&square_input, &ttb_opts, &ttb);
    assert_eq!(ltr.layers, ttb.layers);
    assert_eq!(ltr.crossings, ttb.crossings);

    for id in 0..5u64 {
        let [lx, ly] = ltr.positions[&id];
        let [tx, ty] = ttb.positions[&id];
        assert_eq!([tx, ty], [ly, lx], "axis swap mismatch for node {id}");
    }

    // 2. Rectangular nodes (w, h): TopToBottom(w, h) equals swapped LeftToRight(h, w).
    let rect_ltr_input = LayoutInput {
        nodes: vec![
            box_node(0, 140.0, 40.0),
            box_node(1, 90.0, 70.0),
            box_node(2, 110.0, 50.0),
            box_node(3, 160.0, 30.0),
        ],
        edges: vec![(0, 1), (0, 2), (1, 3), (2, 3)],
    };
    let rect_ttb_swapped_dims = LayoutInput {
        nodes: rect_ltr_input
            .nodes
            .iter()
            .map(|n| box_node(n.id, n.h, n.w))
            .collect(),
        edges: rect_ltr_input.edges.clone(),
    };

    let rect_ltr = layout(&rect_ltr_input, &ltr_opts).expect("rect LTR should succeed");
    let rect_ttb = layout(&rect_ttb_swapped_dims, &ttb_opts).expect("rect TTB should succeed");
    assert_layout_invariants(&rect_ltr_input, &ltr_opts, &rect_ltr);
    assert_layout_invariants(&rect_ttb_swapped_dims, &ttb_opts, &rect_ttb);

    for id in 0..4u64 {
        let [lx, ly] = rect_ltr.positions[&id];
        let [tx, ty] = rect_ttb.positions[&id];
        assert_eq!(
            [tx, ty],
            [ly, lx],
            "rectangular axis swap mismatch for node {id}"
        );
    }
}

#[test]
fn disconnected_components_laid_side_by_side_deterministically() {
    // Component A: 1 -> 4 -> 7
    // Component B: 2 -> 3 -> 6 (interleaved ids with A!)
    // Component C: isolated node 5
    let input = LayoutInput {
        nodes: uniform_nodes([7, 3, 5, 1, 6, 2, 4], 100.0, 40.0),
        edges: vec![(2, 3), (3, 6), (1, 4), (4, 7)],
    };
    let options = LayoutOptions {
        layer_gap: 50.0,
        node_gap: 20.0,
        sweeps: 8,
        direction: Direction::LeftToRight,
    };

    let out = layout(&input, &options).expect("disconnected graph should succeed");
    assert_layout_invariants(&input, &options, &out);
    assert_eq!(out.crossings, 0);

    // Layer 0 starts all three components side-by-side at x = 0.0, spaced along y.
    assert_eq!(out.positions[&1][0], 0.0);
    assert_eq!(out.positions[&2][0], 0.0);
    assert_eq!(out.positions[&5][0], 0.0);
    // Component A (1->4->7) and Component B (2->3->6) sit in disjoint rows without crossing.
    assert_eq!(out.layers[1], vec![4, 3]);
    assert_eq!(out.layers[2], vec![7, 6]);
    assert!(out.positions[&1][1] < out.positions[&2][1]);
    assert!(out.positions[&4][1] < out.positions[&3][1]);
    assert!(out.positions[&7][1] < out.positions[&6][1]);

    // Reversing input order produces identical output.
    let mut rev_input = input.clone();
    rev_input.nodes.reverse();
    rev_input.edges.reverse();
    let out_rev = layout(&rev_input, &options).expect("reversed disconnected should succeed");
    assert_eq!(out, out_rev);
}

#[test]
fn width_aware_spacing() {
    // Layer 0 contains a wide node (w=300) and a narrow node (w=60).
    // Layer 1 must be offset by max_w(layer 0) + layer_gap = 300 + 50 = 350.
    // Layer 1 contains w=120 -> Layer 2 must be at 350 + 120 + 50 = 520.
    let input = LayoutInput {
        nodes: vec![
            box_node(1, 300.0, 40.0),
            box_node(2, 60.0, 80.0),
            box_node(3, 120.0, 50.0),
            box_node(4, 90.0, 30.0),
        ],
        edges: vec![(1, 3), (2, 3), (3, 4)],
    };
    let ltr_opts = LayoutOptions {
        layer_gap: 50.0,
        node_gap: 20.0,
        sweeps: 8,
        direction: Direction::LeftToRight,
    };
    let out = layout(&input, &ltr_opts).expect("width-aware LTR should succeed");
    assert_layout_invariants(&input, &ltr_opts, &out);

    assert_eq!(out.positions[&1][0], 0.0);
    assert_eq!(out.positions[&2][0], 0.0);
    assert_eq!(out.positions[&3][0], 350.0);
    assert_eq!(out.positions[&4][0], 520.0);
    // Within layer 0: heights 40 and 80 with 20 gap => total 140 => y = -70 and y = -10.
    assert_eq!(out.positions[&1][1], -70.0);
    assert_eq!(out.positions[&2][1], -10.0);

    // TopToBottom uses max height per layer for layer Y offset, and widths along X.
    let ttb_opts = LayoutOptions {
        direction: Direction::TopToBottom,
        ..ltr_opts
    };
    let out_ttb = layout(&input, &ttb_opts).expect("height-aware TTB should succeed");
    assert_layout_invariants(&input, &ttb_opts, &out_ttb);

    // Layer 0 max_h = max(40, 80) = 80 => Layer 1 y = 80 + 50 = 130.
    // Layer 1 max_h = 50 => Layer 2 y = 130 + 50 + 50 = 230.
    assert_eq!(out_ttb.positions[&1][1], 0.0);
    assert_eq!(out_ttb.positions[&2][1], 0.0);
    assert_eq!(out_ttb.positions[&3][1], 130.0);
    assert_eq!(out_ttb.positions[&4][1], 230.0);
    // Within layer 0 along X: widths 300 and 60 with 20 gap => total 380 => x = -190 and x = 130.
    assert_eq!(out_ttb.positions[&1][0], -190.0);
    assert_eq!(out_ttb.positions[&2][0], 130.0);
}

#[test]
fn count_crossings_public_api_bilayer_inversions() {
    // Empty and single-layer edge cases.
    assert_eq!(count_crossings(&[], &[(0, 1)]), 0);
    assert_eq!(count_crossings(&[vec![0, 1]], &[(0, 1)]), 0);

    // Parallel non-crossing edges.
    let layers = vec![vec![0, 1], vec![2, 3]];
    assert_eq!(count_crossings(&layers, &[(0, 2), (1, 3)]), 0);

    // Single crossing (both forward and reversed edge orientation).
    assert_eq!(count_crossings(&layers, &[(0, 3), (1, 2)]), 1);
    assert_eq!(count_crossings(&layers, &[(3, 0), (2, 1)]), 1);

    // Shared source (fan-out) and shared target (fan-in) do not cross.
    assert_eq!(count_crossings(&layers, &[(0, 2), (0, 3)]), 0);
    assert_eq!(count_crossings(&layers, &[(0, 2), (1, 2)]), 0);

    // Duplicate parallel edges do not cross each other, but each crosses an opposing edge.
    assert_eq!(count_crossings(&layers, &[(0, 3), (0, 3), (1, 2)]), 2);

    // Multi-layer sum + ignored non-adjacent and unknown edges.
    let three_layers = vec![vec![0, 1], vec![2, 3], vec![4, 5]];
    let edges = vec![
        (0, 3),
        (1, 2), // 1 crossing between L0 and L1
        (2, 5),
        (3, 4),  // 1 crossing between L1 and L2
        (0, 5),  // non-adjacent (L0 -> L2): ignored by bilayer counter
        (0, 99), // unknown node: ignored without panicking
    ];
    assert_eq!(count_crossings(&three_layers, &edges), 2);
}

#[test]
fn tie_breaking_by_id_deterministic() {
    // All nodes in layer 1 share the exact same single parent 0 -> identical barycenters.
    // Order must break ties strictly by ascending id regardless of input order.
    let input = LayoutInput {
        nodes: uniform_nodes([0, 50, 10, 30, 20, 40], 80.0, 40.0),
        edges: vec![(0, 50), (0, 10), (0, 30), (0, 20), (0, 40)],
    };
    let out = layout(&input, &LayoutOptions::default()).expect("tie-break test should succeed");
    assert_eq!(out.layers, vec![vec![0], vec![10, 20, 30, 40, 50]]);
    assert_eq!(out.crossings, 0);
}

#[test]
fn zero_gaps_and_zero_sweeps_valid() {
    let input = LayoutInput {
        nodes: uniform_nodes(0..4, 100.0, 50.0),
        edges: vec![(0, 3), (1, 2)],
    };
    let options = LayoutOptions {
        layer_gap: 0.0,
        node_gap: 0.0,
        sweeps: 0,
        direction: Direction::LeftToRight,
    };
    let out = layout(&input, &options).expect("zero gaps and sweeps should succeed");
    assert_layout_invariants(&input, &options, &out);
    assert_eq!(out.layers, vec![vec![0, 1], vec![2, 3]]);
    assert_eq!(out.crossings, 1);
    assert_eq!(out.positions[&0], [0.0, -50.0]);
    assert_eq!(out.positions[&1], [0.0, 0.0]);
    assert_eq!(out.positions[&2], [100.0, -50.0]);
    assert_eq!(out.positions[&3], [100.0, 0.0]);
}

#[test]
fn extreme_u64_ids_do_not_collide_with_dummies() {
    let a = 0u64;
    let b = u64::MAX - 2;
    let c = u64::MAX - 1;
    let d = u64::MAX;
    let input = LayoutInput {
        nodes: uniform_nodes([d, b, a, c], 80.0, 40.0),
        edges: vec![(a, b), (b, c), (c, d), (a, d)],
    };
    let options = LayoutOptions::default();
    let out = layout(&input, &options).expect("extreme u64 ids should succeed");

    assert_layout_invariants(&input, &options, &out);
    assert_eq!(out.layers, vec![vec![a], vec![b], vec![c], vec![d]]);
    assert_eq!(out.positions.len(), 4);
}

#[test]
fn deep_chain_no_stack_overflow() {
    let count = 5_000u64;
    let nodes = uniform_nodes(0..count, 20.0, 10.0);
    let edges: Vec<(u64, u64)> = (0..(count - 1)).map(|i| (i, i + 1)).collect();
    let input = LayoutInput { nodes, edges };
    let options = LayoutOptions::default();

    let out = layout(&input, &options).expect("deep chain should succeed without stack overflow");
    assert_eq!(out.layers.len(), count as usize);
    assert_eq!(out.positions.len(), count as usize);
    assert_eq!(out.crossings, 0);
    assert!(out.reversed_edges.is_empty());
}
