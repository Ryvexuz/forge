//! Gmsh ASCII `.msh` reader for linear tetrahedral meshes (formats 4.1 and 2.2).
//!
//! Only 4-node tetrahedra (Gmsh element type 4) are imported. Points, lines and surface
//! elements are ignored; any other volume element type is rejected, because dropping
//! hexahedra, prisms or higher-order tets would silently leave holes in the solid.
//! Gmsh node tags (which may be sparse) are mapped to 0-based indices in file order, and
//! nodes not used by any tetrahedron are dropped. The result is checked by
//! [`TetMesh::from_validated`], so inverted tets are rejected unless
//! [`MshImportOptions::reorient_inverted`] is set explicitly.

use crate::mesh::{MeshError, TetMesh, Vec3, tet_det6};
use std::collections::HashMap;
use std::fmt;
use std::path::Path;

const GMSH_TET4: u32 = 4;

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
    let mut nodes = Tokens::new(find("Nodes")?);
    let mut elements = Tokens::new(find("Elements")?);
    let (coords, tag_tets) = if v4 {
        (
            parse_nodes_v4(&mut nodes)?,
            parse_elements_v4(&mut elements)?,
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
    let mut tets: Vec<[usize; 4]> = file_tets.into_iter().map(|t| t.map(|i| remap[i])).collect();
    if options.reorient_inverted {
        for t in &mut tets {
            if tet_det6(&mesh_nodes, *t) < 0.0 {
                t.swap(2, 3);
            }
        }
    }
    Ok(TetMesh::from_validated(mesh_nodes, tets)?)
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

fn parse_elements_v4(t: &mut Tokens<'_>) -> Result<Vec<TagTet>, MshError> {
    let blocks = t.count("invalid element block count")?;
    let total = t.count("invalid element count")?;
    t.uint("invalid min element tag")?;
    t.uint("invalid max element tag")?;
    let mut seen = 0usize;
    let mut tets = Vec::new();
    for _ in 0..blocks {
        let dim = t.uint("invalid element entity dimension")?;
        t.int("invalid element entity tag")?;
        let ty = u32::try_from(t.uint("invalid element type")?)
            .map_err(|_| t.err("invalid element type"))?;
        let n = t.count("invalid element block size")?;
        let per = if ty == GMSH_TET4 {
            4
        } else if dim == 3 || OTHER_VOLUME_TYPES.contains(&ty) {
            return Err(MshError::UnsupportedVolumeElement { element_type: ty });
        } else {
            nodes_per_lower_dim_element(ty).ok_or_else(|| t.err("unsupported element type"))?
        };
        for _ in 0..n {
            let tag = t.uint("invalid element tag")?;
            if ty == GMSH_TET4 {
                let mut nodes = [0; 4];
                for slot in &mut nodes {
                    *slot = t.uint("invalid element node tag")?;
                }
                tets.push((tag, nodes));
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
            let per =
                nodes_per_lower_dim_element(ty).ok_or_else(|| t.err("unsupported element type"))?;
            for _ in 0..per {
                t.uint("invalid element node tag")?;
            }
        }
    }
    Ok(tets)
}

/// Node counts of the 0D/1D/2D Gmsh element types that are skipped.
fn nodes_per_lower_dim_element(ty: u32) -> Option<usize> {
    Some(match ty {
        15 => 1, // point
        1 => 2,  // 2-node line
        8 => 3,  // 3-node line
        26 => 4, // 4-node line
        2 => 3,  // 3-node triangle
        9 => 6,  // 6-node triangle
        20 => 9, // 9-node incomplete triangle
        21 => 10,
        3 => 4,  // 4-node quadrangle
        16 => 8, // 8-node quadrangle
        10 => 9, // 9-node quadrangle
        _ => return None,
    })
}
