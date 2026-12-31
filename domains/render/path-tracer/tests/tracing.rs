//! Every way of tracing must give what trying all triangles one by one gives: the same nearest hit, and
//! nothing may slip through where two triangles meet.

use foundation::rng::Rng;
use gpu::compute_rt::{GpuRtMaterial, INVALID_ID, RtInstance, RtScene};
use path_tracer::embree_rt::{CpuRtAccel, CpuRtBackend, Embree4Accel, EmbreeError};
use path_tracer::tree::{Tree, Use};
use path_tracer::tree_accel::TreeAccel;

mod film;
use film::{V, add, any_direction, cross, sub, times, unit};

fn all_ways(scene: &RtScene) -> Vec<Box<dyn CpuRtAccel>> {
    let mut all: Vec<Box<dyn CpuRtAccel>> = vec![Use::MANY_RAYS, Use::Rays(0)]
        .into_iter()
        .map(|to| Box::new(TreeAccel::for_use(scene, to).expect("our tree")) as _)
        .collect();
    match Embree4Accel::from_rt_scene(scene, None) {
        Ok(embree) => all.push(Box::new(embree)),
        Err(e @ (EmbreeError::MissingDirectory { .. } | EmbreeError::NativeResolve(_))) => {
            assert!(
                std::env::var_os("FORGE_NATIVE_ROOT").is_none(),
                "set, but no Embree: {e}"
            );
            eprintln!("without Embree: {e}");
        }
        Err(e) => panic!("{e}"),
    }
    all
}

/// The world as plain corners, instances written out.
fn corners(scene: &RtScene) -> Vec<[[f64; 3]; 3]> {
    let wide = |v: V| v.map(f64::from);
    let of =
        |t: &gpu::compute_rt::GpuRtTriangle| [t.p0, add(t.p0, t.e1), add(t.p0, t.e2)].map(wide);
    let mut all: Vec<_> = scene.direct_triangles().iter().map(of).collect();
    for copy in &scene.instances {
        let part = scene.prototypes[copy.prototype_id as usize];
        let m = copy.transform.map(f64::from);
        let from = part.tri_offset as usize;
        for t in &scene.proto_triangles[from..from + part.tri_count as usize] {
            all.push(of(t).map(|p| {
                std::array::from_fn(|r| {
                    m[4 * r] * p[0] + m[4 * r + 1] * p[1] + m[4 * r + 2] * p[2] + m[4 * r + 3]
                })
            }));
        }
    }
    all
}

/// Where a line meets a triangle, in double precision: how far, and how far inside of its edges
/// (negative: beside it), as a part of its size and as a length across the ray in steps of the last bit of its corners.
fn meet(t: &[[f64; 3]; 3], from: V, dir: V) -> Option<(f64, f64, f64)> {
    let s = |a: [f64; 3], b: [f64; 3]| -> [f64; 3] { std::array::from_fn(|i| a[i] - b[i]) };
    let c = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let d = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (from, dir) = (from.map(f64::from), dir.map(f64::from));
    let (e1, e2) = (s(t[1], t[0]), s(t[2], t[0]));
    let p = c(dir, e2);
    let det = d(e1, p);
    if det == 0.0 {
        return None;
    }
    let to = s(from, t[0]);
    let u = d(to, p) / det;
    let q = c(to, e1);
    let v = d(dir, q) / det;
    let parts = [1.0 - u - v, u, v];
    let step = t.iter().flatten().fold(0.0, |m: f64, v| m.max(v.abs())) * f64::from(f32::EPSILON);
    let beside = |i: usize| {
        // How long the edge across from this corner looks from along the ray.
        let across = c(s(t[(i + 2) % 3], t[(i + 1) % 3]), dir);
        parts[i] * det.abs() / d(across, across).sqrt().max(1e-300) / step
    };
    let least = |of: [f64; 3]| of[0].min(of[1]).min(of[2]);
    Some((
        d(e2, q) / det,
        least(parts),
        least([beside(0), beside(1), beside(2)]),
    ))
}

