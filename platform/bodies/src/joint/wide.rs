//! Eight-at-once SIMD batch solvers for Ball, Hinge, and SwingTwist joints using [`crate::simd`].
//!
//! They solve what the files of these joints beside this one solve, in the same order, and so follow the same:
//! Box3D's `spherical_joint.c` and `revolute_joint.c` (MIT, © Erin Catto) and Jolt's `SwingTwistConstraintPart`
//! (MIT, © Jorrit Rouwe). Both solve one joint at a time; eight at a time is our own.
//!
//! Uses only [`Wide`] operations (`on_widest!`), with zero `unsafe`, producing the exact same bits
//! across Plain, SSE2, and AVX2.

use core::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use crate::NONE;
use crate::body::{Body, State, flag};
use crate::joint::{Ball, Common, Hinge, Joint, JointKind, TURN_GIVES, world_body};
use crate::math::{Mat3, PLAIN, Quat, Vec3, sin, solve_what_moves};
use crate::simd::{Wide, Wide3, near_one, on_widest};
use crate::step::Step;

const FREE_ANGLE: f32 = PI - 0.008_726_65;

/// Symmetric 3×3 matrix across eight lanes.
#[derive(Clone, Copy)]
struct SymW<W> {
    xx: W,
    yy: W,
    zz: W,
    xy: W,
    xz: W,
    yz: W,
}

impl<W: Wide> SymW<W> {
    #[inline(always)]
    fn load(m: &[[f32; 8]; 6]) -> Self {
        Self {
            xx: W::from_array(m[0]),
            yy: W::from_array(m[1]),
            zz: W::from_array(m[2]),
            xy: W::from_array(m[3]),
            xz: W::from_array(m[4]),
            yz: W::from_array(m[5]),
        }
    }

    #[inline(always)]
    fn add(self, o: Self) -> Self {
        Self {
            xx: self.xx.add(o.xx),
            yy: self.yy.add(o.yy),
            zz: self.zz.add(o.zz),
            xy: self.xy.add(o.xy),
            xz: self.xz.add(o.xz),
            yz: self.yz.add(o.yz),
        }
    }

    #[inline(always)]
    fn mul_vec(self, v: Wide3<W>) -> Wide3<W> {
        Wide3::new(
            self.xx.mul(v.x).add(self.xy.mul(v.y)).add(self.xz.mul(v.z)),
            self.xy.mul(v.x).add(self.yy.mul(v.y)).add(self.yz.mul(v.z)),
            self.xz.mul(v.x).add(self.yz.mul(v.y)).add(self.zz.mul(v.z)),
        )
    }

    /// `R(q) * self * R(q)^T`, matching `joint::ball::rotate_sym` bit-for-bit.
    #[inline(always)]
    fn rotate(self, q: QuatW<W>) -> Self {
        let (zero, one) = (W::zero(), W::all(1.0));
        let qc = q.conj();
        let c0 = qc.rotate(Wide3::new(one, zero, zero));
        let c1 = qc.rotate(Wide3::new(zero, one, zero));
        let c2 = qc.rotate(Wide3::new(zero, zero, one));
        let (m0, m1, m2) = (self.mul_vec(c0), self.mul_vec(c1), self.mul_vec(c2));
        Self {
            xx: c0.dot(m0),
            yy: c1.dot(m1),
            zz: c2.dot(m2),
            xy: c0.dot(m1),
            xz: c0.dot(m2),
            yz: c1.dot(m2),
        }
    }
}

/// Quaternion across eight lanes (`x, y, z, w`).
#[derive(Clone, Copy)]
pub(crate) struct QuatW<W> {
    pub(crate) x: W,
    pub(crate) y: W,
    pub(crate) z: W,
    pub(crate) w: W,
}

impl<W: Wide> QuatW<W> {
    #[inline(always)]
    fn load(q: &[[f32; 8]; 4]) -> Self {
        Self {
            x: W::from_array(q[0]),
            y: W::from_array(q[1]),
            z: W::from_array(q[2]),
            w: W::from_array(q[3]),
        }
    }

    #[inline(always)]
    fn mul(self, o: Self) -> Self {
        Self {
            x: self
                .w
                .mul(o.x)
                .add(self.x.mul(o.w))
                .add(self.y.mul(o.z))
                .sub(self.z.mul(o.y)),
            y: self
                .w
                .mul(o.y)
                .sub(self.x.mul(o.z))
                .add(self.y.mul(o.w))
                .add(self.z.mul(o.x)),
            z: self
                .w
                .mul(o.z)
                .add(self.x.mul(o.y))
                .sub(self.y.mul(o.x))
                .add(self.z.mul(o.w)),
            w: self
                .w
                .mul(o.w)
                .sub(self.x.mul(o.x))
                .sub(self.y.mul(o.y))
                .sub(self.z.mul(o.z)),
        }
    }

    #[inline(always)]
    fn conj(self) -> Self {
        Self {
            x: self.x.neg(),
            y: self.y.neg(),
            z: self.z.neg(),
            w: self.w,
        }
    }

    #[inline(always)]
    fn neg(self) -> Self {
        Self {
            x: self.x.neg(),
            y: self.y.neg(),
            z: self.z.neg(),
            w: self.w.neg(),
        }
    }

    #[inline(always)]
    fn dot(self, o: Self) -> W {
        self.w
            .mul(o.w)
            .add(self.x.mul(o.x))
            .add(self.y.mul(o.y))
            .add(self.z.mul(o.z))
    }

    #[inline(always)]
    fn pick(mask: W, yes: Self, no: Self) -> Self {
        Self {
            x: mask.pick(yes.x, no.x),
            y: mask.pick(yes.y, no.y),
            z: mask.pick(yes.z, no.z),
            w: mask.pick(yes.w, no.w),
        }
    }

    #[inline(always)]
    fn rotate(self, v: Wide3<W>) -> Wide3<W> {
        let u = Wide3::new(self.x, self.y, self.z);
        let t = u.cross(v) * W::all(2.0);
        v + t * self.w + u.cross(t)
    }
}

#[inline(always)]
fn load3<W: Wide>(v: &[[f32; 8]; 3]) -> Wide3<W> {
    Wide3::new(
        W::from_array(v[0]),
        W::from_array(v[1]),
        W::from_array(v[2]),
    )
}

#[inline(always)]
fn store3<W: Wide>(dst: &mut [[f32; 8]; 3], v: Wide3<W>) {
    dst[0] = v.x.to_array();
    dst[1] = v.y.to_array();
    dst[2] = v.z.to_array();
}

#[inline(always)]
fn pack_sym(m: &Mat3, dst: &mut [[f32; 8]; 6], lane: usize) {
    dst[0][lane] = m.cols[0].x;
    dst[1][lane] = m.cols[1].y;
    dst[2][lane] = m.cols[2].z;
    dst[3][lane] = m.cols[0].y;
    dst[4][lane] = m.cols[0].z;
    dst[5][lane] = m.cols[1].z;
}

/// The other way round.
fn unpack_sym(src: &[[f32; 8]; 6], lane: usize) -> Mat3 {
    let [xx, yy, zz, xy, xz, yz] = src.map(|all| all[lane]);
    Mat3::from_cols(
        Vec3::new(xx, xy, xz),
        Vec3::new(xy, yy, yz),
        Vec3::new(xz, yz, zz),
    )
}

/// Deterministic 8-wide `atan2`, matching [`crate::math::atan2`] bit-for-bit.
#[inline(always)]
fn atan2_w<W: Wide>(y: W, x: W) -> W {
    let zero = W::zero();
    let ax = x.abs();
    let ay = y.abs();
    let swap = ax.less(ay);
    let mn = swap.pick(ax, ay);
    let mx = swap.pick(ay, ax);
    let mx_zero = mx.at_most(zero);
    let safe_mx = mx_zero.pick(W::all(1.0), mx);
    let a = mn.div(safe_mx);

    let hi = W::all(0.414_213_56).less(a);
    let one = W::all(1.0);
    let t = hi.pick(a.sub(one).div(a.add(one)), a);
    let offset = hi.pick(W::all(FRAC_PI_4), zero);

    let t2 = t.mul(t);
    let p = W::all(0.076_923_08)
        .mul_add(t2, W::all(-0.090_909_09))
        .mul_add(t2, W::all(0.111_111_11))
        .mul_add(t2, W::all(-0.142_857_15))
        .mul_add(t2, W::all(0.2))
        .mul_add(t2, W::all(-0.333_333_34))
        .mul_add(t2, one);
    let r = offset.add(t.mul(p));
    let r = swap.pick(W::all(FRAC_PI_2).sub(r), r);
    let r = x.less(zero).pick(W::all(PI).sub(r), r);
    let r = y.less(zero).pick(r.neg(), r);
    mx_zero.pick(zero, r)
}

#[inline(always)]
fn twist_angle_x_w<W: Wide>(q: QuatW<W>) -> W {
    let neg = q.w.less(W::zero());
    let x = neg.pick(q.x.neg(), q.x);
    let w = neg.pick(q.w.neg(), q.w);
    W::all(2.0).mul(atan2_w(x, w))
}

#[inline(always)]
fn solve_sym3_w<W: Wide>(m: SymW<W>, rhs: Wide3<W>) -> Wide3<W> {
    let near = near_one(m.xx.add(m.yy).add(m.zz));
    let m = SymW {
        xx: m.xx.mul(near),
        yy: m.yy.mul(near),
        zz: m.zz.mul(near),
        xy: m.xy.mul(near),
        xz: m.xz.mul(near),
        yz: m.yz.mul(near),
    };
    let cxx = m.yy.mul(m.zz).sub(m.yz.mul(m.yz));
    let cyy = m.xx.mul(m.zz).sub(m.xz.mul(m.xz));
    let czz = m.xx.mul(m.yy).sub(m.xy.mul(m.xy));
    let cxy = m.xz.mul(m.yz).sub(m.xy.mul(m.zz));
    let cxz = m.xy.mul(m.yz).sub(m.yy.mul(m.xz));
    let cyz = m.xy.mul(m.xz).sub(m.xx.mul(m.yz));
    let det = m.xx.mul(cxx).add(m.xy.mul(cxy)).add(m.xz.mul(cxz));
    let ok = W::all(PLAIN).less(det);
    let inv = ok.pick(near.div(ok.pick(det, W::all(1.0))), W::zero());
    let x = Wide3::new(
        inv.mul(cxx.mul(rhs.x).add(cxy.mul(rhs.y)).add(cxz.mul(rhs.z))),
        inv.mul(cxy.mul(rhs.x).add(cyy.mul(rhs.y)).add(cyz.mul(rhs.z))),
        inv.mul(cxz.mul(rhs.x).add(cyz.mul(rhs.y)).add(czz.mul(rhs.z))),
    );
    if ok.bits() == 0xFF {
        return x;
    }
    let k = [m.xx, m.xy, m.xz, m.yy, m.yz, m.zz];
    or_what_moves(ok, x, k, rhs * near)
}

/// `x`, but in the lanes that are not `ok` what [`solve_what_moves`] says.
#[inline(always)]
fn or_what_moves<W: Wide>(ok: W, x: Wide3<W>, k: [W; 6], b: Wide3<W>) -> Wide3<W> {
    let k = [
        k[0].to_array(),
        k[1].to_array(),
        k[2].to_array(),
        k[3].to_array(),
        k[4].to_array(),
        k[5].to_array(),
    ];
    let mut x = x.to_arrays();
    lanes_that_move(ok.bits(), &mut x, &k, &b.to_arrays());
    Wide3::from_arrays(&x)
}

#[cold]
#[inline(never)]
fn lanes_that_move(ok: u32, x: &mut [[f32; 8]; 3], k: &[[f32; 8]; 6], b: &[[f32; 8]; 3]) {
    for i in (0..8).filter(|i| ok >> i & 1 == 0) {
        let [xx, xy, xz, yy, yz, zz] = k.map(|k| k[i]);
        let b = b.map(|b| b[i]);
        let new = solve_what_moves([[xx, xy, xz], [xy, yy, yz], [xz, yz, zz]], b);
        for (x, new) in x.iter_mut().zip(new) {
            x[i] = new;
        }
    }
}

