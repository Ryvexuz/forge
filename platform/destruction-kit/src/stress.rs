//! Whether the joints between pieces can carry their weight.
//!
//! Each piece is a rigid block and each shared face an elastic joint with the
//! stiffness of that area. Solving for how far the blocks give under gravity
//! gives the force and bending moment in every joint. Where a structure is
//! statically determinate, as a cantilever is, those are exact whatever the
//! stiffness; elsewhere they are shared out by stiffness.

use foundation::vec::DVec3;

pub(crate) struct Node {
    /// Centre of mass.
    pub at: DVec3,
    /// Weight, in newtons.
    pub load: DVec3,
    pub fixed: bool,
}

pub(crate) struct Joint {
    pub a: usize,
    pub b: usize,
    /// Middle of the shared face.
    pub at: DVec3,
    /// From `a` to `b`.
    pub normal: DVec3,
    pub area: f64,
}

/// Displacement and turn of one block.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Six {
    u: DVec3,
    t: DVec3,
}

struct Lattice<'a> {
    nodes: &'a [Node],
    joints: &'a [Joint],
    /// Stiffness against sliding apart and against turning, per joint.
    stiffness: Vec<(f64, f64)>,
}

impl Lattice<'_> {
    /// The force and moment each joint carries at displacements `x`, as they
    /// act on block `a`.
    fn carried(&self, x: &[Six], i: usize) -> (DVec3, DVec3) {
        let joint = &self.joints[i];
        let (kt, kr) = self.stiffness[i];
        let at = |n: usize| x[n].u + x[n].t.cross(joint.at - self.nodes[n].at);
        (
            (at(joint.b) - at(joint.a)) * kt,
            (x[joint.b].t - x[joint.a].t) * kr,
        )
    }

    /// The loads that would hold the blocks at `x`.
    fn apply(&self, x: &[Six], out: &mut [Six]) {
        out.fill(Six::default());
        for (i, joint) in self.joints.iter().enumerate() {
            let (force, moment) = self.carried(x, i);
            for (n, sign) in [(joint.a, -1.0), (joint.b, 1.0)] {
                let arm = joint.at - self.nodes[n].at;
                out[n].u += force * sign;
                out[n].t += (arm.cross(force) + moment) * sign;
            }
        }
        for (value, node) in out.iter_mut().zip(self.nodes) {
            if node.fixed {
                *value = Six::default();
            }
        }
    }

    /// The inverse of each block's own 6 × 6 stiffness, to speed the solver.
    fn blocks(&self) -> Vec<[[f64; 6]; 6]> {
        let mut blocks = vec![[[0.0_f64; 6]; 6]; self.nodes.len()];
        for (joint, &(kt, kr)) in self.joints.iter().zip(&self.stiffness) {
            for n in [joint.a, joint.b] {
                let r = joint.at - self.nodes[n].at;
                // Movement of the joint per unit of the block's six: u + t × r.
                let jacobian = [
                    [1.0, 0.0, 0.0, 0.0, r.z, -r.y],
                    [0.0, 1.0, 0.0, -r.z, 0.0, r.x],
                    [0.0, 0.0, 1.0, r.y, -r.x, 0.0],
                ];
                for i in 0..6 {
                    for j in 0..6 {
                        for row in &jacobian {
                            blocks[n][i][j] += kt * row[i] * row[j];
                        }
                    }
                }
                for (i, row) in blocks[n].iter_mut().enumerate().skip(3) {
                    row[i] += kr;
                }
            }
        }
        blocks.into_iter().map(invert).collect()
    }
}

/// Inverse of a symmetric positive matrix; the identity for an all-zero one.
fn invert(m: [[f64; 6]; 6]) -> [[f64; 6]; 6] {
    let mut identity = [[0.0; 6]; 6];
    for (i, row) in identity.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    let mut a = m;
    let mut out = identity;
    for column in 0..6 {
        let pivot = a[column][column];
        if pivot <= 0.0 {
            return identity;
        }
        for j in 0..6 {
            a[column][j] /= pivot;
            out[column][j] /= pivot;
        }
        for row in 0..6 {
            if row != column {
                let factor = a[row][column];
                for j in 0..6 {
                    a[row][j] -= factor * a[column][j];
                    out[row][j] -= factor * out[column][j];
                }
            }
        }
    }
    out
}

