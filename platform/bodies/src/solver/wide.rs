//! Contacts solved eight at a time, each with bodies of its own. Follows Box3D's
//! `contact_solver_wide.inl` (MIT, © Erin Catto) in what is solved and in which order. How is ours:
//!
//! - All pushes of a manifold go along one normal, so between them only three numbers change: how
//!   fast the two bodies part at the middle of the contact, and how fast they tilt against each other
//!   about the two directions along it. Twist and friction need three more. All of it is worked out
//!   with those six, and the bodies get the sum once. How much a push at one point changes the speed
//!   at another is known from the start, so that no point waits long for the one before.
//! - A point is then given by how far it lies from the middle, two numbers instead of six.
//! - What most contacts do not have, bouncing, resistance to rolling and something round, is kept
//!   apart.
//! - What is round about its axle may spin about that as fast as it likes: gaps do not change by it.
//! - Contacts with as many points are solved together, so that no lane goes along empty.

#[allow(unused_imports)] // Named in a comment.
use super::plain::Plain;
use super::sym::Sym;
use super::{
    ALIKE, Bodies, HARD_LANDING, LEAST_TURNED, LEAST_WEIGHT, STOPPED_FROM, STOPPED_GAP, Weight,
    fetch_at,
};
use std::ops::Range;

use crate::NONE;
use crate::body::{State, flag};
use crate::contact::{Contact, flag as contact_flag};
use crate::manifold::{Manifold, Point, Pushes};
use crate::math::{PLAIN, Vec3};
use crate::shared::Shared;
use crate::simd::{Wide, Wide3, near_one, on_widest};
use crate::step::Step;
use crate::tuning::{BOUNCE_SPEED, MOST_MANIFOLDS, PASSES, POINTS, SPECULATIVE};

pub const LANES: usize = 8;

/// Eight numbers in memory.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C, align(32))]
struct Eight([f32; LANES]);

impl Eight {
    #[inline(always)]
    fn get<W: Wide>(&self) -> W {
        W::from_array(self.0)
    }
    #[inline(always)]
    fn set<W: Wide>(&mut self, v: W) {
        self.0 = v.to_array();
    }
}

#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
struct Eight3([Eight; 3]);

impl Eight3 {
    #[inline(always)]
    fn get<W: Wide>(&self) -> Wide3<W> {
        Wide3::new(self.0[0].get(), self.0[1].get(), self.0[2].get())
    }
    #[inline(always)]
    fn set<W: Wide>(&mut self, v: Wide3<W>) {
        self.0[0].set(v.x);
        self.0[1].set(v.y);
        self.0[2].set(v.z);
    }
}

/// `xx`, `xy`, `xz`, `yy`, `yz`, `zz`.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
struct Eight6([Eight; 6]);

impl Eight6 {
    #[inline(always)]
    fn get<W: Wide>(&self) -> Sym8<W> {
        let m = &self.0;
        Sym8 {
            xx: m[0].get(),
            xy: m[1].get(),
            xz: m[2].get(),
            yy: m[3].get(),
            yz: m[4].get(),
            zz: m[5].get(),
        }
    }
    #[inline(always)]
    fn set<W: Wide>(&mut self, v: Sym8<W>) {
        for (to, from) in self.0.iter_mut().zip([v.xx, v.xy, v.xz, v.yy, v.yz, v.zz]) {
            to.set(from);
        }
    }

    /// In the lanes that are not `done`, what [`Sym::inverse_of_what_moves`] says of `m`.
    #[cold]
    #[inline(never)]
    fn take_what_moves(&mut self, done: u32, m: &Self, near: &[f32; LANES]) {
        for i in (0..LANES).filter(|i| done >> i & 1 == 0) {
            let [xx, xy, xz, yy, yz, zz] = std::array::from_fn(|j| m.0[j].0[i]);
            let m = Sym {
                xx,
                xy,
                xz,
                yy,
                yz,
                zz,
            };
            let new = m.inverse_of_what_moves(near[i]);
            for (to, v) in self
                .0
                .iter_mut()
                .zip([new.xx, new.xy, new.xz, new.yy, new.yz, new.zz])
            {
                to.0[i] = v;
            }
        }
    }
}

/// Eight symmetric matrices.
#[derive(Clone, Copy)]
pub struct Sym8<W> {
    pub xx: W,
    pub xy: W,
    pub xz: W,
    pub yy: W,
    pub yz: W,
    pub zz: W,
}

impl<W: Wide> Sym8<W> {
    #[inline(always)]
    pub fn times(&self, v: Wide3<W>) -> Wide3<W> {
        let row = |x: W, y: W, z: W| Wide3::new(x, y, z).dot(v);
        Wide3::new(
            row(self.xx, self.xy, self.xz),
            row(self.xy, self.yy, self.yz),
            row(self.xz, self.yz, self.zz),
        )
    }

    #[inline(always)]
    fn plus(&self, o: &Self) -> Self {
        Self {
            xx: self.xx.add(o.xx),
            xy: self.xy.add(o.xy),
            xz: self.xz.add(o.xz),
            yy: self.yy.add(o.yy),
            yz: self.yz.add(o.yz),
            zz: self.zz.add(o.zz),
        }
    }

    /// `R * self * R^T` for the turn in `moved`.
    #[inline(always)]
    fn rotate(&self, moved: &Moved8<W>) -> Self {
        let (zero, one) = (W::zero(), W::all(1.0));
        let c0 = moved.turn_back(Wide3::new(one, zero, zero));
        let c1 = moved.turn_back(Wide3::new(zero, one, zero));
        let c2 = moved.turn_back(Wide3::new(zero, zero, one));
        let (m0, m1, m2) = (self.times(c0), self.times(c1), self.times(c2));
        Self {
            xx: c0.dot(m0),
            xy: c0.dot(m1),
            xz: c0.dot(m2),
            yy: c1.dot(m1),
            yz: c1.dot(m2),
            zz: c2.dot(m2),
        }
    }

    #[inline(always)]
    fn pick(mask: W, yes: &Self, no: &Self) -> Self {
        Self {
            xx: mask.pick(yes.xx, no.xx),
            xy: mask.pick(yes.xy, no.xy),
            xz: mask.pick(yes.xz, no.xz),
            yy: mask.pick(yes.yy, no.yy),
            yz: mask.pick(yes.yz, no.yz),
            zz: mask.pick(yes.zz, no.zz),
        }
    }

    /// See [`Sym::inverse`].
    #[inline(always)]
    fn inverse(&self) -> Self {
        let near = near_one(self.xx.add(self.yy).add(self.zz));
        let m = Self {
            xx: self.xx.mul(near),
            xy: self.xy.mul(near),
            xz: self.xz.mul(near),
            yy: self.yy.mul(near),
            yz: self.yz.mul(near),
            zz: self.zz.mul(near),
        };
        let less = |a: W, b: W, c: W, d: W| a.mul(b).sub(c.mul(d));
        let xx = less(m.yy, m.zz, m.yz, m.yz);
        let xy = less(m.xz, m.yz, m.xy, m.zz);
        let xz = less(m.xy, m.yz, m.xz, m.yy);
        let det = Wide3::new(m.xx, m.xy, m.xz).dot(Wide3::new(xx, xy, xz));
        let ok = W::all(PLAIN).less(det);
        let s = near.mul(one_over(det, ok));
        let mut inverse = Self {
            xx: s.mul(xx),
            xy: s.mul(xy),
            xz: s.mul(xz),
            yy: s.mul(less(m.xx, m.zz, m.xz, m.xz)),
            yz: s.mul(less(m.xy, m.xz, m.xx, m.yz)),
            zz: s.mul(less(m.xx, m.yy, m.xy, m.xy)),
        };
        // Lanes without a contact have nothing at all.
        let done = ok.or(self.xx.add(self.yy).add(self.zz).at_most(W::zero()));
        if done.bits() != 0xFF {
            let mut six = Eight6::default();
            six.set(inverse);
            let mut of = Eight6::default();
            of.set(m);
            six.take_what_moves(done.bits(), &of, &near.to_array());
            inverse = six.get();
        }
        inverse
    }
}

/// `1 / v` where `valid` says so, and zero elsewhere.
#[inline(always)]
fn one_over<W: Wide>(v: W, valid: W) -> W {
    valid.pick(W::all(1.0).div(v), W::zero())
}

/// What eight contacts have in common for all their manifolds.
#[derive(Debug, Clone, Copy)]
#[repr(C, align(32))]
pub struct Head {
    /// Places of the first and the second bodies. What stands has the place behind the last one,
    /// where [`State::STILL`] lies.
    states: [[u32; LANES]; 2],
    friction: Eight,
    /// Lanes whose first or second body can be pushed. Nothing is written to the others, as many
    /// contacts of one colour may touch them.
    pushed: [u8; 2],
    touches: u8,
    /// Whether some lane resists rolling or bounces.
    rolls: bool,
    bounces: bool,
    /// Whether some lane has something round, and whether some lane's arms were worked out anew: see
    /// [`Turning`].
    round: bool,
    renewed: bool,
    /// Whether some lane has a surface, whose manifolds lie elsewhere.
    surfaces: bool,
    /// Lanes that have something small.
    small: u8,
    /// The first of its touches, spots, rolls and flies. The others follow.
    first: [u32; 4],
}

/// One manifold of each lane.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct Touch {
    normal: Eight3,
    /// One direction along the contact; the other is square to both.
    along: Eight3,
    /// Where friction holds, from the first centre.
    middle: Eight3,
    /// From the second centre to the first.
    between: Eight3,
    /// How gaps have changed since the step began, see [`Shift`]. [`hold`] works it out, and it stays
    /// right until bodies move again.
    shift: [Eight; 3],
    /// How a push at one point changes the speed at another: points 0 and 1, then 0 and 2, 1 and 2,
    /// then 0, 1 and 2 with 3. So fewer points need only the first ones.
    pairs: [Eight; PAIRS],
    /// `xx`, `xy`, `yy`.
    friction_mass: [Eight; 3],
    friction: [Eight; 2],
    belt: [Eight; 2],
    twist_mass: Eight,
    twist: Eight,
    /// How the slip along both directions changes with a push at the middle, with turns about the
    /// two directions and with one about the normal.
    slips: [[Eight; 2]; 4],
    /// How the turning about the normal changes with the first three of these.
    twists: [Eight; 3],
    /// See [`Pushes::met`].
    met: Eight,
    /// How far what the points want may differ for them to share a push, see [`ALIKE`]. Zero between loose
    /// bodies that did not meet hard, so that they share none.
    alike: Eight,
    /// Which lanes are of two loose bodies that met hard, as bits.
    hard: Eight,
    /// The most points that a lane has.
    count: u32,
}
const PAIRS: usize = POINTS * (POINTS - 1) / 2;

