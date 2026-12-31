//! Sides that nobody can touch, because another body lies right against them.
//!
//! Ground is often made of many bodies side by side: tiles, crates, parts of a level. A body that
//! slides from one to the next meets the end of the next one a hair below its own underside, and
//! each pair for itself would be right to push it back. Only together do they show that there is no
//! end: whatever stays above the first tile cannot reach what the second would push with.
//!
//! So a push is hidden if its shape does not rise above the face that another contact holds the body
//! on. A real slope or wall rises above it exactly as steeply as its normal says.

use std::cell::RefCell;

use foundation::vec::DVec3;

use crate::body::{Body, Kind};
use crate::collider::Collider;
use crate::contact::{Contact, flag};
use crate::manifold::Pushes;
use crate::math::{Mat3, Vec3};
use crate::refresh::follow;
use crate::shape::Shape;
use crate::surface::{Surface, level};
use crate::sweep::GRAZES;
use crate::tuning::SLOP;

/// A gap that no body crosses in one step.
const FAR: f32 = 1.0e3;
/// What rises no more than this is flush. Things rest a little higher on meshes than on boxes.
const FLUSH: f32 = 1.5 * SLOP;
/// What is no deeper than this below a face is not below it.
const DIPS: f32 = 0.25 * SLOP;
/// Tiles count as one floor up to this angle between them (its sine), however hidden their ends.
const VALLEY: f32 = 0.17;
/// Sine of the angle below which two pushes are one.
const SAME: f32 = 1.0e-4;

/// One manifold with something that cannot be pushed, seen from the centre of the body.
#[derive(Debug, Clone, Copy)]
struct Side {
    contact: u32,
    manifold: u32,
    /// Into the body.
    normal: Vec3,
    /// How far along `normal` the face is.
    height: f32,
    count: u32,
    /// Set if another one hides it, and to which way that one points if it is nearly the same.
    hidden: Option<Option<Vec3>>,
}

/// What a body needs to be looked at.
#[derive(Clone, Copy)]
pub struct Around<'a> {
    pub bodies: &'a [Body],
    pub colliders: &'a [Collider],
}

thread_local! {
    static SIDES: RefCell<Vec<Side>> = const { RefCell::new(Vec::new()) };
}

/// Whether one of the pushes on `body` is hidden, so that [`hide`] has something to do.
pub fn any(body: &Body, around: Around, contacts: &[Contact]) -> bool {
    SIDES.with_borrow_mut(|sides| {
        find(body, around, contacts, sides);
        sides.iter().any(|side| side.hidden.is_some())
    })
}

/// Switches off what is hidden for this step. What points nearly the same way as the face that hides
/// it holds the body too, only it has to push exactly that way.
pub fn hide(body: &Body, around: Around, contacts: &mut [Contact]) {
    SIDES.with_borrow_mut(|sides| {
        find(body, around, contacts, sides);
        for side in sides {
            let Some(hidden) = side.hidden else { continue };
            let contact = &mut contacts[side.contact as usize];
            if contact.flags & flag::RECYCLED != 0 {
                // The solver would do so later, and take back what is changed here.
                follow(contact, contact.bodies.map(|b| &around.bodies[b as usize]));
                contact.flags &= !flag::RECYCLED;
            }
            let sign = 1.0 - 2.0 * fixed(contact, around).0 as f32;
            let m = &mut contact.manifolds_mut()[side.manifold as usize];
            if let Some(normal) = hidden {
                m.normal = normal * sign;
                continue;
            }
            m.pushes = Pushes::default();
            // `bases` stay, so it is back as soon as nothing hides it.
            m.points_mut().iter_mut().for_each(|p| p.gap = FAR);
        }
    });
}

fn find(body: &Body, around: Around, contacts: &[Contact], sides: &mut Vec<Side>) {
    sides.clear();
    look_at_all(body, body.centre, around, contacts, sides);
    judge(body, around, contacts, sides);
}

