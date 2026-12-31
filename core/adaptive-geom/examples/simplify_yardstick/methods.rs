//! Everything that makes a simpler version of a model, each called as a game would call it.
use crate::models::{Shape, V3, Vertex};
use crate::theirs::Theirs;
use adaptive_geom::simpler::{TINT, TURN, Until, Whole};
use adaptive_geom::tree::Tree;
use adaptive_geom::{Bound, Pieces, Surface};
use meshopt::{
    SimplifyOptions, VertexDataAdapter, simplify_with_attributes_and_locks, simplify_with_update,
    typed_to_bytes,
};
use std::collections::HashMap;

/// A simpler model.
pub struct Version {
    pub indices: Vec<u32>,
    /// Its vertices, if they are not those of the model.
    pub vertices: Option<Vec<Vertex>>,
    /// How far it says it is from the model, as part of the radius.
    pub says: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `Surface::coarser` for each material by itself, as the renderer asks for it up to 30,000 triangles.
    Versions,
    /// `Surface::pieces` for each material, as the renderer asks for it above that.
    Pieces,
    /// meshoptimizer asked for a number of triangles of the whole model, as its own tools do.
    Whole,
    /// The same, and it may move the vertices that are left.
    Moved,
    /// Ours, asked for a number of triangles of the whole model. The vertices stay.
    Ours,
    /// Ours, and the vertices that are left may move.
    OursMoved,
    /// `Surface::tree` for each material, our own pieces. The vertices stay, or may move.
    OursPieces,
    OursPiecesMoved,
}

impl Method {
    pub const ALL: [Self; 8] = [
        Self::Versions,
        Self::Pieces,
        Self::Whole,
        Self::Moved,
        Self::Ours,
        Self::OursMoved,
        Self::OursPieces,
        Self::OursPiecesMoved,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Versions => "meshopt, versions",
            Self::Pieces => "meshopt, pieces",
            Self::Whole => "meshopt, whole",
            Self::Moved => "meshopt, moved",
            Self::Ours => "ours, whole",
            Self::OursMoved => "ours, moved",
            Self::OursPieces => "ours, pieces",
            Self::OursPiecesMoved => "ours, pieces moved",
        }
    }

    /// The renderer cuts only large models that do not bend, and makes no list of versions of the largest that is not
    /// from the one before.
    pub fn suits(self, shape: &Shape) -> bool {
        let triangles = shape.indices.len() / 3;
        match self {
            Self::Versions => triangles <= 200_000,
            Self::Pieces | Self::OursPieces | Self::OursPiecesMoved => {
                triangles >= 30_000 && shape.pose.is_empty()
            }
            Self::Whole | Self::Moved | Self::Ours | Self::OursMoved => true,
        }
    }
}

/// One material of a model, with vertices of its own.
pub struct Part {
    first: u32,
    indices: Vec<u32>,
    positions: Vec<V3>,
    normals: Vec<V3>,
    uvs: Vec<[f32; 2]>,
    /// None if all are the same.
    colors: Vec<[f32; 4]>,
    more: Vec<f32>,
    held: Vec<bool>,
    /// Half of the longest side of the box around it.
    reach: f32,
}

impl Part {
    fn surface<'a>(&'a self, indices: &'a [u32]) -> Surface<'a> {
        Surface {
            indices,
            positions: &self.positions,
            normals: &self.normals,
            uvs: &self.uvs,
            colors: &self.colors,
            more: &self.more,
            held: &self.held,
        }
    }
}

/// What the renderer gives for the joints of a vertex, see `moves` in `gpu::scene::levels`.
pub fn moves(v: &Vertex) -> [f32; 4] {
    std::array::from_fn(|k| {
        let all = v.joints.iter().zip(v.weights);
        all.map(|(joint, weight)| {
            let mixed = ((usize::from(*joint) * 7 + k + 1) as u32).wrapping_mul(0x9e37_79b9);
            let even = (mixed ^ mixed >> 15).count_ones().is_multiple_of(2);
            if even { weight } else { -weight }
        })
        .sum::<f32>()
            * 0.1
    })
}