#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct Spot {
    /// Which way it lies from the middle.
    x: Eight,
    y: Eight,
    gap: Eight,
    push: Eight,
    total: Eight,
    mass: Eight,
    lever: Eight,
}

/// A manifold that resists rolling.
#[derive(Debug, Clone, Copy, Default)]
pub struct Roll {
    resists: Eight,
    mass: Eight6,
    impulse: Eight3,
}

/// A manifold that may bounce.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fly {
    bounce: Eight,
    speed: [Eight; POINTS],
    bounced: [Eight; POINTS],
}

/// A manifold of something round, or of something that turns far in a substep.
///
/// The arm of a point does not turn with a round body about its axle, it only swings with the axle: see
/// [`swung`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Turning {
    /// Of both bodies, when the step began; zero for a ball.
    axles: [Eight3; 2],
    /// Which bodies are round, as bits.
    are: [Eight; 2],
    /// How much of an arm along the normal does not swing with the axle, see [`super::many::Tumble::core`].
    cores: [Eight; 2],
    /// Where the middle was when the step began. [`Touch::middle`] has it where it is halfway.
    middle: Eight3,
    // The rest is there once the arms are worked out anew: how everything was when the step began.
    between: Eight3,
    spots: [[Eight; 3]; POINTS],
    /// The inverse inertias used when this touch was last weighed/pushed.
    inertias: [Eight6; 2],
}

/// What a contact brings, in few bits: how many points each manifold has, how many manifolds there
/// are, and whether it rolls or bounces. It is noted for all contacts first, so that sorting them does
/// not have to fetch each again.
pub fn brief(contact: &Contact) -> u32 {
    let manifolds = contact.manifolds();
    debug_assert!(manifolds.len() <= MOST_MANIFOLDS);
    let mut brief = 0;
    for (i, m) in manifolds.iter().take(MOST_MANIFOLDS).enumerate() {
        brief |= m.count.min(POINTS as u32) << (3 * i);
    }
    brief
        | (manifolds.len().min(MOST_MANIFOLDS) as u32) << MANIFOLDS
        | u32::from(contact.rolling > 0.0) << ROLLS
        | u32::from(contact.bounce > 0.0) << BOUNCES
}
const MANIFOLDS: u32 = 24;
const ROLLS: u32 = 28;
const BOUNCES: u32 = 29;
/// Values that the number of manifolds, or that of the points of one, can take.
const KINDS: usize = MOST_MANIFOLDS + 1;

/// The contacts of one colour while they are solved.
#[derive(Debug)]
pub struct Colour {
    /// Eight indices of contacts for each head, [`NONE`] where there is none.
    order: Vec<[u32; LANES]>,
    heads: Vec<Head>,
    // These only ever grow, as clearing them for each step would take as long as filling them.
    touches: Vec<Touch>,
    spots: Vec<Spot>,
    rolls: Vec<Roll>,
    flies: Vec<Fly>,
    /// As many as touches.
    turnings: Vec<Turning>,
    /// A bit for each contact of the world. None is set between uses.
    members: Vec<u64>,
    bounces: bool,
}

impl Default for Colour {
    /// With room for a few, so that the first contact in a colour, which can come at any time, does
    /// not have to wait for memory.
    fn default() -> Self {
        const FEW: usize = 8;
        Self {
            order: Vec::with_capacity(FEW),
            heads: Vec::with_capacity(FEW),
            touches: Vec::with_capacity(FEW),
            spots: Vec::with_capacity(FEW * POINTS),
            rolls: Vec::new(),
            flies: Vec::new(),
            turnings: Vec::with_capacity(FEW),
            members: Vec::with_capacity(FEW * FEW),
            bounces: false,
        }
    }
}

/// Several threads work on one colour at once, each on heads of its own and what belongs to them.
#[derive(Clone, Copy, Default)]
pub struct Work<'a> {
    order: &'a [[u32; LANES]],
    heads: Shared<'a, Head>,
    touches: Shared<'a, Touch>,
    spots: Shared<'a, Spot>,
    rolls: Shared<'a, Roll>,
    flies: Shared<'a, Fly>,
    turnings: Shared<'a, Turning>,
}

impl Colour {
    /// Whether a contact may bounce.
    pub fn bounces(&self) -> bool {
        self.bounces
    }

    pub fn work(&mut self) -> Work<'_> {
        Work {
            order: &self.order,
            heads: Shared::new(&mut self.heads),
            touches: Shared::new(&mut self.touches),
            spots: Shared::new(&mut self.spots),
            rolls: Shared::new(&mut self.rolls),
            flies: Shared::new(&mut self.flies),
            turnings: Shared::new(&mut self.turnings),
        }
    }

    /// Decides which contacts are solved together and where everything goes. `briefs` has one for
    /// each contact of the world.
    ///
    /// Within a colour nothing depends on the order, so contacts of a kind stay together, and those
    /// that are neighbours in memory follow each other: they are too many for the cache.
    pub fn arrange(&mut self, contacts: &[u32], surfaces: &[u32], briefs: &[u32]) {
        self.order.clear();
        self.heads.clear();
        self.bounces = false;
        let mut need = [0u32; 4];
        self.group(contacts, briefs, |brief| (brief & 7) as usize, &mut need);
        let manifolds = |brief: u32| (brief >> MANIFOLDS & 15) as usize;
        self.group(surfaces, briefs, manifolds, &mut need);
        let [touches, spots, rolls, flies] = need.map(|n| n as usize);
        grow(&mut self.touches, touches);
        grow(&mut self.spots, spots);
        grow(&mut self.rolls, rolls);
        grow(&mut self.flies, flies);
        grow(&mut self.turnings, touches);
    }

    /// Sorts by `kind`, most first, and lays out eights of them. `need` counts touches, spots, rolls
    /// and flies.
    fn group(
        &mut self,
        list: &[u32],
        briefs: &[u32],
        kind: impl Fn(u32) -> usize,
        need: &mut [u32; 4],
    ) {
        if list.is_empty() {
            return;
        }
        let mut starts = [0usize; KINDS];
        for &i in list {
            starts[kind(briefs[i as usize])] += 1;
        }
        let mut start = 0;
        for s in starts.iter_mut().rev() {
            start += std::mem::replace(s, start);
        }
        let first = self.order.len();
        self.order
            .resize(first + list.len().div_ceil(LANES), [NONE; LANES]);
        let order = &mut self.order[first..];
        // Going up through the bits visits them in the order in which they lie in memory.
        grow(&mut self.members, briefs.len().div_ceil(64));
        for &i in list {
            self.members[i as usize / 64] |= 1 << (i % 64);
        }
        for (start, bits) in self.members.iter_mut().enumerate() {
            while *bits != 0 {
                let i = start as u32 * 64 + bits.trailing_zeros();
                *bits &= *bits - 1;
                let place = &mut starts[kind(briefs[i as usize])];
                order[*place / LANES][*place % LANES] = i;
                *place += 1;
            }
        }
        for lanes in &self.order[first..] {
            let mut most = [0u32; MOST_MANIFOLDS];
            let (mut touches, mut any) = (0, 0);
            for brief in lanes.iter().filter(|&&i| i != NONE) {
                let brief = briefs[*brief as usize];
                touches = touches.max(brief >> MANIFOLDS & 15);
                any |= brief;
                for (i, most) in most.iter_mut().enumerate() {
                    *most = (*most).max(brief >> (3 * i) & 7);
                }
            }
            let (rolls, bounces) = (any >> ROLLS & 1 != 0, any >> BOUNCES & 1 != 0);
            self.bounces |= bounces;
            self.heads.push(Head {
                states: [[0; LANES]; 2],
                friction: Eight::default(),
                pushed: [0; 2],
                touches: touches as u8,
                rolls,
                bounces,
                round: false,
                renewed: false,
                surfaces: false,
                small: 0,
                first: *need,
            });
            need[0] += touches;
            need[1] += most.iter().take(touches as usize).sum::<u32>();
            need[2] += if rolls { touches } else { 0 };
            need[3] += if bounces { touches } else { 0 };
        }
    }
}

/// Asks for what the solver needs of a contact, which another thread may be changing.
#[inline(always)]
fn fetch_contact(contact: *const Contact) {
    fetch_at(contact, 0..2);
    fetch_at(contact, 3..6);
}

/// How many eights [`Colour::arrange`] makes of two lists.
pub fn heads(contacts: &[u32], surfaces: &[u32]) -> usize {
    contacts.len().div_ceil(LANES) + surfaces.len().div_ceil(LANES)
}

fn grow<T: Clone + Default>(list: &mut Vec<T>, len: usize) {
    if list.len() < len {
        list.resize(len, T::default());
    }
}

/// Eight bodies.
#[derive(Clone, Copy)]
struct Bodies8<W> {
    velocity: Wide3<W>,
    mass: W,
    spin: Wide3<W>,
    flags: W,
}

/// How far eight bodies have come since the step began.
#[derive(Clone, Copy)]
struct Moved8<W> {
    moved: Wide3<W>,
    turned: Wide3<W>,
    w: W,
}

const _: () = assert!(size_of::<State>() == 2 * size_of::<Eight>());
const _: () = assert!(size_of::<Weight>() == size_of::<Eight>());

/// # Safety
/// The places are those of states, and nobody changes these meanwhile.
#[inline(always)]
unsafe fn gather<W: Wide>(states: Shared<State>, places: &[u32; LANES]) -> Bodies8<W> {
    // SAFETY: the caller promises that they are there. A state is sixteen numbers of four bytes, of
    // which any bits are an `f32`.
    let [x, y, z, mass, i, j, k, flags] = unsafe {
        W::read_columns(places.map(|p| std::ptr::from_ref(states.get(p as usize)).cast()))
    };
    Bodies8 {
        velocity: Wide3::new(x, y, z),
        mass,
        spin: Wide3::new(i, j, k),
        flags,
    }
}

/// # Safety
/// As for [`gather`].
#[inline(always)]
unsafe fn gather_moved<W: Wide>(states: Shared<State>, places: &[u32; LANES]) -> Moved8<W> {
    // SAFETY: as in `gather`; this is the second half of each.
    let [x, y, z, _, i, j, k, w] = unsafe {
        W::read_columns(places.map(|p| {
            let state: *const [f32; LANES] = std::ptr::from_ref(states.get(p as usize)).cast();
            state.add(1)
        }))
    };
    Moved8 {
        moved: Wide3::new(x, y, z),
        turned: Wide3::new(i, j, k),
        w,
    }
}

