//! The rest of what meshoptimizer did for us, next to ours: the order of triangles and vertices, small pieces for graphics
//! cards, and fewer triangles where only places count.
use crate::measure::{Off, Tree, off, places, tips};
use crate::models::{Chance, Shape, V3, dot, sub, unit};
use adaptive_geom::optimize::{
    MeshletBatch, MeshletDescriptor, SimplifyOutput, analyze_acmr, build_meshlets,
    optimize_mesh_overdraw, optimize_mesh_vertex_cache, simplify_qem_with_locks,
};
use meshopt::{SimplifyOptions, SimplifyVertex, VertexDataAdapter, typed_to_bytes};
use std::collections::HashMap;
use std::time::Instant;

type Triangles = Vec<[u32; 3]>;

fn adapter(positions: &[V3]) -> VertexDataAdapter<'_> {
    VertexDataAdapter::new(typed_to_bytes(positions), 12, 0).expect("positions follow each other")
}

fn threes(flat: &[u32]) -> Triangles {
    flat.as_chunks::<3>().0.to_vec()
}

fn their_pieces(positions: &[V3], own: &Triangles, v: usize, t: usize, cone: f32) -> MeshletBatch {
    let vertices = adapter(positions);
    let made = meshopt::build_meshlets(own.as_flattened(), &vertices, v, t, cone);
    let mut out = MeshletBatch::default();
    for (piece, at) in made.iter().zip(&made.meshlets) {
        let b = meshopt::compute_meshlet_bounds(piece, &vertices);
        out.descriptors.push(MeshletDescriptor {
            vertex_offset: at.vertex_offset,
            triangle_offset: out.triangle_indices.len() as u32,
            vertex_count: at.vertex_count,
            triangle_count: at.triangle_count,
            center: b.center,
            radius: b.radius,
            cone_axis: b.cone_axis,
            cone_cutoff: b.cone_cutoff,
        });
        out.triangle_indices
            .extend_from_slice(piece.triangles.as_chunks::<3>().0);
    }
    out.vertex_indices = made.vertices;
    out
}

fn their_fewer(positions: &[V3], own: &Triangles, held: &[bool], count: usize) -> SimplifyOutput {
    let locks: Vec<SimplifyVertex> = (0..positions.len())
        .map(|i| match held.get(i) {
            Some(true) => SimplifyVertex::Lock,
            _ => SimplifyVertex::None,
        })
        .collect();
    let mut relative_error = 0.0;
    let made = meshopt::simplify_with_locks(
        own.as_flattened(),
        &adapter(positions),
        &locks,
        count * 3,
        0.35,
        SimplifyOptions::None,
        Some(&mut relative_error),
    );
    SimplifyOutput {
        indices: threes(&made),
        relative_error,
    }
}

/// Lets both work in turns. The least time of each in milliseconds, and what they made.
fn both<T>(ours: impl Fn() -> T, theirs: impl Fn() -> T) -> [(f64, T); 2] {
    let begin = Instant::now();
    let once = |work: &dyn Fn() -> T| {
        let start = Instant::now();
        let made = work();
        (start.elapsed().as_secs_f64() * 1e3, made)
    };
    let mut best = [once(&ours), once(&theirs)];
    let mut round = 1;
    while round < 5 || round < 40 && begin.elapsed().as_secs_f32() < 0.5 {
        for (best, now) in best.iter_mut().zip([once(&ours), once(&theirs)]) {
            if now.0 < best.0 {
                *best = now;
            }
        }
        round += 1;
    }
    best
}

