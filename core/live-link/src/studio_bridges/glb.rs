//! Coverage of the primary primitive. Counts refer to declarations in the
//! document, without traversing a scene, instancing meshes or opening URIs.
use std::collections::BTreeMap;

use foundation::json::JsonValue as Value;

type Object = BTreeMap<String, Value>;

/// What the primary triangle import can display from a GLB. Geometry is in
/// original mesh-local glTF coordinates (metres). Node placement, including
/// inherited transforms, is never baked into this mesh.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlbImportReport {
    pub meshes: usize,
    pub primitives: usize,
    pub non_triangle_primitives: usize,
    pub nodes: usize,
    /// Nodes directly referencing mesh 0 across all scenes, including unused nodes.
    pub primary_instances: usize,
    /// Number of nodes with a non-identity local transform, including parents.
    pub transformed_nodes: usize,
    /// Local transforms that reverse orientation.
    pub mirrored_nodes: usize,
    /// Attributes ignored on the displayed primitive.
    pub omitted_attributes: Vec<String>,
    pub color_alpha_omitted: bool,
    pub computed_normals: bool,
    pub default_colors: bool,
    pub materials: usize,
    pub textures: usize,
    pub images: usize,
    pub external_images: usize,
    pub external_buffers: usize,
    pub skins: usize,
    pub animations: usize,
    pub morph_targets: usize,
    pub extensions: usize,
    pub extra_chunks: usize,
}

fn items<'a>(obj: &'a Object, key: &str) -> Result<&'a [Value], String> {
    obj.get(key).map_or(Ok(&[]), |value| {
        value
            .as_array()
            .ok_or_else(|| format!("GLB {key} must be an array"))
    })
}

pub(super) fn integer(obj: &Object, key: &str) -> Result<Option<usize>, String> {
    obj.get(key)
        .map(|value| {
            value
                .as_usize()
                .ok_or_else(|| format!("GLB {key} must be an unsigned integer"))
        })
        .transpose()
}

/// The declared buffer may exclude up to three padding bytes. Never interpret
/// padding or bytes from a different buffer as part of a vertex.
pub(super) fn embedded_buffer<'a>(root: &Object, bin: &'a [u8]) -> Result<&'a [u8], String> {
    let buffer = items(root, "buffers")?
        .first()
        .and_then(Value::as_object)
        .ok_or("GLB missing embedded buffer 0")?;
    if buffer.contains_key("uri") {
        return Err("GLB buffer 0 is external to the BIN chunk".into());
    }
    let len = integer(buffer, "byteLength")?.ok_or("GLB buffer 0 missing byteLength")?;
    if len > bin.len() || bin.len() - len > 3 {
        return Err("GLB buffer byteLength does not match BIN chunk".into());
    }
    Ok(&bin[..len])
}

fn vector<const N: usize>(
    node: &Object,
    field: &str,
    default: [f64; N],
) -> Result<[f64; N], String> {
    let Some(values) = node.get(field) else {
        return Ok(default);
    };
    let bad = || format!("GLB node {field} needs {N} finite numbers");
    let values = values.as_array().filter(|v| v.len() == N).ok_or_else(bad)?;
    let mut out = default;
    for (val, slot) in values.iter().zip(&mut out) {
        *slot = val
            .as_f64()
            .filter(|n| (*n as f32).is_finite())
            .ok_or_else(bad)?;
    }
    Ok(out)
}

fn transform(node: &Object) -> Result<(bool, bool), String> {
    if node.contains_key("matrix") {
        if ["translation", "rotation", "scale"]
            .iter()
            .any(|k| node.contains_key(*k))
        {
            return Err("GLB node has both matrix and TRS transforms".into());
        }
        let identity = [
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
        ];
        let m = vector(node, "matrix", identity)?;
        let determinant = m[0] * (m[5] * m[10] - m[9] * m[6]) - m[4] * (m[1] * m[10] - m[9] * m[2])
            + m[8] * (m[1] * m[6] - m[5] * m[2]);
        return Ok((m != identity, determinant < 0.));
    }
    let offset = vector(node, "translation", [0.; 3])?;
    let scale = vector(node, "scale", [1.; 3])?;
    let [x, y, z, w] = vector(node, "rotation", [0., 0., 0., 1.])?;
    let rotated = [x, y, z] != [0.; 3] || w.abs() != 1.;
    Ok((
        offset != [0.; 3] || scale != [1.; 3] || rotated,
        scale.iter().product::<f64>() < 0.,
    ))
}

impl GlbImportReport {
    pub(super) fn inspect(
        root: &Object,
        meshes: &[Value],
        primary: &Object,
        attrs: &Object,
        extra_chunks: usize,
    ) -> Result<Self, String> {
        if integer(primary, "mode")?.unwrap_or(4) != 4 {
            return Err("GLB primary primitive mode must be TRIANGLES (4)".into());
        }
        let nodes = items(root, "nodes")?;
        let images = items(root, "images")?;
        let mut report = Self {
            meshes: meshes.len(),
            nodes: nodes.len(),
            omitted_attributes: attrs
                .keys()
                .filter(|key| !matches!(key.as_str(), "POSITION" | "NORMAL" | "COLOR_0"))
                .cloned()
                .collect(),
            computed_normals: !attrs.contains_key("NORMAL"),
            default_colors: !attrs.contains_key("COLOR_0"),
            materials: items(root, "materials")?.len(),
            textures: items(root, "textures")?.len(),
            images: images.len(),
            external_images: images
                .iter()
                .filter(|image| {
                    image
                        .get("uri")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.starts_with("data:"))
                })
                .count(),
            external_buffers: items(root, "buffers")?
                .iter()
                .filter(|buf| buf.get("uri").is_some())
                .count(),
            skins: items(root, "skins")?.len(),
            animations: items(root, "animations")?.len(),
            extensions: items(root, "extensionsUsed")?.len(),
            extra_chunks,
            ..Default::default()
        };
        for mesh in meshes {
            let mesh = mesh.as_object().ok_or("GLB invalid mesh")?;
            for primitive in items(mesh, "primitives")? {
                let object = primitive.as_object().ok_or("GLB invalid primitive")?;
                report.primitives += 1;
                report.non_triangle_primitives +=
                    usize::from(integer(object, "mode")?.unwrap_or(4) != 4);
                report.morph_targets += items(object, "targets")?.len();
            }
        }
        for node in nodes {
            let node = node.as_object().ok_or("GLB invalid node")?;
            let (changed, mirrored) = transform(node)?;
            report.primary_instances += usize::from(integer(node, "mesh")? == Some(0));
            report.transformed_nodes += usize::from(changed);
            report.mirrored_nodes += usize::from(mirrored);
        }
        if let Some(index) = integer(attrs, "COLOR_0")? {
            report.color_alpha_omitted = items(root, "accessors")?
                .get(index)
                .and_then(|v| v.get("type"))
                .and_then(Value::as_str)
                == Some("VEC4");
        }
        Ok(report)
    }
}