/// Everything that cannot be pushed and holds the body, seen from `from`.
fn look_at_all(
    body: &Body,
    from: Vec3,
    around: Around,
    contacts: &[Contact],
    sides: &mut Vec<Side>,
) {
    let holds = flag::TOUCHING | flag::FIXED;
    for &contact in &body.contacts {
        let one = &contacts[contact as usize];
        if one.flags & (holds | flag::SENSOR) == holds {
            look(contact, one, from, around, sides);
        }
    }
}

/// The faces that a body was held on when the step began, for whoever looks at its way.
#[derive(Debug, Clone, Default)]
pub struct Floors {
    from: DVec3,
    sides: Vec<Side>,
}

impl Floors {
    /// Those of `body`, which has moved since.
    pub fn find(&mut self, body: &Body, around: Around, contacts: &[Contact]) {
        self.from = body.last_centre.into();
        self.sides.clear();
        look_at_all(body, body.last_centre, around, contacts, &mut self.sides);
        self.sides.retain(|side| {
            let m = &contacts[side.contact as usize].manifolds()[side.manifold as usize];
            m.points[0].gap < FAR
        });
    }

    /// Which ways they hold it.
    pub fn normals(&self) -> impl Iterator<Item = DVec3> {
        self.sides.iter().map(|side| side.normal.into())
    }

    /// Whether one of them hides what the body would meet at `point` of something that has these
    /// corners, rounded by `radius`. `normal` is out of that something, and `end` is where that point of
    /// the body gets to if nothing stops it.
    pub fn hide(
        &self,
        point: DVec3,
        end: DVec3,
        normal: DVec3,
        corners: impl Iterator<Item = DVec3> + Clone,
        radius: f64,
    ) -> bool {
        self.sides.iter().any(|side| {
            let up = DVec3::from(side.normal);
            let above = |at: DVec3| (at - self.from).dot(up) - f64::from(side.height);
            let height = above(point) as f32;
            let limit = Limit::new(normal.into(), side.normal, height);
            // What comes down from above lands. Only who slides along the face trips over seams.
            let sinks = (point - end).dot(up);
            let slides = sinks <= f64::from(FLUSH) || sinks < GRAZES * point.distance(end);
            height <= FLUSH
                && slides
                && corners
                    .clone()
                    .all(|at| limit.lets((above(at) + radius) as f32, (at - point).into()))
        })
    }
}

/// How high the corners of what pushes may be above a face that hides it.
struct Limit {
    slope: f32,
    /// Along the seam. How far away something is counts only across it.
    seam: Vec3,
    /// A face that goes down from the end of the other one is no higher than that, but it rises from
    /// where the body touches it.
    from: Option<f32>,
}

impl Limit {
    /// For a push along `normal` that is at its lowest `height` above the face.
    fn new(normal: Vec3, face: Vec3, height: f32) -> Self {
        let cos = normal.dot(face);
        let seam = normal.cross(face);
        let sine = seam.length();
        // Half as much as it would rise if its normal were that of a face.
        let half = if cos < 0.0 { f32::MAX } else { 0.5 * sine };
        Self {
            slope: VALLEY.min(half),
            seam: if sine > SAME {
                seam * (1.0 / sine)
            } else {
                Vec3::ZERO
            },
            from: (cos > 0.7).then_some(height),
        }
    }

    /// For a corner that is so high, and so far from where the push is.
    fn lets(&self, height: f32, away: Vec3) -> bool {
        let across = away - self.seam * away.dot(self.seam);
        let more = self.slope * across.length();
        height <= FLUSH + more && self.from.is_none_or(|from| height - from <= DIPS + more)
    }
}

/// Which side of a contact cannot be pushed, and its body.
fn fixed<'a>(contact: &Contact, around: Around<'a>) -> (usize, &'a Body) {
    let [a, b] = contact.bodies.map(|b| &around.bodies[b as usize]);
    if a.kind == Kind::Dynamic {
        (1, b)
    } else {
        (0, a)
    }
}