/// Writes velocities back, but only of the bodies that can be pushed.
///
/// # Safety
/// As for [`gather`], and nobody else has one of the states that `pushed` has a bit for.
#[inline(always)]
unsafe fn scatter<W: Wide>(
    states: Shared<State>,
    places: &[u32; LANES],
    pushed: u8,
    bodies: &Bodies8<W>,
) {
    let (v, s) = (bodies.velocity, bodies.spin);
    let columns = [v.x, v.y, v.z, bodies.mass, s.x, s.y, s.z, bodies.flags];
    // SAFETY: the caller promises that those with a bit are there and nobody else's. The addresses of
    // the others are only worked out. Mass and flags get the bits that they had.
    unsafe {
        let rows = places.map(|p| states.place(p as usize).cast());
        W::write_rows(columns, rows, pushed);
    }
}

/// # Safety
/// The places are below the length of `weights`.
#[inline(always)]
unsafe fn inertias<W: Wide>(weights: &[Weight], places: &[u32; LANES]) -> Sym8<W> {
    debug_assert!(places.iter().all(|&p| (p as usize) < weights.len()));
    // SAFETY: the caller promises that they are there. A weight is eight numbers of four bytes.
    let [xx, xy, xz, yy, yz, zz, _, _] =
        unsafe { W::read_columns(places.map(|p| weights.as_ptr().add(p as usize).cast())) };
    Sym8 {
        xx,
        xy,
        xz,
        yy,
        yz,
        zz,
    }
}

impl<W: Wide> Moved8<W> {
    /// An arm as the bodies have turned it.
    #[inline(always)]
    fn turn(&self, arm: Wide3<W>) -> Wide3<W> {
        let t = self.turned.cross(arm);
        let t = t + t;
        arm + t * self.w + self.turned.cross(t)
    }

    /// `n` as it was before the bodies turned.
    #[inline(always)]
    fn turn_back(&self, n: Wide3<W>) -> Wide3<W> {
        let t = self.turned.cross(n);
        let t = t + t;
        n - t * self.w + self.turned.cross(t)
    }
}

/// Two times eight bodies and what pushes do to them.
struct Both<W> {
    a: Bodies8<W>,
    b: Bodies8<W>,
    ia: Sym8<W>,
    ib: Sym8<W>,
}

impl<W: Wide> Both<W> {
    /// # Safety
    /// Nobody changes the bodies of `head` meanwhile.
    #[inline(always)]
    unsafe fn read(head: &Head, states: Shared<State>, weights: &[Weight]) -> Self {
        // SAFETY: a head has places of states only, of which each has a weight, and the caller
        // promises the rest.
        unsafe {
            Self {
                a: gather(states, &head.states[0]),
                b: gather(states, &head.states[1]),
                ia: inertias(weights, &head.states[0]),
                ib: inertias(weights, &head.states[1]),
            }
        }
    }

    /// # Safety
    /// Nobody else has the bodies of `head` that can be pushed.
    #[inline(always)]
    unsafe fn write(&self, head: &Head, states: Shared<State>) {
        // SAFETY: a head has places of states only, and the caller promises the rest.
        unsafe {
            scatter(states, &head.states[0], head.pushed[0], &self.a);
            scatter(states, &head.states[1], head.pushed[1], &self.b);
        }
    }

    #[inline(always)]
    fn push(&mut self, push: Wide3<W>) {
        self.a.velocity = self.a.velocity - push * self.a.mass;
        self.b.velocity = self.b.velocity + push * self.b.mass;
    }

    #[inline(always)]
    fn turn(&mut self, a: Wide3<W>, b: Wide3<W>) {
        self.a.spin = self.a.spin - self.ia.times(a);
        self.b.spin = self.b.spin + self.ib.times(b);
    }
}

/// Where a contact is and which way it looks.
#[derive(Clone, Copy)]
struct Frame<W> {
    normal: Wide3<W>,
    along: [Wide3<W>; 2],
    /// The middle from both centres.
    middle: [Wide3<W>; 2],
}

/// How two bodies move against each other at the middle of a contact.
#[derive(Clone, Copy)]
struct Apart<W> {
    speed: Wide3<W>,
    spin: Wide3<W>,
}

impl<W: Wide> Frame<W> {
    #[inline(always)]
    fn of(touch: &Touch) -> Self {
        let normal: Wide3<W> = touch.normal.get();
        let first: Wide3<W> = touch.along.get();
        let middle: Wide3<W> = touch.middle.get();
        Self {
            normal,
            along: [first, normal.cross(first)],
            middle: [middle, middle + touch.between.get()],
        }
    }

    #[inline(always)]
    fn apart(&self, both: &Both<W>) -> Apart<W> {
        let (a, b) = (&both.a, &both.b);
        let a_there = a.velocity + a.spin.cross(self.middle[0]);
        Apart {
            speed: b.velocity + b.spin.cross(self.middle[1]) - a_there,
            spin: both.b.spin - both.a.spin,
        }
    }

    /// What the points need of it: the speed along the normal, and the turning about the two
    /// directions along.
    #[inline(always)]
    fn tilt(&self, apart: &Apart<W>) -> Wide3<W> {
        Wide3::new(
            self.normal.dot(apart.speed),
            self.along[0].dot(apart.spin),
            self.along[1].dot(apart.spin),
        )
    }

    /// Gives the bodies a push at the middle and a turn.
    #[inline(always)]
    fn give(&self, both: &mut Both<W>, push: Wide3<W>, turn: Wide3<W>) {
        both.push(push);
        both.turn(
            self.middle[0].cross(push) + turn,
            self.middle[1].cross(push) + turn,
        );
    }

    /// The same for what the points of a contact gave together.
    #[inline(always)]
    fn give_points(&self, both: &mut Both<W>, given: Wide3<W>) {
        let turn = self.along[0] * given.y + self.along[1] * given.z;
        self.give(both, self.normal * given.x, turn);
    }

    /// All that a manifold pushes: at the middle, and what it turns besides.
    #[inline(always)]
    fn pushes(&self, touch: &Touch, spots: &[Spot], roll: Option<&Roll>) -> [Wide3<W>; 2] {
        let given = spots.iter().fold(Wide3::zero(), |sum, spot| {
            sum + lever(spot, spot.push.get())
        });
        let [x, y] = touch.friction;
        let [first, second] = self.along;
        let push = self.normal * given.x + first * x.get() + second * y.get();
        let turn = self.normal * touch.twist.get() + first * given.y + second * given.z;
        match roll {
            Some(roll) => [push, turn + roll.impulse.get()],
            None => [push, turn],
        }
    }
}

/// How fast bodies part at a point: from the middle it is `x` along the first and `y` along the
/// second direction.
#[inline(always)]
fn speed_at<W: Wide>(tilt: Wide3<W>, x: W, y: W) -> W {
    tilt.x.add(y.mul(tilt.y).sub(x.mul(tilt.z)))
}

/// Permutation-invariant sum of off-diagonal couplings `sum_{i != j} K[j, i]` for spot `j`.
/// For `N == 4`, sorts the 3 terms with a branchless network and adds `(min + max) + mid` so every
/// corner of a symmetric contact gets the exact same bits. Inactive padding lanes have `K == 0`.
#[inline(always)]
fn row_off<W: Wide, const N: usize>(k: &[W; PAIRS], j: usize) -> W {
    let mut terms = [W::zero(); N];
    let mut m = 0;
    for i in 0..N {
        if i == j {
            continue;
        }
        let (hi, lo) = if j > i { (j, i) } else { (i, j) };
        terms[m] = k[hi * (hi - 1) / 2 + lo];
        m += 1;
    }
    match N {
        1 => W::zero(),
        2 => terms[0],
        3 => terms[0].add(terms[1]),
        _ => {
            let (t0, t1, t2) = (terms[0], terms[1], terms[2]);
            let (s0, s1) = (t0.min(t1), t0.max(t1));
            let (s1, s2) = (s1.min(t2), s1.max(t2));
            let (s0, s1) = (s0.min(s1), s0.max(s1));
            s0.add(s2).add(s1)
        }
    }
}

/// Tree-sum of levers: `(l0 + l1) + (l2 + l3)` cancels to exact zero for any permutation of four
/// centrally symmetric corners with equal pushes.
#[inline(always)]
fn sum_levers<W: Wide, const N: usize>(spots: &[Spot], more: &[W; N]) -> Wide3<W> {
    match N {
        1 => lever(&spots[0], more[0]),
        2 => lever(&spots[0], more[0]) + lever(&spots[1], more[1]),
        3 => lever(&spots[0], more[0]) + lever(&spots[1], more[1]) + lever(&spots[2], more[2]),
        _ => {
            (lever(&spots[0], more[0]) + lever(&spots[1], more[1]))
                + (lever(&spots[2], more[2]) + lever(&spots[3], more[3]))
        }
    }
}

/// Common signed increment across all active spots, if what they want differs by less than the part
/// `alike` of it: positive if every active spot wants to grow, negative if every active spot wants to
/// shrink, zero otherwise; clamped so no active spot goes below zero.
#[inline(always)]
fn common_step<W: Wide, const N: usize>(c: &[W; N], cur: &[W; N], active: &[W; N], alike: W) -> W {
    let zero = W::zero();
    let big = W::all(f32::MAX);
    let neg_big = W::all(-f32::MAX);
    let (mut c_min, mut c_max, mut min_cur) = (big, neg_big, big);
    for j in 0..N {
        c_min = c_min.min(active[j].pick(c[j], big));
        c_max = c_max.max(active[j].pick(c[j], neg_big));
        min_cur = min_cur.min(active[j].pick(cur[j], big));
    }
    let any = c_min.less(big);
    let step = c_min.max(zero).add(c_max.min(zero));
    let alike = c_max.sub(c_min).less(step.abs().mul(alike));
    any.and(alike).and(step.max(min_cur.neg()))
}

