use destruction::impact_impulse::{
    Body, Contact, ImpactError, ImpulseResult, effective_mass_along, relative_velocity, resolve,
};

const EPS: f64 = 1e-9;
const ZERO3: [f64; 3] = [0.0; 3];
const ZERO33: [[f64; 3]; 3] = [[0.0; 3]; 3];

// ---------- helpers ----------

fn diag(d: [f64; 3]) -> [[f64; 3]; 3] {
    [[d[0], 0.0, 0.0], [0.0, d[1], 0.0], [0.0, 0.0, d[2]]]
}

fn point_mass(mass: f64, velocity: [f64; 3]) -> Body {
    Body {
        inv_mass: 1.0 / mass,
        inv_inertia: ZERO33,
        velocity,
        angular_velocity: ZERO3,
    }
}

fn sphere(mass: f64, radius: f64, velocity: [f64; 3], angular_velocity: [f64; 3]) -> Body {
    let inertia = 0.4 * mass * radius * radius;
    Body {
        inv_mass: 1.0 / mass,
        inv_inertia: diag([1.0 / inertia; 3]),
        velocity,
        angular_velocity,
    }
}

fn wall() -> Body {
    Body {
        inv_mass: 0.0,
        inv_inertia: ZERO33,
        velocity: ZERO3,
        angular_velocity: ZERO3,
    }
}

fn centered(normal: [f64; 3], restitution: f64, friction: f64) -> Contact {
    Contact {
        point_offset_a: ZERO3,
        point_offset_b: ZERO3,
        normal,
        restitution,
        friction,
    }
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn normalize(a: [f64; 3]) -> [f64; 3] {
    scale(a, 1.0 / norm(a))
}

fn mat_vec(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}

fn mat_mul(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = ZERO33;
    for (i, row) in out.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn transpose(m: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = ZERO33;
    for (i, row) in m.iter().enumerate() {
        for (j, v) in row.iter().enumerate() {
            out[j][i] = *v;
        }
    }
    out
}

fn assert_close(a: f64, b: f64, tol: f64, what: &str) {
    assert!(
        (a - b).abs() <= tol * (1.0 + a.abs().max(b.abs())),
        "{what}: {a} vs {b}"
    );
}

fn assert_vec_close(a: [f64; 3], b: [f64; 3], tol: f64, what: &str) {
    for i in 0..3 {
        assert_close(a[i], b[i], tol, what);
    }
}

fn apply(a: &Body, b: &Body, r: &ImpulseResult) -> (Body, Body) {
    let mut a2 = *a;
    let mut b2 = *b;
    a2.velocity = add(a.velocity, r.delta_v_a);
    a2.angular_velocity = add(a.angular_velocity, r.delta_w_a);
    b2.velocity = add(b.velocity, r.delta_v_b);
    b2.angular_velocity = add(b.angular_velocity, r.delta_w_b);
    (a2, b2)
}

/// Deterministic xorshift64* generator so the seeded cases are identical on every platform.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    fn vec(&mut self, lo: f64, hi: f64) -> [f64; 3] {
        [self.range(lo, hi), self.range(lo, hi), self.range(lo, hi)]
    }

    fn unit_vec(&mut self) -> [f64; 3] {
        loop {
            let v = self.vec(-1.0, 1.0);
            let n = norm(v);
            if n > 0.1 && n <= 1.0 {
                return normalize(v);
            }
        }
    }
}

/// Rotation matrix from axis-angle (Rodrigues).
fn rotation(axis: [f64; 3], angle: f64) -> [[f64; 3]; 3] {
    let [x, y, z] = axis;
    let (s, c) = angle.sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c],
    ]
}

/// A random dynamic body with a rotated, positive-definite inertia tensor.
/// Returns the body and its (non-inverse) world inertia tensor.
fn random_body(rng: &mut Rng) -> (Body, [[f64; 3]; 3]) {
    let mass = rng.range(0.2, 20.0);
    let principal = rng.vec(0.1, 5.0);
    let rot = rotation(rng.unit_vec(), rng.range(0.0, std::f64::consts::TAU));
    let rt = transpose(&rot);
    let inv = mat_mul(
        &mat_mul(
            &rot,
            &diag([1.0 / principal[0], 1.0 / principal[1], 1.0 / principal[2]]),
        ),
        &rt,
    );
    let inertia = mat_mul(&mat_mul(&rot, &diag(principal)), &rt);
    let body = Body {
        inv_mass: 1.0 / mass,
        inv_inertia: inv,
        velocity: rng.vec(-5.0, 5.0),
        angular_velocity: rng.vec(-3.0, 3.0),
    };
    (body, inertia)
}