#[inline(always)]
fn solve_point_w<W: Wide>(
    m_sum: W,
    i_a: SymW<W>,
    i_b: SymW<W>,
    r_a: Wide3<W>,
    r_b: Wide3<W>,
    rhs: Wide3<W>,
) -> Wide3<W> {
    let axy = r_a.z.mul(i_a.yy).sub(r_a.y.mul(i_a.yz));
    let axz = r_a.z.mul(i_a.yz).sub(r_a.y.mul(i_a.zz));
    let ay_x = r_a.x.mul(i_a.xz).sub(r_a.z.mul(i_a.xx));
    let ay_y = r_a.x.mul(i_a.yz).sub(r_a.z.mul(i_a.xy));
    let ay_z = r_a.x.mul(i_a.zz).sub(r_a.z.mul(i_a.xz));
    let az_x = r_a.y.mul(i_a.xx).sub(r_a.x.mul(i_a.xy));
    let az_y = r_a.y.mul(i_a.xy).sub(r_a.x.mul(i_a.yy));
    let az_z = r_a.y.mul(i_a.xz).sub(r_a.x.mul(i_a.yz));

    let bxy = r_b.z.mul(i_b.yy).sub(r_b.y.mul(i_b.yz));
    let bxz = r_b.z.mul(i_b.yz).sub(r_b.y.mul(i_b.zz));
    let by_x = r_b.x.mul(i_b.xz).sub(r_b.z.mul(i_b.xx));
    let by_y = r_b.x.mul(i_b.yz).sub(r_b.z.mul(i_b.xy));
    let by_z = r_b.x.mul(i_b.zz).sub(r_b.z.mul(i_b.xz));
    let bz_x = r_b.y.mul(i_b.xx).sub(r_b.x.mul(i_b.xy));
    let bz_y = r_b.y.mul(i_b.xy).sub(r_b.x.mul(i_b.yy));
    let bz_z = r_b.y.mul(i_b.xz).sub(r_b.x.mul(i_b.yz));

    let kxx = axy
        .mul(r_a.z)
        .sub(axz.mul(r_a.y))
        .add(bxy.mul(r_b.z).sub(bxz.mul(r_b.y)))
        .add(m_sum);
    let kyy = ay_z
        .mul(r_a.x)
        .sub(ay_x.mul(r_a.z))
        .add(by_z.mul(r_b.x).sub(by_x.mul(r_b.z)))
        .add(m_sum);
    let kzz = az_x
        .mul(r_a.y)
        .sub(az_y.mul(r_a.x))
        .add(bz_x.mul(r_b.y).sub(bz_y.mul(r_b.x)))
        .add(m_sum);
    let kxy = ay_y
        .mul(r_a.z)
        .sub(ay_z.mul(r_a.y))
        .add(by_y.mul(r_b.z).sub(by_z.mul(r_b.y)));
    let kxz = az_y
        .mul(r_a.z)
        .sub(az_z.mul(r_a.y))
        .add(bz_y.mul(r_b.z).sub(bz_z.mul(r_b.y)));
    let kyz = az_z
        .mul(r_a.x)
        .sub(az_x.mul(r_a.z))
        .add(bz_z.mul(r_b.x).sub(bz_x.mul(r_b.z)));

    let near = near_one(kxx.add(kyy).add(kzz));
    let [kxx, kyy, kzz, kxy, kxz, kyz] = [kxx, kyy, kzz, kxy, kxz, kyz].map(|k| k.mul(near));
    let cxx = kyy.mul(kzz).sub(kyz.mul(kyz));
    let cyy = kxx.mul(kzz).sub(kxz.mul(kxz));
    let czz = kxx.mul(kyy).sub(kxy.mul(kxy));
    let cxy = kxz.mul(kyz).sub(kxy.mul(kzz));
    let cxz = kxy.mul(kyz).sub(kyy.mul(kxz));
    let cyz = kxy.mul(kxz).sub(kxx.mul(kyz));

    let det = kxx.mul(cxx).add(kxy.mul(cxy)).add(kxz.mul(cxz));
    let ok = W::all(PLAIN).less(det);
    let inv = ok.pick(near.div(ok.pick(det, W::all(1.0))), W::zero());

    let x = Wide3::new(
        inv.mul(cxx.mul(rhs.x).add(cxy.mul(rhs.y)).add(cxz.mul(rhs.z))),
        inv.mul(cxy.mul(rhs.x).add(cyy.mul(rhs.y)).add(cyz.mul(rhs.z))),
        inv.mul(cxz.mul(rhs.x).add(cyz.mul(rhs.y)).add(czz.mul(rhs.z))),
    );
    if ok.bits() == 0xFF {
        return x;
    }
    or_what_moves(ok, x, [kxx, kxy, kxz, kyy, kyz, kzz], rhs * near)
}

#[inline(always)]
fn solve2_w<W: Wide>(k00: W, k01: W, k11: W, b0: W, b1: W) -> (W, W) {
    let near = near_one(k00.add(k11));
    let (k00, k01, k11) = (k00.mul(near), k01.mul(near), k11.mul(near));
    let det = k00.mul(k11).sub(k01.mul(k01));
    let ok = W::all(PLAIN).less(det);
    let inv = ok.pick(near.div(ok.pick(det, W::all(1.0))), W::zero());
    let x0 = inv.mul(k11.mul(b0).sub(k01.mul(b1)));
    let x1 = inv.mul(k00.mul(b1).sub(k01.mul(b0)));
    if ok.bits() == 0xFF {
        return (x0, x1);
    }
    let mut x = [x0.to_array(), x1.to_array()];
    let k = [k00.to_array(), k01.to_array(), k11.to_array()];
    let b = [b0.mul(near).to_array(), b1.mul(near).to_array()];
    pairs_that_move(ok.bits(), &mut x, &k, &b);
    (W::from_array(x[0]), W::from_array(x[1]))
}

/// As [`lanes_that_move`], for [`solve2_w`].
#[cold]
#[inline(never)]
fn pairs_that_move(ok: u32, x: &mut [[f32; 8]; 2], k: &[[f32; 8]; 3], b: &[[f32; 8]; 2]) {
    for i in (0..8).filter(|i| ok >> i & 1 == 0) {
        let [k00, k01, k11] = k.map(|k| k[i]);
        let new = solve_what_moves([[k00, k01], [k01, k11]], b.map(|b| b[i]));
        [x[0][i], x[1][i]] = new;
    }
}

/// Branchless 8-wide closest point on ellipse `(x/a)^2 + (y/b)^2 = 1` for exterior points.
#[inline(always)]
fn closest_on_ellipse_w<W: Wide>(a: W, b: W, sx: W, sy: W) -> (W, W) {
    let zero = W::zero();
    let one = W::all(1.0);
    let px = sx.abs();
    let py = sy.abs();
    let a2 = a.mul(a);
    let b2 = b.mul(b);
    let mut t = a.mul(px).sub(a2).max(b.mul(py).sub(b2)).max(zero);
    for _ in 0..6 {
        let da = t.add(a2);
        let db = t.add(b2);
        let u = a.mul(px).div(da);
        let v = b.mul(py).div(db);
        let u2 = u.mul(u);
        let v2 = v.mul(v);
        let g = u2.add(v2).sub(one);
        let dg = W::all(-2.0).mul(u2.div(da).add(v2.div(db)));
        let valid = dg.less(W::all(-1e-12));
        let step = valid.pick(g.div(valid.pick(dg, W::all(-1.0))), zero);
        t = t.sub(step).max(zero);
    }
    let cx_abs = a2.mul(px).div(t.add(a2));
    let cy_abs = b2.mul(py).div(t.add(b2));
    let cx = sx.less(zero).pick(cx_abs.neg(), cx_abs);
    let cy = sy.less(zero).pick(cy_abs.neg(), cy_abs);
    (cx, cy)
}

/// Gathers velocity and spin of 8 states using `W::turn` without closures (so AVX2 inlines).
#[inline(always)]
fn gather_vw<W: Wide>(states: &[State], idx: &[u32; 8]) -> (Wide3<W>, Wide3<W>) {
    #[inline(always)]
    fn row<W: Wide>(states: &[State], id: u32) -> W {
        let s = if id == NONE {
            &State::STILL
        } else {
            &states[id as usize]
        };
        W::from_array([
            s.velocity.x,
            s.velocity.y,
            s.velocity.z,
            0.0,
            s.spin.x,
            s.spin.y,
            s.spin.z,
            0.0,
        ])
    }
    let cols = W::turn([
        row(states, idx[0]),
        row(states, idx[1]),
        row(states, idx[2]),
        row(states, idx[3]),
        row(states, idx[4]),
        row(states, idx[5]),
        row(states, idx[6]),
        row(states, idx[7]),
    ]);
    (
        Wide3::new(cols[0], cols[1], cols[2]),
        Wide3::new(cols[4], cols[5], cols[6]),
    )
}

/// Gathers `moved` and `turned` of 8 states using `W::turn` without closures (so AVX2 inlines).
#[inline(always)]
fn gather_pose<W: Wide>(states: &[State], idx: &[u32; 8]) -> (Wide3<W>, QuatW<W>) {
    #[inline(always)]
    fn row<W: Wide>(states: &[State], id: u32) -> W {
        let s = if id == NONE {
            &State::STILL
        } else {
            &states[id as usize]
        };
        W::from_array([
            s.moved.x,
            s.moved.y,
            s.moved.z,
            0.0,
            s.turned[0],
            s.turned[1],
            s.turned[2],
            s.turned[3],
        ])
    }
    let cols = W::turn([
        row(states, idx[0]),
        row(states, idx[1]),
        row(states, idx[2]),
        row(states, idx[3]),
        row(states, idx[4]),
        row(states, idx[5]),
        row(states, idx[6]),
        row(states, idx[7]),
    ]);
    (
        Wide3::new(cols[0], cols[1], cols[2]),
        QuatW {
            x: cols[4],
            y: cols[5],
            z: cols[6],
            w: cols[7],
        },
    )
}

/// Gathers only `turned` of 8 states (for `warm`, which does not need `moved`).
#[inline(always)]
fn gather_turn<W: Wide>(states: &[State], idx: &[u32; 8]) -> QuatW<W> {
    let mut x = [0.0; 8];
    let mut y = [0.0; 8];
    let mut z = [0.0; 8];
    let mut w = [1.0; 8];
    for i in 0..8 {
        let id = idx[i];
        if id != NONE {
            let t = states[id as usize].turned;
            x[i] = t[0];
            y[i] = t[1];
            z[i] = t[2];
            w[i] = t[3];
        }
    }
    QuatW {
        x: W::from_array(x),
        y: W::from_array(y),
        z: W::from_array(z),
        w: W::from_array(w),
    }
}

/// Scatters updated velocity and spin back to dynamic states only.
#[inline(always)]
fn scatter_vw<W: Wide>(states: &mut [State], idx: &[u32; 8], v: Wide3<W>, w: Wide3<W>) {
    let vx = v.x.to_array();
    let vy = v.y.to_array();
    let vz = v.z.to_array();
    let wx = w.x.to_array();
    let wy = w.y.to_array();
    let wz = w.z.to_array();
    for i in 0..8 {
        let bi = idx[i];
        if bi != NONE {
            let s = &mut states[bi as usize];
            if s.flags & flag::DYNAMIC != 0 {
                s.velocity = Vec3::new(vx[i], vy[i], vz[i]);
                s.spin = Vec3::new(wx[i], wy[i], wz[i]);
            }
        }
    }
}

// ============================================================================
// BallWide8: eight pure ball (point-to-point) joints solved together
// ============================================================================

#[inline(always)]
fn not_fixed_rotation(a: &Body, b: &Body) -> bool {
    let locked_a = a.flags & flag::DYNAMIC == 0 || a.flags & (8 | 16 | 32) == (8 | 16 | 32);
    let locked_b = b.flags & flag::DYNAMIC == 0 || b.flags & (8 | 16 | 32) == (8 | 16 | 32);
    !(locked_a && locked_b)
}

/// Prepared SoA block of up to 8 [`Ball`] joints (without muscle/motor or per-axis linear locks).
#[derive(Debug, Clone)]
#[repr(C, align(64))]
pub struct BallWide8 {
    pub body_a: [u32; 8],
    pub body_b: [u32; 8],
    inv_m_a: [f32; 8],
    inv_m_b: [f32; 8],
    inv_i_a: [[f32; 8]; 6],
    inv_i_b: [[f32; 8]; 6],
    r_a: [[f32; 8]; 3],
    r_b: [[f32; 8]; 3],
    delta_centre: [[f32; 8]; 3],
    soft_bias: [f32; 8],
    soft_mass: [f32; 8],
    soft_impulse: [f32; 8],
    pub linear_impulse: [[f32; 8]; 3],
}

impl Default for BallWide8 {
    fn default() -> Self {
        Self {
            body_a: [NONE; 8],
            body_b: [NONE; 8],
            inv_m_a: [0.0; 8],
            inv_m_b: [0.0; 8],
            inv_i_a: [[0.0; 8]; 6],
            inv_i_b: [[0.0; 8]; 6],
            r_a: [[0.0; 8]; 3],
            r_b: [[0.0; 8]; 3],
            delta_centre: [[0.0; 8]; 3],
            soft_bias: [0.0; 8],
            soft_mass: [0.0; 8],
            soft_impulse: [0.0; 8],
            linear_impulse: [[0.0; 8]; 3],
        }
    }
}

impl BallWide8 {
    /// Returns true if `joint` can run in a wide Ball block.
    pub fn eligible(joint: &Joint, a: &Body, b: &Body) -> bool {
        matches!(
            &joint.kind,
            JointKind::Ball(Ball {
                muscle: None,
                max_motor_torque,
                friction,
                ..
            }) if *max_motor_torque == 0.0 && *friction == 0.0
        ) && (a.flags & flag::LOCKED == 0)
            && (b.flags & flag::LOCKED == 0)
    }

    /// Prepares up to 8 ball joints by index (zero heap allocation).
    pub fn prepare_indexed(
        indices: &[usize],
        joints: &[Joint],
        bodies: &[Body],
        step: &Step,
    ) -> Self {
        let mut refs: [&Joint; 8] = [&joints[indices[0]]; 8];
        let count = indices.len().min(8);
        for (dst, &idx) in refs.iter_mut().zip(indices.iter().take(count)) {
            *dst = &joints[idx];
        }
        Self::prepare(&refs[..count], bodies, step)
    }

