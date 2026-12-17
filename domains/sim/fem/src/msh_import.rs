//! Gmsh ASCII `.msh` reader for linear tetrahedral meshes (formats 4.1 and 2.2).
//!
//! Only 4-node tetrahedra (Gmsh element type 4) are imported. Points, lines and surface
//! elements are ignored; any other volume element type is rejected, because dropping
//! hexahedra, prisms or higher-order tets would silently leave holes in the solid.
//! Gmsh node tags (which may be sparse) are mapped to 0-based indices in file order, and
//! nodes not used by any tetrahedron are dropped. The result is checked by
//! [`TetMesh::from_validated`], so inverted tets are rejected unless
//! [`MshImportOptions::reorient_inverted`] is set explicitly.
//!
//! The opt-in [`read_msh_str_with_boundary`] (ASCII 4.1 only) additionally returns the
//! 3-node surface triangles grouped by their Gmsh surface entity tag, validated against
//! the tet mesh, so they can be used directly as supports and [`crate::TractionFace`]
//! loads. The mesh it returns is identical to the mesh-only readers' result.

use crate::mesh::{MeshError, TetMesh, Vec3, tet_det6};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;

const GMSH_TET4: u32 = 4;
const GMSH_TRI3: u32 = 2;

/// Gmsh volume element types other than the 4-node tetrahedron.
const OTHER_VOLUME_TYPES: [u32; 13] = [5, 6, 7, 11, 12, 13, 14, 17, 18, 19, 29, 30, 31];

/// Import options. The default rejects inverted tetrahedra.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MshImportOptions {
    /// Swap two nodes of every negatively oriented tetrahedron instead of rejecting it.
    pub reorient_inverted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MshError {
    Io(String),
    /// A required section such as `$MeshFormat`, `$Nodes` or `$Elements` is absent.
    MissingSection(&'static str),
    /// A section is opened but never closed.
    UnterminatedSection(String),
    UnsupportedVersion(String),
    /// Binary `.msh` files are not supported.
    Binary,
    /// Malformed or truncated content at a 1-based line number.
    Syntax {
        line: usize,
        message: &'static str,
    },
    DuplicateNodeTag(u64),
    UnknownNodeTag {
        element: u64,
        node: u64,
    },
    UnsupportedVolumeElement {
        element_type: u32,
    },
    NoTetrahedra,
    Mesh(MeshError),
    /// The boundary reader only supports ASCII format 4.1, whose element blocks carry
    /// the surface entity tag.
    BoundaryRequiresV41(String),
    /// A surface element other than the 3-node triangle, which cannot be a linear tet face.
    UnsupportedBoundaryElement {
        element_type: u32,
    },
    /// A surface triangle that is not a face of exactly one tet (interior face, or not
    /// a tet face at all, including triangles on nodes that no tet uses).
    BoundaryFaceNotExterior {
        element: u64,
    },
    /// A surface triangle whose node set repeats an earlier triangle (in any order or entity).
    RepeatedBoundaryFace {
        element: u64,
        first: u64,
    },
}

impl fmt::Display for MshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "msh I/O error: {e}"),
            Self::MissingSection(s) => write!(f, "msh file has no ${s} section"),
            Self::UnterminatedSection(s) => write!(f, "msh section ${s} is not terminated"),
            Self::UnsupportedVersion(v) => {
                write!(f, "unsupported msh version {v} (expected 4.1 or 2.2)")
            }
            Self::Binary => write!(f, "binary msh files are not supported"),
            Self::Syntax { line, message } => write!(f, "msh line {line}: {message}"),
            Self::DuplicateNodeTag(t) => write!(f, "duplicate msh node tag {t}"),
            Self::UnknownNodeTag { element, node } => {
                write!(
                    f,
                    "msh element {element} references unknown node tag {node}"
                )
            }
            Self::UnsupportedVolumeElement { element_type } => {
                write!(f, "unsupported msh volume element type {element_type}")
            }
            Self::NoTetrahedra => write!(f, "msh file contains no 4-node tetrahedra"),
            Self::Mesh(e) => write!(f, "invalid msh tet mesh: {e}"),
            Self::BoundaryRequiresV41(v) => {
                write!(f, "msh boundary import requires format 4.1, found {v}")
            }
            Self::UnsupportedBoundaryElement { element_type } => {
                write!(f, "unsupported msh boundary element type {element_type}")
            }
            Self::BoundaryFaceNotExterior { element } => {
                write!(
                    f,
                    "msh surface triangle {element} is not an exterior face of exactly one tet"
                )
            }
            Self::RepeatedBoundaryFace { element, first } => {
                write!(
                    f,
                    "msh surface triangle {element} repeats the faces of triangle {first}"
                )
            }
        }
    }
}

