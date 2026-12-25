//! A breakable object cut ahead of time, as a file: its pieces with their
//! meshes, masses and hulls, the bonds between them, the material and what is
//! fixed. Loading it does no cutting.

use crate::bytes::{LoadError, Reader, Writer};
use crate::fracture::{Bond, Fractured, Piece};
use crate::mass_props::MassProps;
use crate::material::{Breakable, Material};
use crate::mesh::{Mesh, RepairReport};
use foundation::vec::Vec3;
use game_physics::{Layer, Shape};
use std::collections::BTreeSet;

const MAGIC: &[u8; 8] = b"BSBREAK\0";
/// The only version there is. A change to the layout takes the next number.
const VERSION: u32 = 1;

const MAX_BYTES: usize = 256 << 20;
const MAX_PIECES: usize = 1 << 16;
const MAX_BONDS: usize = 1 << 20;
const MAX_LEVEL: usize = 16;
const MAX_HULL_POINTS: usize = 256;

impl Breakable {
    /// The whole object as a file's bytes. The same object gives the same
    /// bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new(MAGIC, VERSION);
        let m = &self.material;
        w.size(m.strength.len());
        m.strength.iter().for_each(|&s| w.f32(s));
        for v in [
            m.tension,
            m.shear,
            m.reach,
            m.threshold,
            m.friction,
            m.bounce,
        ] {
            w.f32(v);
        }
        w.u8(m.layer.0);
        let repair = self.shape.repair;
        for n in [
            repair.holes_filled,
            repair.triangles_flipped,
            repair.triangles_dropped,
        ] {
            w.size(n);
        }
        w.size(self.shape.pieces.len());
        for (piece, &anchored) in self.shape.pieces.iter().zip(&self.anchored) {
            w.u32(piece.parent.map_or(u32::MAX, |p| p as u32));
            w.u8(anchored.into());
            write_mesh(&mut w, &piece.mesh);
            write_mass(&mut w, &piece.mass);
            w.size(piece.hulls.len());
            for hull in &piece.hulls {
                w.u16(hull.len() as u16);
                hull.iter().for_each(|&p| w.vec3(p));
            }
        }
        w.size(self.shape.bonds.len());
        for bond in &self.shape.bonds {
            w.size(bond.a);
            w.size(bond.b);
            w.f64(bond.area);
            w.dvec3(bond.centre);
            w.dvec3(bond.normal);
            w.u8(bond.level as u8);
        }
        w.0
    }

    /// Reads what [`Breakable::to_bytes`] wrote. The data may come from
    /// anyone: all of it is checked, memory set aside stays in proportion to
    /// its length, and what is accepted can be added to a world and broken.
    pub fn from_bytes(bytes: &[u8]) -> Result<Breakable, LoadError> {
        let mut r = Reader::new(bytes, MAGIC, VERSION, MAX_BYTES)?;
        let material = read_material(&mut r)?;
        let repair = RepairReport {
            holes_filled: r.u32()? as usize,
            triangles_flipped: r.u32()? as usize,
            triangles_dropped: r.u32()? as usize,
        };
        // A piece is at least its links, mesh counts and masses.
        let count = r.count(256, MAX_PIECES, "pieces")?;
        if count == 0 {
            return Err(LoadError::Invalid("piece count"));
        }
        let mut pieces: Vec<Piece> = Vec::with_capacity(count);
        let mut anchored = Vec::with_capacity(count);
        for i in 0..count {
            let parent = match r.u32()? {
                u32::MAX if i == 0 => None,
                p if (p as usize) < i => Some(p as usize),
                _ => return Err(LoadError::Invalid("parent")),
            };
            let level = parent.map_or(0, |p| pieces[p].level + 1);
            if level > MAX_LEVEL {
                return Err(LoadError::TooLarge("levels"));
            }
            anchored.push(r.flag()?);
            let mesh = read_mesh(&mut r)?;
            let mass = read_mass(&mut r)?;
            let hulls = read_hulls(&mut r)?;
            if let Some(p) = parent {
                pieces[p].children.push(i);
            }
            pieces.push(Piece {
                parent,
                children: Vec::new(),
                level,
                mesh,
                mass,
                hulls,
            });
        }
        let bonds = read_bonds(&mut r, &pieces)?;
        r.end()?;
        Ok(Breakable {
            shape: Fractured {
                pieces,
                bonds,
                repair,
            },
            material,
            anchored,
        })
    }
}

