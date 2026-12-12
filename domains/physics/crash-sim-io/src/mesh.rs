//! A polygon mesh you can select, move, extrude and paint, then undo and save.
//!
//! This is Stage 5 (3D creation): edit a car body and save it. The mesh is the outer skin of a
//! rectangular node lattice, which is how the crash-sim cars are laid out. Posing the skin from
//! the chassis node positions makes an extruded nose follow the bulkhead through a crash.
//! `skin::compile` is the other direction: the skin becomes nodes, beams and mass the solver
//! steps, and `Coupled::pose` reads the solved positions back. A sculpt stroke is
//! [`crate::sculpt`] on top of [`Editor::displace`]. A procedural track ribbon is
//! [`crate::track_mesh`]. Neither one runs unless something calls it.

use crate::format::Body;
use crash_sim_core::vec3::Vec3;
use std::collections::{BTreeMap, BTreeSet};

/// Vertices and faces. A face is a loop of vertex indices, counter-clockwise when seen from
/// the outside. The same vertex is shared by every face that meets there.
///
/// `materials` has one entry per face. A mesh whose every face is [`FaceMaterial::plain`]
/// is written as `bsm 1` with no material lines. Any other paint is `bsm 2`.
#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
    pub pos: Vec<Vec3>,
    pub faces: Vec<Vec<u32>>,
    pub materials: Vec<FaceMaterial>,
}

/// Linear RGB paint. Each channel is finite and in 0..=1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paint {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

impl Paint {
    /// The colour of [`FaceMaterial::plain`]: a neutral grey that `bsm 1` leaves unwritten.
    pub const DEFAULT: Paint = Paint {
        r: 0.75,
        g: 0.75,
        b: 0.75,
    };

    pub fn new(r: f64, g: f64, b: f64) -> Result<Self, String> {
        for (name, v) in [("r", r), ("g", g), ("b", b)] {
            if !(v.is_finite() && (0.0..=1.0).contains(&v)) {
                return Err(format!(
                    "paint {name} {v} must be a finite number from 0 to 1"
                ));
            }
        }
        Ok(Self { r, g, b })
    }
}

/// Surface material of one face: a name and a paint colour.
///
/// This is not a beam material. Stiffness and mass live on the `.bsn` body and on
/// [`crate::skin::MassFrom`]. Repainting a face does not change the solver.
#[derive(Clone, Debug, PartialEq)]
pub struct FaceMaterial {
    pub name: String,
    pub paint: Paint,
}

impl FaceMaterial {
    pub const DEFAULT_NAME: &'static str = "default";

    pub fn plain() -> Self {
        Self {
            name: Self::DEFAULT_NAME.to_string(),
            paint: Paint::DEFAULT,
        }
    }

    pub fn new(name: impl Into<String>, paint: Paint) -> Result<Self, String> {
        let name = name.into();
        if !material_name_ok(&name) {
            return Err(format!(
                "material name `{name}` must start with a letter or `_` and then use only letters, digits and `_`"
            ));
        }
        Ok(Self { name, paint })
    }

    pub fn is_plain(&self) -> bool {
        self.name == Self::DEFAULT_NAME && self.paint == Paint::DEFAULT
    }
}

/// One edit session. Each successful move or extrude can be undone back to the mesh and the
/// selection from before it.
#[derive(Clone, Debug)]
pub struct Editor {
    mesh: Mesh,
    selected: BTreeSet<usize>,
    /// Chassis node each vertex follows, and its offset from that node in the rest pose.
    /// A lattice vertex follows itself with a zero offset. An extruded vertex follows the
    /// vertex it was pulled from, so a crash moves the new nose with the bulkhead.
    node: Vec<u32>,
    offset: Vec<Vec3>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

#[derive(Clone, Debug)]
struct Snapshot {
    mesh: Mesh,
    selected: BTreeSet<usize>,
    node: Vec<u32>,
    offset: Vec<Vec3>,
}

impl Mesh {
    pub fn face_centroid(&self, face: usize) -> Option<Vec3> {
        let f = self.faces.get(face)?;
        if f.is_empty() {
            return None;
        }
        let mut c = Vec3::ZERO;
        for &i in f {
            c += *self.pos.get(i as usize)?;
        }
        Some(c * (1.0 / f.len() as f64))
    }

