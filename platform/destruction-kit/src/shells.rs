//! Models as artists make them: several closed parts that touch, overlap or almost touch, such as
//! the boards of a crate. Each is cut by itself, and joints are found where they meet.

use crate::fracture::{Bond, FractureError, Fractured, Piece, Settings};
use crate::mass_props::{self, TriMesh, merge};
use crate::mesh::{Mesh, MeshError, RepairReport, WELD, check, size_of, weld, wide};
use crate::pattern::Pattern;
use crate::quickhull;
use foundation::vec::{DVec3, Vec3};
use game_physics::hull_gaps;
use std::collections::BTreeMap;

/// Parts closer than this share of the model's size are joined.
const NEAR: f64 = 0.005;

/// A model of any number of parts, cut into pieces.
#[derive(Debug, Clone)]
pub struct Shells {
    pub shape: Fractured,
    /// Whether the model has several parts. The parts are then the pieces of level 1, and the first
    /// pattern makes those of level 2.
    pub several: bool,
    /// Triangles that enclose nothing, such as a sticker on a crate. No piece has them.
    pub left_out: Vec<usize>,
}

type Triangle = [DVec3; 3];

/// A closed part of the model.
struct Part {
    triangles: Vec<usize>,
    /// Negative if it faces inwards.
    volume: f64,
}

impl Fractured {
    /// Like [`Fractured::new`] for a model that may have several parts. Those of a pattern's pieces
    /// that a part gets go by its volume. A part that cannot be cut stays whole.
    pub fn of_model(mesh: &Mesh, settings: &Settings) -> Result<Shells, FractureError> {
        check(mesh)?;
        let all: Vec<DVec3> = mesh.positions.iter().map(|&p| wide(p)).collect();
        let size = size_of(&all);
        let (points, remap) = weld(&mesh.positions, size * WELD);
        let corners: Vec<[u32; 3]> = mesh
            .triangles
            .iter()
            .map(|t| t.map(|i| remap[i as usize]))
            .collect();
        let place = |t: usize| corners[t].map(|v| points[v as usize]);
        let mut parts: Vec<Part> = groups(&corners)
            .into_iter()
            .map(|triangles| Part {
                volume: volume(triangles.iter().map(|&t| place(t))),
                triangles,
            })
            .collect();
        if parts.len() == 1 {
            return Ok(Shells {
                shape: Self::new(mesh, settings)?,
                several: false,
                left_out: Vec::new(),
            });
        }
        fill_cavities(&mut parts, &place);

        let total: f64 = parts.iter().map(|part| part.volume.abs()).sum();
        let mut left_out = Vec::new();
        let mut made: Vec<Fractured> = Vec::new();
        let mut problem = None;
        for (n, part) in parts.iter().enumerate() {
            let own = extract(mesh, &part.triangles);
            let share = part.volume.abs() / total.max(f64::MIN_POSITIVE);
            let settings = Settings {
                levels: shared(&settings.levels, share, n as u64),
                ..settings.clone()
            };
            match Self::new(&own, &settings) {
                Ok(cut) => made.push(cut),
                Err(FractureError::Mesh(error)) => {
                    let whole = (error != MeshError::NoVolume)
                        .then(|| uncut(own, f64::from(settings.density)))
                        .flatten();
                    match whole {
                        Some(whole) => made.push(whole),
                        None => left_out.extend(&part.triangles),
                    }
                    problem.get_or_insert(error);
                }
                Err(other) => return Err(other),
            }
        }
        left_out.sort_unstable();
        if made.is_empty() {
            return Err(problem.unwrap_or(MeshError::NoVolume).into());
        }
        Ok(Shells {
            shape: put_together(made, size * NEAR),
            several: true,
            left_out,
        })
    }
}

