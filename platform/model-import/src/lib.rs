//! Models from other programs, made into the GLB files that games here use.
//!
//! [`convert`] reads FBX (binary and text, from version 3.0 on) and OBJ with its materials. Shapes, skeletons,
//! face shapes, movements and materials with their pictures come along, in metres and with Y up. Figures look towards
//! -Z, as games here expect. [`Converted::notes`] says in plain words what was not there or had to change.
//!
//! [`turned`] does the last of that for glTF files, which games read as they are otherwise.
//!
//! [`build`] makes models out of simple shapes instead: walls, roofs, posts.
//!
//! [ufbx](https://github.com/ufbx/ufbx) reads the files. It is built in, and has no parts under a licence with conditions.

pub mod build;
mod facing;
mod glb;
mod gltf;
mod material;
mod movement;
mod picture;
mod shape;

pub use gltf::{is_gltf, one_file, turned};

use std::path::Path;

/// The endings of files that [`convert`] reads.
pub const ENDINGS: [&str; 2] = ["fbx", "obj"];

/// Whether [`convert`] reads files with the name of this one.
#[must_use]
pub fn reads(path: &Path) -> bool {
    let ending = path.extension().and_then(|it| it.to_str());
    ending.is_some_and(|it| ENDINGS.iter().any(|known| it.eq_ignore_ascii_case(known)))
}

/// What to do with a file on the way.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Pictures get no larger than this along their longer side.
    pub picture_side: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self { picture_side: 4096 }
    }
}

/// A model that was read, and what it has.
#[derive(Clone, Debug, Default)]
pub struct Converted {
    pub glb: Vec<u8>,
    pub triangles: usize,
    pub joints: usize,
    pub materials: usize,
    /// Names of the movements.
    pub movements: Vec<String>,
    /// What was missing or is different now, in plain words.
    pub notes: Vec<String>,
}

/// Reads a model, with the pictures that it names. They may be in the file, where the file says, or in a folder
/// near it.
pub fn convert(path: &Path, options: &Options) -> Result<Converted, String> {
    let name = path
        .to_str()
        .ok_or("the name of the file is not valid Unicode")?;
    let mut scene = load(name, opts())?;
    if let Some(target_axes) = facing::axes(&scene) {
        let turned = ufbx::LoadOpts {
            target_axes,
            ..opts()
        };
        scene = load(name, turned)?;
    }
    let mut out = glb::File::default();
    let mut notes = warnings(&scene);
    let nodes = shape::Nodes::new(&scene);
    let mut materials = material::Materials::new(&scene, path, options);
    let shapes = shape::add(&scene, &nodes, &mut materials, &mut out, &mut notes);
    materials.write(&mut out, &mut notes);
    let movements = movement::add(
        &scene,
        &nodes,
        &shapes,
        &mut out,
        &mut notes,
        file_name(path),
    )?;
    if shapes.triangles == 0 && movements.is_empty() {
        return Err(
            "there is nothing in it that games can use: no surfaces and no movements".to_owned(),
        );
    }
    Ok(Converted {
        triangles: shapes.triangles,
        joints: shapes.joints,
        materials: out.count("materials"),
        movements,
        notes,
        glb: out.finish(path)?,
    })
}

fn load(name: &str, opts: ufbx::LoadOpts<'_>) -> Result<ufbx::SceneRoot, String> {
    ufbx::load_file(name, opts).map_err(|error| {
        let info = error.info();
        let more = if info.is_empty() {
            String::new()
        } else {
            format!(" ({info})")
        };
        format!("{}{more}", error.description)
    })
}

/// Its name without the ending. Some programs add one of their own before it.
fn file_name(path: &Path) -> &str {
    let stem = path
        .file_stem()
        .and_then(|it| it.to_str())
        .unwrap_or_default();
    let short = [".max", ".ma", ".mb", ".blend"]
        .iter()
        .find_map(|it| stem.strip_suffix(it))
        .unwrap_or(stem);
    if short.is_empty() { "movement" } else { short }
}

/// What the reader had to pass over. What concerns pictures is told where they are looked for.
fn warnings(scene: &ufbx::Scene) -> Vec<String> {
    use ufbx::WarningType as Kind;
    let quiet = |kind| {
        let known = [
            Kind::MissingExternalFile,
            Kind::ImplicitMtl,
            Kind::BadVertexWAttribute,
            Kind::DuplicateConnection,
        ];
        known.contains(&kind)
    };
    let all = scene.metadata.warnings.iter().filter(|it| !quiet(it.type_));
    all.map(|it| {
        format!(
            "the file has a fault: {} ({} times)",
            it.description,
            it.count.max(1)
        )
    })
    .collect()
}

fn opts<'a>() -> ufbx::LoadOpts<'a> {
    ufbx::LoadOpts {
        target_axes: ufbx::CoordinateAxes::right_handed_y_up(),
        target_unit_meters: 1.0,
        obj_unit_meters: 1.0,
        // So that every node and joint is in metres, and none carries a turn or a size for all the others.
        space_conversion: ufbx::SpaceConversion::ModifyGeometry,
        geometry_transform_handling: ufbx::GeometryTransformHandling::ModifyGeometry,
        inherit_mode_handling: ufbx::InheritModeHandling::Compensate,
        generate_missing_normals: true,
        normalize_normals: true,
        clean_skin_weights: true,
        ignore_missing_external_files: true,
        load_external_files: true,
        obj_search_mtl_by_filename: true,
        ..Default::default()
    }
}
