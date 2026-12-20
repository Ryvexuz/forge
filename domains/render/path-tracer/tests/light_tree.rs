//! Integration tests for `path_tracer::light_tree` (G2303).

use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use path_tracer::light_tree::{Aabb, LightPrim, LightTree, LtCone, LtError, LtLink};

const NO_NORMAL: [f64; 3] = [0.0; 3];
const ONE_MINUS_EPSILON: f64 = 1.0 - f64::EPSILON / 2.0;

/// PCG32 (XSH RR), fixed seeds for reproducible tests.
struct Pcg32 {
    state: u64,
    inc: u64,
}

impl Pcg32 {
    fn new(seed: u64, stream: u64) -> Self {
        let mut rng = Self {
            state: 0,
            inc: (stream << 1) | 1,
        };
        rng.next_u32();
        rng.state = rng.state.wrapping_add(seed);
        rng.next_u32();
        rng
    }

    fn next_u32(&mut self) -> u32 {
        let old = self.state;
        self.state = old
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(self.inc);
        let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
        let rot = (old >> 59) as u32;
        xorshifted.rotate_right(rot)
    }

    /// Uniform in `[0, 1)` with 53 random bits.
    fn next_f64(&mut self) -> f64 {
        let hi = u64::from(self.next_u32()) >> 5;
        let lo = u64::from(self.next_u32()) >> 6;
        ((hi << 26) | lo) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }

    fn vec(&mut self, lo: f64, hi: f64) -> [f64; 3] {
        [self.range(lo, hi), self.range(lo, hi), self.range(lo, hi)]
    }

    fn unit(&mut self) -> [f64; 3] {
        loop {
            let v = self.vec(-1.0, 1.0);
            let l2 = dot(v, v);
            if l2 > 1e-6 && l2 <= 1.0 {
                return scale(v, 1.0 / l2.sqrt());
            }
        }
    }
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

/// Angle between two vectors; `atan2` stays accurate near `0` and `pi`.
fn angle(a: [f64; 3], b: [f64; 3]) -> f64 {
    let c = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    dot(c, c).sqrt().atan2(dot(a, b))
}

/// Mixed scene: points, spots and area lights scattered in a 20 m cube.
fn random_lights(rng: &mut Pcg32, n: usize) -> Vec<LightPrim> {
    (0..n)
        .map(|i| {
            let p = rng.vec(-10.0, 10.0);
            let power = rng.range(0.1, 50.0);
            match i % 3 {
                0 => LightPrim::point(p, power),
                1 => LightPrim::spot(p, power, rng.unit(), rng.range(0.1, FRAC_PI_2)),
                _ => {
                    let half = rng.vec(0.01, 0.5);
                    let b = Aabb::new(
                        [p[0] - half[0], p[1] - half[1], p[2] - half[2]],
                        [p[0] + half[0], p[1] + half[1], p[2] + half[2]],
                    );
                    LightPrim::area(b, power, rng.unit())
                }
            }
        })
        .collect()
}

fn pdf_sum(tree: &LightTree, p: [f64; 3], n: [f64; 3]) -> f64 {
    (0..tree.len())
        .map(|i| tree.pdf(p, n, i).expect("valid pdf query"))
        .sum()
}

/// Rotates the unit `axis` by `theta` towards a perpendicular picked by `phi`.
fn direction_at(axis: [f64; 3], theta: f64, phi: f64) -> [f64; 3] {
    let helper = if axis[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let t = {
        let c = [
            axis[1] * helper[2] - axis[2] * helper[1],
            axis[2] * helper[0] - axis[0] * helper[2],
            axis[0] * helper[1] - axis[1] * helper[0],
        ];
        scale(c, 1.0 / dot(c, c).sqrt())
    };
    let b = [
        axis[1] * t[2] - axis[2] * t[1],
        axis[2] * t[0] - axis[0] * t[2],
        axis[0] * t[1] - axis[1] * t[0],
    ];
    let (s, c) = theta.sin_cos();
    let (sp, cp) = phi.sin_cos();
    [
        axis[0] * c + (t[0] * cp + b[0] * sp) * s,
        axis[1] * c + (t[1] * cp + b[1] * sp) * s,
        axis[2] * c + (t[2] * cp + b[2] * sp) * s,
    ]
}

#[test]
fn test_01_empty_light_set_rejected() {
    assert_eq!(LightTree::build(&[]), Err(LtError::Empty));
}

#[test]
fn test_02_non_finite_position_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut l = LightPrim::point([0.0, 0.0, 0.0], 1.0);
        l.position = [0.0, bad, 0.0];
        let lights = [LightPrim::point([1.0, 0.0, 0.0], 1.0), l];
        assert_eq!(
            LightTree::build(&lights),
            Err(LtError::NonFinitePosition { index: 1 })
        );
    }
}