    /// Prepares a full 8-lane pack in place.
    pub(crate) fn prepare_eight(
        &mut self,
        joints: [&Joint; 8],
        bodies: &[Body],
        world: &Body,
        step: &Step,
    ) {
        for (lane, joint) in joints.into_iter().enumerate() {
            let a = if joint.bodies[0] == NONE {
                world
            } else {
                &bodies[joint.bodies[0] as usize]
            };
            let b = if joint.bodies[1] == NONE {
                world
            } else {
                &bodies[joint.bodies[1] as usize]
            };
            let c = Common::of_ends(a, b, joint, step);
            self.body_a[lane] = joint.bodies[0];
            self.body_b[lane] = joint.bodies[1];
            self.inv_m_a[lane] = c.inv_m_a.x;
            self.inv_m_b[lane] = c.inv_m_b.x;
            pack_sym(&c.inv_i_a, &mut self.inv_i_a, lane);
            pack_sym(&c.inv_i_b, &mut self.inv_i_b, lane);
            for axis in 0..3 {
                self.r_a[axis][lane] = c.r_a.to_array()[axis];
                self.r_b[axis][lane] = c.r_b.to_array()[axis];
                self.delta_centre[axis][lane] = c.delta_centre.to_array()[axis];
            }
            self.soft_bias[lane] = c.soft.bias;
            self.soft_mass[lane] = c.soft.mass;
            self.soft_impulse[lane] = c.soft.impulse;
            if let JointKind::Ball(ball) = &joint.kind {
                let p = ball.linear_impulse.to_array();
                for axis in 0..3 {
                    self.linear_impulse[axis][lane] = p[axis];
                }
            }
        }
    }

    /// Writes one lane's accumulated impulses back to `joint`.
    pub(crate) fn store_lane(&self, lane: usize, joint: &mut Joint) {
        if let JointKind::Ball(ball) = &mut joint.kind {
            ball.linear_impulse = Vec3::new(
                self.linear_impulse[0][lane],
                self.linear_impulse[1][lane],
                self.linear_impulse[2][lane],
            );
        }
    }

