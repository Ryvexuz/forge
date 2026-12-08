//! The 0.2 m by 0.4 m wall at the step sizes a refused sweep actually tries.
//! Accent 7504 was not used. Rio 7751 was not read.

use crash_sim::car_contact::ContactSettings;
use crash_sim::format::parse;
use crash_sim::multi_car::{CarControls, CarPlacement, MultiError, MultiSim};
use crash_sim::vec3::Vec3;
use crash_sim::{Config, Sim};
use std::collections::BTreeSet;

fn cfg(h: f64) -> Config {
    Config {
        duration: 1.0,
        dt: h,
        substeps: 1,
        gravity: 9.81,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    }
}

/// 0.2 m in x, 0.4 m in z, 0.4 m in y before one corner is pulled to y = 1.8.
fn wide_wall() -> String {
    "bsn 4\n\
material m stiffness 100 damping 0 fail_force 20\n\
node 0 0 1 0 mass 1\n\
node 1 0.2 1 0 mass 1\n\
node 2 0 1.4 0 mass 1\n\
node 3 0.2 1.4 0 mass 1\n\
node 4 0 1 0.4 mass 1\n\
node 5 0.2 1 0.4 mass 1\n\
node 6 0 1.4 0.4 mass 1\n\
node 7 0.2 1.4 0.4 mass 1\n\
beam 0 1 m\n\
beam 0 2 m\n\
beam 0 4 m\n\
beam 1 3 m\n\
beam 1 5 m\n\
beam 2 3 m\n\
beam 2 6 m\n\
beam 3 7 m\n\
beam 4 5 m\n\
beam 4 6 m\n\
beam 5 7 m\n\
beam 6 7 m\n\
group wall 0 1 2 3 4 5 6 7\n\
voronoi wall seeds 4\n"
        .to_string()
}

fn wide_car(witness: bool) -> String {
    let mut text = "bsn 4\n\
material weak stiffness 100 damping 0 fail_force 20\n\
material soft stiffness 1 damping 0\n\
node 0 0 1 0 mass 1\n\
node 1 0.2 1 0 mass 1\n\
node 2 0 1.4 0 mass 1\n\
node 3 0.2 1.4 0 mass 1\n\
node 4 0 1 0.4 mass 1\n\
node 5 0.2 1 0.4 mass 1\n\
node 6 0 1.4 0.4 mass 1\n\
node 7 0.2 1.4 0.4 mass 1\n"
        .to_string();
    if witness {
        text.push_str("node 8 0 2 1 mass 1\nnode 9 2 2 1 mass 1\n");
    }
    text.push_str(
        "beam 0 1 weak\n\
beam 0 2 weak\n\
beam 0 4 weak\n\
beam 1 3 weak\n\
beam 1 5 weak\n\
beam 2 3 weak\n\
beam 2 6 weak\n\
beam 3 7 weak\n\
beam 4 5 weak\n\
beam 4 6 weak\n\
beam 5 7 weak\n\
beam 6 7 weak\n",
    );
    if witness {
        text.push_str("beam 8 9 soft rest 1\n");
    }
    text.push_str(
        "group wall 0 1 2 3 4 5 6 7\n\
voronoi wall seeds 4\n\
wheel w mount 0 radius 0.2 width 0.1 mass 5 inertia 0.1 steerable yes driven yes braked yes\n\
suspension w spring 100 damper 10 rest 0.5 travel 0.2 0.8\n\
tyre w mu 1 radial_stiffness 1000 radial_damping 10 long_stiffness 5 lat_stiffness 5\n\
controls max_steer_deg 20 max_drive_torque 10 max_brake_torque 10\n",
    );
    text
}

fn stretch(sim: &mut Sim) {
    sim.pos[2].y = 1.8;
}

fn rel(err: f64, scale: f64) -> f64 {
    err.abs() / scale.abs().max(1e-30)
}

