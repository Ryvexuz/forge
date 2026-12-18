//! Binary glTF 2.0 (`.glb`) import into a validated world-space [`MeshSurface`].
//!
//! Decoding is delegated to [`scene::gltf::import_glb`]. Every selected primitive
//! instance is baked through its node's `world_matrix`: positions by the full
//! affine transform, normals by the inverse-transpose of the linear part and
//! supplied tangents by the linear part. Nodes with a negative determinant
//! (reflections) have their triangle winding reversed, as glTF 2.0 requires, so
//! winding, normals and tangent handedness stay consistent. Missing normals are
//! derived from area-weighted faces. Missing tangents are derived from UV
//! gradients (Lengyel) and orthonormalized against the normal, with the
//! handedness stored in `bitangent_sign`.
//!
//! Each triangle gets a deterministic 1-based `island_id` for its UV-connected
//! component (triangles joined by an edge whose endpoints share both world
//! position and UV) and a 1-based `material_id` (`glTF material index + 1`;
//! primitives without a material use `materials.len() + 1`).
//!
//! Scope: TRIANGLES primitives only (the decoder drops other modes, so
//! `primitive` indices count only triangle primitives), `TEXCOORD_0` is
//! required, skins and morph targets are ignored (bind pose), and every node in
//! the file is considered regardless of `scenes`.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::Path;

use scene::gltf::{GlbDocument, GlbPrimitive, GltfError, import_glb};

use crate::mesh_paint::{MeshSurface, MeshTriangle, MeshVertex, PaintError, Vec2, Vec3};

/// Opt-in ceilings and an optional node/mesh/primitive selector.
///
/// A `None` selector field matches everything. Ceilings apply to the selected
/// primitive instances before any per-vertex work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GltfImportOptions {
    pub max_file_bytes: u64,
    pub max_vertices: usize,
    pub max_triangles: usize,
    pub node: Option<usize>,
    pub mesh: Option<usize>,
    pub primitive: Option<usize>,
}

impl Default for GltfImportOptions {
    fn default() -> Self {
        Self {
            max_file_bytes: 256 * 1024 * 1024,
            max_vertices: 4_000_000,
            max_triangles: 4_000_000,
            node: None,
            mesh: None,
            primitive: None,
        }
    }
}

/// Where one imported primitive instance came from and where it landed.
#[derive(Debug, Clone, PartialEq)]
pub struct GltfPrimitiveInfo {
    pub node: usize,
    pub node_name: Option<String>,
    pub mesh: usize,
    pub mesh_name: Option<String>,
    pub primitive: usize,
    /// glTF material index, `None` for the default material.
    pub material: Option<usize>,
    pub material_name: Option<String>,
    pub material_id: u32,
    pub first_vertex: usize,
    pub vertex_count: usize,
    pub first_triangle: usize,
    pub triangle_count: usize,
    /// The node's world transform has a negative determinant.
    pub mirrored: bool,
    /// `TANGENT` was absent and tangents were derived from UV gradients.
    pub derived_tangents: bool,
    /// `NORMAL` was absent and normals were derived from faces.
    pub derived_normals: bool,
    /// Vertices whose UV gradients were degenerate and received an arbitrary
    /// tangent perpendicular to the normal.
    pub fallback_tangent_vertices: usize,
}