/// Compares a ray with trying everything. Rays that graze an edge may count as either, but what they
/// say has to be there.
fn check(world: &[[[f64; 3]; 3]], way: &dyn CpuRtAccel, from: V, dir: V, most: f32) {
    const EDGE: f64 = 1e-4;
    let nearest = |counts: &dyn Fn(f64, f64) -> bool| {
        let hits = world.iter().filter_map(|t| meet(t, from, dir));
        let hits = hits.filter(|&(t, inside, steps)| {
            counts(inside, steps) && t >= 1e-5 && t <= f64::from(most)
        });
        hits.map(|(t, ..)| t).fold(f64::INFINITY, f64::min)
    };
    // What is hit for sure, and what might be: a scene does not know its own corners better than to
    // two steps, which for a thin blade is more than that part of its width.
    let sure = nearest(&|inside, _| inside >= EDGE);
    let maybe = nearest(&|inside, steps| inside >= -EDGE || steps >= -2.0);
    let slack = |t: f64| 2e-4 * t.max(1.0);
    let label = way.backend_label();
    match way.intersect_closest(from, dir, 1e-5, most) {
        Some(hit) => {
            let t = f64::from(hit.t);
            assert!(
                t >= maybe - slack(maybe) && (t <= sure + slack(sure) || sure.is_infinite()),
                "{label}: from {from:?} along {dir:?} it says {t}, there is {sure} for sure and {maybe} at an edge"
            );
            assert!(
                maybe.is_finite(),
                "{label}: hits nothing at {t}, from {from:?} along {dir:?}"
            );
        }
        None => assert!(
            sure.is_infinite(),
            "{label}: misses {sure}, from {from:?} along {dir:?}"
        ),
    }
    let shadow = way.occluded(from, dir, 1e-5, most);
    assert!(
        shadow || sure.is_infinite(),
        "{label}: no shadow, but there is {sure}"
    );
    assert!(!shadow || maybe.is_finite(), "{label}: a shadow of nothing");
}

/// A bumpy ball that is closed: neighbours have the same corners, bit for bit.
fn closed_ball(middle: V, r: f32, rings: usize, sides: usize) -> Vec<[V; 3]> {
    let point = |i: usize, j: usize| -> V {
        let (a, b) = (
            i as f32 / rings as f32 * std::f32::consts::PI,
            (j % sides) as f32 / sides as f32 * std::f32::consts::TAU,
        );
        let r = if i == 0 || i == rings {
            r
        } else {
            r * (1.0 + 0.1 * (7.0 * a).sin() * (5.0 * b).cos())
        };
        let ring = if i == rings { 0.0 } else { a.sin() };
        add(
            middle,
            [r * ring * b.cos(), r * a.cos(), r * ring * b.sin()],
        )
    };
    let mut all = Vec::new();
    for i in 0..rings {
        for j in 0..sides {
            let [a, b, c, d] = [
                point(i, j),
                point(i, j + 1),
                point(i + 1, j),
                point(i + 1, j + 1),
            ];
            if i > 0 {
                all.push([a, b, c]);
            }
            if i + 1 < rings {
                all.push([c, b, d]);
            }
        }
    }
    all
}

fn scene_of(triangles: &[[V; 3]]) -> RtScene {
    let mut scene = RtScene::new();
    let paint = scene.add_material(GpuRtMaterial::default());
    for [a, b, c] in triangles {
        scene.add_triangle(*a, *b, *c, paint);
    }
    scene
}

