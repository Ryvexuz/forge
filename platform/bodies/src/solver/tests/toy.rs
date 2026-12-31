//! A small world for the tests of the solver, with contacts worked out in the plainest way there is.

use threads::Pool;

use super::super::*;
use crate::body::Kind;
use crate::contact;
use crate::manifold::{Cache, Manifold, Point};
use crate::math::{Mat3, Pose, Quat, Vec3, outside};
use crate::team::with;
use crate::tuning::{RECYCLE_DISTANCE, SPECULATIVE};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Form {
    /// Everything below y = 0.
    Floor,
    Ball(f32),
    /// Half of its sides.
    Block(Vec3),
}
use Form::*;

pub struct Toy {
    pub bodies: Vec<Body>,
    pub forms: Vec<Form>,
    pub belts: Vec<Vec3>,
    pub contacts: Vec<Contact>,
    pub gravity: Vec3,
    pub friction: f32,
    pub bounce: f32,
    pub rolling: f32,
    pub per_second: f32,
    /// Pairs that began to touch.
    pub hits: usize,
    pub pool: Pool,
    pub scratch: Scratch,
    pub joints: Vec<Joint>,
    /// Solves one after the other, as the measure for all else.
    pub plain: bool,
    awake: Vec<u32>,
    graph: Graph,
}

impl Toy {
    pub fn new(per_second: f32) -> Self {
        Self {
            bodies: Vec::new(),
            forms: Vec::new(),
            belts: Vec::new(),
            contacts: Vec::new(),
            gravity: Vec3::new(0.0, -10.0, 0.0),
            friction: 0.5,
            bounce: 0.0,
            rolling: 0.0,
            per_second,
            hits: 0,
            pool: Pool::one(),
            scratch: Scratch::default(),
            joints: Vec::new(),
            plain: false,
            awake: Vec::new(),
            graph: Graph::default(),
        }
    }

    pub fn floor(&mut self, friction: f32, bounce: f32) -> usize {
        self.friction = friction;
        self.bounce = bounce;
        self.add(Floor, Vec3::ZERO, 0.0)
    }

    /// With a mass of zero it stands.
    pub fn add(&mut self, form: Form, at: Vec3, mass: f32) -> usize {
        let inertia = match form {
            Floor => Vec3::ZERO,
            Ball(r) => Vec3::splat(0.4 * r * r),
            Block(h) => {
                let s = h * h;
                Vec3::new(s.y + s.z, s.x + s.z, s.x + s.y) * (1.0 / 3.0)
            }
        } * mass;
        let local_inertia = Mat3::from_diagonal(inertia);
        let over = |v: f32| if v > 0.0 { 1.0 / v } else { 0.0 };
        let inverse =
            Mat3::from_diagonal(Vec3::new(over(inertia.x), over(inertia.y), over(inertia.z)));
        self.bodies.push(Body {
            kind: if mass > 0.0 {
                Kind::Dynamic
            } else {
                Kind::Static
            },
            flags: 0,
            generation: 0,
            awake: NONE,
            island: NONE,
            pose: Pose::new(at, Quat::IDENTITY),
            centre: at,
            local_centre: Vec3::ZERO,
            velocity: Vec3::ZERO,
            spin: Vec3::ZERO,
            force: Vec3::ZERO,
            torque: Vec3::ZERO,
            inverse_mass: over(mass),
            local_inertia,
            local_inverse_inertia: inverse,
            inverse_inertia: inverse,
            gravity_scale: 1.0,
            linear_damping: 0.0,
            angular_damping: 0.0,
            last_centre: at,
            last_turn: Quat::IDENTITY,
            inner: 0.0,
            roam: 0.0,
            outer: 0.0,
            sleep_speed: 0.0,
            sleep_after: 0.0,
            still: 0.0,
            colliders: Vec::new(),
            contacts: Vec::new(),
            joints: Vec::new(),
            user: 0,
            axle: Default::default(),
            whole_turns: 0,
        });
        self.forms.push(form);
        self.belts.push(Vec3::ZERO);
        self.bodies.len() - 1
    }

    pub fn run(&mut self, seconds: f32) {
        for _ in 0..(seconds * self.per_second).round() as usize {
            self.step();
        }
    }

    pub fn step(&mut self) {
        self.touch();
        self.awake.clear();
        for (i, body) in self.bodies.iter_mut().enumerate() {
            if body.kind != Kind::Static {
                body.awake = self.awake.len() as u32;
                self.awake.push(i as u32);
            }
        }
        let step = Step::new(1.0 / self.per_second, 4, self.gravity);
        with(&self.pool, |team| {
            let solving = Solving {
                step: &step,
                team,
                bodies: &mut self.bodies,
                awake: &self.awake,
                resting: &[],
                contacts: &mut self.contacts,
                joints: &mut self.joints,
                graph: &self.graph,
                gaps_are_old: false,
                scratch: &mut self.scratch,
            };
            if self.plain {
                solve_plainly(solving);
            } else {
                solve(solving);
            }
        });
    }

