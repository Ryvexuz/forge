//! Two-way coupling between a mesh skin and the node-beam solver.
//!
//! [`compile`] turns mesh geometry into nodes, beams and mass on a [`Body`]. The
//! solver steps that body. Its existing plane contact acts on the nodes the skin
//! produced, so a vertex that sticks through a wall is a node the contact rule
//! moves. [`Coupled::pose`] reads the solved node positions back onto the skin.
//!
//! That second direction is not [`crate::mesh::Editor::pose`]. The editor pose
//! parks every vertex on the chassis node it follows, plus the rest offset. A
//! compiled nose is its own node: the beam and the wall move it by a different
//! amount, and the posed skin follows that node.

use crate::format::{Body, BodyBeam, Material, Node};
use crate::mesh::{Editor, Mesh};
use crash_sim_core::vec3::Vec3;
use std::collections::BTreeSet;

/// Where a vertex's mass comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MassFrom {
    /// A chassis vertex keeps the mass in the file. A vertex the edit added copies
    /// the mass of the chassis node it follows. A mesh with no chassis is refused:
    /// there is no mass to copy.
    Inherit,
    /// Each face contributes `area * thickness * density`, shared equally by its
    /// vertices. On a chassis that lump is added to the file mass. On a free mesh,
    /// and on a vertex the edit added, it is the whole mass.
    Panel {
        thickness_m: f64,
        density_kg_m3: f64,
    },
}

/// How to compile one skin.
pub struct Spec<'a> {
    /// The body the skin was built on, when it was built on one. Original vertices
    /// are those chassis nodes, in the same order. `None` compiles a free mesh:
    /// every vertex is a new node.
    pub chassis: Option<&'a Body>,
    pub mass: MassFrom,
    /// Name of the beam material used for every mesh edge the body does not already
    /// contain. It has to name a material on the chassis, or on [`Spec::materials`]
    /// when there is no chassis.
    pub beam_material: &'a str,
    /// Beam materials for a free mesh. Ignored when [`Spec::chassis`] is set, because
    /// that body already carries its materials.
    pub materials: &'a [Material],
}

/// A skin compiled into a body, plus the map from mesh vertex to solver node.
#[derive(Clone, Debug)]
pub struct Coupled {
    pub body: Body,
    /// Index into [`Coupled::body`]'s nodes for each mesh vertex, in vertex order.
    pub vertex_node: Vec<usize>,
}

impl Coupled {
    /// The skin with vertex positions copied from the solver's node positions.
    /// Faces and paint are the rest mesh. `node_pos` is the solver array in body order.
    pub fn pose(&self, rest: &Mesh, node_pos: &[Vec3]) -> Result<Mesh, String> {
        if node_pos.len() != self.body.nodes.len() {
            return Err(format!(
                "the solver has {} nodes and the coupled body has {}",
                node_pos.len(),
                self.body.nodes.len()
            ));
        }
        if rest.pos.len() != self.vertex_node.len() {
            return Err(format!(
                "the mesh has {} vertices and the coupling has {}",
                rest.pos.len(),
                self.vertex_node.len()
            ));
        }
        let mut mesh = rest.clone();
        for (v, &node) in self.vertex_node.iter().enumerate() {
            let p = node_pos.get(node).ok_or_else(|| {
                format!("vertex {v} maps to node {node}, which is not in the solver")
            })?;
            mesh.pos[v] = *p;
        }
        Ok(mesh)
    }
}