/// Triangles that hang together over edges that exactly two of them share.
fn groups(corners: &[[u32; 3]]) -> Vec<Vec<usize>> {
    let mut edges: BTreeMap<(u32, u32), Vec<usize>> = BTreeMap::new();
    for (t, v) in corners.iter().enumerate() {
        for i in 0..3 {
            let (a, b) = (v[i], v[(i + 1) % 3]);
            if a != b {
                edges.entry((a.min(b), a.max(b))).or_default().push(t);
            }
        }
    }
    let mut parent: Vec<u32> = (0..corners.len() as u32).collect();
    for uses in edges.values() {
        if let [a, b] = uses[..] {
            crate::union(&mut parent, a as u32, b as u32);
        }
    }
    let mut groups: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for t in 0..corners.len() {
        let root = crate::root(&mut parent, t as u32);
        groups.entry(root).or_default().push(t);
    }
    groups.into_values().collect()
}

fn volume(triangles: impl Iterator<Item = Triangle>) -> f64 {
    let mut first = None;
    let sum: f64 = triangles
        .map(|[a, b, c]| {
            let o = *first.get_or_insert(a);
            (a - o).dot((b - o).cross(c - o))
        })
        .sum();
    sum / 6.0
}

/// Gives what faces inwards to the smallest part around it, which it makes hollow.
fn fill_cavities(parts: &mut Vec<Part>, place: &impl Fn(usize) -> Triangle) {
    let mut n = 0;
    while n < parts.len() {
        if parts[n].volume < 0.0 {
            let inner = place(parts[n].triangles[0])[0];
            let around = |part: &Part| {
                let faces: Vec<Triangle> = part.triangles.iter().map(|&t| place(t)).collect();
                part.volume > 0.0 && crate::inside(&faces, inner)
            };
            let host = (0..parts.len())
                .filter(|&i| i != n && around(&parts[i]))
                .min_by(|&a, &b| parts[a].volume.total_cmp(&parts[b].volume));
            if let Some(host) = host {
                let cavity = std::mem::take(&mut parts[n].triangles);
                parts[host].triangles.extend(cavity);
                parts[host].volume += parts[n].volume;
                parts.remove(n);
                // The host may have moved, but only the ones after it are still to be looked at.
                continue;
            }
        }
        n += 1;
    }
}

/// Some of the triangles as a mesh of their own.
fn extract(mesh: &Mesh, triangles: &[usize]) -> Mesh {
    let mut out = Mesh::default();
    let mut moved: BTreeMap<u32, u32> = BTreeMap::new();
    for &t in triangles {
        let corners = mesh.triangles[t].map(|i| {
            *moved.entry(i).or_insert_with(|| {
                let at = i as usize;
                out.positions.push(mesh.positions[at]);
                out.normals.extend(mesh.normals.get(at));
                out.uvs.extend(mesh.uvs.get(at));
                out.positions.len() as u32 - 1
            })
        });
        out.triangles.push(corners);
        out.materials.extend(mesh.materials.get(t));
    }
    out
}

/// The patterns for a part that has `share` of the volume.
fn shared(levels: &[Pattern], share: f64, part: u64) -> Vec<Pattern> {
    let mut out: Vec<Pattern> = levels.to_vec();
    // What one piece is cut into later does not depend on how many there are.
    if let Some(first) = out.first_mut() {
        crate::fracture::reseed(first, part);
        match first {
            Pattern::Voronoi { pieces, .. }
            | Pattern::Clustered { pieces, .. }
            | Pattern::Slices { pieces, .. } => {
                *pieces = ((*pieces as f64 * share).round() as usize).max(1);
            }
            Pattern::Planks { .. } | Pattern::Bricks { .. } => {}
        }
    }
    out
}

/// A part that is no proper solid, as one piece with its hull to collide with.
fn uncut(mesh: Mesh, density: f64) -> Option<Fractured> {
    let points: Vec<[f64; 3]> = mesh.positions.iter().map(|&p| wide(p).to_array()).collect();
    let hull = quickhull::convex_hull(&points).ok()?;
    let mass = mass_props::compute(
        &TriMesh {
            vertices: hull.vertices.clone(),
            indices: hull.faces,
        },
        density,
    )
    .ok()?;
    let single = |p: &[f64; 3]| Vec3::from_array(p.map(|v| v as f32));
    let piece = Piece {
        parent: None,
        children: Vec::new(),
        level: 0,
        mesh: with_normals(mesh),
        mass,
        hulls: vec![hull.vertices.iter().map(single).collect()],
    };
    Some(Fractured {
        pieces: vec![piece],
        bonds: Vec::new(),
        repair: RepairReport::default(),
    })
}