    fn touch(&mut self) {
        for a in 0..self.bodies.len() {
            for b in a + 1..self.bodies.len() {
                if self.bodies[a].kind != Kind::Dynamic && self.bodies[b].kind != Kind::Dynamic {
                    continue;
                }
                let pair = [a as u32, b as u32];
                let known = self.contacts.iter().position(|c| c.bodies == pair);
                if known.is_some_and(|i| self.keep(i)) {
                    continue;
                }
                let new = self.meet(a, b);
                match (known, new) {
                    (None, Some(manifold)) => {
                        self.hits += 1;
                        self.contacts.push(self.contact(pair, manifold));
                        let index = self.contacts.len() as u32 - 1;
                        self.graph
                            .add_contact(&mut self.contacts, index, &self.bodies);
                    }
                    (Some(i), Some(mut manifold)) => {
                        let old = &self.contacts[i].manifold;
                        manifold.pushes.friction = old.pushes.friction;
                        manifold.pushes.twist = old.pushes.twist;
                        manifold.pushes.rolling = old.pushes.rolling;
                        for i in 0..manifold.count as usize {
                            let feature = manifold.features[i];
                            let same =
                                (0..old.count as usize).find(|&j| old.features[j] == feature);
                            manifold.pushes.last[i] = same.map_or(0.0, |j| old.pushes.last[j]);
                        }
                        self.contacts[i].manifold = manifold;
                        let (then, turns) = self.stand(pair);
                        (self.contacts[i].then, self.contacts[i].turns) = (then, turns);
                    }
                    (Some(i), None) => {
                        let index = i as u32;
                        self.graph
                            .remove_contact(&mut self.contacts, index, &self.bodies);
                        // The last one takes its place in the list, so it goes in anew.
                        let last = self.contacts.len() as u32 - 1;
                        if last != index {
                            self.graph
                                .remove_contact(&mut self.contacts, last, &self.bodies);
                        }
                        self.contacts.swap_remove(i);
                        if last != index {
                            self.graph
                                .add_contact(&mut self.contacts, index, &self.bodies);
                        }
                    }
                    (None, None) => {}
                }
            }
        }
    }

    /// How the second stands in the first, and how both are turned.
    fn stand(&self, pair: [u32; 2]) -> (Pose, [Quat; 2]) {
        let [a, b] = pair.map(|i| self.bodies[i as usize].pose);
        (a.seen(&b), [a.turn, b.turn])
    }

    /// Contacts of bodies that barely moved against each other keep their points and normal, and only
    /// the gaps are new. Stacks stand because of it: with a normal that follows each tremble, a column
    /// of twenty cubes buckles within ten seconds, in Box3D as well.
    fn keep(&mut self, i: usize) -> bool {
        let contact = &self.contacts[i];
        let (now, turns) = self.stand(contact.bodies);
        let turned = now.turn.dot(contact.then.turn);
        if now.at.distance(contact.then.at) > 0.5 * RECYCLE_DISTANCE || turned * turned < 0.9999 {
            return false;
        }
        let since = [0, 1].map(|i| turns[i] * contact.turns[i].conjugate());
        let [a, b] = contact.bodies.map(|i| self.bodies[i as usize].centre);
        let m = &mut self.contacts[i].manifold;
        for i in 0..m.count as usize {
            let arms = [m.points[i].a, m.from_second(i)];
            let apart = b - a + (since[1].rotate_vec(arms[1]) - since[0].rotate_vec(arms[0]));
            m.points[i].gap = m.bases[i] + apart.dot(m.normal);
        }
        true
    }

    fn contact(&self, bodies: [u32; 2], manifold: Manifold) -> Contact {
        let (then, turns) = self.stand(bodies);
        Contact {
            colliders: bodies,
            bodies,
            flags: contact::flag::TOUCHING,
            colour: NONE,
            place: NONE,
            brief: 0,
            placed: 0.0,
            in_body: [NONE; 2],
            friction: self.friction,
            bounce: self.bounce,
            rolling: self.rolling,
            belt: self.belts[bodies[0] as usize] - self.belts[bodies[1] as usize],
            then,
            turns,
            cache: Cache::Nothing,
            manifold,
            rested: Vec3::ZERO,
            surface: None,
        }
    }