fn write_mesh(w: &mut Writer, mesh: &Mesh) {
    w.size(mesh.positions.len());
    w.u8((!mesh.normals.is_empty()).into());
    w.u8((!mesh.uvs.is_empty()).into());
    mesh.positions.iter().for_each(|&p| w.vec3(p));
    mesh.normals.iter().for_each(|&n| w.vec3(n));
    for uv in &mesh.uvs {
        w.f32(uv[0]);
        w.f32(uv[1]);
    }
    w.size(mesh.triangles.len());
    w.u8((!mesh.materials.is_empty()).into());
    mesh.triangles.iter().flatten().for_each(|&i| w.u32(i));
    mesh.materials.iter().for_each(|&m| w.u32(m));
}

fn read_mesh(r: &mut Reader) -> Result<Mesh, LoadError> {
    let vertices = r.count(12, MAX_BYTES / 12, "vertices")?;
    let (normals, uvs) = (r.flag()?, r.flag()?);
    let mut mesh = Mesh::default();
    mesh.positions.reserve(vertices);
    for _ in 0..vertices {
        mesh.positions.push(r.vec3()?);
    }
    if normals {
        for _ in 0..vertices {
            mesh.normals.push(r.vec3()?);
        }
    }
    if uvs {
        for _ in 0..vertices {
            mesh.uvs.push([r.f32()?, r.f32()?]);
        }
    }
    let triangles = r.count(12, MAX_BYTES / 12, "triangles")?;
    let materials = r.flag()?;
    mesh.triangles.reserve(triangles);
    for _ in 0..triangles {
        let mut corner = || r.index(vertices, "triangle");
        mesh.triangles
            .push([corner()? as u32, corner()? as u32, corner()? as u32]);
    }
    if materials {
        for _ in 0..triangles {
            mesh.materials.push(r.u32()?);
        }
    }
    Ok(mesh)
}

fn write_mass(w: &mut Writer, mass: &MassProps) {
    w.f64(mass.volume);
    w.f64(mass.mass);
    let rows = [mass.centroid, mass.principal_moments];
    rows.iter()
        .chain(&mass.inertia_about_centroid)
        .chain(&mass.principal_axes)
        .flatten()
        .for_each(|&v| w.f64(v));
}

fn read_mass(r: &mut Reader) -> Result<MassProps, LoadError> {
    let (volume, mass) = (r.f64()?, r.f64()?);
    let mut row = || -> Result<[f64; 3], LoadError> { Ok([r.f64()?, r.f64()?, r.f64()?]) };
    let (centroid, principal_moments) = (row()?, row()?);
    let inertia_about_centroid = [row()?, row()?, row()?];
    let principal_axes = [row()?, row()?, row()?];
    // Physics works in single precision, where these must stay above nothing.
    let weighs = |v: f64| (1.0e-30..=1.0e30).contains(&v);
    if !(weighs(volume) && weighs(mass)) {
        return Err(LoadError::Invalid("mass"));
    }
    if centroid.iter().any(|c| c.abs() > 1.0e6) {
        return Err(LoadError::Invalid("centre of mass"));
    }
    if principal_moments.iter().any(|&m| m < 0.0) {
        return Err(LoadError::Invalid("moment of inertia"));
    }
    let column = |j: usize| foundation::vec::DVec3::from_array(principal_axes.map(|row| row[j]));
    let [a, b, c] = [column(0), column(1), column(2)];
    let square = [a, b, c].iter().all(|v| (v.dot(*v) - 1.0).abs() < 1e-3)
        && [a.dot(b), b.dot(c), c.dot(a)]
            .iter()
            .all(|d| d.abs() < 1e-3);
    if !(square && a.cross(b).dot(c) > 0.0) {
        return Err(LoadError::Invalid("inertia axes"));
    }
    Ok(MassProps {
        volume,
        mass,
        centroid,
        inertia_about_centroid,
        principal_moments,
        principal_axes,
    })
}