/// Pushes at the first `N` points, one after the other. Where [`Touch::alike`] allows it they first share
/// what all of them want, so that corners which are alike get the same to the last bit and what lands flat
/// stays flat.
/// The new push of each is `most - part * speed`, not below zero; `limits` are these two for each.
/// The result is the push and the turns that the bodies get from all of them, and the new pushes.
///
/// No closure tells the limits: one that is not inlined into a kernel makes a call of each operation.
#[inline(always)]
fn push_points<W: Wide, const N: usize>(
    pairs: &[Eight; PAIRS],
    tilt: Wide3<W>,
    spots: &mut [Spot],
    limits: &[[W; POINTS]; 2],
    [alike, hard]: [W; 2],
) -> (Wide3<W>, [W; N]) {
    let zero = W::zero();
    let mut speeds = [zero; N];
    let mut olds = [zero; N];
    for ((speed, old), spot) in speeds.iter_mut().zip(&mut olds).zip(&*spots) {
        *speed = speed_at(tilt, spot.x.get(), spot.y.get());
        *old = spot.push.get();
    }

    if N == 1 {
        let new = limits[0][0].sub(limits[1][0].mul(speeds[0])).max(zero);
        let more = [new.sub(olds[0]); N];
        spots[0].push.set(new);
        return (lever(&spots[0], more[0]), [new; N]);
    }

    let one = W::all(1.0);
    let half = W::all(0.5);
    let k: [W; PAIRS] = std::array::from_fn(|i| pairs[i].get());
    let mut bases = olds;
    if zero.less(alike).bits() != 0 {
        let (mut active, mut off, mut wants) = ([zero; N], [zero; N], [zero; N]);
        for j in 0..N {
            active[j] = zero.less(limits[1][j]);
            off[j] = row_off::<W, N>(&k, j);
            let denom = one.add(limits[1][j].mul(off[j])).max(half);
            let new = limits[0][j].sub(limits[1][j].mul(speeds[j])).max(zero);
            wants[j] = new.sub(olds[j]).div(denom);
        }
        let common = common_step(&wants, &olds, &active, alike);
        for j in 0..N {
            bases[j] = olds[j].add(active[j].and(common));
            speeds[j] = speeds[j].add(common.mul(off[j]));
        }
    }

    let (mut news, mut delta, mut more) = ([zero; N], [zero; N], [zero; N]);
    for j in 0..N {
        let mut speed = speeds[j];
        for i in 0..j {
            speed = speed.add(k[j * (j - 1) / 2 + i].mul(delta[i]));
        }
        let new = limits[0][j].sub(limits[1][j].mul(speed)).max(zero);
        delta[j] = new.sub(bases[j]);
        news[j] = new;
    }
    // A single pass gives the first points of a hard blow too much, so that what follows would hang on
    // their order.
    if hard.bits() != 0 {
        for pass in 0..PASSES {
            for i in 0..N {
                let j = if pass % 2 == 0 { N - 1 - i } else { i };
                let mut speed = speeds[j];
                for (i, &more) in delta.iter().enumerate().filter(|&(i, _)| i != j) {
                    let (high, low) = (i.max(j), i.min(j));
                    speed = speed.add(k[high * (high - 1) / 2 + low].mul(more));
                }
                let new = limits[0][j].sub(limits[1][j].mul(speed)).max(zero);
                news[j] = hard.pick(new, news[j]);
                delta[j] = news[j].sub(bases[j]);
            }
        }
    }
    for j in 0..N {
        more[j] = news[j].sub(olds[j]);
        spots[j].push.set(news[j]);
    }
    (sum_levers(spots, &more), news)
}

/// A push at a point as one at the middle and turns about the two directions along.
#[inline(always)]
fn lever<W: Wide>(spot: &Spot, push: W) -> Wide3<W> {
    let (x, y): (W, W) = (spot.x.get(), spot.y.get());
    Wide3::new(push, y.mul(push), x.neg().mul(push))
}

/// How gaps change while bodies move: by `all` at the middle, and by `x` and `y` for each metre from
/// it.
struct Shift<W> {
    all: W,
    x: W,
    y: W,
}

impl<W: Wide> Shift<W> {
    /// With `a` and `b` a point as the two bodies saw it when the step began, its gap grows by
    /// `n · (moved_b - moved_a + turned_b b - turned_a a - (b - a))`. Turning the normal back instead
    /// of each point leaves little to do for each. What a point is above the plane through the middle
    /// is left out: it only counts times one less the cosine of a small angle.
    #[inline(always)]
    fn new(
        touch: &Touch,
        turning: Option<&Turning>,
        frame: &Frame<W>,
        [a, b]: &[Moved8<W>; 2],
    ) -> Self {
        let normal = frame.normal;
        let mut between = touch.between.get();
        let (mut na, mut nb) = (a.turn_back(normal) - normal, b.turn_back(normal) - normal);
        let mut middle = frame.middle[0];
        let mut upright = W::zero();
        if let Some(turning) = turning {
            (na, nb) = (
                turning.swinging(0, normal, na, a),
                turning.swinging(1, normal, nb, b),
            );
            middle = turning.middle.get();
            between = turning.between.get();
            let [first, second] = turning.cores.map(|v| v.get::<W>());
            upright = na.dot(normal).mul(first).sub(nb.dot(normal).mul(second));
        }
        let slope = nb - na;
        let all = normal
            .dot(b.moved - a.moved)
            .add(upright)
            .add(nb.dot(between))
            .add(slope.dot(middle));
        Self {
            all,
            x: slope.dot(frame.along[0]),
            y: slope.dot(frame.along[1]),
        }
    }

    #[inline(always)]
    fn known(touch: &Touch) -> Self {
        let [all, x, y] = touch.shift.map(|v| v.get());
        Self { all, x, y }
    }

    #[inline(always)]
    fn note(&self, touch: &mut Touch) {
        for (to, v) in touch.shift.iter_mut().zip([self.all, self.x, self.y]) {
            to.set(v);
        }
    }

    #[inline(always)]
    fn gap(&self, spot: &Spot, x: W, y: W) -> W {
        let shift = self.x.mul(x).add(self.y.mul(y));
        spot.gap.get::<W>().add(self.all).add(shift)
    }
}

/// `v`, but no longer than `most`.
#[inline(always)]
fn shorter<W: Wide>(sq: W, most: W) -> W {
    most.mul(most)
        .less(sq)
        .pick(most.div(sq.sqrt()), W::all(1.0))
}

/// Touch `t` of a head and its spots. `next` is where these begin, at first `head.first[1]`.
///
/// # Safety
/// Nobody else has the head.
#[inline(always)]
unsafe fn touch<'a>(
    work: Work<'a>,
    head: &Head,
    t: usize,
    next: &mut usize,
) -> (&'a mut Touch, &'a mut [Spot]) {
    // SAFETY: the arrays were made as long as all heads need, and what a head points to belongs to it
    // alone.
    unsafe {
        let touch = work.touches.get_mut(head.first[0] as usize + t);
        let spots = work.spots.part(*next, touch.count as usize);
        *next += spots.len();
        (touch, spots)
    }
}

on_widest! {
    /// Pushes with what the last substep needed, which is close to what this one needs.
    ///
    /// # Safety
    /// As for [`push`].
    pub unsafe fn warm(work: Work, which: Range<usize>, states: Shared<State>, weights: &[Weight])
        = warm_wide;
}

#[inline(always)]
unsafe fn warm_wide<W: Wide>(
    work: Work,
    which: Range<usize>,
    states: Shared<State>,
    weights: &[Weight],
) {
    for i in which {
        // SAFETY: the caller promises that nobody else has these heads and their bodies.
        unsafe {
            let head = work.heads.get(i);
            let mut both = Both::<W>::read(head, states, weights);
            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let (touch, spots) = touch(work, head, t, &mut next);
                let frame = Frame::of(touch);
                let roll = head
                    .rolls
                    .then(|| work.rolls.get(head.first[2] as usize + t));
                let [push, turn] = frame.pushes(touch, spots, roll);
                frame.give(&mut both, push, turn);
            }
            both.write(head, states);
        }
    }
}

on_widest! {
    /// Drives what overlaps apart, and keeps what does not from meeting within the substep.
    ///
    /// # Safety
    /// Nobody else has these heads or the bodies that they push meanwhile, and nobody changes the
    /// others.
    pub unsafe fn push(
        work: Work,
        which: Range<usize>,
        states: Shared<State>,
        weights: &[Weight],
        step: &Step,
    ) = push_wide;
}

#[inline(always)]
unsafe fn push_wide<W: Wide>(
    work: Work,
    which: Range<usize>,
    states: Shared<State>,
    weights: &[Weight],
    step: &Step,
) {
    let (zero, one) = (W::zero(), W::all(1.0));
    let per_h = W::all(step.per_h);
    let slowest = W::all(-step.part_speed);
    let soft = [step.fixed, step.contact, step.small]
        .map(|s| [s.mass * s.bias, s.mass, s.impulse].map(W::all));
    for i in which {
        // SAFETY: the caller promises that nobody else has these heads and their bodies.
        unsafe {
            let head = work.heads.get(i);
            let mut both = Both::<W>::read(head, states, weights);
            if head.renewed {
                load_renewed_inertias(work, head, &mut both);
            }
            // What touches something fixed is held more firmly.
            let fixed = both.a.mass.min(both.b.mass).at_most(zero);
            let mut firm: [W; 3] = std::array::from_fn(|i| fixed.pick(soft[0][i], soft[1][i]));
            if head.small != 0 {
                let small = std::array::from_fn(|lane| f32::from(head.small >> lane & 1));
                let small = zero.less(W::from_array(small));
                firm = std::array::from_fn(|i| small.pick(soft[2][i], firm[i]));
            }
            let [rate, mass, lets_go] = firm;
            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let (touch, spots) = touch(work, head, t, &mut next);
                let frame = Frame::of(touch);
                let tilt = frame.tilt(&frame.apart(&both));
                let shift = Shift::<W>::known(touch);
                let mut limits = [[zero; POINTS]; 2];
                for (i, spot) in spots.iter().enumerate() {
                    let (x, y, old) = (spot.x.get(), spot.y.get(), spot.push.get::<W>());
                    let gap = shift.gap(spot, x, y);
                    let apart = zero.less(gap);
                    let bias = apart.pick(gap.mul(per_h), rate.mul(gap).max(slowest));
                    let (part, less) = (apart.pick(one, mass), apart.pick(zero, lets_go));
                    let heavy: W = spot.mass.get();
                    limits[0][i] = old.sub(heavy.mul(bias).add(less.mul(old)));
                    limits[1][i] = heavy.mul(part);
                }
                let alike = [touch.alike.get(), touch.hard.get()];
                let given = match spots.len() {
                    4 => push_points::<W, 4>(&touch.pairs, tilt, spots, &limits, alike).0,
                    3 => push_points::<W, 3>(&touch.pairs, tilt, spots, &limits, alike).0,
                    2 => push_points::<W, 2>(&touch.pairs, tilt, spots, &limits, alike).0,
                    _ => push_points::<W, 1>(&touch.pairs, tilt, spots, &limits, alike).0,
                };
                frame.give_points(&mut both, given);
            }
            both.write(head, states);
        }
    }
}

