//! Opt-in axial fracture, spot-weld tearing and blade cutting.
//!
//! A body that sets none of `fail_force`, `weld` or `cut` never enters these
//! passes. The numbers are whatever the file says. Nothing here was fitted to
//! the Accent or Rio pulses. See `docs/physics/fracture.md`.

use super::{Beam, Sim};
use crate::format::Body;
use crate::vec3::Vec3;

/// Skip a weld force below this length, the same cutoff as a beam force.
const MIN_LEN: f64 = 1e-12;

/// Below this separation a cut uses a fixed fallback normal. The closest-point
/// direction is not defined when the beam lies on the blade.
const CUT_TOUCH: f64 = 1e-8;

/// How a member or joint failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FractureKind {
    /// Elastic axial force exceeded the beam's `fail_force`.
    Force,
    /// A spot weld tore in tension.
    WeldTear,
    /// A blade severed a beam.
    Cut,
}

/// One opt-in failure. Strain breaks stay in `Sim::breaks`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FractureEvent {
    pub t: f64,
    pub kind: FractureKind,
    /// Beam index for `Force` and `Cut`. Weld index for `WeldTear`.
    pub index: usize,
    /// Absolute elastic strain of a beam. Zero for a weld tear.
    pub strain: f64,
    /// Signed elastic force (N) for a force fracture, tensile force (N) for a
    /// weld tear, and fracture energy spent (J) for a cut.
    pub amount: f64,
}

/// A spot weld the solver kicks explicitly. Node indices, not file ids.
#[derive(Clone, Debug)]
pub struct Weld {
    pub a: usize,
    pub b: usize,
    pub rest: f64,
    pub stiffness: f64,
    pub damping: f64,
    pub strength: f64,
    pub torn: bool,
}

/// A stationary blade: the capsule of radius `radius` around the segment `p0`–`p1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cut {
    pub p0: Vec3,
    pub p1: Vec3,
    pub radius: f64,
    pub energy: f64,
}

fn finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

fn event_time(sim: &Sim, substep: u32, h: f64) -> f64 {
    sim.step as f64 * sim.cfg.dt + substep as f64 * h
}

pub(super) fn welds_from_body(body: &Body, pos: &[Vec3]) -> Result<Vec<Weld>, String> {
    let mut out = Vec::with_capacity(body.welds.len());
    for (i, w) in body.welds.iter().enumerate() {
        let Some(a) = body.node_index(w.a) else {
            return Err(format!("weld {i} names missing node {}", w.a));
        };
        let Some(b) = body.node_index(w.b) else {
            return Err(format!("weld {i} names missing node {}", w.b));
        };
        if a == b {
            return Err(format!("weld {i} joins a node to itself"));
        }
        if !(w.strength.is_finite() && w.strength > 0.0) {
            return Err(format!(
                "weld {i}: strength {} must be a number > 0",
                w.strength
            ));
        }
        if !(w.stiffness.is_finite() && w.stiffness > 0.0) {
            return Err(format!(
                "weld {i}: stiffness {} must be a number > 0",
                w.stiffness
            ));
        }
        if !(w.damping.is_finite() && w.damping >= 0.0) {
            return Err(format!(
                "weld {i}: damping {} must be a number >= 0",
                w.damping
            ));
        }
        let rest = (pos[b] - pos[a]).length();
        if !(rest.is_finite() && rest > 0.0) {
            return Err(format!(
                "weld {i} has a rest length that is not a positive number"
            ));
        }
        out.push(Weld {
            a,
            b,
            rest,
            stiffness: w.stiffness,
            damping: w.damping,
            strength: w.strength,
            torn: false,
        });
    }
    Ok(out)
}

pub(super) fn cuts_from_body(body: &Body) -> Result<Vec<Cut>, String> {
    let mut out = Vec::with_capacity(body.cuts.len());
    for (i, c) in body.cuts.iter().enumerate() {
        if !(c.p0.x.is_finite()
            && c.p0.y.is_finite()
            && c.p0.z.is_finite()
            && c.p1.x.is_finite()
            && c.p1.y.is_finite()
            && c.p1.z.is_finite())
        {
            return Err(format!("cut {i} is not finite"));
        }
        let span = c.p1 - c.p0;
        if !(span.dot(span).is_finite() && span.dot(span) > 0.0) {
            return Err(format!("cut {i} has zero length"));
        }
        if !(c.radius.is_finite() && c.radius > 0.0) {
            return Err(format!("cut {i}: radius {} must be a number > 0", c.radius));
        }
        if !(c.energy.is_finite() && c.energy > 0.0) {
            return Err(format!("cut {i}: energy {} must be a number > 0", c.energy));
        }
        out.push(Cut {
            p0: c.p0,
            p1: c.p1,
            radius: c.radius,
            energy: c.energy,
        });
    }
    Ok(out)
}

