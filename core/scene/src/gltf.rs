//! In-memory glTF 2.0 subset: one scene, one caller-supplied plain-name buffer,
//! triangle meshes with tightly packed FLOAT positions and unsigned indices.
//! Nodes use TRS or a positive-scale, orthogonal affine matrix. Names are checked
//! but not stored; accessor min/max are checked as numbers, not compared to data.
//! All unlisted keys and duplicate keys are refused, including on unused objects.
//! Validation order: JSON, document, asset, buffers, views, accessor fields,
//! meshes/data, nodes, scenes, then the shared hierarchy validator.

use crate::hierarchy::{Hierarchy, HierarchyError, Node};
use crate::json::{self, Value};
use crate::math::{Quat, Vec3};
use crate::scene::{Mesh, Scene};
use crate::transform::Transform;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum GltfError {
    Utf8,
    Json(json::Error),
    Unsupported(String),
    Invalid(String),
    BadIndex {
        kind: &'static str,
        index: usize,
    },
    BadAccessor {
        accessor: usize,
        reason: &'static str,
    },
    OutOfRange(String),
    BufferUri(String),
    BinLength {
        declared: usize,
        actual: usize,
    },
    Skew {
        node: usize,
    },
    Hierarchy(HierarchyError),
}

impl std::fmt::Display for GltfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for GltfError {}

fn invalid(path: &str) -> GltfError {
    GltfError::Invalid(path.into())
}

fn member(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.into()
    } else {
        format!("{path}.{key}")
    }
}

// The only object/field gateway: validate keys before exposing any field lookup.
fn object<'a>(
    value: Option<&'a Value>,
    path: &str,
    allowed: &str,
) -> Result<impl Fn(&str) -> Option<&'a Value>, GltfError> {
    let Some(Value::Object(entries)) = value else {
        return Err(invalid(if path.is_empty() { "document" } else { path }));
    };
    let mut fields = BTreeMap::new();
    for (key, value) in entries {
        if fields.insert(key.as_str(), value).is_some() {
            return Err(invalid(&format!("{} duplicate", member(path, key))));
        }
    }
    for (key, _) in entries {
        if !allowed
            .split_whitespace()
            .any(|allowed| allowed == key.as_str())
        {
            return Err(GltfError::Unsupported(member(path, key)));
        }
    }
    if let Some(name) = fields.get("name") {
        string(Some(name), &member(path, "name"))?;
    }
    Ok(move |key: &str| fields.get(key).copied())
}

fn array<'a>(v: Option<&'a Value>, path: &str) -> Result<&'a [Value], GltfError> {
    match v {
        None => Ok(&[]),
        Some(Value::Array(a)) => Ok(a),
        _ => Err(invalid(path)),
    }
}

fn string<'a>(v: Option<&'a Value>, path: &str) -> Result<&'a str, GltfError> {
    match v {
        Some(Value::String(s)) => Ok(s),
        _ => Err(invalid(path)),
    }
}

// All integer-valued fields, including optional ones, pass through this rule.
fn number(v: Option<&Value>, path: &str) -> Result<usize, GltfError> {
    match v {
        Some(Value::Number(n))
            if n.is_finite() && (0.0..=f64::from(u32::MAX)).contains(n) && n.fract() == 0.0 =>
        {
            Ok(*n as usize)
        }
        _ => Err(invalid(path)),
    }
}

fn optional_number(v: Option<&Value>, path: &str) -> Result<Option<usize>, GltfError> {
    v.map(|v| number(Some(v), path)).transpose()
}

fn floats<const N: usize>(v: Option<&Value>, path: &str) -> Result<[f32; N], GltfError> {
    let a = array(v, path)?;
    if a.len() != N {
        return Err(invalid(path));
    }
    let mut result = [0.0; N];
    for (out, value) in result.iter_mut().zip(a) {
        let Value::Number(n) = value else {
            return Err(invalid(path));
        };
        *out = *n as f32;
        if !out.is_finite() {
            return Err(invalid(path));
        }
    }
    Ok(result)
}

fn index(i: usize, len: usize, kind: &'static str) -> Result<usize, GltfError> {
    if i < len {
        Ok(i)
    } else {
        Err(GltfError::BadIndex { kind, index: i })
    }
}

fn buffers(v: Option<&Value>, uri: &str, bin: &[u8]) -> Result<(), GltfError> {
    if uri.is_empty()
        || uri.len() > 255
        || uri.starts_with('.')
        || uri.contains("..")
        || !uri.ends_with(".bin")
        || !uri
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(GltfError::BufferUri(uri.into()));
    }
    let a = array(v, "buffers")?;
    if a.len() > 1 {
        return Err(GltfError::Unsupported(format!("buffers.len={}", a.len())));
    }
    let mut declared = 0;
    if let Some(v) = a.first() {
        let b = object(Some(v), "buffers[0]", "uri byteLength name")?;
        if b("uri").is_none() {
            return Err(GltfError::Unsupported("buffers[0] without uri".into()));
        }
        let named = string(b("uri"), "buffers[0].uri")?;
        if named != uri {
            return Err(GltfError::BufferUri(named.into()));
        }
        declared = number(b("byteLength"), "buffers[0].byteLength")?;
    }
    if declared != bin.len() {
        return Err(GltfError::BinLength {
            declared,
            actual: bin.len(),
        });
    }
    Ok(())
}

struct View {
    offset: usize,
    length: usize,
    stride: Option<usize>,
}

fn views(v: Option<&Value>, buffer_count: usize, bin: &[u8]) -> Result<Vec<View>, GltfError> {
    let mut result = Vec::new();
    for (i, v) in array(v, "bufferViews")?.iter().enumerate() {
        let p = format!("bufferViews[{i}]");
        let o = object(
            Some(v),
            &p,
            "buffer byteOffset byteLength byteStride target name",
        )?;
        index(
            number(o("buffer"), &member(&p, "buffer"))?,
            buffer_count,
            "buffer",
        )?;
        let offset = optional_number(o("byteOffset"), &member(&p, "byteOffset"))?.unwrap_or(0);
        let length = number(o("byteLength"), &member(&p, "byteLength"))?;
        let stride = optional_number(o("byteStride"), &member(&p, "byteStride"))?;
        if let Some(target) = optional_number(o("target"), &member(&p, "target"))? {
            if !matches!(target, 34962 | 34963) {
                return Err(invalid(&member(&p, "target")));
            }
        }
        if offset.checked_add(length).is_none_or(|end| end > bin.len()) {
            return Err(GltfError::OutOfRange(p));
        }
        result.push(View {
            offset,
            length,
            stride,
        });
    }
    Ok(result)
}

