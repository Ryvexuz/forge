//! The yardstick for questions to triangle meshes: Parry and ours by turns, on the same meshes.
//!
//! `mesh_queries answers` compares what each says with the slow way of `tests/judge`.
//! `mesh_queries time [TRIANGLES] [WHAT] [MODEL.glb …]` says how long each takes: best and middle of
//! several rounds, in which the two take turns. WHAT is a part of a line's name, or `all`.
//!
//! All corners are rounded to `f32` first, so that both engines hold the same mesh; only the cases that
//! say `far` are places that Parry's numbers cannot tell apart. That is unfair to it and what we need.

#[path = "../tests/judge/mod.rs"]
mod judge;

use judge::Dice;
use mesh_kernel::spatial::{
    ContactHit, MeshSpatialBackend, RayCulling, SpatialMeshQuery, gjk_epa_contact_convex_hulls,
};
use mesh_kernel::spatial_bvh::{self, FoundationBvhSpatialBackend};
use mesh_kernel::vec3::Vec3;
use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

type Triangles = Vec<[usize; 3]>;

struct Shape {
    name: String,
    vertices: Vec<Vec3>,
    triangles: Triangles,
    closed: bool,
}

fn single(v: Vec3) -> Vec3 {
    Vec3::new(
        f64::from(v.x as f32),
        f64::from(v.y as f32),
        f64::from(v.z as f32),
    )
}

/// A closed ball with lumps, of about so many triangles.
fn lumps(triangles: usize) -> Shape {
    let rings = ((triangles as f64 / 4.0).sqrt() as usize).max(3);
    let around = 2 * rings;
    let mut vertices = vec![Vec3::new(0.0, 0.0, 1.0)];
    for r in 1..rings {
        for a in 0..around {
            let (up, turn) = (
                std::f64::consts::PI * r as f64 / rings as f64,
                std::f64::consts::TAU * a as f64 / around as f64,
            );
            let far = 1.0 + 0.15 * (5.0 * turn).sin() * (4.0 * up).sin();
            vertices.push(Vec3::new(up.sin() * turn.cos(), up.sin() * turn.sin(), up.cos()) * far);
        }
    }
    vertices.push(Vec3::new(0.0, 0.0, -1.0));
    let (last, at) = (vertices.len() - 1, |r: usize, a: usize| {
        1 + (r - 1) * around + a % around
    });
    let mut triangles = Vec::new();
    for a in 0..around {
        triangles.push([0, at(1, a), at(1, a + 1)]);
        triangles.push([last, at(rings - 1, a + 1), at(rings - 1, a)]);
        for r in 1..rings - 1 {
            triangles.push([at(r, a), at(r + 1, a), at(r + 1, a + 1)]);
            triangles.push([at(r, a), at(r + 1, a + 1), at(r, a + 1)]);
        }
    }
    Shape {
        name: "lumps".into(),
        vertices,
        triangles,
        closed: true,
    }
}

/// Hills, open below.
fn ground(triangles: usize) -> Shape {
    let n = ((triangles as f64 / 2.0).sqrt() as usize).max(1);
    let mut dice = Dice(7);
    let mut vertices = Vec::new();
    for y in 0..=n {
        for x in 0..=n {
            let (x, y) = (
                2.0 * x as f64 / n as f64 - 1.0,
                2.0 * y as f64 / n as f64 - 1.0,
            );
            let z = 0.1 * (7.0 * x).sin() * (5.0 * y).cos() + dice.unit() * 0.3 / n as f64;
            vertices.push(Vec3::new(x, y, z));
        }
    }
    let at = |x: usize, y: usize| y * (n + 1) + x;
    let mut triangles = Vec::new();
    for y in 0..n {
        for x in 0..n {
            triangles.push([at(x, y), at(x + 1, y), at(x + 1, y + 1)]);
            triangles.push([at(x, y), at(x + 1, y + 1), at(x, y + 1)]);
        }
    }
    Shape {
        name: "ground".into(),
        vertices,
        triangles,
        closed: false,
    }
}