#[test]
fn test_03_invalid_power_rejected() {
    for bad in [0.0, -1.0, -0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let lights = [LightPrim::point([0.0; 3], bad)];
        assert_eq!(
            LightTree::build(&lights),
            Err(LtError::InvalidPower { index: 0 }),
            "power {bad}"
        );
    }
}

#[test]
fn test_04_theta_out_of_range_rejected() {
    for (o, e) in [
        (-0.01, 0.5),
        (PI + 1e-9, 0.5),
        (0.0, -1e-9),
        (0.0, 4.0),
        (f64::NAN, 0.5),
        (0.0, f64::NAN),
    ] {
        let mut l = LightPrim::point([0.0; 3], 1.0);
        l.theta_o = o;
        l.theta_e = e;
        assert_eq!(
            LightTree::build(&[l]),
            Err(LtError::ThetaOutOfRange { index: 0 }),
            "theta_o {o}, theta_e {e}"
        );
    }
    // Both ends of [0, pi] are accepted.
    let mut l = LightPrim::point([0.0; 3], 1.0);
    l.theta_o = 0.0;
    l.theta_e = PI;
    assert!(LightTree::build(&[l]).is_ok());
}

#[test]
fn test_05_invalid_bounds_and_axis_rejected() {
    let mut inverted = LightPrim::point([0.0; 3], 1.0);
    inverted.bounds = Aabb::new([1.0, 0.0, 0.0], [-1.0, 0.0, 0.0]);
    assert_eq!(
        LightTree::build(&[inverted]),
        Err(LtError::InvalidBounds { index: 0 })
    );

    let mut outside = LightPrim::point([0.0; 3], 1.0);
    outside.bounds = Aabb::point([5.0, 0.0, 0.0]);
    assert_eq!(
        LightTree::build(&[outside]),
        Err(LtError::InvalidBounds { index: 0 })
    );

    let mut nan_bounds = LightPrim::point([0.0; 3], 1.0);
    nan_bounds.bounds.max[2] = f64::NAN;
    assert_eq!(
        LightTree::build(&[nan_bounds]),
        Err(LtError::InvalidBounds { index: 0 })
    );

    for axis in [[0.0; 3], [f64::NAN, 0.0, 1.0], [f64::INFINITY, 0.0, 0.0]] {
        let l = LightPrim::spot([0.0; 3], 1.0, axis, 0.5);
        assert_eq!(
            LightTree::build(&[l]),
            Err(LtError::InvalidAxis { index: 0 })
        );
    }
}

#[test]
fn test_06_u_outside_unit_interval_rejected() {
    let tree = LightTree::build(&[LightPrim::point([0.0, 0.0, 1.0], 1.0)]).unwrap();
    for u in [1.0, 1.5, -1e-300, -0.5, f64::NAN, f64::INFINITY] {
        assert_eq!(
            tree.sample([0.0; 3], NO_NORMAL, u),
            Err(LtError::UOutOfRange),
            "u = {u}"
        );
    }
    assert!(tree.sample([0.0; 3], NO_NORMAL, 0.0).unwrap().is_some());
    assert!(
        tree.sample([0.0; 3], NO_NORMAL, ONE_MINUS_EPSILON)
            .unwrap()
            .is_some()
    );
}