    /// Area (m²) from Newell's method, or None when the face index or a vertex is missing.
    /// A face with fewer than 3 vertices or a zero normal has area 0.
    pub fn face_area(&self, face: usize) -> Option<f64> {
        let n = self.face_newell(face)?;
        Some(0.5 * n.length())
    }

    /// Outward unit normal from Newell's method, or None when the face is degenerate.
    pub fn face_normal(&self, face: usize) -> Option<Vec3> {
        let f = self.faces.get(face)?;
        if f.len() < 3 {
            return None;
        }
        self.face_newell(face)?.try_normalize_scaled()
    }

    fn face_newell(&self, face: usize) -> Option<Vec3> {
        let f = self.faces.get(face)?;
        if f.len() < 3 {
            return Some(Vec3::ZERO);
        }
        let mut n = Vec3::ZERO;
        for i in 0..f.len() {
            let a = *self.pos.get(f[i] as usize)?;
            let b = *self.pos.get(f[(i + 1) % f.len()] as usize)?;
            n.x += (a.y - b.y) * (a.z + b.z);
            n.y += (a.z - b.z) * (a.x + b.x);
            n.z += (a.x - b.x) * (a.y + b.y);
        }
        Some(n)
    }

    /// Signed volume (m³) of a closed mesh whose faces wind outward. A fan from the first
    /// vertex of each face, so a face has to be planar and convex, which lattice quads are.
    pub fn signed_volume(&self) -> Option<f64> {
        let mut v = 0.0;
        for f in &self.faces {
            if f.len() < 3 {
                return None;
            }
            let p0 = *self.pos.get(f[0] as usize)?;
            for i in 1..f.len() - 1 {
                let a = *self.pos.get(f[i] as usize)? - p0;
                let b = *self.pos.get(f[i + 1] as usize)? - p0;
                v += p0.dot(a.cross(b));
            }
        }
        Some(v / 6.0)
    }