#[test]
fn nearest_hits_are_those_of_trying_everything() {
    let mut rng = Rng::from_seed(1);
    let mut soup = Vec::new();
    for i in 0..1500 {
        let at: V = std::array::from_fn(|_| rng.range_f32(-5.0, 5.0));
        let long = [0.02, 0.4, 6.0][i % 3];
        soup.push([
            at,
            add(
                at,
                times(any_direction(&mut rng), rng.range_f32(0.1, 1.0) * long),
            ),
            add(
                at,
                times(
                    any_direction(&mut rng),
                    rng.range_f32(0.1, 1.0) * long * 0.2,
                ),
            ),
        ]);
    }
    let flat = |scale: f32, at: V| -> Vec<[V; 3]> {
        soup.iter()
            .map(|t| t.map(|p| add(times(p, scale), at)))
            .collect()
    };
    for (scale, at) in [
        (1.0, [0.0; 3]),
        (0.01, [0.0; 3]),
        (100.0, [0.0; 3]),
        (1.0, [300.0, -200.0, 500.0]),
    ] {
        let scene = scene_of(&flat(scale, at));
        let world = corners(&scene);
        for way in all_ways(&scene) {
            let mut rng = Rng::from_seed(2);
            for _ in 0..600 {
                let from = add(
                    times(std::array::from_fn(|_| rng.range_f32(-8.0, 8.0)), scale),
                    at,
                );
                let to = add(
                    times(std::array::from_fn(|_| rng.range_f32(-4.0, 4.0)), scale),
                    at,
                );
                let most = if rng.next_u64() & 1 == 0 {
                    1e20
                } else {
                    5.0 * scale
                };
                check(&world, way.as_ref(), from, unit(sub(to, from)), most);
            }
        }
    }
}

#[test]
fn rays_along_the_axes_and_in_walls_hit_the_same() {
    let mut scene = RtScene::new();
    let paint = scene.add_material(GpuRtMaterial::default());
    for x in -3..3 {
        for z in -3..3 {
            let at = [x as f32, (x * z) as f32 * 0.25, z as f32];
            scene.add_box(at, add(at, [1.0, 1.0, 1.0]), paint);
        }
    }
    let world = corners(&scene);
    for way in all_ways(&scene) {
        for axis in 0..3 {
            for sign in [-1.0, 1.0] {
                for i in 0..200 {
                    let mut from: V = [
                        ((i * 7) % 60) as f32 * 0.1 - 2.95,
                        (i % 11) as f32 * 0.3 - 1.5,
                        ((i * 13) % 60) as f32 * 0.1 - 2.95,
                    ];
                    from[axis] = -10.0 * sign;
                    let mut dir = [0.0, -0.0, 0.0];
                    dir[axis] = sign;
                    check(&world, way.as_ref(), from, dir, 1e20);
                }
            }
        }
    }
}

/// Shoots from inside of a closed ball at its edges and corners. How many of how many rays get out?
fn lost_at_seams(way: &dyn CpuRtAccel, ball: &[[V; 3]], middle: V, r: f32) -> (u32, u32) {
    let mut rng = Rng::from_seed(8);
    let (mut lost, mut tried) = (0, 0);
    for t in ball {
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            for part in [0.0, 0.25, 0.5, rng.next_f32_unit()] {
                let from = add(
                    middle,
                    times(any_direction(&mut rng), 0.5 * r * rng.next_f32_unit()),
                );
                let to = add(times(a, 1.0 - part), times(b, part));
                let dir = unit(sub(to, from));
                tried += 2;
                lost += u32::from(way.intersect_closest(from, dir, 1e-5, 1e20).is_none());
                lost += u32::from(!way.occluded(from, dir, 1e-5, 1e20));
            }
        }
    }
    (lost, tried)
}

/// On balls near and far, small and large. Embree is told apart: it lets about one of 20,000 such rays
/// through even where neighbours have the same corners. Whatever is ours must not lose one.
fn check_seams(round: impl Fn(V, f32) -> V) {
    for (middle, r) in [
        ([0.0; 3], 1.0),
        ([40.0, -7.0, 13.0], 0.5),
        ([0.0; 3], 300.0),
    ] {
        let ball: Vec<[V; 3]> = closed_ball(middle, r, 24, 36)
            .into_iter()
            .map(|t| t.map(|p| round(p, r)))
            .collect();
        for way in all_ways(&scene_of(&ball)) {
            let (lost, tried) = lost_at_seams(way.as_ref(), &ball, middle, r);
            println!(
                "{}: {lost} of {tried} rays get out of a ball of {r}",
                way.backend_label()
            );
            assert!(
                lost == 0 || way.backend() == CpuRtBackend::Embree4,
                "{}: {lost}",
                way.backend_label()
            );
        }
    }
}