/// A random contact that is guaranteed to be approaching (normal flipped if needed).
fn random_approaching_case(rng: &mut Rng) -> (Body, [[f64; 3]; 3], Body, [[f64; 3]; 3], Contact) {
    loop {
        let (a, ia) = random_body(rng);
        let (b, ib) = random_body(rng);
        let mut c = Contact {
            point_offset_a: rng.vec(-1.0, 1.0),
            point_offset_b: rng.vec(-1.0, 1.0),
            normal: rng.unit_vec(),
            restitution: rng.unit(),
            friction: rng.range(0.0, 1.5),
        };
        let vn = dot(relative_velocity(&a, &b, &c), c.normal);
        if vn.abs() < 1e-3 {
            continue;
        }
        if vn > 0.0 {
            c.normal = scale(c.normal, -1.0);
        }
        return (a, ia, b, ib, c);
    }
}

fn kinetic_energy(body: &Body, inertia: &[[f64; 3]; 3]) -> f64 {
    if body.inv_mass == 0.0 {
        return 0.0;
    }
    let w = body.angular_velocity;
    0.5 * dot(body.velocity, body.velocity) / body.inv_mass + 0.5 * dot(w, mat_vec(inertia, w))
}

fn swapped(c: &Contact) -> Contact {
    Contact {
        point_offset_a: c.point_offset_b,
        point_offset_b: c.point_offset_a,
        normal: scale(c.normal, -1.0),
        restitution: c.restitution,
        friction: c.friction,
    }
}

// ---------- analytic cases ----------

#[test]
fn equal_mass_elastic_head_on_swaps_velocities() {
    let a = point_mass(2.0, [1.0, 0.0, 0.0]);
    let b = point_mass(2.0, [-1.0, 0.0, 0.0]);
    let c = centered([1.0, 0.0, 0.0], 1.0, 0.0);
    let r = resolve(&a, &b, &c).unwrap();
    assert!(!r.separating);
    assert_close(r.normal_impulse, 4.0, EPS, "j");
    let (a2, b2) = apply(&a, &b, &r);
    assert_vec_close(a2.velocity, [-1.0, 0.0, 0.0], EPS, "va'");
    assert_vec_close(b2.velocity, [1.0, 0.0, 0.0], EPS, "vb'");
}

#[test]
fn equal_mass_elastic_swap_along_oblique_normal() {
    let n = normalize([1.0, 2.0, -0.5]);
    let a = sphere(3.0, 0.5, scale(n, 2.5), ZERO3);
    let b = sphere(3.0, 0.5, scale(n, -0.7), ZERO3);
    let r = resolve(&a, &b, &centered(n, 1.0, 0.4)).unwrap();
    let (a2, b2) = apply(&a, &b, &r);
    assert_vec_close(a2.velocity, b.velocity, EPS, "va' = vb");
    assert_vec_close(b2.velocity, a.velocity, EPS, "vb' = va");
    assert_vec_close(r.tangent_impulse, ZERO3, EPS, "no slip, no friction");
}

#[test]
fn unequal_masses_match_analytic_1d_formula() {
    for &(ma, mb, ua, ub) in &[
        (1.0, 3.0, 4.0, -2.0),
        (10.0, 0.5, 1.0, 0.0),
        (0.3, 7.0, 0.0, -3.5),
    ] {
        for &e in &[0.0, 0.25, 0.6, 1.0] {
            let a = point_mass(ma, [ua, 0.0, 0.0]);
            let b = point_mass(mb, [ub, 0.0, 0.0]);
            let r = resolve(&a, &b, &centered([1.0, 0.0, 0.0], e, 0.0)).unwrap();
            let (a2, b2) = apply(&a, &b, &r);
            let va = (ma * ua + mb * ub + mb * e * (ub - ua)) / (ma + mb);
            let vb = (ma * ua + mb * ub + ma * e * (ua - ub)) / (ma + mb);
            assert_close(a2.velocity[0], va, EPS, "va'");
            assert_close(b2.velocity[0], vb, EPS, "vb'");
            let jexp = (1.0 + e) * (ua - ub) * ma * mb / (ma + mb);
            assert_close(r.normal_impulse, jexp, EPS, "j");
        }
    }
}

#[test]
fn perfectly_inelastic_moves_together() {
    let a = point_mass(2.0, [3.0, 1.0, 0.0]);
    let b = point_mass(6.0, [-1.0, 1.0, 0.0]);
    let c = centered([1.0, 0.0, 0.0], 0.0, 0.0);
    let r = resolve(&a, &b, &c).unwrap();
    let (a2, b2) = apply(&a, &b, &r);
    // Common normal velocity = momentum / total mass = (6 - 6) / 8 = 0.
    assert_close(a2.velocity[0], 0.0, EPS, "va'x");
    assert_close(b2.velocity[0], 0.0, EPS, "vb'x");
    let vn_after = dot(relative_velocity(&a2, &b2, &c), c.normal);
    assert_close(vn_after, 0.0, EPS, "post vn");
}