/// Like [`push_points`], and adds up what friction needs: all pushes, and all of them times how far
/// they are from the middle.
#[inline(always)]
fn hold_points<W: Wide, const N: usize>(
    pairs: &[Eight; PAIRS],
    tilt: Wide3<W>,
    spots: &mut [Spot],
    limits: &[[W; POINTS]; 2],
    alike: [W; 2],
) -> (Wide3<W>, W, W) {
    let (given, news) = push_points::<W, N>(pairs, tilt, spots, limits, alike);
    let (mut pushed, mut levers) = (W::zero(), W::zero());
    for (spot, new) in spots.iter_mut().zip(news) {
        spot.total.set(spot.total.get::<W>().add(new));
        pushed = pushed.add(new);
        levers = levers.add(spot.lever.get::<W>().mul(new));
    }
    (given, pushed, levers)
}

on_widest! {
    /// Takes away again the speed that came from pushing apart, and rubs.
    ///
    /// # Safety
    /// As for [`push`].
    pub unsafe fn hold(
        work: Work,
        which: Range<usize>,
        states: Shared<State>,
        weights: &[Weight],
        step: &Step,
    ) = hold_wide;
}

#[inline(always)]
unsafe fn hold_wide<W: Wide>(
    work: Work,
    which: Range<usize>,
    states: Shared<State>,
    weights: &[Weight],
    step: &Step,
) {
    let zero = W::zero();
    let per_h = W::all(step.per_h);
    for i in which {
        // SAFETY: the caller promises that nobody else has these heads and their bodies.
        unsafe {
            let head = work.heads.get(i);
            let mut both = Both::<W>::read(head, states, weights);
            let moved = head
                .states
                .each_ref()
                .map(|places| gather_moved::<W>(states, places));
            let far = [both.a.flags.bits(), both.b.flags.bits()];
            if far != [0; 2] {
                renew(work, i, &mut both, &moved, far);
            }
            let head = work.heads.get(i);
            let rubs: W = head.friction.get();
            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let (touch, spots) = touch(work, head, t, &mut next);
                let frame = Frame::of(touch);
                let shift = if head.renewed {
                    // The gaps are those of now.
                    Shift::known(touch)
                } else {
                    let turning = head
                        .round
                        .then(|| work.turnings.get(head.first[0] as usize + t));
                    let shift = Shift::new(touch, turning, &frame, &moved);
                    shift.note(touch);
                    shift
                };
                let mut limits = [[zero; POINTS]; 2];
                for (i, spot) in spots.iter().enumerate() {
                    let (x, y, old) = (spot.x.get(), spot.y.get(), spot.push.get::<W>());
                    let bias = shift.gap(spot, x, y).mul(per_h).max(zero);
                    let heavy: W = spot.mass.get();
                    limits[0][i] = old.sub(heavy.mul(bias));
                    limits[1][i] = heavy;
                }
                let mut apart = frame.apart(&both);
                let tilt = frame.tilt(&apart);
                let alike = [touch.alike.get(), touch.hard.get()];
                let (mut given, pushed, levers) = match spots.len() {
                    4 => hold_points::<W, 4>(&touch.pairs, tilt, spots, &limits, alike),
                    3 => hold_points::<W, 3>(&touch.pairs, tilt, spots, &limits, alike),
                    2 => hold_points::<W, 2>(&touch.pairs, tilt, spots, &limits, alike),
                    _ => hold_points::<W, 1>(&touch.pairs, tilt, spots, &limits, alike),
                };

                if head.rolls {
                    // Few contacts do, so these take the way over the bodies.
                    frame.give_points(&mut both, given);
                    given = Wide3::zero();
                    let roll = work.rolls.get_mut(head.first[2] as usize + t);
                    let old: Wide3<W> = roll.impulse.get();
                    let speed = both.b.spin - both.a.spin;
                    let wanted = old - roll.mass.get().times(speed);
                    let most = roll.resists.get::<W>().mul(pushed);
                    let new = wanted * shorter(wanted.dot(wanted), most);
                    roll.impulse.set(new);
                    both.turn(new - old, new - old);
                    apart = frame.apart(&both);
                }

                let old: W = touch.twist.get();
                let speed = frame.normal.dot(apart.spin);
                let [a, b, c] = &touch.twists;
                let speed = speed.add(Wide3::new(a.get(), b.get(), c.get()).dot(given));
                let most = rubs.mul(levers);
                let new = old.sub(touch.twist_mass.get::<W>().mul(speed));
                let new = new.min(most).max(most.neg());
                touch.twist.set(new);
                let twist = new.sub(old);

                // Friction comes last, which keeps stacks steadier.
                let [first, second] = frame.along;
                let mut slips = [zero; 2];
                for (i, along) in [first, second].into_iter().enumerate() {
                    let [a, b, c, d] = &touch.slips;
                    let from_points = Wide3::new(a[i].get(), b[i].get(), c[i].get()).dot(given);
                    let speed = along.dot(apart.speed).sub(touch.belt[i].get());
                    slips[i] = speed.add(from_points).add(d[i].get::<W>().mul(twist));
                }
                let [sx, sy] = slips;
                let [xx, xy, yy] = touch.friction_mass.map(|m| m.get::<W>());
                let old = touch.friction.map(|m| m.get::<W>());
                let x = old[0].sub(xx.mul(sx).add(xy.mul(sy)));
                let y = old[1].sub(xy.mul(sx).add(yy.mul(sy)));
                let less = shorter(x.mul(x).add(y.mul(y)), rubs.mul(pushed));
                let (x, y) = (x.mul(less), y.mul(less));
                touch.friction[0].set(x);
                touch.friction[1].set(y);
                frame.give(
                    &mut both,
                    frame.normal * given.x + first * x.sub(old[0]) + second * y.sub(old[1]),
                    frame.normal * twist + first * given.y + second * given.z,
                );
            }
            both.write(head, states);
        }
    }
}

on_widest! {
    /// Lets what came in fast fly off again, see [`Plain::bounce`].
    ///
    /// # Safety
    /// As for [`push`].
    pub unsafe fn bounce(
        work: Work,
        which: Range<usize>,
        states: Shared<State>,
        weights: &[Weight],
        step: &Step,
    ) = bounce_wide;
}

/// Bounces at the first `N` points: extracts the shared symmetric bounce across all active points
/// first, then finishes any asymmetric residual with a single Gauss-Seidel sweep.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn bounce_points<W: Wide, const N: usize>(
    pairs: &[Eight; PAIRS],
    tilt: Wide3<W>,
    shift: &Shift<W>,
    spots: &mut [Spot],
    fly: &mut Fly,
    part: W,
    per_h: W,
    fast: W,
) -> Wide3<W> {
    let zero = W::zero();
    let any = zero.less(part);
    let mut speeds = [zero; N];
    let mut olds = [zero; N];
    let mut totals = [zero; N];
    let mut backs = [zero; N];
    let mut stoppings = [zero; N];
    let mut biases = [zero; N];
    let mut masses = [zero; N];
    let mut flies_mask = [any; N];
    for j in 0..N {
        let spot = &spots[j];
        let (x, y) = (spot.x.get(), spot.y.get());
        olds[j] = spot.push.get();
        totals[j] = spot.total.get();
        backs[j] = fly.bounced[j].get();
        let met: W = fly.speed[j].get();
        // Lanes that do not bounce are not pushed.
        masses[j] = any.pick(spot.mass.get(), zero);
        stoppings[j] = totals[j].sub(backs[j]);
        let flies = any.and(met.less(fast)).and(zero.less(stoppings[j]));
        flies_mask[j] = flies;
        let gap_bias = shift.gap(spot, x, y).mul(per_h).max(zero);
        biases[j] = flies.pick(part.mul(met), gap_bias);
        speeds[j] = speed_at(tilt, x, y);
    }

    if N == 1 {
        let more = olds[0]
            .sub(masses[0].mul(speeds[0].add(biases[0])))
            .max(zero)
            .sub(olds[0]);
        let stops = masses[0].mul(speeds[0]).neg().max(zero).min(more.max(zero));
        let most = part.mul(stoppings[0].add(stops)).sub(backs[0]).max(zero);
        let more = flies_mask[0].pick(more.min(stops.add(most)), more);
        spots[0].push.set(olds[0].add(more));
        spots[0].total.set(totals[0].add(more));
        fly.bounced[0].set(backs[0].add(more.sub(stops)));
        return lever(&spots[0], more);
    }

    let one = W::all(1.0);
    let half = W::all(0.5);
    let k: [W; PAIRS] = std::array::from_fn(|i| pairs[i].get());
    let mut active = [zero; N];
    let mut off = [zero; N];
    let mut c_each = [zero; N];
    for j in 0..N {
        active[j] = zero.less(masses[j]);
        off[j] = row_off::<W, N>(&k, j);
        let denom = one.add(masses[j].mul(off[j])).max(half);
        let unc = olds[j]
            .sub(masses[j].mul(speeds[j].add(biases[j])))
            .max(zero)
            .sub(olds[j]);
        let stops = masses[j].mul(speeds[j]).neg().max(zero).min(unc.max(zero));
        let most = part.mul(stoppings[j].add(stops)).sub(backs[j]).max(zero);
        let target = flies_mask[j].pick(unc.min(stops.add(most)), unc);
        c_each[j] = target.div(denom);
    }
    let common = common_step(&c_each, &olds, &active, W::all(f32::MAX));

    let (mut gave, mut delta) = ([zero; N], [zero; N]);
    for j in 0..N {
        let g0 = active[j].and(common);
        let mut speed = speeds[j].add(common.mul(off[j]));
        for i in 0..j {
            speed = speed.add(k[j * (j - 1) / 2 + i].mul(delta[i]));
        }
        let more = olds[j]
            .sub(masses[j].mul(speed.add(biases[j])))
            .max(zero)
            .sub(olds[j]);
        // Of that, what still stops it.
        let stops = masses[j].mul(speed).neg().max(zero).min(more.max(zero));
        let most = part.mul(stoppings[j].add(stops)).sub(backs[j]).max(zero);
        let more = flies_mask[j].pick(more.min(stops.add(most)), more);
        delta[j] = more.sub(g0);
        gave[j] = more;
        spots[j].push.set(olds[j].add(more));
        spots[j].total.set(totals[j].add(more));
        fly.bounced[j].set(backs[j].add(more.sub(stops)));
    }
    sum_levers(spots, &gave)
}