/// A validated world-space surface plus provenance per primitive instance.
#[derive(Debug, Clone, PartialEq)]
pub struct GltfSurfaceImport {
    pub surface: MeshSurface,
    pub primitives: Vec<GltfPrimitiveInfo>,
    pub island_count: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GltfImportError {
    Io(String),
    Symlink,
    NotAFile,
    FileTooLarge {
        bytes: u64,
        max: u64,
    },
    BadMagic,
    Gltf(GltfError),
    NoMatchingPrimitive,
    TooManyVertices {
        count: usize,
        max: usize,
    },
    TooManyTriangles {
        count: usize,
        max: usize,
    },
    MissingTexcoord {
        node: usize,
        mesh: usize,
        primitive: usize,
    },
    AttributeCountMismatch {
        node: usize,
        mesh: usize,
        primitive: usize,
    },
    IndexCountNotTriangles {
        node: usize,
        mesh: usize,
        primitive: usize,
    },
    DegenerateTransform {
        node: usize,
    },
    NonFinite {
        node: usize,
        mesh: usize,
        primitive: usize,
    },
    DegenerateNormal {
        node: usize,
        mesh: usize,
        primitive: usize,
    },
    DegenerateTangent {
        node: usize,
        mesh: usize,
        primitive: usize,
    },
    Surface(PaintError),
}

impl fmt::Display for GltfImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "glTF import I/O error: {e}"),
            Self::Symlink => write!(f, "glTF input path is a symbolic link"),
            Self::NotAFile => write!(f, "glTF input path is not a regular file"),
            Self::FileTooLarge { bytes, max } => {
                write!(
                    f,
                    "glTF input is {bytes} bytes, above the {max}-byte ceiling"
                )
            }
            Self::BadMagic => write!(f, "input is not a binary glTF (.glb) container"),
            Self::Gltf(e) => write!(f, "glTF decode failed: {e}"),
            Self::NoMatchingPrimitive => {
                write!(f, "no instanced triangle primitive matches the selector")
            }
            Self::TooManyVertices { count, max } => {
                write!(
                    f,
                    "selection has {count} vertices, above the {max}-vertex ceiling"
                )
            }
            Self::TooManyTriangles { count, max } => {
                write!(
                    f,
                    "selection has {count} triangles, above the {max}-triangle ceiling"
                )
            }
            Self::MissingTexcoord {
                node,
                mesh,
                primitive,
            } => {
                write!(
                    f,
                    "node {node} mesh {mesh} primitive {primitive} has no TEXCOORD_0"
                )
            }
            Self::AttributeCountMismatch {
                node,
                mesh,
                primitive,
            } => write!(
                f,
                "node {node} mesh {mesh} primitive {primitive} has attribute counts that differ from POSITION"
            ),
            Self::IndexCountNotTriangles {
                node,
                mesh,
                primitive,
            } => write!(
                f,
                "node {node} mesh {mesh} primitive {primitive} index count is not a multiple of 3"
            ),
            Self::DegenerateTransform { node } => {
                write!(
                    f,
                    "node {node} world transform is singular, non-finite or not affine"
                )
            }
            Self::NonFinite {
                node,
                mesh,
                primitive,
            } => write!(
                f,
                "node {node} mesh {mesh} primitive {primitive} has non-finite world attributes"
            ),
            Self::DegenerateNormal {
                node,
                mesh,
                primitive,
            } => {
                write!(
                    f,
                    "node {node} mesh {mesh} primitive {primitive} has a zero-length normal"
                )
            }
            Self::DegenerateTangent {
                node,
                mesh,
                primitive,
            } => write!(
                f,
                "node {node} mesh {mesh} primitive {primitive} has a zero or normal-collinear tangent"
            ),
            Self::Surface(e) => write!(f, "imported surface failed validation: {e}"),
        }
    }
}

impl std::error::Error for GltfImportError {}

impl From<GltfError> for GltfImportError {
    fn from(e: GltfError) -> Self {
        Self::Gltf(e)
    }
}

/// Reads a `.glb` file, refusing symbolic links, non-regular files and files
/// above `opts.max_file_bytes`, then imports it like [`load_glb_surface_from_bytes`].
pub fn load_glb_surface_from_path(
    path: &Path,
    opts: &GltfImportOptions,
) -> Result<GltfSurfaceImport, GltfImportError> {
    let io = |e: std::io::Error| GltfImportError::Io(e.to_string());
    let link_meta = fs::symlink_metadata(path).map_err(io)?;
    if link_meta.file_type().is_symlink() {
        return Err(GltfImportError::Symlink);
    }
    if !link_meta.is_file() {
        return Err(GltfImportError::NotAFile);
    }
    if link_meta.len() > opts.max_file_bytes {
        return Err(GltfImportError::FileTooLarge {
            bytes: link_meta.len(),
            max: opts.max_file_bytes,
        });
    }
    let file = fs::File::open(path).map_err(io)?;
    let opened = file.metadata().map_err(io)?;
    if !opened.is_file() {
        return Err(GltfImportError::NotAFile);
    }
    // The path could be swapped for a link between the check and the open.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != link_meta.dev() || opened.ino() != link_meta.ino() {
            return Err(GltfImportError::Symlink);
        }
    }
    let mut bytes = Vec::new();
    file.take(opts.max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(io)?;
    load_glb_surface_from_bytes(&bytes, opts)
}