fn dot(a: &[Six], b: &[Six]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| a.u.dot(b.u) + a.t.dot(b.t))
        .sum()
}

/// Conjugate gradients, from the guess in `x` to the answer in `x`.
fn solve(lattice: &Lattice, x: &mut [Six]) {
    let count = lattice.nodes.len();
    let load: Vec<Six> = lattice
        .nodes
        .iter()
        .map(|n| Six {
            u: if n.fixed { DVec3::ZERO } else { n.load },
            t: DVec3::ZERO,
        })
        .collect();
    let blocks = lattice.blocks();
    let precondition = |r: &[Six], z: &mut [Six]| {
        for ((z, r), block) in z.iter_mut().zip(r).zip(&blocks) {
            let v = [r.u.x, r.u.y, r.u.z, r.t.x, r.t.y, r.t.z];
            let s: [f64; 6] = std::array::from_fn(|i| (0..6).map(|j| block[i][j] * v[j]).sum());
            z.u = DVec3::new(s[0], s[1], s[2]);
            z.t = DVec3::new(s[3], s[4], s[5]);
        }
    };
    let mut q = vec![Six::default(); count];
    lattice.apply(x, &mut q);
    let mut r = load.clone();
    for (r, q) in r.iter_mut().zip(&q) {
        r.u -= q.u;
        r.t -= q.t;
    }
    let mut z = vec![Six::default(); count];
    precondition(&r, &mut z);
    let mut p = z.clone();
    let mut rz = dot(&r, &z);
    // Joint forces then balance the weights to a millionth.
    let small = 1e-12 * dot(&load, &load);
    for _ in 0..24 * count + 100 {
        if dot(&r, &r) <= small {
            break;
        }
        lattice.apply(&p, &mut q);
        let pq = dot(&p, &q);
        if pq <= 0.0 {
            break;
        }
        let step = rz / pq;
        for i in 0..count {
            x[i].u += p[i].u * step;
            x[i].t += p[i].t * step;
            r[i].u -= q[i].u * step;
            r[i].t -= q[i].t * step;
        }
        precondition(&r, &mut z);
        let next = dot(&r, &z);
        let carry = next / rz;
        rz = next;
        for i in 0..count {
            p[i].u = z[i].u + p[i].u * carry;
            p[i].t = z[i].t + p[i].t * carry;
        }
    }
}

/// How loaded each joint is: 1 is at its limit. `tension` and `shear` are the
/// stresses it can bear, in pascals. Pressing together never breaks it. `give`
/// is how far each block gave last time, and is left at how far it gives now.
pub(crate) fn loading(
    nodes: &[Node],
    joints: &[Joint],
    give: &mut [Six],
    tension: f64,
    shear: f64,
) -> Vec<f64> {
    let stiffness = joints
        .iter()
        .map(|j| {
            let length = (nodes[j.b].at - nodes[j.a].at).length().max(j.area.sqrt());
            // A square face of this area: second moment area² / 12.
            (j.area / length, j.area * j.area / 12.0 / length)
        })
        .collect();
    let lattice = Lattice {
        nodes,
        joints,
        stiffness,
    };
    solve(&lattice, give);
    joints
        .iter()
        .enumerate()
        .map(|(i, joint)| {
            let (force, moment) = lattice.carried(give, i);
            let side = joint.area.sqrt();
            let along = force.dot(joint.normal);
            let across = (force - joint.normal * along).length();
            let twist = moment.dot(joint.normal);
            let bend = (moment - joint.normal * twist).length();
            // At the fibre furthest into tension, and the torsion of a square.
            let pull = along / joint.area + 6.0 * bend / (side * joint.area);
            let slide = across / joint.area + 4.8 * twist.abs() / (side * joint.area);
            (pull / tension).max(slide / shear).max(0.0)
        })
        .collect()
}