fn parts(shape: &Shape) -> Vec<Part> {
    let bits = |v: &Vertex| v.at.map(|c| (c + 0.0).to_bits());
    let mut seen: HashMap<[u32; 3], (u32, bool)> = HashMap::with_capacity(shape.vertices.len());
    for v in &shape.vertices {
        let known = seen.entry(bits(v)).or_insert((v.part, false));
        known.1 |= known.0 != v.part;
    }
    let count = shape.looks.len() as u32;
    let mut out = Vec::new();
    for part in 0..count {
        let first = shape.vertices.partition_point(|v| v.part < part);
        // Those that damage added come last, whatever their part is.
        let of: Vec<&Vertex> = if count == 1 {
            shape.vertices.iter().collect()
        } else {
            shape.vertices[first..]
                .iter()
                .take_while(|v| v.part == part)
                .collect()
        };
        let own = shape.indices.as_chunks::<3>().0.iter();
        let own = own.filter(|t| shape.vertices[t[0] as usize].part == part);
        let side = |k: usize| {
            let along = of.iter().map(|v| v.at[k]);
            let (lo, hi) = along.fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
            hi - lo
        };
        let bends = !shape.pose.is_empty();
        out.push(Part {
            first: first as u32,
            indices: own.flatten().map(|i| i - first as u32).collect(),
            positions: of.iter().map(|v| v.at).collect(),
            normals: of.iter().map(|v| v.normal).collect(),
            uvs: of.iter().map(|v| v.uv).collect(),
            colors: if of.iter().all(|v| v.color == of[0].color) {
                Vec::new()
            } else {
                let color = |v: &&Vertex| [v.color[0], v.color[1], v.color[2], 1.0];
                of.iter().map(color).collect()
            },
            more: if bends {
                of.iter().flat_map(|v| moves(v)).collect()
            } else {
                Vec::new()
            },
            held: if count > 1 {
                of.iter().map(|v| seen[&bits(v)].1).collect()
            } else {
                Vec::new()
            },
            reach: 0.5 * (0..3).map(side).fold(0.0, f32::max),
        });
    }
    out
}