#[test]
fn inelastic_off_center_frictionless_zeroes_normal_velocity() {
    let a = sphere(1.5, 0.4, [2.0, 0.3, -0.2], [0.5, -1.0, 2.0]);
    let b = sphere(4.0, 0.9, [-1.0, 0.0, 0.1], [0.0, 0.7, -0.3]);
    let c = Contact {
        point_offset_a: [0.3, 0.2, -0.1],
        point_offset_b: [-0.6, 0.4, 0.5],
        normal: normalize([1.0, 0.2, -0.1]),
        restitution: 0.0,
        friction: 0.0,
    };
    let r = resolve(&a, &b, &c).unwrap();
    let (a2, b2) = apply(&a, &b, &r);
    assert_close(
        dot(relative_velocity(&a2, &b2, &c), c.normal),
        0.0,
        EPS,
        "post vn",
    );
}

#[test]
fn restitution_scales_post_normal_velocity_without_friction() {
    let mut rng = Rng(0xABCD_1234);
    for _ in 0..50 {
        let (a, _, b, _, mut c) = random_approaching_case(&mut rng);
        c.friction = 0.0;
        let vn = dot(relative_velocity(&a, &b, &c), c.normal);
        let r = resolve(&a, &b, &c).unwrap();
        let (a2, b2) = apply(&a, &b, &r);
        let vn_after = dot(relative_velocity(&a2, &b2, &c), c.normal);
        assert_close(vn_after, -c.restitution * vn, 1e-9, "vn' = -e vn");
    }
}

#[test]
fn ball_against_static_wall_rebounds() {
    let ball = point_mass(2.0, [3.0, -1.0, 0.0]);
    let r = resolve(&ball, &wall(), &centered([1.0, 0.0, 0.0], 0.5, 0.0)).unwrap();
    let (ball2, wall2) = apply(&ball, &wall(), &r);
    assert_vec_close(ball2.velocity, [-1.5, -1.0, 0.0], EPS, "ball'");
    assert_vec_close(wall2.velocity, ZERO3, 0.0, "wall stays");
    assert_vec_close(r.delta_v_b, ZERO3, 0.0, "wall dv");
    assert_vec_close(r.delta_w_b, ZERO3, 0.0, "wall dw");
    assert_close(r.normal_impulse, 9.0, EPS, "j = (1+e) m |vn|");
}

#[test]
fn static_body_as_a_works_too() {
    let ball = point_mass(1.0, [0.0, 0.0, -4.0]);
    // Ground is A, ball is B above it; normal points from ground up to the ball.
    let r = resolve(&wall(), &ball, &centered([0.0, 0.0, 1.0], 1.0, 0.0)).unwrap();
    let (_, ball2) = apply(&wall(), &ball, &r);
    assert_vec_close(ball2.velocity, [0.0, 0.0, 4.0], EPS, "bounce");
}

#[test]
fn separating_case_returns_zero_impulse() {
    let a = point_mass(1.0, [-1.0, 0.0, 0.0]);
    let b = point_mass(1.0, [1.0, 0.0, 0.0]);
    let r = resolve(&a, &b, &centered([1.0, 0.0, 0.0], 0.8, 0.5)).unwrap();
    assert!(r.separating);
    assert_eq!(r.normal_impulse, 0.0);
    for v in [
        r.tangent_impulse,
        r.delta_v_a,
        r.delta_w_a,
        r.delta_v_b,
        r.delta_w_b,
    ] {
        assert_eq!(v, ZERO3);
    }
}

#[test]
fn resting_contact_with_zero_normal_velocity_is_separating() {
    let a = point_mass(1.0, [0.0, 2.0, 0.0]);
    let b = point_mass(1.0, [0.0, -2.0, 0.0]);
    let r = resolve(&a, &b, &centered([1.0, 0.0, 0.0], 0.5, 1.0)).unwrap();
    assert!(r.separating);
    assert_eq!(r.tangent_impulse, ZERO3);
}

#[test]
fn both_static_is_rejected() {
    let c = centered([1.0, 0.0, 0.0], 0.5, 0.5);
    assert_eq!(resolve(&wall(), &wall(), &c), Err(ImpactError::BothStatic));
    assert_eq!(
        effective_mass_along(&wall(), &wall(), &c, [1.0, 0.0, 0.0]),
        Err(ImpactError::BothStatic)
    );
}

// ---------- seeded invariants ----------

