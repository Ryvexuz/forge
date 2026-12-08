use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::{Add, Div, Mul, Neg, Sub};

use super::SectionedFixture;

pub fn within_tolerance(actual: f64, reference: f64, atol: f64, rtol: f64) -> bool {
    if !actual.is_finite() || !reference.is_finite() {
        return false;
    }
    (actual - reference).abs() <= atol + rtol * reference.abs()
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rational {
    pub num: i128,
    pub den: i128,
}

impl Rational {
    pub const ZERO: Self = Self { num: 0, den: 1 };
    pub const ONE: Self = Self { num: 1, den: 1 };

    pub fn new(num: i128, den: i128) -> Self {
        assert!(den != 0, "rational denominator cannot be zero");
        if num == 0 {
            return Self::ZERO;
        }
        let sign = if (num < 0) ^ (den < 0) { -1i128 } else { 1i128 };
        let an = num.unsigned_abs();
        let ad = den.unsigned_abs();
        let g = gcd_u128(an, ad);
        let rn = i128::try_from(an / g).expect("rational numerator overflow");
        let rd = i128::try_from(ad / g).expect("rational denominator overflow");
        Self {
            num: sign * rn,
            den: rd,
        }
    }

    pub fn from_int(v: i128) -> Self {
        Self { num: v, den: 1 }
    }

    #[allow(dead_code)]
    pub fn abs(self) -> Self {
        Self {
            num: self.num.abs(),
            den: self.den,
        }
    }

    pub fn to_f64(self) -> f64 {
        (self.num as f64) / (self.den as f64)
    }

    pub fn from_decimal_str(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("empty decimal string".to_string());
        }
        let (sign, rest) = if let Some(r) = trimmed.strip_prefix('-') {
            (-1i128, r)
        } else if let Some(r) = trimmed.strip_prefix('+') {
            (1i128, r)
        } else {
            (1i128, trimmed)
        };

        let (mantissa, exp) = if let Some((m, e)) = rest.split_once(['e', 'E']) {
            let ev: i32 = e.parse().map_err(|_| format!("bad exponent in '{s}'"))?;
            (m, ev)
        } else {
            (rest, 0)
        };

        let (int_part, frac_part) = if let Some((a, b)) = mantissa.split_once('.') {
            (a, b)
        } else {
            (mantissa, "")
        };

        let mut digits = String::with_capacity(int_part.len() + frac_part.len());
        digits.push_str(int_part);
        digits.push_str(frac_part);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid decimal digits in '{s}'"));
        }

        let num_abs: i128 = digits
            .parse()
            .map_err(|_| format!("decimal mantissa overflow in '{s}'"))?;
        let pow10 = exp - (frac_part.len() as i32);

        if pow10 >= 0 {
            let mult = 10i128
                .checked_pow(pow10 as u32)
                .ok_or_else(|| format!("10^{pow10} overflow in '{s}'"))?;
            let n = num_abs
                .checked_mul(mult)
                .ok_or_else(|| format!("numerator overflow in '{s}'"))?;
            Ok(Self::new(sign * n, 1))
        } else {
            let den = 10i128
                .checked_pow((-pow10) as u32)
                .ok_or_else(|| format!("10^{} overflow in '{s}'", -pow10))?;
            Ok(Self::new(sign * num_abs, den))
        }
    }
}

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        let lhs = self.num.checked_mul(other.den);
        let rhs = other.num.checked_mul(self.den);
        match (lhs, rhs) {
            (Some(l), Some(r)) => l.cmp(&r),
            _ => self
                .to_f64()
                .partial_cmp(&other.to_f64())
                .unwrap_or(Ordering::Equal),
        }
    }
}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Add for Rational {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        let g = gcd_u128(self.den.unsigned_abs(), rhs.den.unsigned_abs()) as i128;
        let a = self.num * (rhs.den / g);
        let b = rhs.num * (self.den / g);
        let d = (self.den / g) * rhs.den;
        Self::new(a + b, d)
    }
}

impl Sub for Rational {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        self + (-rhs)
    }
}

impl Mul for Rational {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        let g1 = gcd_u128(self.num.unsigned_abs(), rhs.den.unsigned_abs()) as i128;
        let g2 = gcd_u128(rhs.num.unsigned_abs(), self.den.unsigned_abs()) as i128;
        Self::new((self.num / g1) * (rhs.num / g2), (self.den / g2) * (rhs.den / g1))
    }
}

impl Div for Rational {
    type Output = Self;
    fn div(self, rhs: Self) -> Self {
        assert!(rhs.num != 0, "rational division by zero");
        self * Self::new(rhs.den, rhs.num)
    }
}

