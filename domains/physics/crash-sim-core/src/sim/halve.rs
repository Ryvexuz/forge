//! Opt-in split of one body into two halves.
//!
//! A file with no `seam` line never enters this pass. Pull and roll reuse the
//! fracture layer's tensile force. Side and pole reuse the blade's kinetic-energy
//! payment. Nothing here was fitted to Accent 7504, and Rio 7751 was not read.
//! See `docs/physics/halve.md`.

use super::{fracture, Sim};
use crate::model::{SeamLine, SeamMode};
use crate::vec3::Vec3;

/// One seam has opened and the body is in two pieces across it.
#[derive(Clone, Debug, PartialEq)]
pub struct SplitEvent {
    pub t: f64,
    pub mode: SeamMode,
    /// Nodes on the positive side of the seam normal, kg.
    pub mass_a: f64,
    /// Nodes on the negative side, kg.
    pub mass_b: f64,
    pub momentum_a_before: Vec3,
    pub momentum_b_before: Vec3,
    pub momentum_a_after: Vec3,
    pub momentum_b_after: Vec3,
    /// `(momentum before) - (momentum after)` of the whole body. Zero when the
    /// pass does not change a velocity. For a side impact or a pole, this is
    /// the normal momentum the external object took.
    pub residual: Vec3,
    /// Section tensile force (N) for pull and roll, fracture energy spent (J)
    /// for side and pole. Zero when the members had already failed.
    pub amount: f64,
    /// Crossing beams plus crossing welds. Both ends of every one have failed.
    pub members: usize,
}

/// Runtime seam. `side` is 0 on the positive side of the unit normal and 1 on
/// the negative side, fixed from the positions at build.
#[derive(Clone)]
pub(super) struct Seam {
    mode: SeamMode,
    normal: Vec3,
    strength: f64,
    energy: f64,
    pole: Option<fracture::Cut>,
    side: Vec<u8>,
    split: bool,
    /// `com_a - com_b` at build. Roll compares the live vector with this one.
    s0: Vec3,
    /// Energy (J) a pole has already spent on beams it severed while the half
    /// was not yet reported. It lives on the seam, so a checkpoint restore
    /// keeps it, and the split carries the sum.
    pole_spent: f64,
    /// Momentum the pole has already removed from side A and side B.
    pole_taken_a: Vec3,
    pole_taken_b: Vec3,
}

fn finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

fn event_time(sim: &Sim, substep: u32, h: f64) -> f64 {
    sim.step as f64 * sim.cfg.dt + substep as f64 * h
}

pub(super) fn seams_from_body(
    lines: &[SeamLine],
    pos: &[Vec3],
    mass: &[f64],
) -> Result<Vec<Seam>, String> {
    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let Some(normal) = line.normal.try_normalize_scaled() else {
            return Err(format!("seam {i} has a normal that is not a direction"));
        };
        let mut side = vec![0u8; pos.len()];
        let mut n_b = 0usize;
        for (k, p) in pos.iter().enumerate() {
            let d = (*p - line.through).dot(normal);
            if !d.is_finite() {
                return Err(format!("seam {i} does not classify node {k}"));
            }
            if d < 0.0 {
                side[k] = 1;
                n_b += 1;
            }
        }
        if n_b == 0 || n_b == pos.len() {
            return Err(format!(
                "seam {i} does not divide the body: one side has no node"
            ));
        }
        let (mass_a, com_a) = side_com(pos, mass, &side, 0)
            .ok_or_else(|| format!("seam {i} has no mass on its positive side"))?;
        let (mass_b, com_b) = side_com(pos, mass, &side, 1)
            .ok_or_else(|| format!("seam {i} has no mass on its negative side"))?;
        if !(mass_a.is_finite() && mass_b.is_finite()) {
            return Err(format!("seam {i} has a mass that is not finite"));
        }
        let s0 = com_a - com_b;
        if !(finite(s0) && s0.dot(s0) > 0.0) {
            return Err(format!("seam {i} starts with both sides at the same place"));
        }
        let pole = if line.mode == SeamMode::Pole {
            Some(fracture::Cut {
                p0: line.pole0,
                p1: line.pole1,
                radius: line.radius,
                energy: line.energy,
            })
        } else {
            None
        };
        out.push(Seam {
            mode: line.mode,
            normal,
            strength: line.strength,
            energy: line.energy,
            pole,
            side,
            split: false,
            s0,
            pole_spent: 0.0,
            pole_taken_a: Vec3::ZERO,
            pole_taken_b: Vec3::ZERO,
        });
    }
    Ok(out)
}

