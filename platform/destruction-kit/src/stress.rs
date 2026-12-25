//! Whether the joints between pieces can carry their weight.
//!
//! Each piece is a rigid block and each shared face an elastic joint with the
//! stiffness of that area. Solving for how far the blocks give under gravity
//! gives the force and bending moment in every joint. Where a structure is
//! statically determinate, as a cantilever is, those are exact whatever the
//! stiffness; elsewhere they are shared out by stiffness.
//!
//! The solver is conjugate gradients. A [`Check`] can stop and resume it, its
//! setting up and the reading of the stresses alike, so that a large structure
//! is worked out over several steps. It works in counts of operations, never
//! in time, and so does the same on every machine.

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

impl Six {
    fn array(self) -> [f64; 6] {
        [self.u.x, self.u.y, self.u.z, self.t.x, self.t.y, self.t.z]
    }
}

/// How the point at `r` from a block's middle moves per unit of each of the
/// block's six unknowns: u + t × r.
fn lever(r: DVec3) -> [[f64; 6]; 3] {
    [
        [1.0, 0.0, 0.0, 0.0, r.z, -r.y],
        [0.0, 1.0, 0.0, -r.z, 0.0, r.x],
        [0.0, 0.0, 1.0, r.y, -r.x, 0.0],
    ]
}

struct Lattice {
    nodes: Vec<Node>,
    joints: Vec<Joint>,
    /// Stiffness against sliding apart and against turning, per joint.
    stiffness: Vec<(f64, f64)>,
}

impl Lattice {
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

    /// Adds to `out` the loads joint `i` takes to hold the blocks at `x`.
    fn pull(&self, x: &[Six], out: &mut [Six], i: usize) {
        let joint = &self.joints[i];
        let (force, moment) = self.carried(x, i);
        for (n, sign) in [(joint.a, -1.0), (joint.b, 1.0)] {
            let arm = joint.at - self.nodes[n].at;
            out[n].u += force * sign;
            out[n].t += (arm.cross(force) + moment) * sign;
        }
    }

    /// Fixed blocks take whatever they are given.
    fn hold(&self, out: &mut [Six]) {
        for (value, node) in out.iter_mut().zip(&self.nodes) {
            if node.fixed {
                *value = Six::default();
            }
        }
    }

    /// The loads that would hold the blocks at `x`.
    fn apply(&self, x: &[Six], out: &mut [Six]) {
        out.fill(Six::default());
        for i in 0..self.joints.len() {
            self.pull(x, out, i);
        }
        self.hold(out);
    }