    /// Points of the second on the first: corners on the upper side of a block or floor, or where two
    /// balls touch.
    fn meet(&self, a: usize, b: usize) -> Option<Manifold> {
        let (one, two) = (&self.bodies[a], &self.bodies[b]);
        let mut found = Manifold::default();
        let mut add = |normal: Vec3, gap: f32, at: Vec3, feature| {
            if gap < SPECULATIVE && (found.count as usize) < found.points.len() {
                found.normal = normal;
                found.between = one.centre - two.centre;
                let a = at - one.centre;
                let i = found.count as usize;
                found.points[i] = Point { a, gap };
                // Both points are the same one, so nothing else is in the gap.
                (found.bases[i], found.features[i]) = (gap, feature);
                found.count += 1;
            }
        };
        match (self.forms[a], self.forms[b]) {
            (Ball(r), Ball(s)) => {
                let apart = two.pose.at - one.pose.at;
                let (far, normal) = (apart.length(), apart.normalize());
                let gap = far - r - s;
                add(normal, gap, one.pose.at + normal * (r + 0.5 * gap), 0);
            }
            (Floor, Ball(r)) => {
                let gap = two.pose.at.y - r;
                add(Vec3::Y, gap, two.pose.at - Vec3::Y * (r + 0.5 * gap), 0);
            }
            (form @ (Floor | Block(_)), Block(h)) => {
                let top = if let Block(h) = form { h.y } else { 0.0 };
                let normal = one.pose.way(Vec3::Y);
                // The lower four corners come first.
                for i in 0..8 {
                    let sign = |bit: u32| if i & bit == 0 { -1.0 } else { 1.0 };
                    let corner = Vec3::new(sign(1) * h.x, sign(4) * h.y, sign(2) * h.z);
                    let at = two.pose.point(corner);
                    let gap = (at - one.pose.at).dot(normal) - top;
                    if gap > -h.y {
                        add(normal, gap, at - normal * (0.5 * gap), i);
                    }
                }
            }
            pair => panic!("no test needs {pair:?}"),
        }
        (found.count > 0).then_some(found)
    }

    /// Momentum, momentum of turning about the origin, and energy of motion.
    pub fn motion(&self) -> (Vec3, Vec3, f32) {
        let mut sum = (Vec3::ZERO, Vec3::ZERO, 0.0);
        for body in self.bodies.iter().filter(|b| b.kind == Kind::Dynamic) {
            let push = body.velocity * (1.0 / body.inverse_mass);
            let turn = outside(body.pose.turn, &body.local_inertia).mul_vec3(body.spin);
            sum.0 += push;
            sum.1 += turn + body.centre.cross(push);
            sum.2 += 0.5 * (body.velocity.dot(push) + body.spin.dot(turn));
        }
        sum
    }
}

/// A step as it is meant, without colours at once, eights, threads or any other haste.
pub fn solve_plainly(solving: Solving) {
    let Solving {
        step,
        bodies,
        awake,
        contacts,
        graph,
        ..
    } = solving;
    let (mut states, mut weights, mut drives) = (Vec::new(), Vec::new(), Vec::new());
    let mut tumbles = Vec::new();
    let mut places = vec![NONE; bodies.len()];
    for (place, &body) in awake.iter().enumerate() {
        let (state, weight, drive) = moves::begin(&bodies[body as usize], step);
        states.push(state);
        weights.push(weight);
        drives.push(drive);
        tumbles.push(Tumble::of(&bodies[body as usize]));
        places[body as usize] = place as u32;
    }
    let all = graph.colours();
    let first = &all[OVERFLOW];
    assert!(
        all.iter().all(|c| c.joints.is_empty()),
        "joints are not for this"
    );
    let known = Bodies {
        gaps_are_old: false,
        all: bodies,
        states: &states,
        weights: &weights,
        tumbles: &tumbles,
        places: &places,
    };
    let mut colours: Vec<Plain> = std::iter::once(first)
        .chain(&all[..OVERFLOW])
        .map(|c| {
            let mut plain = Plain::default();
            let which = c.contacts.iter().chain(&c.surfaces).copied();
            plain.prepare(which, contacts, &known, step);
            plain
        })
        .collect();
    let mut gained = vec![Vec3::ZERO; states.len()];
    for _ in 0..step.substeps {
        for (place, state) in states.iter_mut().enumerate() {
            moves::drive(state, &drives[place]);
            if state.flags & flag::GYROSCOPIC != 0 {
                let body = &bodies[awake[place] as usize];
                moves::gyroscope(
                    state,
                    body.pose.turn,
                    &body.local_inertia,
                    gained[place],
                    step.h,
                );
            }
        }
        let mut before = states.clone();
        colours.iter().for_each(|c| c.warm(&mut states));
        colours.iter_mut().for_each(|c| c.push(&mut states, step));
        for (place, state) in states.iter_mut().enumerate() {
            moves::advance(state, step, tumbles[place].axle, false);
            if state.flags & flag::AFRESH != 0 {
                let before = &mut before[place];
                let before = [&mut before.velocity, &mut before.spin];
                let (axle, body) = (tumbles[place].axle, &bodies[awake[place] as usize]);
                moves::renew(state, &mut weights[place], before, body, axle, step);
            }
        }
        for c in &mut colours {
            c.hold(&mut states, &weights, step);
        }
        for ((gained, state), before) in gained.iter_mut().zip(&states).zip(&before) {
            *gained = state.spin - before.spin;
        }
    }
    for _ in 0..BOUNCE_ROUNDS {
        colours.iter_mut().for_each(|c| c.bounce(&mut states, step));
    }
    colours.iter().for_each(|c| c.store(contacts));
    for (state, &body) in states.iter().zip(awake) {
        moves::end(&mut bodies[body as usize], state, step);
    }
}