#[test]
fn nothing_slips_through_a_seam() {
    // A scene keeps the first corner and the two edges from there. On this grid that is exact, so
    // neighbours have the same corners.
    check_seams(|p, r| {
        let grid = 2.0_f32.powi(r.log2().floor() as i32 - 12);
        p.map(|v| (v / grid).round() * grid)
    });
}

/// Most corners are not on a grid. Then neighbours in a scene differ by the last bit, and there are
/// real gaps between them.
#[test]
fn nothing_slips_through_where_corners_are_rounded() {
    check_seams(|p, _| p);
}

#[test]
fn copies_are_hit_where_they_stand() {
    let ball = scene_of(&closed_ball([0.0; 3], 1.0, 10, 14));
    let mut scene = scene_of(&[[[-9.0, -2.0, 9.0], [9.0, -2.0, 9.0], [0.0, -2.0, -12.0]]]);
    scene.add_prototype(&ball.triangles);
    let mut rng = Rng::from_seed(4);
    for i in 0..40 {
        let x = unit(any_direction(&mut rng));
        let y = unit(cross(x, any_direction(&mut rng)));
        let z = cross(x, y);
        // Some are flat, some long, some turned inside out.
        let size: V = std::array::from_fn(|_| rng.range_f32(0.05, 1.5));
        let mirror = if i % 3 == 0 { -1.0 } else { 1.0 };
        let at: V = std::array::from_fn(|_| rng.range_f32(-5.0, 5.0));
        let row = |r: usize| {
            [
                x[r] * size[0],
                y[r] * size[1],
                z[r] * size[2] * mirror,
                at[r],
            ]
        };
        let rows = [row(0), row(1), row(2)];
        scene.add_instance(RtInstance::new(
            0,
            std::array::from_fn(|k| rows[k / 4][k % 4]),
            INVALID_ID,
        ));
    }
    let world = corners(&scene);
    for way in all_ways(&scene) {
        let mut rng = Rng::from_seed(6);
        for _ in 0..500 {
            let from: V = std::array::from_fn(|_| rng.range_f32(-8.0, 8.0));
            let to: V = std::array::from_fn(|_| rng.range_f32(-4.0, 4.0));
            check(&world, way.as_ref(), from, unit(sub(to, from)), 1e20);
        }
    }
}

#[test]
fn film_scenes_are_traced_like_trying_everything() {
    for shot in [
        Some(film::room()),
        Some(film::slivers()),
        film::bending(0.3),
    ]
    .into_iter()
    .flatten()
    {
        let world = corners(&shot.scene);
        for way in all_ways(&shot.scene) {
            let rays = film::picture_rays(&shot, way.as_ref(), 16, 9);
            for r in rays
                .first
                .iter()
                .chain(&rays.shadow)
                .chain(&rays.scattered)
                .step_by(5)
            {
                check(&world, way.as_ref(), r.from, r.dir, r.most);
            }
        }
    }
}

/// Pictures must not depend on the computer, so neither may the tree.
#[test]
fn a_tree_is_the_same_for_any_number_of_threads() {
    let mut rng = Rng::from_seed(11);
    let mut all: Vec<[V; 3]> = Vec::new();
    for i in 0..70_000 {
        let from = times(any_direction(&mut rng), 5.0);
        // Some are long, so that there is something to cut.
        let long = if i % 16 == 0 { 2.0 } else { 0.05 };
        let [b, c] = [(); 2].map(|()| add(from, times(any_direction(&mut rng), long)));
        all.push([from, b, c]);
    }
    for to in [Use::MANY_RAYS, Use::Rays(0)] {
        let [one, three, six] = [1, 3, 6].map(|threads| {
            let tree = Tree::of_triangles(all.as_slice(), to, &threads::Pool::new(threads));
            format!("{tree:?}")
        });
        assert!(one == three && one == six, "{to:?}");
    }
}