struct Accessor<'a> {
    view: usize,
    offset: usize,
    component: usize,
    count: usize,
    kind: &'a str,
}

fn accessors(v: Option<&Value>) -> Result<Vec<Accessor<'_>>, GltfError> {
    let mut result = Vec::new();
    for (i, v) in array(v, "accessors")?.iter().enumerate() {
        let p = format!("accessors[{i}]");
        let o = object(
            Some(v),
            &p,
            "bufferView byteOffset componentType count type normalized min max name",
        )?;
        if o("bufferView").is_none() {
            return Err(GltfError::Unsupported(format!("{p} without bufferView")));
        }
        let view = number(o("bufferView"), &member(&p, "bufferView"))?;
        let offset = optional_number(o("byteOffset"), &member(&p, "byteOffset"))?.unwrap_or(0);
        let component = number(o("componentType"), &member(&p, "componentType"))?;
        let count = number(o("count"), &member(&p, "count"))?;
        if count == 0 {
            return Err(bad_accessor(i, "count is zero"));
        }
        let kind = string(o("type"), &member(&p, "type"))?;
        match o("normalized") {
            None | Some(Value::Bool(false)) => {}
            Some(Value::Bool(true)) => {
                return Err(GltfError::Unsupported(format!("{p}.normalized=true")));
            }
            _ => return Err(invalid(&member(&p, "normalized"))),
        }
        for key in ["min", "max"] {
            if let Some(v) = o(key) {
                let path = member(&p, key);
                if !array(Some(v), &path)?
                    .iter()
                    .all(|n| matches!(n, Value::Number(n) if n.is_finite()))
                {
                    return Err(invalid(&path));
                }
            }
        }
        result.push(Accessor {
            view,
            offset,
            component,
            count,
            kind,
        });
    }
    Ok(result)
}

fn bad_accessor(accessor: usize, reason: &'static str) -> GltfError {
    GltfError::BadAccessor { accessor, reason }
}

// Check all arithmetic and slice before decoding or allocating from a count.
fn data<'a>(
    i: usize,
    a: &Accessor<'_>,
    views: &[View],
    bin: &'a [u8],
    size: usize,
    component: usize,
) -> Result<&'a [u8], GltfError> {
    let v = &views[index(a.view, views.len(), "bufferView")?];
    let range_error = || GltfError::OutOfRange(format!("accessors[{i}]"));
    let start = v.offset.checked_add(a.offset).ok_or_else(range_error)?;
    if !start.is_multiple_of(component) {
        return Err(bad_accessor(i, "misaligned"));
    }
    if let Some(stride) = v.stride {
        if stride != size {
            return Err(GltfError::Unsupported(format!(
                "bufferViews[{}].byteStride={stride}",
                a.view
            )));
        }
    }
    let length = a.count.checked_mul(size).ok_or_else(range_error)?;
    if a.offset
        .checked_add(length)
        .is_none_or(|end| end > v.length)
    {
        return Err(range_error());
    }
    let end = start.checked_add(length).ok_or_else(range_error)?;
    bin.get(start..end).ok_or_else(range_error)
}

fn meshes(
    v: Option<&Value>,
    accessors: &[Accessor<'_>],
    views: &[View],
    bin: &[u8],
) -> Result<Vec<Mesh>, GltfError> {
    let mut meshes = Vec::new();
    for (i, v) in array(v, "meshes")?.iter().enumerate() {
        let p = format!("meshes[{i}]");
        let m = object(Some(v), &p, "name primitives")?;
        let primitives = array(m("primitives"), &member(&p, "primitives"))?;
        if primitives.len() != 1 {
            return Err(GltfError::Unsupported(format!(
                "{p}.primitives.len={}",
                primitives.len()
            )));
        }
        let p = format!("{p}.primitives[0]");
        let o = object(primitives.first(), &p, "attributes indices mode")?;
        let mode = optional_number(o("mode"), &member(&p, "mode"))?.unwrap_or(4);
        if mode != 4 {
            return Err(GltfError::Unsupported(format!("{p}.mode={mode}")));
        }
        if o("indices").is_none() {
            return Err(GltfError::Unsupported(format!("{p} without indices")));
        }
        if o("attributes").is_none() {
            return Err(invalid(&member(&p, "attributes.POSITION")));
        }
        let attrs = object(o("attributes"), &member(&p, "attributes"), "POSITION")?;
        let pos = number(attrs("POSITION"), &member(&p, "attributes.POSITION"))?;
        let a = &accessors[index(pos, accessors.len(), "accessor")?];
        if a.kind != "VEC3" || a.component != 5126 {
            return Err(bad_accessor(pos, "position accessor must be VEC3 FLOAT"));
        }
        let bytes = data(pos, a, views, bin, 12, 4)?;
        let mut positions = Vec::new();
        for chunk in bytes.as_chunks::<12>().0 {
            let p: [f32; 3] = std::array::from_fn(|k| {
                let j = k * 4;
                f32::from_le_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]])
            });
            if !p.iter().all(|v| v.is_finite()) {
                return Err(bad_accessor(pos, "non-finite position"));
            }
            positions.push(p);
        }
        let idx = number(o("indices"), &member(&p, "indices"))?;
        let a = &accessors[index(idx, accessors.len(), "accessor")?];
        if a.kind != "SCALAR" || !matches!(a.component, 5121 | 5123 | 5125) {
            return Err(bad_accessor(
                idx,
                "index accessor must be SCALAR UNSIGNED_BYTE, UNSIGNED_SHORT or UNSIGNED_INT",
            ));
        }
        if !a.count.is_multiple_of(3) {
            return Err(bad_accessor(idx, "index count not a multiple of 3"));
        }
        let size = match a.component {
            5121 => 1,
            5123 => 2,
            _ => 4,
        };
        let bytes = data(idx, a, views, bin, size, size)?;
        let mut indices = Vec::new();
        for c in bytes.chunks_exact(size) {
            let n = match size {
                1 => u32::from(c[0]),
                2 => u32::from(u16::from_le_bytes([c[0], c[1]])),
                _ => u32::from_le_bytes([c[0], c[1], c[2], c[3]]),
            };
            if u64::from(n) >= positions.len() as u64 {
                return Err(bad_accessor(idx, "index >= vertex count"));
            }
            indices.push(n);
        }
        meshes.push(Mesh { positions, indices });
    }
    Ok(meshes)
}