#[test]
fn test_07_bad_query_inputs_rejected() {
    let tree = LightTree::build(&[LightPrim::point([0.0, 0.0, 1.0], 1.0)]).unwrap();
    assert_eq!(
        tree.sample([f64::NAN, 0.0, 0.0], NO_NORMAL, 0.5),
        Err(LtError::NonFiniteShadingPoint)
    );
    assert_eq!(
        tree.sample([0.0; 3], [0.0, f64::INFINITY, 0.0], 0.5),
        Err(LtError::InvalidNormal)
    );
    assert_eq!(
        tree.pdf([0.0, 0.0, f64::NEG_INFINITY], NO_NORMAL, 0),
        Err(LtError::NonFiniteShadingPoint)
    );
    assert_eq!(
        tree.pdf([0.0; 3], NO_NORMAL, 1),
        Err(LtError::LightIndexOutOfRange { index: 1, len: 1 })
    );
    assert!(!LtError::UOutOfRange.to_string().is_empty());
}

#[test]
fn test_08_single_light_has_pdf_one() {
    let tree = LightTree::build(&[LightPrim::point([1.0, 2.0, 3.0], 7.0)]).unwrap();
    assert_eq!(tree.nodes().len(), 1);
    assert_eq!(tree.nodes()[0].child_or_prim, LtLink::Prim(0));
    for u in [0.0, 0.25, 0.999] {
        let s = tree.sample([0.0; 3], [0.0, 0.0, 1.0], u).unwrap().unwrap();
        assert_eq!(s.index, 0);
        assert_eq!(s.pdf, 1.0);
    }
    assert_eq!(tree.pdf([0.0; 3], [0.0, 0.0, 1.0], 0).unwrap(), 1.0);
}

#[test]
fn test_09_two_light_ratio_follows_power_over_distance_squared() {
    // Isotropic point lights, no normal: importance is exactly power / d^2.
    let lights = [
        LightPrim::point([2.0, 0.0, 0.0], 4.0),
        LightPrim::point([-1.0, 0.0, 0.0], 3.0),
    ];
    let tree = LightTree::build(&lights).unwrap();
    let p = [0.0; 3];
    let i0 = 4.0 / 4.0;
    let i1 = 3.0 / 1.0;
    let expected0 = i0 / (i0 + i1);
    let pdf0 = tree.pdf(p, NO_NORMAL, 0).unwrap();
    let pdf1 = tree.pdf(p, NO_NORMAL, 1).unwrap();
    assert!((pdf0 - expected0).abs() < 1e-12, "pdf0 {pdf0}");
    assert!((pdf1 - (1.0 - expected0)).abs() < 1e-12, "pdf1 {pdf1}");
    assert!((pdf1 / pdf0 - 3.0).abs() < 1e-9);

    // u below the left probability picks the left child, above picks the right.
    let lo = tree.sample(p, NO_NORMAL, 0.1).unwrap().unwrap();
    let hi = tree.sample(p, NO_NORMAL, 0.9).unwrap().unwrap();
    assert_ne!(lo.index, hi.index);
}

#[test]
fn test_10_tree_power_equals_sum_of_lights() {
    let mut rng = Pcg32::new(10, 1);
    let lights = random_lights(&mut rng, 97);
    let tree = LightTree::build(&lights).unwrap();
    let total: f64 = lights.iter().map(|l| l.power).sum();
    assert!(
        (tree.power() - total).abs() <= 1e-12 * total,
        "{} vs {total}",
        tree.power()
    );
    for node in tree.nodes() {
        if let LtLink::Children { left, right } = node.child_or_prim {
            let nodes = tree.nodes();
            assert_eq!(node.power, nodes[left].power + nodes[right].power);
        }
    }
}