/// Loose triangles of very different sizes, some of them needles.
fn soup(triangles: usize) -> Shape {
    let mut dice = Dice(11);
    let one = Vec3::new(1.0, 1.0, 1.0);
    let mut shape = Shape {
        name: "soup".into(),
        vertices: vec![],
        triangles: vec![],
        closed: false,
    };
    let usual = 3.0 / (triangles as f64).cbrt();
    for i in 0..triangles {
        let size = usual * dice.unit().powi(4) * 2.0;
        let (at, long, side) = (dice.point(-one, one), dice.way() * size, dice.way() * size);
        let side = if i % 10 == 0 { side * 1e-3 } else { side };
        let first = shape.vertices.len();
        shape
            .vertices
            .extend([at, at + long, at + long * 0.5 + side]);
        shape.triangles.push([first, first + 1, first + 2]);
    }
    shape
}

/// The triangles of a model, moved and scaled into the box from -1 to 1.
fn model(path: &str) -> Shape {
    let bytes = std::fs::read(path).expect("a model");
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four")) as usize;
    let long = word(12);
    let text = std::str::from_utf8(&bytes[20..20 + long]).expect("text");
    let json = foundation::json::parse_json(text).expect("JSON");
    let start = 28 + long;
    let number = |v: &foundation::json::JsonValue, key: &str| {
        v.get(key).and_then(|n| n.as_f64()).map(|n| n as usize)
    };
    let read = |accessor: usize| {
        let a = &json
            .get("accessors")
            .and_then(|a| a.as_array())
            .expect("accessors")[accessor];
        let v = &json
            .get("bufferViews")
            .and_then(|v| v.as_array())
            .expect("views")[number(a, "bufferView").expect("a view")];
        let kind = number(a, "componentType").expect("a type");
        let one = match kind {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            _ => 4,
        };
        let wide = if a.get("type").and_then(|t| t.as_str()) == Some("VEC3") {
            3
        } else {
            1
        };
        let step = number(v, "byteStride").unwrap_or(one * wide);
        let from =
            start + number(v, "byteOffset").unwrap_or(0) + number(a, "byteOffset").unwrap_or(0);
        let mut all = Vec::new();
        for i in 0..number(a, "count").expect("a count") {
            for k in 0..wide {
                let b = &bytes[from + i * step + k * one..];
                all.push(match kind {
                    5120 => f64::from(b[0] as i8),
                    5121 => f64::from(b[0]),
                    5122 => f64::from(i16::from_le_bytes([b[0], b[1]])),
                    5123 => f64::from(u16::from_le_bytes([b[0], b[1]])),
                    5125 => f64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                    _ => f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                });
            }
        }
        all
    };
    let mut shape = Shape {
        name: path
            .rsplit('/')
            .next()
            .unwrap_or(path)
            .trim_end_matches(".glb")
            .into(),
        vertices: vec![],
        triangles: vec![],
        closed: false,
    };
    for mesh in json
        .get("meshes")
        .and_then(|m| m.as_array())
        .expect("meshes")
    {
        for part in mesh
            .get("primitives")
            .and_then(|p| p.as_array())
            .expect("parts")
        {
            let first = shape.vertices.len();
            let places = part
                .get("attributes")
                .and_then(|a| number(a, "POSITION"))
                .expect("places");
            shape
                .vertices
                .extend(read(places).chunks(3).map(|p| Vec3::new(p[0], p[1], p[2])));
            let corners = read(number(part, "indices").expect("indices"));
            shape.triangles.extend(
                corners
                    .chunks(3)
                    .map(|t| [0, 1, 2].map(|k| first + t[k] as usize)),
            );
        }
    }
    let (low, high) = judge::bounds(&shape.vertices);
    let (middle, size) = ((low + high) * 0.5, high - low);
    let scale = 2.0 / size.x.max(size.y).max(size.z);
    for v in &mut shape.vertices {
        *v = single((*v - middle) * scale);
    }
    shape
}

struct Pair {
    parry: SpatialMeshQuery,
    ours: FoundationBvhSpatialBackend,
}