/// Decodes an in-memory `.glb` and bakes the selected primitive instances into
/// one validated world-space [`MeshSurface`].
pub fn load_glb_surface_from_bytes(
    bytes: &[u8],
    opts: &GltfImportOptions,
) -> Result<GltfSurfaceImport, GltfImportError> {
    let len = bytes.len() as u64;
    if len > opts.max_file_bytes {
        return Err(GltfImportError::FileTooLarge {
            bytes: len,
            max: opts.max_file_bytes,
        });
    }
    if bytes.len() < 4 || &bytes[..4] != b"glTF" {
        return Err(GltfImportError::BadMagic);
    }
    let doc = import_glb(bytes)?;
    import_document(&doc, opts)
}

struct Selected<'a> {
    node: usize,
    mesh: usize,
    primitive: usize,
    prim: &'a GlbPrimitive,
}

fn import_document(
    doc: &GlbDocument,
    opts: &GltfImportOptions,
) -> Result<GltfSurfaceImport, GltfImportError> {
    let mut selected = Vec::new();
    for (ni, node) in doc.nodes.iter().enumerate() {
        let Some(mi) = node.mesh else { continue };
        if opts.node.is_some_and(|n| n != ni) || opts.mesh.is_some_and(|m| m != mi) {
            continue;
        }
        for (pi, prim) in doc.meshes[mi].primitives.iter().enumerate() {
            if opts.primitive.is_some_and(|p| p != pi) {
                continue;
            }
            selected.push(Selected {
                node: ni,
                mesh: mi,
                primitive: pi,
                prim,
            });
        }
    }
    if selected.is_empty() {
        return Err(GltfImportError::NoMatchingPrimitive);
    }

    let mut vertex_total = 0_usize;
    let mut triangle_total = 0_usize;
    for s in &selected {
        vertex_total = vertex_total.saturating_add(s.prim.positions.len());
        triangle_total = triangle_total.saturating_add(s.prim.indices.len() / 3);
    }
    if vertex_total > opts.max_vertices {
        return Err(GltfImportError::TooManyVertices {
            count: vertex_total,
            max: opts.max_vertices,
        });
    }
    if triangle_total > opts.max_triangles {
        return Err(GltfImportError::TooManyTriangles {
            count: triangle_total,
            max: opts.max_triangles,
        });
    }

    let mut surface = MeshSurface {
        vertices: Vec::with_capacity(vertex_total),
        triangles: Vec::with_capacity(triangle_total),
    };
    let mut infos = Vec::with_capacity(selected.len());
    let default_material_id = u32::try_from(doc.materials.len() + 1)
        .map_err(|_| GltfImportError::Surface(PaintError::InvalidMesh("too many materials")))?;
    for s in &selected {
        infos.push(append_primitive(doc, s, default_material_id, &mut surface)?);
    }

    let island_count = assign_islands(&mut surface);
    surface.validate().map_err(GltfImportError::Surface)?;
    Ok(GltfSurfaceImport {
        surface,
        primitives: infos,
        island_count,
    })
}

struct Affine {
    linear: [[f64; 3]; 3],
    translation: [f64; 3],
    /// Inverse-transpose of `linear`, for normals.
    normal: [[f64; 3]; 3],
    det: f64,
}