impl std::error::Error for MshError {}

impl From<MeshError> for MshError {
    fn from(e: MeshError) -> Self {
        Self::Mesh(e)
    }
}

/// Reads a Gmsh ASCII `.msh` file with default options.
pub fn read_msh_file(path: &Path) -> Result<TetMesh, MshError> {
    let src = std::fs::read_to_string(path).map_err(|e| MshError::Io(e.to_string()))?;
    read_msh_str(&src)
}

/// Parses Gmsh ASCII `.msh` text with default options.
pub fn read_msh_str(src: &str) -> Result<TetMesh, MshError> {
    read_msh_str_with(src, MshImportOptions::default())
}

/// Parses Gmsh ASCII `.msh` text (format 4.1 or 2.2).
pub fn read_msh_str_with(src: &str, options: MshImportOptions) -> Result<TetMesh, MshError> {
    Ok(import(src, options, false)?.mesh)
}

/// Linear surface triangles of one Gmsh surface entity (element blocks of dimension 2).
///
/// The tag is the geometric entity tag of the `$Elements` blocks, not a physical group:
/// files without `$Entities` carry no entity-to-physical mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MshSurfaceGroup {
    pub entity_tag: i64,
    /// Mesh node indices of each triangle, in file node order. Every triangle is a face of
    /// exactly one tet; node order is free for [`crate::TractionFace`].
    pub triangles: Vec<[usize; 3]>,
    /// Sorted, unique mesh node indices of `triangles` (e.g. for clamping supports).
    pub nodes: Vec<usize>,
}

/// Result of [`read_msh_str_with_boundary`].
#[derive(Debug, Clone, PartialEq)]
pub struct MshBoundaryImport {
    /// The same validated mesh that [`read_msh_str_with`] returns for the same input.
    pub mesh: TetMesh,
    /// One group per surface entity tag, sorted by tag.
    pub surfaces: Vec<MshSurfaceGroup>,
}

impl MshBoundaryImport {
    /// The group with entity tag `tag`, if any.
    #[must_use]
    pub fn surface(&self, tag: i64) -> Option<&MshSurfaceGroup> {
        self.surfaces.iter().find(|g| g.entity_tag == tag)
    }
}

/// Reads a Gmsh ASCII 4.1 `.msh` file with its surface triangles (see [`read_msh_str_with_boundary`]).
pub fn read_msh_file_with_boundary(
    path: &Path,
    options: MshImportOptions,
) -> Result<MshBoundaryImport, MshError> {
    let src = std::fs::read_to_string(path).map_err(|e| MshError::Io(e.to_string()))?;
    read_msh_str_with_boundary(&src, options)
}