// Inputs are finite f32. Products of up to three such values, even subnormals,
// fit in f64; this keeps column lengths, dot products and determinant in range.
fn matrix(a: [f32; 16], node: usize) -> Result<Transform, GltfError> {
    let skew = || GltfError::Skew { node };
    if a[3] != 0.0 || a[7] != 0.0 || a[11] != 0.0 || a[15] != 1.0 {
        return Err(skew());
    }
    let mut c = [[0.0_f64; 3]; 3];
    for (i, col) in c.iter_mut().enumerate() {
        for (j, v) in col.iter_mut().enumerate() {
            *v = f64::from(a[i * 4 + j]);
        }
    }
    let dot = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
    let s = c.map(|v| dot(v, v).sqrt());
    if s.contains(&0.0) {
        return Err(skew());
    }
    for i in 0..3 {
        for j in i + 1..3 {
            if dot(c[i], c[j]).abs() > 1e-5 * s[i] * s[j] {
                return Err(skew());
            }
        }
    }
    let det = c[0][0] * (c[1][1] * c[2][2] - c[1][2] * c[2][1])
        - c[1][0] * (c[0][1] * c[2][2] - c[0][2] * c[2][1])
        + c[2][0] * (c[0][1] * c[1][2] - c[0][2] * c[1][1]);
    if det <= 0.0 {
        return Err(skew());
    }
    let scales = s.map(|v| v as f32);
    let path = format!("nodes[{node}].matrix");
    if !scales.iter().all(|v| v.is_finite()) {
        return Err(invalid(&path));
    }
    for (col, length) in c.iter_mut().zip(s) {
        for v in col {
            *v /= length;
        }
    }
    let r = |row: usize, col: usize| c[col][row];
    let candidates = [
        1.0 + r(0, 0) - r(1, 1) - r(2, 2),
        1.0 - r(0, 0) + r(1, 1) - r(2, 2),
        1.0 - r(0, 0) - r(1, 1) + r(2, 2),
        1.0 + r(0, 0) + r(1, 1) + r(2, 2),
    ];
    let mut k = 0;
    for i in 1..4 {
        if candidates[i] > candidates[k] {
            k = i;
        }
    }
    let mut q = [0.0; 4];
    q[k] = candidates[k].sqrt() * 0.5;
    let d = 4.0 * q[k];
    if k == 3 {
        q[0] = (r(2, 1) - r(1, 2)) / d;
        q[1] = (r(0, 2) - r(2, 0)) / d;
        q[2] = (r(1, 0) - r(0, 1)) / d;
    } else {
        let i = (k + 1) % 3;
        let j = (k + 2) % 3;
        q[i] = (r(i, k) + r(k, i)) / d;
        q[j] = (r(j, k) + r(k, j)) / d;
        q[3] = (r(j, i) - r(i, j)) / d;
    }
    let q = q.map(|v| v as f32);
    let rotation = Quat::new(q[0], q[1], q[2], q[3]).ok_or_else(|| invalid(&path))?;
    Ok(Transform {
        translation: Vec3::new(a[12], a[13], a[14]),
        rotation,
        scale: Vec3::new(scales[0], scales[1], scales[2]),
    })
}

fn nodes(v: Option<&Value>, mesh_count: usize) -> Result<Vec<Node>, GltfError> {
    let a = array(v, "nodes")?;
    let mut parents = vec![None; a.len()];
    let mut nodes = Vec::new();
    for (i, v) in a.iter().enumerate() {
        let p = format!("nodes[{i}]");
        let o = object(
            Some(v),
            &p,
            "name children mesh translation rotation scale matrix",
        )?;
        let mesh = optional_number(o("mesh"), &member(&p, "mesh"))?
            .map(|m| index(m, mesh_count, "mesh").map(|m| m as u32))
            .transpose()?;
        let mut transform = Transform::default();
        if o("matrix").is_some() {
            if ["translation", "rotation", "scale"]
                .iter()
                .any(|key| o(key).is_some())
            {
                return Err(invalid(&format!("{p}.matrix with TRS")));
            }
            transform = matrix(floats(o("matrix"), &member(&p, "matrix"))?, i)?;
        } else {
            if let Some(v) = o("translation") {
                let [x, y, z] = floats(Some(v), &member(&p, "translation"))?;
                transform.translation = Vec3::new(x, y, z);
            }
            if let Some(v) = o("rotation") {
                let path = member(&p, "rotation");
                let [x, y, z, w] = floats(Some(v), &path)?;
                transform.rotation = Quat::new(x, y, z, w).ok_or_else(|| invalid(&path))?;
            }
            if let Some(v) = o("scale") {
                let [x, y, z] = floats(Some(v), &member(&p, "scale"))?;
                transform.scale = Vec3::new(x, y, z);
            }
        }
        for (k, child) in array(o("children"), &member(&p, "children"))?
            .iter()
            .enumerate()
        {
            let child = index(
                number(Some(child), &format!("{p}.children[{k}]"))?,
                a.len(),
                "node",
            )?;
            if parents[child].replace(i).is_some() {
                return Err(invalid(&format!("nodes[{child}] has two parents")));
            }
        }
        nodes.push(Node {
            parent: None,
            mesh,
            transform,
        });
    }
    for (node, parent) in nodes.iter_mut().zip(parents) {
        node.parent = parent;
    }
    Ok(nodes)
}

fn scenes(v: Option<&Value>, selected: Option<&Value>, nodes: &[Node]) -> Result<(), GltfError> {
    let a = array(v, "scenes")?;
    if a.len() != 1 {
        return Err(GltfError::Unsupported(format!("scenes.len={}", a.len())));
    }
    index(optional_number(selected, "scene")?.unwrap_or(0), 1, "scene")?;
    let o = object(a.first(), "scenes[0]", "nodes name")?;
    let mut roots = vec![false; nodes.len()];
    for (k, v) in array(o("nodes"), "scenes[0].nodes")?.iter().enumerate() {
        let p = format!("scenes[0].nodes[{k}]");
        let i = index(number(Some(v), &p)?, nodes.len(), "node")?;
        if nodes[i].parent.is_some() {
            return Err(invalid(&format!("{p} has a parent")));
        }
        roots[i] = true;
    }
    for (i, n) in nodes.iter().enumerate() {
        if n.parent.is_none() && !roots[i] {
            return Err(invalid(&format!("nodes[{i}] is a root not in the scene")));
        }
    }
    Ok(())
}