#[inline(always)]
unsafe fn bounce_wide<W: Wide>(
    work: Work,
    which: Range<usize>,
    states: Shared<State>,
    weights: &[Weight],
    step: &Step,
) {
    let per_h = W::all(step.per_h);
    let fast = W::all(-BOUNCE_SPEED);
    for i in which {
        // SAFETY: the caller promises that nobody else has these heads and their bodies.
        unsafe {
            let head = work.heads.get(i);
            if !head.bounces {
                continue;
            }
            let mut both = Both::<W>::read(head, states, weights);
            if head.renewed {
                load_renewed_inertias(work, head, &mut both);
            }
            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let (touch, spots) = touch(work, head, t, &mut next);
                let fly = work.flies.get_mut(head.first[3] as usize + t);
                let part: W = fly.bounce.get();
                let frame = Frame::of(touch);
                let tilt = frame.tilt(&frame.apart(&both));
                let shift = Shift::<W>::known(touch);
                let given = match spots.len() {
                    4 => bounce_points::<W, 4>(
                        &touch.pairs,
                        tilt,
                        &shift,
                        spots,
                        fly,
                        part,
                        per_h,
                        fast,
                    ),
                    3 => bounce_points::<W, 3>(
                        &touch.pairs,
                        tilt,
                        &shift,
                        spots,
                        fly,
                        part,
                        per_h,
                        fast,
                    ),
                    2 => bounce_points::<W, 2>(
                        &touch.pairs,
                        tilt,
                        &shift,
                        spots,
                        fly,
                        part,
                        per_h,
                        fast,
                    ),
                    _ => bounce_points::<W, 1>(
                        &touch.pairs,
                        tilt,
                        &shift,
                        spots,
                        fly,
                        part,
                        per_h,
                        fast,
                    ),
                };
                frame.give_points(&mut both, given);
            }
            both.write(head, states);
        }
    }
}

/// What lanes without a contact or without so many manifolds read.
static NO_MANIFOLD: Manifold = Manifold {
    normal: Vec3::ZERO,
    count: 0,
    between: Vec3::ZERO,
    triangle: 0,
    bases: [0.0; POINTS],
    features: [0; POINTS],
    points: [Point {
        a: Vec3::ZERO,
        gap: 0.0,
    }; POINTS],
    pushes: Pushes {
        friction: Vec3::ZERO,
        twist: 0.0,
        rolling: Vec3::ZERO,
        met: 0.0,
        last: [0.0; POINTS],
        total: [0.0; POINTS],
    },
};

on_widest! {
    /// Reads the contacts of these heads.
    ///
    /// # Safety
    /// Nobody else has these heads meanwhile, and nobody changes their contacts or a body.
    pub unsafe fn prepare(
        work: Work,
        which: Range<usize>,
        contacts: Shared<Contact>,
        bodies: &Bodies,
        states: Shared<State>,
        step: &Step,
    ) = prepare_wide;
}

#[inline(always)]
unsafe fn prepare_wide<W: Wide>(
    work: Work,
    which: Range<usize>,
    contacts: Shared<Contact>,
    bodies: &Bodies,
    states: Shared<State>,
    step: &Step,
) {
    let (zero, one) = (W::zero(), W::all(1.0));
    // Where what stands is.
    let still = (bodies.weights.len() - 1) as u32;
    for i in which {
        // SAFETY: the caller promises that nobody else has these heads and contacts. The order has
        // each contact once.
        unsafe {
            let order = &work.order[i];
            if let Some(later) = work.order.get(i + 2) {
                for &c in later.iter().filter(|&&c| c != NONE) {
                    fetch_contact(contacts.place(c as usize));
                }
            }
            for &c in order.iter().filter(|&&c| c != NONE) {
                bodies.follow(contacts.get_mut(c as usize));
            }
            let head = work.heads.get_mut(i);
            let (mut friction, mut rolling, mut bounce) = ([0.0; 8], [0.0; 8], [0.0; 8]);
            let mut belts = [[0.0; 8]; 3];
            let mut least = [f32::MIN; 8];
            head.states = [[still; LANES]; 2];
            head.pushed = [0; 2];
            head.round = false;
            head.renewed = false;
            head.surfaces = false;
            head.small = 0;
            let mut ahead = 0u8;
            for (lane, &c) in order.iter().enumerate().filter(|(_, c)| **c != NONE) {
                let contact = contacts.get(c as usize);
                head.surfaces |= contact.surface.is_some();
                ahead |= u8::from(contact.flags & contact_flag::AHEAD != 0) << lane;
                friction[lane] = contact.friction;
                rolling[lane] = contact.rolling;
                bounce[lane] = contact.bounce;
                belts[0][lane] = contact.belt.x;
                belts[1][lane] = contact.belt.y;
                belts[2][lane] = contact.belt.z;
                let mut flags = 0;
                for side in 0..2 {
                    let place = bodies.place(contact.bodies[side]).min(still);
                    let has = bodies.weights[place as usize].flags;
                    head.states[side][lane] = place;
                    head.pushed[side] |= u8::from(has & flag::DYNAMIC != 0) << lane;
                    flags |= has;
                }
                head.small |= u8::from(flags & flag::SMALL != 0) << lane;
                head.round |= flags & (flag::ROUND | flag::ON_BALLS) != 0;
                if flags & flag::STOPPED != 0 {
                    // What was stopped on its way in stands a hair off, so that it is not thrown back.
                    least[lane] = STOPPED_GAP;
                }
            }
            let resists = W::from_array(rolling);
            let bounce = W::from_array(bounce);
            let least = W::from_array(least);
            let belt = Wide3::new(
                W::from_array(belts[0]),
                W::from_array(belts[1]),
                W::from_array(belts[2]),
            );
            head.friction = Eight(friction);
            let both = Both::<W>::read(head, states, bodies.weights);
            let fixed = both.a.mass.min(both.b.mass).at_most(zero);
            let mut turning = Turning::default();
            let swings = if head.round {
                Some(axles(&mut turning, head, ahead, bodies, &both, step))
            } else {
                None
            };

            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let mut manifolds = [&NO_MANIFOLD; LANES];
                for (lane, &c) in order.iter().enumerate().filter(|(_, c)| **c != NONE) {
                    if let Some(m) = contacts.get(c as usize).manifolds().get(t) {
                        manifolds[lane] = m;
                    }
                }
                let most = manifolds.iter().map(|m| m.count).max().unwrap_or(0);
                work.touches.get_mut(head.first[0] as usize + t).count = most;
                let (touch, spots) = touch(work, head, t, &mut next);

                let [nx, ny, nz, _, bx, by, bz, _] =
                    W::read_columns(manifolds.map(|m| std::ptr::from_ref(m).cast()));
                let (normal, between) = (Wide3::new(nx, ny, nz), Wide3::new(bx, by, bz));
                let pushed: [*const [f32; LANES]; LANES] =
                    manifolds.map(|m| std::ptr::from_ref(&m.pushes).cast());
                let [fx, fy, fz, twist, rx, ry, rz, met_before] = W::read_columns(pushed);
                let [push0, push1, push2, push3, ..] =
                    W::read_columns(pushed.map(|m| m.wrapping_add(1)));
                let pushes = [push0, push1, push2, push3];
                let friction = Wide3::new(fx, fy, fz);
                let counts = W::from_array(manifolds.map(|m| m.count as f32));
                let first = square(normal);
                let second = normal.cross(first);

                let (mut points, mut gaps) = ([Wide3::zero(); POINTS], [zero; POINTS]);
                let (mut middle, mut weights) = (Wide3::zero(), zero);
                let mut read = [zero; LANES];
                for (p, spot) in spots.iter_mut().enumerate() {
                    if p % 2 == 0 {
                        // Two points are eight numbers.
                        let two =
                            manifolds.map(|m| std::ptr::from_ref(&m.points).cast::<[f32; 8]>());
                        read = W::read_columns(two.map(|m| m.wrapping_add(p / 2)));
                    }
                    let [ax, ay, az, gap] = if p % 2 == 0 {
                        [read[0], read[1], read[2], read[3]]
                    } else {
                        [read[4], read[5], read[6], read[7]]
                    };
                    let is = W::all(p as f32).less(counts);
                    let a = Wide3::new(ax, ay, az);
                    let lift = W::all(STOPPED_FROM).less(gap);
                    let gap = lift.pick(gap.max(least), gap);
                    // Points that are about to touch count too, the less the farther they are, so that
                    // the middle glides instead of jumping when one begins to.
                    let weight = W::all(2.0).sub(gap.mul(W::all(1.0 / SPECULATIVE)));
                    let weight = is.and(weight.max(W::all(LEAST_WEIGHT)).min(one));
                    middle = middle + a * weight;
                    weights = weights.add(weight);
                    points[p] = a;
                    gaps[p] = is.and(gap);
                    spot.push.set(is.and(pushes[p]));
                }
                let begun = middle * one_over(weights, zero.less(weights));
                let mut middle = begun;
                if let Some(swings) = &swings {
                    turning.middle.set(middle);
                    turning.between.set(between);
                    *work.turnings.get_mut(head.first[0] as usize + t) = turning;
                    let arms = [middle, middle + between];
                    for (i, (axle, swing, by)) in swings.iter().enumerate() {
                        let arm = arms[i] - normal * turning.cores[i].get();
                        middle = middle + swung(*axle, *swing, arm) + turned_by(*by, arm);
                    }
                }
                touch.normal.set(normal);
                touch.along.set(first);
                touch.middle.set(middle);
                touch.between.set(between);
                touch.friction[0].set(friction.dot(first));
                touch.friction[1].set(friction.dot(second));
                touch.belt[0].set(belt.dot(first));
                touch.belt[1].set(belt.dot(second));
                touch.twist.set(twist);
                touch.shift = [Eight::default(); 3];

                let frame = Frame {
                    normal,
                    along: [first, second],
                    middle: [middle, middle + between],
                };
                let matrix = weigh(touch, &frame, &both, zero.less(weights));
                let tilt = frame.tilt(&frame.apart(&both));
                let mut speeds = [Eight::default(); POINTS];
                let mut met = zero;
                let mut answers = [Wide3::zero(); POINTS];
                for (p, spot) in spots.iter_mut().enumerate() {
                    let is = W::all(p as f32).less(counts);
                    let from = points[p] - begun;
                    let (x, y) = (is.and(from.dot(first)), is.and(from.dot(second)));
                    answers[p] =
                        weigh_spot(&mut touch.pairs, spot, &matrix, &answers, (p, is), [x, y]);
                    spot.gap.set(gaps[p]);
                    spot.total.set(zero);
                    let speed = speed_at(tilt, x, y);
                    met = met.max(is.and(speed.neg()));
                    speeds[p].set(speed);
                }
                touch.met.set(met);
                let hard = W::all(HARD_LANDING).less(met.max(met_before));
                let alike = hard.and(W::all(ALIKE));
                touch.alike.set(fixed.pick(W::all(f32::MAX), alike));
                touch.hard.set(fixed.pick(zero, hard));

                if head.rolls {
                    let roll = work.rolls.get_mut(head.first[2] as usize + t);
                    let resists = zero.less(counts).and(resists);
                    let old = Wide3::new(rx, ry, rz);
                    roll.resists.set(resists);
                    roll.mass.set(both.ia.plus(&both.ib).inverse());
                    let rolls = zero.less(resists);
                    roll.impulse.set(Wide3::pick(rolls, old, Wide3::zero()));
                }
                if head.bounces {
                    let fly = work.flies.get_mut(head.first[3] as usize + t);
                    fly.bounce.set(bounce);
                    fly.speed = speeds;
                    fly.bounced = [Eight::default(); POINTS];
                }
            }
        }
    }
}