/// Parses Gmsh ASCII 4.1 `.msh` text into the tet mesh plus its 3-node surface triangles,
/// grouped by surface entity tag.
///
/// The mesh is built exactly as by [`read_msh_str_with`]. Each triangle must reference
/// known node tags, be a face of exactly one tet, and not repeat another triangle's node
/// set; other surface element types are rejected. Points and lines are skipped. The file
/// must have one `$Nodes` and one `$Elements` section, every element block's dimension
/// must match its element type, and triangle entity tags must be positive.
pub fn read_msh_str_with_boundary(
    src: &str,
    options: MshImportOptions,
) -> Result<MshBoundaryImport, MshError> {
    let Imported { mesh, triangles } = import(src, options, true)?;
    let mut owners: HashMap<[usize; 3], u32> = HashMap::with_capacity(2 * mesh.tets.len());
    for &[a, b, c, d] in &mesh.tets {
        for mut f in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
            f.sort_unstable();
            *owners.entry(f).or_insert(0) += 1;
        }
    }
    let mut seen: HashMap<[usize; 3], u64> = HashMap::with_capacity(triangles.len());
    let mut groups: BTreeMap<i64, Vec<[usize; 3]>> = BTreeMap::new();
    for tri in triangles {
        let mut key = tri.nodes;
        key.sort_unstable();
        if key.contains(&usize::MAX) || owners.get(&key) != Some(&1) {
            return Err(MshError::BoundaryFaceNotExterior {
                element: tri.element,
            });
        }
        if let Some(&first) = seen.get(&key) {
            return Err(MshError::RepeatedBoundaryFace {
                element: tri.element,
                first,
            });
        }
        seen.insert(key, tri.element);
        groups.entry(tri.entity).or_default().push(tri.nodes);
    }
    let surfaces = groups
        .into_iter()
        .map(|(entity_tag, triangles)| {
            let mut nodes: Vec<usize> = triangles.iter().flatten().copied().collect();
            nodes.sort_unstable();
            nodes.dedup();
            MshSurfaceGroup {
                entity_tag,
                triangles,
                nodes,
            }
        })
        .collect();
    Ok(MshBoundaryImport { mesh, surfaces })
}

/// A surface triangle mapped to mesh node indices (`usize::MAX` for nodes no tet uses).
struct MeshTri {
    element: u64,
    entity: i64,
    nodes: [usize; 3],
}

struct Imported {
    mesh: TetMesh,
    triangles: Vec<MeshTri>,
}

fn import(src: &str, options: MshImportOptions, boundary: bool) -> Result<Imported, MshError> {
    let sections = split_sections(src)?;
    let find = |name: &'static str| {
        sections
            .iter()
            .find(|s| s.name == name)
            .ok_or(MshError::MissingSection(name))
    };
    let mut format = Tokens::new(find("MeshFormat")?);
    let version = format.word("missing msh version")?;
    let file_type = format.word("missing msh file type")?;
    if file_type != "0" {
        return Err(MshError::Binary);
    }
    let v4 = match version {
        "4.1" => true,
        "2.2" => false,
        other => return Err(MshError::UnsupportedVersion(other.to_owned())),
    };
    if boundary && !v4 {
        return Err(MshError::BoundaryRequiresV41(version.to_owned()));
    }
    if boundary {
        reject_repeated_sections(&sections)?;
    }
    let mut nodes = Tokens::new(find("Nodes")?);
    let mut elements = Tokens::new(find("Elements")?);
    let mut tag_tris = Vec::new();
    let (coords, tag_tets) = if v4 {
        (
            parse_nodes_v4(&mut nodes)?,
            parse_elements_v4(&mut elements, boundary.then_some(&mut tag_tris))?,
        )
    } else {
        (
            parse_nodes_v2(&mut nodes)?,
            parse_elements_v2(&mut elements)?,
        )
    };
    nodes.expect_end()?;
    elements.expect_end()?;
    if tag_tets.is_empty() {
        return Err(MshError::NoTetrahedra);
    }

    let mut by_tag = HashMap::with_capacity(coords.len());
    for (i, &(tag, _)) in coords.iter().enumerate() {
        if by_tag.insert(tag, i).is_some() {
            return Err(MshError::DuplicateNodeTag(tag));
        }
    }
    // Keep only nodes used by tets, preserving file order.
    let mut used = vec![false; coords.len()];
    let mut file_tets = Vec::with_capacity(tag_tets.len());
    for (element, tags) in tag_tets {
        let mut tet = [0; 4];
        for (slot, node) in tet.iter_mut().zip(tags) {
            *slot = *by_tag
                .get(&node)
                .ok_or(MshError::UnknownNodeTag { element, node })?;
            used[*slot] = true;
        }
        file_tets.push(tet);
    }
    let mut remap = vec![usize::MAX; coords.len()];
    let mut mesh_nodes = Vec::new();
    for (i, &(_, p)) in coords.iter().enumerate() {
        if used[i] {
            remap[i] = mesh_nodes.len();
            mesh_nodes.push(p);
        }
    }
    let mut triangles = Vec::with_capacity(tag_tris.len());
    for (element, entity, tags) in tag_tris {
        let mut tri = [0; 3];
        for (slot, node) in tri.iter_mut().zip(tags) {
            let file_index = *by_tag
                .get(&node)
                .ok_or(MshError::UnknownNodeTag { element, node })?;
            *slot = remap[file_index];
        }
        triangles.push(MeshTri {
            element,
            entity,
            nodes: tri,
        });
    }
    let mut tets: Vec<[usize; 4]> = file_tets.into_iter().map(|t| t.map(|i| remap[i])).collect();
    if options.reorient_inverted {
        for t in &mut tets {
            if tet_det6(&mesh_nodes, *t) < 0.0 {
                t.swap(2, 3);
            }
        }
    }
    Ok(Imported {
        mesh: TetMesh::from_validated(mesh_nodes, tets)?,
        triangles,
    })
}

