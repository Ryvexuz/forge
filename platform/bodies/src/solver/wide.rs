//! Contacts solved eight at a time, each with bodies of its own. Follows Box3D's
//! `contact_solver_wide.inl` (MIT, © Erin Catto) in what is solved and in which order. How is ours:
//!
//! - All pushes of a manifold go along one normal, so between them only three numbers change: how
//!   fast the two bodies part at the middle of the contact, and how fast they tilt against each other
//!   about the two directions along it. The loop over the points works on those with one small
//!   matrix, and the bodies get the sum. That is a third of the arithmetic.
//! - A point is then given by how far it lies from the middle, two numbers instead of six.
//! - What most contacts do not have, bouncing and resistance to rolling, is kept apart.
//! - Contacts with as many points are solved together, so that no lane goes along empty.

#[allow(unused_imports)] // Named in a comment.
use super::plain::Plain;
use super::sym::SMALLEST;
use super::{Bodies, LEAST_WEIGHT, STOPPED_FROM, STOPPED_GAP, Weight, fetch};
use std::ops::Range;

use crate::NONE;
use crate::body::{State, flag};
use crate::contact::Contact;
use crate::manifold::{Manifold, Point};
use crate::math::Vec3;
use crate::shared::Shared;
use crate::simd::{Wide, Wide3, on_widest};
use crate::step::Step;
use crate::tuning::{BOUNCE_SPEED, MOST_MANIFOLDS, POINTS, SPECULATIVE};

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

    /// Zero where there is none.
    #[inline(always)]
    fn inverse(&self) -> Self {
        let less = |a: W, b: W, c: W, d: W| a.mul(b).sub(c.mul(d));
        let xx = less(self.yy, self.zz, self.yz, self.yz);
        let xy = less(self.xz, self.yz, self.xy, self.zz);
        let xz = less(self.xy, self.yz, self.xz, self.yy);
        let det = Wide3::new(self.xx, self.xy, self.xz).dot(Wide3::new(xx, xy, xz));
        let s = one_over(det, W::all(SMALLEST).less(det.abs()));
        Self {
            xx: s.mul(xx),
            xy: s.mul(xy),
            xz: s.mul(xz),
            yy: s.mul(less(self.xx, self.zz, self.xz, self.xz)),
            yz: s.mul(less(self.xy, self.xz, self.xx, self.yz)),
            zz: s.mul(less(self.xx, self.yy, self.xy, self.xy)),
        }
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
    /// How a push at the middle and turns about the two directions along change the speed at the
    /// middle and the tilting.
    tilt: Eight6,
    /// `xx`, `xy`, `yy`.
    friction_mass: [Eight; 3],
    friction: [Eight; 2],
    belt: [Eight; 2],
    twist_mass: Eight,
    twist: Eight,
    /// The most points that a lane has.
    count: u32,
}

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
        }
    }

    /// Decides which contacts are solved together and where everything goes. `briefs` has one for
    /// each contact of the world.
    ///
    /// Within a colour nothing depends on the order, so contacts of a kind stay together.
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
        for &i in list {
            let place = &mut starts[kind(briefs[i as usize])];
            order[*place / LANES][*place % LANES] = i;
            *place += 1;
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
                first: *need,
            });
            need[0] += touches;
            need[1] += most.iter().take(touches as usize).sum::<u32>();
            need[2] += if rolls { touches } else { 0 };
            need[3] += if bounces { touches } else { 0 };
        }
    }
}