/// `json`: .gltf bytes; `bin_uri`: the plain file name its one buffer must name;
/// `bin`: that buffer. No file or network IO: the caller reads both files.
pub fn import_gltf(json: &[u8], bin_uri: &str, bin: &[u8]) -> Result<Scene, GltfError> {
    let text = std::str::from_utf8(json).map_err(|_| GltfError::Utf8)?;
    let value = json::read(text).map_err(GltfError::Json)?;
    let doc = object(
        Some(&value),
        "",
        "asset scene scenes nodes meshes accessors bufferViews buffers",
    )?;
    let asset = object(
        doc("asset"),
        "asset",
        "version minVersion generator copyright",
    )?;
    for key in ["version", "minVersion"] {
        if key == "version" || asset(key).is_some() {
            let v = string(asset(key), &member("asset", key))?;
            if v != "2.0" {
                return Err(GltfError::Unsupported(format!("asset.{key}={v}")));
            }
        }
    }
    for key in ["generator", "copyright"] {
        if let Some(v) = asset(key) {
            string(Some(v), &member("asset", key))?;
        }
    }
    buffers(doc("buffers"), bin_uri, bin)?;
    let buffer_count = array(doc("buffers"), "buffers")?.len();
    let views = views(doc("bufferViews"), buffer_count, bin)?;
    let accessors = accessors(doc("accessors"))?;
    let meshes = meshes(doc("meshes"), &accessors, &views, bin)?;
    let nodes = nodes(doc("nodes"), meshes.len())?;
    scenes(doc("scenes"), doc("scene"), &nodes)?;
    let scene = Scene {
        hierarchy: Hierarchy { nodes },
        meshes,
        ..Scene::default()
    };
    scene
        .hierarchy
        .world_matrices()
        .map_err(GltfError::Hierarchy)?;
    Ok(scene)
}