/// The boundary reader takes one `$MeshFormat`, `$Nodes` and `$Elements` section. Gmsh
/// allows repeated sections, but the mesh-only readers use the first one, so merging the
/// rest here could return triangles (or tets) outside the mesh the other readers build.
/// Repeated sections are rejected instead of silently ignoring their elements.
fn reject_repeated_sections(sections: &[Section<'_>]) -> Result<(), MshError> {
    for (name, message) in [
        (
            "MeshFormat",
            "repeated $MeshFormat section (boundary import reads one)",
        ),
        (
            "Nodes",
            "repeated $Nodes section (boundary import reads one)",
        ),
        (
            "Elements",
            "repeated $Elements section (boundary import reads one)",
        ),
    ] {
        if let Some(second) = sections.iter().filter(|s| s.name == name).nth(1) {
            return Err(MshError::Syntax {
                line: second.first_line - 1,
                message,
            });
        }
    }
    Ok(())
}

struct Section<'a> {
    name: &'a str,
    /// 1-based line number of the first body line.
    first_line: usize,
    lines: Vec<&'a str>,
}

fn split_sections(src: &str) -> Result<Vec<Section<'_>>, MshError> {
    let mut sections = Vec::new();
    let mut lines = src.lines().enumerate();
    while let Some((idx, line)) = lines.next() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(name) = line.strip_prefix('$') else {
            return Err(MshError::Syntax {
                line: idx + 1,
                message: "content outside a $Section",
            });
        };
        if name.is_empty() || name.starts_with("End") {
            return Err(MshError::Syntax {
                line: idx + 1,
                message: "unexpected section terminator",
            });
        }
        let end = format!("$End{name}");
        let mut body = Vec::new();
        let mut closed = false;
        for (_, l) in lines.by_ref() {
            if l.trim() == end {
                closed = true;
                break;
            }
            body.push(l);
        }
        if !closed {
            return Err(MshError::UnterminatedSection(name.to_owned()));
        }
        sections.push(Section {
            name,
            first_line: idx + 2,
            lines: body,
        });
    }
    Ok(sections)
}

/// Whitespace-separated tokens of one section, with line numbers for errors.
struct Tokens<'a> {
    iter: Box<dyn Iterator<Item = (usize, &'a str)> + 'a>,
    line: usize,
    remaining_hint: usize,
}

impl<'a> Tokens<'a> {
    fn new(section: &Section<'a>) -> Self {
        let first = section.first_line;
        // Upper bound on the token count: tokens are separated by whitespace.
        let remaining_hint = section.lines.iter().map(|l| l.len().div_ceil(2)).sum();
        let lines = section.lines.clone();
        Self {
            iter: Box::new(
                lines
                    .into_iter()
                    .enumerate()
                    .flat_map(move |(i, l)| l.split_whitespace().map(move |w| (first + i, w))),
            ),
            line: first,
            remaining_hint,
        }
    }