fn read_hulls(r: &mut Reader) -> Result<Vec<Vec<Vec3>>, LoadError> {
    let count = r.count(2 + 12 * 4, MAX_BYTES / 50, "hulls")?;
    if count == 0 {
        return Err(LoadError::Invalid("hull count"));
    }
    let mut hulls = Vec::with_capacity(count);
    for _ in 0..count {
        let points = usize::from(r.u16()?);
        if !(4..=MAX_HULL_POINTS).contains(&points) {
            return Err(LoadError::Invalid("hull size"));
        }
        let hull = (0..points)
            .map(|_| r.vec3())
            .collect::<Result<Vec<_>, _>>()?;
        // Building it now means that adding it to a world cannot fail later.
        // The library that does so asserts on some degenerate input.
        let shape = Shape::ConvexHull(hull);
        let usable = std::panic::catch_unwind(|| shape.is_usable()).unwrap_or(false);
        match shape {
            Shape::ConvexHull(hull) if usable => hulls.push(hull),
            _ => return Err(LoadError::Invalid("hull")),
        }
    }
    Ok(hulls)
}

fn read_material(r: &mut Reader) -> Result<Material, LoadError> {
    let levels = r.count(4, MAX_LEVEL, "strengths")?;
    let strength = (0..levels)
        .map(|_| r.number())
        .collect::<Result<Vec<_>, _>>()?;
    let (tension, shear, reach) = (r.number()?, r.number()?, r.number()?);
    let (threshold, friction, bounce) = (r.number()?, r.number()?, r.number()?);
    let layer = r.u8()?;
    let positive = |v: f32| v > 0.0;
    let ordinary = |v: f32| v >= 0.0 && v.is_finite();
    let ok = !strength.is_empty()
        && strength.iter().all(|&s| positive(s) && s.is_finite())
        && positive(tension)
        && positive(shear)
        && positive(reach)
        && reach.is_finite()
        && threshold >= 0.0
        && ordinary(friction)
        && ordinary(bounce)
        && layer < 32;
    if !ok {
        return Err(LoadError::Invalid("material"));
    }
    Ok(Material {
        strength,
        tension,
        shear,
        reach,
        threshold,
        friction,
        bounce,
        layer: Layer(layer),
    })
}

fn read_bonds(r: &mut Reader, pieces: &[Piece]) -> Result<Vec<Bond>, LoadError> {
    let count = r.count(4 + 4 + 8 + 24 + 24 + 1, MAX_BONDS, "bonds")?;
    let mut bonds = Vec::with_capacity(count);
    let mut pairs = BTreeSet::new();
    for _ in 0..count {
        let a = r.index(pieces.len(), "bond")?;
        let b = r.index(pieces.len(), "bond")?;
        let (area, centre, normal) = (r.f64()?, r.dvec3()?, r.dvec3()?);
        let level = usize::from(r.u8()?);
        let leaves = pieces[a].children.is_empty() && pieces[b].children.is_empty();
        let ok = a != b
            && leaves
            && pairs.insert((a.min(b), a.max(b)))
            && area > 1.0e-30
            && centre.to_array().iter().all(|c| c.abs() <= 1.0e6)
            && (normal.length() - 1.0).abs() < 1e-3
            && (1..=MAX_LEVEL).contains(&level);
        if !ok {
            return Err(LoadError::Invalid("bond"));
        }
        bonds.push(Bond {
            a,
            b,
            area,
            centre,
            normal,
            level,
        });
    }
    Ok(bonds)
}