fn side_com(pos: &[Vec3], mass: &[f64], side: &[u8], which: u8) -> Option<(f64, Vec3)> {
    let mut m = 0.0;
    let mut mr = Vec3::ZERO;
    for (i, p) in pos.iter().enumerate() {
        if side[i] != which {
            continue;
        }
        m += mass[i];
        mr += *p * mass[i];
    }
    if !(m.is_finite() && m > 0.0) || !finite(mr) {
        return None;
    }
    Some((m, mr * (1.0 / m)))
}

fn side_velocity(sim: &Sim, side: &[u8], which: u8) -> Option<(f64, Vec3, Vec3)> {
    let mut m = 0.0;
    let mut mr = Vec3::ZERO;
    let mut mv = Vec3::ZERO;
    for i in 0..sim.pos.len() {
        if side[i] != which {
            continue;
        }
        let mass = sim.mass[i];
        m += mass;
        mr += sim.pos[i] * mass;
        mv += sim.vel[i] * mass;
    }
    if !(m.is_finite() && m > 0.0) || !finite(mr) || !finite(mv) {
        return None;
    }
    let inv = 1.0 / m;
    Some((m, mr * inv, mv * inv))
}

fn momentum(sim: &Sim, side: &[u8], which: u8) -> Vec3 {
    let mut p = Vec3::ZERO;
    for i in 0..sim.pos.len() {
        if side[i] == which {
            p += sim.vel[i] * sim.mass[i];
        }
    }
    p
}

fn crosses(side: &[u8], a: usize, b: usize) -> bool {
    side[a] != side[b]
}

fn member_count(sim: &Sim, side: &[u8]) -> usize {
    let beams = sim.beams.iter().filter(|b| crosses(side, b.a, b.b)).count();
    let welds = sim.welds.iter().filter(|w| crosses(side, w.a, w.b)).count();
    beams + welds
}

fn all_failed(sim: &Sim, side: &[u8]) -> bool {
    let beams = sim
        .beams
        .iter()
        .enumerate()
        .all(|(i, b)| !crosses(side, b.a, b.b) || sim.broken[i]);
    let welds = sim.welds.iter().all(|w| !crosses(side, w.a, w.b) || w.torn);
    beams && welds
}

fn sever_crossing(sim: &mut Sim, side: &[u8]) {
    for i in 0..sim.beams.len() {
        let b = sim.beams[i];
        if crosses(side, b.a, b.b) {
            sim.broken[i] = true;
        }
    }
    for w in &mut sim.welds {
        if crosses(side, w.a, w.b) {
            w.torn = true;
        }
    }
}

/// Sum of tensile elastic forces in live crossing members. `None` when a live
/// member has no finite length, the same skip as a beam force.
fn tensile_sum(sim: &Sim, side: &[u8]) -> Option<f64> {
    let mut sum = 0.0;
    for (i, b) in sim.beams.iter().enumerate() {
        if sim.broken[i] || !crosses(side, b.a, b.b) {
            continue;
        }
        let force = fracture::elastic_axial(sim, b.a, b.b, b.rest, b.stiffness)?;
        if force > 0.0 {
            sum += force;
        }
    }
    for w in &sim.welds {
        if w.torn || !crosses(side, w.a, w.b) {
            continue;
        }
        let force = fracture::elastic_axial(sim, w.a, w.b, w.rest, w.stiffness)?;
        if force > 0.0 {
            sum += force;
        }
    }
    if sum.is_finite() {
        Some(sum)
    } else {
        None
    }
}

