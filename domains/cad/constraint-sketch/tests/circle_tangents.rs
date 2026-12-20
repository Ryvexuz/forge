use constraint_sketch::circle_tangents::{
    Circle2, Contact, Line2, Side, TangentCircle, TangentError, TangentKind, TangentLine,
    check_point_tangent, check_tangent_circle_line_circle, check_tangent_circle_lines,
    check_tangent_line, circle_circle_tangents, point_circle_tangents, tangent_circles_line_circle,
    tangent_circles_line_line,
};

const EPS: f64 = 1e-12;
const S3: f64 = 0.866_025_403_784_438_6; // sqrt(3) / 2

fn close(a: [f64; 2], b: [f64; 2], tol: f64) -> bool {
    (a[0] - b[0]).hypot(a[1] - b[1]) <= tol
}

fn assert_close(a: [f64; 2], b: [f64; 2], tol: f64) {
    assert!(close(a, b, tol), "{a:?} != {b:?} (tol {tol})");
}

fn kinds(lines: &[TangentLine]) -> Vec<TangentKind> {
    lines.iter().map(|l| l.kind).collect()
}

/// Deterministic 64-bit LCG so the random configurations are identical on
/// every platform.
struct Lcg(u64);

impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

/// Similarity transform: rotate by `theta`, scale by `k`, translate by `t`.
#[derive(Clone, Copy)]
struct Sim {
    c: f64,
    s: f64,
    k: f64,
    t: [f64; 2],
}

impl Sim {
    fn new(theta: f64, k: f64, t: [f64; 2]) -> Self {
        Self {
            c: theta.cos(),
            s: theta.sin(),
            k,
            t,
        }
    }

    fn p(&self, p: [f64; 2]) -> [f64; 2] {
        [
            self.k * (self.c * p[0] - self.s * p[1]) + self.t[0],
            self.k * (self.s * p[0] + self.c * p[1]) + self.t[1],
        ]
    }

    fn circle(&self, c: &Circle2) -> Circle2 {
        let q = self.p(c.center());
        Circle2::new(q[0], q[1], c.r * self.k)
    }

    fn line(&self, l: &Line2) -> Line2 {
        Line2::new(self.p(l.a), self.p(l.b))
    }
}

const SIMS: [(f64, f64, [f64; 2]); 4] = [
    (0.0, 1.0, [7.5, -3.25]),
    (1.234, 1.0, [0.0, 0.0]),
    (0.0, 37.0, [0.0, 0.0]),
    (-2.5, 0.01, [-120.0, 45.0]),
];

// ---------------------------------------------------------------- point

#[test]
fn point_outside_unit_circle_hand_values() {
    let c = Circle2::new(0.0, 0.0, 1.0);
    let pts = point_circle_tangents([2.0, 0.0], &c).unwrap();
    assert_eq!(pts.len(), 2);
    assert_close(pts[0], [0.5, S3], EPS);
    assert_close(pts[1], [0.5, -S3], EPS);
    for t in &pts {
        assert!(check_point_tangent([2.0, 0.0], &c, *t));
    }
}

#[test]
fn point_inside_has_zero_solutions() {
    let c = Circle2::new(1.0, 2.0, 3.0);
    assert!(point_circle_tangents([1.0, 2.0], &c).unwrap().is_empty());
    assert!(point_circle_tangents([2.5, 3.0], &c).unwrap().is_empty());
    // Just inside the tolerance band is still inside.
    let inside = 4.0 - 3.0 * 1e-6;
    assert!(point_circle_tangents([inside, 2.0], &c).unwrap().is_empty());
}

#[test]
fn point_on_circle_has_single_solution() {
    let c = Circle2::new(1.0, 2.0, 3.0);
    for p in [
        [4.0, 2.0],
        [1.0, 5.0],
        [4.0 + 3e-10, 2.0],
        [4.0 - 3e-10, 2.0],
    ] {
        let pts = point_circle_tangents(p, &c).unwrap();
        assert_eq!(pts.len(), 1, "point {p:?}");
        assert!(check_point_tangent(p, &c, pts[0]));
        assert!(close(pts[0], p, 1e-9));
    }
}

#[test]
fn point_tangent_transition_counts() {
    let c = Circle2::new(0.0, 0.0, 2.0);
    let count = |x: f64| point_circle_tangents([x, 0.0], &c).unwrap().len();
    assert_eq!(count(0.0), 0);
    assert_eq!(count(1.999_99), 0);
    assert_eq!(count(2.0), 1);
    assert_eq!(count(2.000_01), 2);
    assert_eq!(count(100.0), 2);
}