    /// Every directed edge of a closed surface appears once, and its reverse appears once.
    pub fn is_closed(&self) -> bool {
        let mut edges: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        for f in &self.faces {
            if f.len() < 3 {
                return false;
            }
            for i in 0..f.len() {
                let a = f[i];
                let b = f[(i + 1) % f.len()];
                if a == b {
                    return false;
                }
                *edges.entry((a, b)).or_insert(0) += 1;
            }
        }
        edges
            .iter()
            .all(|(&(a, b), &n)| n == 1 && edges.get(&(b, a)) == Some(&1))
    }
}

/// The outer quads of a full rectangular lattice. `points` must be exactly the cartesian
/// product of its own x, y and z coordinates, with no duplicates. Faces wind outward.
pub fn skin_from_lattice(points: &[Vec3]) -> Result<Mesh, String> {
    if points.len() < 8 {
        return Err(format!(
            "a lattice skin needs at least 8 points, got {}",
            points.len()
        ));
    }
    let xs = unique_coords(points.iter().map(|p| p.x));
    let ys = unique_coords(points.iter().map(|p| p.y));
    let zs = unique_coords(points.iter().map(|p| p.z));
    let (nx, ny, nz) = (xs.len(), ys.len(), zs.len());
    if nx < 2 || ny < 2 || nz < 2 {
        return Err("a lattice skin needs at least two coordinates on each axis".into());
    }
    if nx * ny * nz != points.len() {
        return Err(format!(
            "not a full rectangular lattice: {} points, the axis values would make {}",
            points.len(),
            nx * ny * nz
        ));
    }
    let mut index = vec![u32::MAX; nx * ny * nz];
    for (n, p) in points.iter().enumerate() {
        let ix = coord_index(&xs, p.x)?;
        let iy = coord_index(&ys, p.y)?;
        let iz = coord_index(&zs, p.z)?;
        let slot = ix + nx * (iy + ny * iz);
        if index[slot] != u32::MAX {
            return Err(format!(
                "duplicate lattice point at ({}, {}, {})",
                ix, iy, iz
            ));
        }
        index[slot] = n as u32;
    }
    let at = |ix: usize, iy: usize, iz: usize| index[ix + nx * (iy + ny * iz)];
    let mut faces = Vec::new();
    for iz in 0..nz - 1 {
        for iy in 0..ny - 1 {
            for ix in 0..nx - 1 {
                if ix == 0 {
                    faces.push(vec![
                        at(ix, iy, iz),
                        at(ix, iy, iz + 1),
                        at(ix, iy + 1, iz + 1),
                        at(ix, iy + 1, iz),
                    ]);
                }
                if ix + 1 == nx - 1 {
                    faces.push(vec![
                        at(ix + 1, iy, iz),
                        at(ix + 1, iy + 1, iz),
                        at(ix + 1, iy + 1, iz + 1),
                        at(ix + 1, iy, iz + 1),
                    ]);
                }
                if iy == 0 {
                    faces.push(vec![
                        at(ix, iy, iz),
                        at(ix + 1, iy, iz),
                        at(ix + 1, iy, iz + 1),
                        at(ix, iy, iz + 1),
                    ]);
                }
                if iy + 1 == ny - 1 {
                    faces.push(vec![
                        at(ix, iy + 1, iz),
                        at(ix, iy + 1, iz + 1),
                        at(ix + 1, iy + 1, iz + 1),
                        at(ix + 1, iy + 1, iz),
                    ]);
                }
                if iz == 0 {
                    faces.push(vec![
                        at(ix, iy, iz),
                        at(ix, iy + 1, iz),
                        at(ix + 1, iy + 1, iz),
                        at(ix + 1, iy, iz),
                    ]);
                }
                if iz + 1 == nz - 1 {
                    faces.push(vec![
                        at(ix, iy, iz + 1),
                        at(ix + 1, iy, iz + 1),
                        at(ix + 1, iy + 1, iz + 1),
                        at(ix, iy + 1, iz + 1),
                    ]);
                }
            }
        }
    }
    let materials = vec![FaceMaterial::plain(); faces.len()];
    let mesh = Mesh {
        pos: points.to_vec(),
        faces,
        materials,
    };
    if !mesh.is_closed() {
        return Err("lattice skin was not closed".into());
    }
    Ok(mesh)
}

/// Outer skin of a car file's nodes. The wheels are not nodes, so this is the chassis lattice.
pub fn car_body(body: &Body) -> Result<Mesh, String> {
    let points: Vec<Vec3> = body.nodes.iter().map(|n| n.pos).collect();
    skin_from_lattice(&points)
}

fn unique_coords(values: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v.dedup();
    v
}

fn coord_index(axis: &[f64], value: f64) -> Result<usize, String> {
    axis.iter()
        .position(|&c| c == value)
        .ok_or_else(|| format!("coordinate {value} is not on the lattice"))
}

impl Editor {
    pub fn new(mesh: Mesh) -> Self {
        let n = mesh.pos.len();
        Self {
            mesh,
            selected: BTreeSet::new(),
            node: (0..n as u32).collect(),
            offset: vec![Vec3::ZERO; n],
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Node a vertex follows, and the rest-pose offset from that node.
    pub fn follow(&self, vert: usize) -> Option<(u32, Vec3)> {
        Some((*self.node.get(vert)?, *self.offset.get(vert)?))
    }

    /// Where the skin sits when the chassis nodes are at `node_pos`.
    pub fn pose(&self, node_pos: &[Vec3]) -> Result<Mesh, String> {
        let mut mesh = self.mesh.clone();
        for i in 0..mesh.pos.len() {
            let node = self.node[i] as usize;
            let p = node_pos.get(node).ok_or_else(|| {
                format!(
                    "vertex {i} follows node {node}, and the chassis has {}",
                    node_pos.len()
                )
            })?;
            mesh.pos[i] = *p + self.offset[i];
        }
        Ok(mesh)
    }

    pub fn mesh(&self) -> &Mesh {
        &self.mesh
    }

    pub fn selected(&self) -> &BTreeSet<usize> {
        &self.selected
    }

    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    /// Replace the selection. Every index has to name a face.
    pub fn select(&mut self, faces: &[usize]) -> Result<(), String> {
        let mut selected = BTreeSet::new();
        for &f in faces {
            if f >= self.mesh.faces.len() {
                return Err(format!("face {f} is not in the mesh"));
            }
            selected.insert(f);
        }
        if selected.is_empty() {
            return Err("select at least one face".into());
        }
        self.selected = selected;
        Ok(())
    }

    /// Move every vertex of the selection by `delta` (m). Shared vertices move once.
    pub fn move_selected(&mut self, delta: Vec3) -> Result<(), String> {
        self.require_edit(delta)?;
        let verts = self.selected_vertices()?;
        self.push_undo();
        for v in verts {
            self.mesh.pos[v] += delta;
            self.offset[v] += delta;
        }
        Ok(())
    }

    /// Move vertices by `delta` (m), as one undo step. `delta[i]` is the displacement of
    /// vertex `i`, and the slice must be one entry per vertex. A zero entry stays put, and
    /// so does its follow offset.
    ///
    /// This is the edit [`crate::sculpt`] applies. It is not used by select, move, extrude
    /// or paint. A refusal leaves the mesh, the selection and both stacks as they were.
    /// Face loops, materials and the node each vertex follows are unchanged. The follow
    /// offset of a moved vertex gains the same displacement, which is what [`Self::move_selected`]
    /// does, so [`Self::pose`] keeps the sculpt when the chassis is put back at the rest pose.
    ///
    /// Refuses a length that does not match, a non-finite component, a displacement of every
    /// vertex by zero, or a result that puts the two ends of any face edge at the same
    /// position (`length` not finite or not > 0, the same test `skin::compile` uses).
    pub fn displace(&mut self, delta: &[Vec3]) -> Result<(), String> {
        if self.offset.len() != self.mesh.pos.len() || self.node.len() != self.mesh.pos.len() {
            return Err("the editor's follow data does not match the mesh".into());
        }
        if delta.len() != self.mesh.pos.len() {
            return Err(format!(
                "displacement has {} vertices and the mesh has {}",
                delta.len(),
                self.mesh.pos.len()
            ));
        }
        let mut any = false;
        for (i, d) in delta.iter().enumerate() {
            if !(d.x.is_finite() && d.y.is_finite() && d.z.is_finite()) {
                return Err(format!("displacement of vertex {i} is not finite"));
            }
            if *d != Vec3::ZERO {
                any = true;
            }
        }
        if !any {
            return Err("displacement is zero".into());
        }
        for (fi, face) in self.mesh.faces.iter().enumerate() {
            if face.len() < 2 {
                return Err(format!("face {fi} has no edge"));
            }
            for e in 0..face.len() {
                let ia = face[e] as usize;
                let ib = face[(e + 1) % face.len()] as usize;
                if ia >= self.mesh.pos.len() || ib >= self.mesh.pos.len() {
                    return Err(format!("face {fi} names a missing vertex"));
                }
                let a = self.mesh.pos[ia] + delta[ia];
                let b = self.mesh.pos[ib] + delta[ib];
                let rest = (a - b).length();
                if !(rest.is_finite() && rest > 0.0) {
                    return Err(format!(
                        "displacement collapses the edge between vertices {ia} and {ib}"
                    ));
                }
            }
        }
        self.push_undo();
        for (i, d) in delta.iter().enumerate() {
            if *d == Vec3::ZERO {
                continue;
            }
            self.mesh.pos[i] += *d;
            self.offset[i] += *d;
        }
        Ok(())
    }

    /// Extrude the selected faces by `distance` (m) along their outward normals. Vertices
    /// shared by two selected faces stay shared. The selection follows the new outer faces.
    pub fn extrude_selected(&mut self, distance: f64) -> Result<(), String> {
        if !distance.is_finite() || distance == 0.0 {
            return Err("extrude distance must be a finite non-zero number".into());
        }
        if self.selected.is_empty() {
            return Err("nothing is selected".into());
        }
        if self.mesh.materials.len() != self.mesh.faces.len() {
            return Err("each face needs one material".into());
        }
        let selected: Vec<usize> = self.selected.iter().copied().collect();
        let mut vertex_normal: BTreeMap<u32, Vec3> = BTreeMap::new();
        let mut directed: BTreeSet<(u32, u32)> = BTreeSet::new();
        for &f in &selected {
            let n = self
                .mesh
                .face_normal(f)
                .ok_or_else(|| format!("face {f} has no area"))?;
            let face = &self.mesh.faces[f];
            for i in 0..face.len() {
                let a = face[i];
                let b = face[(i + 1) % face.len()];
                directed.insert((a, b));
                let sum = vertex_normal.get(&a).copied().unwrap_or(Vec3::ZERO) + n;
                vertex_normal.insert(a, sum);
            }
        }
        let mut delta: BTreeMap<u32, Vec3> = BTreeMap::new();
        for (&v, sum) in &vertex_normal {
            let n = sum
                .try_normalize_scaled()
                .ok_or_else(|| format!("vertex {v} has no extrude direction"))?;
            delta.insert(v, n * distance);
        }
        self.push_undo();
        let mut new_of: BTreeMap<u32, u32> = BTreeMap::new();
        for &f in &selected {
            for &v in &self.mesh.faces[f] {
                if new_of.contains_key(&v) {
                    continue;
                }
                let p = self.mesh.pos[v as usize] + delta[&v];
                let id = self.mesh.pos.len() as u32;
                self.mesh.pos.push(p);
                self.node.push(self.node[v as usize]);
                self.offset.push(self.offset[v as usize] + delta[&v]);
                new_of.insert(v, id);
            }
        }
        for &f in &selected {
            let mat = self.mesh.materials[f].clone();
            let edge_count = self.mesh.faces[f].len();
            for i in 0..edge_count {
                let a = self.mesh.faces[f][i];
                let b = self.mesh.faces[f][(i + 1) % edge_count];
                if directed.contains(&(b, a)) {
                    continue;
                }
                let a2 = new_of[&a];
                let b2 = new_of[&b];
                self.mesh.faces.push(vec![a, b, b2, a2]);
                self.mesh.materials.push(mat.clone());
            }
        }
        for &f in &selected {
            for v in &mut self.mesh.faces[f] {
                *v = new_of[v];
            }
        }
        Ok(())
    }

    /// Paint every selected face with `material`. One name has one paint: a face that is
    /// not selected already using that name with a different colour is refused, and the
    /// mesh is left unchanged. The edit undoes.
    pub fn paint_selected(&mut self, material: FaceMaterial) -> Result<(), String> {
        if self.selected.is_empty() {
            return Err("nothing is selected".into());
        }
        if self.mesh.materials.len() != self.mesh.faces.len() {
            return Err("each face needs one material".into());
        }
        if !material_name_ok(&material.name) {
            return Err(format!(
                "material name `{}` must start with a letter or `_` and then use only letters, digits and `_`",
                material.name
            ));
        }
        Paint::new(material.paint.r, material.paint.g, material.paint.b)?;
        for (i, existing) in self.mesh.materials.iter().enumerate() {
            if self.selected.contains(&i) {
                continue;
            }
            if existing.name == material.name && existing.paint != material.paint {
                return Err(format!(
                    "material `{}` already has a different paint",
                    material.name
                ));
            }
        }
        self.push_undo();
        for &f in &self.selected {
            self.mesh.materials[f] = material.clone();
        }
        Ok(())
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.mesh = prev.mesh;
        self.selected = prev.selected;
        self.node = prev.node;
        self.offset = prev.offset;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.mesh = next.mesh;
        self.selected = next.selected;
        self.node = next.node;
        self.offset = next.offset;
        true
    }

    fn require_edit(&self, delta: Vec3) -> Result<(), String> {
        if !(delta.x.is_finite() && delta.y.is_finite() && delta.z.is_finite()) {
            return Err("move must be finite".into());
        }
        if delta == Vec3::ZERO {
            return Err("move must not be zero".into());
        }
        if self.selected.is_empty() {
            return Err("nothing is selected".into());
        }
        Ok(())
    }

    fn selected_vertices(&self) -> Result<BTreeSet<usize>, String> {
        let mut verts = BTreeSet::new();
        for &f in &self.selected {
            for &v in self
                .mesh
                .faces
                .get(f)
                .ok_or_else(|| format!("face {f} is not in the mesh"))?
            {
                if v as usize >= self.mesh.pos.len() {
                    return Err(format!("face {f} names a missing vertex {v}"));
                }
                verts.insert(v as usize);
            }
        }
        Ok(verts)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            mesh: self.mesh.clone(),
            selected: self.selected.clone(),
            node: self.node.clone(),
            offset: self.offset.clone(),
        }
    }

    fn push_undo(&mut self) {
        self.undo.push(self.snapshot());
        self.redo.clear();
    }
}

const MAX_VERTS: usize = 100_000;
const MAX_FACES: usize = 100_000;

/// The newest `bsm` version this parser reads. Version 1 is still loaded: it has no material
/// lines, and every face becomes [`FaceMaterial::plain`].
pub const BSM_VERSION: u32 = 2;

/// Canonical text. `parse_mesh(write_mesh(m))` equals `m`, and a canonical file writes back
/// to the same bytes. A mesh whose every face is plain paint is `bsm 1`. Any other paint is
/// `bsm 2`, with one `material` line per name in the order the faces first use them.
pub fn write_mesh(mesh: &Mesh) -> String {
    let version = if all_plain(mesh) { 1 } else { 2 };
    let mats = if version == 2 {
        face_materials(mesh)
    } else {
        Vec::new()
    };
    let mut s = format!("bsm {version}\n");
    if version == 2 {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for mat in &mats {
            if !seen.insert(mat.name.clone()) {
                continue;
            }
            let p = mat.paint;
            s.push_str(&format!("material {} {} {} {}\n", mat.name, p.r, p.g, p.b));
        }
    }
    for (i, p) in mesh.pos.iter().enumerate() {
        s.push_str(&format!("vert {i} {} {} {}\n", p.x, p.y, p.z));
    }
    for (i, f) in mesh.faces.iter().enumerate() {
        s.push_str(&format!("face {i}"));
        if version == 2 {
            s.push_str(&format!(" {}", mats[i].name));
        }
        for v in f {
            s.push_str(&format!(" {v}"));
        }
        s.push('\n');
    }
    s
}

fn all_plain(mesh: &Mesh) -> bool {
    mesh.materials.len() == mesh.faces.len() && mesh.materials.iter().all(|m| m.is_plain())
}

fn face_materials(mesh: &Mesh) -> Vec<FaceMaterial> {
    (0..mesh.faces.len())
        .map(|i| {
            mesh.materials
                .get(i)
                .cloned()
                .unwrap_or_else(FaceMaterial::plain)
        })
        .collect()
}

pub fn parse_mesh(text: &str) -> Result<Mesh, String> {
    if !text.ends_with('\n') {
        return Err("file must end with a newline".into());
    }
    if text.contains('\r') {
        return Err("carriage returns are not allowed".into());
    }
    let mut lines = text.lines();
    let header = lines.next().ok_or("empty file")?;
    let version = match header {
        "bsm 1" => 1,
        "bsm 2" => 2,
        other => {
            return Err(format!(
                "unknown mesh version `{other}`: this parser reads bsm 1 and bsm 2"
            ));
        }
    };
    let mut library: Vec<FaceMaterial> = Vec::new();
    let mut pos = Vec::new();
    let mut faces = Vec::new();
    let mut materials = Vec::new();
    let mut verts_started = false;
    let mut faces_started = false;
    for (n, line) in lines.enumerate() {
        let line_no = n + 2;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with(' ')
            || line.ends_with(' ')
            || line.contains("  ")
            || line.contains('\t')
        {
            return Err(format!("line {line_no}: bad spacing"));
        }
        let tok: Vec<&str> = line.split(' ').collect();
        match tok.first().copied() {
            Some("material") => {
                if version == 1 {
                    return Err(format!(
                        "line {line_no}: `material` needs bsm 2: this file is bsm 1"
                    ));
                }
                if verts_started {
                    return Err(format!("line {line_no}: material after a vert"));
                }
                if tok.len() != 5 {
                    return Err(format!(
                        "line {line_no}: a material is `material <name> <r> <g> <b>`"
                    ));
                }
                if library.len() >= MAX_FACES {
                    return Err(format!("too many materials: at most {MAX_FACES}"));
                }
                let mat = FaceMaterial::new(
                    tok[1],
                    Paint::new(
                        parse_finite(tok[2], line_no)?,
                        parse_finite(tok[3], line_no)?,
                        parse_finite(tok[4], line_no)?,
                    )?,
                )
                .map_err(|e| format!("line {line_no}: {e}"))?;
                if library.iter().any(|m| m.name == mat.name) {
                    return Err(format!("line {line_no}: duplicate material `{}`", mat.name));
                }
                library.push(mat);
            }
            Some("vert") => {
                if faces_started {
                    return Err(format!("line {line_no}: vert after a face"));
                }
                verts_started = true;
                if tok.len() != 5 {
                    return Err(format!("line {line_no}: a vert is `vert <i> <x> <y> <z>`"));
                }
                let i = parse_index(tok[1], line_no)?;
                if i != pos.len() {
                    return Err(format!("line {line_no}: expected vert {}", pos.len()));
                }
                if pos.len() >= MAX_VERTS {
                    return Err(format!("too many verts: at most {MAX_VERTS}"));
                }
                pos.push(Vec3::new(
                    parse_finite(tok[2], line_no)?,
                    parse_finite(tok[3], line_no)?,
                    parse_finite(tok[4], line_no)?,
                ));
            }
            Some("face") => {
                faces_started = true;
                if version == 2 && tok.len() < 6 {
                    return Err(format!(
                        "line {line_no}: a face is `face <i> <material> <v> <v> <v> ...`"
                    ));
                }
                if version == 1 && tok.len() < 5 {
                    return Err(format!("line {line_no}: a face needs at least 3 vertices"));
                }
                let i = parse_index(tok[1], line_no)?;
                if i != faces.len() {
                    return Err(format!("line {line_no}: expected face {}", faces.len()));
                }
                if faces.len() >= MAX_FACES {
                    return Err(format!("too many faces: at most {MAX_FACES}"));
                }
                let vert_tokens: &[&str] = if version == 2 {
                    let name = tok[2];
                    let mat = library
                        .iter()
                        .find(|m| m.name == name)
                        .ok_or_else(|| format!("line {line_no}: unknown material `{name}`"))?;
                    materials.push(mat.clone());
                    &tok[3..]
                } else {
                    materials.push(FaceMaterial::plain());
                    &tok[2..]
                };
                if vert_tokens.len() < 3 {
                    return Err(format!("line {line_no}: a face needs at least 3 vertices"));
                }
                let mut face = Vec::with_capacity(vert_tokens.len());
                for t in vert_tokens {
                    let v = parse_index(t, line_no)?;
                    if v >= pos.len() {
                        return Err(format!("line {line_no}: vertex {v} is not declared"));
                    }
                    if face.contains(&(v as u32)) {
                        return Err(format!("line {line_no}: vertex {v} is repeated"));
                    }
                    face.push(v as u32);
                }
                faces.push(face);
            }
            Some(other) => return Err(format!("line {line_no}: unknown keyword `{other}`")),
            None => return Err(format!("line {line_no}: empty")),
        }
    }
    if pos.is_empty() {
        return Err("a mesh needs at least one vert".into());
    }
    if faces.is_empty() {
        return Err("a mesh needs at least one face".into());
    }
    if version == 2 {
        for mat in &library {
            if !materials.iter().any(|m| m.name == mat.name) {
                return Err(format!("material `{}` is not used", mat.name));
            }
        }
    }
    Ok(Mesh {
        pos,
        faces,
        materials,
    })
}

fn material_name_ok(name: &str) -> bool {
    let mut cs = name.chars();
    match cs.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_index(tok: &str, line: usize) -> Result<usize, String> {
    if tok.starts_with('+') || tok.starts_with('-') || (tok.len() > 1 && tok.starts_with('0')) {
        return Err(format!("line {line}: `{tok}` is not a vertex index"));
    }
    tok.parse::<usize>()
        .map_err(|_| format!("line {line}: `{tok}` is not a vertex index"))
}

fn parse_finite(tok: &str, line: usize) -> Result<f64, String> {
    let v: f64 = tok
        .parse()
        .map_err(|_| format!("line {line}: `{tok}` is not a number"))?;
    if !v.is_finite() {
        return Err(format!("line {line}: `{tok}` is not finite"));
    }
    Ok(v)
}