fn both(shape: &Shape, oriented: bool) -> Pair {
    let (v, t) = (&shape.vertices, &shape.triangles);
    Pair {
        parry: SpatialMeshQuery::from_triangles_f64(v, t, oriented).expect("a mesh"),
        ours: FoundationBvhSpatialBackend::from_triangles_f64(v, t, oriented).expect("a mesh"),
    }
}

// ---- Answers ----

#[derive(Default)]
struct Verdict {
    asked: usize,
    /// Yes instead of no, no instead of yes, or no answer at all.
    wrong: usize,
    /// The widest difference, in parts of the size of the mesh.
    off: f64,
}

#[derive(Default)]
struct Verdicts(BTreeMap<(String, &'static str, &'static str), Verdict>);

impl Verdicts {
    fn number(
        &mut self,
        case: &str,
        what: &'static str,
        who: &'static str,
        said: Option<f64>,
        right: Option<f64>,
        size: f64,
    ) {
        let v = self.0.entry((case.into(), what, who)).or_default();
        v.asked += 1;
        match (said, right) {
            (Some(a), Some(b)) if a.is_finite() => v.off = v.off.max((a - b).abs() / size),
            (None, None) => {}
            _ => v.wrong += 1,
        }
    }

    fn yes(&mut self, case: &str, what: &'static str, who: &'static str, right: bool) {
        let v = self.0.entry((case.into(), what, who)).or_default();
        v.asked += 1;
        v.wrong += usize::from(!right);
    }

    fn print(&self) {
        println!(
            "{:<12} {:<22} {:<6} {:>6} {:>6} {:>10}",
            "mesh", "question", "engine", "asked", "wrong", "off by"
        );
        for ((case, what, who), v) in &self.0 {
            println!(
                "{case:<12} {what:<22} {who:<6} {:>6} {:>6} {:>10.1e}",
                v.asked, v.wrong, v.off
            );
        }
    }
}

fn answers() {
    let mut all = Verdicts::default();
    let near = Vec3::default();
    let cases: [(&str, Shape, f64, Vec3, f64); 9] = [
        ("lumps", lumps(2000), 1.0, near, 1.0),
        ("ground", ground(2000), 1.0, near, 1.0),
        ("soup", soup(2000), 1.0, near, 1.0),
        ("tiny", lumps(2000), 1e-5, near, 1.0),
        ("huge", lumps(2000), 1e7, near, 1.0),
        ("flat", lumps(2000), 1.0, near, 1e-4),
        ("far 1 km", lumps(2000), 1.0, Vec3::new(1e3, -1e3, 1e3), 1.0),
        (
            "far 1000 km",
            lumps(2000),
            1.0,
            Vec3::new(1e6, 1e6, -1e6),
            1.0,
        ),
        ("huge soup", soup(2000), 1e7, near, 1.0),
    ];
    for (case, mut shape, scale, offset, flat) in cases {
        for v in &mut shape.vertices {
            *v = single(Vec3::new(v.x, v.y, v.z * flat)) * scale + offset;
        }
        let both = both(&shape, shape.closed);
        judge_mesh(&mut all, case, &shape, &both, scale, offset, flat);
    }
    hulls(&mut all);
    all.print();
}