#[test]
fn point_tangent_rejects_bad_input() {
    let c = Circle2::new(0.0, 0.0, 1.0);
    assert_eq!(
        point_circle_tangents([f64::NAN, 0.0], &c),
        Err(TangentError::NonFinite)
    );
    assert_eq!(
        point_circle_tangents([2.0, f64::INFINITY], &c),
        Err(TangentError::NonFinite)
    );
    assert_eq!(
        point_circle_tangents([2.0, 0.0], &Circle2::new(0.0, 0.0, -1.0)),
        Err(TangentError::NonPositiveRadius)
    );
    assert_eq!(
        point_circle_tangents([2.0, 0.0], &Circle2::new(0.0, 0.0, 0.0)),
        Err(TangentError::NonPositiveRadius)
    );
    assert_eq!(
        point_circle_tangents([2.0, 0.0], &Circle2::new(0.0, 0.0, f64::NAN)),
        Err(TangentError::NonFinite)
    );
    // Finite inputs whose distance overflows fail closed.
    assert_eq!(
        point_circle_tangents([1e308, 0.0], &Circle2::new(-1e308, 0.0, 1.0)),
        Err(TangentError::NonFinite)
    );
}

// ---------------------------------------------------------- circle-circle

#[test]
fn equal_separated_circles_hand_values() {
    let a = Circle2::new(0.0, 0.0, 1.0);
    let b = Circle2::new(4.0, 0.0, 1.0);
    let lines = circle_circle_tangents(&a, &b).unwrap();
    assert_eq!(
        kinds(&lines),
        [
            TangentKind::External,
            TangentKind::External,
            TangentKind::Internal,
            TangentKind::Internal
        ]
    );
    let expect = [
        ([0.0, 1.0], [4.0, 1.0]),
        ([0.0, -1.0], [4.0, -1.0]),
        ([0.5, S3], [3.5, -S3]),
        ([0.5, -S3], [3.5, S3]),
    ];
    for (l, (pa, pb)) in lines.iter().zip(expect) {
        assert_close(l.p_on_a, pa, EPS);
        assert_close(l.p_on_b, pb, EPS);
        assert!(check_tangent_line(&a, &b, l));
    }
}

#[test]
fn unequal_separated_circles_hand_values() {
    // ra - rb = 1, d = 2: external normal at +-60 degrees.
    // ra + rb = 3, d = 6: internal normal at +-60 degrees.
    let a = Circle2::new(0.0, 0.0, 2.0);
    let b = Circle2::new(2.0, 0.0, 1.0);
    let ext = circle_circle_tangents(&a, &b).unwrap();
    assert_eq!(ext.len(), 2);
    assert_close(ext[0].p_on_a, [1.0, 2.0 * S3], EPS);
    assert_close(ext[0].p_on_b, [2.5, S3], EPS);
    assert_close(ext[1].p_on_a, [1.0, -2.0 * S3], EPS);
    assert_close(ext[1].p_on_b, [2.5, -S3], EPS);

    let b = Circle2::new(6.0, 0.0, 1.0);
    let all = circle_circle_tangents(&a, &b).unwrap();
    assert_eq!(all.len(), 4);
    assert_close(all[2].p_on_a, [1.0, 2.0 * S3], EPS);
    assert_close(all[2].p_on_b, [5.5, -S3], EPS);
    assert_close(all[3].p_on_a, [1.0, -2.0 * S3], EPS);
    assert_close(all[3].p_on_b, [5.5, S3], EPS);
}

#[test]
fn circle_circle_degeneracy_transitions() {
    let a = Circle2::new(0.0, 0.0, 2.0);
    let at = |d: f64| circle_circle_tangents(&a, &Circle2::new(d, 0.0, 1.0));
    assert_eq!(at(0.0), Err(TangentError::Coincident));
    assert_eq!(at(0.5).unwrap().len(), 0); // contained
    assert_eq!(kinds(&at(1.0).unwrap()), [TangentKind::External]); // internal touch
    assert_eq!(at(1.5).unwrap().len(), 2); // overlapping
    assert_eq!(
        kinds(&at(3.0).unwrap()),
        [
            TangentKind::External,
            TangentKind::External,
            TangentKind::Internal
        ]
    ); // external touch
    assert_eq!(at(5.0).unwrap().len(), 4); // separated
}