/// Works out how the two bodies answer to friction, for where its middle is and how hard they are to turn.
/// Gives what they answer to a push at the middle and to turns about the directions along. `is` tells
/// which lanes have points.
#[inline(always)]
fn weigh<W: Wide>(touch: &mut Touch, frame: &Frame<W>, both: &Both<W>, is: W) -> Sym8<W> {
    let zero = W::zero();
    let mass = both.a.mass.add(both.b.mass);
    let together = both.ia.plus(&both.ib);
    let (normal, [first, second]) = (frame.normal, frame.along);

    // To a push at the middle and to turns about the directions along: each with the arms that it
    // turns them by.
    let [a, b] = frame.middle;
    let (arm_a, arm_b) = (a.cross(normal), b.cross(normal));
    let (turn_a, turn_b) = (both.ia.times(arm_a), both.ib.times(arm_b));
    let gain = turn_a + turn_b;
    let (turn_x, turn_y) = (together.times(first), together.times(second));
    let matrix = Sym8 {
        xx: mass.add(arm_a.dot(turn_a)).add(arm_b.dot(turn_b)),
        xy: gain.dot(first),
        xz: gain.dot(second),
        yy: first.dot(turn_x),
        yz: first.dot(turn_y),
        zz: second.dot(turn_y),
    };
    let of_normal = [gain, turn_x, turn_y].map(|turn| turn.dot(normal));
    for (to, v) in touch.twists.iter_mut().zip(of_normal) {
        to.set(v);
    }
    let heavy = normal.dot(together.times(normal));
    touch.twist_mass.set(one_over(heavy, zero.less(heavy)));

    // The same for friction, which pushes along at the middle.
    let (ax, ay) = (a.cross(first), a.cross(second));
    let (bx, by) = (b.cross(first), b.cross(second));
    let (ax2, ay2) = (both.ia.times(ax), both.ia.times(ay));
    let (bx2, by2) = (both.ib.times(bx), both.ib.times(by));
    let xx = mass.add(ax.dot(ax2)).add(bx.dot(bx2));
    let yy = mass.add(ay.dot(ay2)).add(by.dot(by2));
    let xy = ax.dot(ay2).add(bx.dot(by2));
    for (i, (a, b)) in [(ax2, bx2), (ay2, by2)].into_iter().enumerate() {
        let both = a + b;
        touch.slips[0][i].set(arm_a.dot(a).add(arm_b.dot(b)));
        touch.slips[1][i].set(both.dot(first));
        touch.slips[2][i].set(both.dot(second));
        touch.slips[3][i].set(both.dot(normal));
    }
    let det = xx.mul(yy).sub(xy.mul(xy));
    let s = one_over(det, is.and(W::zero().less(det)));
    touch.friction_mass[0].set(s.mul(yy));
    touch.friction_mass[1].set(s.mul(xy).neg());
    touch.friction_mass[2].set(s.mul(xx));

    matrix
}

/// Puts the spot `p`, which the lanes `is` have, `x` and `y` from the middle, and works out how the two
/// bodies answer to a push there. `matrix` is from [`weigh`]. What it gives is for the spots after it,
/// which get it as `answers`: from it follow the speeds that they get.
#[inline(always)]
fn weigh_spot<W: Wide>(
    pairs: &mut [Eight; PAIRS],
    spot: &mut Spot,
    matrix: &Sym8<W>,
    answers: &[Wide3<W>; POINTS],
    (p, is): (usize, W),
    [x, y]: [W; 2],
) -> Wide3<W> {
    let answer = matrix.times(Wide3::new(W::all(1.0), y, x.neg()));
    let heavy = speed_at(answer, x, y);
    for (q, before) in answers.iter().enumerate().take(p) {
        pairs[p * (p - 1) / 2 + q].set(is.and(speed_at(*before, x, y)));
    }
    spot.x.set(x);
    spot.y.set(y);
    spot.mass
        .set(one_over(heavy, is.and(W::zero().less(heavy))));
    spot.lever.set(x.mul(x).add(y.mul(y)).sqrt());
    answer
}

/// Restores rotated inverse inertias saved by [`renew`] for lanes that rolled (`flag::TURNS`)
/// without resetting (`!flag::AFRESH`) and have no locked rotation axes.
#[inline(always)]
unsafe fn load_renewed_inertias<W: Wide>(work: Work, head: &Head, both: &mut Both<W>) {
    // SAFETY: `head.renewed` is set only after `turnings[head.first[0]]` has been written.
    let start = unsafe { work.turnings.get(head.first[0] as usize) };
    let use_saved = |flags: W| {
        let lanes = flags.to_array().map(|f| {
            let b = f.to_bits();
            let keep = b & flag::TURNS != 0 && b & (flag::AFRESH | 0b11_1000) == 0;
            f32::from_bits(if keep { u32::MAX } else { 0 })
        });
        W::from_array(lanes)
    };
    both.ia = Sym8::pick(use_saved(both.a.flags), &start.inertias[0].get(), &both.ia);
    both.ib = Sym8::pick(use_saved(both.b.flags), &start.inertias[1].get(), &both.ib);
}

/// Moves the points of a head to where the bodies have taken them, and weighs them there. `far` has a
/// bit for each first and each second body with [`flag::TURNS`].
///
/// A point goes with the one of the two that turns faster, as that is most likely the one whose corner
/// it is. Seen from both bodies it is in one place, so they gain no turning together.
///
/// What they have pushed so far is changed to what the same push does there: otherwise not just what
/// was given would be taken away again if it was too much, which leaves a speed that nobody gave. With
/// [`flag::AFRESH`] they have not pushed yet: that body has already lost what it got in this substep,
/// see [`super::moves::renew`], and here the other loses its part of it.
///
/// # Safety
/// Nobody else has the head.
#[inline(always)]
unsafe fn renew<W: Wide>(
    work: Work,
    i: usize,
    both: &mut Both<W>,
    moved: &[Moved8<W>; 2],
    far: [u32; 2],
) {
    let which = |bits: u32| {
        let lanes: [f32; LANES] =
            std::array::from_fn(|i| f32::from_bits(if bits >> i & 1 != 0 { u32::MAX } else { 0 }));
        W::from_array(lanes)
    };
    let faster = both
        .b
        .spin
        .dot(both.b.spin)
        .at_most(both.a.spin.dot(both.a.spin));
    let with_a = which(far[0] & !far[1]).or(which(far[0] & far[1]).and(faster));
    let either = which(far[0] | far[1]);
    let afresh = [both.a.flags, both.b.flags].map(|flags| {
        let lanes = flags.to_array().into_iter().enumerate();
        lanes.fold(0u32, |all, (i, bits)| {
            all | u32::from(bits.to_bits() & flag::AFRESH != 0) << i
        })
    });
    let anew = which(afresh[0] | afresh[1]);
    let less = |all: W| anew.pick(W::zero(), all);
    // SAFETY: the caller promises that nobody else has the head.
    unsafe {
        let head = work.heads.get_mut(i);
        let (a, b) = (both.a, both.b);
        let (old_ia, old_ib) = if head.renewed {
            let start = work.turnings.get(head.first[0] as usize);
            (start.inertias[0].get(), start.inertias[1].get())
        } else {
            (both.ia, both.ib)
        };
        let unlocked = |flags: W| {
            flags
                .to_array()
                .into_iter()
                .enumerate()
                .fold(0u32, |all, (i, bits)| {
                    all | u32::from(bits.to_bits() & 0b11_1000 == 0) << i
                })
        };
        let rot_a = which(far[0] & !afresh[0] & unlocked(both.a.flags));
        let rot_b = which(far[1] & !afresh[1] & unlocked(both.b.flags));
        let new_ia = Sym8::pick(rot_a, &both.ia.rotate(&moved[0]), &both.ia);
        let new_ib = Sym8::pick(rot_b, &both.ib.rotate(&moved[1]), &both.ib);
        both.ia = new_ia;
        both.ib = new_ib;
        let mut next = head.first[1] as usize;
        for t in 0..head.touches as usize {
            let (touch, spots) = touch(work, head, t, &mut next);
            let start = work.turnings.get_mut(head.first[0] as usize + t);
            if !head.renewed {
                if !head.round {
                    *start = Turning::default();
                    start.middle = touch.middle;
                    start.between = touch.between;
                }
                for (to, spot) in start.spots.iter_mut().zip(&*spots) {
                    *to = [spot.x, spot.y, spot.gap];
                }
            }
            start.inertias[0].set(new_ia);
            start.inertias[1].set(new_ib);
            let frame = Frame::of(touch);
            let mut roll = head
                .rolls
                .then(|| work.rolls.get_mut(head.first[2] as usize + t));
            let had = frame.pushes(touch, spots, roll.as_deref());
            let all = spots.iter_mut().map(|spot| &mut spot.push);
            for push in all.chain(&mut touch.friction).chain([&mut touch.twist]) {
                push.set(less(push.get()));
            }
            if let Some(roll) = &mut roll {
                roll.mass.set(both.ia.plus(&both.ib).inverse());
                let all = roll.impulse.get();
                roll.impulse.set(Wide3::pick(anew, Wide3::zero(), all));
            }
            let shift = Shift::new(touch, Some(start), &frame, moved);
            touch.shift = [Eight::default(); 3];

            let (middle, between): (Wide3<W>, Wide3<W>) = (start.middle.get(), start.between.get());
            let moves = moved[0].moved - moved[1].moved;
            let now = start.went(middle, between, moves, moved, with_a, frame.normal);
            touch
                .middle
                .set(Wide3::pick(either, now, touch.middle.get()));
            touch
                .between
                .set(Wide3::pick(either, between + moves, touch.between.get()));
            let there = Frame::of(touch);
            let is = W::zero().less(spots[0].mass.get());
            let matrix = weigh(touch, &there, both, is);
            let mut answers = [Wide3::zero(); POINTS];
            for (p, spot) in spots.iter_mut().enumerate() {
                let [x, y, gap] = &start.spots[p];
                let (x, y): (W, W) = (x.get(), y.get());
                let new = shift.all.add(shift.x.mul(x)).add(shift.y.mul(y));
                spot.gap.set(gap.get::<W>().add(new));
                let arm = middle + frame.along[0] * x + frame.along[1] * y;
                let from = start.went(arm, between, moves, moved, with_a, frame.normal) - now;
                let is = W::zero().less(spot.mass.get());
                let x = is.and(from.dot(frame.along[0]));
                let y = is.and(from.dot(frame.along[1]));
                let at = [either.pick(x, spot.x.get()), either.pick(y, spot.y.get())];
                answers[p] = weigh_spot(&mut touch.pairs, spot, &matrix, &answers, (p, is), at);
            }

            let has = there.pushes(touch, spots, roll.as_deref());
            let [a, b] = there.middle;
            let [old_a, old_b] = frame.middle;
            both.push(has[0] - had[0]);
            both.a.spin = both.a.spin
                - (new_ia.times(a.cross(has[0]) + has[1])
                    - old_ia.times(old_a.cross(had[0]) + had[1]));
            both.b.spin = both.b.spin
                + (new_ib.times(b.cross(has[0]) + has[1])
                    - old_ib.times(old_b.cross(had[0]) + had[1]));
        }
        for (now, then, afresh) in [(&mut both.a, a, afresh[0]), (&mut both.b, b, afresh[1])] {
            now.velocity = Wide3::pick(which(afresh), then.velocity, now.velocity);
            now.spin = Wide3::pick(which(afresh), then.spin, now.spin);
        }
        head.renewed = true;
    }
}