/// What is ready to give a version with any number of triangles.
pub enum Maker<'a> {
    Versions(Vec<Part>),
    Pieces(Vec<Part>, Vec<Pieces>),
    Trees(Vec<Part>, Vec<Pieces>, Vec<Vertex>),
    Whole(&'a Shape, bool),
    Ours(&'a Shape, bool),
}

impl<'a> Maker<'a> {
    pub fn new(method: Method, shape: &'a Shape) -> Self {
        match method {
            Method::Versions => Self::Versions(parts(shape)),
            Method::Pieces => {
                let parts = parts(shape);
                let made = parts.iter().map(|p| p.surface(&p.indices).pieces());
                let made = made.collect();
                Self::Pieces(parts, made)
            }
            Method::OursPieces | Method::OursPiecesMoved => {
                let parts = parts(shape);
                let moving = method == Method::OursPiecesMoved;
                let made = parts.iter().map(|p| p.surface(&p.indices).tree(moving));
                let made: Vec<Tree> = made.map(|t| t.expect("a model that fits")).collect();
                // All new vertices follow those of the model.
                let mut vertices = shape.vertices.clone();
                let mut pieces = Vec::new();
                for (part, mut tree) in parts.iter().zip(made) {
                    let (own, first) = (part.positions.len() as u32, vertices.len() as u32);
                    for i in &mut tree.pieces.indices {
                        if *i >= own {
                            *i = *i - own + first - part.first;
                        }
                    }
                    let new = &tree.new;
                    for (i, was) in new.was.iter().enumerate() {
                        let was = &shape.vertices[(part.first + was) as usize];
                        let color = new.colors.get(i);
                        vertices.push(Vertex {
                            at: new.positions[i],
                            normal: new.normals[i],
                            uv: new.uvs[i],
                            color: color.map_or(was.color, |[r, g, b, _]| [*r, *g, *b]),
                            ..*was
                        });
                    }
                    pieces.push(tree.pieces);
                }
                Self::Trees(parts, pieces, vertices)
            }
            Method::Whole => Self::Whole(shape, false),
            Method::Moved => Self::Whole(shape, true),
            Method::Ours => Self::Ours(shape, false),
            Method::OursMoved => Self::Ours(shape, true),
        }
    }

    /// The vertices that its versions have.
    pub fn vertices(&self, shape: &Shape) -> Vec<Vertex> {
        match self {
            Self::Trees(_, _, vertices) => vertices.clone(),
            _ => shape.vertices.clone(),
        }
    }

    /// The pieces that the renderer shows when nothing may stray further than this.
    pub fn within(&self, error: f32) -> Vec<u32> {
        let (parts, made, error) = match self {
            Self::Pieces(parts, made) => (parts, made, error),
            Self::Trees(parts, made, _) => (parts, made, said(error, PIECES)),
            _ => return Vec::new(),
        };
        let all = parts.iter().zip(made);
        all.flat_map(|(part, made)| {
            let own = standing(made, error).into_iter();
            own.map(|i| i + part.first)
        })
        .collect()
    }

    /// The best that has no more triangles than that. Those that are asked how far they may stray give up where the
    /// renderer does, and then have more.
    pub fn version(&self, triangles: usize) -> Version {
        let of = |error: f32| -> Vec<u32> {
            match self {
                Self::Versions(parts) => with(parts, error, |i, error| {
                    parts[i].surface(&parts[i].indices).coarser(error)
                }),
                Self::Pieces(parts, made) => {
                    with(parts, error, |i, error| standing(&made[i], error))
                }
                // These keep enough of the surface by themselves.
                Self::Trees(parts, made, _) => (parts.iter().zip(made))
                    .flat_map(|(part, made)| {
                        let own = standing(made, error).into_iter();
                        own.map(|i| i + part.first)
                    })
                    .collect(),
                Self::Whole(..) | Self::Ours(..) => Vec::new(),
            }
        };
        if let Self::Ours(shape, moving) = self {
            return ours(shape, *moving, triangles);
        }
        if let Self::Whole(shape, moved) = self {
            return whole(shape, *moved, triangles);
        }
        // How far it may stray is what these are asked for, so the number of triangles has to be found.
        // Versions end at a stated distance, and pieces are chosen for any.
        let most = if let Self::Versions(_) = self {
            0.128
        } else {
            1.0
        };
        let (mut low, mut high) = (1e-6_f32, most);
        let mut best = (of(high), high);
        for _ in 0..16 {
            let middle = (low * high).sqrt();
            let made = of(middle);
            if made.len() <= triangles * 3 {
                (best, high) = ((made, middle), middle);
            } else {
                low = middle;
            }
        }
        let vertices = match self {
            Self::Trees(_, _, vertices) => Some(vertices.clone()),
            _ => None,
        };
        Version {
            indices: best.0,
            vertices,
            says: best.1,
        }
    }
}

/// All parts of a model. As in the renderer, none may lose more than three tenths of its surface unless all of it is
/// smaller than what may stray.
fn with(parts: &[Part], error: f32, of: impl Fn(usize, f32) -> Vec<u32>) -> Vec<u32> {
    let mut out = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let mut own = error;
        let mut made = of(i, own);
        while own > 1e-6 && part.reach >= own && part.surface(&part.indices).left(&made) < 0.7 {
            own *= 0.6;
            made = of(i, own);
        }
        out.extend(made.iter().map(|i| i + part.first));
    }
    out
}

fn standing(pieces: &Pieces, error: f32) -> Vec<u32> {
    let own = pieces
        .all
        .iter()
        .filter(|p| p.stands(|b: &Bound| b.error <= error));
    let range = |first: u32, count: u32| first as usize..(first + count) as usize;
    own.flat_map(|p| &pieces.indices[range(p.first, p.count)])
        .copied()
        .collect()
}