#[test]
fn internal_touching_single_line_at_contact() {
    // Big circle first.
    let a = Circle2::new(0.0, 0.0, 2.0);
    let b = Circle2::new(1.0, 0.0, 1.0);
    let lines = circle_circle_tangents(&a, &b).unwrap();
    assert_eq!(lines.len(), 1);
    assert_close(lines[0].p_on_a, [2.0, 0.0], EPS);
    assert_close(lines[0].p_on_b, [2.0, 0.0], EPS);
    assert_close(lines[0].normal, [1.0, 0.0], EPS);
    assert!(check_tangent_line(&a, &b, &lines[0]));

    // Small circle first: contact on the far side of `a`.
    let a = Circle2::new(0.0, 0.0, 1.0);
    let b = Circle2::new(1.0, 0.0, 2.0);
    let lines = circle_circle_tangents(&a, &b).unwrap();
    assert_eq!(lines.len(), 1);
    assert_close(lines[0].p_on_a, [-1.0, 0.0], EPS);
    assert_close(lines[0].p_on_b, [-1.0, 0.0], EPS);
    assert_close(lines[0].normal, [-1.0, 0.0], EPS);
    assert!(check_tangent_line(&a, &b, &lines[0]));
}

#[test]
fn external_touching_internal_line_through_contact() {
    let a = Circle2::new(0.0, 0.0, 1.0);
    let b = Circle2::new(3.0, 0.0, 2.0);
    let lines = circle_circle_tangents(&a, &b).unwrap();
    assert_eq!(lines.len(), 3);
    let int = &lines[2];
    assert_eq!(int.kind, TangentKind::Internal);
    assert_close(int.p_on_a, [1.0, 0.0], EPS);
    assert_close(int.p_on_b, [1.0, 0.0], EPS);
    assert_close(int.normal, [1.0, 0.0], EPS);
    for l in &lines {
        assert!(check_tangent_line(&a, &b, l));
    }
}

#[test]
fn tangency_band_is_scaled_by_radius() {
    for k in [1e-3, 1.0, 1e4] {
        let a = Circle2::new(0.0, 0.0, 2.0 * k);
        // Within the band: still external touching (3 lines).
        let b = Circle2::new(3.0 * k * (1.0 + 1e-12), 0.0, k);
        assert_eq!(circle_circle_tangents(&a, &b).unwrap().len(), 3);
        // Outside the band: separated (4 lines).
        let b = Circle2::new(3.0 * k * (1.0 + 1e-7), 0.0, k);
        let lines = circle_circle_tangents(&a, &b).unwrap();
        assert_eq!(lines.len(), 4);
        for l in &lines {
            assert!(check_tangent_line(&a, &b, l));
        }
        // Within the band of internal touching: one line.
        let b = Circle2::new(k * (1.0 - 1e-12), 0.0, k);
        assert_eq!(circle_circle_tangents(&a, &b).unwrap().len(), 1);
    }
}

#[test]
fn concentric_circles_are_rejected() {
    let a = Circle2::new(3.0, -4.0, 2.0);
    for r in [2.0, 1.0, 5.0] {
        assert_eq!(
            circle_circle_tangents(&a, &Circle2::new(3.0, -4.0, r)),
            Err(TangentError::Coincident)
        );
    }
    assert_eq!(
        circle_circle_tangents(&a, &Circle2::new(3.0 + 1e-12, -4.0, 1.0)),
        Err(TangentError::Coincident)
    );
}

#[test]
fn circle_circle_rejects_bad_input() {
    let ok = Circle2::new(0.0, 0.0, 1.0);
    let cases = [
        (Circle2::new(f64::NAN, 0.0, 1.0), TangentError::NonFinite),
        (
            Circle2::new(0.0, f64::NEG_INFINITY, 1.0),
            TangentError::NonFinite,
        ),
        (
            Circle2::new(5.0, 0.0, f64::INFINITY),
            TangentError::NonFinite,
        ),
        (
            Circle2::new(5.0, 0.0, -1.0),
            TangentError::NonPositiveRadius,
        ),
        (Circle2::new(5.0, 0.0, 0.0), TangentError::NonPositiveRadius),
    ];
    for (bad, err) in cases {
        assert_eq!(circle_circle_tangents(&ok, &bad), Err(err));
        assert_eq!(circle_circle_tangents(&bad, &ok), Err(err));
    }
}

#[test]
fn equal_radius_external_tangents_are_parallel_to_centers() {
    let a = Circle2::new(-1.0, 2.0, 0.75);
    let b = Circle2::new(3.0, 5.0, 0.75);
    let lines = circle_circle_tangents(&a, &b).unwrap();
    let axis = [4.0, 3.0];
    for l in &lines[..2] {
        let dir = [l.p_on_b[0] - l.p_on_a[0], l.p_on_b[1] - l.p_on_a[1]];
        let cross = dir[0] * axis[1] - dir[1] * axis[0];
        assert!(cross.abs() < 1e-12);
    }
}