/// Structural beams followed by one beam per weld, for the step-limit check only.
pub(super) fn beams_with_welds(beams: &[Beam], welds: &[Weld]) -> Vec<Beam> {
    let mut out = Vec::with_capacity(beams.len() + welds.len());
    out.extend_from_slice(beams);
    for w in welds {
        out.push(Beam {
            a: w.a,
            b: w.b,
            rest: w.rest,
            stiffness: w.stiffness,
            damping: w.damping,
        });
    }
    out
}

/// Explicit weld kick from the start-of-substep state. All live welds are read
/// before any velocity changes, then each node's velocity is updated once.
/// A non-finite force leaves every velocity untouched.
pub(super) fn kick(sim: &mut Sim, h: f64) {
    if sim.welds.is_empty() || sim.welds.iter().all(|w| w.torn) {
        return;
    }
    let n = sim.pos.len();
    let mut force = vec![Vec3::ZERO; n];
    for w in &sim.welds {
        if w.torn {
            continue;
        }
        match weld_force(sim, w) {
            ForceRead::Skip => continue,
            ForceRead::Bad => return,
            ForceRead::Ok(dir, mag) => {
                let f = dir * mag;
                if !finite(f) {
                    return;
                }
                force[w.a] += f;
                force[w.b] += -f;
            }
        }
    }
    if force.iter().any(|f| !finite(*f)) {
        return;
    }
    for i in 0..n {
        if force[i].x == 0.0 && force[i].y == 0.0 && force[i].z == 0.0 {
            continue;
        }
        let dv = force[i] * (h / sim.mass[i]);
        let next = sim.vel[i] + dv;
        if !finite(dv) || !finite(next) {
            return;
        }
    }
    for i in 0..n {
        if force[i].x == 0.0 && force[i].y == 0.0 && force[i].z == 0.0 {
            continue;
        }
        sim.vel[i] += force[i] * (h / sim.mass[i]);
    }
}

enum ForceRead {
    /// Shorter than the force cutoff: this weld adds nothing, the others still run.
    Skip,
    /// A non-finite length or force: the whole kick is dropped.
    Bad,
    Ok(Vec3, f64),
}

/// Direction from a to b and the signed axial force (tension positive).
fn weld_force(sim: &Sim, w: &Weld) -> ForceRead {
    let d = sim.pos[w.b] - sim.pos[w.a];
    let len2 = d.dot(d);
    if !len2.is_finite() {
        return ForceRead::Bad;
    }
    if len2 < MIN_LEN * MIN_LEN {
        return ForceRead::Skip;
    }
    let len = len2.sqrt();
    let dir = d * (1.0 / len);
    if !finite(dir) {
        return ForceRead::Bad;
    }
    let rel = (sim.vel[w.b] - sim.vel[w.a]).dot(dir);
    let mag = w.stiffness * (len - w.rest) + w.damping * rel;
    if !mag.is_finite() {
        return ForceRead::Bad;
    }
    ForceRead::Ok(dir, mag)
}

/// Elastic axial force k * (len - rest), tension positive. None when the length
/// is below the force cutoff or not finite, matching a skipped beam force.
pub(in crate::sim) fn elastic_axial(
    sim: &Sim,
    a: usize,
    b: usize,
    rest: f64,
    stiffness: f64,
) -> Option<f64> {
    let d = sim.pos[b] - sim.pos[a];
    let len2 = d.dot(d);
    if !(len2.is_finite() && len2 >= MIN_LEN * MIN_LEN) {
        return None;
    }
    let force = stiffness * (len2.sqrt() - rest);
    if force.is_finite() {
        Some(force)
    } else {
        None
    }
}