#[test]
fn momentum_is_conserved_over_seeded_random_cases() {
    let mut rng = Rng(0x5EED_0001);
    for _ in 0..100 {
        let (a, _, b, _, c) = random_approaching_case(&mut rng);
        let r = resolve(&a, &b, &c).unwrap();
        let (a2, b2) = apply(&a, &b, &r);
        let p_before = add(
            scale(a.velocity, 1.0 / a.inv_mass),
            scale(b.velocity, 1.0 / b.inv_mass),
        );
        let p_after = add(
            scale(a2.velocity, 1.0 / a2.inv_mass),
            scale(b2.velocity, 1.0 / b2.inv_mass),
        );
        for i in 0..3 {
            assert!(
                (p_before[i] - p_after[i]).abs() <= 1e-9 * (1.0 + p_before[i].abs()),
                "momentum {i}: {} vs {}",
                p_before[i],
                p_after[i]
            );
        }
    }
}

#[test]
fn kinetic_energy_never_increases_over_seeded_random_cases() {
    let mut rng = Rng(0x5EED_0002);
    for i in 0..100 {
        let (a, ia, mut b, mut ib, c) = random_approaching_case(&mut rng);
        if i % 4 == 0 {
            // Mix in (non-moving) static partners.
            b = wall();
            ib = ZERO33;
        }
        let r = match resolve(&a, &b, &c) {
            Ok(r) => r,
            Err(e) => panic!("case {i}: {e}"),
        };
        let (a2, b2) = apply(&a, &b, &r);
        let before = kinetic_energy(&a, &ia) + kinetic_energy(&b, &ib);
        let after = kinetic_energy(&a2, &ia) + kinetic_energy(&b2, &ib);
        assert!(
            after <= before + 1e-9 * (1.0 + before),
            "case {i}: energy rose {before} -> {after}"
        );
    }
}

#[test]
fn elastic_frictionless_conserves_energy() {
    let mut rng = Rng(0x5EED_0003);
    for _ in 0..30 {
        let (a, ia, b, ib, mut c) = random_approaching_case(&mut rng);
        c.restitution = 1.0;
        c.friction = 0.0;
        let r = resolve(&a, &b, &c).unwrap();
        let (a2, b2) = apply(&a, &b, &r);
        let before = kinetic_energy(&a, &ia) + kinetic_energy(&b, &ib);
        let after = kinetic_energy(&a2, &ia) + kinetic_energy(&b2, &ib);
        assert_close(after, before, 1e-9, "elastic energy");
    }
}

#[test]
fn swapping_bodies_with_negated_normal_is_symmetric() {
    let mut rng = Rng(0x5EED_0004);
    for _ in 0..100 {
        let (a, _, b, _, c) = random_approaching_case(&mut rng);
        let r = resolve(&a, &b, &c).unwrap();
        let s = resolve(&b, &a, &swapped(&c)).unwrap();
        assert_eq!(r.separating, s.separating);
        assert_close(r.normal_impulse, s.normal_impulse, 1e-9, "j");
        assert_vec_close(
            r.tangent_impulse,
            scale(s.tangent_impulse, -1.0),
            1e-9,
            "jt",
        );
        assert_vec_close(r.delta_v_a, s.delta_v_b, 1e-9, "dva");
        assert_vec_close(r.delta_w_a, s.delta_w_b, 1e-9, "dwa");
        assert_vec_close(r.delta_v_b, s.delta_v_a, 1e-9, "dvb");
        assert_vec_close(r.delta_w_b, s.delta_w_a, 1e-9, "dwb");
    }
}

#[test]
fn friction_impulse_respects_coulomb_cap_over_random_cases() {
    let mut rng = Rng(0x5EED_0005);
    for _ in 0..100 {
        let (a, _, b, _, c) = random_approaching_case(&mut rng);
        let r = resolve(&a, &b, &c).unwrap();
        assert!(r.normal_impulse > 0.0);
        assert!(norm(r.tangent_impulse) <= c.friction * r.normal_impulse * (1.0 + 1e-12) + 1e-15);
        assert!(dot(r.tangent_impulse, c.normal).abs() <= 1e-9 * (1.0 + norm(r.tangent_impulse)));
    }
}

// ---------- spin and friction ----------

#[test]
fn off_center_hit_induces_spin_with_expected_sign() {
    // A moves +x into a static wall; the contact point sits above A's centre (+y).
    let a = sphere(1.0, 1.0, [1.0, 0.0, 0.0], ZERO3);
    let c = Contact {
        point_offset_a: [1.0, 1.0, 0.0],
        point_offset_b: ZERO3,
        normal: [1.0, 0.0, 0.0],
        restitution: 0.5,
        friction: 0.0,
    };
    let r = resolve(&a, &wall(), &c).unwrap();
    // Impulse on A is -j x at r = (1, 1, 0): torque r x (-j x) = +j z.
    assert!(r.delta_w_a[2] > 0.0, "spin z = {}", r.delta_w_a[2]);
    assert_close(r.delta_w_a[0], 0.0, EPS, "wx");
    assert_close(r.delta_w_a[1], 0.0, EPS, "wy");
    // Mirror the contact below the centre: spin flips.
    let mirrored = Contact {
        point_offset_a: [1.0, -1.0, 0.0],
        ..c
    };
    let m = resolve(&a, &wall(), &mirrored).unwrap();
    assert!(m.delta_w_a[2] < 0.0);
    assert_close(m.delta_w_a[2], -r.delta_w_a[2], EPS, "mirror");
}