    fn err(&self, message: &'static str) -> MshError {
        MshError::Syntax {
            line: self.line,
            message,
        }
    }

    fn word(&mut self, missing: &'static str) -> Result<&'a str, MshError> {
        match self.iter.next() {
            Some((line, w)) => {
                self.line = line;
                Ok(w)
            }
            None => Err(self.err(missing)),
        }
    }

    fn uint(&mut self, what: &'static str) -> Result<u64, MshError> {
        let w = self.word(what)?;
        w.parse().map_err(|_| self.err(what))
    }

    fn count(&mut self, what: &'static str) -> Result<usize, MshError> {
        usize::try_from(self.uint(what)?).map_err(|_| self.err(what))
    }

    fn int(&mut self, what: &'static str) -> Result<i64, MshError> {
        let w = self.word(what)?;
        w.parse().map_err(|_| self.err(what))
    }

    fn float(&mut self, what: &'static str) -> Result<f64, MshError> {
        let w = self.word(what)?;
        w.parse().map_err(|_| self.err(what))
    }

    fn point(&mut self) -> Result<Vec3, MshError> {
        Ok(Vec3::new(
            self.float("invalid node x coordinate")?,
            self.float("invalid node y coordinate")?,
            self.float("invalid node z coordinate")?,
        ))
    }

    /// Caps a capacity read from an untrusted header by the section size.
    fn capacity(&self, n: usize) -> usize {
        n.min(self.remaining_hint)
    }

    fn expect_end(&mut self) -> Result<(), MshError> {
        match self.iter.next() {
            None => Ok(()),
            Some((line, _)) => Err(MshError::Syntax {
                line,
                message: "unexpected trailing data in section",
            }),
        }
    }
}

type TagTet = (u64, [u64; 4]);
/// `(element tag, surface entity tag, node tags)` of a 3-node triangle.
type TagTri = (u64, i64, [u64; 3]);

fn parse_nodes_v4(t: &mut Tokens<'_>) -> Result<Vec<(u64, Vec3)>, MshError> {
    let blocks = t.count("invalid node block count")?;
    let total = t.count("invalid node count")?;
    t.uint("invalid min node tag")?;
    t.uint("invalid max node tag")?;
    let mut out = Vec::with_capacity(t.capacity(total));
    for _ in 0..blocks {
        let dim = t.uint("invalid node entity dimension")?;
        if dim > 3 {
            return Err(t.err("invalid node entity dimension"));
        }
        t.int("invalid node entity tag")?;
        let parametric = match t.word("missing parametric flag")? {
            "0" => false,
            "1" => true,
            _ => return Err(t.err("invalid parametric flag")),
        };
        let n = t.count("invalid node block size")?;
        let mut tags = Vec::with_capacity(t.capacity(n));
        for _ in 0..n {
            tags.push(t.uint("invalid node tag")?);
        }
        for tag in tags {
            let p = t.point()?;
            if parametric {
                for _ in 0..dim {
                    t.float("invalid parametric coordinate")?;
                }
            }
            out.push((tag, p));
        }
    }
    if out.len() != total {
        return Err(t.err("node count does not match header"));
    }
    Ok(out)
}

/// Parses 4.1 elements. With `triangles` (boundary mode), every block's entity dimension
/// must match its element type, 3-node triangles must sit on a positive surface entity tag
/// and are collected, and other surface element types are rejected. Without it, all
/// lower-dimensional elements are skipped as before.
fn parse_elements_v4(
    t: &mut Tokens<'_>,
    mut triangles: Option<&mut Vec<TagTri>>,
) -> Result<Vec<TagTet>, MshError> {
    let blocks = t.count("invalid element block count")?;
    let total = t.count("invalid element count")?;
    t.uint("invalid min element tag")?;
    t.uint("invalid max element tag")?;
    let mut seen = 0usize;
    let mut tets = Vec::new();
    for _ in 0..blocks {
        let dim = t.uint("invalid element entity dimension")?;
        let entity = t.int("invalid element entity tag")?;
        let ty = u32::try_from(t.uint("invalid element type")?)
            .map_err(|_| t.err("invalid element type"))?;
        let n = t.count("invalid element block size")?;
        let (type_dim, per) = if ty == GMSH_TET4 {
            (3, 4)
        } else if dim == 3 || OTHER_VOLUME_TYPES.contains(&ty) {
            return Err(MshError::UnsupportedVolumeElement { element_type: ty });
        } else {
            lower_dim_element(ty).ok_or_else(|| t.err("unsupported element type"))?
        };
        if triangles.is_some() && dim != type_dim {
            // A triangle block labelled 1D (or a tet block labelled 2D) would otherwise be
            // skipped or misfiled silently.
            return Err(t.err("element block dimension does not match its element type"));
        }
        let collect_tris = match triangles {
            Some(_) if dim == 2 && ty == GMSH_TRI3 => {
                if entity <= 0 {
                    return Err(t.err("surface entity tag must be positive"));
                }
                true
            }
            Some(_) if dim == 2 => {
                return Err(MshError::UnsupportedBoundaryElement { element_type: ty });
            }
            _ => false,
        };
        for _ in 0..n {
            let tag = t.uint("invalid element tag")?;
            if ty == GMSH_TET4 {
                let mut nodes = [0; 4];
                for slot in &mut nodes {
                    *slot = t.uint("invalid element node tag")?;
                }
                tets.push((tag, nodes));
            } else if let (true, Some(out)) = (collect_tris, triangles.as_deref_mut()) {
                let mut nodes = [0; 3];
                for slot in &mut nodes {
                    *slot = t.uint("invalid element node tag")?;
                }
                out.push((tag, entity, nodes));
            } else {
                for _ in 0..per {
                    t.uint("invalid element node tag")?;
                }
            }
        }
        seen += n;
    }
    if seen != total {
        return Err(t.err("element count does not match header"));
    }
    Ok(tets)
}

fn parse_nodes_v2(t: &mut Tokens<'_>) -> Result<Vec<(u64, Vec3)>, MshError> {
    let n = t.count("invalid node count")?;
    let mut out = Vec::with_capacity(t.capacity(n));
    for _ in 0..n {
        let tag = t.uint("invalid node tag")?;
        out.push((tag, t.point()?));
    }
    Ok(out)
}

fn parse_elements_v2(t: &mut Tokens<'_>) -> Result<Vec<TagTet>, MshError> {
    let n = t.count("invalid element count")?;
    let mut tets = Vec::new();
    for _ in 0..n {
        let tag = t.uint("invalid element tag")?;
        let ty = u32::try_from(t.uint("invalid element type")?)
            .map_err(|_| t.err("invalid element type"))?;
        let ntags = t.count("invalid element tag count")?;
        for _ in 0..ntags {
            t.int("invalid element tag value")?;
        }
        if ty == GMSH_TET4 {
            let mut nodes = [0; 4];
            for slot in &mut nodes {
                *slot = t.uint("invalid element node tag")?;
            }
            tets.push((tag, nodes));
        } else if OTHER_VOLUME_TYPES.contains(&ty) {
            return Err(MshError::UnsupportedVolumeElement { element_type: ty });
        } else {
            let (_, per) =
                lower_dim_element(ty).ok_or_else(|| t.err("unsupported element type"))?;
            for _ in 0..per {
                t.uint("invalid element node tag")?;
            }
        }
    }
    Ok(tets)
}

/// `(dimension, node count)` of the 0D/1D/2D Gmsh element types that are skipped.
fn lower_dim_element(ty: u32) -> Option<(u64, usize)> {
    Some(match ty {
        15 => (0, 1), // point
        1 => (1, 2),  // 2-node line
        8 => (1, 3),  // 3-node line
        26 => (1, 4), // 4-node line
        2 => (2, 3),  // 3-node triangle
        9 => (2, 6),  // 6-node triangle
        20 => (2, 9), // 9-node incomplete triangle
        21 => (2, 10),
        3 => (2, 4),  // 4-node quadrangle
        16 => (2, 8), // 8-node quadrangle
        10 => (2, 9), // 9-node quadrangle
        _ => return None,
    })
}