#[test]
fn ordering_is_kind_then_positive_side() {
    let mut rng = Lcg(0x5eed_0001);
    for _ in 0..200 {
        let a = Circle2::new(
            rng.range(-5.0, 5.0),
            rng.range(-5.0, 5.0),
            rng.range(0.1, 2.0),
        );
        let ang = rng.range(0.0, std::f64::consts::TAU);
        let d = a.r + rng.range(2.1, 6.0);
        let b = Circle2::new(
            a.cx + d * ang.cos(),
            a.cy + d * ang.sin(),
            rng.range(0.1, 2.0),
        );
        let lines = circle_circle_tangents(&a, &b).unwrap();
        assert_eq!(lines.len(), 4);
        let u = [ang.cos(), ang.sin()];
        let side = |l: &TangentLine| u[0] * l.normal[1] - u[1] * l.normal[0];
        let mut sorted = kinds(&lines);
        sorted.sort();
        assert_eq!(kinds(&lines), sorted);
        assert!(side(&lines[0]) > 0.0 && side(&lines[1]) < 0.0);
        assert!(side(&lines[2]) > 0.0 && side(&lines[3]) < 0.0);
    }
}

#[test]
fn outputs_are_bitwise_deterministic() {
    let a = Circle2::new(0.3, -1.7, 1.1);
    let b = Circle2::new(4.9, 2.2, 0.6);
    let l1 = Line2::new([0.1, 0.2], [3.0, 1.0]);
    let l2 = Line2::new([-1.0, 4.0], [2.0, -2.0]);
    for _ in 0..3 {
        assert_eq!(
            circle_circle_tangents(&a, &b).unwrap(),
            circle_circle_tangents(&a, &b).unwrap()
        );
        assert_eq!(
            point_circle_tangents([9.0, 1.0], &a).unwrap(),
            point_circle_tangents([9.0, 1.0], &a).unwrap()
        );
        assert_eq!(
            tangent_circles_line_line(&l1, &l2, 0.4).unwrap(),
            tangent_circles_line_line(&l1, &l2, 0.4).unwrap()
        );
        assert_eq!(
            tangent_circles_line_circle(&l1, &b, 0.4).unwrap(),
            tangent_circles_line_circle(&l1, &b, 0.4).unwrap()
        );
    }
}

// ---------------------------------------------------------- line-line

#[test]
fn line_line_fillet_axes_hand_values() {
    let x = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let y = Line2::new([0.0, 0.0], [0.0, 1.0]);
    let circles = tangent_circles_line_line(&x, &y, 1.0).unwrap();
    // Normal of x is +y; normal of y is -x.
    let expect = [
        (Side::Positive, Side::Positive, [-1.0, 1.0]),
        (Side::Positive, Side::Negative, [1.0, 1.0]),
        (Side::Negative, Side::Positive, [-1.0, -1.0]),
        (Side::Negative, Side::Negative, [1.0, -1.0]),
    ];
    assert_eq!(circles.len(), 4);
    for (c, (sa, sb, center)) in circles.iter().zip(expect) {
        assert_eq!(c.side_a, sa);
        assert_eq!(c.contact_b, Contact::Line(sb));
        assert_close(c.center, center, EPS);
        assert_close(c.p_on_a, [center[0], 0.0], EPS);
        assert_close(c.p_on_b, [0.0, center[1]], EPS);
        assert_eq!(c.radius, 1.0);
        assert!(check_tangent_circle_lines(&x, &y, c));
    }
}

#[test]
fn line_line_fillet_sixty_degree_corner() {
    // Lines at 0 and 60 degrees through the origin; the fillet in the
    // wedge has its center on the 30 degree bisector at distance 2r.
    let a = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let b = Line2::new([0.0, 0.0], [0.5, S3]);
    let r = 0.5;
    let circles = tangent_circles_line_line(&a, &b, r).unwrap();
    let wedge = circles
        .iter()
        .find(|c| c.side_a == Side::Positive && c.contact_b == Contact::Line(Side::Negative))
        .unwrap();
    assert_close(wedge.center, [2.0 * r * S3, r], EPS);
    assert_close(wedge.p_on_a, [2.0 * r * S3, 0.0], EPS);
    for c in &circles {
        assert!(check_tangent_circle_lines(&a, &b, c));
    }
}

#[test]
fn line_line_parallel_has_no_solution() {
    let a = Line2::new([0.0, 0.0], [1.0, 0.0]);
    for b in [
        Line2::new([0.0, 2.0], [5.0, 2.0]),
        Line2::new([3.0, 2.0], [-1.0, 2.0]),
        Line2::new([0.0, 0.0], [2.0, 0.0]),
    ] {
        assert_eq!(
            tangent_circles_line_line(&a, &b, 1.0),
            Err(TangentError::NoSolution)
        );
    }
    // A small but resolvable angle still has solutions.
    let b = Line2::new([0.0, 0.0], [1.0, 1e-6]);
    let circles = tangent_circles_line_line(&a, &b, 1e-3).unwrap();
    for c in &circles {
        assert!(check_tangent_circle_lines(&a, &b, c));
    }
}