/// Asks for what the solver needs of a contact.
#[inline(always)]
fn fetch_contact(contact: &Contact) {
    fetch(contact, 0..1);
    fetch(contact, 2..6);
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

/// How the bodies move against each other at the middle of a contact, as far as its points can tell.
#[derive(Clone, Copy)]
struct Tilt<W> {
    normal: Wide3<W>,
    along: [Wide3<W>; 2],
    /// The middle from both centres, × the normal: how a push there turns each body.
    arms: [Wide3<W>; 2],
    /// Speed along the normal at the middle, and turning about the directions along.
    speed: Wide3<W>,
    /// The push and the turns that the points have given together.
    given: Wide3<W>,
}

impl<W: Wide> Tilt<W> {
    #[inline(always)]
    fn new(touch: &Touch, both: &Both<W>) -> Self {
        let normal: Wide3<W> = touch.normal.get();
        let first: Wide3<W> = touch.along.get();
        let second = normal.cross(first);
        let middle: Wide3<W> = touch.middle.get();
        let arm = middle.cross(normal);
        let arms = [arm, arm + touch.between.get().cross(normal)];
        let apart = both.b.velocity - both.a.velocity;
        let turning = both.b.spin - both.a.spin;
        let speed = normal
            .dot(apart)
            .add(arms[1].dot(both.b.spin).sub(arms[0].dot(both.a.spin)));
        Self {
            normal,
            along: [first, second],
            arms,
            speed: Wide3::new(speed, first.dot(turning), second.dot(turning)),
            given: Wide3::zero(),
        }
    }

    /// How fast the bodies part at a point: from the middle it is `x` along the first and `y` along
    /// the second direction.
    #[inline(always)]
    fn at(&self, x: W, y: W) -> W {
        let s = self.speed;
        s.x.add(y.mul(s.y).sub(x.mul(s.z)))
    }

    /// Pushes there.
    #[inline(always)]
    fn push(&mut self, tilt: &Sym8<W>, x: W, y: W, push: W) {
        // A push of one there turns by y about the first direction and by -x about the second.
        let row = |m: W, first: W, second: W| m.add(first.mul(y).sub(second.mul(x)));
        let gain = Wide3::new(
            row(tilt.xx, tilt.xy, tilt.xz),
            row(tilt.xy, tilt.yy, tilt.yz),
            row(tilt.xz, tilt.yz, tilt.zz),
        );
        self.speed = self.speed + gain * push;
        self.give(x, y, push);
    }

    #[inline(always)]
    fn give(&mut self, x: W, y: W, push: W) {
        self.given = Wide3::new(
            self.given.x.add(push),
            self.given.y.add(push.mul(y)),
            self.given.z.sub(push.mul(x)),
        );
    }

    /// Passes on to the bodies what the points gave.
    #[inline(always)]
    fn finish(&self, both: &mut Both<W>) {
        let turn = self.along[0] * self.given.y + self.along[1] * self.given.z;
        both.push(self.normal * self.given.x);
        both.turn(
            self.arms[0] * self.given.x + turn,
            self.arms[1] * self.given.x + turn,
        );
    }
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
    fn new(touch: &Touch, tilt: &Tilt<W>, a: &Moved8<W>, b: &Moved8<W>) -> Self {
        let normal = tilt.normal;
        let (na, nb) = (a.turn_back(normal), b.turn_back(normal));
        let slope = nb - na;
        let all = normal
            .dot(b.moved - a.moved)
            .add((nb - normal).dot(touch.between.get()))
            .add(slope.dot(touch.middle.get()));
        Self {
            all,
            x: slope.dot(tilt.along[0]),
            y: slope.dot(tilt.along[1]),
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
                let mut tilt = Tilt::new(touch, &both);
                for spot in spots {
                    tilt.give(spot.x.get(), spot.y.get(), spot.push.get());
                }
                tilt.finish(&mut both);
                let [x, y] = touch.friction;
                let friction = tilt.along[0] * x.get() + tilt.along[1] * y.get();
                let middle: Wide3<W> = touch.middle.get();
                let mut twist = tilt.normal * touch.twist.get();
                if head.rolls {
                    let roll = work.rolls.get(head.first[2] as usize + t);
                    twist = twist + roll.impulse.get();
                }
                both.push(friction);
                both.turn(
                    middle.cross(friction) + twist,
                    (middle + touch.between.get()).cross(friction) + twist,
                );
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
    let soft = [step.fixed, step.contact].map(|s| [s.mass * s.bias, s.mass, s.impulse].map(W::all));
    for i in which {
        // SAFETY: the caller promises that nobody else has these heads and their bodies.
        unsafe {
            let head = work.heads.get(i);
            let mut both = Both::<W>::read(head, states, weights);
            // What touches something fixed is held more firmly.
            let fixed = both.a.mass.min(both.b.mass).at_most(zero);
            let [rate, mass, lets_go]: [W; 3] =
                std::array::from_fn(|i| fixed.pick(soft[0][i], soft[1][i]));
            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let (touch, spots) = touch(work, head, t, &mut next);
                let mut tilt = Tilt::new(touch, &both);
                let shift = Shift::<W>::known(touch);
                let matrix = touch.tilt.get();
                for spot in spots {
                    let (x, y, old) = (spot.x.get(), spot.y.get(), spot.push.get::<W>());
                    let gap = shift.gap(spot, x, y);
                    let apart = zero.less(gap);
                    let bias = apart.pick(gap.mul(per_h), rate.mul(gap).max(slowest));
                    let (mass, lets_go) = (apart.pick(one, mass), apart.pick(zero, lets_go));
                    let speed = mass.mul(tilt.at(x, y)).add(bias);
                    let less = spot.mass.get::<W>().mul(speed).add(lets_go.mul(old));
                    let new = old.sub(less).max(zero);
                    spot.push.set(new);
                    tilt.push(&matrix, x, y, new.sub(old));
                }
                tilt.finish(&mut both);
            }
            both.write(head, states);
        }
    }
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
            let moved_a = gather_moved::<W>(states, &head.states[0]);
            let moved_b = gather_moved::<W>(states, &head.states[1]);
            let rubs: W = head.friction.get();
            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let (touch, spots) = touch(work, head, t, &mut next);
                let mut tilt = Tilt::new(touch, &both);
                let shift = Shift::new(touch, &tilt, &moved_a, &moved_b);
                shift.note(touch);
                let matrix = touch.tilt.get();
                let (mut pushed, mut levers) = (zero, zero);
                for spot in spots {
                    let (x, y, old) = (spot.x.get(), spot.y.get(), spot.push.get::<W>());
                    let bias = shift.gap(spot, x, y).mul(per_h).max(zero);
                    let less = spot.mass.get::<W>().mul(tilt.at(x, y).add(bias));
                    let new = old.sub(less).max(zero);
                    spot.push.set(new);
                    spot.total.set(spot.total.get::<W>().add(new));
                    pushed = pushed.add(new);
                    levers = levers.add(spot.lever.get::<W>().mul(new));
                    tilt.push(&matrix, x, y, new.sub(old));
                }
                tilt.finish(&mut both);

                if head.rolls {
                    let roll = work.rolls.get_mut(head.first[2] as usize + t);
                    let old: Wide3<W> = roll.impulse.get();
                    let speed = both.b.spin - both.a.spin;
                    let wanted = old - roll.mass.get().times(speed);
                    let most = roll.resists.get::<W>().mul(pushed);
                    let new = wanted * shorter(wanted.dot(wanted), most);
                    roll.impulse.set(new);
                    both.turn(new - old, new - old);
                }

                let normal = tilt.normal;
                let old: W = touch.twist.get();
                let speed = normal.dot(both.b.spin - both.a.spin);
                let most = rubs.mul(levers);
                let new = old.sub(touch.twist_mass.get::<W>().mul(speed));
                let new = new.min(most).max(most.neg());
                touch.twist.set(new);
                let turn = normal * new.sub(old);
                both.turn(turn, turn);

                // Friction comes last, which keeps stacks steadier.
                let a: Wide3<W> = touch.middle.get();
                let b = a + touch.between.get();
                let slip =
                    both.b.velocity + both.b.spin.cross(b) - both.a.velocity - both.a.spin.cross(a);
                let [first, second] = tilt.along;
                let sx = slip.dot(first).sub(touch.belt[0].get());
                let sy = slip.dot(second).sub(touch.belt[1].get());
                let [xx, xy, yy] = touch.friction_mass.map(|m| m.get::<W>());
                let old = touch.friction.map(|m| m.get::<W>());
                let x = old[0].sub(xx.mul(sx).add(xy.mul(sy)));
                let y = old[1].sub(xy.mul(sx).add(yy.mul(sy)));
                let less = shorter(x.mul(x).add(y.mul(y)), rubs.mul(pushed));
                let (x, y) = (x.mul(less), y.mul(less));
                touch.friction[0].set(x);
                touch.friction[1].set(y);
                let friction = first * x.sub(old[0]) + second * y.sub(old[1]);
                both.push(friction);
                both.turn(a.cross(friction), b.cross(friction));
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

#[inline(always)]
unsafe fn bounce_wide<W: Wide>(
    work: Work,
    which: Range<usize>,
    states: Shared<State>,
    weights: &[Weight],
    step: &Step,
) {
    let zero = W::zero();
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
            let mut next = head.first[1] as usize;
            for t in 0..head.touches as usize {
                let (touch, spots) = touch(work, head, t, &mut next);
                let fly = work.flies.get_mut(head.first[3] as usize + t);
                let part: W = fly.bounce.get();
                let any = zero.less(part);
                let mut tilt = Tilt::new(touch, &both);
                let shift = Shift::<W>::known(touch);
                let matrix = touch.tilt.get();
                for ((spot, met), bounced) in spots.iter_mut().zip(&fly.speed).zip(&mut fly.bounced)
                {
                    let (x, y, old) = (spot.x.get(), spot.y.get(), spot.push.get::<W>());
                    let (total, back) = (spot.total.get::<W>(), bounced.get::<W>());
                    let met: W = met.get();
                    let stopping = total.sub(back);
                    let flies = any.and(met.less(fast)).and(zero.less(stopping));
                    let bias = shift.gap(spot, x, y).mul(per_h).max(zero);
                    let bias = flies.pick(part.mul(met), bias);
                    // Lanes that do not bounce are not pushed.
                    let mass = any.pick(spot.mass.get(), zero);
                    let speed = tilt.at(x, y);
                    let more = old.sub(mass.mul(speed.add(bias))).max(zero).sub(old);
                    // Of that, what still stops it.
                    let stops = mass.mul(speed).neg().max(zero).min(more.max(zero));
                    let most = part.mul(stopping.add(stops)).sub(back).max(zero);
                    let more = flies.pick(more.min(stops.add(most)), more);
                    spot.push.set(old.add(more));
                    spot.total.set(total.add(more));
                    bounced.set(back.add(more.sub(stops)));
                    tilt.push(&matrix, x, y, more);
                }
                tilt.finish(&mut both);
            }
            both.write(head, states);
        }
    }
}

/// What lanes without a contact or without so many manifolds read.
static NO_MANIFOLD: Manifold = Manifold {
    normal: Vec3::ZERO,
    twist: 0.0,
    friction: Vec3::ZERO,
    count: 0,
    rolling: Vec3::ZERO,
    triangle: 0,
    points: [Point {
        a: Vec3::ZERO,
        gap: 0.0,
        b: Vec3::ZERO,
        push: 0.0,
        base: 0.0,
        total: 0.0,
        speed: 0.0,
        feature: 0,
    }; POINTS],
};

on_widest! {
    /// Reads the contacts of these heads, and tells each point how fast its bodies met.
    ///
    /// # Safety
    /// Nobody else has these heads or their contacts meanwhile, and nobody changes a body.
    pub unsafe fn prepare(
        work: Work,
        which: Range<usize>,
        contacts: Shared<Contact>,
        bodies: &Bodies,
        states: Shared<State>,
    ) = prepare_wide;
}

#[inline(always)]
unsafe fn prepare_wide<W: Wide>(
    work: Work,
    which: Range<usize>,
    contacts: Shared<Contact>,
    bodies: &Bodies,
    states: Shared<State>,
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
                    fetch_contact(contacts.get(c as usize));
                }
            }
            let head = work.heads.get_mut(i);
            let (mut friction, mut rolling, mut bounce) = ([0.0; 8], [0.0; 8], [0.0; 8]);
            let mut belts = [[0.0; 8]; 3];
            let mut least = [f32::MIN; 8];
            head.states = [[still; LANES]; 2];
            head.pushed = [0; 2];
            for (lane, &c) in order.iter().enumerate().filter(|(_, c)| **c != NONE) {
                let contact = contacts.get(c as usize);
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
            let mass = both.a.mass.add(both.b.mass);
            let together = both.ia.plus(&both.ib);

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

                // The first eight numbers of a manifold.
                let [nx, ny, nz, twist, fx, fy, fz, _] =
                    W::read_columns(manifolds.map(|m| std::ptr::from_ref(m).cast()));
                let normal = Wide3::new(nx, ny, nz);
                let friction = Wide3::new(fx, fy, fz);
                let counts = W::from_array(manifolds.map(|m| m.count as f32));
                let first = square(normal);
                let second = normal.cross(first);

                let (mut points, mut gaps) = ([Wide3::zero(); POINTS], [zero; POINTS]);
                let (mut middle, mut weights) = (Wide3::zero(), zero);
                let mut between = Wide3::zero();
                for (p, spot) in spots.iter_mut().enumerate() {
                    // The first eight numbers of a point.
                    let [ax, ay, az, gap, bx, by, bz, push] =
                        W::read_columns(manifolds.map(|m| std::ptr::from_ref(&m.points[p]).cast()));
                    let is = W::all(p as f32).less(counts);
                    let a = Wide3::new(ax, ay, az);
                    if p == 0 {
                        between = Wide3::new(bx, by, bz) - a;
                    }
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
                    spot.push.set(is.and(push));
                }
                let middle = middle * one_over(weights, zero.less(weights));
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

                // How the bodies answer to a push at the middle and to turns about the directions
                // along: each with the arms that it turns them by.
                let tilt = Tilt::new(touch, &both);
                let [arm_a, arm_b] = tilt.arms;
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
                touch.tilt.set(matrix);
                let heavy = normal.dot(together.times(normal));
                touch.twist_mass.set(one_over(heavy, zero.less(heavy)));

                // The same for friction, which pushes along at the middle.
                let b = middle + between;
                let (ax, ay) = (middle.cross(first), middle.cross(second));
                let (bx, by) = (b.cross(first), b.cross(second));
                let (ia, ib) = (&both.ia, &both.ib);
                let xx = mass.add(ax.dot(ia.times(ax))).add(bx.dot(ib.times(bx)));
                let yy = mass.add(ay.dot(ia.times(ay))).add(by.dot(ib.times(by)));
                let xy = ax.dot(ia.times(ay)).add(bx.dot(ib.times(by)));
                let det = xx.mul(yy).sub(xy.mul(xy));
                let s = one_over(
                    det,
                    zero.less(weights).and(W::all(SMALLEST).less(det.abs())),
                );
                touch.friction_mass[0].set(s.mul(yy));
                touch.friction_mass[1].set(s.mul(xy).neg());
                touch.friction_mass[2].set(s.mul(xx));

                let mut speeds = [Eight::default(); POINTS];
                for (p, spot) in spots.iter_mut().enumerate() {
                    let is = W::all(p as f32).less(counts);
                    let from = points[p] - middle;
                    let (x, y) = (is.and(from.dot(first)), is.and(from.dot(second)));
                    let twice = |a: W, b: W| a.add(a).mul(b);
                    let heavy = matrix
                        .xx
                        .add(matrix.yy.mul(y).mul(y))
                        .add(matrix.zz.mul(x).mul(x))
                        .add(twice(matrix.xy, y))
                        .sub(twice(matrix.xz, x))
                        .sub(twice(matrix.yz, x.mul(y)));
                    spot.x.set(x);
                    spot.y.set(y);
                    spot.gap.set(gaps[p]);
                    spot.total.set(zero);
                    spot.mass.set(one_over(heavy, is.and(zero.less(heavy))));
                    spot.lever.set(x.mul(x).add(y.mul(y)).sqrt());
                    speeds[p].set(tilt.at(x, y));
                }

                if head.rolls {
                    let roll = work.rolls.get_mut(head.first[2] as usize + t);
                    let resists = zero.less(counts).and(resists);
                    let old = manifolds.map(|m| m.rolling);
                    let old = Wide3::new(
                        W::from_array(old.map(|v| v.x)),
                        W::from_array(old.map(|v| v.y)),
                        W::from_array(old.map(|v| v.z)),
                    );
                    roll.resists.set(resists);
                    roll.mass.set(together.inverse());
                    let rolls = zero.less(resists);
                    roll.impulse.set(Wide3::pick(rolls, old, Wide3::zero()));
                }
                if head.bounces {
                    let fly = work.flies.get_mut(head.first[3] as usize + t);
                    fly.bounce.set(bounce);
                    fly.speed = speeds;
                    fly.bounced = [Eight::default(); POINTS];
                }
                for (lane, &c) in order.iter().enumerate().filter(|(_, c)| **c != NONE) {
                    let all = contacts.get_mut(c as usize).manifolds_mut();
                    if let Some(m) = all.get_mut(t) {
                        for (point, speed) in m.points_mut().iter_mut().zip(&speeds) {
                            point.speed = speed.0[lane];
                        }
                    }
                }
            }
        }
    }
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