#[test]
fn test_11_pdf_normalizes_over_random_points() {
    let mut rng = Pcg32::new(11, 3);
    let lights = random_lights(&mut rng, 64);
    let tree = LightTree::build(&lights).unwrap();
    let mut checked = 0;
    for _ in 0..200 {
        let p = rng.vec(-15.0, 15.0);
        let n = if rng.next_f64() < 0.3 {
            NO_NORMAL
        } else {
            rng.unit()
        };
        if tree.root_importance(p, n).unwrap() > 0.0 {
            let sum = pdf_sum(&tree, p, n);
            assert!((sum - 1.0).abs() <= 1e-9, "sum {sum} at {p:?}");
            checked += 1;
        } else {
            assert_eq!(pdf_sum(&tree, p, n), 0.0);
        }
    }
    assert!(
        checked > 150,
        "only {checked} points had nonzero importance"
    );
}

#[test]
fn test_12_sample_and_pdf_agree_exactly() {
    let mut rng = Pcg32::new(12, 5);
    let lights = random_lights(&mut rng, 41);
    let tree = LightTree::build(&lights).unwrap();
    for _ in 0..500 {
        let p = rng.vec(-12.0, 12.0);
        let n = rng.unit();
        let u = rng.next_f64();
        if let Some(s) = tree.sample(p, n, u).unwrap() {
            assert!(s.pdf > 0.0);
            assert_eq!(tree.pdf(p, n, s.index).unwrap(), s.pdf);
        } else {
            assert_eq!(tree.root_importance(p, n).unwrap(), 0.0);
        }
    }
}

#[test]
fn test_13_backfacing_lights_get_zero_probability() {
    // Shading point at origin facing +z. Light 0 above, light 1 below the surface.
    let lights = [
        LightPrim::point([0.0, 0.0, 2.0], 1.0),
        LightPrim::point([0.0, 0.0, -2.0], 100.0),
    ];
    let tree = LightTree::build(&lights).unwrap();
    let n = [0.0, 0.0, 1.0];
    assert_eq!(tree.pdf([0.0; 3], n, 1).unwrap(), 0.0);
    assert_eq!(tree.pdf([0.0; 3], n, 0).unwrap(), 1.0);
    for u in [0.0, 0.5, 0.999_999] {
        assert_eq!(tree.sample([0.0; 3], n, u).unwrap().unwrap().index, 0);
    }

    // Spot light 1 faces away from the shading point; spot light 0 faces it.
    let spots = [
        LightPrim::spot([0.0, 0.0, 3.0], 1.0, [0.0, 0.0, -1.0], FRAC_PI_4),
        LightPrim::spot([0.0, 0.0, 3.0], 50.0, [0.0, 0.0, 1.0], FRAC_PI_4),
    ];
    let tree = LightTree::build(&spots).unwrap();
    assert_eq!(tree.pdf([0.0; 3], NO_NORMAL, 1).unwrap(), 0.0);
    assert_eq!(tree.pdf([0.0; 3], NO_NORMAL, 0).unwrap(), 1.0);

    // One-sided area light facing away is zero; facing towards is one.
    let areas = [
        LightPrim::area(
            Aabb::new([-0.5, -0.5, 4.0], [0.5, 0.5, 4.0]),
            10.0,
            [0.0, 0.0, 1.0],
        ),
        LightPrim::area(
            Aabb::new([3.5, -0.5, 4.0], [4.5, 0.5, 4.0]),
            1.0,
            [0.0, 0.0, -1.0],
        ),
    ];
    let tree = LightTree::build(&areas).unwrap();
    assert_eq!(tree.pdf([0.0; 3], n, 0).unwrap(), 0.0);
    assert_eq!(tree.pdf([0.0; 3], n, 1).unwrap(), 1.0);
}

#[test]
fn test_14_all_zero_importance_returns_none() {
    let lights = [
        LightPrim::point([1.0, 0.0, -2.0], 1.0),
        LightPrim::point([-1.0, 0.0, -3.0], 2.0),
        LightPrim::point([0.0, 1.0, -1.5], 3.0),
    ];
    let tree = LightTree::build(&lights).unwrap();
    let n = [0.0, 0.0, 1.0];
    assert_eq!(tree.root_importance([0.0; 3], n).unwrap(), 0.0);
    for u in [0.0, 0.3, 0.9] {
        assert_eq!(tree.sample([0.0; 3], n, u).unwrap(), None);
    }
    for i in 0..3 {
        assert_eq!(tree.pdf([0.0; 3], n, i).unwrap(), 0.0);
    }
}