#[test]
fn line_line_rejects_bad_input() {
    let a = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let b = Line2::new([0.0, 0.0], [0.0, 1.0]);
    assert_eq!(
        tangent_circles_line_line(&a, &b, -1.0),
        Err(TangentError::NonPositiveRadius)
    );
    assert_eq!(
        tangent_circles_line_line(&a, &b, 0.0),
        Err(TangentError::NonPositiveRadius)
    );
    assert_eq!(
        tangent_circles_line_line(&a, &b, f64::NAN),
        Err(TangentError::NonFinite)
    );
    assert_eq!(
        tangent_circles_line_line(&Line2::new([1.0, 1.0], [1.0, 1.0]), &b, 1.0),
        Err(TangentError::Coincident)
    );
    assert_eq!(
        tangent_circles_line_line(&a, &Line2::new([f64::NAN, 0.0], [0.0, 1.0]), 1.0),
        Err(TangentError::NonFinite)
    );
}

// ---------------------------------------------------------- line-circle

#[test]
fn line_circle_hand_values() {
    // Line y = 0, circle center (0, 3) radius 1, tangent radius 2.
    let line = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let circle = Circle2::new(0.0, 3.0, 1.0);
    let res = tangent_circles_line_circle(&line, &circle, 2.0).unwrap();
    let w = 8.0_f64.sqrt();
    assert_eq!(res.len(), 3);
    assert_eq!(res[0].contact_b, Contact::Circle(TangentKind::External));
    assert_close(res[0].center, [w, 2.0], EPS);
    assert_close(res[1].center, [-w, 2.0], EPS);
    assert_close(res[0].p_on_a, [w, 0.0], EPS);
    assert_close(res[0].p_on_b, [w / 3.0, 3.0 - 1.0 / 3.0], EPS);
    // Internal: tangent circle encloses the given circle, touching at top.
    assert_eq!(res[2].contact_b, Contact::Circle(TangentKind::Internal));
    assert_close(res[2].center, [0.0, 2.0], EPS);
    assert_close(res[2].p_on_a, [0.0, 0.0], EPS);
    assert_close(res[2].p_on_b, [0.0, 4.0], EPS);
    for c in &res {
        assert_eq!(c.side_a, Side::Positive);
        assert!(check_tangent_circle_line_circle(&line, &circle, c));
    }
}

#[test]
fn line_circle_secant_gives_eight_ordered_circles() {
    let line = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let circle = Circle2::new(0.0, 0.0, 2.0);
    let res = tangent_circles_line_circle(&line, &circle, 0.5).unwrap();
    assert_eq!(res.len(), 8);
    let keys: Vec<(Contact, Side)> = res.iter().map(|c| (c.contact_b, c.side_a)).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
    let we = 6.0_f64.sqrt();
    let wi = 2.0_f64.sqrt();
    let expect = [
        [we, 0.5],
        [-we, 0.5],
        [we, -0.5],
        [-we, -0.5],
        [wi, 0.5],
        [-wi, 0.5],
        [wi, -0.5],
        [-wi, -0.5],
    ];
    for (c, center) in res.iter().zip(expect) {
        assert_close(c.center, center, EPS);
        assert!(check_tangent_circle_line_circle(&line, &circle, c));
    }
}