#[test]
fn friction_under_cap_sticks() {
    // Ball hits the floor with small slip and high friction: slip is fully removed.
    let ball = point_mass(1.0, [0.5, 0.0, -4.0]);
    let floor_normal = [0.0, 0.0, -1.0]; // from ball (A) down to the floor (B)
    let c = centered(floor_normal, 0.0, 1.0);
    let r = resolve(&ball, &wall(), &c).unwrap();
    let (ball2, _) = apply(&ball, &wall(), &r);
    assert_vec_close(ball2.velocity, ZERO3, EPS, "stuck");
    assert!(norm(r.tangent_impulse) < c.friction * r.normal_impulse);
    // The impulse on the floor (B) points along the ball's slip (+x).
    assert_close(r.tangent_impulse[0], 0.5, EPS, "jt on B");
}

#[test]
fn friction_over_cap_slides_at_cap() {
    let ball = point_mass(2.0, [6.0, 0.0, -1.0]);
    let c = centered([0.0, 0.0, -1.0], 0.0, 0.3);
    let r = resolve(&ball, &wall(), &c).unwrap();
    assert_close(r.normal_impulse, 2.0, EPS, "j");
    assert_close(norm(r.tangent_impulse), 0.3 * 2.0, EPS, "|jt| = mu j");
    let (ball2, _) = apply(&ball, &wall(), &r);
    // Slip reduced by mu j / m = 0.3, still sliding in +x.
    assert_vec_close(ball2.velocity, [5.7, 0.0, 0.0], EPS, "sliding");
}

#[test]
fn friction_on_sphere_spins_it_up() {
    // A sphere skidding on the floor picks up rolling spin from friction.
    let ball = sphere(1.0, 1.0, [3.0, 0.0, -2.0], ZERO3);
    let c = Contact {
        point_offset_a: [0.0, 0.0, -1.0],
        point_offset_b: ZERO3,
        normal: [0.0, 0.0, -1.0],
        restitution: 0.0,
        friction: 0.2,
    };
    let r = resolve(&ball, &wall(), &c).unwrap();
    // Friction on the ball acts in -x at the bottom: torque (0,0,-1) x (-f,0,0) = (0, f, 0).
    assert!(r.delta_w_a[1] > 0.0);
    assert!(r.delta_v_a[0] < 0.0);
}

#[test]
fn zero_friction_gives_no_tangent_impulse() {
    let ball = point_mass(1.0, [5.0, -3.0, -2.0]);
    let r = resolve(&ball, &wall(), &centered([0.0, 0.0, -1.0], 0.4, 0.0)).unwrap();
    assert_eq!(r.tangent_impulse, ZERO3);
    let (ball2, _) = apply(&ball, &wall(), &r);
    assert_close(ball2.velocity[0], 5.0, EPS, "vx unchanged");
    assert_close(ball2.velocity[1], -3.0, EPS, "vy unchanged");
}

// ---------- validation ----------

#[test]
fn restitution_out_of_range_is_rejected() {
    let a = point_mass(1.0, [1.0, 0.0, 0.0]);
    for e in [-0.01, 1.0001, 5.0] {
        assert_eq!(
            resolve(&a, &wall(), &centered([1.0, 0.0, 0.0], e, 0.0)),
            Err(ImpactError::RestitutionOutOfRange)
        );
    }
}

#[test]
fn negative_friction_is_rejected() {
    let a = point_mass(1.0, [1.0, 0.0, 0.0]);
    assert_eq!(
        resolve(&a, &wall(), &centered([1.0, 0.0, 0.0], 0.5, -0.1)),
        Err(ImpactError::NegativeFriction)
    );
}

#[test]
fn negative_inverse_mass_is_rejected() {
    let mut a = point_mass(1.0, [1.0, 0.0, 0.0]);
    a.inv_mass = -1.0;
    let b = point_mass(1.0, ZERO3);
    let c = centered([1.0, 0.0, 0.0], 0.5, 0.0);
    assert_eq!(resolve(&a, &b, &c), Err(ImpactError::NegativeInverseMass));
    assert_eq!(resolve(&b, &a, &c), Err(ImpactError::NegativeInverseMass));
    assert_eq!(
        effective_mass_along(&a, &b, &c, [1.0, 0.0, 0.0]),
        Err(ImpactError::NegativeInverseMass)
    );
}