/// Angle of the live `com_a - com_b` away from the build vector, radians.
fn roll_angle(sim: &Sim, s0: Vec3, side: &[u8]) -> Option<f64> {
    let (_, com_a, _) = side_velocity(sim, side, 0)?;
    let (_, com_b, _) = side_velocity(sim, side, 1)?;
    let live = com_a - com_b;
    let a = s0.try_normalize_scaled()?;
    let b = live.try_normalize_scaled()?;
    let sin = a.cross(b).length();
    let cos = a.dot(b).clamp(-1.0, 1.0);
    let angle = sin.atan2(cos);
    if angle.is_finite() {
        Some(angle)
    } else {
        None
    }
}

fn push_split(
    sim: &mut Sim,
    index: usize,
    side: &[u8],
    t: f64,
    before_a: Vec3,
    before_b: Vec3,
    amount: f64,
) {
    let after_a = momentum(sim, side, 0);
    let after_b = momentum(sim, side, 1);
    let (mass_a, _, _) = side_velocity(sim, side, 0).unwrap_or((0.0, Vec3::ZERO, Vec3::ZERO));
    let (mass_b, _, _) = side_velocity(sim, side, 1).unwrap_or((0.0, Vec3::ZERO, Vec3::ZERO));
    let mode = sim.seams[index].mode;
    sim.seams[index].split = true;
    sim.splits.push(SplitEvent {
        t,
        mode,
        mass_a,
        mass_b,
        momentum_a_before: before_a,
        momentum_b_before: before_b,
        momentum_a_after: after_a,
        momentum_b_after: after_b,
        residual: (before_a + before_b) - (after_a + after_b),
        amount,
        members: member_count(sim, side),
    });
}

fn apply_tension(sim: &mut Sim, index: usize, t: f64) -> bool {
    let mode = sim.seams[index].mode;
    let strength = sim.seams[index].strength;
    let s0 = sim.seams[index].s0;
    let side = sim.seams[index].side.clone();
    if member_count(sim, &side) == 0 {
        return false;
    }
    let before_a = momentum(sim, &side, 0);
    let before_b = momentum(sim, &side, 1);
    if mode == SeamMode::Roll {
        let Some(angle) = roll_angle(sim, s0, &side) else {
            return false;
        };
        if angle < std::f64::consts::FRAC_PI_2 {
            return false;
        }
    }
    if all_failed(sim, &side) {
        push_split(sim, index, &side, t, before_a, before_b, 0.0);
        return true;
    }
    let Some(sum) = tensile_sum(sim, &side) else {
        return false;
    };
    if sum <= strength {
        return false;
    }
    sever_crossing(sim, &side);
    push_split(sim, index, &side, t, before_a, before_b, sum);
    true
}

fn apply_side(sim: &mut Sim, index: usize, t: f64) -> bool {
    let normal = sim.seams[index].normal;
    let energy = sim.seams[index].energy;
    let side = sim.seams[index].side.clone();
    if member_count(sim, &side) == 0 {
        return false;
    }
    let before_a = momentum(sim, &side, 0);
    let before_b = momentum(sim, &side, 1);
    if all_failed(sim, &side) {
        push_split(sim, index, &side, t, before_a, before_b, 0.0);
        return true;
    }
    let Some((mass_a, com_a, v_a)) = side_velocity(sim, &side, 0) else {
        return false;
    };
    let Some((mass_b, com_b, v_b)) = side_velocity(sim, &side, 1) else {
        return false;
    };
    let closing = (v_b - v_a).dot(com_b - com_a);
    if !(closing.is_finite() && closing < 0.0) {
        return false;
    }
    let vn_a = v_a.dot(normal);
    let vn_b = v_b.dot(normal);
    if !(vn_a.is_finite() && vn_b.is_finite()) {
        return false;
    }
    let ke = 0.5 * mass_a * vn_a * vn_a + 0.5 * mass_b * vn_b * vn_b;
    if !(ke.is_finite() && energy > 0.0 && ke >= energy) {
        return false;
    }
    let ratio = (ke - energy) / ke;
    if !(ratio.is_finite() && ratio >= 0.0) {
        return false;
    }
    let scale = ratio.sqrt();
    if !scale.is_finite() {
        return false;
    }
    let mut next = sim.vel.clone();
    for (i, v) in next.iter_mut().enumerate() {
        *v = fracture::scaled_normal(sim.vel[i], normal, scale);
        if !finite(*v) {
            return false;
        }
    }
    sim.vel = next;
    sever_crossing(sim, &side);
    push_split(sim, index, &side, t, before_a, before_b, energy);
    true
}