fn judge_mesh(
    all: &mut Verdicts,
    case: &str,
    shape: &Shape,
    both: &Pair,
    scale: f64,
    offset: Vec3,
    flat: f64,
) {
    let (v, t) = (&shape.vertices, &shape.triangles);
    let engines: [(&'static str, &dyn MeshSpatialBackend); 2] =
        [("Parry", &both.parry), ("ours", &both.ours)];
    let mut dice = Dice(1);
    let wide = Vec3::new(1.5, 1.5, 1.5 * flat);
    let place = |dice: &mut Dice| dice.point(-wide, wide) * scale + offset;
    for _ in 0..1500 {
        let p = place(&mut dice);
        let right = judge::closest(p, v, t);
        let inside = shape.closed.then(|| judge::winding(p, v, t) > 0.5);
        for (who, engine) in engines {
            let hit = engine.project_point(p, false);
            all.number(
                case,
                "closest point",
                who,
                Some(hit.distance),
                Some(right),
                scale,
            );
            // The triangle it names has to be one that is that close.
            let named = judge::on_triangle(p, t[hit.triangle_id as usize].map(|i| v[i]));
            all.number(
                case,
                "triangle it names",
                who,
                Some((named - p).length()),
                Some(right),
                scale,
            );
            if let Some(inside) = inside
                && right > 1e-5 * scale * flat
            {
                all.yes(case, "inside", who, engine.contains_point(p) == inside);
            }
        }
        let to = place(&mut dice) - p;
        let right = judge::ray(p, to, v, t);
        for (who, engine) in engines {
            let hit = engine.cast_ray(p, to, f64::INFINITY, false, RayCulling::TwoSided);
            all.number(case, "ray", who, hit.map(|h| h.time_of_impact), right, 1.0);
        }
        let half = Vec3::new(0.1, 0.1, 0.1 * flat) * scale;
        let right: Vec<u32> = (0..t.len())
            .filter(|&i| {
                judge::boxes_meet(judge::bounds(&t[i].map(|i| v[i])), (p - half, p + half))
            })
            .map(|i| i as u32)
            .collect();
        for (who, engine) in engines {
            all.yes(
                case,
                "triangles in a box",
                who,
                engine.query_aabb(p - half, p + half) == right,
            );
        }
    }
    // Straight at corners and sides from outside: a closed mesh must not have holes there.
    if shape.closed {
        for i in 0..1500 {
            let [a, b, c] = t[(i * 7919) % t.len()].map(|i| v[i]);
            let aim = match i % 3 {
                0 => a,
                1 => (a + b) * 0.5,
                _ => a + (c - a) * 0.3,
            };
            let from = dice.way() * (4.0 * scale) + offset;
            // At the outline a ray only grazes the mesh and may as well miss it: it has to go in or out here.
            let little = (aim - from) * (2.5e-3 * flat.min(0.1));
            if (judge::winding(aim + little, v, t) > 0.5)
                == (judge::winding(aim - little, v, t) > 0.5)
            {
                continue;
            }
            for (who, engine) in engines {
                let hit =
                    engine.cast_ray(from, aim - from, f64::INFINITY, false, RayCulling::TwoSided);
                all.yes(
                    case,
                    "ray at an edge",
                    who,
                    hit.is_some_and(|h| h.time_of_impact < 1.0 + 1e-5),
                );
            }
        }
    }
    for i in 0..300 {
        let p = place(&mut dice);
        let radius = dice.between(0.02, 0.4) * scale;
        let reach = 0.1 * scale;
        let right = Some(judge::closest(p, v, t) - radius).filter(|&g| g <= reach);
        let gap = |hit: Option<ContactHit>| hit.map(|h| -h.penetration_depth);
        all.number(
            case,
            "contact with a ball",
            "Parry",
            gap(both.parry.contact_with_sphere(p, radius, reach)),
            right,
            scale,
        );
        all.number(
            case,
            "contact with a ball",
            "ours",
            gap(both.ours.contact_with_sphere(p, radius, reach)),
            right,
            scale,
        );
        if i >= 120 {
            continue;
        }
        let half = dice.point(Vec3::new(0.02, 0.02, 0.02), Vec3::new(0.2, 0.2, 0.2)) * scale;
        let right = judge::mesh_gap(&judge::corners(p, half), v, t, reach);
        all.number(
            case,
            "contact with a box",
            "Parry",
            gap(both.parry.contact_with_box(p, half, reach)),
            right,
            scale,
        );
        all.number(
            case,
            "contact with a box",
            "ours",
            gap(both.ours.contact_with_box(p, half, reach)),
            right,
            scale,
        );
        let points: Vec<Vec3> = (0..10).map(|_| p + dice.way() * (0.2 * scale)).collect();
        let right = judge::mesh_gap(&points, v, t, reach);
        all.number(
            case,
            "contact with points",
            "Parry",
            gap(both.parry.contact_with_convex_points(&points, reach)),
            right,
            scale,
        );
        all.number(
            case,
            "contact with points",
            "ours",
            gap(both.ours.contact_with_convex_points(&points, reach)),
            right,
            scale,
        );
    }
}

/// Pairs of hulls, from far apart to deep in each other, and the exactly aligned ones that trip a search.
fn hull_cases() -> Vec<(&'static str, Vec<Vec3>, Vec<Vec3>)> {
    let mut dice = Dice(5);
    let one = Vec3::new(1.0, 1.0, 1.0);
    let zero = Vec3::default();
    let mut all = Vec::new();
    let cloud = |dice: &mut Dice, at: Vec3, n: usize| -> Vec<Vec3> {
        (0..n).map(|_| single(at + dice.way())).collect()
    };
    for i in 0..400 {
        let at = dice.way() * dice.between(0.0, 3.0);
        let n = 4 + i % 9;
        all.push((
            "any two",
            cloud(&mut dice, zero, n),
            cloud(&mut dice, at, 12 - i % 8),
        ));
        let cube = judge::corners(zero, one);
        let steps = dice.point(-one * 4.0, one * 4.0);
        let grid = Vec3::new(
            steps.x.round() * 0.5,
            steps.y.round() * 0.5,
            steps.z.round() * 0.5,
        );
        all.push(("cubes in step", cube.clone(), judge::corners(grid, one)));
        let little = dice.way() * 1e-6;
        all.push((
            "cubes that graze",
            cube.clone(),
            judge::corners(single(Vec3::new(2.0, 0.5, 0.0) + little), one),
        ));
        let thin = Vec3::new(1.0, 1.0, 1e-4);
        all.push((
            "sheets",
            judge::corners(zero, thin),
            judge::corners(single(dice.point(-one, one)), Vec3::new(1e-4, 1.0, 1.0)),
        ));
        all.push((
            "pebble on a slab",
            judge::corners(zero, Vec3::new(1000.0, 1000.0, 1.0)),
            cloud(&mut dice, zero, 8)
                .iter()
                .map(|&p| single(p * 0.01 + Vec3::new(37.0, -12.0, 1.0 + steps.x * 0.005)))
                .collect(),
        ));
    }
    all
}

fn hulls(all: &mut Verdicts) {
    for (case, a, b) in hull_cases() {
        let right = judge::gap(&a, &b);
        let parry = gjk_epa_contact_convex_hulls(&a, &b);
        let ours = spatial_bvh::gjk_epa_contact_convex_hulls(&a, &b);
        for (who, said) in [("Parry", parry), ("ours", ours)] {
            let hit = said.ok();
            let said = hit.map(|h| -h.penetration_depth);
            all.number(case, "two hulls", who, said, Some(right), 1.0);
            // Moved along the normal by what it says they have to be just out of each other, and the
            // two places have to be that far apart.
            if let Some(h) = hit.filter(|h| h.penetration_depth > 0.0) {
                let left = judge::overlap(&a, &b, h.normal_from_first) - h.penetration_depth;
                all.number(case, "way out of a hull", who, Some(left), Some(0.0), 1.0);
                let apart = (h.point_on_first - h.point_on_second).length();
                all.number(
                    case,
                    "places on hulls",
                    who,
                    Some(apart),
                    Some(h.penetration_depth),
                    1.0,
                );
            }
        }
    }
}

// ---- Time ----

/// Runs the two by turns. Each says how many answers it gave; the sum is only so that nothing is left out.
fn race(name: &str, rounds: usize, count: usize, runs: &mut [(&str, &mut dyn FnMut() -> f64)]) {
    let mut times = vec![Vec::new(); runs.len()];
    for _ in 0..rounds {
        for (i, (_, run)) in runs.iter_mut().enumerate() {
            let start = Instant::now();
            black_box(run());
            times[i].push(start.elapsed().as_secs_f64() / count as f64);
        }
    }
    print!("{name:<34}");
    for (i, (who, _)) in runs.iter().enumerate() {
        times[i].sort_by(f64::total_cmp);
        let show = |s: f64| {
            if s > 1e-4 {
                format!("{:.2} ms", s * 1e3)
            } else {
                format!("{:.0} ns", s * 1e9)
            }
        };
        print!(
            " {who:>6} {:>10} {:>10}",
            show(times[i][0]),
            show(times[i][rounds / 2])
        );
    }
    println!();
}

fn time(shape: &Shape, what: &str) {
    let (v, t) = (&shape.vertices, &shape.triangles);
    println!("-- {} of {} triangles (best, middle)", shape.name, t.len());
    let wants = |name: &str| what == "all" || name.contains(what);
    let rounds = 7;
    for (name, oriented) in [("build", false), ("build oriented", true)] {
        if wants(name) {
            race(
                name,
                if t.len() > 300_000 { 3 } else { rounds },
                1,
                &mut [
                    ("Parry", &mut || {
                        SpatialMeshQuery::from_triangles_f64(v, t, oriented)
                            .expect("a mesh")
                            .triangle_count() as f64
                    }),
                    ("ours", &mut || {
                        FoundationBvhSpatialBackend::from_triangles_f64(v, t, oriented)
                            .expect("a mesh")
                            .triangle_count() as f64
                    }),
                ],
            );
        }
    }
    let both = both(shape, shape.closed);
    let engines: [&dyn MeshSpatialBackend; 2] = [&both.parry, &both.ours];
    let mut dice = Dice(3);
    let wide = Vec3::new(1.5, 1.5, 1.5);
    let n = 2000;
    let all: Vec<Vec3> = (0..n).map(|_| dice.point(-wide, wide)).collect();
    let near: Vec<Vec3> = (0..n)
        .map(|_| v[t[(dice.unit() * t.len() as f64) as usize][0]] + dice.way() * 0.01)
        .collect();
    let across: Vec<Vec3> = (0..n).map(|i| all[(i + 1) % n] - all[i]).collect();
    for (name, points) in [
        ("closest point, near", &near),
        ("closest point, anywhere", &all),
    ] {
        if wants(name) {
            let run = |e: usize| {
                points
                    .iter()
                    .map(|&p| engines[e].project_point(p, false).distance)
                    .sum::<f64>()
            };
            race(
                name,
                rounds,
                n,
                &mut [("Parry", &mut || run(0)), ("ours", &mut || run(1))],
            );
        }
    }
    if shape.closed && wants("inside") {
        let run = |e: usize| {
            near.iter()
                .filter(|&&p| engines[e].contains_point(p))
                .count() as f64
        };
        race(
            "inside",
            rounds,
            n,
            &mut [("Parry", &mut || run(0)), ("ours", &mut || run(1))],
        );
    }
    for (name, from, way) in [
        ("ray across", &all, &across),
        ("ray from the surface", &near, &across),
    ] {
        if wants(name) {
            let run = |e: usize| {
                from.iter()
                    .zip(way)
                    .filter_map(|(&p, &d)| {
                        engines[e].cast_ray(p, d, f64::INFINITY, false, RayCulling::TwoSided)
                    })
                    .map(|h| h.time_of_impact)
                    .sum::<f64>()
            };
            race(
                name,
                rounds,
                n,
                &mut [("Parry", &mut || run(0)), ("ours", &mut || run(1))],
            );
        }
    }
    for (name, half) in [
        ("triangles in a small box", 0.01),
        ("triangles in a large box", 0.2),
    ] {
        if wants(name) {
            let half = Vec3::new(half, half, half);
            let some = &near[..200];
            let run = |e: usize| {
                some.iter()
                    .map(|&p| engines[e].query_aabb(p - half, p + half).len())
                    .sum::<usize>() as f64
            };
            race(
                name,
                rounds,
                some.len(),
                &mut [("Parry", &mut || run(0)), ("ours", &mut || run(1))],
            );
        }
    }
    if wants("pairs") {
        let moved = Shape {
            name: String::new(),
            vertices: v
                .iter()
                .map(|&p| single(p + Vec3::new(0.31, 0.17, 0.05)))
                .collect(),
            triangles: t.clone(),
            closed: false,
        };
        let other = self::both(&moved, false);
        race(
            "pairs with a second mesh",
            3,
            1,
            &mut [
                ("Parry", &mut || {
                    both.parry.bvh_overlap_pairs(&other.parry).len() as f64
                }),
                ("ours", &mut || {
                    both.ours.bvh_overlap_pairs(&other.ours).len() as f64
                }),
            ],
        );
    }
    let few = &near[..200];
    let points: Vec<Vec<Vec3>> = few
        .iter()
        .map(|&p| (0..24).map(|_| p + dice.way() * 0.05).collect())
        .collect();
    let half = Vec3::new(0.05, 0.03, 0.04);
    let depth = |hit: Option<ContactHit>| hit.map_or(0.0, |h| h.penetration_depth);
    if wants("contact with a ball") {
        race(
            "contact with a ball",
            rounds,
            few.len(),
            &mut [
                ("Parry", &mut || {
                    few.iter()
                        .map(|&p| depth(both.parry.contact_with_sphere(p, 0.05, 0.01)))
                        .sum()
                }),
                ("ours", &mut || {
                    few.iter()
                        .map(|&p| depth(both.ours.contact_with_sphere(p, 0.05, 0.01)))
                        .sum()
                }),
            ],
        );
    }
    if wants("contact with a box") {
        race(
            "contact with a box",
            3,
            few.len(),
            &mut [
                ("Parry", &mut || {
                    few.iter()
                        .map(|&p| depth(both.parry.contact_with_box(p, half, 0.01)))
                        .sum()
                }),
                ("ours", &mut || {
                    few.iter()
                        .map(|&p| depth(both.ours.contact_with_box(p, half, 0.01)))
                        .sum()
                }),
            ],
        );
    }
    if wants("contact with points") {
        race(
            "contact with points",
            3,
            few.len(),
            &mut [
                ("Parry", &mut || {
                    points
                        .iter()
                        .map(|p| depth(both.parry.contact_with_convex_points(p, 0.01)))
                        .sum()
                }),
                ("ours", &mut || {
                    points
                        .iter()
                        .map(|p| depth(both.ours.contact_with_convex_points(p, 0.01)))
                        .sum()
                }),
            ],
        );
    }
}

fn time_hulls() {
    let mut dice = Dice(9);
    println!("-- two hulls (best, middle)");
    for n in [8, 32, 200, 2000] {
        for (name, away) in [("apart", 2.5), ("in each other", 1.2)] {
            let pairs: Vec<(Vec<Vec3>, Vec<Vec3>)> = (0..20)
                .map(|_| {
                    let at = dice.way() * away;
                    (
                        (0..n).map(|_| dice.way()).collect(),
                        (0..n).map(|_| at + dice.way()).collect(),
                    )
                })
                .collect();
            race(
                &format!("{n} points, {name}"),
                5,
                pairs.len(),
                &mut [
                    ("Parry", &mut || {
                        pairs
                            .iter()
                            .map(|(a, b)| {
                                gjk_epa_contact_convex_hulls(a, b)
                                    .map_or(0.0, |h| h.penetration_depth)
                            })
                            .sum()
                    }),
                    ("ours", &mut || {
                        pairs
                            .iter()
                            .map(|(a, b)| {
                                spatial_bvh::gjk_epa_contact_convex_hulls(a, b)
                                    .map_or(0.0, |h| h.penetration_depth)
                            })
                            .sum()
                    }),
                ],
            );
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("answers") => answers(),
        Some("time") => {
            let count = args.get(1).and_then(|n| n.parse().ok()).unwrap_or(20_000);
            let what = args.get(2).map_or("all", String::as_str);
            if args.len() > 3 {
                args[3..].iter().for_each(|path| time(&model(path), what));
                return;
            }
            for mut shape in [lumps(count), ground(count), soup(count)] {
                shape.vertices.iter_mut().for_each(|v| *v = single(*v));
                time(&shape, what);
            }
            if what == "all" || what == "hulls" {
                time_hulls();
            }
        }
        _ => eprintln!("mesh_queries answers | time [TRIANGLES] [WHAT] [MODEL.glb …]"),
    }
}