    /// Adds joint `i` to the 6 × 6 stiffness of each block it holds.
    fn weigh_in(&self, blocks: &mut [[[f64; 6]; 6]], i: usize) {
        let joint = &self.joints[i];
        let (kt, kr) = self.stiffness[i];
        for n in [joint.a, joint.b] {
            let jacobian = lever(joint.at - self.nodes[n].at);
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

/// About how many groups of blocks the coarse solve moves as one.
const GROUPS: usize = 32;

/// The same structure with whole groups of blocks held rigid. Solving it
/// exactly carries a correction across the structure at once, which block by
/// block takes as many iterations as the structure is long.
struct Coarse {
    /// Per node; `usize::MAX` for fixed ones.
    group: Vec<usize>,
    /// Arm from its group's middle, per node.
    arm: Vec<DVec3>,
    /// Six unknowns per group.
    size: usize,
    /// Lower triangle of the Cholesky factor, row by row.
    factor: Vec<f64>,
}

impl Coarse {
    /// Groups the blocks and finds their middles; the matrix is still empty.
    fn new(lattice: &Lattice) -> (Self, Vec<DVec3>) {
        let group = groups(lattice);
        let count = group
            .iter()
            .filter(|&&g| g != usize::MAX)
            .max()
            .map_or(0, |&g| g + 1);
        let mut middle = vec![(DVec3::ZERO, 0.0); count];
        for (node, &g) in lattice.nodes.iter().zip(&group) {
            if g != usize::MAX {
                middle[g].0 += node.at;
                middle[g].1 += 1.0;
            }
        }
        let middle: Vec<DVec3> = middle
            .iter()
            .map(|&(sum, n): &(DVec3, f64)| sum * (1.0 / n.max(1.0)))
            .collect();
        let arm = lattice
            .nodes
            .iter()
            .zip(&group)
            .map(|(node, &g)| middle.get(g).map_or(DVec3::ZERO, |&m| node.at - m))
            .collect();
        let size = count * 6;
        let coarse = Self {
            group,
            arm,
            size,
            factor: vec![0.0; size * size],
        };
        (coarse, middle)
    }

    /// Adds joint `i` to the matrix, and says what work that was.
    fn weigh_in(&mut self, lattice: &Lattice, middle: &[DVec3], i: usize) -> usize {
        let joint = &lattice.joints[i];
        let (kt, kr) = lattice.stiffness[i];
        // Within one group a rigid move strains nothing.
        if self.group[joint.a] == self.group[joint.b] {
            return 1;
        }
        // How the joint moves apart and turns apart per unknown.
        let mut rows = [[(0, 0.0); 12]; 6];
        let mut filled = [0; 6];
        for (n, sign) in [(joint.a, -1.0), (joint.b, 1.0)] {
            let g = self.group[n];
            if g == usize::MAX {
                continue;
            }
            let base = g * 6;
            let arms = lever(joint.at - middle[g]);
            for (k, row) in rows.iter_mut().enumerate() {
                if k < 3 {
                    for (j, &value) in arms[k].iter().enumerate() {
                        row[filled[k]] = (base + j, value * sign);
                        filled[k] += 1;
                    }
                } else {
                    row[filled[k]] = (base + k, sign);
                    filled[k] += 1;
                }
            }
        }
        let size = self.size;
        for (k, (row, &filled)) in rows.iter().zip(&filled).enumerate() {
            let stiffness = if k < 3 { kt } else { kr };
            for &(i, a) in &row[..filled] {
                for &(j, b) in &row[..filled] {
                    if j <= i {
                        self.factor[i * size + j] += stiffness * a * b;
                    }
                }
            }
        }
        COARSE_JOINT
    }

    /// Cholesky in place. An unknown that nothing holds is left out.
    fn solve_ready(&mut self) {
        let size = self.size;
        let matrix = &mut self.factor;
        for i in 0..size {
            let own = matrix[i * size + i];
            for j in 0..=i {
                let mut sum = matrix[i * size + j];
                for k in 0..j {
                    sum -= matrix[i * size + k] * matrix[j * size + k];
                }
                matrix[i * size + j] = if i != j {
                    sum / matrix[j * size + j]
                } else if sum > 1e-9 * own {
                    sum.sqrt()
                } else {
                    f64::INFINITY
                };
            }
        }
    }

    /// Adds to `z` the correction the rigid groups make for residual `r`.
    fn correct(&self, r: &[Six], z: &mut [Six]) {
        let n = self.size;
        let mut y = vec![0.0; n];
        for ((r, &g), &arm) in r.iter().zip(&self.group).zip(&self.arm) {
            if g == usize::MAX {
                continue;
            }
            let turn = arm.cross(r.u) + r.t;
            let mine = [r.u.x, r.u.y, r.u.z, turn.x, turn.y, turn.z];
            for (slot, value) in y[g * 6..g * 6 + 6].iter_mut().zip(mine) {
                *slot += value;
            }
        }
        for i in 0..n {
            let row = &self.factor[i * n..i * n + i];
            let sum: f64 = row.iter().zip(&y[..i]).map(|(l, y)| l * y).sum();
            y[i] = (y[i] - sum) / self.factor[i * n + i];
        }
        for i in (0..n).rev() {
            let sum: f64 = (i + 1..n).map(|k| self.factor[k * n + i] * y[k]).sum();
            y[i] = (y[i] - sum) / self.factor[i * n + i];
        }
        for ((z, &g), &arm) in z.iter_mut().zip(&self.group).zip(&self.arm) {
            if g == usize::MAX {
                continue;
            }
            let at = &y[g * 6..g * 6 + 6];
            let turn = DVec3::new(at[3], at[4], at[5]);
            z.u += DVec3::new(at[0], at[1], at[2]) + turn.cross(arm);
            z.t += turn;
        }
    }
}

/// Gathers the free nodes into connected groups of about equal size.
fn groups(lattice: &Lattice) -> Vec<usize> {
    let count = lattice.nodes.len();
    let mut next = vec![Vec::new(); count];
    for joint in &lattice.joints {
        next[joint.a].push(joint.b);
        next[joint.b].push(joint.a);
    }
    let free = lattice.nodes.iter().filter(|n| !n.fixed).count();
    let wanted = free.div_ceil(GROUPS).max(4);
    let mut group = vec![usize::MAX; count];
    let mut made = 0;
    for start in 0..count {
        if lattice.nodes[start].fixed || group[start] != usize::MAX {
            continue;
        }
        let mut members = vec![start];
        group[start] = made;
        let mut at = 0;
        while at < members.len() && members.len() < wanted {
            for &other in &next[members[at]] {
                if members.len() < wanted
                    && !lattice.nodes[other].fixed
                    && group[other] == usize::MAX
                {
                    group[other] = made;
                    members.push(other);
                }
            }
            at += 1;
        }
        // A scrap joins a group it touches.
        let beside = (members.len() * 2 < wanted)
            .then(|| {
                members
                    .iter()
                    .flat_map(|&m| &next[m])
                    .map(|&other| group[other])
                    .find(|&g| g != usize::MAX && g != made)
            })
            .flatten();
        match beside {
            Some(g) => {
                for m in members {
                    group[m] = g;
                }
            }
            None => made += 1,
        }
    }
    group
}

fn dot(a: &[Six], b: &[Six]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| a.u.dot(b.u) + a.t.dot(b.t))
        .sum()
}

// What one item of setting up costs, in units of one block or joint passed
// over in an iteration (about 25 ns).
const BLOCK_JOINT: usize = 6;
const INVERSE: usize = 8;
const GROUPING: usize = 3;
const COARSE_JOINT: usize = 30;

/// How far a check has got. The numbers are how many items are done.
enum Stage {
    Stiffness,
    Blocks(usize),
    Inverses(usize),
    Groups,
    Coarse(usize),
    Factor,
    Start(usize),
    Solve,
    Read,
    Done,
}

/// A load being worked out.
pub(crate) struct Check {
    lattice: Lattice,
    blocks: Vec<[[f64; 6]; 6]>,
    coarse: Coarse,
    middle: Vec<DVec3>,
    /// How far each block gives, so far.
    x: Vec<Six>,
    load: Vec<Six>,
    residual: Vec<Six>,
    direction: Vec<Six>,
    scratch: Vec<Six>,
    step: Vec<Six>,
    product: f64,
    /// The squared residual to stop at.
    small: f64,
    iterations: usize,
    /// The stresses a joint can bear, in tension and in shear.
    bears: (f64, f64),
    loading: Vec<f64>,
    stage: Stage,
}

/// The next items from `from` of `len` that `work` pays for at `each`, and at
/// least one.
fn take(work: &mut usize, from: usize, len: usize, each: usize) -> std::ops::Range<usize> {
    let count = (*work / each).max(1).min(len - from);
    *work = work.saturating_sub(count * each);
    from..from + count
}

impl Check {
    /// Starts from `give`, how far each block gave last time. `tension` and
    /// `shear` are the stresses a joint can bear, in pascals.
    pub fn new(
        nodes: Vec<Node>,
        joints: Vec<Joint>,
        give: Vec<Six>,
        tension: f64,
        shear: f64,
    ) -> Self {
        Self {
            lattice: Lattice {
                nodes,
                joints,
                stiffness: Vec::new(),
            },
            blocks: Vec::new(),
            coarse: Coarse {
                group: Vec::new(),
                arm: Vec::new(),
                size: 0,
                factor: Vec::new(),
            },
            middle: Vec::new(),
            x: give,
            load: Vec::new(),
            residual: Vec::new(),
            direction: Vec::new(),
            scratch: Vec::new(),
            step: Vec::new(),
            product: 0.0,
            small: 0.0,
            iterations: 0,
            bears: (tension, shear),
            loading: Vec::new(),
            stage: Stage::Stiffness,
        }
    }

    /// The work of one iteration: joints and blocks passed over.
    fn cost(&self) -> usize {
        self.lattice.joints.len() + self.lattice.nodes.len()
    }

    fn precondition(&mut self) {
        for ((z, r), block) in self.step.iter_mut().zip(&self.residual).zip(&self.blocks) {
            let v = r.array();
            let s: [f64; 6] = std::array::from_fn(|i| (0..6).map(|j| block[i][j] * v[j]).sum());
            z.u = DVec3::new(s[0], s[1], s[2]);
            z.t = DVec3::new(s[3], s[4], s[5]);
        }
        self.coarse.correct(&self.residual, &mut self.step);
    }

    /// Goes on until solved, which it then says, or until `work` is spent.
    pub fn run(&mut self, work: &mut usize) -> bool {
        loop {
            if matches!(self.stage, Stage::Done) {
                return true;
            }
            if *work == 0 {
                return false;
            }
            self.advance(work);
        }
    }

    /// One stretch of the stage it is in.
    fn advance(&mut self, work: &mut usize) {
        let joints = self.lattice.joints.len();
        let count = self.lattice.nodes.len();
        match self.stage {
            Stage::Stiffness => {
                let nodes = &self.lattice.nodes;
                self.lattice.stiffness = self
                    .lattice
                    .joints
                    .iter()
                    .map(|j| {
                        let length = (nodes[j.b].at - nodes[j.a].at).length().max(j.area.sqrt());
                        // A square face of this area: second moment area² / 12.
                        (j.area / length, j.area * j.area / 12.0 / length)
                    })
                    .collect();
                self.load = nodes
                    .iter()
                    .map(|n| Six {
                        u: if n.fixed { DVec3::ZERO } else { n.load },
                        t: DVec3::ZERO,
                    })
                    .collect();
                // Joint forces then balance the weights to a millionth.
                self.small = 1e-12 * dot(&self.load, &self.load);
                self.blocks = vec![[[0.0; 6]; 6]; count];
                *work = work.saturating_sub(joints + count);
                self.stage = Stage::Blocks(0);
            }
            Stage::Blocks(done) => {
                let next = take(work, done, joints, BLOCK_JOINT);
                for i in next.clone() {
                    self.lattice.weigh_in(&mut self.blocks, i);
                }
                self.stage = if next.end < joints {
                    Stage::Blocks(next.end)
                } else {
                    Stage::Inverses(0)
                };
            }
            Stage::Inverses(done) => {
                let next = take(work, done, count, INVERSE);
                for block in &mut self.blocks[next.clone()] {
                    *block = invert(*block);
                }
                self.stage = if next.end < count {
                    Stage::Inverses(next.end)
                } else {
                    Stage::Groups
                };
            }
            Stage::Groups => {
                (self.coarse, self.middle) = Coarse::new(&self.lattice);
                *work = work.saturating_sub((joints + count) * GROUPING);
                self.stage = Stage::Coarse(0);
            }
            Stage::Coarse(mut done) => {
                while done < joints && *work > 0 {
                    let spent = self.coarse.weigh_in(&self.lattice, &self.middle, done);
                    *work = work.saturating_sub(spent);
                    done += 1;
                }
                self.stage = if done < joints {
                    Stage::Coarse(done)
                } else {
                    Stage::Factor
                };
            }
            Stage::Factor => {
                self.coarse.solve_ready();
                // A sixth of the cube in multiplications, at some thirty to
                // the unit.
                *work = work.saturating_sub(self.coarse.size.pow(3) / 180);
                self.scratch = vec![Six::default(); count];
                self.stage = Stage::Start(0);
            }
            Stage::Start(done) => {
                // What the last answer already holds, a joint at a time.
                if done < joints {
                    let next = take(work, done, joints, 1);
                    for i in next.clone() {
                        self.lattice.pull(&self.x, &mut self.scratch, i);
                    }
                    self.stage = Stage::Start(next.end);
                    return;
                }
                self.lattice.hold(&mut self.scratch);
                self.residual = std::mem::take(&mut self.load);
                for (r, q) in self.residual.iter_mut().zip(&self.scratch) {
                    r.u -= q.u;
                    r.t -= q.t;
                }
                self.step = vec![Six::default(); count];
                self.precondition();
                self.direction = self.step.clone();
                self.product = dot(&self.residual, &self.step);
                *work = work.saturating_sub(2 * count);
                self.stage = Stage::Solve;
            }
            Stage::Solve => {
                let limit = 24 * count + 100;
                if self.iterations >= limit || dot(&self.residual, &self.residual) <= self.small {
                    self.stage = Stage::Read;
                    return;
                }
                self.lattice.apply(&self.direction, &mut self.scratch);
                let curve = dot(&self.direction, &self.scratch);
                if curve <= 0.0 {
                    self.stage = Stage::Read;
                    return;
                }
                *work = work.saturating_sub(self.cost());
                self.iterations += 1;
                let along = self.product / curve;
                for i in 0..self.x.len() {
                    self.x[i].u += self.direction[i].u * along;
                    self.x[i].t += self.direction[i].t * along;
                    self.residual[i].u -= self.scratch[i].u * along;
                    self.residual[i].t -= self.scratch[i].t * along;
                }
                self.precondition();
                let product = dot(&self.residual, &self.step);
                let carry = product / self.product;
                self.product = product;
                for i in 0..self.x.len() {
                    self.direction[i].u = self.step[i].u + self.direction[i].u * carry;
                    self.direction[i].t = self.step[i].t + self.direction[i].t * carry;
                }
            }
            Stage::Read => {
                let next = take(work, self.loading.len(), joints, 1);
                for i in next.clone() {
                    let load = self.read(i);
                    self.loading.push(load);
                }
                if next.end == joints {
                    self.stage = Stage::Done;
                }
            }
            Stage::Done => {}
        }
    }

    /// How loaded joint `i` is: 1 is at its limit. Pressing together never
    /// breaks it.
    fn read(&self, i: usize) -> f64 {
        let joint = &self.lattice.joints[i];
        let (tension, shear) = self.bears;
        let (force, moment) = self.lattice.carried(&self.x, i);
        let side = joint.area.sqrt();
        let along = force.dot(joint.normal);
        let across = (force - joint.normal * along).length();
        let twist = moment.dot(joint.normal);
        let bend = (moment - joint.normal * twist).length();
        // At the fibre furthest into tension, and the torsion of a square.
        let pull = along / joint.area + 6.0 * bend / (side * joint.area);
        let slide = across / joint.area + 4.8 * twist.abs() / (side * joint.area);
        (pull / tension).max(slide / shear).max(0.0)
    }

    /// How loaded each joint is, once [`Check::run`] has said it is done.
    pub fn loading(&self) -> &[f64] {
        &self.loading
    }

    /// The whole weight it holds, in newtons.
    pub fn weight(&self) -> f64 {
        self.lattice.nodes.iter().map(|n| n.load.length()).sum()
    }

    /// How far each block gives, to start the next check from.
    pub fn give(&self) -> &[Six] {
        &self.x
    }

    #[cfg(test)]
    fn iterations(&self) -> usize {
        self.iterations
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A beam of blocks one metre apart, fixed at its first.
    fn beam(length: usize) -> (Vec<Node>, Vec<Joint>) {
        let nodes = (0..length)
            .map(|i| Node {
                at: DVec3::new(i as f64, 0.0, 0.0),
                load: DVec3::new(0.0, -10.0, 0.0),
                fixed: i == 0,
            })
            .collect();
        let joints = (1..length)
            .map(|i| Joint {
                a: i - 1,
                b: i,
                at: DVec3::new(i as f64 - 0.5, 0.0, 0.0),
                normal: DVec3::X,
                area: 1.0,
            })
            .collect();
        (nodes, joints)
    }

    fn solved(length: usize, budget: usize) -> (Vec<f64>, usize, usize) {
        let (nodes, joints) = beam(length);
        let mut work = budget;
        let mut check = Check::new(nodes, joints, vec![Six::default(); length], 1.0, 1.0);
        let mut updates = 1;
        while !check.run(&mut work) {
            work = budget;
            updates += 1;
        }
        (check.loading().to_vec(), updates, check.iterations())
    }

    #[test]
    fn a_long_beam_has_its_exact_stresses_in_few_iterations() {
        let (loads, updates, iterations) = solved(200, usize::MAX);
        // At the root: the weight of 199 blocks, and its moment about the
        // joint half a metre out.
        let shear = 1990.0;
        let moment: f64 = (1..200).map(|i| 10.0 * (i as f64 - 0.5)).sum();
        let want = (6.0 * moment).max(shear);
        assert!(
            (loads[0] - want).abs() < 1e-4 * want,
            "{} for {want}",
            loads[0]
        );
        assert_eq!(updates, 1);
        // Block by block alone, no pass carries a load more than one joint.
        assert!(iterations < 200, "{iterations}");
    }

    #[test]
    fn stopping_and_going_on_changes_nothing() {
        let whole = solved(200, usize::MAX);
        let slices = solved(200, 2_000);
        assert!(slices.1 > 5, "{}", slices.1);
        assert_eq!(whole.2, slices.2);
        let bits = |loads: &[f64]| loads.iter().map(|l| l.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&whole.0), bits(&slices.0));
    }
}