fn apply_pole(sim: &mut Sim, index: usize, t: f64) -> bool {
    let Some(pole) = sim.seams[index].pole else {
        return false;
    };
    let side = sim.seams[index].side.clone();
    if member_count(sim, &side) == 0 {
        return false;
    }
    // Earlier cuts stay on the seam. A live weld means this call does not
    // report a half, and the next call would otherwise see broken beams and
    // a zero payment.
    let carried_spent = sim.seams[index].pole_spent;
    let carried_a = sim.seams[index].pole_taken_a;
    let carried_b = sim.seams[index].pole_taken_b;
    let before_a = momentum(sim, &side, 0);
    let before_b = momentum(sim, &side, 1);
    let mut spent = 0.0;
    for i in 0..sim.beams.len() {
        if sim.broken[i] {
            continue;
        }
        let bm = sim.beams[i];
        if !crosses(&side, bm.a, bm.b) {
            continue;
        }
        let Some((normal, ke)) = fracture::cut_hit(sim, &pole, bm.a, bm.b) else {
            continue;
        };
        if !(ke.is_finite() && ke >= pole.energy) {
            continue;
        }
        let ratio = (ke - pole.energy) / ke;
        if !(ratio.is_finite() && ratio >= 0.0) {
            continue;
        }
        let scale = ratio.sqrt();
        if !scale.is_finite() {
            continue;
        }
        let next_a = fracture::scaled_normal(sim.vel[bm.a], normal, scale);
        let next_b = fracture::scaled_normal(sim.vel[bm.b], normal, scale);
        if !finite(next_a) || !finite(next_b) {
            continue;
        }
        sim.vel[bm.a] = next_a;
        sim.vel[bm.b] = next_b;
        sim.broken[i] = true;
        spent += pole.energy;
    }
    let after_a = momentum(sim, &side, 0);
    let after_b = momentum(sim, &side, 1);
    sim.seams[index].pole_spent = carried_spent + spent;
    sim.seams[index].pole_taken_a = carried_a + (before_a - after_a);
    sim.seams[index].pole_taken_b = carried_b + (before_b - after_b);
    if !all_failed(sim, &side) {
        return false;
    }
    let amount = sim.seams[index].pole_spent;
    let report_a = after_a + sim.seams[index].pole_taken_a;
    let report_b = after_b + sim.seams[index].pole_taken_b;
    push_split(sim, index, &side, t, report_a, report_b, amount);
    true
}

pub(super) fn apply(sim: &mut Sim, substep: u32, h: f64) -> usize {
    if sim.seams.is_empty() || sim.seams.iter().all(|s| s.split) {
        return 0;
    }
    let t = event_time(sim, substep, h);
    let mut n = 0;
    for i in 0..sim.seams.len() {
        if sim.seams[i].split {
            continue;
        }
        let mode = sim.seams[i].mode;
        let opened = match mode {
            SeamMode::Pull | SeamMode::Roll => apply_tension(sim, i, t),
            SeamMode::Side => apply_side(sim, i, t),
            SeamMode::Pole => apply_pole(sim, i, t),
        };
        if opened {
            n += 1;
        }
    }
    n
}

pub fn split_events_text(events: &[SplitEvent]) -> String {
    events
        .iter()
        .map(|e| {
            format!(
                "split t={:.4} mode={} mass_a={:.6} mass_b={:.6} members={} amount={:.6} residual={:.6} {:.6} {:.6}\n",
                e.t,
                e.mode.as_str(),
                e.mass_a,
                e.mass_b,
                e.members,
                e.amount,
                e.residual.x,
                e.residual.y,
                e.residual.z
            )
        })
        .collect()
}

#[cfg(test)]
mod payment {
    use super::*;
    use crate::model::{BodyBeam, Material, Node, SeamLine, SpotWeld};
    use crate::{Body, Config};

    fn cfg() -> Config {
        Config {
            dt: 0.001,
            substeps: 1,
            gravity: 0.0,
            duration: 1.0,
            ..Config::default()
        }
    }