/// What a set of pieces is like: how many, vertices for each triangle, how much room they take, how many triangles are left
/// out from behind, in percent.
fn pieces_are(made: &MeshletBatch, size: f32) -> [f32; 4] {
    let triangles = made.triangle_indices.len() as f32;
    let room: f32 = (made.descriptors.iter())
        .map(|d| (d.radius / size).powi(2))
        .sum();
    let mut chance = Chance(5);
    let mut gone = 0.0;
    const VIEWS: usize = 64;
    for _ in 0..VIEWS {
        let way = loop {
            let p: V3 = std::array::from_fn(|_| 2.0 * chance.next() - 1.0);
            if (0.01..1.0).contains(&dot(p, p)) {
                break unit(p);
            }
        };
        let eye = way.map(|v| 3.0 * size * v);
        for d in &made.descriptors {
            let to = sub(d.center, eye);
            if dot(to, d.cone_axis) >= d.cone_cutoff * dot(to, to).sqrt() + d.radius {
                gone += d.triangle_count as f32;
            }
        }
    }
    [
        made.descriptors.len() as f32,
        made.vertex_indices.len() as f32 / triangles,
        room,
        gone / triangles / VIEWS as f32 * 100.0,
    ]
}

fn line(name: &str, what: &str, [ours, theirs]: [(f64, Vec<f32>); 2]) {
    let all = |v: &[f32]| (v.iter().map(|v| format!("{v:.4}"))).collect::<Vec<_>>();
    println!(
        "{name}|{what}|{:.3}|{:.3}|{}|{}",
        ours.0,
        theirs.0,
        all(&ours.1).join(" "),
        all(&theirs.1).join(" ")
    );
}

pub fn compare(shape: &Shape) {
    let name = &shape.name;
    let positions: Vec<V3> = shape.vertices.iter().map(|v| v.at).collect();
    let own = threes(&shape.indices);
    let count = positions.len();
    let size = positions
        .iter()
        .map(|p| dot(*p, *p))
        .fold(0.0, f32::max)
        .sqrt();

    // How many vertices a card works out for each triangle.
    let ordered = both(
        || optimize_mesh_vertex_cache(&own, count),
        || threes(&meshopt::optimize_vertex_cache(own.as_flattened(), count)),
    );
    let theirs = ordered[1].1.clone();
    let judge = |(took, made): (f64, Triangles)| (took, vec![analyze_acmr(&made, count).acmr]);
    line(name, "order", ordered.map(judge));

    // The same, and how often a pixel is drawn. Both begin with the same order.
    let vertices = adapter(&positions);
    let hidden = both(
        || optimize_mesh_overdraw(&theirs, &positions, 1.05),
        || {
            let mut flat = theirs.as_flattened().to_vec();
            meshopt::optimize_overdraw_in_place(&mut flat, &vertices, 1.05);
            threes(&flat)
        },
    );
    let judge = |(took, made): (f64, Triangles)| {
        let drawn = meshopt::analyze_overdraw(made.as_flattened(), &vertices).overdraw;
        (took, vec![analyze_acmr(&made, count).acmr, drawn])
    };
    line(name, "hidden last", hidden.map(judge));

    for (v, t, cone) in [(64, 124, 0.5), (128, 128, 0.25), (128, 128, 0.0)] {
        let made = both(
            || build_meshlets(&positions, &own, v, t, cone),
            || their_pieces(&positions, &own, v, t, cone),
        );
        let judge = |(took, made): (f64, MeshletBatch)| (took, pieces_are(&made, size).to_vec());
        line(name, &format!("pieces {v} {t} {cone}"), made.map(judge));
    }

    // Only places count, so what is in one place is one.
    let mut known = HashMap::new();
    let mut first = Vec::with_capacity(count);
    for (i, p) in (0..).zip(&positions) {
        first.push(*known.entry(p.map(|v| (v + 0.0).to_bits())).or_insert(i));
    }
    let whole: Triangles = (own.iter())
        .map(|t| t.map(|i| first[i as usize]))
        .filter(|[a, b, c]| a != b && b != c && c != a)
        .collect();
    let model = Measured::new(shape, &whole);
    for share in [4, 20] {
        let target = whole.len() / share;
        let made = both(
            || simplify_qem_with_locks(&positions, &whole, &[], target, 0.35),
            || their_fewer(&positions, &whole, &[], target),
        );
        let judge = |(took, made): (f64, SimplifyOutput)| {
            let [from, to] = model.off(&made.indices);
            let most = from.most.max(to.most) / size;
            let mean = (from.mean + to.mean) / 2.0 / size;
            let many = made.indices.len() as f32 / target as f32;
            (took, vec![many, mean, most, made.relative_error * 1e3])
        };
        line(name, &format!("one in {share}"), made.map(judge));
    }

    // Halves of groups with what is around them held, as in `dag.rs`.
    let groups: Vec<Triangles> = build_meshlets(&positions, &whole, 256, 512, 0.0)
        .pieces()
        .into_iter()
        .take(200)
        .collect();
    let mut shared = vec![(u32::MAX, false); count];
    for (g, group) in (0..).zip(&groups) {
        for i in group.as_flattened() {
            let at = &mut shared[*i as usize];
            at.1 |= at.0 != u32::MAX && at.0 != g;
            at.0 = g;
        }
    }
    let locals: Vec<(Vec<V3>, Triangles, Vec<bool>)> = (groups.iter())
        .map(|group| {
            let (mut known, mut points, mut held) = (HashMap::new(), Vec::new(), Vec::new());
            let local = group.iter().map(|t| {
                t.map(|i| {
                    *known.entry(i).or_insert_with(|| {
                        points.push(positions[i as usize]);
                        held.push(shared[i as usize].1);
                        points.len() as u32 - 1
                    })
                })
            });
            let local = local.collect();
            (points, local, held)
        })
        .collect();
    type Fewer<'a> = &'a dyn Fn(&[V3], &Triangles, &[bool], usize) -> SimplifyOutput;
    let halve = |by: Fewer| -> Vec<SimplifyOutput> {
        (locals.iter())
            .map(|(points, own, held)| by(points, own, held, own.len() / 2))
            .collect()
    };
    let made = both(
        || halve(&|p, own, held, n| simplify_qem_with_locks(p, own, held, n, 0.35)),
        || halve(&their_fewer),
    );
    let judge = |(took, made): (f64, Vec<SimplifyOutput>)| {
        let (mut many, mut all, mut mean, mut most) = (0, 0, 0.0, 0.0);
        for ((points, own, _), made) in locals.iter().zip(&made) {
            many += made.indices.len();
            all += own.len();
            if own.is_empty() || made.indices.is_empty() {
                continue;
            }
            let [from, to] = Measured::points(points, own).off(&made.indices);
            mean += (from.mean + to.mean) / 2.0 / size;
            most += from.most.max(to.most) / size;
        }
        let each = 1.0 / locals.len() as f32;
        (
            took,
            vec![2.0 * many as f32 / all as f32, mean * each, most * each],
        )
    };
    line(name, "halves of groups", made.map(judge));
}