#[test]
fn nan_and_infinite_inputs_are_rejected() {
    let good_a = point_mass(1.0, [1.0, 0.0, 0.0]);
    let good_b = point_mass(1.0, ZERO3);
    let good_c = centered([1.0, 0.0, 0.0], 0.5, 0.5);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut a = good_a;
        a.velocity[1] = bad;
        assert_eq!(resolve(&a, &good_b, &good_c), Err(ImpactError::NonFinite));

        let mut a = good_a;
        a.inv_mass = bad;
        assert_eq!(resolve(&a, &good_b, &good_c), Err(ImpactError::NonFinite));

        let mut b = good_b;
        b.inv_inertia[2][1] = bad;
        assert_eq!(resolve(&good_a, &b, &good_c), Err(ImpactError::NonFinite));

        let mut b = good_b;
        b.angular_velocity[0] = bad;
        assert_eq!(resolve(&good_a, &b, &good_c), Err(ImpactError::NonFinite));

        let mut c = good_c;
        c.normal[0] = bad;
        assert_eq!(resolve(&good_a, &good_b, &c), Err(ImpactError::NonFinite));

        let mut c = good_c;
        c.point_offset_b[2] = bad;
        assert_eq!(resolve(&good_a, &good_b, &c), Err(ImpactError::NonFinite));

        let mut c = good_c;
        c.restitution = bad;
        assert_eq!(resolve(&good_a, &good_b, &c), Err(ImpactError::NonFinite));

        let mut c = good_c;
        c.friction = bad;
        assert_eq!(resolve(&good_a, &good_b, &c), Err(ImpactError::NonFinite));

        assert_eq!(
            effective_mass_along(&good_a, &good_b, &good_c, [bad, 0.0, 0.0]),
            Err(ImpactError::NonFinite)
        );
    }
}

#[test]
fn overflowing_solve_fails_closed() {
    let a = point_mass(1.0, [1e308, 0.0, 0.0]);
    let b = point_mass(1.0, [-1e308, 0.0, 0.0]);
    assert_eq!(
        resolve(&a, &b, &centered([1.0, 0.0, 0.0], 1.0, 0.0)),
        Err(ImpactError::NonFinite)
    );
}

#[test]
fn indefinite_inertia_fails_closed() {
    let mut a = point_mass(1.0, [1.0, 0.0, 0.0]);
    a.inv_inertia = diag([-10.0; 3]);
    let c = Contact {
        point_offset_a: [0.0, 1.0, 0.0],
        point_offset_b: ZERO3,
        normal: [1.0, 0.0, 0.0],
        restitution: 0.5,
        friction: 0.0,
    };
    assert_eq!(resolve(&a, &wall(), &c), Err(ImpactError::NonFinite));
}

// HR-G2604 blocker 1: an indefinite tangential effective mass must fail closed rather than
// silently dropping friction.
#[test]
fn indefinite_tangential_mass_fails_closed() {
    let a = Body {
        inv_mass: 1.0,
        inv_inertia: [[-10.0, 0.0, 0.0], ZERO3, ZERO3],
        velocity: [0.0, 1.0, -1.0],
        angular_velocity: ZERO3,
    };
    let c = Contact {
        point_offset_a: [0.0, 0.0, 1.0],
        point_offset_b: ZERO3,
        normal: [0.0, 0.0, -1.0],
        restitution: 0.0,
        friction: 0.5,
    };
    // The normal direction alone is well posed.
    assert_close(
        effective_mass_along(&a, &wall(), &c, c.normal).unwrap(),
        1.0,
        EPS,
        "knn",
    );
    assert_eq!(resolve(&a, &wall(), &c), Err(ImpactError::NonFinite));
}

// HR-G2604 blocker 2: a finite slip whose squared length overflows still gets Coulomb friction.
#[test]
fn huge_finite_slip_still_applies_coulomb_cap() {
    let a = point_mass(1.0, [1e155, 1.0, 0.0]);
    let r = resolve(&a, &wall(), &centered([0.0, 1.0, 0.0], 0.0, 0.5)).unwrap();
    assert_close(r.normal_impulse, 1.0, EPS, "j");
    assert_vec_close(r.tangent_impulse, [0.5, 0.0, 0.0], EPS, "tangent impulse");
    assert_vec_close(r.delta_v_a, [-0.5, -1.0, 0.0], EPS, "delta_v_a");
}