pub(super) fn apply_force(sim: &mut Sim, substep: u32, h: f64) -> usize {
    if !sim.fail_force_on {
        return 0;
    }
    let t = event_time(sim, substep, h);
    let mut n = 0;
    for i in 0..sim.beams.len() {
        let Some(limit) = sim.fail_force[i] else {
            continue;
        };
        if sim.broken[i] {
            continue;
        }
        let bm = sim.beams[i];
        let Some(force) = elastic_axial(sim, bm.a, bm.b, bm.rest, bm.stiffness) else {
            continue;
        };
        if force.abs() <= limit {
            continue;
        }
        let len = (sim.pos[bm.a] - sim.pos[bm.b]).length();
        let strain = (len - bm.rest).abs() / bm.rest;
        if !strain.is_finite() {
            continue;
        }
        sim.broken[i] = true;
        sim.fractures.push(FractureEvent {
            t,
            kind: FractureKind::Force,
            index: i,
            strain,
            amount: force,
        });
        n += 1;
    }
    n
}

pub(super) fn apply_tears(sim: &mut Sim, substep: u32, h: f64) -> usize {
    if sim.welds.is_empty() {
        return 0;
    }
    let t = event_time(sim, substep, h);
    let mut n = 0;
    for i in 0..sim.welds.len() {
        if sim.welds[i].torn {
            continue;
        }
        let w = &sim.welds[i];
        // Tension only. The damper is not a material strength: the tear uses
        // the elastic part, read from the positions the step just produced.
        let Some(force) = elastic_axial(sim, w.a, w.b, w.rest, w.stiffness) else {
            continue;
        };
        if force <= w.strength {
            continue;
        }
        sim.welds[i].torn = true;
        sim.fractures.push(FractureEvent {
            t,
            kind: FractureKind::WeldTear,
            index: i,
            strain: 0.0,
            amount: force,
        });
        n += 1;
    }
    n
}

pub(super) fn apply_cuts(sim: &mut Sim, substep: u32, h: f64) -> usize {
    if sim.cuts.is_empty() {
        return 0;
    }
    let t = event_time(sim, substep, h);
    let mut n = 0;
    for ci in 0..sim.cuts.len() {
        let cut = sim.cuts[ci];
        for i in 0..sim.beams.len() {
            if sim.broken[i] {
                continue;
            }
            let bm = sim.beams[i];
            let Some((normal, ke)) = cut_hit(sim, &cut, bm.a, bm.b) else {
                continue;
            };
            if !(ke.is_finite() && ke >= cut.energy) {
                continue;
            }
            let ratio = (ke - cut.energy) / ke;
            if !(ratio.is_finite() && ratio >= 0.0) {
                continue;
            }
            let scale = ratio.sqrt();
            if !scale.is_finite() {
                continue;
            }
            let next_a = scaled_normal(sim.vel[bm.a], normal, scale);
            let next_b = scaled_normal(sim.vel[bm.b], normal, scale);
            if !finite(next_a) || !finite(next_b) {
                continue;
            }
            sim.vel[bm.a] = next_a;
            sim.vel[bm.b] = next_b;
            sim.broken[i] = true;
            let len = (sim.pos[bm.a] - sim.pos[bm.b]).length();
            let strain = ((len - bm.rest) / bm.rest).abs();
            sim.fractures.push(FractureEvent {
                t,
                kind: FractureKind::Cut,
                index: i,
                strain: if strain.is_finite() { strain } else { 0.0 },
                amount: cut.energy,
            });
            n += 1;
        }
    }
    n
}

pub(in crate::sim) fn scaled_normal(vel: Vec3, normal: Vec3, scale: f64) -> Vec3 {
    let along = vel.dot(normal);
    vel - normal * (along * (1.0 - scale))
}

/// Closest-point normal and the kinetic energy of the two nodes along it.
/// None when the beam misses the capsule.
pub(in crate::sim) fn cut_hit(sim: &Sim, cut: &Cut, a: usize, b: usize) -> Option<(Vec3, f64)> {
    let (on_beam, on_blade, dist2) = segment_closest(sim.pos[a], sim.pos[b], cut.p0, cut.p1)?;
    let radius2 = cut.radius * cut.radius;
    if !(dist2.is_finite() && radius2.is_finite() && dist2 <= radius2) {
        return None;
    }
    let separation = on_beam - on_blade;
    let normal = if separation.dot(separation).sqrt() > CUT_TOUCH {
        separation.try_normalize_scaled()?
    } else {
        fallback_normal(cut.p1 - cut.p0)?
    };
    let vn_a = sim.vel[a].dot(normal);
    let vn_b = sim.vel[b].dot(normal);
    if !(vn_a.is_finite() && vn_b.is_finite()) {
        return None;
    }
    let ke = 0.5 * sim.mass[a] * vn_a * vn_a + 0.5 * sim.mass[b] * vn_b * vn_b;
    Some((normal, ke))
}