/// With the weights that meshoptimizer's own programs have for normals, and pictures and joints as the renderer weighs
/// them.
fn whole(shape: &Shape, moved: bool, triangles: usize) -> Version {
    let bends = !shape.pose.is_empty();
    let width = if bends { 9 } else { 5 };
    let extent = 2.0;
    let length = lengths(shape);
    let mut attributes: Vec<f32> = Vec::with_capacity(shape.vertices.len() * width);
    for v in &shape.vertices {
        attributes.extend(v.normal);
        attributes.extend(v.uv.map(|c| c * length[v.part as usize] / extent));
        if bends {
            attributes.extend(moves(v).map(|m| m / extent));
        }
    }
    let mut weights = vec![0.5; 3];
    weights.resize(width, 1.0);
    let options =
        SimplifyOptions::ErrorAbsolute | SimplifyOptions::Permissive | SimplifyOptions::Prune;
    let mut positions: Vec<V3> = shape.vertices.iter().map(|v| v.at).collect();
    let mut says = 0.0;
    if !moved {
        let indices = simplify_with_attributes_and_locks(
            &shape.indices,
            &VertexDataAdapter::new(typed_to_bytes(&positions), 12, 0)
                .expect("one after the other"),
            &attributes,
            &weights,
            width * 4,
            &vec![false; positions.len()],
            triangles * 3,
            f32::MAX,
            options,
            Some(&mut says),
        );
        return Version {
            indices,
            vertices: None,
            says,
        };
    }
    let mut indices = shape.indices.clone();
    let count = simplify_with_update(
        &mut indices,
        &mut positions,
        &mut attributes,
        &weights,
        width * 4,
        None,
        triangles * 3,
        f32::MAX,
        options,
        Some(&mut says),
    );
    indices.truncate(count);
    let vertices = (shape
        .vertices
        .iter()
        .zip(&positions)
        .zip(attributes.chunks(width)))
    .map(|((v, at), more)| {
        let long = length[v.part as usize] / extent;
        Vertex {
            at: *at,
            normal: crate::models::unit([more[0], more[1], more[2]]),
            uv: if long > 0.0 {
                [more[3] / long, more[4] / long]
            } else {
                v.uv
            },
            ..*v
        }
    })
    .collect();
    Version {
        indices,
        vertices: Some(vertices),
        says,
    }
}

/// How long one unit of the pictures is on each material.
pub fn lengths(shape: &Shape) -> Vec<f32> {
    use crate::models::{cross, dot, sub};
    let mut areas = vec![(0.0_f64, 0.0_f64); shape.looks.len()];
    for t in shape.indices.as_chunks::<3>().0 {
        let [a, b, c] = t.map(|i| &shape.vertices[i as usize]);
        let across = cross(sub(b.at, a.at), sub(c.at, a.at));
        let painted =
            (b.uv[0] - a.uv[0]) * (c.uv[1] - a.uv[1]) - (b.uv[1] - a.uv[1]) * (c.uv[0] - a.uv[0]);
        let to = &mut areas[a.part as usize];
        to.0 += f64::from(dot(across, across).sqrt());
        to.1 += f64::from(painted.abs());
    }
    let length = |(area, painted): &(f64, f64)| {
        if *painted > 0.0 {
            (area / painted).sqrt() as f32
        } else {
            0.0
        }
    };
    areas.iter().map(length).collect()
}

/// The renderer keeps versions with no fewer triangles than this, and at most so many percent of the one before.
const FEW: usize = 48;
const WORTH: usize = 70;
/// How far the versions that the renderer makes may stray.
const STRAYS: [f32; 9] = [
    0.0005, 0.001, 0.002, 0.004, 0.008, 0.016, 0.032, 0.064, 0.128,
];

/// What the renderer takes ours for, times what they say, as in `gpu::scene::levels`.
const SHOWS: f32 = 2.2;
const PIECES: f32 = 1.1;
const SMALL: f32 = 14.0;

/// What ours may say so that the renderer takes it for this. The radius is one.
fn said(taken: f32, times: f32) -> f32 {
    ((1.0 + 4.0 * SMALL * taken / times).sqrt() - 1.0) / (2.0 * SMALL)
}