fn look(number: u32, contact: &Contact, from: Vec3, around: Around, sides: &mut Vec<Side>) {
    let (side, _) = fixed(contact, around);
    let sign = if side == 0 { 1.0 } else { -1.0 };
    for (i, m) in contact.manifolds().iter().enumerate() {
        let normal = m.normal * sign;
        let mut height = f32::MIN;
        points(contact, i, from, around, |at| {
            height = height.max(at.dot(normal));
        });
        sides.push(Side {
            contact: number,
            manifold: i as u32,
            normal,
            height,
            count: m.count,
            hidden: None,
        });
    }
}

/// Hands out the points of a manifold on what cannot be pushed, as they lie from `from`.
fn points(contact: &Contact, m: usize, from: Vec3, around: Around, mut f: impl FnMut(Vec3)) {
    let (side, other) = fixed(contact, around);
    // Its points are from when they were found; only what moves by itself has turned since.
    let turned = (other.kind != Kind::Static)
        .then(|| (other.pose.turn * contact.turns[side].conjugate()).to_mat3());
    let between = other.centre - from;
    let m = &contact.manifolds()[m];
    let out = m.normal * if side == 0 { -0.5 } else { 0.5 };
    for (i, p) in m.points().iter().enumerate() {
        let at = [p.a, m.from_second(i)][side] + out * m.bases[i];
        f(between + turned.map_or(at, |t| t.mul_vec3(at)));
    }
}

fn judge(body: &Body, around: Around, contacts: &[Contact], sides: &mut [Side]) {
    for i in 0..sides.len() {
        for j in 0..sides.len() {
            let (one, by) = (sides[i], sides[j]);
            if i == j || one.contact == by.contact || by.hidden.is_some() {
                continue;
            }
            let level = level(one.normal, by.normal);
            if level && one.normal.cross(by.normal).length_sq() < SAME * SAME {
                continue;
            }
            let hidden = |one: &Side, by: &Side| {
                is_hidden(one, by, &contacts[one.contact as usize], body, around)
            };
            // On a ridge each may hide the other. What holds more of the body stays.
            let stays = (one.count, by.contact) > (by.count, one.contact);
            if hidden(&one, &by) && !(stays && hidden(&by, &one)) {
                sides[i].hidden = Some(level.then_some(by.normal));
                break;
            }
        }
    }
}

/// Whether nothing of what pushes at `one` rises above the face of `by`.
fn is_hidden(one: &Side, by: &Side, contact: &Contact, body: &Body, around: Around) -> bool {
    let above = |at: Vec3| at.dot(by.normal) - by.height;
    let (mut highest, mut lowest, mut middle) = (f32::MIN, f32::MAX, Vec3::ZERO);
    points(contact, one.manifold as usize, body.centre, around, |at| {
        highest = highest.max(above(at));
        lowest = lowest.min(above(at));
        middle += at;
    });
    if highest > FLUSH {
        return false;
    }
    let middle = middle * (1.0 / one.count as f32);
    let limit = Limit::new(one.normal, by.normal, lowest);
    let (side, other) = fixed(contact, around);
    let turn: Mat3 = other.pose.turn.to_mat3();
    let from = other.pose.at - body.centre;
    let below = |corner: Vec3, radius: f32| {
        let at = from + turn.mul_vec3(corner);
        limit.lets(above(at) + radius, at - middle)
    };
    let shape = &around.colliders[contact.colliders[side] as usize].shape;
    match shape {
        Shape::Sphere(s) => below(s.centre, s.radius),
        Shape::Capsule(c) => below(c.a, c.radius) && below(c.b, c.radius),
        Shape::Hull(h) => h.corners.iter().all(|&corner| below(corner, 0.0)),
        Shape::Large(h) => h.corners.iter().all(|&corner| below(corner, 0.0)),
        Shape::Round(r) => {
            let corners = &r.hull.corners;
            corners.iter().all(|&corner| below(corner, 0.0))
        }
        Shape::Mesh { .. } | Shape::Height(_) => Surface::of(shape).is_some_and(|surface| {
            let triangle = contact.manifolds()[one.manifold as usize].triangle;
            surface.corners(triangle).iter().all(|&c| below(c, 0.0))
        }),
    }
}