// ============================================================================
// Binary glTF 2.0 (`.glb`) / VRM (`.vrm`) artist-asset ingestion
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GlbAlphaMode {
    #[default]
    Opaque,
    Mask,
    Blend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlbTextureInfo {
    pub index: usize,
    pub tex_coord: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbMaterial {
    pub name: Option<String>,
    pub base_color_factor: [f32; 4],
    pub base_color_texture: Option<GlbTextureInfo>,
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub metallic_roughness_texture: Option<GlbTextureInfo>,
    pub normal_texture: Option<GlbTextureInfo>,
    pub normal_scale: f32,
    pub occlusion_texture: Option<GlbTextureInfo>,
    pub occlusion_strength: f32,
    pub emissive_factor: [f32; 3],
    pub emissive_texture: Option<GlbTextureInfo>,
    pub alpha_mode: GlbAlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
}

impl Default for GlbMaterial {
    fn default() -> Self {
        Self {
            name: None,
            base_color_factor: [1.0, 1.0, 1.0, 1.0],
            base_color_texture: None,
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            metallic_roughness_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_factor: [0.0, 0.0, 0.0],
            emissive_texture: None,
            alpha_mode: GlbAlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlbImage {
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub uri: Option<String>,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbPrimitive {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub texcoords: Vec<[f32; 2]>,
    pub tangents: Vec<[f32; 4]>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbMesh {
    pub name: Option<String>,
    pub primitives: Vec<GlbPrimitive>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbNode {
    pub name: Option<String>,
    pub parent: Option<usize>,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
    pub local_matrix: [[f64; 4]; 4],
    pub world_matrix: [[f64; 4]; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct GlbVrmMetadata {
    pub spec_version: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub license_name: Option<String>,
    pub humanoid_bones: BTreeMap<String, usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbDocument {
    pub meshes: Vec<GlbMesh>,
    pub nodes: Vec<GlbNode>,
    pub materials: Vec<GlbMaterial>,
    pub textures: Vec<Option<usize>>,
    pub images: Vec<GlbImage>,
    pub vrm: Option<GlbVrmMetadata>,
}

fn glb_field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Object(entries) = v else {
        return None;
    };
    entries.iter().find(|(k, _)| k == key).map(|(_, val)| val)
}

fn glb_str<'a>(v: Option<&'a Value>) -> Option<&'a str> {
    match v {
        Some(Value::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn glb_usize(v: Option<&Value>, path: &str) -> Result<Option<usize>, GltfError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n))
            if n.is_finite() && *n >= 0.0 && *n <= f64::from(u32::MAX) && n.fract() == 0.0 =>
        {
            Ok(Some(*n as usize))
        }
        _ => Err(invalid(path)),
    }
}

fn glb_f32_array<const N: usize>(v: Option<&Value>, path: &str) -> Result<Option<[f32; N]>, GltfError> {
    let Some(val) = v else {
        return Ok(None);
    };
    let Value::Array(arr) = val else {
        return Err(invalid(path));
    };
    if arr.len() != N {
        return Err(invalid(path));
    }
    let mut out = [0.0_f32; N];
    for (dst, item) in out.iter_mut().zip(arr) {
        let Value::Number(n) = item else {
            return Err(invalid(path));
        };
        let f = *n as f32;
        if !f.is_finite() {
            return Err(invalid(path));
        }
        *dst = f;
    }
    Ok(Some(out))
}

struct GlbView {
    offset: usize,
    length: usize,
    stride: Option<usize>,
}

struct GlbAccessor {
    view: Option<usize>,
    offset: usize,
    component: usize,
    count: usize,
    kind: String,
    normalized: bool,
}

fn glb_component_size(comp: usize) -> Option<usize> {
    match comp {
        5120 | 5121 => Some(1),
        5122 | 5123 => Some(2),
        5125 | 5126 => Some(4),
        _ => None,
    }
}

fn glb_type_lanes(kind: &str) -> Option<usize> {
    match kind {
        "SCALAR" => Some(1),
        "VEC2" => Some(2),
        "VEC3" => Some(3),
        "VEC4" => Some(4),
        "MAT2" => Some(4),
        "MAT3" => Some(9),
        "MAT4" => Some(16),
        _ => None,
    }
}

fn glb_accessor_elem<'a>(
    acc_idx: usize,
    acc: &GlbAccessor,
    views: &[GlbView],
    bin: &'a [u8],
    item: usize,
    comp_size: usize,
    lanes: usize,
) -> Result<Option<&'a [u8]>, GltfError> {
    let Some(view_idx) = acc.view else {
        return Ok(None);
    };
    let view = views
        .get(view_idx)
        .ok_or(GltfError::BadIndex { kind: "bufferView", index: view_idx })?;
    let elem_bytes = comp_size
        .checked_mul(lanes)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    let stride = view.stride.unwrap_or(elem_bytes);
    if stride < elem_bytes {
        return Err(bad_accessor(acc_idx, "byteStride smaller than element"));
    }
    let rel = acc
        .offset
        .checked_add(item.checked_mul(stride).ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    let rel_end = rel
        .checked_add(elem_bytes)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    if rel_end > view.length {
        return Err(GltfError::OutOfRange(format!("accessors[{acc_idx}]")));
    }
    let abs = view
        .offset
        .checked_add(rel)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    let abs_end = abs
        .checked_add(elem_bytes)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    let slice = bin
        .get(abs..abs_end)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    Ok(Some(slice))
}

fn glb_decode_f32(raw: &[u8], comp: usize, normalized: bool) -> f32 {
    match comp {
        5126 => f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
        5121 => {
            let v = f32::from(raw[0]);
            if normalized { v / 255.0 } else { v }
        }
        5120 => {
            let v = f32::from(raw[0] as i8);
            if normalized { (v / 127.0).max(-1.0) } else { v }
        }
        5123 => {
            let v = f32::from(u16::from_le_bytes([raw[0], raw[1]]));
            if normalized { v / 65535.0 } else { v }
        }
        5122 => {
            let v = f32::from(i16::from_le_bytes([raw[0], raw[1]]));
            if normalized { (v / 32767.0).max(-1.0) } else { v }
        }
        5125 => {
            let v = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f64;
            if normalized { (v / f64::from(u32::MAX)) as f32 } else { v as f32 }
        }
        _ => 0.0,
    }
}

fn glb_read_f32_vec<const N: usize>(
    acc_idx: usize,
    accessors: &[GlbAccessor],
    views: &[GlbView],
    bin: &[u8],
) -> Result<Vec<[f32; N]>, GltfError> {
    let acc = accessors
        .get(acc_idx)
        .ok_or(GltfError::BadIndex { kind: "accessor", index: acc_idx })?;
    let lanes = glb_type_lanes(&acc.kind).ok_or_else(|| bad_accessor(acc_idx, "unsupported type"))?;
    let comp_size = glb_component_size(acc.component)
        .ok_or_else(|| bad_accessor(acc_idx, "unsupported componentType"))?;
    if lanes != N {
        return Err(bad_accessor(acc_idx, "unexpected accessor lane count"));
    }
    // Check last element range before reserving `acc.count` items.
    if acc.count > 0 {
        let _ = glb_accessor_elem(acc_idx, acc, views, bin, acc.count - 1, comp_size, lanes)?;
    }
    let mut out = Vec::with_capacity(acc.count);
    for i in 0..acc.count {
        let mut item = [0.0_f32; N];
        if let Some(raw) = glb_accessor_elem(acc_idx, acc, views, bin, i, comp_size, lanes)? {
            for (k, slot) in item.iter_mut().enumerate() {
                let f = glb_decode_f32(&raw[k * comp_size..(k + 1) * comp_size], acc.component, acc.normalized);
                if !f.is_finite() {
                    return Err(bad_accessor(acc_idx, "non-finite attribute value"));
                }
                *slot = f;
            }
        }
        out.push(item);
    }
    Ok(out)
}

fn glb_read_u16_vec4(
    acc_idx: usize,
    accessors: &[GlbAccessor],
    views: &[GlbView],
    bin: &[u8],
) -> Result<Vec<[u16; 4]>, GltfError> {
    let acc = accessors
        .get(acc_idx)
        .ok_or(GltfError::BadIndex { kind: "accessor", index: acc_idx })?;
    let comp_size = glb_component_size(acc.component)
        .ok_or_else(|| bad_accessor(acc_idx, "unsupported JOINTS componentType"))?;
    if acc.kind != "VEC4" {
        return Err(bad_accessor(acc_idx, "JOINTS_0 must be VEC4"));
    }
    if acc.count > 0 {
        let _ = glb_accessor_elem(acc_idx, acc, views, bin, acc.count - 1, comp_size, 4)?;
    }
    let mut out = Vec::with_capacity(acc.count);
    for i in 0..acc.count {
        let mut item = [0_u16; 4];
        if let Some(raw) = glb_accessor_elem(acc_idx, acc, views, bin, i, comp_size, 4)? {
            for (k, slot) in item.iter_mut().enumerate() {
                let s = &raw[k * comp_size..(k + 1) * comp_size];
                *slot = match acc.component {
                    5121 => u16::from(s[0]),
                    5123 => u16::from_le_bytes([s[0], s[1]]),
                    5125 => u32::from_le_bytes([s[0], s[1], s[2], s[3]]).min(u32::from(u16::MAX)) as u16,
                    _ => return Err(bad_accessor(acc_idx, "JOINTS_0 must be integer")),
                };
            }
        }
        out.push(item);
    }
    Ok(out)
}

fn glb_read_indices(
    acc_idx: usize,
    accessors: &[GlbAccessor],
    views: &[GlbView],
    bin: &[u8],
    vert_count: usize,
) -> Result<Vec<u32>, GltfError> {
    let acc = accessors
        .get(acc_idx)
        .ok_or(GltfError::BadIndex { kind: "accessor", index: acc_idx })?;
    if acc.kind != "SCALAR" || !matches!(acc.component, 5121 | 5123 | 5125) {
        return Err(bad_accessor(acc_idx, "index accessor must be unsigned SCALAR"));
    }
    let comp_size = glb_component_size(acc.component).unwrap();
    if acc.count > 0 {
        let _ = glb_accessor_elem(acc_idx, acc, views, bin, acc.count - 1, comp_size, 1)?;
    }
    let mut out = Vec::with_capacity(acc.count);
    for i in 0..acc.count {
        let raw = glb_accessor_elem(acc_idx, acc, views, bin, i, comp_size, 1)?
            .ok_or_else(|| bad_accessor(acc_idx, "indices missing bufferView"))?;
        let idx = match acc.component {
            5121 => u32::from(raw[0]),
            5123 => u32::from(u16::from_le_bytes([raw[0], raw[1]])),
            _ => u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
        };
        if (idx as usize) >= vert_count {
            return Err(bad_accessor(acc_idx, "index >= vertex count"));
        }
        out.push(idx);
    }
    Ok(out)
}

fn glb_trs_to_mat4(t: [f32; 3], r: [f32; 4], s: [f32; 3]) -> [[f64; 4]; 4] {
    let [x, y, z, w] = [f64::from(r[0]), f64::from(r[1]), f64::from(r[2]), f64::from(r[3])];
    let len = (x * x + y * y + z * z + w * w).sqrt();
    let (x, y, z, w) = if len > 1e-12 {
        (x / len, y / len, z / len, w / len)
    } else {
        (0.0, 0.0, 0.0, 1.0)
    };
    let xx = x * x;
    let yy = y * y;
    let zz = z * z;
    let xy = x * y;
    let xz = x * z;
    let yz = y * z;
    let wx = w * x;
    let wy = w * y;
    let wz = w * z;
    let [sx, sy, sz] = [f64::from(s[0]), f64::from(s[1]), f64::from(s[2])];
    [
        [(1.0 - 2.0 * (yy + zz)) * sx, (2.0 * (xy - wz)) * sy, (2.0 * (xz + wy)) * sz, f64::from(t[0])],
        [(2.0 * (xy + wz)) * sx, (1.0 - 2.0 * (xx + zz)) * sy, (2.0 * (yz - wx)) * sz, f64::from(t[1])],
        [(2.0 * (xz - wy)) * sx, (2.0 * (yz + wx)) * sy, (1.0 - 2.0 * (xx + yy)) * sz, f64::from(t[2])],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn glb_mat4_mul(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = [[0.0_f64; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c] + a[r][3] * b[3][c];
        }
    }
    out
}

fn parse_glb_tex_info(v: Option<&Value>, path: &str, tex_count: usize) -> Result<Option<GlbTextureInfo>, GltfError> {
    let Some(obj) = v else {
        return Ok(None);
    };
    let idx = glb_usize(glb_field(obj, "index"), &member(path, "index"))?
        .ok_or_else(|| invalid(&member(path, "index")))?;
    if idx >= tex_count {
        return Err(GltfError::BadIndex { kind: "texture", index: idx });
    }
    let tc = glb_usize(glb_field(obj, "texCoord"), &member(path, "texCoord"))?.unwrap_or(0) as u32;
    Ok(Some(GlbTextureInfo { index: idx, tex_coord: tc }))
}

/// Parses a binary glTF 2.0 (`.glb`) or VRM (`.vrm`) container in-memory with zero external crates.
pub fn import_glb(bytes: &[u8]) -> Result<GlbDocument, GltfError> {
    if bytes.len() < 20 {
        return Err(invalid("glb header truncated"));
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let total_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    if magic != 0x4654_6C67 {
        return Err(invalid("glb magic != glTF"));
    }
    if version != 2 {
        return Err(GltfError::Unsupported(format!("glb version={version}")));
    }
    if total_len > bytes.len() || total_len < 20 {
        return Err(GltfError::OutOfRange("glb total_len".into()));
    }

    let mut offset = 12_usize;
    let mut json_slice: Option<&[u8]> = None;
    let mut bin_slice: &[u8] = &[];
    while offset < total_len {
        if offset + 8 > total_len {
            return Err(GltfError::OutOfRange("glb chunk header".into()));
        }
        let chunk_len = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]);
        offset += 8;
        let end = offset
            .checked_add(chunk_len)
            .filter(|&e| e <= total_len)
            .ok_or_else(|| GltfError::OutOfRange("glb chunk length".into()))?;
        match chunk_type {
            0x4E4F_534A if json_slice.is_none() => json_slice = Some(&bytes[offset..end]),
            0x004E_4942 if bin_slice.is_empty() => bin_slice = &bytes[offset..end],
            _ => {}
        }
        offset = end;
    }

    let json_bytes = json_slice.ok_or_else(|| invalid("glb missing JSON chunk"))?;
    let json_text = std::str::from_utf8(json_bytes).map_err(|_| GltfError::Utf8)?;
    let root = json::read(json_text).map_err(GltfError::Json)?;

    let mut views = Vec::new();
    for (i, v) in array(glb_field(&root, "bufferViews"), "bufferViews")?.iter().enumerate() {
        let p = format!("bufferViews[{i}]");
        let len = glb_usize(glb_field(v, "byteLength"), &member(&p, "byteLength"))?
            .ok_or_else(|| invalid(&member(&p, "byteLength")))?;
        let off = glb_usize(glb_field(v, "byteOffset"), &member(&p, "byteOffset"))?.unwrap_or(0);
        let stride = glb_usize(glb_field(v, "byteStride"), &member(&p, "byteStride"))?;
        if off.checked_add(len).is_none_or(|e| e > bin_slice.len()) {
            return Err(GltfError::OutOfRange(p));
        }
        views.push(GlbView { offset: off, length: len, stride });
    }

    let mut accessors = Vec::new();
    for (i, v) in array(glb_field(&root, "accessors"), "accessors")?.iter().enumerate() {
        let p = format!("accessors[{i}]");
        let view = glb_usize(glb_field(v, "bufferView"), &member(&p, "bufferView"))?;
        let off = glb_usize(glb_field(v, "byteOffset"), &member(&p, "byteOffset"))?.unwrap_or(0);
        let component = glb_usize(glb_field(v, "componentType"), &member(&p, "componentType"))?
            .ok_or_else(|| invalid(&member(&p, "componentType")))?;
        let count = glb_usize(glb_field(v, "count"), &member(&p, "count"))?
            .ok_or_else(|| invalid(&member(&p, "count")))?;
        let kind = glb_str(glb_field(v, "type"))
            .ok_or_else(|| invalid(&member(&p, "type")))?
            .to_owned();
        let normalized = matches!(glb_field(v, "normalized"), Some(Value::Bool(true)));
        accessors.push(GlbAccessor {
            view,
            offset: off,
            component,
            count,
            kind,
            normalized,
        });
    }

    let mut images = Vec::new();
    for (i, v) in array(glb_field(&root, "images"), "images")?.iter().enumerate() {
        let p = format!("images[{i}]");
        let name = glb_str(glb_field(v, "name")).map(str::to_owned);
        let mime_type = glb_str(glb_field(v, "mimeType")).map(str::to_owned);
        let uri = glb_str(glb_field(v, "uri")).map(str::to_owned);
        let data = if let Some(bv) = glb_usize(glb_field(v, "bufferView"), &member(&p, "bufferView"))? {
            let view = views
                .get(bv)
                .ok_or(GltfError::BadIndex { kind: "bufferView", index: bv })?;
            bin_slice[view.offset..view.offset + view.length].to_vec()
        } else {
            Vec::new()
        };
        images.push(GlbImage { name, mime_type, uri, data });
    }

    let mut textures = Vec::new();
    for (i, v) in array(glb_field(&root, "textures"), "textures")?.iter().enumerate() {
        let p = format!("textures[{i}]");
        let src = glb_usize(glb_field(v, "source"), &member(&p, "source"))?;
        if let Some(s) = src {
            if s >= images.len() {
                return Err(GltfError::BadIndex { kind: "image", index: s });
            }
        }
        textures.push(src);
    }

    let mut materials = Vec::new();
    for (i, v) in array(glb_field(&root, "materials"), "materials")?.iter().enumerate() {
        let p = format!("materials[{i}]");
        let mut m = GlbMaterial {
            name: glb_str(glb_field(v, "name")).map(str::to_owned),
            ..GlbMaterial::default()
        };
        if let Some(pbr) = glb_field(v, "pbrMetallicRoughness") {
            if let Some(f) = glb_f32_array::<4>(glb_field(pbr, "baseColorFactor"), &member(&p, "baseColorFactor"))? {
                m.base_color_factor = f;
            }
            m.base_color_texture = parse_glb_tex_info(glb_field(pbr, "baseColorTexture"), &member(&p, "baseColorTexture"), textures.len())?;
            if let Some(Value::Number(mf)) = glb_field(pbr, "metallicFactor") {
                m.metallic_factor = *mf as f32;
            }
            if let Some(Value::Number(rf)) = glb_field(pbr, "roughnessFactor") {
                m.roughness_factor = *rf as f32;
            }
            m.metallic_roughness_texture = parse_glb_tex_info(
                glb_field(pbr, "metallicRoughnessTexture"),
                &member(&p, "metallicRoughnessTexture"),
                textures.len(),
            )?;
        }
        if let Some(nt) = glb_field(v, "normalTexture") {
            m.normal_texture = parse_glb_tex_info(Some(nt), &member(&p, "normalTexture"), textures.len())?;
            if let Some(Value::Number(sc)) = glb_field(nt, "scale") {
                m.normal_scale = *sc as f32;
            }
        }
        if let Some(ot) = glb_field(v, "occlusionTexture") {
            m.occlusion_texture = parse_glb_tex_info(Some(ot), &member(&p, "occlusionTexture"), textures.len())?;
            if let Some(Value::Number(st)) = glb_field(ot, "strength") {
                m.occlusion_strength = *st as f32;
            }
        }
        if let Some(ef) = glb_f32_array::<3>(glb_field(v, "emissiveFactor"), &member(&p, "emissiveFactor"))? {
            m.emissive_factor = ef;
        }
        m.emissive_texture = parse_glb_tex_info(glb_field(v, "emissiveTexture"), &member(&p, "emissiveTexture"), textures.len())?;
        m.alpha_mode = match glb_str(glb_field(v, "alphaMode")) {
            Some("MASK") => GlbAlphaMode::Mask,
            Some("BLEND") => GlbAlphaMode::Blend,
            _ => GlbAlphaMode::Opaque,
        };
        if let Some(Value::Number(ac)) = glb_field(v, "alphaCutoff") {
            m.alpha_cutoff = *ac as f32;
        }
        m.double_sided = matches!(glb_field(v, "doubleSided"), Some(Value::Bool(true)));
        materials.push(m);
    }

    let mut meshes_out = Vec::new();
    for (mi, v) in array(glb_field(&root, "meshes"), "meshes")?.iter().enumerate() {
        let p = format!("meshes[{mi}]");
        let name = glb_str(glb_field(v, "name")).map(str::to_owned);
        let mut primitives = Vec::new();
        for (pi, pv) in array(glb_field(v, "primitives"), &member(&p, "primitives"))?.iter().enumerate() {
            let pp = format!("{p}.primitives[{pi}]");
            let mode = glb_usize(glb_field(pv, "mode"), &member(&pp, "mode"))?.unwrap_or(4);
            if mode != 4 {
                continue;
            }
            let attrs = glb_field(pv, "attributes").ok_or_else(|| invalid(&member(&pp, "attributes")))?;
            let pos_idx = glb_usize(glb_field(attrs, "POSITION"), &member(&pp, "attributes.POSITION"))?
                .ok_or_else(|| invalid(&member(&pp, "attributes.POSITION")))?;
            let positions = glb_read_f32_vec::<3>(pos_idx, &accessors, &views, bin_slice)?;
            let normals = if let Some(ni) = glb_usize(glb_field(attrs, "NORMAL"), &member(&pp, "attributes.NORMAL"))? {
                glb_read_f32_vec::<3>(ni, &accessors, &views, bin_slice)?
            } else {
                Vec::new()
            };
            let texcoords = if let Some(ti) = glb_usize(glb_field(attrs, "TEXCOORD_0"), &member(&pp, "attributes.TEXCOORD_0"))? {
                glb_read_f32_vec::<2>(ti, &accessors, &views, bin_slice)?
            } else {
                Vec::new()
            };
            let tangents = if let Some(ti) = glb_usize(glb_field(attrs, "TANGENT"), &member(&pp, "attributes.TANGENT"))? {
                glb_read_f32_vec::<4>(ti, &accessors, &views, bin_slice)?
            } else {
                Vec::new()
            };
            let joints = if let Some(ji) = glb_usize(glb_field(attrs, "JOINTS_0"), &member(&pp, "attributes.JOINTS_0"))? {
                glb_read_u16_vec4(ji, &accessors, &views, bin_slice)?
            } else {
                Vec::new()
            };
            let weights = if let Some(wi) = glb_usize(glb_field(attrs, "WEIGHTS_0"), &member(&pp, "attributes.WEIGHTS_0"))? {
                glb_read_f32_vec::<4>(wi, &accessors, &views, bin_slice)?
            } else {
                Vec::new()
            };
            let indices = if let Some(ii) = glb_usize(glb_field(pv, "indices"), &member(&pp, "indices"))? {
                glb_read_indices(ii, &accessors, &views, bin_slice, positions.len())?
            } else {
                (0..positions.len() as u32).collect()
            };
            let material = glb_usize(glb_field(pv, "material"), &member(&pp, "material"))?;
            if let Some(mat_idx) = material {
                if mat_idx >= materials.len() {
                    return Err(GltfError::BadIndex { kind: "material", index: mat_idx });
                }
            }
            primitives.push(GlbPrimitive {
                positions,
                normals,
                texcoords,
                tangents,
                joints,
                weights,
                indices,
                material,
            });
        }
        meshes_out.push(GlbMesh { name, primitives });
    }

    let raw_nodes = array(glb_field(&root, "nodes"), "nodes")?;
    let mut parents = vec![None; raw_nodes.len()];
    let mut nodes_out = Vec::with_capacity(raw_nodes.len());
    for (ni, nv) in raw_nodes.iter().enumerate() {
        let np = format!("nodes[{ni}]");
        let mesh = glb_usize(glb_field(nv, "mesh"), &member(&np, "mesh"))?;
        if let Some(m) = mesh {
            if m >= meshes_out.len() {
                return Err(GltfError::BadIndex { kind: "mesh", index: m });
            }
        }
        let skin = glb_usize(glb_field(nv, "skin"), &member(&np, "skin"))?;
        for child_val in array(glb_field(nv, "children"), &member(&np, "children"))? {
            let child = glb_usize(Some(child_val), &member(&np, "children"))?
                .ok_or_else(|| invalid(&member(&np, "children")))?;
            if child >= raw_nodes.len() {
                return Err(GltfError::BadIndex { kind: "node", index: child });
            }
            if parents[child].replace(ni).is_some() {
                return Err(invalid(&format!("nodes[{child}] has two parents")));
            }
        }
        let local_matrix = if let Some(m) = glb_f32_array::<16>(glb_field(nv, "matrix"), &member(&np, "matrix"))? {
            [
                [f64::from(m[0]), f64::from(m[4]), f64::from(m[8]), f64::from(m[12])],
                [f64::from(m[1]), f64::from(m[5]), f64::from(m[9]), f64::from(m[13])],
                [f64::from(m[2]), f64::from(m[6]), f64::from(m[10]), f64::from(m[14])],
                [f64::from(m[3]), f64::from(m[7]), f64::from(m[11]), f64::from(m[15])],
            ]
        } else {
            let t = glb_f32_array::<3>(glb_field(nv, "translation"), &member(&np, "translation"))?
                .unwrap_or([0.0, 0.0, 0.0]);
            let r = glb_f32_array::<4>(glb_field(nv, "rotation"), &member(&np, "rotation"))?
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let s = glb_f32_array::<3>(glb_field(nv, "scale"), &member(&np, "scale"))?
                .unwrap_or([1.0, 1.0, 1.0]);
            glb_trs_to_mat4(t, r, s)
        };
        nodes_out.push(GlbNode {
            name: glb_str(glb_field(nv, "name")).map(str::to_owned),
            parent: None,
            mesh,
            skin,
            local_matrix,
            world_matrix: local_matrix,
        });
    }
    for (n, p) in nodes_out.iter_mut().zip(parents) {
        n.parent = p;
    }
    let mut visited = vec![0_u8; nodes_out.len()];
    let mut chain = Vec::new();
    for start in 0..nodes_out.len() {
        let mut cur = Some(start);
        while let Some(idx) = cur {
            match visited[idx] {
                2 => break,
                1 => return Err(GltfError::Hierarchy(HierarchyError::Cycle)),
                _ => {}
            }
            visited[idx] = 1;
            chain.push(idx);
            cur = nodes_out[idx].parent;
        }
        while let Some(idx) = chain.pop() {
            if let Some(p) = nodes_out[idx].parent {
                nodes_out[idx].world_matrix = glb_mat4_mul(&nodes_out[p].world_matrix, &nodes_out[idx].local_matrix);
            }
            visited[idx] = 2;
        }
    }

    let vrm = if let Some(ext) = glb_field(&root, "extensions") {
        if let Some(vrm0) = glb_field(ext, "VRM") {
            let meta = glb_field(vrm0, "meta");
            let mut bones = BTreeMap::new();
            if let Some(hum) = glb_field(vrm0, "humanoid") {
                for hb in array(glb_field(hum, "humanBones"), "VRM.humanoid.humanBones")? {
                    if let (Some(bname), Some(nidx)) = (
                        glb_str(glb_field(hb, "bone")),
                        glb_usize(glb_field(hb, "node"), "VRM.humanoid.humanBones.node")?,
                    ) {
                        bones.insert(bname.to_owned(), nidx);
                    }
                }
            }
            Some(GlbVrmMetadata {
                spec_version: glb_str(glb_field(vrm0, "exporterVersion")).map(str::to_owned),
                title: meta.and_then(|m| glb_str(glb_field(m, "title"))).map(str::to_owned),
                author: meta.and_then(|m| glb_str(glb_field(m, "author"))).map(str::to_owned),
                license_name: meta.and_then(|m| glb_str(glb_field(m, "licenseName"))).map(str::to_owned),
                humanoid_bones: bones,
            })
        } else if let Some(vrm1) = glb_field(ext, "VRMC_vrm") {
            let meta = glb_field(vrm1, "meta");
            let mut bones = BTreeMap::new();
            if let Some(Value::Object(entries)) = glb_field(vrm1, "humanoid").and_then(|h| glb_field(h, "humanBones")) {
                for (bname, bval) in entries {
                    if let Some(nidx) = glb_usize(glb_field(bval, "node"), "VRMC_vrm.humanoid.humanBones")? {
                        bones.insert(bname.clone(), nidx);
                    }
                }
            }
            Some(GlbVrmMetadata {
                spec_version: glb_str(glb_field(vrm1, "specVersion")).map(str::to_owned),
                title: meta.and_then(|m| glb_str(glb_field(m, "name"))).map(str::to_owned),
                author: meta.and_then(|m| glb_field(m, "authors").and_then(|a| match a { Value::Array(arr) => arr.first(), _ => None })).and_then(|v| glb_str(Some(v))).map(str::to_owned),
                license_name: meta.and_then(|m| glb_str(glb_field(m, "licenseUrl"))).map(str::to_owned),
                humanoid_bones: bones,
            })
        } else {
            None
        }
    } else {
        None
    };

    Ok(GlbDocument {
        meshes: meshes_out,
        nodes: nodes_out,
        materials,
        textures,
        images,
        vrm,
    })
}