impl Affine {
    fn from_world(m: &[[f64; 4]; 4]) -> Option<Self> {
        if m.iter().flatten().any(|v| !v.is_finite()) || m[3] != [0.0, 0.0, 0.0, 1.0] {
            return None;
        }
        let a = [
            [m[0][0], m[0][1], m[0][2]],
            [m[1][0], m[1][1], m[1][2]],
            [m[2][0], m[2][1], m[2][2]],
        ];
        // Cofactor matrix C satisfies C = det * inverse-transpose.
        let c = [
            [
                a[1][1] * a[2][2] - a[1][2] * a[2][1],
                a[1][2] * a[2][0] - a[1][0] * a[2][2],
                a[1][0] * a[2][1] - a[1][1] * a[2][0],
            ],
            [
                a[0][2] * a[2][1] - a[0][1] * a[2][2],
                a[0][0] * a[2][2] - a[0][2] * a[2][0],
                a[0][1] * a[2][0] - a[0][0] * a[2][1],
            ],
            [
                a[0][1] * a[1][2] - a[0][2] * a[1][1],
                a[0][2] * a[1][0] - a[0][0] * a[1][2],
                a[0][0] * a[1][1] - a[0][1] * a[1][0],
            ],
        ];
        let det = a[0][0] * c[0][0] + a[0][1] * c[0][1] + a[0][2] * c[0][2];
        let scale = a.iter().flatten().fold(0.0_f64, |acc, v| acc.max(v.abs()));
        if !det.is_finite() || scale == 0.0 || det.abs() <= 1e-12 * scale * scale * scale {
            return None;
        }
        let normal = c.map(|row| row.map(|v| v / det));
        Some(Self {
            linear: a,
            translation: [m[0][3], m[1][3], m[2][3]],
            normal,
            det,
        })
    }

    fn point(&self, p: [f32; 3]) -> Vec3 {
        mul3(&self.linear, p)
            + Vec3::new(
                self.translation[0],
                self.translation[1],
                self.translation[2],
            )
    }
}

fn mul3(m: &[[f64; 3]; 3], v: [f32; 3]) -> Vec3 {
    let [x, y, z] = v.map(f64::from);
    mul3d(m, Vec3::new(x, y, z))
}

fn transpose(m: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    std::array::from_fn(|r| std::array::from_fn(|c| m[c][r]))
}

fn mul3d(m: &[[f64; 3]; 3], v: Vec3) -> Vec3 {
    let (x, y, z) = (v.x, v.y, v.z);
    Vec3::new(
        m[0][0] * x + m[0][1] * y + m[0][2] * z,
        m[1][0] * x + m[1][1] * y + m[1][2] * z,
        m[2][0] * x + m[2][1] * y + m[2][2] * z,
    )
}