/// The versions that the renderer keeps, with how far it takes them to stray, and the vertices of all of them.
pub fn stages(shape: &Shape, ours: bool) -> (Vec<Vertex>, Vec<(f32, Vec<u32>)>) {
    let mut vertices = shape.vertices.clone();
    let made: Vec<Vec<u32>> = if ours {
        let until = STRAYS.map(|error| Until {
            triangles: 0,
            error: said(error, SHOWS),
        });
        let own = shape.vertices.len() as u32;
        let made = ours_all(shape, shape.pose.is_empty(), &until).into_iter();
        made.map(|made| {
            // Those of each version follow those of the one before.
            let more = vertices.len() as u32 - own;
            vertices.extend(made.vertices.iter().flat_map(|all| &all[own as usize..]));
            let number = |i: u32| if i < own { i } else { i + more };
            made.indices.into_iter().map(number).collect()
        })
        .collect()
    } else {
        let parts = parts(shape);
        let of = |error| {
            with(&parts, error, |i, error| {
                parts[i].surface(&parts[i].indices).coarser(error)
            })
        };
        threads::each(STRAYS.len(), |i| of(STRAYS[i]))
    };
    let mut kept: Vec<(f32, Vec<u32>)> = Vec::new();
    for (error, own) in STRAYS.into_iter().zip(made) {
        let least = kept
            .last()
            .map_or(shape.indices.len(), |(_, own)| own.len());
        if own.len() < 3 * FEW {
            break;
        }
        if own.len() * 100 <= least * WORTH {
            kept.push((error, own));
        }
    }
    (vertices, kept)
}

/// The nine versions that the renderer makes, each from the model itself. How many indices they have in all.
pub fn nine(parts: &[Part]) -> usize {
    let of = |error: f32| {
        let own = parts
            .iter()
            .map(|p| p.surface(&p.indices).coarser(error).len());
        own.sum::<usize>()
    };
    STRAYS.map(of).iter().sum()
}

/// Ours, with a number of triangles.
fn ours(shape: &Shape, moving: bool, triangles: usize) -> Version {
    let error = f32::MAX;
    let made = ours_all(shape, moving, &[Until { triangles, error }]);
    made.into_iter().next().expect("one version")
}

/// The nine versions that the renderer makes, but in one go. How many indices they have in all.
pub fn ours_nine(shape: &Shape, moving: bool) -> usize {
    let until = STRAYS.map(|error| Until {
        triangles: 0,
        error,
    });
    let made = ours_all(shape, moving, &until);
    made.iter().map(|v| v.indices.len()).sum()
}

/// Ours, with all that the vertices have.
fn ours_all(shape: &Shape, moving: bool, until: &[Until]) -> Vec<Version> {
    let bends = !shape.pose.is_empty();
    let length = lengths(shape);
    let positions: Vec<V3> = shape.vertices.iter().map(|v| v.at).collect();
    let lit = |v: &Vertex| {
        let [x, y, z] = v.normal.map(|c| c * TURN);
        let [r, g, b] = v.color.map(|c| c * TINT);
        [x, y, z, r, g, b]
    };
    let far = if bends { 6 } else { 2 };
    let slid = |v: &Vertex| {
        let [a, b] = v.uv.map(|c| c * length[v.part as usize]);
        let [c, d, e, f] = moves(v);
        [a, b, c, d, e, f].into_iter().take(far)
    };
    let made = Whole {
        indices: &shape.indices,
        positions: &positions,
        lit: &shape.vertices.iter().flat_map(lit).collect::<Vec<_>>(),
        light: 6,
        slid: &shape.vertices.iter().flat_map(slid).collect::<Vec<_>>(),
        far,
        parts: &shape.vertices.iter().map(|v| v.part).collect::<Vec<_>>(),
        held: &[],
        moving,
    }
    .simpler(until)
    .expect("a model that fits");
    let made = made.into_iter().map(|made| {
        if !moving {
            return Version {
                indices: made.indices,
                vertices: None,
                says: made.strays,
            };
        }
        let mut all = shape.vertices.clone();
        let new = &made.moved;
        let more = new.lit.chunks(6).zip(new.slid.chunks(far));
        for ((was, at), (lit, slid)) in new.was.iter().zip(&new.positions).zip(more) {
            let from = shape.vertices[*was as usize];
            let long = length[from.part as usize];
            all.push(Vertex {
                at: *at,
                normal: crate::models::unit([lit[0], lit[1], lit[2]]),
                uv: if long > 0.0 {
                    [slid[0] / long, slid[1] / long]
                } else {
                    from.uv
                },
                color: [lit[3], lit[4], lit[5]].map(|c| c / TINT),
                ..from
            });
        }
        Version {
            indices: made.indices,
            vertices: Some(all),
            says: made.strays,
        }
    });
    made.collect()
}