    /// The payment has to live on the seam: a checkpoint taken after the cut
    /// and restored after the fields are wiped still reports that payment
    /// when the weld finally tears.
    #[test]
    fn deferred_pole_payment_survives_a_checkpoint() {
        let positions = [
            Vec3::new(0.0, 2.0, -1.0),
            Vec3::new(1.0, 2.0, -1.0),
            Vec3::new(0.5, 2.0, -1.0),
            Vec3::new(0.5, 3.0, -1.0),
            Vec3::new(0.0, 2.0, 1.0),
            Vec3::new(1.0, 2.0, 1.0),
            Vec3::new(0.5, 2.0, 1.0),
            Vec3::new(0.5, 3.0, 1.0),
        ];
        let beam_pairs = [
            (2, 6),
            (3, 7),
            (0, 1),
            (0, 2),
            (1, 2),
            (4, 5),
            (4, 6),
            (5, 6),
        ];
        let body = Body {
            materials: vec![Material {
                name: "m".into(),
                stiffness: 100.0,
                damping: 0.0,
                yield_strain: None,
                break_strain: None,
                unload_return: None,
                fail_force: None,
            }],
            solids: Vec::new(),
            nodes: positions
                .iter()
                .enumerate()
                .map(|(i, &pos)| Node {
                    id: i as u32,
                    pos,
                    mass: 1.0,
                })
                .collect(),
            beams: beam_pairs
                .iter()
                .map(|&(a, b)| BodyBeam {
                    a: a as u32,
                    b: b as u32,
                    material: "m".into(),
                    rest: (positions[b] - positions[a]).length(),
                })
                .collect(),
            tets: Vec::new(),
            welds: vec![SpotWeld {
                a: 2,
                b: 6,
                strength: 1_000_000.0,
                stiffness: 100.0,
                damping: 0.0,
            }],
            cuts: Vec::new(),
            seams: vec![SeamLine {
                mode: SeamMode::Pole,
                through: Vec3::new(0.5, 2.0, 0.0),
                normal: Vec3::new(0.0, 0.0, 1.0),
                strength: 0.0,
                energy: 3.0,
                pole0: Vec3::new(0.5, 0.0, 0.0),
                pole1: Vec3::new(0.5, 4.0, 0.0),
                radius: 0.1,
            }],
            voronoi: None,
            groups: Vec::new(),
            velocities: Vec::new(),
            wheels: Vec::new(),
            suspensions: Vec::new(),
            tyres: Vec::new(),
            controls: None,
            planes: Vec::new(),
        };
        let mut sim = Sim::from_body(cfg(), &body).unwrap();
        for id in [2, 3, 6, 7] {
            sim.vel[id].z = 2.0;
        }
        assert_eq!(sim.apply_halves(1, 0.001), 0);
        assert!(sim.splits.is_empty());
        assert_eq!(sim.seams[0].pole_spent.to_bits(), 6.0f64.to_bits());
        assert_eq!(sim.seams[0].pole_taken_a.z.to_bits(), 2.0f64.to_bits());
        assert_eq!(sim.seams[0].pole_taken_b.z.to_bits(), 2.0f64.to_bits());
        let saved = sim.dynamics_checkpoint();
        sim.seams[0].pole_spent = 0.0;
        sim.seams[0].pole_taken_a = Vec3::ZERO;
        sim.seams[0].pole_taken_b = Vec3::ZERO;
        sim.restore_dynamics(&saved);
        assert_eq!(sim.seams[0].pole_spent.to_bits(), 6.0f64.to_bits());
        assert_eq!(sim.seams[0].pole_taken_a.z.to_bits(), 2.0f64.to_bits());
        assert_eq!(sim.seams[0].pole_taken_b.z.to_bits(), 2.0f64.to_bits());
        sim.welds[0].torn = true;
        assert_eq!(sim.apply_halves(2, 0.001), 1);
        let event = &sim.splits[0];
        assert_eq!(event.amount.to_bits(), 6.0f64.to_bits());
        assert_eq!(event.residual.z.to_bits(), 4.0f64.to_bits());
        assert_eq!(event.residual.x.to_bits(), 0.0f64.to_bits());
        assert_eq!(event.residual.y.to_bits(), 0.0f64.to_bits());
    }
}