fn append_primitive(
    doc: &GlbDocument,
    s: &Selected<'_>,
    default_material_id: u32,
    surface: &mut MeshSurface,
) -> Result<GltfPrimitiveInfo, GltfImportError> {
    let (node, mesh, primitive) = (s.node, s.mesh, s.primitive);
    let p = s.prim;
    let n = p.positions.len();
    if p.texcoords.is_empty() {
        return Err(GltfImportError::MissingTexcoord {
            node,
            mesh,
            primitive,
        });
    }
    if p.texcoords.len() != n
        || (!p.normals.is_empty() && p.normals.len() != n)
        || (!p.tangents.is_empty() && p.tangents.len() != n)
    {
        return Err(GltfImportError::AttributeCountMismatch {
            node,
            mesh,
            primitive,
        });
    }
    if p.indices.is_empty() || !p.indices.len().is_multiple_of(3) {
        return Err(GltfImportError::IndexCountNotTriangles {
            node,
            mesh,
            primitive,
        });
    }
    let xf = Affine::from_world(&doc.nodes[node].world_matrix)
        .ok_or(GltfImportError::DegenerateTransform { node })?;
    let mirrored = xf.det < 0.0;
    let non_finite = GltfImportError::NonFinite {
        node,
        mesh,
        primitive,
    };
    let zero_normal = GltfImportError::DegenerateNormal {
        node,
        mesh,
        primitive,
    };
    let bad_tangent = GltfImportError::DegenerateTangent {
        node,
        mesh,
        primitive,
    };

    // Compact to referenced vertices, keeping source order.
    let mut remap = vec![usize::MAX; n];
    for &i in &p.indices {
        remap[i as usize] = 0;
    }
    let mut used = Vec::new();
    for (src, slot) in remap.iter_mut().enumerate() {
        if *slot == 0 {
            *slot = used.len();
            used.push(src);
        }
    }

    let pos: Vec<Vec3> = used.iter().map(|&i| xf.point(p.positions[i])).collect();
    let uv: Vec<Vec2> = used
        .iter()
        .map(|&i| Vec2::new(f64::from(p.texcoords[i][0]), f64::from(p.texcoords[i][1])))
        .collect();
    if pos.iter().any(|v| !v.is_finite()) || uv.iter().any(|t| !t.x.is_finite() || !t.y.is_finite())
    {
        return Err(non_finite);
    }

    let tris: Vec<[usize; 3]> = p
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|c| {
            let [a, b, c] = c.map(|i| remap[i as usize]);
            if mirrored { [a, c, b] } else { [a, b, c] }
        })
        .collect();

    // Derived normals and tangents only need directions, so work on positions
    // divided by the primitive's extent; huge or tiny world scales then neither
    // overflow nor underflow the cross products and UV gradients.
    let extent = pos.iter().fold(0.0_f64, |m, v| {
        m.max(v.x.abs()).max(v.y.abs()).max(v.z.abs())
    });
    let inv_extent = if extent > 0.0 && (1.0 / extent).is_finite() {
        1.0 / extent
    } else {
        1.0
    };
    let unit_pos: Vec<Vec3> = pos.iter().map(|&v| v * inv_extent).collect();

    let normals: Vec<Vec3> = if p.normals.is_empty() {
        let mut acc = vec![Vec3::new(0.0, 0.0, 0.0); pos.len()];
        for t in &tris {
            let face = (unit_pos[t[1]] - unit_pos[t[0]]).cross(unit_pos[t[2]] - unit_pos[t[0]]);
            for &v in t {
                acc[v] += face;
            }
        }
        acc
    } else {
        used.iter()
            .map(|&i| mul3(&xf.normal, p.normals[i]))
            .collect()
    };
    let normals = normals
        .into_iter()
        .map(|v| {
            if !v.is_finite() {
                return Err(non_finite.clone());
            }
            v.try_normalize_scaled().ok_or_else(|| zero_normal.clone())
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut fallback = 0_usize;
    let mut frames = Vec::with_capacity(pos.len());
    if p.tangents.is_empty() {
        let mut tan_u = vec![Vec3::new(0.0, 0.0, 0.0); pos.len()];
        let mut tan_v = tan_u.clone();
        for t in &tris {
            let (p0, p1, p2) = (unit_pos[t[0]], unit_pos[t[1]], unit_pos[t[2]]);
            let (w0, w1, w2) = (uv[t[0]], uv[t[1]], uv[t[2]]);
            let (e1, e2) = (p1 - p0, p2 - p0);
            let (s1, s2) = (w1.x - w0.x, w2.x - w0.x);
            let (t1, t2) = (w1.y - w0.y, w2.y - w0.y);
            let det = s1 * t2 - s2 * t1;
            if !det.is_finite() || det.abs() <= 1e-20 {
                continue;
            }
            let r = 1.0 / det;
            let sdir = (e1 * t2 - e2 * t1) * r;
            let tdir = (e2 * s1 - e1 * s2) * r;
            if !sdir.is_finite() || !tdir.is_finite() {
                continue;
            }
            for &v in t {
                tan_u[v] += sdir;
                tan_v[v] += tdir;
            }
        }
        for ((nrm, tu), tv) in normals.iter().zip(&tan_u).zip(&tan_v) {
            if let Some(tangent) = orthonormal_tangent(*nrm, *tu) {
                let sign = if nrm.cross(tangent).dot(*tv) < 0.0 {
                    -1.0
                } else {
                    1.0
                };
                frames.push((tangent, sign));
            } else {
                fallback += 1;
                frames.push((any_perpendicular(*nrm), 1.0));
            }
        }
    } else {
        for (k, &i) in used.iter().enumerate() {
            let [tx, ty, tz, w] = p.tangents[i];
            let src_t = Vec3::new(f64::from(tx), f64::from(ty), f64::from(tz));
            let nrm = normals[k];
            let world_t = mul3(&xf.linear, [tx, ty, tz]);
            let tangent = orthonormal_tangent(nrm, world_t).ok_or_else(|| bad_tangent.clone())?;
            // Carry the source bitangent through the transform and re-derive handedness.
            // Without a source normal, map the world normal back with the transpose
            // (the inverse of the inverse-transpose up to scale).
            let src_n = match p.normals.get(i) {
                Some(sn) => Vec3::new(f64::from(sn[0]), f64::from(sn[1]), f64::from(sn[2])),
                None => mul3d(&transpose(&xf.linear), nrm),
            };
            let src_sign = if w < 0.0 { -1.0 } else { 1.0 };
            let world_b = mul3d(&xf.linear, src_n.cross(src_t) * src_sign);
            let sign = if nrm.cross(tangent).dot(world_b) < 0.0 {
                -1.0
            } else {
                1.0
            };
            frames.push((tangent, sign));
        }
    }

    let material_id = match p.material {
        Some(m) => u32::try_from(m + 1).map_err(|_| {
            GltfImportError::Surface(PaintError::InvalidMesh("material index overflow"))
        })?,
        None => default_material_id,
    };
    let first_vertex = surface.vertices.len();
    let first_triangle = surface.triangles.len();
    for k in 0..pos.len() {
        surface.vertices.push(MeshVertex {
            pos: pos[k],
            normal: normals[k],
            tangent: frames[k].0,
            bitangent_sign: frames[k].1,
            uv: uv[k],
        });
    }
    for t in &tris {
        surface.triangles.push(MeshTriangle {
            indices: t.map(|v| v + first_vertex),
            island_id: 0,
            material_id,
        });
    }
    let node_ref = &doc.nodes[node];
    Ok(GltfPrimitiveInfo {
        node,
        node_name: node_ref.name.clone(),
        mesh,
        mesh_name: doc.meshes[mesh].name.clone(),
        primitive,
        material: p.material,
        material_name: p.material.and_then(|m| doc.materials[m].name.clone()),
        material_id,
        first_vertex,
        vertex_count: pos.len(),
        first_triangle,
        triangle_count: tris.len(),
        mirrored,
        derived_tangents: p.tangents.is_empty(),
        derived_normals: p.normals.is_empty(),
        fallback_tangent_vertices: fallback,
    })
}

/// Gram-Schmidt of `t` against the unit normal `n`, refusing zero tangents and
/// tangents within ~0.06 degrees of the normal.
fn orthonormal_tangent(n: Vec3, t: Vec3) -> Option<Vec3> {
    let t = t.try_normalize_scaled()?;
    (t - n * n.dot(t)).try_normalize(1e-6)
}

fn any_perpendicular(n: Vec3) -> Vec3 {
    let axis = if n.x.abs() < 0.8 {
        Vec3::new(1.0, 0.0, 0.0)
    } else {
        Vec3::new(0.0, 1.0, 0.0)
    };
    let t = axis - n * n.dot(axis);
    t.try_normalize(1e-12).unwrap_or(Vec3::new(0.0, 0.0, 1.0))
}

type VertexKey = [u64; 5];

fn vertex_key(v: &MeshVertex) -> VertexKey {
    // Adding 0.0 folds -0.0 into +0.0 so equal coordinates share one key.
    [v.pos.x, v.pos.y, v.pos.z, v.uv.x, v.uv.y].map(|c| (c + 0.0).to_bits())
}

fn find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// Unions triangles sharing an edge with identical endpoint positions and UVs,
/// then numbers components 1.. in order of their first triangle.
fn assign_islands(surface: &mut MeshSurface) -> u32 {
    let keys: Vec<VertexKey> = surface.vertices.iter().map(vertex_key).collect();
    let mut parent: Vec<usize> = (0..surface.triangles.len()).collect();
    let mut edges: HashMap<(VertexKey, VertexKey), usize> = HashMap::new();
    for (ti, tri) in surface.triangles.iter().enumerate() {
        for e in 0..3 {
            let a = keys[tri.indices[e]];
            let b = keys[tri.indices[(e + 1) % 3]];
            if a == b {
                continue;
            }
            let edge = if a < b { (a, b) } else { (b, a) };
            match edges.get(&edge) {
                Some(&other) => {
                    let (ra, rb) = (find(&mut parent, ti), find(&mut parent, other));
                    if ra != rb {
                        parent[ra.max(rb)] = ra.min(rb);
                    }
                }
                None => {
                    edges.insert(edge, ti);
                }
            }
        }
    }
    let mut ids: HashMap<usize, u32> = HashMap::new();
    let mut next = 0_u32;
    for ti in 0..surface.triangles.len() {
        let root = find(&mut parent, ti);
        let id = *ids.entry(root).or_insert_with(|| {
            next += 1;
            next
        });
        surface.triangles[ti].island_id = id;
    }
    next
}