trait Lists {
    fn pieces(&self) -> Vec<Triangles>;
}

impl Lists for MeshletBatch {
    fn pieces(&self) -> Vec<Triangles> {
        let one = |d: &MeshletDescriptor| {
            let (v, t) = (d.vertex_offset as usize, d.triangle_offset as usize);
            let own = &self.triangle_indices[t..t + d.triangle_count as usize];
            let vertex = |i: u8| self.vertex_indices[v + usize::from(i)];
            own.iter().map(|t| t.map(vertex)).collect()
        };
        self.descriptors.iter().map(one).collect()
    }
}

/// A surface that others are held against.
struct Measured {
    vertices: Vec<crate::models::Vertex>,
    indices: Vec<u32>,
}

impl Measured {
    fn new(shape: &Shape, own: &Triangles) -> Self {
        Self {
            vertices: shape.vertices.clone(),
            indices: own.as_flattened().to_vec(),
        }
    }

    fn points(points: &[V3], own: &Triangles) -> Self {
        let vertex = |p: &V3| crate::models::Vertex {
            at: *p,
            ..Default::default()
        };
        Self {
            vertices: points.iter().map(vertex).collect(),
            indices: own.as_flattened().to_vec(),
        }
    }

    /// From places on it to the other, and back.
    fn off(&self, other: &Triangles) -> [Off; 2] {
        let one = |from: &[u32], to: &[u32]| {
            let all = places(&self.vertices, from, (from.len() / 3 * 4).min(20_000));
            let tree = Tree::new(&self.vertices, to);
            off(&all, &tips(&self.vertices, from), &tree, &[0.0; 64])
        };
        let (own, other) = (&self.indices[..], other.as_flattened());
        [one(own, other), one(other, own)]
    }
}