// HR-G2604 blocker 2: a post-normal slip that overflows to non-finite must fail closed rather
// than silently dropping friction. Velocities and deltas are all finite; only the post-impulse
// contact-point velocity of A (1e308 linear + 1e308 from the new spin) overflows.
#[test]
fn non_finite_post_normal_slip_fails_closed() {
    let a = Body {
        inv_mass: 1.0,
        inv_inertia: [ZERO3, [1e308, 0.0, 0.0], ZERO3],
        velocity: [1e308, 1.0, 0.0],
        angular_velocity: ZERO3,
    };
    let c = Contact {
        point_offset_a: [0.0, 0.0, 1.0],
        point_offset_b: ZERO3,
        normal: [0.0, 1.0, 0.0],
        restitution: 0.0,
        friction: 0.5,
    };
    assert_eq!(resolve(&a, &wall(), &c), Err(ImpactError::NonFinite));
    let frictionless = Contact { friction: 0.0, ..c };
    assert_eq!(
        resolve(&a, &wall(), &frictionless),
        Err(ImpactError::NonFinite)
    );
}

// HR-G2604 blocker 3: `effective_mass_along` rejects a non-positive value.
#[test]
fn effective_mass_along_rejects_non_positive() {
    let mut a = point_mass(1.0, ZERO3);
    a.inv_inertia = diag([-10.0; 3]);
    let c = Contact {
        point_offset_a: [0.0, 1.0, 0.0],
        point_offset_b: ZERO3,
        normal: [1.0, 0.0, 0.0],
        restitution: 0.0,
        friction: 0.0,
    };
    assert_eq!(
        effective_mass_along(&a, &wall(), &c, [1.0, 0.0, 0.0]),
        Err(ImpactError::NonFinite)
    );
    // An exact cancellation to zero is degenerate too: 1 / m + (-1) = 0.
    a.inv_inertia = diag([-1.0; 3]);
    assert_eq!(
        effective_mass_along(&a, &wall(), &c, [1.0, 0.0, 0.0]),
        Err(ImpactError::NonFinite)
    );
}

// HR-G2604-R2 blocker: subnormal normals must be rejected. Scaling by `1.0 / max` overflowed to
// infinity for subnormal components, turning zero components into `NaN` and letting the unit
// check pass.
#[test]
fn subnormal_normal_is_rejected() {
    let a = point_mass(1.0, [1.0, 0.0, 0.0]);
    for normal in [
        [1e-320, 0.0, 0.0],
        [5e-309, 0.0, 0.0],
        [0.0, -1e-320, 0.0],
        [1e-320, 1e-320, 1e-320],
        [f64::MIN_POSITIVE / 2.0, 0.0, 0.0],
    ] {
        let c = centered(normal, 0.0, 0.0);
        assert_eq!(
            resolve(&a, &wall(), &c),
            Err(ImpactError::NonUnitNormal),
            "resolve with normal {normal:?}"
        );
        assert_eq!(
            effective_mass_along(&point_mass(1.0, ZERO3), &wall(), &c, normal),
            Err(ImpactError::NonUnitNormal),
            "effective_mass_along with direction {normal:?}"
        );
    }
}

// HR-G2604-R2 blocker: a `NaN` direction component is rejected (as non-finite input, ahead of
// the unit check; the unit check itself also fails closed on `NaN`, see the module unit tests).
#[test]
fn nan_direction_component_is_rejected() {
    let c = centered([1.0, 0.0, 0.0], 0.0, 0.0);
    assert_eq!(
        effective_mass_along(&point_mass(1.0, ZERO3), &wall(), &c, [f64::NAN, 1.0, 0.0]),
        Err(ImpactError::NonFinite)
    );
}

// HR-G2604-R2 blocker: a subnormal (nonzero) slip still gets a finite direction and length, so
// friction resolves it instead of failing with `NonFinite`.
#[test]
fn subnormal_slip_sticks() {
    for slip in [1e-320, 5e-309] {
        let a = point_mass(1.0, [slip, 1.0, 0.0]);
        let r = resolve(&a, &wall(), &centered([0.0, 1.0, 0.0], 0.0, 0.5)).unwrap();
        assert_close(r.normal_impulse, 1.0, EPS, "j");
        // Under the cap, so friction exactly cancels the subnormal slip.
        assert_eq!(
            r.tangent_impulse,
            [slip, 0.0, 0.0],
            "tangent impulse for {slip:e}"
        );
        assert_eq!(r.delta_v_a, [-slip, -1.0, 0.0], "delta_v_a for {slip:e}");
    }
    // Subnormal in every tangential component (normal along z).
    let s = 1e-320;
    let a = point_mass(1.0, [s, s, 1.0]);
    let r = resolve(&a, &wall(), &centered([0.0, 0.0, 1.0], 0.0, 0.5)).unwrap();
    assert!(r.tangent_impulse[0] > 0.0 && r.tangent_impulse[1] > 0.0);
    assert_vec_close(r.delta_v_a, [0.0, 0.0, -1.0], EPS, "delta_v_a");
}