impl Neg for Rational {
    type Output = Self;
    fn neg(self) -> Self {
        Self {
            num: -self.num,
            den: self.den,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RVec3 {
    pub x: Rational,
    pub y: Rational,
    pub z: Rational,
}

impl RVec3 {
    pub fn new(x: Rational, y: Rational, z: Rational) -> Self {
        Self { x, y, z }
    }

    pub fn from_csv(s: &str) -> Result<Self, String> {
        let parts: Vec<&str> = s.split(',').collect();
        if parts.len() != 3 {
            return Err(format!("expected 3 rational components in '{s}'"));
        }
        Ok(Self::new(
            Rational::from_decimal_str(parts[0])?,
            Rational::from_decimal_str(parts[1])?,
            Rational::from_decimal_str(parts[2])?,
        ))
    }

    pub fn dot(self, rhs: Self) -> Rational {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    pub fn cross(self, rhs: Self) -> Self {
        Self::new(
            self.y * rhs.z - self.z * rhs.y,
            self.z * rhs.x - self.x * rhs.z,
            self.x * rhs.y - self.y * rhs.x,
        )
    }

    pub fn norm_sq(self) -> Rational {
        self.dot(self)
    }

    pub fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }

    pub fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }

    pub fn scale(self, s: Rational) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RQuat {
    pub w: Rational,
    pub x: Rational,
    pub y: Rational,
    pub z: Rational,
}

impl RQuat {
    pub fn from_csv(s: &str) -> Result<Self, String> {
        let parts: Vec<&str> = s.split(',').collect();
        if parts.len() != 4 {
            return Err(format!("expected 4 rational quaternion components in '{s}'"));
        }
        let q = Self {
            w: Rational::from_decimal_str(parts[0])?,
            x: Rational::from_decimal_str(parts[1])?,
            y: Rational::from_decimal_str(parts[2])?,
            z: Rational::from_decimal_str(parts[3])?,
        };
        let n2 = q.w * q.w + q.x * q.x + q.y * q.y + q.z * q.z;
        if n2 != Rational::ONE {
            return Err(format!(
                "rational quaternion norm^2 must be 1, got {}/{}",
                n2.num, n2.den
            ));
        }
        Ok(q)
    }

    pub fn axes(self) -> [RVec3; 3] {
        let two = Rational::from_int(2);
        let one = Rational::ONE;
        let xx = self.x * self.x;
        let yy = self.y * self.y;
        let zz = self.z * self.z;
        let xy = self.x * self.y;
        let xz = self.x * self.z;
        let yz = self.y * self.z;
        let wx = self.w * self.x;
        let wy = self.w * self.y;
        let wz = self.w * self.z;

        [
            RVec3::new(one - two * (yy + zz), two * (xy + wz), two * (xz - wy)),
            RVec3::new(two * (xy - wz), one - two * (xx + zz), two * (yz + wx)),
            RVec3::new(two * (xz + wy), two * (yz - wx), one - two * (xx + yy)),
        ]
    }

    pub fn rotate(self, v: RVec3) -> RVec3 {
        let [c0, c1, c2] = self.axes();
        c0.scale(v.x).add(c1.scale(v.y)).add(c2.scale(v.z))
    }
}

#[derive(Debug, Clone)]
enum RationalShape {
    Box(RVec3),
    Tetra(Box<[RVec3; 4]>),
}

impl RationalShape {
    fn parse(spec: &str) -> Result<Self, String> {
        if let Some(rest) = spec.strip_prefix("box:") {
            Ok(Self::Box(RVec3::from_csv(rest)?))
        } else if let Some(rest) = spec.strip_prefix("tetra:") {
            let pts: Vec<&str> = rest.split(';').collect();
            if pts.len() != 4 {
                return Err(format!("tetra must have 4 vertices in '{spec}'"));
            }
            Ok(Self::Tetra(Box::new([
                RVec3::from_csv(pts[0])?,
                RVec3::from_csv(pts[1])?,
                RVec3::from_csv(pts[2])?,
                RVec3::from_csv(pts[3])?,
            ])))
        } else {
            Err(format!("unknown shape spec '{spec}'"))
        }
    }

    fn world_vertices(&self, pos: RVec3, q: RQuat) -> Vec<RVec3> {
        match self {
            Self::Box(h) => {
                let mut verts = Vec::with_capacity(8);
                for sx in [-1, 1] {
                    for sy in [-1, 1] {
                        for sz in [-1, 1] {
                            let local = RVec3::new(
                                h.x * Rational::from_int(sx),
                                h.y * Rational::from_int(sy),
                                h.z * Rational::from_int(sz),
                            );
                            verts.push(pos.add(q.rotate(local)));
                        }
                    }
                }
                verts
            }
            Self::Tetra(vs) => vs.iter().map(|&v| pos.add(q.rotate(v))).collect(),
        }
    }

    fn candidate_face_normals(&self, q: RQuat) -> Vec<RVec3> {
        match self {
            Self::Box(_) => q.axes().to_vec(),
            Self::Tetra(vs) => {
                let w = [
                    q.rotate(vs[0]),
                    q.rotate(vs[1]),
                    q.rotate(vs[2]),
                    q.rotate(vs[3]),
                ];
                let triples = [(0, 1, 2), (0, 1, 3), (0, 2, 3), (1, 2, 3)];
                let mut normals = Vec::new();
                for (i, j, k) in triples {
                    let n = w[j].sub(w[i]).cross(w[k].sub(w[i]));
                    if n.norm_sq() != Rational::ZERO {
                        normals.push(n);
                    }
                }
                normals
            }
        }
    }

    fn is_degenerate_coplanar(&self) -> bool {
        match self {
            Self::Box(h) => {
                h.x <= Rational::ZERO || h.y <= Rational::ZERO || h.z <= Rational::ZERO
            }
            Self::Tetra(vs) => {
                let vol6 = vs[1]
                    .sub(vs[0])
                    .dot(vs[2].sub(vs[0]).cross(vs[3].sub(vs[0])));
                vol6 == Rational::ZERO
            }
        }
    }
}

fn project_interval(verts: &[RVec3], axis: RVec3) -> (Rational, Rational) {
    let mut min_p = verts[0].dot(axis);
    let mut max_p = min_p;
    for &v in &verts[1..] {
        let p = v.dot(axis);
        if p < min_p {
            min_p = p;
        }
        if p > max_p {
            max_p = p;
        }
    }
    (min_p, max_p)
}

pub fn verify_convex_ref_rationally(
    fixture: &SectionedFixture,
    atol: f64,
    rtol: f64,
) -> Result<usize, String> {
    let mut verified = 0usize;

    for (sec_name, map) in &fixture.sections {
        if !sec_name.starts_with("case:") {
            continue;
        }
        let get = |k: &str| -> Result<&str, String> {
            map.get(k)
                .map(String::as_str)
                .ok_or_else(|| format!("{sec_name}: missing '{k}'"))
        };

        let shape_a = RationalShape::parse(get("shape_a")?)?;
        let pos_a = RVec3::from_csv(get("pos_a")?)?;
        let quat_a = RQuat::from_csv(get("quat_a")?)?;
        let shape_b = RationalShape::parse(get("shape_b")?)?;
        let pos_b = RVec3::from_csv(get("pos_b")?)?;
        let quat_b = RQuat::from_csv(get("quat_b")?)?;

        let class = get("expected_class")?;
        if class == "degenerate_epa" {
            if !shape_a.is_degenerate_coplanar() && !shape_b.is_degenerate_coplanar() {
                return Err(format!(
                    "{sec_name}: marked degenerate_epa but both shapes have nonzero volume"
                ));
            }
            verified += 1;
            continue;
        }

        let verts_a = shape_a.world_vertices(pos_a, quat_a);
        let verts_b = shape_b.world_vertices(pos_b, quat_b);

        if class == "separated" || class == "touching" {
            let expected_dist = Rational::from_decimal_str(get("expected_distance")?)?;
            let expected_n = RVec3::from_csv(get("expected_normal")?)?;
            if expected_n.norm_sq() != Rational::ONE {
                return Err(format!(
                    "{sec_name}: expected_normal is not unit rational length"
                ));
            }
            let (min_a, max_a) = project_interval(&verts_a, expected_n);
            let (min_b, max_b) = project_interval(&verts_b, expected_n);
            let gap = if min_b >= max_a {
                min_b - max_a
            } else if min_a >= max_b {
                min_a - max_b
            } else {
                Rational::ZERO
            };
            if !within_tolerance(gap.to_f64(), expected_dist.to_f64(), atol, rtol) {
                return Err(format!(
                    "{sec_name}: rational gap {} != expected_distance {}",
                    gap.to_f64(),
                    expected_dist.to_f64()
                ));
            }
            verified += 1;
        } else if class == "overlapping" {
            let expected_depth = Rational::from_decimal_str(get("expected_depth")?)?;
            let symmetric = get("symmetric")? == "true";
            let normals_str = get("expected_normal")?;
            let mut expected_normals = Vec::new();
            for n_part in normals_str.split(';') {
                let n = RVec3::from_csv(n_part)?;
                if n.norm_sq() != Rational::ONE {
                    return Err(format!("{sec_name}: non-unit expected normal '{n_part}'"));
                }
                expected_normals.push(n);
            }

            // Check overlap along every expected normal equals expected_depth exactly
            for &n in &expected_normals {
                let (min_a, max_a) = project_interval(&verts_a, n);
                let (min_b, max_b) = project_interval(&verts_b, n);
                let overlap = max_a.min(max_b) - min_a.max(min_b);
                if overlap != expected_depth {
                    return Err(format!(
                        "{sec_name}: overlap {}/{} along expected normal != depth {}/{}",
                        overlap.num, overlap.den, expected_depth.num, expected_depth.den
                    ));
                }
            }

            // Check all rational-unit face axes of A and B do not have a smaller overlap
            let mut axes = shape_a.candidate_face_normals(quat_a);
            axes.extend(shape_b.candidate_face_normals(quat_b));
            for ax in axes {
                let n2 = ax.norm_sq();
                if n2 == Rational::ONE {
                    let (min_a, max_a) = project_interval(&verts_a, ax);
                    let (min_b, max_b) = project_interval(&verts_b, ax);
                    let ov = max_a.min(max_b) - min_a.max(min_b);
                    if ov < expected_depth {
                        return Err(format!(
                            "{sec_name}: found strictly smaller SAT overlap {}/{} < expected {}/{}",
                            ov.num, ov.den, expected_depth.num, expected_depth.den
                        ));
                    }
                } else {
                    let (min_a, max_a) = project_interval(&verts_a, ax);
                    let (min_b, max_b) = project_interval(&verts_b, ax);
                    let ov_f = (max_a.min(max_b) - min_a.max(min_b)).to_f64() / n2.to_f64().sqrt();
                    if ov_f + 1e-12 < expected_depth.to_f64() {
                        return Err(format!(
                            "{sec_name}: found smaller non-unit-axis SAT overlap {ov_f} < {}",
                            expected_depth.to_f64()
                        ));
                    }
                }
            }
            if symmetric && expected_normals.len() < 2 {
                return Err(format!(
                    "{sec_name}: symmetric case must list all valid normals"
                ));
            }
            verified += 1;
        } else {
            return Err(format!("{sec_name}: unknown expected_class '{class}'"));
        }
    }

    Ok(verified)
}

/// Closed-form semi-implicit Euler 1D free fall:
/// `v_k = v0 + k * g * dt`, `y_k = y0 + k * v0 * dt + 0.5 * g * dt^2 * k * (k + 1)`.
pub fn analytic_semi_implicit_free_fall(
    y0: f64,
    v0: f64,
    g: f64,
    dt: f64,
    steps: u64,
) -> (f64, f64) {
    let k = steps as f64;
    let v_k = v0 + k * g * dt;
    let y_k = y0 + k * v0 * dt + 0.5 * g * dt * dt * k * (k + 1.0);
    (y_k, v_k)
}

/// Closed-form 1D elastic/inelastic collision between dynamic bodies A and B.
pub fn analytic_1d_elastic_collision(
    m_a: f64,
    v_a: f64,
    m_b: f64,
    v_b: f64,
    restitution: f64,
) -> (f64, f64) {
    let inv_sum = 1.0 / (m_a + m_b);
    let v_a_post = ((m_a - restitution * m_b) * v_a + (1.0 + restitution) * m_b * v_b) * inv_sum;
    let v_b_post = ((m_b - restitution * m_a) * v_b + (1.0 + restitution) * m_a * v_a) * inv_sum;
    (v_a_post, v_b_post)
}

/// Closed-form 1D impact against a stationary rigid plane (`inv_mass = 0`).
pub fn analytic_plane_bounce(mass: f64, v_in: f64, restitution: f64) -> (f64, f64) {
    let v_out = -restitution * v_in;
    let normal_impulse = mass * (v_out - v_in);
    (v_out, normal_impulse)
}

/// Closed-form Coulomb sliding velocity on a horizontal plane under gravity `g < 0`.
pub fn analytic_coulomb_slide(vx0: f64, mu: f64, g_y: f64, elapsed_s: f64) -> (f64, f64) {
    let decel = -mu * (-g_y);
    let vx = (vx0 + decel * elapsed_s).max(0.0);
    (decel, vx)
}

pub fn verify_dynamics_ref_analytically(
    fixture: &SectionedFixture,
    atol: f64,
    rtol: f64,
) -> Result<usize, String> {
    let mut verified = 0usize;
    let parse_f = |m: &BTreeMap<String, String>, k: &str| -> Result<f64, String> {
        m.get(k)
            .ok_or_else(|| format!("missing '{k}'"))?
            .parse::<f64>()
            .map_err(|_| format!("invalid f64 for '{k}'"))
    };
    let parse_v3 = |m: &BTreeMap<String, String>, k: &str| -> Result<[f64; 3], String> {
        let s = m.get(k).ok_or_else(|| format!("missing '{k}'"))?;
        let p: Vec<&str> = s.split(',').collect();
        if p.len() != 3 {
            return Err(format!("expected 3 floats for '{k}'"));
        }
        Ok([
            p[0].parse::<f64>().map_err(|_| format!("bad f64 in '{k}'"))?,
            p[1].parse::<f64>().map_err(|_| format!("bad f64 in '{k}'"))?,
            p[2].parse::<f64>().map_err(|_| format!("bad f64 in '{k}'"))?,
        ])
    };

    for (name, map) in &fixture.sections {
        if !name.starts_with("case:") {
            continue;
        }
        let kind = map
            .get("kind")
            .map(String::as_str)
            .ok_or_else(|| format!("{name}: missing kind"))?;
        match kind {
            "free_fall" => {
                let pos0 = parse_v3(map, "pos0")?;
                let vel0 = parse_v3(map, "vel0")?;
                let g = parse_v3(map, "gravity")?;
                let dt = parse_f(map, "dt")?;
                let steps = map
                    .get("steps")
                    .ok_or("missing steps")?
                    .parse::<u64>()
                    .map_err(|_| "bad steps")?;
                let exp_vy = parse_f(map, "expected_vel_y")?;
                let exp_py = parse_f(map, "expected_pos_y")?;
                let (py, vy) = analytic_semi_implicit_free_fall(pos0[1], vel0[1], g[1], dt, steps);
                if !within_tolerance(py, exp_py, atol, rtol)
                    || !within_tolerance(vy, exp_vy, atol, rtol)
                {
                    return Err(format!("{name}: analytic free_fall mismatch"));
                }
            }
            "zero_g_elastic_collision" => {
                let ma = parse_f(map, "mass_a")?;
                let mb = parse_f(map, "mass_b")?;
                let va = parse_v3(map, "vel_a")?[0];
                let vb = parse_v3(map, "vel_b")?[0];
                let e = parse_f(map, "restitution")?;
                let exp_p = parse_f(map, "expected_momentum_x")?;
                let exp_va = parse_f(map, "expected_post_vel_a_x")?;
                let exp_vb = parse_f(map, "expected_post_vel_b_x")?;
                let (vap, vbp) = analytic_1d_elastic_collision(ma, va, mb, vb, e);
                let p_tot = ma * vap + mb * vbp;
                if !within_tolerance(p_tot, exp_p, atol, rtol)
                    || !within_tolerance(vap, exp_va, atol, rtol)
                    || !within_tolerance(vbp, exp_vb, atol, rtol)
                {
                    return Err(format!("{name}: analytic collision mismatch"));
                }
            }
            "plane_bounce" => {
                let m = parse_f(map, "mass")?;
                let vy = parse_v3(map, "vel0")?[1];
                let e = parse_f(map, "restitution")?;
                let exp_vy = parse_f(map, "expected_post_vel_y")?;
                let exp_imp = parse_f(map, "expected_normal_impulse")?;
                let (vout, imp) = analytic_plane_bounce(m, vy, e);
                if !within_tolerance(vout, exp_vy, atol, rtol)
                    || !within_tolerance(imp, exp_imp, atol, rtol)
                {
                    return Err(format!("{name}: analytic bounce mismatch"));
                }
            }
            "plane_friction_slide" => {
                let vx0 = parse_v3(map, "vel0")?[0];
                let mu = parse_f(map, "friction")?;
                let gy = parse_v3(map, "gravity")?[1];
                let dt = parse_f(map, "dt")?;
                let steps = map
                    .get("steps")
                    .ok_or("missing steps")?
                    .parse::<u64>()
                    .map_err(|_| "bad steps")?;
                let exp_decel = parse_f(map, "expected_decel_x")?;
                let exp_vx = parse_f(map, "expected_vel_x_after_60")?;
                let (decel, vx) = analytic_coulomb_slide(vx0, mu, gy, (steps as f64) * dt);
                if !within_tolerance(decel, exp_decel, atol, rtol)
                    || !within_tolerance(vx, exp_vx, atol, rtol)
                {
                    return Err(format!("{name}: analytic friction mismatch"));
                }
            }
            "static_distance" | "hinge_driven" => {}
            other => return Err(format!("{name}: unknown dynamics kind '{other}'")),
        }
        verified += 1;
    }

    Ok(verified)
}