/// The same with every attribute there, as the pieces of a cut have them.
fn with_normals(mesh: Mesh) -> Mesh {
    let mut out = Mesh {
        materials: mesh.materials.clone(),
        ..Mesh::default()
    };
    if out.materials.is_empty() {
        out.materials = vec![0; mesh.triangles.len()];
    }
    for t in &mesh.triangles {
        let [a, b, c] = t.map(|i| wide(mesh.positions[i as usize]));
        let flat = (b - a)
            .cross(c - a)
            .try_normalize(0.0)
            .unwrap_or(DVec3::Y)
            .to_array()
            .map(|v| v as f32);
        let base = out.positions.len() as u32;
        for &i in t {
            let i = i as usize;
            let normal = mesh.normals.get(i).copied();
            out.positions.push(mesh.positions[i]);
            out.normals.push(normal.unwrap_or(Vec3::from_array(flat)));
            out.uvs.push(mesh.uvs.get(i).copied().unwrap_or([0.0; 2]));
        }
        out.triangles.push([base, base + 1, base + 2]);
    }
    out
}

fn append(whole: &mut Mesh, mesh: &Mesh) {
    let base = whole.positions.len() as u32;
    whole.positions.extend_from_slice(&mesh.positions);
    whole.normals.extend_from_slice(&mesh.normals);
    whole.uvs.extend_from_slice(&mesh.uvs);
    whole.materials.extend_from_slice(&mesh.materials);
    let triangles = mesh.triangles.iter().map(|t| t.map(|v| v + base));
    whole.triangles.extend(triangles);
}

/// One object of the cut parts, level by level as [`Fractured`] has its pieces.
fn put_together(parts: Vec<Fractured>, near: f64) -> Fractured {
    let mut repair = RepairReport::default();
    let mut mesh = Mesh::default();
    let mut hulls = Vec::new();
    let mut mass = parts[0].pieces[0].mass;
    // Every piece with its part and its number there.
    let mut order: Vec<(usize, usize, usize)> = Vec::new();
    for (p, part) in parts.iter().enumerate() {
        repair.holes_filled += part.repair.holes_filled;
        repair.triangles_flipped += part.repair.triangles_flipped;
        repair.triangles_dropped += part.repair.triangles_dropped;
        append(&mut mesh, &part.pieces[0].mesh);
        hulls.extend(part.pieces[0].hulls.iter().cloned());
        if p > 0 {
            mass = merge(&mass, &part.pieces[0].mass);
        }
        let pieces = part.pieces.iter().enumerate();
        order.extend(pieces.map(|(i, piece)| (piece.level, p, i)));
    }
    order.sort_unstable();
    let mut number: Vec<Vec<usize>> = parts.iter().map(|p| vec![0; p.pieces.len()]).collect();
    for (n, &(_, p, i)) in order.iter().enumerate() {
        number[p][i] = n + 1;
    }
    let mut pieces = vec![Piece {
        parent: None,
        children: (1..=parts.len()).collect(),
        level: 0,
        mesh,
        mass,
        hulls,
    }];
    let mut bonds = Vec::new();
    for (p, part) in parts.iter().enumerate() {
        bonds.extend(part.bonds.iter().map(|bond| Bond {
            a: number[p][bond.a],
            b: number[p][bond.b],
            level: bond.level + 1,
            ..*bond
        }));
    }
    let mut part_of = vec![0];
    let mut old: Vec<Vec<Option<Piece>>> = parts
        .into_iter()
        .map(|part| part.pieces.into_iter().map(Some).collect())
        .collect();
    for (_, p, i) in order {
        let Some(piece) = old[p][i].take() else {
            continue;
        };
        part_of.push(p);
        pieces.push(Piece {
            parent: Some(piece.parent.map_or(0, |parent| number[p][parent])),
            children: piece.children.iter().map(|&c| number[p][c]).collect(),
            level: piece.level + 1,
            ..piece
        });
    }
    bonds.extend(joints(&pieces, &part_of, near));
    Fractured {
        pieces,
        bonds,
        repair,
    }
}