/// Writes into the contacts of these heads what the next step begins with.
///
/// # Safety
/// Nobody else has these heads or their contacts meanwhile.
pub unsafe fn store(work: Work, which: Range<usize>, contacts: Shared<Contact>) {
    for i in which {
        // SAFETY: the caller promises that nobody else has these heads and contacts. The order has
        // each contact once.
        unsafe {
            if let Some(later) = work.order.get(i + 2) {
                for &c in later.iter().filter(|&&c| c != NONE) {
                    fetch_contact(contacts.get(c as usize));
                }
            }
            let head = work.heads.get(i);
            for (lane, &c) in work.order[i].iter().enumerate() {
                if c == NONE {
                    continue;
                }
                let manifolds = contacts.get_mut(c as usize).manifolds_mut();
                let mut next = head.first[1] as usize;
                for (t, m) in manifolds.iter_mut().enumerate().take(head.touches as usize) {
                    let (touch, spots) = touch(work, head, t, &mut next);
                    let lane_of =
                        |v: &Eight3| Vec3::new(v.0[0].0[lane], v.0[1].0[lane], v.0[2].0[lane]);
                    let (normal, first) = (lane_of(&touch.normal), lane_of(&touch.along));
                    m.friction = first * touch.friction[0].0[lane]
                        + normal.cross(first) * touch.friction[1].0[lane];
                    m.twist = touch.twist.0[lane];
                    m.rolling = if head.rolls {
                        lane_of(&work.rolls.get(head.first[2] as usize + t).impulse)
                    } else {
                        Vec3::ZERO
                    };
                    for (point, spot) in m.points_mut().iter_mut().zip(spots) {
                        point.push = spot.push.0[lane];
                        point.total = spot.total.0[lane];
                    }
                }
            }
        }
    }
}