#[test]
fn test_15_cone_merge_contains_both_inputs() {
    let mut rng = Pcg32::new(15, 7);
    for _ in 0..400 {
        let a = LtCone {
            axis: rng.unit(),
            theta_o: rng.range(0.0, PI),
            theta_e: rng.range(0.0, PI),
        };
        let b = LtCone {
            axis: rng.unit(),
            theta_o: rng.range(0.0, 1.2),
            theta_e: rng.range(0.0, PI),
        };
        let c = a.union(&b);
        assert!((dot(c.axis, c.axis) - 1.0).abs() < 1e-12);
        assert!((0.0..=PI).contains(&c.theta_o));
        assert_eq!(c.theta_e, a.theta_e.max(b.theta_e));
        for cone in [a, b] {
            // Cone axis plus spread must fit inside the merged spread.
            if c.theta_o < PI {
                assert!(angle(c.axis, cone.axis) + cone.theta_o <= c.theta_o + 1e-9);
            }
            for k in 0..8 {
                let phi = 2.0 * PI * f64::from(k) / 8.0;
                let d = direction_at(cone.axis, cone.theta_o, phi);
                assert!(
                    angle(c.axis, d) <= c.theta_o + 1e-9,
                    "edge direction escapes merged cone"
                );
            }
        }
    }
}

#[test]
fn test_16_cone_merge_special_cases() {
    let z = LtCone {
        axis: [0.0, 0.0, 1.0],
        theta_o: 0.0,
        theta_e: 0.3,
    };
    // Identical cones merge to themselves.
    assert_eq!(z.union(&z), z);

    // A cone already inside a wider cone leaves the wider one untouched.
    let wide = LtCone {
        axis: [0.0, 0.0, 1.0],
        theta_o: 1.0,
        theta_e: 0.1,
    };
    let inner = LtCone {
        axis: direction_at([0.0, 0.0, 1.0], 0.5, 0.0),
        theta_o: 0.2,
        theta_e: 0.2,
    };
    let m = wide.union(&inner);
    assert_eq!(m.axis, wide.axis);
    assert_eq!(m.theta_o, 1.0);
    assert_eq!(m.theta_e, 0.2);
    assert_eq!(inner.union(&wide), m);

    // Perpendicular zero-spread cones meet halfway at 45 degrees.
    let x = LtCone {
        axis: [1.0, 0.0, 0.0],
        theta_o: 0.0,
        theta_e: 0.0,
    };
    let m = z.union(&x);
    assert!((m.theta_o - FRAC_PI_4).abs() < 1e-12);
    let half = 1.0 / 2f64.sqrt();
    assert!((m.axis[0] - half).abs() < 1e-12 && (m.axis[2] - half).abs() < 1e-12);

    // Opposite cones: the bound is centred on a perpendicular axis.
    let up = LtCone {
        axis: [0.0, 0.0, 1.0],
        theta_o: 0.5,
        theta_e: 0.0,
    };
    let down = LtCone {
        axis: [0.0, 0.0, -1.0],
        theta_o: 0.5,
        theta_e: 0.0,
    };
    let m = up.union(&down);
    assert!((m.theta_o - (1.0 + PI) / 2.0).abs() < 1e-12);
    assert!(m.axis[2].abs() < 1e-12, "axis {:?}", m.axis);

    // Antiparallel zero-spread cones fit in a hemisphere around a perpendicular axis.
    let neg_z = LtCone {
        axis: [0.0, 0.0, -1.0],
        ..z
    };
    let m = z.union(&neg_z);
    assert!((m.theta_o - FRAC_PI_2).abs() < 1e-12);
    assert!(m.axis[2].abs() < 1e-12, "axis {:?}", m.axis);

    // Opposite wide cones saturate at the full sphere.
    let wide_up = LtCone { theta_o: 1.6, ..up };
    let wide_down = LtCone {
        theta_o: 1.6,
        ..down
    };
    assert_eq!(wide_up.union(&wide_down).theta_o, PI);
}