#[test]
fn line_circle_touching_and_empty_cases() {
    let line = Line2::new([0.0, 0.0], [1.0, 0.0]);
    // Offset line touches the offset circle: one circle in the gap.
    let circle = Circle2::new(0.0, 3.0, 1.0);
    let res = tangent_circles_line_circle(&line, &circle, 1.0).unwrap();
    assert_eq!(res.len(), 1, "equal radii skip the internal family");
    assert_close(res[0].center, [0.0, 1.0], EPS);
    assert_close(res[0].p_on_b, [0.0, 2.0], EPS);
    // Gap wider than the diameter: no circle fits.
    let far = Circle2::new(0.0, 10.0, 1.0);
    assert!(
        tangent_circles_line_circle(&line, &far, 1.0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn line_circle_rejects_bad_input() {
    let line = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let circle = Circle2::new(0.0, 3.0, 1.0);
    assert_eq!(
        tangent_circles_line_circle(&line, &circle, -2.0),
        Err(TangentError::NonPositiveRadius)
    );
    assert_eq!(
        tangent_circles_line_circle(&line, &Circle2::new(0.0, 3.0, 0.0), 1.0),
        Err(TangentError::NonPositiveRadius)
    );
    assert_eq!(
        tangent_circles_line_circle(&line, &Circle2::new(f64::NAN, 3.0, 1.0), 1.0),
        Err(TangentError::NonFinite)
    );
    assert_eq!(
        tangent_circles_line_circle(&Line2::new([2.0, 2.0], [2.0, 2.0]), &circle, 1.0),
        Err(TangentError::Coincident)
    );
    assert_eq!(
        tangent_circles_line_circle(&line, &circle, f64::INFINITY),
        Err(TangentError::NonFinite)
    );
}

// ---------------------------------------------------------- invariants

#[test]
fn radius_perpendicular_invariant_seeded_random() {
    let mut rng = Lcg(0x0bad_cafe_1234);
    let mut checked = 0usize;
    for _ in 0..500 {
        let a = Circle2::new(
            rng.range(-50.0, 50.0),
            rng.range(-50.0, 50.0),
            rng.range(0.01, 20.0),
        );
        let b = Circle2::new(
            rng.range(-50.0, 50.0),
            rng.range(-50.0, 50.0),
            rng.range(0.01, 20.0),
        );
        let p = [rng.range(-80.0, 80.0), rng.range(-80.0, 80.0)];
        let l1 = Line2::new(
            [rng.range(-50.0, 50.0), rng.range(-50.0, 50.0)],
            [rng.range(-50.0, 50.0), rng.range(-50.0, 50.0)],
        );
        let l2 = Line2::new(
            [rng.range(-50.0, 50.0), rng.range(-50.0, 50.0)],
            [rng.range(-50.0, 50.0), rng.range(-50.0, 50.0)],
        );
        let r = rng.range(0.01, 20.0);

        for t in point_circle_tangents(p, &a).unwrap() {
            assert!(check_point_tangent(p, &a, t), "{p:?} {a:?} {t:?}");
            checked += 1;
        }
        for l in circle_circle_tangents(&a, &b).unwrap() {
            assert!(check_tangent_line(&a, &b, &l), "{a:?} {b:?} {l:?}");
            checked += 1;
        }
        for c in tangent_circles_line_line(&l1, &l2, r).unwrap() {
            assert!(
                check_tangent_circle_lines(&l1, &l2, &c),
                "{l1:?} {l2:?} {c:?}"
            );
            checked += 1;
        }
        for c in tangent_circles_line_circle(&l1, &b, r).unwrap() {
            assert!(
                check_tangent_circle_line_circle(&l1, &b, &c),
                "{l1:?} {b:?} {c:?}"
            );
            checked += 1;
        }
    }
    assert!(checked > 3000, "only {checked} results checked");
}

#[test]
fn checks_reject_perturbed_results() {
    let a = Circle2::new(0.0, 0.0, 1.0);
    let b = Circle2::new(4.0, 0.0, 1.0);
    let mut l = circle_circle_tangents(&a, &b).unwrap()[0];
    assert!(check_tangent_line(&a, &b, &l));
    l.p_on_b[1] += 1e-6;
    assert!(!check_tangent_line(&a, &b, &l));
    let mut wrong_kind = circle_circle_tangents(&a, &b).unwrap()[2];
    wrong_kind.kind = TangentKind::External;
    assert!(!check_tangent_line(&a, &b, &wrong_kind));

    assert!(!check_point_tangent([2.0, 0.0], &a, [0.0, 1.0]));

    let x = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let y = Line2::new([0.0, 0.0], [0.0, 1.0]);
    let mut c: TangentCircle = tangent_circles_line_line(&x, &y, 1.0).unwrap()[0];
    c.side_a = Side::Negative;
    assert!(!check_tangent_circle_lines(&x, &y, &c));
    assert!(!check_tangent_circle_line_circle(&x, &a, &c));
}

fn assert_lines_equivariant(a: &Circle2, b: &Circle2, sim: Sim) {
    let base = circle_circle_tangents(a, b).unwrap();
    let (ta, tb) = (sim.circle(a), sim.circle(b));
    let moved = circle_circle_tangents(&ta, &tb).unwrap();
    assert_eq!(kinds(&base), kinds(&moved));
    let tol = 1e-9 * sim.k * 10.0 + 1e-9 * sim.t[0].abs().max(sim.t[1].abs());
    for (l, m) in base.iter().zip(&moved) {
        assert_close(sim.p(l.p_on_a), m.p_on_a, tol);
        assert_close(sim.p(l.p_on_b), m.p_on_b, tol);
        assert!(check_tangent_line(&ta, &tb, m));
    }
}

#[test]
fn circle_tangents_translation_rotation_scale_equivariance() {
    let pairs = [
        (Circle2::new(0.0, 0.0, 1.0), Circle2::new(4.0, 1.0, 0.5)),
        (Circle2::new(1.0, -2.0, 2.0), Circle2::new(2.5, -1.0, 1.0)),
        (Circle2::new(-3.0, 1.0, 0.3), Circle2::new(-1.0, 2.0, 1.7)),
    ];
    for (theta, k, t) in SIMS {
        let sim = Sim::new(theta, k, t);
        for (a, b) in &pairs {
            assert_lines_equivariant(a, b, sim);
        }
        let c = Circle2::new(1.0, 1.0, 1.5);
        let p = [4.0, -2.0];
        let base = point_circle_tangents(p, &c).unwrap();
        let moved = point_circle_tangents(sim.p(p), &sim.circle(&c)).unwrap();
        assert_eq!(base.len(), moved.len());
        for (u, v) in base.iter().zip(&moved) {
            assert_close(sim.p(*u), *v, 1e-9 * (k * 10.0 + 200.0));
        }
    }
}

#[test]
fn tangent_circles_translation_rotation_scale_equivariance() {
    let l1 = Line2::new([0.0, 0.0], [3.0, 1.0]);
    let l2 = Line2::new([1.0, 4.0], [2.0, -2.0]);
    let circle = Circle2::new(2.0, 2.5, 1.2);
    let r = 0.7;
    for (theta, k, t) in SIMS {
        let sim = Sim::new(theta, k, t);
        let tol = 1e-9 * (k * 10.0 + 200.0);
        let base = tangent_circles_line_line(&l1, &l2, r).unwrap();
        let moved = tangent_circles_line_line(&sim.line(&l1), &sim.line(&l2), r * k).unwrap();
        assert_eq!(base.len(), moved.len());
        for (u, v) in base.iter().zip(&moved) {
            assert_eq!((u.side_a, u.contact_b), (v.side_a, v.contact_b));
            assert_close(sim.p(u.center), v.center, tol);
            assert_close(sim.p(u.p_on_a), v.p_on_a, tol);
            assert_close(sim.p(u.p_on_b), v.p_on_b, tol);
        }
        let base = tangent_circles_line_circle(&l1, &circle, r).unwrap();
        let moved =
            tangent_circles_line_circle(&sim.line(&l1), &sim.circle(&circle), r * k).unwrap();
        assert!(!base.is_empty());
        assert_eq!(base.len(), moved.len());
        for (u, v) in base.iter().zip(&moved) {
            assert_eq!((u.side_a, u.contact_b), (v.side_a, v.contact_b));
            assert_close(sim.p(u.center), v.center, tol);
            assert_close(sim.p(u.p_on_a), v.p_on_a, tol);
            assert_close(sim.p(u.p_on_b), v.p_on_b, tol);
        }
    }
}

#[test]
fn error_display_is_descriptive() {
    assert_eq!(
        TangentError::NonFinite.to_string(),
        "non-finite input or result"
    );
    assert_eq!(
        TangentError::NonPositiveRadius.to_string(),
        "radius must be positive"
    );
    assert_eq!(
        TangentError::Coincident.to_string(),
        "coincident or concentric input"
    );
    assert_eq!(
        TangentError::NoSolution.to_string(),
        "no isolated tangent solution"
    );
    assert_eq!(Side::Positive.sign(), 1.0);
    assert_eq!(Side::Negative.sign(), -1.0);
}

/// HR-G2404: the line-circle chord half-width must not overflow or underflow
/// when `rho * rho` leaves the `f64` range at large or tiny finite scales.
#[test]
fn line_circle_extreme_scales_keep_chord_width() {
    let x = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let half_width = 1.75_f64.sqrt();
    for k in [1.0, 1e154, 1e155, 1e200, 1e-165, 1e-200] {
        // Offset-line distance 1.5k against external offset radius 2k.
        let b = Circle2::new(0.0, 2.5 * k, k);
        let out = tangent_circles_line_circle(&x, &b, k).unwrap();
        assert_eq!(out.len(), 2, "scale {k:e}");
        for (c, sign) in out.iter().zip([1.0, -1.0]) {
            assert_eq!(c.contact_b, Contact::Circle(TangentKind::External));
            assert_eq!(c.side_a, Side::Positive);
            assert_close(c.center, [sign * half_width * k, k], 1e-12 * k);
            assert!(check_tangent_circle_line_circle(&x, &b, c), "scale {k:e}");
        }
        assert!(out[0].center[0] > out[1].center[0], "scale {k:e}");
    }
}

#[test]
fn line_circle_offset_radius_overflow_is_non_finite() {
    let x = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let b = Circle2::new(0.0, 0.0, f64::MAX);
    assert_eq!(
        tangent_circles_line_circle(&x, &b, f64::MAX),
        Err(TangentError::NonFinite)
    );
}

#[test]
fn checks_hold_at_extreme_scales() {
    for k in [1e154, 1e200, 1e-165, 1e-300] {
        let c = Circle2::new(0.0, 0.0, k);
        let p = [2.0 * k, 0.0];
        let ts = point_circle_tangents(p, &c).unwrap();
        assert_eq!(ts.len(), 2, "scale {k:e}");
        for t in ts {
            assert!(check_point_tangent(p, &c, t), "scale {k:e}");
        }
        let b = Circle2::new(4.0 * k, 0.0, k);
        for l in circle_circle_tangents(&c, &b).unwrap() {
            assert!(check_tangent_line(&c, &b, &l), "scale {k:e}");
        }
    }
}

/// HR-G2404: the `check_*` functions must fail closed on non-finite inputs
/// and non-positive radii instead of inflating the tolerance to infinity.
#[test]
fn checks_reject_non_finite_and_non_positive_inputs() {
    let unit = Circle2::new(0.0, 0.0, 1.0);
    let inf = f64::INFINITY;
    let nan = f64::NAN;

    assert!(!check_point_tangent([inf, 0.0], &unit, [1.0, 0.0]));
    assert!(!check_point_tangent([nan, 0.0], &unit, [1.0, 0.0]));
    assert!(!check_point_tangent([2.0, 0.0], &unit, [inf, 0.0]));
    assert!(!check_point_tangent(
        [2.0, 0.0],
        &Circle2::new(0.0, 0.0, inf),
        [1.0, 0.0]
    ));
    assert!(!check_point_tangent(
        [0.0, 2.0],
        &Circle2::new(0.0, 0.0, -1.0),
        [0.0, -1.0]
    ));
    assert!(!check_point_tangent(
        [0.0, 0.0],
        &Circle2::new(0.0, 0.0, 0.0),
        [0.0, 0.0]
    ));

    let line = TangentLine {
        p_on_a: [0.6, inf],
        p_on_b: [0.6, 0.0],
        kind: TangentKind::External,
        normal: [0.6, 0.8],
    };
    assert!(!check_tangent_line(&unit, &unit, &line));
    let a = Circle2::new(0.0, 0.0, 1.0);
    let b = Circle2::new(4.0, 0.0, 1.0);
    let good = circle_circle_tangents(&a, &b).unwrap()[0];
    assert!(check_tangent_line(&a, &b, &good));
    let mut bad = good;
    bad.normal = [nan, 1.0];
    assert!(!check_tangent_line(&a, &b, &bad));
    assert!(!check_tangent_line(&Circle2::new(0.0, 0.0, inf), &b, &good));
    assert!(!check_tangent_line(
        &a,
        &Circle2::new(4.0, 0.0, -1.0),
        &good
    ));

    let x = Line2::new([0.0, 0.0], [1.0, 0.0]);
    let y = Line2::new([0.0, 0.0], [0.0, 1.0]);
    let negative = TangentCircle {
        center: [1.0, -1.0],
        radius: -1.0,
        p_on_a: [1.0, 0.0],
        p_on_b: [0.0, -1.0],
        side_a: Side::Positive,
        contact_b: Contact::Line(Side::Positive),
    };
    assert!(!check_tangent_circle_lines(&x, &y, &negative));
    let fillet = tangent_circles_line_line(&x, &y, 1.0).unwrap()[0];
    assert!(check_tangent_circle_lines(&x, &y, &fillet));
    let mut inf_center = fillet;
    inf_center.center = [inf, 1.0];
    assert!(!check_tangent_circle_lines(&x, &y, &inf_center));
    let mut zero = fillet;
    zero.radius = 0.0;
    assert!(!check_tangent_circle_lines(&x, &y, &zero));
    let inf_line = Line2::new([0.0, 0.0], [inf, 0.0]);
    assert!(!check_tangent_circle_lines(&inf_line, &y, &fillet));

    let b = Circle2::new(0.0, 3.0, 1.0);
    let c = tangent_circles_line_circle(&x, &b, 1.0).unwrap()[0];
    assert!(check_tangent_circle_line_circle(&x, &b, &c));
    let mut neg_c = c;
    neg_c.radius = -1.0;
    assert!(!check_tangent_circle_line_circle(&x, &b, &neg_c));
    let mut inf_p = c;
    inf_p.p_on_b = [nan, 0.0];
    assert!(!check_tangent_circle_line_circle(&x, &b, &inf_p));
    assert!(!check_tangent_circle_line_circle(
        &x,
        &Circle2::new(0.0, 3.0, -1.0),
        &c
    ));
    assert!(!check_tangent_circle_line_circle(
        &x,
        &Circle2::new(0.0, inf, 1.0),
        &c
    ));
}