struct Around {
    piece: usize,
    low: DVec3,
    high: DVec3,
}

/// Joints between the smallest pieces of different parts that are `near` each other.
fn joints(pieces: &[Piece], part_of: &[usize], near: f64) -> Vec<Bond> {
    let mut boxes: Vec<Around> = pieces
        .iter()
        .enumerate()
        .filter(|(_, piece)| piece.children.is_empty())
        .filter_map(|(at, piece)| {
            let mut points = piece.hulls.iter().flatten().map(|&p| wide(p));
            let first = points.next()?;
            let (low, high) = points.fold((first, first), |(l, h), p| (l.min(p), h.max(p)));
            Some(Around {
                piece: at,
                low,
                high,
            })
        })
        .collect();
    boxes.sort_by(|a, b| a.low.x.total_cmp(&b.low.x).then(a.piece.cmp(&b.piece)));

    let mut hulls: Vec<&[Vec3]> = Vec::new();
    let mut first_hull = vec![0; pieces.len()];
    for (at, piece) in pieces.iter().enumerate() {
        first_hull[at] = hulls.len();
        if piece.children.is_empty() {
            hulls.extend(piece.hulls.iter().map(Vec::as_slice));
        }
    }
    // The candidates, and for each pair of their hulls which one it belongs to.
    let mut found: Vec<Bond> = Vec::new();
    let mut pairs = Vec::new();
    let mut whose = Vec::new();
    for (n, one) in boxes.iter().enumerate() {
        for two in &boxes[n + 1..] {
            if two.low.x > one.high.x + near {
                break;
            }
            if part_of[one.piece] == part_of[two.piece] {
                continue;
            }
            // What both boxes have in common, with room for the gap.
            let low = one.low.max(two.low) - DVec3::new(near, near, near) * 0.5;
            let high = one.high.min(two.high) + DVec3::new(near, near, near) * 0.5;
            let common = (high - low).to_array();
            if common.iter().any(|&v| v < 0.0) {
                continue;
            }
            let (a, b) = if one.piece < two.piece {
                (one, two)
            } else {
                (two, one)
            };
            for i in 0..pieces[a.piece].hulls.len() {
                for j in 0..pieces[b.piece].hulls.len() {
                    pairs.push((first_hull[a.piece] + i, first_hull[b.piece] + j));
                    whose.push(found.len());
                }
            }
            // The thinnest side is the way across.
            let across = (0..3).min_by(|&i, &j| common[i].total_cmp(&common[j]));
            let across = across.unwrap_or(1);
            let mut normal = [DVec3::X, DVec3::Y, DVec3::Z][across];
            if (b.low + b.high - a.low - a.high).dot(normal) < 0.0 {
                normal = -normal;
            }
            let face = |s: [f64; 3]| s[(across + 1) % 3] * s[(across + 2) % 3];
            let area = [a, b]
                .map(|side| face((side.high - side.low).to_array()))
                .into_iter()
                .fold(face(common), f64::min);
            found.push(Bond {
                a: a.piece,
                b: b.piece,
                area: area.max(near * near),
                centre: (low + high) * 0.5,
                normal,
                level: 1,
            });
        }
    }
    let mut close = vec![false; found.len()];
    for (gap, &pair) in hull_gaps(&hulls, &pairs).into_iter().zip(&whose) {
        close[pair] |= f64::from(gap) <= near;
    }
    let mut out: Vec<Bond> = found
        .into_iter()
        .zip(close)
        .filter_map(|(bond, close)| close.then_some(bond))
        .collect();
    out.sort_by_key(|bond| (bond.a, bond.b));
    out
}