/// Independent convex hull of the frozen nodes: supporting faces, coplanar points merged.
fn hull_mass_properties(pts: &[Vec3]) -> (f64, Vec3, [f64; 6]) {
    let scale = extent(pts);
    let tol = 1e-8 * scale * scale * scale;
    let mut keys = BTreeSet::new();
    let mut faces = Vec::new();
    let n = pts.len();
    for i in 0..n {
        for j in (i + 1)..n {
            for k in (j + 1)..n {
                let nrm = (pts[j] - pts[i]).cross(pts[k] - pts[i]);
                if nrm.length() <= 1e-8 * scale * scale {
                    continue;
                }
                let mut pos = false;
                let mut neg = false;
                let mut on = vec![i, j, k];
                for t in 0..n {
                    if t == i || t == j || t == k {
                        continue;
                    }
                    let o = nrm.dot(pts[t] - pts[i]);
                    if o > tol {
                        pos = true;
                    } else if o < -tol {
                        neg = true;
                    } else {
                        on.push(t);
                    }
                    if pos && neg {
                        break;
                    }
                }
                if pos && neg {
                    continue;
                }
                on.sort_unstable();
                on.dedup();
                if !keys.insert(on.clone()) {
                    continue;
                }
                let outward = if pos { -nrm } else { nrm };
                faces.extend(face_fan(pts, &on, outward));
            }
        }
    }
    let mut vol6 = 0.0;
    let mut mx = 0.0;
    let mut my = 0.0;
    let mut mz = 0.0;
    let mut x2 = 0.0;
    let mut y2 = 0.0;
    let mut z2 = 0.0;
    let mut xy = 0.0;
    let mut xz = 0.0;
    let mut yz = 0.0;
    for tri in &faces {
        let (a, b, c) = (pts[tri[0]], pts[tri[1]], pts[tri[2]]);
        let det = a.dot(b.cross(c));
        vol6 += det;
        mx += det * (a.x + b.x + c.x);
        my += det * (a.y + b.y + c.y);
        mz += det * (a.z + b.z + c.z);
        x2 += det * (a.x * a.x + b.x * b.x + c.x * c.x + a.x * b.x + a.x * c.x + b.x * c.x);
        y2 += det * (a.y * a.y + b.y * b.y + c.y * c.y + a.y * b.y + a.y * c.y + b.y * c.y);
        z2 += det * (a.z * a.z + b.z * b.z + c.z * c.z + a.z * b.z + a.z * c.z + b.z * c.z);
        xy += det
            * (2.0 * a.x * a.y
                + 2.0 * b.x * b.y
                + 2.0 * c.x * c.y
                + a.x * b.y
                + a.y * b.x
                + a.x * c.y
                + a.y * c.x
                + b.x * c.y
                + b.y * c.x);
        xz += det
            * (2.0 * a.x * a.z
                + 2.0 * b.x * b.z
                + 2.0 * c.x * c.z
                + a.x * b.z
                + a.z * b.x
                + a.x * c.z
                + a.z * c.x
                + b.x * c.z
                + b.z * c.x);
        yz += det
            * (2.0 * a.y * a.z
                + 2.0 * b.y * b.z
                + 2.0 * c.y * c.z
                + a.y * b.z
                + a.z * b.y
                + a.y * c.z
                + a.z * c.y
                + b.y * c.z
                + b.z * c.y);
    }
    let volume = vol6 / 6.0;
    let centre = Vec3::new(mx, my, mz) * (1.0 / (4.0 * vol6));
    let m = volume;
    let inertia = [
        y2 / 60.0 + z2 / 60.0 - m * (centre.y * centre.y + centre.z * centre.z),
        x2 / 60.0 + z2 / 60.0 - m * (centre.x * centre.x + centre.z * centre.z),
        x2 / 60.0 + y2 / 60.0 - m * (centre.x * centre.x + centre.y * centre.y),
        -xy / 120.0 + m * centre.x * centre.y,
        -xz / 120.0 + m * centre.x * centre.z,
        -yz / 120.0 + m * centre.y * centre.z,
    ];
    (volume, centre, inertia)
}