/// Build the body the solver steps from the current skin.
pub fn compile(editor: &Editor, spec: &Spec<'_>) -> Result<Coupled, String> {
    match spec.mass {
        MassFrom::Panel {
            thickness_m,
            density_kg_m3,
        } => {
            if !(thickness_m.is_finite() && thickness_m > 0.0) {
                return Err(format!(
                    "panel thickness {thickness_m} m must be a finite number > 0"
                ));
            }
            if !(density_kg_m3.is_finite() && density_kg_m3 > 0.0) {
                return Err(format!(
                    "panel density {density_kg_m3} kg/m³ must be a finite number > 0"
                ));
            }
        }
        MassFrom::Inherit => {}
    }
    let mesh = editor.mesh();
    if mesh.pos.is_empty() || mesh.faces.is_empty() {
        return Err("a skin needs vertices and faces".into());
    }
    for (i, p) in mesh.pos.iter().enumerate() {
        if !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()) {
            return Err(format!("vertex {i} is not finite"));
        }
    }

    let mut body = match spec.chassis {
        Some(chassis) => chassis.clone(),
        None => Body {
            materials: spec.materials.to_vec(),
            solids: Vec::new(),
            nodes: Vec::new(),
            beams: Vec::new(),
            tets: Vec::new(),
            groups: Vec::new(),
            velocities: Vec::new(),
            wheels: Vec::new(),
            suspensions: Vec::new(),
            tyres: Vec::new(),
            controls: None,
            planes: Vec::new(),
            welds: Vec::new(),
            cuts: Vec::new(),
            seams: Vec::new(),
            voronoi: None,
        },
    };
    let material = body
        .materials
        .iter()
        .find(|m| m.name == spec.beam_material)
        .ok_or_else(|| format!("unknown beam material `{}`", spec.beam_material))?
        .clone();
    if !(material.stiffness.is_finite() && material.stiffness > 0.0) {
        return Err(format!(
            "beam material `{}` stiffness {} must be > 0",
            material.name, material.stiffness
        ));
    }
    if !(material.damping.is_finite() && material.damping >= 0.0) {
        return Err(format!(
            "beam material `{}` damping {} must be >= 0",
            material.name, material.damping
        ));
    }

    let n_chassis = spec.chassis.map(|c| c.nodes.len()).unwrap_or(0);
    let mut vertex_node = vec![usize::MAX; mesh.pos.len()];
    let mut is_chassis = vec![false; mesh.pos.len()];
    for v in 0..mesh.pos.len() {
        let (follow, _) = editor
            .follow(v)
            .ok_or_else(|| format!("vertex {v} has no source node"))?;
        if spec.chassis.is_some() && follow as usize >= n_chassis {
            return Err(format!(
                "vertex {v} follows node {follow}, and the chassis has {n_chassis} nodes"
            ));
        }
        if spec.chassis.is_some() && v == follow as usize {
            body.nodes[v].pos = mesh.pos[v];
            vertex_node[v] = v;
            is_chassis[v] = true;
        }
    }

    let mut last_id: Option<u32> = body.nodes.iter().map(|n| n.id).max();
    for v in 0..mesh.pos.len() {
        if vertex_node[v] != usize::MAX {
            continue;
        }
        let (follow, _) = editor
            .follow(v)
            .ok_or_else(|| format!("vertex {v} has no source node"))?;
        let mass = match spec.mass {
            MassFrom::Inherit => {
                let chassis = spec.chassis.ok_or_else(|| {
                    format!("vertex {v} has no chassis mass to inherit: use a panel mass")
                })?;
                chassis
                    .nodes
                    .get(follow as usize)
                    .map(|n| n.mass)
                    .ok_or_else(|| format!("vertex {v} follows a missing node {follow}"))?
            }
            MassFrom::Panel { .. } => 0.0,
        };
        let id = match last_id {
            Some(prev) => prev
                .checked_add(1)
                .ok_or_else(|| "a skin node id does not fit in u32".to_string())?,
            None => 0,
        };
        last_id = Some(id);
        if let Some(chassis) = spec.chassis {
            let src_id = chassis.nodes[follow as usize].id;
            for group in &mut body.groups {
                if group.nodes.contains(&src_id) {
                    group.nodes.push(id);
                }
            }
        }
        body.nodes.push(Node {
            id,
            pos: mesh.pos[v],
            mass,
        });
        vertex_node[v] = body.nodes.len() - 1;
    }
    if vertex_node.contains(&usize::MAX) {
        return Err("a vertex was not given a node".into());
    }

    if let MassFrom::Panel {
        thickness_m,
        density_kg_m3,
    } = spec.mass
    {
        let mut extra = vec![0.0; body.nodes.len()];
        for (fi, face) in mesh.faces.iter().enumerate() {
            let area = mesh
                .face_area(fi)
                .ok_or_else(|| format!("face {fi} names a missing vertex"))?;
            if area == 0.0 {
                continue;
            }
            let share = area * thickness_m * density_kg_m3 / face.len() as f64;
            for &vert in face {
                extra[vertex_node[vert as usize]] += share;
            }
        }
        for (v, &node) in vertex_node.iter().enumerate() {
            if is_chassis[v] {
                body.nodes[node].mass += extra[node];
            } else {
                body.nodes[node].mass = extra[node];
            }
        }
    }

    for (i, node) in body.nodes.iter().enumerate() {
        if !(node.mass.is_finite() && node.mass > 0.0) {
            return Err(format!(
                "node {i} mass {} kg must be a finite number > 0",
                node.mass
            ));
        }
    }

    let mut have: BTreeSet<(u32, u32)> = body.beams.iter().map(|b| ordered(b.a, b.b)).collect();
    for face in &mesh.faces {
        for e in 0..face.len() {
            let ia = face[e] as usize;
            let ib = face[(e + 1) % face.len()] as usize;
            if ia >= mesh.pos.len() || ib >= mesh.pos.len() {
                return Err("a face names a missing vertex".into());
            }
            let ida = body.nodes[vertex_node[ia]].id;
            let idb = body.nodes[vertex_node[ib]].id;
            if ida == idb || !have.insert(ordered(ida, idb)) {
                continue;
            }
            let rest = (mesh.pos[ia] - mesh.pos[ib]).length();
            if !(rest.is_finite() && rest > 0.0) {
                return Err(format!(
                    "edge {ida} {idb} has length {rest}, which must be > 0"
                ));
            }
            body.beams.push(BodyBeam {
                a: ida,
                b: idb,
                material: spec.beam_material.to_string(),
                rest,
            });
        }
    }

    Ok(Coupled { body, vertex_node })
}

fn ordered(a: u32, b: u32) -> (u32, u32) {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
}