#[test]
fn test_17_build_is_deterministic() {
    let mut rng = Pcg32::new(17, 9);
    let lights = random_lights(&mut rng, 150);
    let a = LightTree::build(&lights).unwrap();
    let b = LightTree::build(&lights).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.nodes(), b.nodes());
    // Rebuilding from the tree's validated prims gives the same topology.
    let c = LightTree::build(a.prims()).unwrap();
    assert_eq!(
        a.nodes()
            .iter()
            .map(|n| n.child_or_prim)
            .collect::<Vec<_>>(),
        c.nodes()
            .iter()
            .map(|n| n.child_or_prim)
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_18_every_leaf_holds_exactly_one_light() {
    let mut rng = Pcg32::new(18, 11);
    let n = 73;
    let lights = random_lights(&mut rng, n);
    let tree = LightTree::build(&lights).unwrap();
    assert_eq!(tree.nodes().len(), 2 * n - 1);
    let mut seen = vec![0usize; n];
    for node in tree.nodes() {
        if let LtLink::Prim(i) = node.child_or_prim {
            seen[i] += 1;
            assert_eq!(node.power, lights[i].power);
            assert_eq!(node.bounds, lights[i].bounds);
        }
    }
    assert!(seen.iter().all(|&c| c == 1), "{seen:?}");
}

#[test]
fn test_19_nodes_bound_their_children() {
    let mut rng = Pcg32::new(19, 13);
    let lights = random_lights(&mut rng, 60);
    let tree = LightTree::build(&lights).unwrap();
    let nodes = tree.nodes();
    for node in nodes {
        if let LtLink::Children { left, right } = node.child_or_prim {
            for child in [&nodes[left], &nodes[right]] {
                assert!(node.bounds.contains_box(&child.bounds));
                assert!(node.cone.theta_e >= child.cone.theta_e);
                if node.cone.theta_o < PI {
                    assert!(
                        angle(node.cone.axis, child.cone.axis) + child.cone.theta_o
                            <= node.cone.theta_o + 1e-9
                    );
                }
            }
        }
    }
}

#[test]
fn test_20_chi_square_histogram_matches_pdf() {
    let mut rng = Pcg32::new(20, 17);
    let lights: Vec<LightPrim> = (0..8)
        .map(|i| {
            let p = [
                rng.range(-4.0, 4.0),
                rng.range(-4.0, 4.0),
                rng.range(1.0, 5.0),
            ];
            LightPrim::point(p, 1.0 + f64::from(i))
        })
        .collect();
    let tree = LightTree::build(&lights).unwrap();
    let p = [0.3, -0.2, 0.0];
    let n = [0.0, 0.0, 1.0];
    let expected: Vec<f64> = (0..8).map(|i| tree.pdf(p, n, i).unwrap()).collect();
    assert!((expected.iter().sum::<f64>() - 1.0).abs() < 1e-9);

    let draws = 200_000;
    let mut counts = [0u64; 8];
    for _ in 0..draws {
        let s = tree.sample(p, n, rng.next_f64()).unwrap().unwrap();
        counts[s.index] += 1;
    }
    let mut chi2 = 0.0;
    let mut dof = 0;
    for (count, pdf) in counts.iter().zip(&expected) {
        let e = pdf * f64::from(draws);
        if e > 0.0 {
            chi2 += (*count as f64 - e).powi(2) / e;
            dof += 1;
        } else {
            assert_eq!(*count, 0);
        }
    }
    assert_eq!(dof, 8, "every light is visible from the upper hemisphere");
    // 99.9th percentile of chi-square with 7 degrees of freedom.
    assert!(chi2 < 24.32, "chi2 = {chi2}, counts {counts:?}");
}

#[test]
fn test_21_coincident_lights_use_fallback_split() {
    let lights: Vec<LightPrim> = (0..9)
        .map(|i| LightPrim::point([1.0, 1.0, 1.0], 1.0 + f64::from(i)))
        .collect();
    let tree = LightTree::build(&lights).unwrap();
    assert_eq!(tree.nodes().len(), 17);
    let p = [4.0, 0.0, 0.0];
    let total: f64 = lights.iter().map(|l| l.power).sum();
    for (i, l) in lights.iter().enumerate() {
        let pdf = tree.pdf(p, NO_NORMAL, i).unwrap();
        assert!((pdf - l.power / total).abs() < 1e-12, "light {i}: {pdf}");
    }
}

#[test]
fn test_22_shading_point_on_light_takes_all_probability() {
    let lights = [
        LightPrim::point([0.0, 0.0, 0.0], 1.0),
        LightPrim::point([5.0, 0.0, 0.0], 1000.0),
    ];
    let tree = LightTree::build(&lights).unwrap();
    assert_eq!(tree.pdf([0.0; 3], NO_NORMAL, 0).unwrap(), 1.0);
    assert_eq!(tree.pdf([0.0; 3], NO_NORMAL, 1).unwrap(), 0.0);
    let s = tree.sample([0.0; 3], NO_NORMAL, 0.999).unwrap().unwrap();
    assert_eq!(
        s,
        path_tracer::light_tree::LightSample { index: 0, pdf: 1.0 }
    );
}

#[test]
fn test_23_u_extremes_stay_consistent() {
    let mut rng = Pcg32::new(23, 19);
    let lights = random_lights(&mut rng, 33);
    let tree = LightTree::build(&lights).unwrap();
    let p = [0.0, 0.0, 0.0];
    let first = tree.sample(p, NO_NORMAL, 0.0).unwrap().unwrap();
    let last = tree
        .sample(p, NO_NORMAL, ONE_MINUS_EPSILON)
        .unwrap()
        .unwrap();
    assert_eq!(tree.pdf(p, NO_NORMAL, first.index).unwrap(), first.pdf);
    assert_eq!(tree.pdf(p, NO_NORMAL, last.index).unwrap(), last.pdf);
    assert!(first.pdf > 0.0 && last.pdf > 0.0);
}

#[test]
fn test_24_closer_light_is_more_likely() {
    let lights = [
        LightPrim::point([0.0, 0.0, 1.0], 1.0),
        LightPrim::point([0.0, 0.0, 10.0], 1.0),
    ];
    let tree = LightTree::build(&lights).unwrap();
    let n = [0.0, 0.0, 1.0];
    let near = tree.pdf([0.0; 3], n, 0).unwrap();
    let far = tree.pdf([0.0; 3], n, 1).unwrap();
    assert!((near / far - 100.0).abs() < 1e-9, "{near} / {far}");
}

#[test]
fn test_25_normal_is_normalized_and_validated() {
    let lights = [
        LightPrim::point([1.0, 0.0, 1.0], 2.0),
        LightPrim::point([-1.0, 0.5, 3.0], 1.0),
    ];
    let tree = LightTree::build(&lights).unwrap();
    let unit = tree.pdf([0.0; 3], [0.0, 0.0, 1.0], 0).unwrap();
    let long = tree.pdf([0.0; 3], [0.0, 0.0, 17.0], 0).unwrap();
    assert!((unit - long).abs() < 1e-15);
    assert_eq!(
        tree.pdf([0.0; 3], [f64::NAN, 0.0, 1.0], 0),
        Err(LtError::InvalidNormal)
    );
}

#[test]
fn test_26_total_power_overflow_rejected_and_huge_powers_stay_finite() {
    // Each light is valid alone, but the summed root power would overflow.
    let overflow = [
        LightPrim::point([0.0, 0.0, 1.0], f64::MAX),
        LightPrim::point([0.0, 0.0, 2.0], f64::MAX),
    ];
    assert_eq!(
        LightTree::build(&overflow),
        Err(LtError::TotalPowerOverflow)
    );

    // Largest powers whose sum is still finite: no NaN, no 0/1 split.
    let huge = [
        LightPrim::point([1.0, 0.0, -2.0], f64::MAX / 2.0),
        LightPrim::point([-1.0, 0.0, -2.0], f64::MAX / 2.0),
    ];
    let tree = LightTree::build(&huge).unwrap();
    assert!(tree.power().is_finite());
    // Both lights behind the surface: exactly zero, never NaN.
    let n = [0.0, 0.0, 1.0];
    assert_eq!(tree.root_importance([0.0; 3], n).unwrap(), 0.0);
    assert_eq!(tree.sample([0.0; 3], n, 0.5).unwrap(), None);
    for i in 0..2 {
        assert_eq!(tree.pdf([0.0; 3], n, i).unwrap(), 0.0);
    }
    // Facing the lights: symmetric configuration splits 0.5 / 0.5.
    let up = [0.0, 0.0, -1.0];
    for i in 0..2 {
        assert_eq!(tree.pdf([0.0; 3], up, i).unwrap(), 0.5);
    }
    let s = tree.sample([0.0; 3], up, 0.25).unwrap().unwrap();
    assert_eq!(s.pdf, 0.5);
}

#[test]
fn test_27_orientation_measure_saturates_past_half_pi() {
    let cone = |theta_o: f64, theta_e: f64| LtCone {
        axis: [0.0, 0.0, 1.0],
        theta_o,
        theta_e,
    };
    // One-sided cosine emitter covers the hemisphere: measure pi.
    assert!((cone(0.0, FRAC_PI_2).orientation_measure() - PI).abs() < 1e-12);
    // Emission falloff is zero past pi / 2, so wider theta_e adds nothing.
    for e in [0.75 * PI, PI] {
        assert!((cone(0.0, e).orientation_measure() - PI).abs() < 1e-12);
    }
    let half = cone(0.1, FRAC_PI_2).orientation_measure();
    assert!((half - 3.650).abs() < 1e-3, "{half}");
    assert_eq!(cone(0.1, PI).orientation_measure(), half);
    // Non-decreasing in theta_e for every theta_o.
    for i in 0..=16 {
        let o = PI * f64::from(i) / 16.0;
        let mut prev = cone(o, 0.0).orientation_measure();
        assert!(prev > 0.0 || o == 0.0, "theta_o {o}: {prev}");
        for j in 1..=32 {
            let e = PI * f64::from(j) / 32.0;
            let m = cone(o, e).orientation_measure();
            assert!(
                m.is_finite() && m >= prev - 1e-12,
                "theta_o {o}, theta_e {e}"
            );
            prev = m;
        }
    }
}

#[test]
fn test_28_reordered_node_power_overflow_rejected() {
    // In-order sum stays finite (MAX + e rounds back to MAX), but the tree groups the
    // three lights at x = -1 and their reordered sum overflows.
    let e = 2.0_f64.powi(969);
    let spot = |x: f64, power: f64| LightPrim::spot([x, 0.0, 0.0], power, [x, 0.0, 0.0], 0.1);
    for sign in [1.0, -1.0] {
        let lights = [
            spot(-sign, f64::MAX),
            spot(-sign, e),
            spot(-sign, e),
            spot(sign, e),
        ];
        assert!(lights.iter().map(|l| l.power).sum::<f64>().is_finite());
        assert_eq!(
            LightTree::build(&lights),
            Err(LtError::TotalPowerOverflow),
            "sign {sign}"
        );
    }
    // Every node of an accepted tree near the limit holds finite power and finite pdfs.
    let lights = [spot(-1.0, f64::MAX / 4.0), spot(-1.0, e), spot(1.0, e)];
    let tree = LightTree::build(&lights).unwrap();
    assert!(tree.nodes().iter().all(|n| n.power.is_finite()));
    for i in 0..lights.len() {
        let pdf = tree.pdf([0.0; 3], NO_NORMAL, i).unwrap();
        assert!(pdf.is_finite() && (0.0..=1.0).contains(&pdf), "{i}: {pdf}");
    }
    let s = tree.sample([0.0; 3], NO_NORMAL, 0.5).unwrap().unwrap();
    assert!(s.pdf.is_finite() && s.pdf > 0.0);
}