fn face_fan(pts: &[Vec3], on: &[usize], outward: Vec3) -> Vec<[usize; 3]> {
    if on.len() < 3 {
        return Vec::new();
    }
    let Some(normal) = outward.normalized() else {
        return Vec::new();
    };
    let tangent = if normal.x.abs() <= normal.y.abs() && normal.x.abs() <= normal.z.abs() {
        Vec3::new(0.0, -normal.z, normal.y)
    } else if normal.y.abs() <= normal.z.abs() {
        Vec3::new(-normal.z, 0.0, normal.x)
    } else {
        Vec3::new(-normal.y, normal.x, 0.0)
    };
    let u = tangent * (1.0 / tangent.length());
    let v = normal.cross(u);
    let v = v * (1.0 / v.length());
    let mut flat: Vec<(f64, f64, usize)> = on
        .iter()
        .map(|&idx| {
            let d = pts[idx] - pts[on[0]];
            (d.dot(u), d.dot(v), idx)
        })
        .collect();
    flat.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let cross = |o: &(f64, f64, usize), a: &(f64, f64, usize), b: &(f64, f64, usize)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut lower = Vec::new();
    for pt in &flat {
        while lower.len() >= 2 && cross(&lower[lower.len() - 2], &lower[lower.len() - 1], pt) <= 0.0
        {
            lower.pop();
        }
        lower.push(*pt);
    }
    let mut upper = Vec::new();
    for pt in flat.iter().rev() {
        while upper.len() >= 2 && cross(&upper[upper.len() - 2], &upper[upper.len() - 1], pt) <= 0.0
        {
            upper.pop();
        }
        upper.push(*pt);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    let mut ring: Vec<usize> = lower.into_iter().map(|p| p.2).collect();
    if ring.len() < 3 {
        return Vec::new();
    }
    let n = (pts[ring[1]] - pts[ring[0]]).cross(pts[ring[2]] - pts[ring[0]]);
    if n.dot(normal) < 0.0 {
        ring.reverse();
    }
    let mut tris = Vec::new();
    for i in 1..ring.len() - 1 {
        tris.push([ring[0], ring[i], ring[i + 1]]);
    }
    tris
}

fn extent(pts: &[Vec3]) -> f64 {
    let mut lo = pts[0];
    let mut hi = pts[0];
    for p in pts {
        lo.x = lo.x.min(p.x);
        lo.y = lo.y.min(p.y);
        lo.z = lo.z.min(p.z);
        hi.x = hi.x.max(p.x);
        hi.y = hi.y.max(p.y);
        hi.z = hi.z.max(p.z);
    }
    let d = hi - lo;
    d.x.abs().max(d.y.abs()).max(d.z.abs())
}

fn shifted_inertia(sim: &Sim, origin: Vec3) -> [f64; 6] {
    let mut acc = [0.0; 6];
    for cell in sim.debris_fragments() {
        let d = cell.center - origin;
        let m = cell.mass;
        acc[0] += cell.inertia[0] + m * (d.y * d.y + d.z * d.z);
        acc[1] += cell.inertia[1] + m * (d.x * d.x + d.z * d.z);
        acc[2] += cell.inertia[2] + m * (d.x * d.x + d.y * d.y);
        acc[3] += cell.inertia[3] - m * d.x * d.y;
        acc[4] += cell.inertia[4] - m * d.x * d.z;
        acc[5] += cell.inertia[5] - m * d.y * d.z;
    }
    acc
}

#[test]
fn the_oracle_matches_a_unit_cube() {
    let mut pts = Vec::new();
    for x in [0.0, 1.0] {
        for y in [0.0, 1.0] {
            for z in [0.0, 1.0] {
                pts.push(Vec3::new(x, y, z));
            }
        }
    }
    let (volume, centre, inertia) = hull_mass_properties(&pts);
    assert!(rel(volume - 1.0, 1.0) < 1e-9, "{volume}");
    assert!((centre - Vec3::new(0.5, 0.5, 0.5)).length() < 1e-9);
    assert!(
        rel(inertia[0] - 1.0 / 6.0, 1.0 / 6.0) < 1e-6,
        "{:?}",
        inertia
    );
}

#[test]
fn the_wide_wall_partitions_at_every_halved_step_through_1024() {
    for k in 0..=10 {
        let substeps = 1u32 << k;
        let h = 0.01 / f64::from(substeps);
        let mut step = cfg(0.01);
        step.substeps = substeps;
        let mut sim = Sim::from_body(step.clone(), &parse(&wide_wall()).unwrap()).unwrap();
        stretch(&mut sim);
        sim.advance();
        assert!(
            sim.check().is_ok(),
            "h = {h} refused the wall: {:?}",
            sim.check()
        );
        let cells = sim.debris_fragments();
        assert_eq!(cells.len(), 4, "h = {h}");
        let mass: f64 = cells.iter().map(|c| c.mass).sum();
        assert!(rel(mass - 8.0, 8.0) < 1e-9, "h = {h} mass {mass}");
        let (hull_v, hull_c, hull_i) = hull_mass_properties(&sim.pos[..8]);
        let volume: f64 = cells.iter().map(|c| c.volume).sum();
        assert!(
            rel(volume - hull_v, hull_v) < 1e-6,
            "h = {h} volume {volume} vs hull {hull_v}"
        );
        let mut com = Vec3::ZERO;
        for cell in &cells {
            assert!(
                cell.volume > 1e-8 * volume,
                "h = {h} sliver {}",
                cell.volume
            );
            com += cell.center * cell.volume;
        }
        com = com * (1.0 / volume);
        assert!(
            (com - hull_c).length() < 1e-6,
            "h = {h} com {:?} vs {:?}",
            com,
            hull_c
        );
        let sum = shifted_inertia(&sim, hull_c);
        let density = 8.0 / hull_v;
        for axis in 0..6 {
            let expect = hull_i[axis] * density;
            let scale = expect.abs().max(1e-6);
            assert!(
                rel(sum[axis] - expect, scale) < 1e-5,
                "h = {h} I{axis} {} vs {expect}",
                sum[axis]
            );
        }
        let mut again = Sim::from_body(step, &parse(&wide_wall()).unwrap()).unwrap();
        stretch(&mut again);
        again.advance();
        for (c, d) in cells.iter().zip(again.debris_fragments()) {
            assert_eq!(c.volume.to_bits(), d.volume.to_bits());
            assert_eq!(c.mass.to_bits(), d.mass.to_bits());
            assert_eq!(c.center.x.to_bits(), d.center.x.to_bits());
            assert_eq!(c.center.y.to_bits(), d.center.y.to_bits());
            assert_eq!(c.center.z.to_bits(), d.center.z.to_bits());
        }
    }
}

fn bits(v: Vec3) -> [u64; 3] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

fn placed_car(witness: bool) -> Sim {
    let mut sim = Sim::from_car(cfg(0.01), &parse(&wide_car(witness)).unwrap()).unwrap();
    stretch(&mut sim);
    let speed = Vec3::new(50.0, 0.0, 0.0);
    for v in &mut sim.vel {
        *v = speed;
    }
    for wheel in &mut sim.car.as_mut().unwrap().wheels {
        wheel.vel = speed;
    }
    sim
}

#[test]
fn two_cars_finish_the_bisecting_sweep_and_a_refused_shatter_rolls_back() {
    let h = 0.01;
    // The nominal step moves farther than this, so the sweep bisects. The wheel's
    // axis correction is a fixed jump of about 0.2 m, so the bound sits above that
    // jump and the extra speed is what the smaller steps get under.
    let max_motion = 0.35;
    let skin = max_motion * 8.0;
    let settings = ContactSettings::new(skin, 0.0, h, max_motion, skin / 2.0).unwrap();
    let mut multi = MultiSim::new(
        vec![placed_car(false), placed_car(false)],
        &[
            CarPlacement { offset: Vec3::ZERO },
            CarPlacement {
                offset: Vec3::new(30.0, 0.0, 0.0),
            },
        ],
        settings,
        h,
    )
    .unwrap();
    let report = multi
        .advance_on_sweep(
            &[CarControls {
                throttle: 0.0,
                brake: 0.0,
                steer: 0.0,
            }; 2],
        )
        .unwrap_or_else(|err| panic!("the sweep aborted: {err}"));
    assert!(
        report.substeps >= 2,
        "the nominal step was not bisected: {}",
        report.substeps
    );
    assert!(multi.sim(0).shatter().is_some());
    assert_eq!(multi.sim(0).debris_fragments().len(), 4);
    assert!(multi.sim(0).check().is_ok(), "{:?}", multi.sim(0).check());

    let mut refused = MultiSim::new(
        vec![placed_car(true), placed_car(true)],
        &[
            CarPlacement { offset: Vec3::ZERO },
            CarPlacement {
                offset: Vec3::new(30.0, 0.0, 0.0),
            },
        ],
        settings,
        h,
    )
    .unwrap();
    let pose: Vec<Vec<Vec3>> = (0..2).map(|i| refused.sim(i).pos.to_vec()).collect();
    let vel: Vec<Vec<Vec3>> = (0..2).map(|i| refused.sim(i).vel.to_vec()).collect();
    let wheels: Vec<Vec<(Vec3, Vec3)>> = (0..2)
        .map(|i| {
            refused
                .sim(i)
                .car
                .as_ref()
                .unwrap()
                .wheels
                .iter()
                .map(|w| (w.pos, w.vel))
                .collect()
        })
        .collect();
    let err = refused.advance_on_sweep(
        &[CarControls {
            throttle: 0.0,
            brake: 0.0,
            steer: 0.0,
        }; 2],
    );
    assert!(
        matches!(err, Err(MultiError::Unstable { car: 0, .. })),
        "{err:?}"
    );
    for i in 0..2 {
        assert!(refused.sim(i).shatter().is_none());
        assert!(refused.sim(i).debris_fragments().is_empty());
        for (got, exp) in refused.sim(i).pos.iter().zip(&pose[i]) {
            assert_eq!(bits(*got), bits(*exp));
        }
        for (got, exp) in refused.sim(i).vel.iter().zip(&vel[i]) {
            assert_eq!(bits(*got), bits(*exp));
        }
        for (got, exp) in refused
            .sim(i)
            .car
            .as_ref()
            .unwrap()
            .wheels
            .iter()
            .zip(&wheels[i])
        {
            assert_eq!(bits(got.pos), bits(exp.0));
            assert_eq!(bits(got.vel), bits(exp.1));
        }
    }
}