#[test]
fn non_unit_normal_is_rejected() {
    let a = point_mass(1.0, [1.0, 0.0, 0.0]);
    for n in [[2.0, 0.0, 0.0], [0.0, 0.0, 0.0], [1.0 + 1e-6, 0.0, 0.0]] {
        assert_eq!(
            resolve(&a, &wall(), &centered(n, 0.5, 0.0)),
            Err(ImpactError::NonUnitNormal)
        );
    }
    // Within tolerance is accepted.
    assert!(resolve(&a, &wall(), &centered([1.0 + 1e-12, 0.0, 0.0], 0.5, 0.0)).is_ok());
    assert_eq!(
        effective_mass_along(
            &a,
            &wall(),
            &centered([1.0, 0.0, 0.0], 0.5, 0.0),
            [0.5, 0.0, 0.0]
        ),
        Err(ImpactError::NonUnitNormal)
    );
}

#[test]
fn errors_have_display_messages() {
    for e in [
        ImpactError::NonFinite,
        ImpactError::NonUnitNormal,
        ImpactError::RestitutionOutOfRange,
        ImpactError::NegativeFriction,
        ImpactError::NegativeInverseMass,
        ImpactError::BothStatic,
    ] {
        assert!(!e.to_string().is_empty());
    }
}

// ---------- kinematics and effective mass ----------

#[test]
fn effective_mass_of_point_mass_equals_inverse_mass() {
    let m = 4.0;
    let a = point_mass(m, ZERO3);
    let c = centered([1.0, 0.0, 0.0], 0.5, 0.0);
    for dir in [[1.0, 0.0, 0.0], normalize([1.0, -2.0, 3.0])] {
        let k = effective_mass_along(&a, &wall(), &c, dir).unwrap();
        assert_close(k, 1.0 / m, EPS, "1/m");
    }
    let k2 = effective_mass_along(&a, &point_mass(2.0, ZERO3), &c, [0.0, 1.0, 0.0]).unwrap();
    assert_close(k2, 1.0 / 4.0 + 1.0 / 2.0, EPS, "1/ma + 1/mb");
}

#[test]
fn effective_mass_includes_rotational_term() {
    let (m, rad) = (2.0, 0.5);
    let a = sphere(m, rad, ZERO3, ZERO3);
    let c = Contact {
        point_offset_a: [0.0, rad, 0.0],
        point_offset_b: ZERO3,
        normal: [0.0, 1.0, 0.0],
        restitution: 0.0,
        friction: 0.0,
    };
    let inertia = 0.4 * m * rad * rad;
    // Along the offset there is no lever arm; perpendicular to it the full r^2/I term applies.
    let along = effective_mass_along(&a, &wall(), &c, [0.0, 1.0, 0.0]).unwrap();
    let across = effective_mass_along(&a, &wall(), &c, [1.0, 0.0, 0.0]).unwrap();
    assert_close(along, 1.0 / m, EPS, "along");
    assert_close(across, 1.0 / m + rad * rad / inertia, EPS, "across");
}

#[test]
fn relative_velocity_includes_angular_terms() {
    let a = Body {
        inv_mass: 1.0,
        inv_inertia: ZERO33,
        velocity: [1.0, 0.0, 0.0],
        angular_velocity: [0.0, 0.0, 2.0],
    };
    let b = Body {
        inv_mass: 1.0,
        inv_inertia: ZERO33,
        velocity: [0.0, 1.0, 0.0],
        angular_velocity: [1.0, 0.0, 0.0],
    };
    let c = Contact {
        point_offset_a: [1.0, 0.0, 0.0],
        point_offset_b: [0.0, 0.0, 1.0],
        normal: [1.0, 0.0, 0.0],
        restitution: 0.0,
        friction: 0.0,
    };
    // A point: (1,0,0) + (0,0,2)x(1,0,0) = (1,2,0). B point: (0,1,0) + (1,0,0)x(0,0,1) = (0,0,0).
    assert_vec_close(
        relative_velocity(&a, &b, &c),
        [-1.0, -2.0, 0.0],
        EPS,
        "v_rel",
    );
}

#[test]
fn normal_impulse_matches_closed_form() {
    let mut rng = Rng(0x5EED_0006);
    for _ in 0..30 {
        let (a, _, b, _, c) = random_approaching_case(&mut rng);
        let vn = dot(relative_velocity(&a, &b, &c), c.normal);
        let k = effective_mass_along(&a, &b, &c, c.normal).unwrap();
        let r = resolve(&a, &b, &c).unwrap();
        assert_close(
            r.normal_impulse,
            -(1.0 + c.restitution) * vn / k,
            1e-12,
            "j",
        );
    }
}