fn fallback_normal(blade: Vec3) -> Option<Vec3> {
    let axis = blade.try_normalize_scaled()?;
    let mut n = axis.cross(Vec3::new(0.0, 1.0, 0.0));
    if n.dot(n) < 1e-24 {
        n = axis.cross(Vec3::new(1.0, 0.0, 0.0));
    }
    n.try_normalize_scaled()
}

/// Closest points on two segments and the squared distance. None when a
/// coordinate is not finite. Degenerate segments (zero length) are points.
/// Parallel segments follow Ericson's clamp: an arbitrary end is corrected
/// when the other parameter falls outside [0, 1], so the distance is the
/// true minimum.
pub(super) fn segment_closest(a0: Vec3, a1: Vec3, b0: Vec3, b1: Vec3) -> Option<(Vec3, Vec3, f64)> {
    if !(finite(a0) && finite(a1) && finite(b0) && finite(b1)) {
        return None;
    }
    let d1 = a1 - a0;
    let d2 = b1 - b0;
    let r = a0 - b0;
    let a = d1.dot(d1);
    let e = d2.dot(d2);
    let f = d2.dot(r);
    let (s, t) = if a <= 0.0 && e <= 0.0 {
        (0.0, 0.0)
    } else if a <= 0.0 {
        (0.0, (f / e).clamp(0.0, 1.0))
    } else if e <= 0.0 {
        let c = d1.dot(r);
        (((-c) / a).clamp(0.0, 1.0), 0.0)
    } else {
        let c = d1.dot(r);
        let b = d1.dot(d2);
        let denom = a * e - b * b;
        let mut s = if denom > 0.0 {
            ((b * f - c * e) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut t = (b * s + f) / e;
        if t < 0.0 {
            t = 0.0;
            s = ((-c) / a).clamp(0.0, 1.0);
        } else if t > 1.0 {
            t = 1.0;
            s = ((b - c) / a).clamp(0.0, 1.0);
        }
        (s, t)
    };
    if !(s.is_finite() && t.is_finite()) {
        return None;
    }
    let p = a0 + d1 * s;
    let q = b0 + d2 * t;
    let diff = p - q;
    Some((p, q, diff.dot(diff)))
}

pub(super) fn weld_energy(sim: &Sim) -> f64 {
    let mut e = 0.0;
    for w in &sim.welds {
        if w.torn {
            continue;
        }
        let stretch = (sim.pos[w.a] - sim.pos[w.b]).length() - w.rest;
        if stretch.is_finite() {
            e += 0.5 * w.stiffness * stretch * stretch;
        }
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3::new(x, y, z)
    }

    #[test]
    fn crossing_segments_meet() {
        let (p, q, d2) = segment_closest(
            v(-1.0, 0.0, 0.0),
            v(1.0, 0.0, 0.0),
            v(0.0, -1.0, 0.0),
            v(0.0, 1.0, 0.0),
        )
        .unwrap();
        assert_eq!(d2, 0.0);
        assert_eq!(p, v(0.0, 0.0, 0.0));
        assert_eq!(q, v(0.0, 0.0, 0.0));
    }

    #[test]
    fn parallel_offset_is_the_separation() {
        let (_, _, d2) = segment_closest(
            v(0.0, 0.0, 0.0),
            v(2.0, 0.0, 0.0),
            v(1.0, 1.0, 0.0),
            v(3.0, 1.0, 0.0),
        )
        .unwrap();
        assert_eq!(d2, 1.0);
    }

    #[test]
    fn separated_ends_meet_at_the_tips() {
        let (p, q, d2) = segment_closest(
            v(0.0, 0.0, 0.0),
            v(1.0, 0.0, 0.0),
            v(2.0, 0.0, 0.0),
            v(3.0, 0.0, 0.0),
        )
        .unwrap();
        assert_eq!(d2, 1.0);
        assert_eq!(p, v(1.0, 0.0, 0.0));
        assert_eq!(q, v(2.0, 0.0, 0.0));
    }

    #[test]
    fn skew_segments_keep_their_offset() {
        let (p, q, d2) = segment_closest(
            v(0.0, 0.0, 0.0),
            v(1.0, 0.0, 0.0),
            v(0.5, 1.0, -1.0),
            v(0.5, 1.0, 1.0),
        )
        .unwrap();
        assert_eq!(d2, 1.0);
        assert_eq!(p, v(0.5, 0.0, 0.0));
        assert_eq!(q, v(0.5, 1.0, 0.0));
    }
}