impl Turning {
    /// Where the end of an arm from the first centre has gone, from where that is now: with the first
    /// body, or with the second. `between` is from the second centre to the first when the step began,
    /// and `moves` is how much that has grown.
    #[inline(always)]
    fn went<W: Wide>(
        &self,
        arm: Wide3<W>,
        between: Wide3<W>,
        moves: Wide3<W>,
        moved: &[Moved8<W>; 2],
        with_first: W,
        normal: Wide3<W>,
    ) -> Wide3<W> {
        let a = arm + self.change(0, arm, &moved[0], normal);
        let b = arm + self.change(1, arm + between, &moved[1], normal) - moves;
        Wide3::pick(with_first, a, b)
    }

    /// How an arm of a body that turned has changed.
    #[inline(always)]
    fn change<W: Wide>(
        &self,
        side: usize,
        arm: Wide3<W>,
        moved: &Moved8<W>,
        normal: Wide3<W>,
    ) -> Wide3<W> {
        let axle: Wide3<W> = self.axles[side].get();
        let swings = arm - normal * self.cores[side].get();
        let swung = swung(axle, moved.turn(axle) - axle, swings);
        Wide3::pick(self.are[side].get(), swung, moved.turn(swings) - swings)
    }

    /// The other way round: how the direction `n` has changed as the body sees it, which is `v` for what is
    /// not round. An arm times this is how far the arm has changed along `n`.
    #[inline(always)]
    fn swinging<W: Wide>(
        &self,
        side: usize,
        n: Wide3<W>,
        v: Wide3<W>,
        moved: &Moved8<W>,
    ) -> Wide3<W> {
        let axle: Wide3<W> = self.axles[side].get();
        let now = moved.turn(axle);
        Wide3::pick(self.are[side].get(), swung(now, axle - now, n), v)
    }
}

/// See [`super::plain::swung`].
#[inline(always)]
fn swung<W: Wide>(axle: Wide3<W>, by: Wide3<W>, arm: Wide3<W>) -> Wide3<W> {
    let (along, more) = (axle.dot(arm), W::all(0.5).mul(by.dot(arm)));
    let sq = by.dot(by);
    let bent = along
        .add(more)
        .mul(sq.div(W::all(4.0).sub(sq).max(W::all(LEAST_TURNED))));
    by * along.sub(more) - axle * more.add(more) - (axle + axle + by) * bent
}

/// See [`super::plain::turned_by`].
#[inline(always)]
fn turned_by<W: Wide>(by: Wide3<W>, arm: Wide3<W>) -> Wide3<W> {
    let (one, aside) = (W::all(1.0), by.cross(arm));
    let sq = arm.dot(arm);
    let more = aside.dot(aside).mul(one_over(sq, W::zero().less(sq)));
    let long = one.add(more).sqrt();
    let less = more.div(one.add(long));
    (aside - arm * less) * one.div(long)
}

/// Fills in the axles of `turning`. Gives the axles and how far their ends will have swung
/// halfway through the step, zero for what is not round, and how far a body on balls turns until then.
///
/// Arms from halfway push a body in the right direction on average. With those from the beginning a
/// top sinks, as its weight always pulls it over to where it leaned before. But both bodies of a
/// contact must see it in the same place, or together they would turn faster by themselves, so this
/// is only for what touches something that is not pushed. Points that are those of later already, in the
/// lanes `ahead`, stay as they are: moved on twice they push a cone that rolls on its side ever faster.
#[inline(always)]
fn axles<W: Wide>(
    turning: &mut Turning,
    head: &Head,
    ahead: u8,
    bodies: &Bodies,
    both: &Both<W>,
    step: &Step,
) -> [(Wide3<W>, Wide3<W>, Wide3<W>); 2] {
    let half = W::all(0.5 * step.dt);
    let mut are = [[0u32; LANES]; 2];
    let mut alone = [[0u32; LANES]; 2];
    let mut ways = [[[0.0; LANES]; 3]; 2];
    let mut cores = [[0.0; LANES]; 2];
    for side in 0..2 {
        for lane in 0..LANES {
            let place = head.states[side][lane] as usize;
            let flags = bodies.weights[place].flags;
            if flags & (flag::ROUND | flag::ON_BALLS) == 0 {
                continue;
            }
            if flags & flag::ROUND != 0 {
                are[side][lane] = u32::MAX;
            }
            let stays = head.pushed[1 - side] | ahead;
            if stays >> lane & 1 == 0 && flags & flag::JOINTED == 0 {
                alone[side][lane] = u32::MAX;
            }
            let core = bodies.tumbles[place].core;
            cores[side][lane] = if side == 0 { core } else { -core };
            let axle = bodies.tumbles[place].axle.to_array();
            for (to, v) in ways[side].iter_mut().zip(axle) {
                to[lane] = v;
            }
        }
    }
    turning.cores = cores.map(Eight);
    let mut out = [(Wide3::zero(), Wide3::zero(), Wide3::zero()); 2];
    for (side, spin) in [both.a.spin, both.b.spin].into_iter().enumerate() {
        let [x, y, z] = ways[side].map(W::from_array);
        let axle = Wide3::new(x, y, z);
        turning.axles[side].set(axle);
        turning.are[side] = Eight(are[side].map(f32::from_bits));
        let there = axle + spin.cross(axle) * half;
        let sq = there.dot(there);
        let there = there * one_over(sq.sqrt(), W::zero().less(sq));
        let alone = W::from_array(alone[side].map(f32::from_bits));
        let round = turning.are[side].get::<W>();
        out[side] = (
            axle,
            Wide3::pick(alone, there - axle, Wide3::zero()),
            Wide3::pick(
                round,
                Wide3::zero(),
                Wide3::pick(alone, spin * half, Wide3::zero()),
            ),
        );
    }
    out
}

/// See [`crate::math::square`].
#[inline(always)]
fn square<W: Wide>(n: Wide3<W>) -> Wide3<W> {
    let zero = W::zero();
    let long = W::all(0.57735);
    let flat = long.at_most(n.x.abs()).or(long.at_most(n.y.abs()));
    let v = Wide3::new(
        flat.pick(n.y, zero),
        flat.pick(n.x.neg(), n.z),
        flat.pick(zero, n.y.neg()),
    );
    let sq = v.dot(v);
    v * one_over(sq.sqrt(), zero.less(sq))
}

on_widest! {
    /// Writes into the contacts of these heads what the next step begins with.
    ///
    /// # Safety
    /// Nobody else has these heads or their contacts meanwhile.
    pub unsafe fn store(work: Work, which: Range<usize>, contacts: Shared<Contact>) = store_wide;
}

#[inline(always)]
unsafe fn store_wide<W: Wide>(work: Work, which: Range<usize>, contacts: Shared<Contact>) {
    for i in which {
        // SAFETY: the caller promises that nobody else has these heads and contacts. The order has
        // each contact once.
        unsafe {
            if let Some(later) = work.order.get(i + 2) {
                let lines = if work.heads.get(i + 2).surfaces {
                    0..1
                } else {
                    5..6
                };
                for &c in later.iter().filter(|&&c| c != NONE) {
                    // Another thread may be changing it.
                    fetch_at(contacts.place(c as usize), lines.clone());
                }
            }
            let head = work.heads.get(i);
            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let (mut has, mut rows) = (0u8, [std::ptr::null_mut::<[f32; LANES]>(); LANES]);
                for (lane, &c) in work.order[i]
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| **c != NONE)
                {
                    let contact = contacts.get_mut(c as usize);
                    let manifold = if head.surfaces {
                        contact.manifolds_mut().get_mut(t)
                    } else {
                        // Without a look at whether it is a surface, only one line is needed.
                        Some(&mut contact.manifold)
                    };
                    if let Some(m) = manifold {
                        has |= 1 << lane;
                        rows[lane] = std::ptr::from_mut(&mut m.pushes).cast();
                    }
                }
                let (touch, spots) = touch(work, head, t, &mut next);
                let (normal, first): (Wide3<W>, Wide3<W>) = (touch.normal.get(), touch.along.get());
                let friction = first * touch.friction[0].get::<W>()
                    + normal.cross(first) * touch.friction[1].get::<W>();
                let rolling: Wide3<W> = if head.rolls {
                    work.rolls.get(head.first[2] as usize + t).impulse.get()
                } else {
                    Wide3::zero()
                };
                let mut pushes = [W::zero(); LANES];
                for (p, spot) in spots.iter().enumerate() {
                    (pushes[p], pushes[p + POINTS]) = (spot.push.get(), spot.total.get());
                }
                let Wide3 { x, y, z } = friction;
                let (twist, met) = (touch.twist.get(), touch.met.get());
                let along = [x, y, z, twist, rolling.x, rolling.y, rolling.z, met];
                W::write_rows(along, rows, has);
                W::write_rows(pushes, rows.map(|row| row.wrapping_add(1)), has);
            }
        }
    }
}