    #[inline(always)]
    pub(crate) fn warm_step<W: Wide>(
        &self,
        v_a: Wide3<W>,
        w_a: Wide3<W>,
        v_b: Wide3<W>,
        w_b: Wide3<W>,
        q_a: QuatW<W>,
        q_b: QuatW<W>,
    ) -> (Wide3<W>, Wide3<W>, Wide3<W>, Wide3<W>) {
        let r_a = q_a.rotate(load3::<W>(&self.r_a));
        let r_b = q_b.rotate(load3::<W>(&self.r_b));
        let p = load3::<W>(&self.linear_impulse);

        let m_a = W::from_array(self.inv_m_a);
        let m_b = W::from_array(self.inv_m_b);
        let i_a = SymW::<W>::load(&self.inv_i_a).rotate(q_a);
        let i_b = SymW::<W>::load(&self.inv_i_b).rotate(q_b);

        (
            v_a - p * m_a,
            w_a - i_a.mul_vec(r_a.cross(p)),
            v_b + p * m_b,
            w_b + i_b.mul_vec(r_b.cross(p)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn solve_step<W: Wide>(
        &mut self,
        v_a: Wide3<W>,
        w_a: Wide3<W>,
        v_b: Wide3<W>,
        w_b: Wide3<W>,
        mv_a: Wide3<W>,
        q_a: QuatW<W>,
        mv_b: Wide3<W>,
        q_b: QuatW<W>,
        push: bool,
    ) -> (Wide3<W>, Wide3<W>, Wide3<W>, Wide3<W>) {
        let r_a = q_a.rotate(load3::<W>(&self.r_a));
        let r_b = q_b.rotate(load3::<W>(&self.r_b));

        let m_a = W::from_array(self.inv_m_a);
        let m_b = W::from_array(self.inv_m_b);
        let i_a = SymW::<W>::load(&self.inv_i_a).rotate(q_a);
        let i_b = SymW::<W>::load(&self.inv_i_b).rotate(q_b);

        let cdot = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
        let (bias, mass_scale, imp_scale) = if push {
            let sep = (mv_b - mv_a) + (r_b - r_a) + load3::<W>(&self.delta_centre);
            (
                sep * W::from_array(self.soft_bias),
                W::from_array(self.soft_mass),
                W::from_array(self.soft_impulse),
            )
        } else {
            (Wide3::zero(), W::all(1.0), W::zero())
        };

        let sol = solve_point_w(m_a.add(m_b), i_a, i_b, r_a, r_b, cdot + bias);
        let old = load3::<W>(&self.linear_impulse);
        let delta = sol * mass_scale.neg() - old * imp_scale;
        store3(&mut self.linear_impulse, old + delta);

        (
            v_a - delta * m_a,
            w_a - i_a.mul_vec(r_a.cross(delta)),
            v_b + delta * m_b,
            w_b + i_b.mul_vec(r_b.cross(delta)),
        )
    }

    /// Prepares up to 8 ball joints (remaining lanes padded with inactive dummies).
    pub fn prepare(joints: &[&Joint], bodies: &[Body], step: &Step) -> Self {
        let mut block = Self::default();
        let world = world_body();
        for (lane, joint) in joints.iter().take(8).enumerate() {
            let a = if joint.bodies[0] == NONE {
                &world
            } else {
                &bodies[joint.bodies[0] as usize]
            };
            let b = if joint.bodies[1] == NONE {
                &world
            } else {
                &bodies[joint.bodies[1] as usize]
            };
            let c = Common::of_ends(a, b, joint, step);
            block.body_a[lane] = joint.bodies[0];
            block.body_b[lane] = joint.bodies[1];
            block.inv_m_a[lane] = c.inv_m_a.x;
            block.inv_m_b[lane] = c.inv_m_b.x;
            pack_sym(&c.inv_i_a, &mut block.inv_i_a, lane);
            pack_sym(&c.inv_i_b, &mut block.inv_i_b, lane);
            for axis in 0..3 {
                block.r_a[axis][lane] = c.r_a.to_array()[axis];
                block.r_b[axis][lane] = c.r_b.to_array()[axis];
                block.delta_centre[axis][lane] = c.delta_centre.to_array()[axis];
            }
            block.soft_bias[lane] = c.soft.bias;
            block.soft_mass[lane] = c.soft.mass;
            block.soft_impulse[lane] = c.soft.impulse;
            if let JointKind::Ball(ball) = &joint.kind {
                let p = ball.linear_impulse.to_array();
                for axis in 0..3 {
                    block.linear_impulse[axis][lane] = p[axis];
                }
            }
        }
        block
    }

    /// Writes accumulated impulses back to `joints` at `indices`.
    pub fn store_indexed(&self, indices: &[usize], joints: &mut [Joint]) {
        for (lane, &idx) in indices.iter().take(8).enumerate() {
            if let JointKind::Ball(ball) = &mut joints[idx].kind {
                ball.linear_impulse = Vec3::new(
                    self.linear_impulse[0][lane],
                    self.linear_impulse[1][lane],
                    self.linear_impulse[2][lane],
                );
            }
        }
    }
}

#[inline(always)]
fn warm_balls_kernel<W: Wide>(blocks: &[BallWide8], states: &mut [State]) {
    for b in blocks {
        let (v_a, w_a) = gather_vw::<W>(states, &b.body_a);
        let (v_b, w_b) = gather_vw::<W>(states, &b.body_b);
        let q_a = gather_turn::<W>(states, &b.body_a);
        let q_b = gather_turn::<W>(states, &b.body_b);
        let (v_a, w_a, v_b, w_b) = b.warm_step(v_a, w_a, v_b, w_b, q_a, q_b);
        scatter_vw(states, &b.body_a, v_a, w_a);
        scatter_vw(states, &b.body_b, v_b, w_b);
    }
}

#[inline(always)]
fn solve_balls_kernel<W: Wide>(blocks: &mut [BallWide8], states: &mut [State], push: bool) {
    for b in blocks.iter_mut() {
        let (v_a, w_a) = gather_vw::<W>(states, &b.body_a);
        let (v_b, w_b) = gather_vw::<W>(states, &b.body_b);
        let (mv_a, q_a) = gather_pose::<W>(states, &b.body_a);
        let (mv_b, q_b) = gather_pose::<W>(states, &b.body_b);
        let (v_a, w_a, v_b, w_b) = b.solve_step(v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, push);
        scatter_vw(states, &b.body_a, v_a, w_a);
        scatter_vw(states, &b.body_b, v_b, w_b);
    }
}

on_widest! {
    /// Warm-starts a slice of 8-wide Ball joint blocks.
    pub fn warm_balls_wide(blocks: &[BallWide8], states: &mut [State]) = warm_balls_kernel;
}
on_widest! {
    /// Solves a slice of 8-wide Ball joint blocks.
    pub fn solve_balls_wide(blocks: &mut [BallWide8], states: &mut [State], push: bool) = solve_balls_kernel;
}

// ============================================================================
// HingeWide8: eight hinge joints (with optional limits) solved together
// ============================================================================

/// Prepared SoA block of up to 8 [`Hinge`] joints (limits supported; joints with drive/muscle or
/// per-axis linear locks stay on scalar).
#[derive(Debug, Clone)]
#[repr(C, align(64))]
pub struct HingeWide8 {
    pub body_a: [u32; 8],
    pub body_b: [u32; 8],
    inv_m_a: [f32; 8],
    inv_m_b: [f32; 8],
    inv_i_a: [[f32; 8]; 6],
    inv_i_b: [[f32; 8]; 6],
    r_a: [[f32; 8]; 3],
    r_b: [[f32; 8]; 3],
    q_a: [[f32; 8]; 4],
    q_b: [[f32; 8]; 4],
    delta_centre: [[f32; 8]; 3],
    soft_bias: [f32; 8],
    soft_mass: [f32; 8],
    soft_impulse: [f32; 8],
    has_low: [f32; 8],
    has_high: [f32; 8],
    friction: [f32; 8],
    /// [`Common::least_turn`].
    least_turn: [f32; 8],
    lower: [f32; 8],
    upper: [f32; 8],
    axial_k: [f32; 8],
    axial_mass: [f32; 8],
    g_a: [[f32; 8]; 3],
    g_b: [[f32; 8]; 3],
    pub linear_impulse: [[f32; 8]; 3],
    pub perp_impulse: [[f32; 8]; 2],
    pub friction_impulse: [f32; 8],
    pub lower_impulse: [f32; 8],
    pub upper_impulse: [f32; 8],
    position: [f32; 8],
    axis: [[f32; 8]; 3],
    perp_y: [[f32; 8]; 3],
    perp_z: [[f32; 8]; 3],
}

impl Default for HingeWide8 {
    fn default() -> Self {
        Self {
            body_a: [NONE; 8],
            body_b: [NONE; 8],
            inv_m_a: [0.0; 8],
            inv_m_b: [0.0; 8],
            inv_i_a: [[0.0; 8]; 6],
            inv_i_b: [[0.0; 8]; 6],
            r_a: [[0.0; 8]; 3],
            r_b: [[0.0; 8]; 3],
            q_a: [[0.0; 8], [0.0; 8], [0.0; 8], [1.0; 8]],
            q_b: [[0.0; 8], [0.0; 8], [0.0; 8], [1.0; 8]],
            delta_centre: [[0.0; 8]; 3],
            soft_bias: [0.0; 8],
            soft_mass: [0.0; 8],
            soft_impulse: [0.0; 8],
            has_low: [0.0; 8],
            has_high: [0.0; 8],
            friction: [0.0; 8],
            least_turn: [0.0; 8],
            lower: [-PI; 8],
            upper: [PI; 8],
            axial_k: [0.0; 8],
            axial_mass: [0.0; 8],
            g_a: [[0.0; 8]; 3],
            g_b: [[0.0; 8]; 3],
            linear_impulse: [[0.0; 8]; 3],
            perp_impulse: [[0.0; 8]; 2],
            friction_impulse: [0.0; 8],
            lower_impulse: [0.0; 8],
            upper_impulse: [0.0; 8],
            position: [0.0; 8],
            axis: [[1.0; 8], [0.0; 8], [0.0; 8]],
            perp_y: [[0.0; 8], [1.0; 8], [0.0; 8]],
            perp_z: [[0.0; 8], [0.0; 8], [1.0; 8]],
        }
    }
}

impl HingeWide8 {
    pub fn eligible(joint: &Joint, a: &Body, b: &Body) -> bool {
        matches!(
            &joint.kind,
            JointKind::Hinge(Hinge {
                drive: None,
                muscle: None,
                ..
            })
        ) && (a.flags & 7 == 0)
            && (b.flags & 7 == 0)
            && not_fixed_rotation(a, b)
    }

    /// Prepares up to 8 hinge joints by index (zero heap allocation).
    pub fn prepare_indexed(
        indices: &[usize],
        joints: &[Joint],
        bodies: &[Body],
        step: &Step,
    ) -> Self {
        let mut refs: [&Joint; 8] = [&joints[indices[0]]; 8];
        let count = indices.len().min(8);
        for (dst, &idx) in refs.iter_mut().zip(indices.iter().take(count)) {
            *dst = &joints[idx];
        }
        Self::prepare(&refs[..count], bodies, step)
    }

    /// Prepares a full 8-lane pack in place.
    pub(crate) fn prepare_eight(
        &mut self,
        joints: [&Joint; 8],
        bodies: &[Body],
        world: &Body,
        step: &Step,
    ) {
        let cap = 0.99 * PI;
        for (lane, joint) in joints.into_iter().enumerate() {
            let a = if joint.bodies[0] == NONE {
                world
            } else {
                &bodies[joint.bodies[0] as usize]
            };
            let b = if joint.bodies[1] == NONE {
                world
            } else {
                &bodies[joint.bodies[1] as usize]
            };
            let c = Common::of_ends(a, b, joint, step);
            self.body_a[lane] = joint.bodies[0];
            self.body_b[lane] = joint.bodies[1];
            self.inv_m_a[lane] = c.inv_m_a.x;
            self.inv_m_b[lane] = c.inv_m_b.x;
            pack_sym(&c.inv_i_a, &mut self.inv_i_a, lane);
            pack_sym(&c.inv_i_b, &mut self.inv_i_b, lane);
            let qa = c.q_a.to_xyzw();
            let qb = c.q_b.to_xyzw();
            for k in 0..4 {
                self.q_a[k][lane] = qa[k];
                self.q_b[k][lane] = qb[k];
            }
            for k in 0..3 {
                self.r_a[k][lane] = c.r_a.to_array()[k];
                self.r_b[k][lane] = c.r_b.to_array()[k];
                self.delta_centre[k][lane] = c.delta_centre.to_array()[k];
            }
            self.soft_bias[lane] = c.soft.bias;
            self.least_turn[lane] = c.least_turn;
            self.soft_mass[lane] = c.soft.mass;
            self.soft_impulse[lane] = c.soft.impulse;

            if let JointKind::Hinge(h) = &joint.kind {
                let ax = crate::joint::quat_axis_x(c.q_a);
                self.set_axis(lane, ax, [c.inv_i_a, c.inv_i_b]);
                let mut q_b_pol = c.q_b;
                if c.q_a.dot(q_b_pol) < 0.0 {
                    q_b_pol = -q_b_pol;
                }
                let rel_q = c.q_a.conjugate() * q_b_pol;
                let (py, pz) = crate::joint::hinge::hinge_perp_axes(c.q_a, rel_q);
                for k in 0..3 {
                    self.perp_y[k][lane] = py.to_array()[k];
                    self.perp_z[k][lane] = pz.to_array()[k];
                }
                if let Some([low_raw, high_raw]) = h.limits {
                    let low = low_raw.clamp(-cap, cap);
                    let high = high_raw.clamp(-cap, cap);
                    self.lower[lane] = low;
                    self.upper[lane] = high;
                    let angle = crate::joint::twist_angle_x(rel_q);
                    self.position[lane] = angle;
                    let (near_low, near_high) = crate::joint::hinge::hinge_limit_mask(
                        angle,
                        [low, high],
                        a,
                        b,
                        ax,
                        0.0,
                        step.dt,
                    );
                    self.has_low[lane] = if near_low {
                        f32::from_bits(u32::MAX)
                    } else {
                        0.0
                    };
                    self.has_high[lane] = if near_high {
                        f32::from_bits(u32::MAX)
                    } else {
                        0.0
                    };
                    self.lower_impulse[lane] = if near_low { h.lower_impulse } else { 0.0 };
                    self.upper_impulse[lane] = if near_high { h.upper_impulse } else { 0.0 };
                } else {
                    self.has_low[lane] = 0.0;
                    self.has_high[lane] = 0.0;
                    self.lower[lane] = -cap;
                    self.upper[lane] = cap;
                    self.lower_impulse[lane] = 0.0;
                    self.upper_impulse[lane] = 0.0;
                    self.position[lane] = joint.common.position;
                }
                self.friction[lane] = h.friction;
                self.friction_impulse[lane] = if h.friction > 0.0 {
                    h.friction_impulse
                } else {
                    0.0
                };
                let lin = h.linear_impulse.to_array();
                for (dst, &val) in self.linear_impulse.iter_mut().zip(&lin) {
                    dst[lane] = val;
                }
                self.perp_impulse[0][lane] = h.perp_impulse[0];
                self.perp_impulse[1][lane] = h.perp_impulse[1];
            }
        }
    }

    /// See [`Joint::weigh`]. `turn_a` is how the first body has turned since the step began.
    pub(crate) fn weigh(&mut self, lane: usize, turn_a: Quat, inverses: [Option<Mat3>; 2]) {
        for (inverse, to) in inverses.iter().zip([&mut self.inv_i_a, &mut self.inv_i_b]) {
            if let Some(inverse) = inverse {
                pack_sym(inverse, to, lane);
            }
        }
        let [x, y, z, w] = self.q_a.map(|all| all[lane]);
        let axis = crate::joint::quat_axis_x(turn_a * Quat::new(w, x, y, z));
        let both = [&self.inv_i_a, &self.inv_i_b].map(|from| unpack_sym(from, lane));
        self.set_axis(lane, axis, both);
    }

    fn set_axis(&mut self, lane: usize, axis: Vec3, inverses: [Mat3; 2]) {
        let turned = inverses.map(|inverse| inverse * axis);
        (self.axial_k[lane], self.axial_mass[lane]) =
            crate::joint::hinge::axial(axis, turned, self.least_turn[lane]);
        let [g_a, g_b] = turned.map(Vec3::to_array);
        for (k, along) in axis.to_array().into_iter().enumerate() {
            self.axis[k][lane] = along;
            self.g_a[k][lane] = g_a[k];
            self.g_b[k][lane] = g_b[k];
        }
    }

    /// Writes one lane's accumulated impulses and axes back to `joint`.
    pub(crate) fn store_lane(&self, lane: usize, joint: &mut Joint) {
        joint.common.position = self.position[lane];
        if let JointKind::Hinge(h) = &mut joint.kind {
            h.linear_impulse = Vec3::new(
                self.linear_impulse[0][lane],
                self.linear_impulse[1][lane],
                self.linear_impulse[2][lane],
            );
            h.perp_impulse = [self.perp_impulse[0][lane], self.perp_impulse[1][lane]];
            h.friction_impulse = self.friction_impulse[lane];
            h.lower_impulse = self.lower_impulse[lane];
            h.upper_impulse = self.upper_impulse[lane];
            h.axis = Vec3::new(self.axis[0][lane], self.axis[1][lane], self.axis[2][lane]);
            h.perp_y = Vec3::new(
                self.perp_y[0][lane],
                self.perp_y[1][lane],
                self.perp_y[2][lane],
            );
            h.perp_z = Vec3::new(
                self.perp_z[0][lane],
                self.perp_z[1][lane],
                self.perp_z[2][lane],
            );
        }
    }

    #[inline(always)]
    pub(crate) fn warm_step<W: Wide>(
        &self,
        v_a: Wide3<W>,
        w_a: Wide3<W>,
        v_b: Wide3<W>,
        w_b: Wide3<W>,
        dq_a: QuatW<W>,
        dq_b: QuatW<W>,
    ) -> (Wide3<W>, Wide3<W>, Wide3<W>, Wide3<W>) {
        let r_a = dq_a.rotate(load3::<W>(&self.r_a));
        let r_b = dq_b.rotate(load3::<W>(&self.r_b));
        let p = load3::<W>(&self.linear_impulse);
        let axial = W::from_array(self.friction_impulse)
            .add(W::from_array(self.lower_impulse))
            .sub(W::from_array(self.upper_impulse));
        let ang = load3::<W>(&self.perp_y) * W::from_array(self.perp_impulse[0])
            + load3::<W>(&self.perp_z) * W::from_array(self.perp_impulse[1])
            + load3::<W>(&self.axis) * axial;

        let m_a = W::from_array(self.inv_m_a);
        let m_b = W::from_array(self.inv_m_b);
        let i_a = SymW::<W>::load(&self.inv_i_a);
        let i_b = SymW::<W>::load(&self.inv_i_b);

        (
            v_a - p * m_a,
            w_a - i_a.mul_vec(r_a.cross(p) + ang),
            v_b + p * m_b,
            w_b + i_b.mul_vec(r_b.cross(p) + ang),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn solve_step<W: Wide>(
        &mut self,
        mut v_a: Wide3<W>,
        mut w_a: Wide3<W>,
        mut v_b: Wide3<W>,
        mut w_b: Wide3<W>,
        mv_a: Wide3<W>,
        dq_a: QuatW<W>,
        mv_b: Wide3<W>,
        dq_b: QuatW<W>,
        per_h: f32,
        push: bool,
    ) -> (Wide3<W>, Wide3<W>, Wide3<W>, Wide3<W>) {
        let zero = W::zero();
        let one = W::all(1.0);
        let half = W::all(0.5);
        let inv_h = W::all(per_h);

        let m_a = W::from_array(self.inv_m_a);
        let m_b = W::from_array(self.inv_m_b);
        let i_a = SymW::<W>::load(&self.inv_i_a);
        let i_b = SymW::<W>::load(&self.inv_i_b);
        let i_sum = i_a.add(i_b);

        let soft_bias = W::from_array(self.soft_bias);
        let soft_mass = W::from_array(self.soft_mass);
        let soft_imp = W::from_array(self.soft_impulse);

        let quat_a = dq_a.mul(QuatW::<W>::load(&self.q_a));
        let quat_b_raw = dq_b.mul(QuatW::<W>::load(&self.q_b));
        let flip = quat_a.dot(quat_b_raw).less(zero);
        let quat_b = QuatW::pick(flip, quat_b_raw.neg(), quat_b_raw);
        let rel_q = quat_a.conj().mul(quat_b);

        // 1. Hinge limits about local +X (only evaluated if any lane is near a limit).
        let has_low = W::from_array(self.has_low);
        let has_high = W::from_array(self.has_high);
        let has_any = has_low.or(has_high);
        if has_any.bits() != 0 {
            let axis = load3::<W>(&self.axis);
            let g_a = load3::<W>(&self.g_a);
            let g_b = load3::<W>(&self.g_b);
            let k = W::from_array(self.axial_k);
            let eff = W::from_array(self.axial_mass);

            let angle = twist_angle_x_w(rel_q);
            self.position = has_any.pick(angle, W::from_array(self.position)).to_array();
            let mut axial_cdot = (w_b - w_a).dot(axis);
            let mut axial_imp = zero;

            // Lower limit.
            if has_low.bits() != 0 {
                let c = angle.sub(W::from_array(self.lower));
                let pos = zero.less(c);
                let (bias, ms, is) = if push {
                    (
                        pos.pick(c.mul(inv_h), soft_bias.mul(c)),
                        pos.pick(one, soft_mass),
                        pos.pick(zero, soft_imp),
                    )
                } else {
                    (pos.pick(c.mul(inv_h), zero), one, zero)
                };
                let old = W::from_array(self.lower_impulse);
                let delta = ms
                    .neg()
                    .mul(eff)
                    .mul(axial_cdot.add(bias))
                    .sub(is.mul(old))
                    .max(old.neg());
                let step_d = has_low.pick(delta, zero);
                self.lower_impulse = has_low.pick(old.add(delta), old).to_array();
                axial_cdot = axial_cdot.add(k.mul(step_d));
                axial_imp = axial_imp.add(step_d);
            }

            // Upper limit.
            if has_high.bits() != 0 {
                let c = W::from_array(self.upper).sub(angle);
                let pos = zero.less(c);
                let (bias, ms, is) = if push {
                    (
                        pos.pick(c.mul(inv_h), soft_bias.mul(c)),
                        pos.pick(one, soft_mass),
                        pos.pick(zero, soft_imp),
                    )
                } else {
                    (pos.pick(c.mul(inv_h), zero), one, zero)
                };
                let old = W::from_array(self.upper_impulse);
                let delta = ms
                    .neg()
                    .mul(eff)
                    .mul(axial_cdot.neg().add(bias))
                    .sub(is.mul(old))
                    .max(old.neg());
                let step_d = has_high.pick(delta, zero);
                self.upper_impulse = has_high.pick(old.add(delta), old).to_array();
                axial_imp = axial_imp.sub(step_d);
            }

            w_a = Wide3::pick(has_any, w_a - g_a * axial_imp, w_a);
            w_b = Wide3::pick(has_any, w_b + g_b * axial_imp, w_b);
        }

        // 2. Collinearity constraint (2x2 block keeping local +X axes aligned).
        {
            let (b0, b1, ms, is) = if push {
                (
                    soft_bias.mul(rel_q.y),
                    soft_bias.mul(rel_q.z),
                    soft_mass,
                    soft_imp,
                )
            } else {
                (zero, zero, one, zero)
            };

            let py_local = Wide3::new(rel_q.z.neg(), rel_q.w, rel_q.x);
            let pz_local = Wide3::new(rel_q.y, rel_q.x.neg(), rel_q.w);
            let perp_y = quat_a.rotate(py_local) * half;
            let perp_z = quat_a.rotate(pz_local) * half;
            store3(&mut self.perp_y, perp_y);
            store3(&mut self.perp_z, perp_z);

            let ky = i_sum.mul_vec(perp_y);
            let kz = i_sum.mul_vec(perp_z);
            let kyy = perp_y.dot(ky);
            let kyz = perp_y.dot(kz);
            let kzz = perp_z.dot(kz);

            let w_rel = w_b - w_a;
            let old0 = W::from_array(self.perp_impulse[0]);
            let old1 = W::from_array(self.perp_impulse[1]);
            let gives = W::from_array(self.least_turn).mul(W::all(TURN_GIVES));
            let (s0, s1) = solve2_w(
                kyy.add(gives),
                kyz,
                kzz.add(gives),
                w_rel.dot(perp_y).add(b0).add(gives.mul(old0)),
                w_rel.dot(perp_z).add(b1).add(gives.mul(old1)),
            );
            let d0 = ms.neg().mul(s0).sub(is.mul(old0));
            let d1 = ms.neg().mul(s1).sub(is.mul(old1));
            self.perp_impulse[0] = old0.add(d0).to_array();
            self.perp_impulse[1] = old1.add(d1).to_array();

            let ang = perp_y * d0 + perp_z * d1;
            w_a = w_a - i_a.mul_vec(ang);
            w_b = w_b + i_b.mul_vec(ang);
        }

        // 3. Bearing friction when `friction > 0` (before point constraint, push & relax).
        {
            let fric = W::from_array(self.friction);
            let has_fric = zero.less(fric);
            if has_fric.bits() != 0 {
                let lin = load3::<W>(&self.linear_impulse);
                let lin_mag = lin.dot(lin).sqrt();
                let p0 = W::from_array(self.perp_impulse[0]);
                let p1 = W::from_array(self.perp_impulse[1]);
                let perp_mag = p0.mul(p0).add(p1.mul(p1)).sqrt();
                let max_f = fric.mul(
                    W::all(crate::joint::hinge::HINGE_BEARING_RADIUS)
                        .mul(lin_mag)
                        .add(W::all(crate::joint::hinge::HINGE_PERP_SCALE).mul(perp_mag)),
                );
                let axis = load3::<W>(&self.axis);
                let g_a = load3::<W>(&self.g_a);
                let g_b = load3::<W>(&self.g_b);
                let eff = W::from_array(self.axial_mass);
                let cdot = (w_b - w_a).dot(axis);
                let old = W::from_array(self.friction_impulse);
                let next = old.sub(eff.mul(cdot)).max(max_f.neg()).min(max_f);
                let delta = has_fric.pick(next.sub(old), zero);
                self.friction_impulse = has_fric.pick(next, old).to_array();
                w_a = w_a - g_a * delta;
                w_b = w_b + g_b * delta;
            }
        }

        // 4. Point-to-point linear constraint (last so anchors stay tight).
        {
            let r_a = dq_a.rotate(load3::<W>(&self.r_a));
            let r_b = dq_b.rotate(load3::<W>(&self.r_b));
            let cdot = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
            let (bias, ms, is) = if push {
                let sep = (mv_b - mv_a) + (r_b - r_a) + load3::<W>(&self.delta_centre);
                (sep * soft_bias, soft_mass, soft_imp)
            } else {
                (Wide3::zero(), one, zero)
            };

            let sol = solve_point_w(m_a.add(m_b), i_a, i_b, r_a, r_b, cdot + bias);
            let old = load3::<W>(&self.linear_impulse);
            let delta = sol * ms.neg() - old * is;
            store3(&mut self.linear_impulse, old + delta);

            v_a = v_a - delta * m_a;
            w_a = w_a - i_a.mul_vec(r_a.cross(delta));
            v_b = v_b + delta * m_b;
            w_b = w_b + i_b.mul_vec(r_b.cross(delta));
        }

        (v_a, w_a, v_b, w_b)
    }

    pub fn prepare(joints: &[&Joint], bodies: &[Body], step: &Step) -> Self {
        let mut block = Self::default();
        let world = world_body();
        let cap = 0.99 * PI;
        for (lane, joint) in joints.iter().take(8).enumerate() {
            let a = if joint.bodies[0] == NONE {
                &world
            } else {
                &bodies[joint.bodies[0] as usize]
            };
            let b = if joint.bodies[1] == NONE {
                &world
            } else {
                &bodies[joint.bodies[1] as usize]
            };
            let c = Common::of_ends(a, b, joint, step);
            block.body_a[lane] = joint.bodies[0];
            block.body_b[lane] = joint.bodies[1];
            block.inv_m_a[lane] = c.inv_m_a.x;
            block.inv_m_b[lane] = c.inv_m_b.x;
            pack_sym(&c.inv_i_a, &mut block.inv_i_a, lane);
            pack_sym(&c.inv_i_b, &mut block.inv_i_b, lane);
            let qa = c.q_a.to_xyzw();
            let qb = c.q_b.to_xyzw();
            for k in 0..4 {
                block.q_a[k][lane] = qa[k];
                block.q_b[k][lane] = qb[k];
            }
            for k in 0..3 {
                block.r_a[k][lane] = c.r_a.to_array()[k];
                block.r_b[k][lane] = c.r_b.to_array()[k];
                block.delta_centre[k][lane] = c.delta_centre.to_array()[k];
            }
            block.soft_bias[lane] = c.soft.bias;
            block.least_turn[lane] = c.least_turn;
            block.soft_mass[lane] = c.soft.mass;
            block.soft_impulse[lane] = c.soft.impulse;

            if let JointKind::Hinge(h) = &joint.kind {
                let ax = crate::joint::quat_axis_x(c.q_a);
                let ga = c.inv_i_a * ax;
                let gb = c.inv_i_b * ax;
                (block.axial_k[lane], block.axial_mass[lane]) =
                    crate::joint::hinge::axial(ax, [ga, gb], c.least_turn);
                let mut q_b_pol = c.q_b;
                if c.q_a.dot(q_b_pol) < 0.0 {
                    q_b_pol = -q_b_pol;
                }
                let rel_q = c.q_a.conjugate() * q_b_pol;
                let (py, pz) = crate::joint::hinge::hinge_perp_axes(c.q_a, rel_q);
                for k in 0..3 {
                    block.axis[k][lane] = ax.to_array()[k];
                    block.g_a[k][lane] = ga.to_array()[k];
                    block.g_b[k][lane] = gb.to_array()[k];
                    block.perp_y[k][lane] = py.to_array()[k];
                    block.perp_z[k][lane] = pz.to_array()[k];
                }
                if let Some([low_raw, high_raw]) = h.limits {
                    let low = low_raw.clamp(-cap, cap);
                    let high = high_raw.clamp(-cap, cap);
                    block.lower[lane] = low;
                    block.upper[lane] = high;
                    let angle = crate::joint::twist_angle_x(rel_q);
                    block.position[lane] = angle;
                    let (near_low, near_high) = crate::joint::hinge::hinge_limit_mask(
                        angle,
                        [low, high],
                        a,
                        b,
                        ax,
                        0.0,
                        step.dt,
                    );
                    block.has_low[lane] = if near_low {
                        f32::from_bits(u32::MAX)
                    } else {
                        0.0
                    };
                    block.has_high[lane] = if near_high {
                        f32::from_bits(u32::MAX)
                    } else {
                        0.0
                    };
                    block.lower_impulse[lane] = if near_low { h.lower_impulse } else { 0.0 };
                    block.upper_impulse[lane] = if near_high { h.upper_impulse } else { 0.0 };
                }
                block.friction[lane] = h.friction;
                block.friction_impulse[lane] = if h.friction > 0.0 {
                    h.friction_impulse
                } else {
                    0.0
                };
                let lin = h.linear_impulse.to_array();
                for (dst, &val) in block.linear_impulse.iter_mut().zip(&lin) {
                    dst[lane] = val;
                }
                block.perp_impulse[0][lane] = h.perp_impulse[0];
                block.perp_impulse[1][lane] = h.perp_impulse[1];
            }
        }
        block
    }

    /// Writes accumulated impulses back to `joints` at `indices`.
    pub fn store_indexed(&self, indices: &[usize], joints: &mut [Joint]) {
        for (lane, &idx) in indices.iter().take(8).enumerate() {
            if let JointKind::Hinge(h) = &mut joints[idx].kind {
                h.linear_impulse = Vec3::new(
                    self.linear_impulse[0][lane],
                    self.linear_impulse[1][lane],
                    self.linear_impulse[2][lane],
                );
                h.perp_impulse = [self.perp_impulse[0][lane], self.perp_impulse[1][lane]];
                h.friction_impulse = self.friction_impulse[lane];
                h.lower_impulse = self.lower_impulse[lane];
                h.upper_impulse = self.upper_impulse[lane];
                h.axis = Vec3::new(self.axis[0][lane], self.axis[1][lane], self.axis[2][lane]);
                h.perp_y = Vec3::new(
                    self.perp_y[0][lane],
                    self.perp_y[1][lane],
                    self.perp_y[2][lane],
                );
                h.perp_z = Vec3::new(
                    self.perp_z[0][lane],
                    self.perp_z[1][lane],
                    self.perp_z[2][lane],
                );
            }
        }
    }
}

#[inline(always)]
fn warm_hinges_kernel<W: Wide>(blocks: &[HingeWide8], states: &mut [State]) {
    for b in blocks {
        let (v_a, w_a) = gather_vw::<W>(states, &b.body_a);
        let (v_b, w_b) = gather_vw::<W>(states, &b.body_b);
        let dq_a = gather_turn::<W>(states, &b.body_a);
        let dq_b = gather_turn::<W>(states, &b.body_b);
        let (v_a, w_a, v_b, w_b) = b.warm_step(v_a, w_a, v_b, w_b, dq_a, dq_b);
        scatter_vw(states, &b.body_a, v_a, w_a);
        scatter_vw(states, &b.body_b, v_b, w_b);
    }
}

#[inline(always)]
fn solve_hinges_kernel<W: Wide>(
    blocks: &mut [HingeWide8],
    states: &mut [State],
    per_h: f32,
    push: bool,
) {
    for b in blocks.iter_mut() {
        let (v_a, w_a) = gather_vw::<W>(states, &b.body_a);
        let (v_b, w_b) = gather_vw::<W>(states, &b.body_b);
        let (mv_a, dq_a) = gather_pose::<W>(states, &b.body_a);
        let (mv_b, dq_b) = gather_pose::<W>(states, &b.body_b);
        let (v_a, w_a, v_b, w_b) =
            b.solve_step(v_a, w_a, v_b, w_b, mv_a, dq_a, mv_b, dq_b, per_h, push);
        scatter_vw(states, &b.body_a, v_a, w_a);
        scatter_vw(states, &b.body_b, v_b, w_b);
    }
}

on_widest! {
    /// Warm-starts a slice of 8-wide Hinge joint blocks.
    pub fn warm_hinges_wide(blocks: &[HingeWide8], states: &mut [State]) = warm_hinges_kernel;
}
on_widest! {
    /// Solves a slice of 8-wide Hinge joint blocks.
    pub fn solve_hinges_wide(blocks: &mut [HingeWide8], states: &mut [State], per_h: f32, push: bool) = solve_hinges_kernel;
}

// ============================================================================
// SwingTwistWide8: eight swing-twist joints (elliptical cone + twist limits)
// ============================================================================

/// Prepared SoA block of up to 8 [`SwingTwist`] joints (elliptical cone + twist limits, no muscle
/// or motor, non-degenerate swing cone).
#[derive(Debug, Clone)]
#[repr(C, align(64))]
pub struct SwingTwistWide8 {
    pub body_a: [u32; 8],
    pub body_b: [u32; 8],
    inv_m_a: [f32; 8],
    inv_m_b: [f32; 8],
    inv_i_a: [[f32; 8]; 6],
    inv_i_b: [[f32; 8]; 6],
    r_a: [[f32; 8]; 3],
    r_b: [[f32; 8]; 3],
    q_a: [[f32; 8]; 4],
    q_b: [[f32; 8]; 4],
    delta_centre: [[f32; 8]; 3],
    soft_bias: [f32; 8],
    soft_mass: [f32; 8],
    soft_impulse: [f32; 8],
    sin_half_y: [f32; 8],
    sin_half_z: [f32; 8],
    twist_min: [f32; 8],
    twist_max: [f32; 8],
    friction: [f32; 8],
    /// [`Common::least_turn`].
    least_turn: [f32; 8],
    pub linear_impulse: [[f32; 8]; 3],
    pub swing_impulse: [f32; 8],
    pub cone_friction: [[f32; 8]; 3],
    pub relax_load: [f32; 8],
    pub twist_lower_impulse: [f32; 8],
    pub twist_upper_impulse: [f32; 8],
    swing_axis: [[f32; 8]; 3],
    twist_axis: [[f32; 8]; 3],
}

impl Default for SwingTwistWide8 {
    fn default() -> Self {
        Self {
            body_a: [NONE; 8],
            body_b: [NONE; 8],
            inv_m_a: [0.0; 8],
            inv_m_b: [0.0; 8],
            inv_i_a: [[0.0; 8]; 6],
            inv_i_b: [[0.0; 8]; 6],
            r_a: [[0.0; 8]; 3],
            r_b: [[0.0; 8]; 3],
            q_a: [[0.0; 8], [0.0; 8], [0.0; 8], [1.0; 8]],
            q_b: [[0.0; 8], [0.0; 8], [0.0; 8], [1.0; 8]],
            delta_centre: [[0.0; 8]; 3],
            soft_bias: [0.0; 8],
            soft_mass: [0.0; 8],
            soft_impulse: [0.0; 8],
            sin_half_y: [0.7; 8],
            sin_half_z: [0.7; 8],
            twist_min: [-PI; 8],
            twist_max: [PI; 8],
            friction: [0.0; 8],
            least_turn: [0.0; 8],
            linear_impulse: [[0.0; 8]; 3],
            swing_impulse: [0.0; 8],
            cone_friction: [[0.0; 8]; 3],
            relax_load: [0.0; 8],
            twist_lower_impulse: [0.0; 8],
            twist_upper_impulse: [0.0; 8],
            swing_axis: [[0.0; 8]; 3],
            twist_axis: [[1.0; 8], [0.0; 8], [0.0; 8]],
        }
    }
}

impl SwingTwistWide8 {
    pub fn eligible(joint: &Joint, a: &Body, b: &Body) -> bool {
        matches!(
            &joint.kind,
            JointKind::SwingTwist(st)
                if st.muscle.is_none()
                    && st.max_motor_torque == 0.0
                    && st.swing_y >= 0.02
                    && st.swing_z >= 0.02
                    && st.swing_y <= FREE_ANGLE
                    && st.swing_z <= FREE_ANGLE
                    && (st.twist[1] - st.twist[0]) >= 0.02
        ) && (a.flags & 7 == 0)
            && (b.flags & 7 == 0)
            && not_fixed_rotation(a, b)
    }

    /// Prepares up to 8 swing-twist joints by index (zero heap allocation).
    pub fn prepare_indexed(
        indices: &[usize],
        joints: &[Joint],
        bodies: &[Body],
        step: &Step,
    ) -> Self {
        let mut refs: [&Joint; 8] = [&joints[indices[0]]; 8];
        let count = indices.len().min(8);
        for (dst, &idx) in refs.iter_mut().zip(indices.iter().take(count)) {
            *dst = &joints[idx];
        }
        Self::prepare(&refs[..count], bodies, step)
    }

    /// Prepares a full 8-lane pack in place.
    pub(crate) fn prepare_eight(
        &mut self,
        joints: [&Joint; 8],
        bodies: &[Body],
        world: &Body,
        step: &Step,
    ) {
        for (lane, joint) in joints.into_iter().enumerate() {
            let a = if joint.bodies[0] == NONE {
                world
            } else {
                &bodies[joint.bodies[0] as usize]
            };
            let b = if joint.bodies[1] == NONE {
                world
            } else {
                &bodies[joint.bodies[1] as usize]
            };
            let c = Common::of_ends(a, b, joint, step);
            self.body_a[lane] = joint.bodies[0];
            self.body_b[lane] = joint.bodies[1];
            self.inv_m_a[lane] = c.inv_m_a.x;
            self.inv_m_b[lane] = c.inv_m_b.x;
            pack_sym(&c.inv_i_a, &mut self.inv_i_a, lane);
            pack_sym(&c.inv_i_b, &mut self.inv_i_b, lane);
            let qa = c.q_a.to_xyzw();
            let qb = c.q_b.to_xyzw();
            for k in 0..4 {
                self.q_a[k][lane] = qa[k];
                self.q_b[k][lane] = qb[k];
            }
            for k in 0..3 {
                self.r_a[k][lane] = c.r_a.to_array()[k];
                self.r_b[k][lane] = c.r_b.to_array()[k];
                self.delta_centre[k][lane] = c.delta_centre.to_array()[k];
            }
            self.soft_bias[lane] = c.soft.bias;
            self.least_turn[lane] = c.least_turn;
            self.soft_mass[lane] = c.soft.mass;
            self.soft_impulse[lane] = c.soft.impulse;

            if let JointKind::SwingTwist(st) = &joint.kind {
                self.sin_half_y[lane] = sin(0.5 * st.swing_y.clamp(0.0, PI));
                self.sin_half_z[lane] = sin(0.5 * st.swing_z.clamp(0.0, PI));
                self.twist_min[lane] = st.twist[0];
                self.twist_max[lane] = st.twist[1];
                self.friction[lane] = st.friction;
                let mut qb_pol = c.q_b;
                if c.q_a.dot(qb_pol) < 0.0 {
                    qb_pol = -qb_pol;
                }
                let rel_q = c.q_a.conjugate() * qb_pol;
                let (q_swing, _) = crate::joint::swing_twist::decompose_swing_twist_x(rel_q);
                let sw = q_swing.w.max(0.5);
                let twist_axis = c
                    .q_a
                    .rotate_vec(Vec3::new(1.0, q_swing.z / sw, -q_swing.y / sw));
                for k in 0..3 {
                    self.linear_impulse[k][lane] = st.linear_impulse.to_array()[k];
                    self.cone_friction[k][lane] = if st.friction > 0.0 {
                        st.cone_friction.to_array()[k]
                    } else {
                        0.0
                    };
                    self.swing_axis[k][lane] = st.swing_axis.to_array()[k];
                    self.twist_axis[k][lane] = twist_axis.to_array()[k];
                }
                self.swing_impulse[lane] = st.swing_impulse;
                self.relax_load[lane] = if st.friction > 0.0 {
                    st.relax_load
                } else {
                    0.0
                };
                self.twist_lower_impulse[lane] = st.twist_lower_impulse;
                self.twist_upper_impulse[lane] = st.twist_upper_impulse;
            }
        }
    }

    /// See [`Joint::weigh`].
    pub(crate) fn weigh(&mut self, lane: usize, inverses: [Option<Mat3>; 2]) {
        for (inverse, to) in inverses.iter().zip([&mut self.inv_i_a, &mut self.inv_i_b]) {
            if let Some(inverse) = inverse {
                pack_sym(inverse, to, lane);
            }
        }
    }

    /// Writes one lane's accumulated impulses and axes back to `joint`.
    pub(crate) fn store_lane(&self, lane: usize, joint: &mut Joint) {
        if let JointKind::SwingTwist(st) = &mut joint.kind {
            st.linear_impulse = Vec3::new(
                self.linear_impulse[0][lane],
                self.linear_impulse[1][lane],
                self.linear_impulse[2][lane],
            );
            st.swing_impulse = self.swing_impulse[lane];
            st.relax_load = self.relax_load[lane];
            st.cone_friction = Vec3::new(
                self.cone_friction[0][lane],
                self.cone_friction[1][lane],
                self.cone_friction[2][lane],
            );
            st.swing_lock_impulse = [0.0; 2];
            st.twist_lower_impulse = self.twist_lower_impulse[lane];
            st.twist_upper_impulse = self.twist_upper_impulse[lane];
            st.twist_lock_impulse = 0.0;
            st.muscle_impulse = Vec3::ZERO;
            st.motor_impulse = Vec3::ZERO;
            st.swing_axis = Vec3::new(
                self.swing_axis[0][lane],
                self.swing_axis[1][lane],
                self.swing_axis[2][lane],
            );
            st.twist_axis = Vec3::new(
                self.twist_axis[0][lane],
                self.twist_axis[1][lane],
                self.twist_axis[2][lane],
            );
        }
    }

    #[inline(always)]
    pub(crate) fn warm_step<W: Wide>(
        &self,
        v_a: Wide3<W>,
        w_a: Wide3<W>,
        v_b: Wide3<W>,
        w_b: Wide3<W>,
        dq_a: QuatW<W>,
        dq_b: QuatW<W>,
    ) -> (Wide3<W>, Wide3<W>, Wide3<W>, Wide3<W>) {
        let r_a = dq_a.rotate(load3::<W>(&self.r_a));
        let r_b = dq_b.rotate(load3::<W>(&self.r_b));
        let p = load3::<W>(&self.linear_impulse);
        let twist =
            W::from_array(self.twist_lower_impulse).sub(W::from_array(self.twist_upper_impulse));
        // Added up in the order of `SwingTwist::total_angular_impulse`, for the same bits.
        let ang = load3::<W>(&self.cone_friction)
            - load3::<W>(&self.swing_axis) * W::from_array(self.swing_impulse)
            + load3::<W>(&self.twist_axis) * twist;

        let m_a = W::from_array(self.inv_m_a);
        let m_b = W::from_array(self.inv_m_b);
        let i_a = SymW::<W>::load(&self.inv_i_a);
        let i_b = SymW::<W>::load(&self.inv_i_b);

        (
            v_a - p * m_a,
            w_a - i_a.mul_vec(r_a.cross(p) + ang),
            v_b + p * m_b,
            w_b + i_b.mul_vec(r_b.cross(p) + ang),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn solve_step<W: Wide>(
        &mut self,
        mut v_a: Wide3<W>,
        mut w_a: Wide3<W>,
        mut v_b: Wide3<W>,
        mut w_b: Wide3<W>,
        mv_a: Wide3<W>,
        dq_a: QuatW<W>,
        mv_b: Wide3<W>,
        dq_b: QuatW<W>,
        per_h: f32,
        push: bool,
    ) -> (Wide3<W>, Wide3<W>, Wide3<W>, Wide3<W>) {
        let zero = W::zero();
        let one = W::all(1.0);
        let inv_h = W::all(per_h);

        let m_a = W::from_array(self.inv_m_a);
        let m_b = W::from_array(self.inv_m_b);
        let i_a = SymW::<W>::load(&self.inv_i_a);
        let i_b = SymW::<W>::load(&self.inv_i_b);

        let soft_bias = W::from_array(self.soft_bias);
        let soft_mass = W::from_array(self.soft_mass);
        let soft_imp = W::from_array(self.soft_impulse);

        let quat_a = dq_a.mul(QuatW::<W>::load(&self.q_a));
        let quat_b_raw = dq_b.mul(QuatW::<W>::load(&self.q_b));
        let flip = quat_a.dot(quat_b_raw).less(zero);
        let quat_b = QuatW::pick(flip, quat_b_raw.neg(), quat_b_raw);
        let rel_q_raw = quat_a.conj().mul(quat_b);
        let rel_flip = rel_q_raw.w.less(zero);
        let rel_q = QuatW::pick(rel_flip, rel_q_raw.neg(), rel_q_raw);

        // Swing-twist decomposition: rel_q = q_swing * q_twist.
        let wx2 = rel_q.w.mul(rel_q.w).add(rel_q.x.mul(rel_q.x));
        let wx_ok = W::all(1e-12).less(wx2);
        let inv_wx = one.div(wx_ok.pick(wx2, one).sqrt());
        let q_twist = QuatW {
            x: wx_ok.pick(rel_q.x.mul(inv_wx), zero),
            y: zero,
            z: zero,
            w: wx_ok.pick(rel_q.w.mul(inv_wx), one),
        };
        let s_raw = rel_q.mul(q_twist.conj());
        let s_norm = s_raw
            .w
            .mul(s_raw.w)
            .add(s_raw.y.mul(s_raw.y))
            .add(s_raw.z.mul(s_raw.z))
            .sqrt();
        let inv_s = one.div(zero.less(s_norm).pick(s_norm, one));
        let sw = s_raw.w.mul(inv_s);
        let sy = s_raw.y.mul(inv_s);
        let sz = s_raw.z.mul(inv_s);
        let sw_neg = sw.less(zero);
        let q_swing = QuatW {
            x: zero,
            y: sw_neg.pick(sy.neg(), sy),
            z: sw_neg.pick(sz.neg(), sz),
            w: sw_neg.pick(sw.neg(), sw),
        };

        // 1. Twist limits about bone +X.
        {
            let t_min = W::from_array(self.twist_min);
            let t_max = W::from_array(self.twist_max);
            let has_low = W::all(-FREE_ANGLE).less(t_min);
            let has_hi = t_max.less(W::all(FREE_ANGLE));
            let has_twist = has_low.or(has_hi);

            let sw_clamped = q_swing.w.max(W::all(0.5));
            let twist_axis = quat_a.rotate(Wide3::new(
                one,
                q_swing.z.div(sw_clamped),
                q_swing.y.neg().div(sw_clamped),
            ));
            let prev_twist = load3::<W>(&self.twist_axis);
            store3(
                &mut self.twist_axis,
                Wide3::pick(has_twist, twist_axis, prev_twist),
            );
            let g_a = i_a.mul_vec(twist_axis);
            let g_b = i_b.mul_vec(twist_axis);
            let k = twist_axis.dot(g_a + g_b);
            let least = W::from_array(self.least_turn);
            let k_ok = least.less(k);
            let gives = least.mul(W::all(TURN_GIVES));
            let eff = k_ok.pick(one.div(k_ok.pick(k.add(gives), one)), zero);
            let twist_on = has_twist.and(k_ok);

            let twist_angle = twist_angle_x_w(q_twist);
            let mut cdot = (w_b - w_a).dot(twist_axis);
            let mut applied = zero;

            // Lower twist limit.
            {
                let c = twist_angle.sub(t_min);
                let pos = zero.less(c);
                let (bias, ms, is) = if push {
                    (
                        pos.pick(c.mul(inv_h), soft_bias.mul(c)),
                        pos.pick(one, soft_mass),
                        pos.pick(zero, soft_imp),
                    )
                } else {
                    (pos.pick(c.mul(inv_h), zero), one, zero)
                };
                let old = W::from_array(self.twist_lower_impulse);
                let delta = ms
                    .neg()
                    .mul(eff)
                    .mul(cdot.add(bias))
                    .sub(is.mul(old))
                    .max(old.neg());
                let on = has_low.and(k_ok);
                let next = on.pick(old.add(delta), zero);
                let step_d = on.pick(delta, zero);
                self.twist_lower_impulse = next.to_array();
                cdot = cdot.add(k.mul(step_d));
                applied = applied.add(step_d);
            }

            // Upper twist limit.
            {
                let c = t_max.sub(twist_angle);
                let pos = zero.less(c);
                let (bias, ms, is) = if push {
                    (
                        pos.pick(c.mul(inv_h), soft_bias.mul(c)),
                        pos.pick(one, soft_mass),
                        pos.pick(zero, soft_imp),
                    )
                } else {
                    (pos.pick(c.mul(inv_h), zero), one, zero)
                };
                let old = W::from_array(self.twist_upper_impulse);
                let delta = ms
                    .neg()
                    .mul(eff)
                    .mul(cdot.neg().add(bias))
                    .sub(is.mul(old))
                    .max(old.neg());
                let on = has_hi.and(k_ok);
                let next = on.pick(old.add(delta), zero);
                let step_d = on.pick(delta, zero);
                self.twist_upper_impulse = next.to_array();
                applied = applied.sub(step_d);
            }

            w_a = Wide3::pick(twist_on, w_a - g_a * applied, w_a);
            w_b = Wide3::pick(twist_on, w_b + g_b * applied, w_b);
        }

        // 2. Elliptical cone swing limit.
        {
            let a = W::from_array(self.sin_half_y);
            let bb = W::from_array(self.sin_half_z);
            let ny = q_swing.y.div(a);
            let nz = q_swing.z.div(bb);
            let r2 = ny.mul(ny).add(nz.mul(nz));
            let active = W::all(0.65).less(r2);

            if active.bits() != 0 {
                let outside = one.less(r2);
                let (ey, ez) = closest_on_ellipse_w(a, bb, q_swing.y, q_swing.z);
                let inv_r = one.div(r2.max(W::all(1e-6)).sqrt());
                let cy = outside.pick(ey, q_swing.y.mul(inv_r));
                let cz = outside.pick(ez, q_swing.z.mul(inv_r));
                let cw = one.sub(cy.mul(cy)).sub(cz.mul(cz)).max(zero).sqrt();
                let q_clamped = QuatW {
                    x: zero,
                    y: cy,
                    z: cz,
                    w: cw,
                };

                let dq = q_clamped.conj().mul(q_swing);
                let v = Wide3::new(dq.x, dq.y, dq.z);
                let v_len = v.dot(v).sqrt();
                let ang = W::all(2.0).mul(atan2_w(v_len, dq.w.abs()));
                let c = outside.pick(ang.neg(), ang);

                let valid_v = W::all(1e-7).less(v_len);
                let inv_v = one.div(valid_v.pick(v_len, one));
                let out_axis_ext = quat_a.mul(q_clamped).rotate(v * inv_v);

                let n_spec = Wide3::new(zero, cy.div(a.mul(a)), cz.div(bb.mul(bb)));
                let n_spec_len = n_spec.dot(n_spec).sqrt();
                let out_axis_int = quat_a.rotate(n_spec * one.div(n_spec_len.max(W::all(1e-6))));

                let swing_axis = Wide3::pick(outside, out_axis_ext, out_axis_int);
                let lane_on = active.and(valid_v);
                let prev_swing = load3::<W>(&self.swing_axis);
                store3(
                    &mut self.swing_axis,
                    Wide3::pick(
                        active,
                        Wide3::pick(valid_v, swing_axis, Wide3::zero()),
                        prev_swing,
                    ),
                );

                let g_a = i_a.mul_vec(swing_axis);
                let g_b = i_b.mul_vec(swing_axis);
                let k = swing_axis.dot(g_a + g_b);
                let least = W::from_array(self.least_turn);
                let k_ok = least.less(k);
                let gives = least.mul(W::all(TURN_GIVES));
                let eff = k_ok.pick(one.div(k_ok.pick(k.add(gives), one)), zero);
                let apply_on = lane_on.and(k_ok);

                let pos = zero.less(c);
                let (bias, ms, is) = if push {
                    (
                        pos.pick(c.mul(inv_h), soft_bias.mul(c)),
                        pos.pick(one, soft_mass),
                        pos.pick(zero, soft_imp),
                    )
                } else {
                    (pos.pick(c.mul(inv_h), zero), one, zero)
                };
                let cdot = (w_b - w_a).dot(swing_axis).neg();
                let old = W::from_array(self.swing_impulse);
                let delta = ms
                    .neg()
                    .mul(eff)
                    .mul(cdot.add(bias))
                    .sub(is.mul(old))
                    .max(old.neg());
                let next = apply_on.pick(old.add(delta), zero);
                self.swing_impulse = next.to_array();

                w_a = Wide3::pick(apply_on, w_a + g_a * delta, w_a);
                w_b = Wide3::pick(apply_on, w_b - g_b * delta, w_b);
            } else {
                self.swing_impulse = [0.0; 8];
            }
        }

        // 3. Passive socket + cone-wall dry Coulomb friction (before point constraint, push &
        // relax; uses post-relax load so Baumgarte impact spikes do not inflate friction).
        {
            let max_f = W::from_array(self.relax_load);
            let swing_imp = W::from_array(self.swing_impulse);
            let active_f = zero.less(max_f);
            let old = load3::<W>(&self.cone_friction);
            if active_f.bits() != 0 {
                let n = load3::<W>(&self.swing_axis);
                let on_cone = zero.less(swing_imp).and(W::all(0.5).less(n.dot(n)));
                let w_raw = w_b - w_a;
                let w_rel = Wide3::pick(on_cone, w_raw - n * w_raw.dot(n), w_raw);
                let d = solve_sym3_w(i_a.add(i_b), w_rel) * W::all(-1.0);
                let f_raw = old + d;
                let f_proj = Wide3::pick(on_cone, f_raw - n * f_raw.dot(n), f_raw);
                let len_sq = f_proj.dot(f_proj);
                let clamp = max_f.mul(max_f).less(len_sq);
                let scale = max_f.div(clamp.pick(len_sq, one).sqrt());
                let f_clamped = Wide3::pick(clamp, f_proj * scale, f_proj);
                let new_f = Wide3::pick(active_f, f_clamped, Wide3::zero());
                let delta = new_f - old;
                store3(&mut self.cone_friction, new_f);
                w_a = w_a - i_a.mul_vec(delta);
                w_b = w_b + i_b.mul_vec(delta);
            } else if zero.less(old.dot(old)).bits() != 0 {
                self.cone_friction = [[0.0; 8]; 3];
                w_a = w_a + i_a.mul_vec(old);
                w_b = w_b - i_b.mul_vec(old);
            }
        }

        // 4. Point-to-point linear constraint (last so anchors stay tight).
        {
            let r_a = dq_a.rotate(load3::<W>(&self.r_a));
            let r_b = dq_b.rotate(load3::<W>(&self.r_b));
            let cdot = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
            let (bias, ms, is) = if push {
                let sep = (mv_b - mv_a) + (r_b - r_a) + load3::<W>(&self.delta_centre);
                (sep * soft_bias, soft_mass, soft_imp)
            } else {
                (Wide3::zero(), one, zero)
            };

            let sol = solve_point_w(m_a.add(m_b), i_a, i_b, r_a, r_b, cdot + bias);
            let old = load3::<W>(&self.linear_impulse);
            let delta = sol * ms.neg() - old * is;
            let next_lin = old + delta;
            store3(&mut self.linear_impulse, next_lin);
            if !push {
                let fric = W::from_array(self.friction);
                let lin_mag = next_lin.dot(next_lin).sqrt();
                let swing_imp = W::from_array(self.swing_impulse);
                self.relax_load =
                    fric.mul(swing_imp.add(
                        W::all(crate::joint::swing_twist::SOCKET_BEARING_RADIUS).mul(lin_mag),
                    ))
                    .to_array();
            }

            v_a = v_a - delta * m_a;
            w_a = w_a - i_a.mul_vec(r_a.cross(delta));
            v_b = v_b + delta * m_b;
            w_b = w_b + i_b.mul_vec(r_b.cross(delta));
        }

        (v_a, w_a, v_b, w_b)
    }

    pub fn prepare(joints: &[&Joint], bodies: &[Body], step: &Step) -> Self {
        let mut block = Self::default();
        let world = world_body();
        for (lane, joint) in joints.iter().take(8).enumerate() {
            let a = if joint.bodies[0] == NONE {
                &world
            } else {
                &bodies[joint.bodies[0] as usize]
            };
            let b = if joint.bodies[1] == NONE {
                &world
            } else {
                &bodies[joint.bodies[1] as usize]
            };
            let c = Common::of_ends(a, b, joint, step);
            block.body_a[lane] = joint.bodies[0];
            block.body_b[lane] = joint.bodies[1];
            block.inv_m_a[lane] = c.inv_m_a.x;
            block.inv_m_b[lane] = c.inv_m_b.x;
            pack_sym(&c.inv_i_a, &mut block.inv_i_a, lane);
            pack_sym(&c.inv_i_b, &mut block.inv_i_b, lane);
            let qa = c.q_a.to_xyzw();
            let qb = c.q_b.to_xyzw();
            for k in 0..4 {
                block.q_a[k][lane] = qa[k];
                block.q_b[k][lane] = qb[k];
            }
            for k in 0..3 {
                block.r_a[k][lane] = c.r_a.to_array()[k];
                block.r_b[k][lane] = c.r_b.to_array()[k];
                block.delta_centre[k][lane] = c.delta_centre.to_array()[k];
            }
            block.soft_bias[lane] = c.soft.bias;
            block.least_turn[lane] = c.least_turn;
            block.soft_mass[lane] = c.soft.mass;
            block.soft_impulse[lane] = c.soft.impulse;

            if let JointKind::SwingTwist(st) = &joint.kind {
                block.sin_half_y[lane] = sin(0.5 * st.swing_y.clamp(0.0, PI));
                block.sin_half_z[lane] = sin(0.5 * st.swing_z.clamp(0.0, PI));
                block.twist_min[lane] = st.twist[0];
                block.twist_max[lane] = st.twist[1];
                block.friction[lane] = st.friction;
                for k in 0..3 {
                    block.linear_impulse[k][lane] = st.linear_impulse.to_array()[k];
                    block.cone_friction[k][lane] = if st.friction > 0.0 {
                        st.cone_friction.to_array()[k]
                    } else {
                        0.0
                    };
                    block.swing_axis[k][lane] = st.swing_axis.to_array()[k];
                    block.twist_axis[k][lane] = st.twist_axis.to_array()[k];
                }
                block.swing_impulse[lane] = st.swing_impulse;
                block.relax_load[lane] = if st.friction > 0.0 {
                    st.relax_load
                } else {
                    0.0
                };
                block.twist_lower_impulse[lane] = st.twist_lower_impulse;
                block.twist_upper_impulse[lane] = st.twist_upper_impulse;
            }
        }
        block
    }

    /// Writes accumulated impulses back to `joints` at `indices`.
    pub fn store_indexed(&self, indices: &[usize], joints: &mut [Joint]) {
        for (lane, &idx) in indices.iter().take(8).enumerate() {
            if let JointKind::SwingTwist(st) = &mut joints[idx].kind {
                st.linear_impulse = Vec3::new(
                    self.linear_impulse[0][lane],
                    self.linear_impulse[1][lane],
                    self.linear_impulse[2][lane],
                );
                st.swing_impulse = self.swing_impulse[lane];
                st.cone_friction = Vec3::new(
                    self.cone_friction[0][lane],
                    self.cone_friction[1][lane],
                    self.cone_friction[2][lane],
                );
                st.twist_lower_impulse = self.twist_lower_impulse[lane];
                st.twist_upper_impulse = self.twist_upper_impulse[lane];
                st.swing_axis = Vec3::new(
                    self.swing_axis[0][lane],
                    self.swing_axis[1][lane],
                    self.swing_axis[2][lane],
                );
                st.twist_axis = Vec3::new(
                    self.twist_axis[0][lane],
                    self.twist_axis[1][lane],
                    self.twist_axis[2][lane],
                );
            }
        }
    }
}

#[inline(always)]
fn warm_swing_twists_kernel<W: Wide>(blocks: &[SwingTwistWide8], states: &mut [State]) {
    for b in blocks {
        let (v_a, w_a) = gather_vw::<W>(states, &b.body_a);
        let (v_b, w_b) = gather_vw::<W>(states, &b.body_b);
        let dq_a = gather_turn::<W>(states, &b.body_a);
        let dq_b = gather_turn::<W>(states, &b.body_b);
        let (v_a, w_a, v_b, w_b) = b.warm_step(v_a, w_a, v_b, w_b, dq_a, dq_b);
        scatter_vw(states, &b.body_a, v_a, w_a);
        scatter_vw(states, &b.body_b, v_b, w_b);
    }
}

#[inline(always)]
fn solve_swing_twists_kernel<W: Wide>(
    blocks: &mut [SwingTwistWide8],
    states: &mut [State],
    per_h: f32,
    push: bool,
) {
    for b in blocks.iter_mut() {
        let (v_a, w_a) = gather_vw::<W>(states, &b.body_a);
        let (v_b, w_b) = gather_vw::<W>(states, &b.body_b);
        let (mv_a, dq_a) = gather_pose::<W>(states, &b.body_a);
        let (mv_b, dq_b) = gather_pose::<W>(states, &b.body_b);
        let (v_a, w_a, v_b, w_b) =
            b.solve_step(v_a, w_a, v_b, w_b, mv_a, dq_a, mv_b, dq_b, per_h, push);
        scatter_vw(states, &b.body_a, v_a, w_a);
        scatter_vw(states, &b.body_b, v_b, w_b);
    }
}

on_widest! {
    /// Warm-starts a slice of 8-wide SwingTwist joint blocks.
    pub fn warm_swing_twists_wide(blocks: &[SwingTwistWide8], states: &mut [State]) = warm_swing_twists_kernel;
}
on_widest! {
    /// Solves a slice of 8-wide SwingTwist joint blocks.
    pub fn solve_swing_twists_wide(blocks: &mut [SwingTwistWide8], states: &mut [State], per_h: f32, push: bool) = solve_swing_twists_kernel;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::Kind;
    use crate::joint::SwingTwist;
    use crate::math::{Pose, Quat, outside, quat_from_axis_angle, unit};
    use crate::simd::Plain;

    fn dyn_body(mass: f32, pos: Vec3, turn: Quat, vel: Vec3, spin: Vec3) -> Body {
        let diag = Vec3::new(0.2 * mass, 0.05 * mass, 0.2 * mass);
        let li = Mat3::from_diagonal(diag);
        let linv = Mat3::from_diagonal(Vec3::new(1.0 / diag.x, 1.0 / diag.y, 1.0 / diag.z));
        let mut b = world_body();
        b.kind = Kind::Dynamic;
        b.flags = flag::DYNAMIC;
        b.pose = Pose::new(pos, turn);
        b.centre = pos;
        b.velocity = vel;
        b.spin = spin;
        b.inverse_mass = 1.0 / mass;
        b.local_inertia = li;
        b.local_inverse_inertia = linv;
        b.inverse_inertia = outside(turn, &linv);
        b
    }

    fn make_states(bodies: &[Body]) -> Vec<State> {
        bodies
            .iter()
            .map(|b| State {
                velocity: b.velocity,
                inverse_mass: b.inverse_mass,
                spin: b.spin,
                flags: b.flags,
                moved: Vec3::new(0.01, -0.02, 0.005),
                spare: 0.0,
                turned: unit(quat_from_axis_angle(
                    Vec3::new(1.0, 2.0, -1.0).normalize(),
                    0.05,
                ))
                .to_xyzw(),
            })
            .collect()
    }

    /// Matrices that give nothing in none, one, two or all directions, along the axes or anyhow.
    #[test]
    fn what_hardly_moves_is_solved_alike_and_never_pushed_hard() {
        let mut dice = 1u32;
        let mut side = || {
            dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (dice >> 8) as f32 / (1 << 23) as f32 - 1.0
        };
        for round in 0..400 {
            let all: [(Mat3, Vec3); 8] = std::array::from_fn(|lane| {
                let turn = Quat::new(side(), side(), side(), side() + 1.1).normalize();
                let turn = if lane % 2 == 0 { Quat::IDENTITY } else { turn };
                let heavy = [0, 1, 2].map(|axis| {
                    if (round + lane) >> axis & 1 == 0 {
                        0.0
                    } else {
                        10f32.powf(4.0 * side() - 3.0 * (round % 3) as f32)
                    }
                });
                let k = outside(turn, &Mat3::from_diagonal(Vec3::from_array(heavy)));
                // What rounding leaves.
                let same = |a: f32, b: f32| if lane % 4 == 3 { a } else { b };
                let [x, y, z] = k.cols;
                let k = Mat3::from_cols(
                    x,
                    Vec3::new(x.y, y.y, same(y.z, z.y)),
                    Vec3::new(x.z, same(y.z, z.y), z.z),
                );
                (k, k * Vec3::new(side(), side(), side()))
            });
            let sym = |i: usize| match i {
                0..3 => all.map(|(k, _)| k.cols[i].to_array()[i]),
                3 => all.map(|(k, _)| k.cols[0].y),
                4 => all.map(|(k, _)| k.cols[0].z),
                _ => all.map(|(k, _)| k.cols[1].z),
            };
            let k = SymW::<Plain>::load(&std::array::from_fn(sym));
            let b = [0, 1, 2].map(|i| all.map(|(_, b)| b.to_array()[i]));
            let wide = solve_sym3_w(k, Wide3::from_arrays(&b)).to_arrays();
            let (p, q) = solve2_w(
                k.xx,
                k.xy,
                k.yy,
                Plain::from_array(b[0]),
                Plain::from_array(b[1]),
            );
            let (p, q) = (p.to_array(), q.to_array());
            for (lane, (k, b)) in all.iter().enumerate() {
                let one = crate::joint::swing_twist::solve_sym3_scalar(k, *b);
                assert_eq!(one.to_array(), wide.map(|v| v[lane]), "{k:?} {b:?}");
                let pair = crate::math::solve2(k.cols[0].x, k.cols[0].y, k.cols[1].y, [b.x, b.y]);
                assert_eq!(pair, [p[lane], q[lane]], "{k:?} {b:?}");
                // It came from something of length two at most, but another may do the same.
                assert!(one.length() < 1e3, "{k:?} {b:?}: {one:?}");
                let left = *k * one - *b;
                let most = k.cols[0].x + k.cols[1].y + k.cols[2].z;
                assert!(
                    left.length() <= 0.01 * most,
                    "{k:?} {b:?}: {left:?} is left"
                );
            }
        }
    }

    #[test]
    fn wide_ball_hinge_and_swing_twist_match_scalar_and_plain_bits() {
        let step = Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -9.81, 0.0));
        let mut bodies = Vec::new();
        for i in 0..16 {
            let t = i as f32 * 0.23;
            let q = unit(quat_from_axis_angle(
                Vec3::new(1.0, 0.5 + 0.1 * t, -0.3).normalize(),
                0.6 + 0.15 * (i % 5) as f32,
            ));
            bodies.push(dyn_body(
                2.0 + (i % 3) as f32,
                Vec3::new(i as f32 * 0.5, 1.0, 0.1 * t),
                q,
                Vec3::new(0.3 * t, -1.2, 0.4),
                Vec3::new(1.1, -0.7, 0.9),
            ));
        }

        // Test Ball, Hinge (with limits), and SwingTwist (elliptical cone + twist limits).
        let kinds: Vec<(&str, Vec<Joint>)> = vec![
            (
                "ball",
                (0..8)
                    .map(|i| {
                        Joint::new(
                            [(2 * i) as u32, (2 * i + 1) as u32],
                            [
                                Pose::new(Vec3::new(0.2, 0.1, 0.0), Quat::IDENTITY),
                                Pose::new(Vec3::new(-0.2, -0.1, 0.0), Quat::IDENTITY),
                            ],
                            JointKind::Ball(Ball::new()),
                        )
                        .unwrap()
                    })
                    .collect(),
            ),
            (
                "hinge",
                (0..8)
                    .map(|i| {
                        let mut h = Hinge::new();
                        h.limits = Some([-0.3, 0.4]);
                        Joint::new(
                            [(2 * i) as u32, (2 * i + 1) as u32],
                            [
                                Pose::new(Vec3::new(0.2, 0.0, 0.0), Quat::IDENTITY),
                                Pose::new(Vec3::new(-0.2, 0.0, 0.0), Quat::IDENTITY),
                            ],
                            JointKind::Hinge(h),
                        )
                        .unwrap()
                    })
                    .collect(),
            ),
            (
                "swing_twist",
                (0..8)
                    .map(|i| {
                        Joint::new(
                            [(2 * i) as u32, (2 * i + 1) as u32],
                            [
                                Pose::new(Vec3::new(0.2, 0.0, 0.0), Quat::IDENTITY),
                                Pose::new(Vec3::new(-0.2, 0.0, 0.0), Quat::IDENTITY),
                            ],
                            JointKind::SwingTwist(SwingTwist::elliptical(0.5, 0.35, [-0.25, 0.25])),
                        )
                        .unwrap()
                    })
                    .collect(),
            ),
        ];

        for (name, mut scalar_joints) in kinds {
            let mut s_scalar = make_states(&bodies);
            for j in &mut scalar_joints {
                let (a, b) = (j.bodies[0] as usize, j.bodies[1] as usize);
                j.prepare(&bodies[a], &bodies[b], &step);
            }
            for push in [true, false] {
                for j in &mut scalar_joints {
                    let (a, b) = (j.bodies[0] as usize, j.bodies[1] as usize);
                    let (left, right) = s_scalar.split_at_mut(b);
                    j.solve(&mut left[a], &mut right[0], &step, push);
                }
            }

            // Wide (widest CPU path) vs Plain (exact bit equality!) and vs scalar (approx equality).
            let refs: Vec<&Joint> = scalar_joints.iter().collect();
            let mut s_wide = make_states(&bodies);
            let mut s_plain = make_states(&bodies);
            match name {
                "ball" => {
                    let mut b_w = vec![BallWide8::prepare(&refs, &bodies, &step)];
                    let mut b_p = b_w.clone();
                    // Zero impulses before comparing from fresh state.
                    b_w[0].linear_impulse = [[0.0; 8]; 3];
                    b_p[0].linear_impulse = [[0.0; 8]; 3];
                    for push in [true, false] {
                        solve_balls_wide(&mut b_w, &mut s_wide, push);
                        solve_balls_kernel::<Plain>(&mut b_p, &mut s_plain, push);
                    }
                    assert_eq!(b_w[0].linear_impulse, b_p[0].linear_impulse);
                }
                "hinge" => {
                    let mut b_w = vec![HingeWide8::prepare(&refs, &bodies, &step)];
                    let mut b_p = b_w.clone();
                    b_w[0].linear_impulse = [[0.0; 8]; 3];
                    b_w[0].perp_impulse = [[0.0; 8]; 2];
                    b_w[0].friction_impulse = [0.0; 8];
                    b_w[0].lower_impulse = [0.0; 8];
                    b_w[0].upper_impulse = [0.0; 8];
                    b_p[0] = b_w[0].clone();
                    for push in [true, false] {
                        solve_hinges_wide(&mut b_w, &mut s_wide, step.per_h, push);
                        solve_hinges_kernel::<Plain>(&mut b_p, &mut s_plain, step.per_h, push);
                    }
                    assert_eq!(b_w[0].linear_impulse, b_p[0].linear_impulse);
                    assert_eq!(b_w[0].perp_impulse, b_p[0].perp_impulse);
                }
                _ => {
                    let mut b_w = vec![SwingTwistWide8::prepare(&refs, &bodies, &step)];
                    let mut b_p = b_w.clone();
                    b_w[0].linear_impulse = [[0.0; 8]; 3];
                    b_w[0].swing_impulse = [0.0; 8];
                    b_w[0].cone_friction = [[0.0; 8]; 3];
                    b_w[0].relax_load = [0.0; 8];
                    b_w[0].twist_lower_impulse = [0.0; 8];
                    b_w[0].twist_upper_impulse = [0.0; 8];
                    b_p[0] = b_w[0].clone();
                    for push in [true, false] {
                        solve_swing_twists_wide(&mut b_w, &mut s_wide, step.per_h, push);
                        solve_swing_twists_kernel::<Plain>(
                            &mut b_p,
                            &mut s_plain,
                            step.per_h,
                            push,
                        );
                    }
                    assert_eq!(b_w[0].linear_impulse, b_p[0].linear_impulse);
                    assert_eq!(b_w[0].swing_impulse, b_p[0].swing_impulse);
                }
            }

            // Bit-identical between Plain and widest (AVX2/SSE2).
            for (sw, sp) in s_wide.iter().zip(&s_plain) {
                assert_eq!(sw.velocity.x.to_bits(), sp.velocity.x.to_bits(), "{name}");
                assert_eq!(sw.velocity.y.to_bits(), sp.velocity.y.to_bits(), "{name}");
                assert_eq!(sw.velocity.z.to_bits(), sp.velocity.z.to_bits(), "{name}");
                assert_eq!(sw.spin.x.to_bits(), sp.spin.x.to_bits(), "{name}");
                assert_eq!(sw.spin.y.to_bits(), sp.spin.y.to_bits(), "{name}");
                assert_eq!(sw.spin.z.to_bits(), sp.spin.z.to_bits(), "{name}");
            }

            // Bit-identical to scalar reference as well, so wide vs leftover scalar never
            // depends on which joints landed in an 8-wide pack!
            for (i, (sw, ss)) in s_wide.iter().zip(&s_scalar).enumerate() {
                assert_eq!(
                    sw.velocity.x.to_bits(),
                    ss.velocity.x.to_bits(),
                    "{name}[{i}] vx {} vs {}",
                    sw.velocity.x,
                    ss.velocity.x
                );
                assert_eq!(
                    sw.velocity.y.to_bits(),
                    ss.velocity.y.to_bits(),
                    "{name}[{i}] vy {} vs {}",
                    sw.velocity.y,
                    ss.velocity.y
                );
                assert_eq!(
                    sw.velocity.z.to_bits(),
                    ss.velocity.z.to_bits(),
                    "{name}[{i}] vz {} vs {}",
                    sw.velocity.z,
                    ss.velocity.z
                );
                assert_eq!(
                    sw.spin.x.to_bits(),
                    ss.spin.x.to_bits(),
                    "{name}[{i}] wx {} vs {}",
                    sw.spin.x,
                    ss.spin.x
                );
                assert_eq!(
                    sw.spin.y.to_bits(),
                    ss.spin.y.to_bits(),
                    "{name}[{i}] wy {} vs {}",
                    sw.spin.y,
                    ss.spin.y
                );
                assert_eq!(
                    sw.spin.z.to_bits(),
                    ss.spin.z.to_bits(),
                    "{name}[{i}] wz {} vs {}",
                    sw.spin.z,
                    ss.spin.z
                );
            }
        }
    }

    /// Friction, cone and twist all push at once, which few joints do for long.
    #[test]
    fn warm_swing_twists_match_scalar_bits() {
        let step = Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -9.81, 0.0));
        let bodies: Vec<Body> = (0..16)
            .map(|i| {
                let t = i as f32 * 0.37;
                let axis = Vec3::new(1.0, 0.5 + t, -0.3).normalize();
                let turn = unit(quat_from_axis_angle(axis, 0.2 + 0.05 * t));
                let spin = Vec3::new(1.1, -0.7 * t, 0.9);
                dyn_body(2.0 + t, Vec3::new(t, 1.0, 0.1), turn, Vec3::ZERO, spin)
            })
            .collect();
        let mut joints: Vec<Joint> = (0..8)
            .map(|i| {
                let t = 0.1 + i as f32 * 0.29;
                let mut kind = SwingTwist::elliptical(0.5, 0.35, [-0.25, 0.25]);
                kind.linear_impulse = Vec3::new(t, 1.7, -0.3 * t);
                kind.cone_friction = Vec3::new(0.013 * t, -0.021, 0.007);
                kind.swing_axis = Vec3::new(0.3, t, -0.6).normalize();
                kind.swing_impulse = 0.31 * t;
                kind.twist_lower_impulse = 0.17 + 0.03 * t;
                let frames = [0.2, -0.2].map(|x| Pose::new(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY));
                Joint::new([2 * i, 2 * i + 1], frames, JointKind::SwingTwist(kind)).unwrap()
            })
            .collect();
        let mut one = make_states(&bodies);
        let mut many = one.clone();
        let mut wide = SwingTwistWide8::default();
        let ids = std::array::from_fn(|i| i as u32);
        wide.prepare_eight(
            ids.map(|id| &joints[id as usize]),
            &bodies,
            &world_body(),
            &step,
        );
        warm_swing_twists_wide(&[wide], &mut many);
        for (joint, pair) in joints.iter_mut().zip(one.as_chunks_mut::<2>().0) {
            let [a, b] = joint.bodies.map(|b| &bodies[b as usize]);
            joint.prepare(a, b, &step);
            let [a, b] = pair;
            joint.warm(a, b);
        }
        for (one, many) in one.iter().zip(&many) {
            for (one, many) in [(one.velocity, many.velocity), (one.spin, many.spin)] {
                assert_eq!(
                    one.to_array().map(f32::to_bits),
                    many.to_array().map(f32::to_bits)
                );
            }
        }
    }
}
