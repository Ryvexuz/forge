//! In-memory glTF 2.0 subset: one scene, one caller-supplied plain-name buffer,
//! triangle meshes with tightly packed FLOAT positions and unsigned indices.
//! Nodes use TRS or a positive-scale, orthogonal affine matrix. Names are checked
//! but not stored; accessor min/max are checked as numbers, not compared to data.
//! All unlisted keys and duplicate keys are refused, including on unused objects.
//! Validation order: JSON, document, asset, buffers, views, accessor fields,
//! meshes/data, nodes, scenes, then the shared hierarchy validator.

use crate::gltf_packed::{Packed, unpack};
use crate::hierarchy::{Hierarchy, HierarchyError, Node};
use crate::json::{self, Value};
use crate::math::{Quat, Vec3};
use crate::scene::{Mesh, Scene};
use crate::transform::Transform;
use foundation::base64_codec::{self, Alphabet, Padding};
use foundation::file_bytes::FileBytes;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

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
    /// A buffer or image outside the file could not be read.
    Resource {
        uri: String,
        reason: String,
    },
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
        if let Some(target) = optional_number(o("target"), &member(&p, "target"))?
            && !matches!(target, 34962 | 34963) {
                return Err(invalid(&member(&p, "target")));
            }
        if offset.checked_add(length).is_none_or(|end| end > bin.len()) {
            return Err(GltfError::OutOfRange(p.clone()));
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
    if let Some(stride) = v.stride
        && stride != size {
            return Err(GltfError::Unsupported(format!(
                "bufferViews[{}].byteStride={stride}",
                a.view
            )));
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
        let attr_path = member(&p, "attributes");
        let attrs = object(o("attributes"), &attr_path, "POSITION")?;
        let pos = number(attrs("POSITION"), &member(&p, "attributes.POSITION"))?;
        let a = &accessors[index(pos, accessors.len(), "accessor")?];
        if a.kind != "VEC3" || a.component != 5126 {
            return Err(bad_accessor(pos, "position accessor must be VEC3 FLOAT"));
        }
        let bytes = data(pos, a, views, bin, 12, 4)?;
        let mut positions = Vec::with_capacity(a.count);
        for chunk in bytes.as_chunks::<12>().0 {
            let p = [
                f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
                f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
                f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]),
            ];
            if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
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
        let mut indices = Vec::with_capacity(a.count);
        let limit = positions.len() as u64;
        match size {
            1 => {
                for &b in bytes {
                    let n = u32::from(b);
                    if u64::from(n) >= limit {
                        return Err(bad_accessor(idx, "index >= vertex count"));
                    }
                    indices.push(n);
                }
            }
            2 => {
                for c in bytes.as_chunks::<2>().0 {
                    let n = u32::from(u16::from_le_bytes(*c));
                    if u64::from(n) >= limit {
                        return Err(bad_accessor(idx, "index >= vertex count"));
                    }
                    indices.push(n);
                }
            }
            _ => {
                for c in bytes.as_chunks::<4>().0 {
                    let n = u32::from_le_bytes(*c);
                    if u64::from(n) >= limit {
                        return Err(bad_accessor(idx, "index >= vertex count"));
                    }
                    indices.push(n);
                }
            }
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

/// `KHR_texture_transform`: scale, then turn, then move the coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbTextureTransform {
    pub offset: [f32; 2],
    /// Radians, counter-clockwise in a picture whose rows run downwards.
    pub rotation: f32,
    pub scale: [f32; 2],
}

impl Default for GlbTextureTransform {
    fn default() -> Self {
        Self { offset: [0.0; 2], rotation: 0.0, scale: [1.0; 2] }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbTextureInfo {
    pub index: usize,
    pub tex_coord: u32,
    pub transform: GlbTextureTransform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GlbWrap {
    #[default]
    Repeat,
    Mirror,
    Clamp,
}

/// How a texture is read. `Default` is what glTF asks for when a texture names no sampler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct GlbSampler {
    /// Along U and V.
    pub wrap: [GlbWrap; 2],
    /// Magnified texels stay square.
    pub nearest_mag: bool,
    /// The nearest texel of a mip level instead of a blend of four.
    pub nearest_min: bool,
    /// The nearest mip level instead of a blend of two.
    pub nearest_mip: bool,
    /// Only the full-size picture is read.
    pub no_mips: bool,
}

/// `KHR_materials_clearcoat`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct GlbClearcoat {
    pub factor: f32,
    pub texture: Option<GlbTextureInfo>,
    pub roughness: f32,
    pub roughness_texture: Option<GlbTextureInfo>,
    pub normal_texture: Option<GlbTextureInfo>,
    pub normal_scale: f32,
}

/// `KHR_materials_sheen`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct GlbSheen {
    pub color: [f32; 3],
    pub color_texture: Option<GlbTextureInfo>,
    pub roughness: f32,
    pub roughness_texture: Option<GlbTextureInfo>,
}

/// `KHR_materials_specular`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbSpecular {
    pub factor: f32,
    pub texture: Option<GlbTextureInfo>,
    pub color: [f32; 3],
    pub color_texture: Option<GlbTextureInfo>,
}

/// `KHR_materials_transmission`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct GlbTransmission {
    pub factor: f32,
    pub texture: Option<GlbTextureInfo>,
}

/// `KHR_materials_diffuse_transmission`: light that comes out of the other side scattered, as from
/// leaves and paper.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbDiffuseTransmission {
    pub factor: f32,
    /// Its alpha multiplies the factor.
    pub texture: Option<GlbTextureInfo>,
    pub color: [f32; 3],
    pub color_texture: Option<GlbTextureInfo>,
}

/// `KHR_materials_volume`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbVolume {
    pub thickness: f32,
    pub texture: Option<GlbTextureInfo>,
    /// Infinite when nothing is absorbed.
    pub attenuation_distance: f32,
    pub attenuation_color: [f32; 3],
}

/// `KHR_materials_anisotropy`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct GlbAnisotropy {
    pub strength: f32,
    /// Radians from the tangent.
    pub rotation: f32,
    pub texture: Option<GlbTextureInfo>,
}

/// `KHR_materials_iridescence`. Thickness is in nanometres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbIridescence {
    pub factor: f32,
    pub texture: Option<GlbTextureInfo>,
    pub ior: f32,
    pub thickness: [f32; 2],
    pub thickness_texture: Option<GlbTextureInfo>,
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
    /// `KHR_materials_unlit`.
    pub unlit: bool,
    /// `KHR_materials_emissive_strength`.
    pub emissive_strength: f32,
    /// `KHR_materials_ior`.
    pub ior: f32,
    pub clearcoat: Option<GlbClearcoat>,
    pub sheen: Option<GlbSheen>,
    pub specular: Option<GlbSpecular>,
    pub transmission: Option<GlbTransmission>,
    pub diffuse_transmission: Option<GlbDiffuseTransmission>,
    pub volume: Option<GlbVolume>,
    pub anisotropy: Option<GlbAnisotropy>,
    pub iridescence: Option<GlbIridescence>,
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
            unlit: false,
            emissive_strength: 1.0,
            ior: 1.5,
            clearcoat: None,
            sheen: None,
            specular: None,
            transmission: None,
            diffuse_transmission: None,
            volume: None,
            anisotropy: None,
            iridescence: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlbImage {
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub uri: Option<String>,
    /// The file as it is, in memory or on the disk.
    pub data: FileBytes,
}

/// What one morph target adds to each vertex at full weight. A part the file leaves out is empty.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct GlbMorphTarget {
    /// As most programs write it, in the `extras` of the mesh.
    pub name: Option<String>,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 3]>,
}

/// Triangles with one material. An attribute the file leaves out is empty.
#[derive(Clone, Debug, PartialEq)]
pub struct GlbPrimitive {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub texcoords: Vec<[f32; 2]>,
    /// The second set of texture coordinates.
    pub texcoords_1: Vec<[f32; 2]>,
    /// Linear, multiplied with the base colour.
    pub colors: Vec<[f32; 4]>,
    pub tangents: Vec<[f32; 4]>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
    pub morph_targets: Vec<GlbMorphTarget>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbMesh {
    pub name: Option<String>,
    pub primitives: Vec<GlbPrimitive>,
    /// Weight of each morph target at rest.
    pub morph_weights: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbNode {
    pub name: Option<String>,
    pub parent: Option<usize>,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
    /// Replaces the mesh's own [`GlbMesh::morph_weights`].
    pub morph_weights: Option<Vec<f32>>,
    /// `MSFT_lod`: the nodes that stand for this one where it is small in the picture, each simpler than the one before.
    pub simpler: Vec<usize>,
    /// The parts of [`Self::local_matrix`], which animations replace one by one.
    pub place: GlbPlace,
    pub local_matrix: [[f64; 4]; 4],
    pub world_matrix: [[f64; 4]; 4],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbPlace {
    pub translation: [f32; 3],
    /// A quaternion, x to w.
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbAnimation {
    pub name: Option<String>,
    pub tracks: Vec<GlbTrack>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlbInterpolation {
    Linear,
    Step,
    /// Each key has three values: the tangent before it, its own and the tangent after it.
    CubicSpline,
}

/// How one part of a node changes over time.
#[derive(Clone, Debug, PartialEq)]
pub struct GlbTrack {
    pub node: usize,
    pub interpolation: GlbInterpolation,
    /// In seconds, never going back.
    pub times: Vec<f32>,
    pub values: GlbTrackValues,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GlbTrackValues {
    Translation(Vec<[f32; 3]>),
    Rotation(Vec<[f32; 4]>),
    Scale(Vec<[f32; 3]>),
    /// The weights of all morph targets for the first key, then for the second, and so on.
    MorphWeights(Vec<f32>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlbSkin {
    pub name: Option<String>,
    /// Nodes, in the order the vertices count them.
    pub joints: Vec<usize>,
    /// For each joint, rows of the matrix from the mesh at rest to the joint.
    pub inverse_bind: Vec<[[f64; 4]; 4]>,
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
    /// One for each texture.
    pub samplers: Vec<GlbSampler>,
    pub images: Vec<GlbImage>,
    pub skins: Vec<GlbSkin>,
    pub animations: Vec<GlbAnimation>,
    /// Whether each node belongs to the scene the file opens with.
    pub shown: Vec<bool>,
    pub vrm: Option<GlbVrmMetadata>,
}

impl GlbMesh {
    /// How many weights [`Self::morph_weights`] and the tracks for it have.
    pub fn morph_targets(&self) -> usize {
        let counts = self.primitives.iter().map(|p| p.morph_targets.len());
        counts.max().unwrap_or(0)
    }
}

impl GlbDocument {
    /// For each morph target of each node, in the order of the nodes: the node, the number of the
    /// target in its mesh, and its weight at rest.
    pub fn morph_slots(&self) -> impl Iterator<Item = (usize, usize, f32)> {
        self.nodes.iter().enumerate().flat_map(|(at, node)| {
            let mesh = node.mesh.map(|mesh| &self.meshes[mesh]);
            let count = mesh.map_or(0, GlbMesh::morph_targets);
            let rest = node.morph_weights.as_ref().or(mesh.map(|mesh| &mesh.morph_weights));
            (0..count).map(move |target| {
                let weight = rest.and_then(|rest| rest.get(target)).copied();
                (at, target, weight.unwrap_or(0.0))
            })
        })
    }

    /// Which nodes to show where the model is small in the picture, from the finest to the simplest: as [`Self::shown`],
    /// but with other nodes for those that have simpler ones. Empty when no shown node has any.
    pub fn simpler(&self) -> Vec<Vec<bool>> {
        let roots = || {
            let nodes = self.nodes.iter().enumerate();
            nodes.filter(|(at, node)| self.shown[*at] && !node.simpler.is_empty())
        };
        let most = roots().map(|(_, node)| node.simpler.len()).max().unwrap_or(0);
        (0..most)
            .map(|version| {
                let mut stands = vec![None; self.nodes.len()];
                for (at, node) in roots() {
                    stands[at] = Some(node.simpler[version.min(node.simpler.len() - 1)]);
                }
                let below = |start: usize, of: &dyn Fn(usize) -> bool| {
                    std::iter::successors(Some(start), |&n| self.nodes[n].parent).any(of)
                };
                (0..self.nodes.len())
                    .map(|at| {
                        let stays = self.shown[at] && !below(at, &|n| stands[n].is_some());
                        stays || below(at, &|n| stands.contains(&Some(n)))
                    })
                    .collect()
            })
            .collect()
    }

    /// For each node, whether an animation or a skin may move it, or something above it.
    pub fn moving(&self) -> Vec<bool> {
        let mut out = vec![false; self.nodes.len()];
        for joint in self.skins.iter().flat_map(|skin| &skin.joints) {
            out[*joint] = true;
        }
        for track in self.animations.iter().flat_map(|animation| &animation.tracks) {
            out[track.node] |= !matches!(track.values, GlbTrackValues::MorphWeights(_));
        }
        for start in 0..out.len() {
            let mut above = std::iter::successors(Some(start), |&n| self.nodes[n].parent);
            // Marking more nodes below marked ones does not change the answer for others.
            out[start] = above.any(|n| out[n]);
        }
        out
    }

    /// Hangs meshes without a skin that move on a skin of their own with one joint, their node.
    /// Whoever draws the file then needs no other way to move parts than skins. The new skins come
    /// after those of the file.
    pub fn skin_moving_parts(&mut self) {
        let moving = self.moving();
        let rigid: Vec<usize> = (0..self.nodes.len())
            .filter(|&n| moving[n] && self.nodes[n].mesh.is_some() && self.nodes[n].skin.is_none())
            .collect();
        let mut stays = vec![false; self.meshes.len()];
        for (n, node) in self.nodes.iter().enumerate() {
            if let Some(mesh) = node.mesh.filter(|_| !moving[n] || node.skin.is_some()) {
                stays[mesh] = true;
            }
        }
        let mut hung = BTreeMap::new();
        for node in rigid {
            let Some(mesh) = self.nodes[node].mesh else {
                continue;
            };
            let mesh = *hung.entry(mesh).or_insert_with(|| {
                let mut at = mesh;
                if stays[mesh] {
                    at = self.meshes.len();
                    self.meshes.push(self.meshes[mesh].clone());
                }
                for primitive in &mut self.meshes[at].primitives {
                    primitive.joints = vec![[0; 4]; primitive.positions.len()];
                    primitive.weights = vec![[1.0, 0.0, 0.0, 0.0]; primitive.positions.len()];
                }
                at
            });
            self.nodes[node].mesh = Some(mesh);
            self.nodes[node].skin = Some(self.skins.len());
            self.skins.push(GlbSkin {
                name: None,
                joints: vec![node],
                inverse_bind: vec![glb_trs_to_mat4([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3])],
            });
        }
    }
}

fn glb_field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Object(entries) = v else {
        return None;
    };
    entries.iter().find(|(k, _)| k == key).map(|(_, val)| val)
}

fn glb_str(v: Option<&Value>) -> Option<&str> {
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

/// What makes a buffer view smaller, or says that a buffer stands in for such views. Both extensions have the same
/// members; the newer one is named after Khronos.
fn meshopt_of(v: &Value) -> Option<&Value> {
    let all = glb_field(v, "extensions")?;
    glb_field(all, "KHR_meshopt_compression").or_else(|| glb_field(all, "EXT_meshopt_compression"))
}

struct GlbView {
    offset: usize,
    length: usize,
    stride: Option<usize>,
}

struct GlbAccessor {
    source: GlbSource,
    kind: String,
    normalized: bool,
    sparse: Option<GlbSparse>,
}

/// Elements that replace those of the accessor they belong to.
struct GlbSparse {
    indices: GlbSource,
    values: GlbSource,
}

/// Where elements lie in the buffer.
struct GlbSource {
    view: Option<usize>,
    offset: usize,
    component: usize,
    count: usize,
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

struct GlbSourceSpan<'a> {
    slice: &'a [u8],
    stride: usize,
    elem_bytes: usize,
}

struct GlbChecked<'a> {
    acc: &'a GlbAccessor,
    lanes: usize,
    comp_size: usize,
    source: Option<GlbSourceSpan<'a>>,
}

/// Validates a source's bufferView range once and returns its slice, stride, and element byte size.
fn glb_source_slice<'a>(
    acc_idx: usize,
    acc: &GlbSource,
    views: &[GlbView],
    bin: &'a [u8],
    comp_size: usize,
    lanes: usize,
) -> Result<Option<GlbSourceSpan<'a>>, GltfError> {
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
    if acc.count == 0 {
        return Ok(Some(GlbSourceSpan { slice: &[], stride, elem_bytes }));
    }
    let last_off = (acc.count - 1)
        .checked_mul(stride)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    let rel_end = acc
        .offset
        .checked_add(last_off)
        .and_then(|v| v.checked_add(elem_bytes))
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    if rel_end > view.length {
        return Err(GltfError::OutOfRange(format!("accessors[{acc_idx}]")));
    }
    let abs_start = view
        .offset
        .checked_add(acc.offset)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    let abs_end = view
        .offset
        .checked_add(rel_end)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    let slice = bin
        .get(abs_start..abs_end)
        .ok_or_else(|| GltfError::OutOfRange(format!("accessors[{acc_idx}]")))?;
    Ok(Some(GlbSourceSpan { slice, stride, elem_bytes }))
}

fn glb_apply_sparse<'a>(
    acc_idx: usize,
    acc: &GlbAccessor,
    views: &[GlbView],
    bin: &'a [u8],
    comp_size: usize,
    lanes: usize,
    mut put: impl FnMut(usize, &'a [u8]) -> Result<(), GltfError>,
) -> Result<(), GltfError> {
    let Some(GlbSparse { indices, values }) = &acc.sparse else {
        return Ok(());
    };
    if !matches!(indices.component, 5121 | 5123 | 5125) {
        return Err(bad_accessor(acc_idx, "sparse indices must be unsigned"));
    }
    let index_size = glb_component_size(indices.component).unwrap();
    let Some(idx_span) = glb_source_slice(acc_idx, indices, views, bin, index_size, 1)? else {
        return Err(bad_accessor(acc_idx, "sparse part without bufferView"));
    };
    let Some(val_span) = glb_source_slice(acc_idx, values, views, bin, comp_size, lanes)? else {
        return Err(bad_accessor(acc_idx, "sparse part without bufferView"));
    };
    for i in 0..indices.count {
        let at_raw = &idx_span.slice[i * idx_span.stride..i * idx_span.stride + index_size];
        let at = glb_index(at_raw, indices.component) as usize;
        if at >= acc.source.count {
            return Err(bad_accessor(acc_idx, "sparse index >= count"));
        }
        let raw = &val_span.slice[i * val_span.stride..i * val_span.stride + val_span.elem_bytes];
        put(at, raw)?;
    }
    Ok(())
}

#[inline(always)]
fn glb_index(raw: &[u8], component: usize) -> u32 {
    match component {
        5121 => u32::from(raw[0]),
        5123 => u32::from(u16::from_le_bytes([raw[0], raw[1]])),
        _ => u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
    }
}

/// The accessor, once the end of what it claims to hold is known to be in the file. Only then is
/// it safe to make room for `count` elements.
fn glb_checked<'a>(
    acc_idx: usize,
    accessors: &'a [GlbAccessor],
    views: &[GlbView],
    bin: &'a [u8],
) -> Result<GlbChecked<'a>, GltfError> {
    let acc = accessors
        .get(acc_idx)
        .ok_or(GltfError::BadIndex { kind: "accessor", index: acc_idx })?;
    let lanes = glb_type_lanes(&acc.kind).ok_or_else(|| bad_accessor(acc_idx, "unsupported type"))?;
    let comp_size = glb_component_size(acc.source.component)
        .ok_or_else(|| bad_accessor(acc_idx, "unsupported componentType"))?;
    let source = glb_source_slice(acc_idx, &acc.source, views, bin, comp_size, lanes)?;
    if acc.source.view.is_none() && acc.source.count > GLB_MAX_IMPLIED {
        return Err(bad_accessor(acc_idx, "too many elements without a bufferView"));
    }
    Ok(GlbChecked { acc, lanes, comp_size, source })
}

/// Most elements an accessor may leave to be zero. Nothing in the file bounds that number.
const GLB_MAX_IMPLIED: usize = 1 << 24;

fn glb_read_f32_vec<const N: usize>(
    acc_idx: usize,
    accessors: &[GlbAccessor],
    views: &[GlbView],
    bin: &[u8],
) -> Result<Vec<[f32; N]>, GltfError> {
    let GlbChecked { acc, lanes, comp_size, source } = glb_checked(acc_idx, accessors, views, bin)?;
    if lanes != N {
        return Err(bad_accessor(acc_idx, "unexpected accessor lane count"));
    }
    let count = acc.source.count;
    let mut out = if source.is_some() {
        Vec::with_capacity(count)
    } else {
        vec![[0.0_f32; N]; count]
    };
    if let Some(GlbSourceSpan { slice, stride, elem_bytes }) = source {
        let mut non_finite = false;
        match (acc.source.component, acc.normalized) {
            (5126, _) if stride == elem_bytes => {
                let chunks = slice.chunks_exact(N * 4);
                for raw in chunks {
                    let mut elem = [0.0_f32; N];
                    for (k, slot) in elem.iter_mut().enumerate() {
                        let o = k * 4;
                        let f = f32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
                        non_finite |= !f.is_finite();
                        *slot = f;
                    }
                    out.push(elem);
                }
            }
            (5126, _) => {
                for i in 0..count {
                    let raw = &slice[i * stride..i * stride + elem_bytes];
                    let mut elem = [0.0_f32; N];
                    for (k, slot) in elem.iter_mut().enumerate() {
                        let o = k * 4;
                        let f = f32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
                        non_finite |= !f.is_finite();
                        *slot = f;
                    }
                    out.push(elem);
                }
            }
            (5121, norm) => {
                for i in 0..count {
                    let raw = &slice[i * stride..i * stride + N];
                    let mut elem = [0.0_f32; N];
                    for (k, slot) in elem.iter_mut().enumerate() {
                        let v = f32::from(raw[k]);
                        *slot = if norm { v / 255.0 } else { v };
                    }
                    out.push(elem);
                }
            }
            (5120, norm) => {
                for i in 0..count {
                    let raw = &slice[i * stride..i * stride + N];
                    let mut elem = [0.0_f32; N];
                    for (k, slot) in elem.iter_mut().enumerate() {
                        let v = f32::from(raw[k] as i8);
                        *slot = if norm { (v / 127.0).max(-1.0) } else { v };
                    }
                    out.push(elem);
                }
            }
            (5123, norm) => {
                for i in 0..count {
                    let raw = &slice[i * stride..i * stride + N * 2];
                    let mut elem = [0.0_f32; N];
                    for (k, slot) in elem.iter_mut().enumerate() {
                        let o = k * 2;
                        let v = f32::from(u16::from_le_bytes([raw[o], raw[o + 1]]));
                        *slot = if norm { v / 65535.0 } else { v };
                    }
                    out.push(elem);
                }
            }
            (5122, norm) => {
                for i in 0..count {
                    let raw = &slice[i * stride..i * stride + N * 2];
                    let mut elem = [0.0_f32; N];
                    for (k, slot) in elem.iter_mut().enumerate() {
                        let o = k * 2;
                        let v = f32::from(i16::from_le_bytes([raw[o], raw[o + 1]]));
                        *slot = if norm { (v / 32767.0).max(-1.0) } else { v };
                    }
                    out.push(elem);
                }
            }
            (5125, norm) => {
                for i in 0..count {
                    let raw = &slice[i * stride..i * stride + N * 4];
                    let mut elem = [0.0_f32; N];
                    for (k, slot) in elem.iter_mut().enumerate() {
                        let o = k * 4;
                        let v = u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]) as f64;
                        *slot = if norm { (v / f64::from(u32::MAX)) as f32 } else { v as f32 };
                    }
                    out.push(elem);
                }
            }
            _ => out.resize(count, [0.0_f32; N]),
        }
        if non_finite {
            return Err(bad_accessor(acc_idx, "non-finite attribute value"));
        }
    }
    glb_apply_sparse(acc_idx, acc, views, bin, comp_size, lanes, |i, raw| {
        for (k, slot) in out[i].iter_mut().enumerate() {
            let f = glb_decode_f32(&raw[k * comp_size..(k + 1) * comp_size], acc.source.component, acc.normalized);
            if !f.is_finite() {
                return Err(bad_accessor(acc_idx, "non-finite attribute value"));
            }
            *slot = f;
        }
        Ok(())
    })?;
    Ok(out)
}

/// Colours of three or four channels.
fn glb_read_colors(
    acc_idx: usize,
    accessors: &[GlbAccessor],
    views: &[GlbView],
    bin: &[u8],
) -> Result<Vec<[f32; 4]>, GltfError> {
    if accessors.get(acc_idx).is_some_and(|acc| acc.kind == "VEC3") {
        let colors = glb_read_f32_vec::<3>(acc_idx, accessors, views, bin)?;
        return Ok(colors.into_iter().map(|[r, g, b]| [r, g, b, 1.0]).collect());
    }
    glb_read_f32_vec::<4>(acc_idx, accessors, views, bin)
}

fn glb_read_u16_vec4(
    acc_idx: usize,
    accessors: &[GlbAccessor],
    views: &[GlbView],
    bin: &[u8],
) -> Result<Vec<[u16; 4]>, GltfError> {
    let GlbChecked { acc, lanes, comp_size, source } = glb_checked(acc_idx, accessors, views, bin)?;
    if lanes != 4 {
        return Err(bad_accessor(acc_idx, "JOINTS_0 must be VEC4"));
    }
    if !matches!(acc.source.component, 5121 | 5123 | 5125) {
        return Err(bad_accessor(acc_idx, "JOINTS_0 must be integer"));
    }
    let count = acc.source.count;
    let mut out = if source.is_some() {
        Vec::with_capacity(count)
    } else {
        vec![[0_u16; 4]; count]
    };
    if let Some(GlbSourceSpan { slice, stride, .. }) = source {
        match acc.source.component {
            5121 if stride == 4 => {
                for c in slice.as_chunks::<4>().0 {
                    out.push([u16::from(c[0]), u16::from(c[1]), u16::from(c[2]), u16::from(c[3])]);
                }
            }
            5121 => {
                for i in 0..count {
                    let o = i * stride;
                    out.push([
                        u16::from(slice[o]),
                        u16::from(slice[o + 1]),
                        u16::from(slice[o + 2]),
                        u16::from(slice[o + 3]),
                    ]);
                }
            }
            5123 => {
                for i in 0..count {
                    let o = i * stride;
                    out.push([
                        u16::from_le_bytes([slice[o], slice[o + 1]]),
                        u16::from_le_bytes([slice[o + 2], slice[o + 3]]),
                        u16::from_le_bytes([slice[o + 4], slice[o + 5]]),
                        u16::from_le_bytes([slice[o + 6], slice[o + 7]]),
                    ]);
                }
            }
            _ => {
                for i in 0..count {
                    let o = i * stride;
                    let read = |off: usize| {
                        u32::from_le_bytes([slice[off], slice[off + 1], slice[off + 2], slice[off + 3]])
                            .min(u32::from(u16::MAX)) as u16
                    };
                    out.push([read(o), read(o + 4), read(o + 8), read(o + 12)]);
                }
            }
        }
    }
    glb_apply_sparse(acc_idx, acc, views, bin, comp_size, lanes, |i, raw| {
        for (slot, raw) in out[i].iter_mut().zip(raw.chunks_exact(comp_size)) {
            *slot = glb_index(raw, acc.source.component).min(u32::from(u16::MAX)) as u16;
        }
        Ok(())
    })?;
    Ok(out)
}

fn glb_read_indices(
    acc_idx: usize,
    accessors: &[GlbAccessor],
    views: &[GlbView],
    bin: &[u8],
    vert_count: usize,
) -> Result<Vec<u32>, GltfError> {
    let GlbChecked { acc, comp_size, source, .. } = glb_checked(acc_idx, accessors, views, bin)?;
    if acc.kind != "SCALAR" || !matches!(acc.source.component, 5121 | 5123 | 5125) {
        return Err(bad_accessor(acc_idx, "index accessor must be unsigned SCALAR"));
    }
    if acc.source.view.is_none() && acc.sparse.is_none() && acc.source.count > 0 {
        return Err(bad_accessor(acc_idx, "indices missing bufferView"));
    }
    let count = acc.source.count;
    let mut out = if source.is_some() {
        Vec::with_capacity(count)
    } else {
        vec![0; count]
    };
    let mut max_idx = 0_u32;
    if let Some(GlbSourceSpan { slice, stride, .. }) = source {
        match acc.source.component {
            5121 if stride == 1 => {
                for &b in slice {
                    let v = u32::from(b);
                    max_idx = max_idx.max(v);
                    out.push(v);
                }
            }
            5121 => {
                for i in 0..count {
                    let v = u32::from(slice[i * stride]);
                    max_idx = max_idx.max(v);
                    out.push(v);
                }
            }
            5123 if stride == 2 => {
                for c in slice.as_chunks::<2>().0 {
                    let v = u32::from(u16::from_le_bytes(*c));
                    max_idx = max_idx.max(v);
                    out.push(v);
                }
            }
            5123 => {
                for i in 0..count {
                    let o = i * stride;
                    let v = u32::from(u16::from_le_bytes([slice[o], slice[o + 1]]));
                    max_idx = max_idx.max(v);
                    out.push(v);
                }
            }
            _ if stride == 4 => {
                for c in slice.as_chunks::<4>().0 {
                    let v = u32::from_le_bytes(*c);
                    max_idx = max_idx.max(v);
                    out.push(v);
                }
            }
            _ => {
                for i in 0..count {
                    let o = i * stride;
                    let v = u32::from_le_bytes([slice[o], slice[o + 1], slice[o + 2], slice[o + 3]]);
                    max_idx = max_idx.max(v);
                    out.push(v);
                }
            }
        }
    }
    if acc.sparse.is_some() {
        glb_apply_sparse(acc_idx, acc, views, bin, comp_size, 1, |i, raw| {
            let v = glb_index(raw, acc.source.component);
            out[i] = v;
            Ok(())
        })?;
        if out.iter().any(|&index| index as usize >= vert_count) {
            return Err(bad_accessor(acc_idx, "index >= vertex count"));
        }
    } else if !out.is_empty() && max_idx as usize >= vert_count {
        return Err(bad_accessor(acc_idx, "index >= vertex count"));
    }
    Ok(out)
}

/// Corners of the triangles that `mode` strings together, as a plain list.
fn glb_triangles(mode: usize, corners: Vec<u32>) -> Vec<u32> {
    match mode {
        // Every second triangle of a strip runs the other way round.
        5 => (2..corners.len())
            .flat_map(|i| {
                let (a, b) = if i % 2 == 0 { (i - 2, i - 1) } else { (i - 1, i - 2) };
                [corners[a], corners[b], corners[i]]
            })
            .collect(),
        6 => (2..corners.len())
            .flat_map(|i| [corners[i - 1], corners[i], corners[0]])
            .collect(),
        _ => corners,
    }
}

fn glb_weights(v: Option<&Value>, path: &str) -> Result<Option<Vec<f32>>, GltfError> {
    let read = |v| glb_f32(Some(v), path, 0.0);
    v.map(|v| array(Some(v), path)?.iter().map(read).collect()).transpose()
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

/// The parts of a matrix without skew.
fn glb_place(rows: &[[f64; 4]; 4]) -> GlbPlace {
    let column = |c: usize| [rows[0][c], rows[1][c], rows[2][c]];
    let [x, y, z] = [column(0), column(1), column(2)];
    let length = |v: [f64; 3]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
    let mut scale = [length(x), length(y), length(z)];
    let cross = [x[1] * y[2] - x[2] * y[1], x[2] * y[0] - x[0] * y[2], x[0] * y[1] - x[1] * y[0]];
    if cross.iter().zip(z).map(|(a, b)| a * b).sum::<f64>() < 0.0 {
        // A mirrored part has one scale below zero.
        scale[0] = -scale[0];
    }
    // `m[row][column]` of the rotation alone.
    let m: [[f64; 3]; 3] =
        std::array::from_fn(|r| std::array::from_fn(|c| if scale[c] == 0.0 { 0.0 } else { rows[r][c] / scale[c] }));
    let trace = m[0][0] + m[1][1] + m[2][2];
    let mut q = [0.0, 0.0, 0.0, 1.0];
    if trace > 0.0 {
        let s = 2.0 * (trace + 1.0).sqrt();
        q = [(m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s, s / 4.0];
    } else {
        let i = (0..3).max_by(|a, b| m[*a][*a].total_cmp(&m[*b][*b])).unwrap_or(0);
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        let s = 2.0 * (1.0 + m[i][i] - m[j][j] - m[k][k]).max(0.0).sqrt();
        if s > 0.0 {
            q[i] = s / 4.0;
            q[j] = (m[j][i] + m[i][j]) / s;
            q[k] = (m[k][i] + m[i][k]) / s;
            q[3] = (m[k][j] - m[j][k]) / s;
        }
    }
    GlbPlace {
        translation: [rows[0][3] as f32, rows[1][3] as f32, rows[2][3] as f32],
        rotation: q.map(|x| x as f32),
        scale: scale.map(|x| x as f32),
    }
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
    let mut tc = glb_usize(glb_field(obj, "texCoord"), &member(path, "texCoord"))?.unwrap_or(0) as u32;
    let mut transform = GlbTextureTransform::default();
    if let Some(t) = glb_extension(obj, "KHR_texture_transform") {
        let p = member(path, "KHR_texture_transform");
        if let Some(offset) = glb_f32_array::<2>(glb_field(t, "offset"), &member(&p, "offset"))? {
            transform.offset = offset;
        }
        if let Some(scale) = glb_f32_array::<2>(glb_field(t, "scale"), &member(&p, "scale"))? {
            transform.scale = scale;
        }
        transform.rotation = glb_f32(glb_field(t, "rotation"), &member(&p, "rotation"), 0.0)?;
        if let Some(set) = glb_usize(glb_field(t, "texCoord"), &member(&p, "texCoord"))? {
            tc = set as u32;
        }
    }
    Ok(Some(GlbTextureInfo { index: idx, tex_coord: tc, transform }))
}

fn glb_extension<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    glb_field(glb_field(v, "extensions")?, name)
}

fn glb_f32(v: Option<&Value>, path: &str, absent: f32) -> Result<f32, GltfError> {
    match v {
        None => Ok(absent),
        Some(Value::Number(n)) if (*n as f32).is_finite() => Ok(*n as f32),
        _ => Err(invalid(path)),
    }
}

/// Reads the material extensions of `v` into `m`.
fn parse_glb_extensions(
    v: &Value,
    path: &str,
    tex_count: usize,
    m: &mut GlbMaterial,
) -> Result<(), GltfError> {
    let read = |name: &str| {
        glb_extension(v, name).map(|e| {
            let p = member(path, name);
            let number = {
                let p = p.clone();
                move |key: &str, absent: f32| glb_f32(glb_field(e, key), &member(&p, key), absent)
            };
            let color = {
                let p = p.clone();
                move |key: &str, absent: [f32; 3]| {
                    glb_f32_array::<3>(glb_field(e, key), &member(&p, key)).map(|c| c.unwrap_or(absent))
                }
            };
            let texture = move |key: &str| parse_glb_tex_info(glb_field(e, key), &member(&p, key), tex_count);
            (e, number, color, texture)
        })
    };
    m.unlit = glb_extension(v, "KHR_materials_unlit").is_some();
    if let Some((_, number, ..)) = read("KHR_materials_emissive_strength") {
        m.emissive_strength = number("emissiveStrength", 1.0)?;
    }
    if let Some((_, number, ..)) = read("KHR_materials_ior") {
        m.ior = number("ior", 1.5)?;
    }
    if let Some((e, number, _, texture)) = read("KHR_materials_clearcoat") {
        let scale = glb_field(e, "clearcoatNormalTexture").and_then(|t| glb_field(t, "scale"));
        m.clearcoat = Some(GlbClearcoat {
            factor: number("clearcoatFactor", 0.0)?,
            texture: texture("clearcoatTexture")?,
            roughness: number("clearcoatRoughnessFactor", 0.0)?,
            roughness_texture: texture("clearcoatRoughnessTexture")?,
            normal_texture: texture("clearcoatNormalTexture")?,
            normal_scale: glb_f32(scale, &member(path, "clearcoatNormalTexture.scale"), 1.0)?,
        });
    }
    if let Some((_, number, color, texture)) = read("KHR_materials_sheen") {
        m.sheen = Some(GlbSheen {
            color: color("sheenColorFactor", [0.0; 3])?,
            color_texture: texture("sheenColorTexture")?,
            roughness: number("sheenRoughnessFactor", 0.0)?,
            roughness_texture: texture("sheenRoughnessTexture")?,
        });
    }
    if let Some((_, number, color, texture)) = read("KHR_materials_specular") {
        m.specular = Some(GlbSpecular {
            factor: number("specularFactor", 1.0)?,
            texture: texture("specularTexture")?,
            color: color("specularColorFactor", [1.0; 3])?,
            color_texture: texture("specularColorTexture")?,
        });
    }
    if let Some((_, number, _, texture)) = read("KHR_materials_transmission") {
        m.transmission = Some(GlbTransmission {
            factor: number("transmissionFactor", 0.0)?,
            texture: texture("transmissionTexture")?,
        });
    }
    if let Some((_, number, color, texture)) = read("KHR_materials_diffuse_transmission") {
        m.diffuse_transmission = Some(GlbDiffuseTransmission {
            factor: number("diffuseTransmissionFactor", 0.0)?,
            texture: texture("diffuseTransmissionTexture")?,
            color: color("diffuseTransmissionColorFactor", [1.0; 3])?,
            color_texture: texture("diffuseTransmissionColorTexture")?,
        });
    }
    if let Some((_, number, color, texture)) = read("KHR_materials_volume") {
        m.volume = Some(GlbVolume {
            thickness: number("thicknessFactor", 0.0)?,
            texture: texture("thicknessTexture")?,
            attenuation_distance: number("attenuationDistance", f32::INFINITY)?,
            attenuation_color: color("attenuationColor", [1.0; 3])?,
        });
    }
    if let Some((_, number, _, texture)) = read("KHR_materials_anisotropy") {
        m.anisotropy = Some(GlbAnisotropy {
            strength: number("anisotropyStrength", 0.0)?,
            rotation: number("anisotropyRotation", 0.0)?,
            texture: texture("anisotropyTexture")?,
        });
    }
    if let Some((_, number, _, texture)) = read("KHR_materials_iridescence") {
        m.iridescence = Some(GlbIridescence {
            factor: number("iridescenceFactor", 0.0)?,
            texture: texture("iridescenceTexture")?,
            ior: number("iridescenceIor", 1.3)?,
            thickness: [
                number("iridescenceThicknessMinimum", 100.0)?,
                number("iridescenceThicknessMaximum", 400.0)?,
            ],
            thickness_texture: texture("iridescenceThicknessTexture")?,
        });
    }
    Ok(())
}

fn parse_glb_sampler(v: &Value, path: &str) -> Result<GlbSampler, GltfError> {
    let code = |key: &str, absent: usize| {
        Ok::<_, GltfError>(glb_usize(glb_field(v, key), &member(path, key))?.unwrap_or(absent))
    };
    let wrap = |key: &str| match code(key, 10497)? {
        10497 => Ok(GlbWrap::Repeat),
        33648 => Ok(GlbWrap::Mirror),
        33071 => Ok(GlbWrap::Clamp),
        _ => Err(invalid(&member(path, key))),
    };
    let min = code("minFilter", 9987)?;
    if !matches!(min, 9728 | 9729 | 9984..=9987) {
        return Err(invalid(&member(path, "minFilter")));
    }
    Ok(GlbSampler {
        wrap: [wrap("wrapS")?, wrap("wrapT")?],
        nearest_mag: code("magFilter", 9729)? == 9728,
        nearest_min: matches!(min, 9728 | 9984 | 9986),
        nearest_mip: matches!(min, 9984 | 9985),
        no_mips: matches!(min, 9728 | 9729),
    })
}

/// Reads a file that a glTF names: out of the name itself for a `data:` URI, else with `read`.
fn glb_resource(
    uri: &str,
    read: ReadResource<'_>,
) -> Result<FileBytes, GltfError> {
    let failed = |uri: &str, reason: String| GltfError::Resource { uri: uri.chars().take(64).collect(), reason };
    if let Some(data) = uri.strip_prefix("data:") {
        let (_, data) = data
            .split_once(";base64,")
            .ok_or_else(|| failed(uri, "is not base64".into()))?;
        return base64_codec::decode(data, Alphabet::Standard, Padding::Optional)
            .map(FileBytes::from)
            .map_err(|e| failed(uri, e.to_string()));
    }
    // Names in a URI write spaces and the like as %20.
    let mut name = Vec::with_capacity(uri.len());
    let mut rest = uri.as_bytes();
    while let [first, tail @ ..] = rest {
        let code = match (first, tail) {
            (b'%', [a, b, ..]) => char::from(*a)
                .to_digit(16)
                .zip(char::from(*b).to_digit(16))
                .map(|(a, b)| (a * 16 + b) as u8),
            _ => None,
        };
        name.push(code.unwrap_or(*first));
        rest = if code.is_some() { &tail[2..] } else { tail };
    }
    let name = String::from_utf8(name).map_err(|_| failed(uri, "is not UTF-8".into()))?;
    read(&name).map_err(|reason| failed(&name, reason))
}

/// The bytes of something that a glTF file names by its `uri`. `read` gets the path of a file outside, without URI
/// escapes.
pub fn resource<B: Into<FileBytes>>(
    uri: &str,
    mut read: impl FnMut(&str) -> Result<B, String>,
) -> Result<FileBytes, GltfError> {
    glb_resource(uri, &mut |name| read(name).map(Into::into))
}

/// Parses a glTF 2.0 file, binary or text. `read` gets the path of every buffer and image that the
/// file keeps outside itself, as written there but without URI escapes, and returns its bytes.
pub fn import_gltf_file<B: Into<FileBytes>>(
    bytes: &[u8],
    read: impl FnMut(&str) -> Result<B, String>,
) -> Result<GlbDocument, GltfError> {
    import_gltf_from(None, bytes, read)
}

/// The same for a file whose bytes are `bytes`. Its pictures stay where the file is, so that they
/// take no memory if that is the disk.
pub fn import_gltf_held<B: Into<FileBytes>>(
    file: &FileBytes,
    bytes: &[u8],
    read: impl FnMut(&str) -> Result<B, String>,
) -> Result<GlbDocument, GltfError> {
    import_gltf_from(Some(file), bytes, read)
}

fn import_gltf_from<B: Into<FileBytes>>(
    file: Option<&FileBytes>,
    bytes: &[u8],
    mut read: impl FnMut(&str) -> Result<B, String>,
) -> Result<GlbDocument, GltfError> {
    let mut read = |uri: &str| read(uri).map(Into::into);
    if bytes.starts_with(b"glTF") {
        let (json, bin) = glb_chunks(bytes)?;
        import_glb_parts(json, bytes, bin, file, Some(&mut read))
    } else {
        import_glb_parts(bytes, bytes, 0..0, file, Some(&mut read))
    }
}

/// Parses a binary glTF 2.0 (`.glb`) or VRM (`.vrm`) container in-memory. What it keeps in other
/// files stays unread: use [`import_gltf_file`] for that.
pub fn import_glb(bytes: &[u8]) -> Result<GlbDocument, GltfError> {
    let (json, bin) = glb_chunks(bytes)?;
    import_glb_parts(json, bytes, bin, None, None)
}

/// The JSON of a `.glb`, and where in it the binary chunk is.
fn glb_chunks(bytes: &[u8]) -> Result<(&[u8], Range<usize>), GltfError> {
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
    let mut bin = 0..0;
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
            0x004E_4942 if bin.is_empty() => bin = offset..end,
            _ => {}
        }
        offset = end;
    }

    let json_bytes = json_slice.ok_or_else(|| invalid("glb missing JSON chunk"))?;
    Ok((json_bytes, bin))
}

type ReadResource<'a> = &'a mut dyn FnMut(&str) -> Result<FileBytes, String>;

/// A buffer of a glTF file.
struct GlbBuffer {
    /// Where it is among all of them together.
    within: Range<usize>,
    /// The file that it is from, if that is known.
    from: Option<GlbOrigin>,
}

struct GlbOrigin {
    file: FileBytes,
    /// All of that file, or none if it is the one with the JSON.
    bytes: Option<Arc<Vec<u8>>>,
    /// Where in it the buffer begins.
    start: usize,
}

/// `inside` is where in `bytes`, all of the file, its own buffer is.
fn import_glb_parts(
    json_bytes: &[u8],
    bytes: &[u8],
    inside: Range<usize>,
    file: Option<&FileBytes>,
    mut read: Option<ReadResource<'_>>,
) -> Result<GlbDocument, GltfError> {
    let bin = &bytes[inside.clone()];
    let json_text = std::str::from_utf8(json_bytes).map_err(|_| GltfError::Utf8)?;
    let root = json::read(json_text).map_err(GltfError::Json)?;
    for name in array(glb_field(&root, "extensionsRequired"), "extensionsRequired")? {
        if let Some(name @ "KHR_draco_mesh_compression") = glb_str(Some(name)) {
            return Err(GltfError::Unsupported(name.into()));
        }
    }

    let own = || file.map(|file| GlbOrigin { file: file.clone(), bytes: None, start: inside.start });
    let mut buffers: Vec<GlbBuffer> = Vec::new();
    if let Some(read) = &mut read {
        let mut end = 0;
        for (i, v) in array(glb_field(&root, "buffers"), "buffers")?.iter().enumerate() {
            let p = format!("buffers[{i}]");
            let length = glb_usize(glb_field(v, "byteLength"), &member(&p, "byteLength"))?
                .ok_or_else(|| invalid(&member(&p, "byteLength")))?;
            // What packed views have for those who cannot unpack them. Often there is nothing in it, and then only a
            // view that needs it is wrong.
            let spare = meshopt_of(v).and_then(|e| glb_field(e, "fallback"));
            if matches!(spare, Some(Value::Bool(true))) || i > 0 && glb_field(v, "uri").is_none() {
                buffers.push(GlbBuffer { within: end..end, from: None });
                continue;
            }
            let outside = glb_str(glb_field(v, "uri")).map(|uri| glb_resource(uri, read)).transpose()?;
            let (actual, from) = match outside {
                Some(file) => {
                    let bytes = file.read().map_err(|e| GltfError::Resource {
                        uri: p.clone(),
                        reason: e.to_string(),
                    })?;
                    (bytes.len(), Some(GlbOrigin { file, bytes: Some(bytes), start: 0 }))
                }
                None => (bin.len(), own()),
            };
            if length > actual {
                return Err(GltfError::BinLength { declared: length, actual });
            }
            buffers.push(GlbBuffer { within: end..end + length, from });
            end += length;
        }
    } else {
        buffers.push(GlbBuffer { within: 0..bin.len(), from: own() });
    }
    // One slice holds them all. Mostly there is only one.
    let parts = buffers.iter().map(|buffer| {
        let data = match &buffer.from {
            Some(GlbOrigin { bytes: Some(bytes), .. }) => &bytes[..],
            _ => bin,
        };
        &data[..buffer.within.len()]
    });
    let parts: Vec<&[u8]> = parts.collect();
    let joined = match parts[..] {
        [one] => Cow::Borrowed(one),
        _ => Cow::Owned(parts.concat()),
    };
    let mut views = Vec::new();
    // What was packed, one after the other. Views of it begin after all buffers.
    let mut unpacked: Vec<u8> = Vec::new();
    for (i, v) in array(glb_field(&root, "bufferViews"), "bufferViews")?.iter().enumerate() {
        let p = format!("bufferViews[{i}]");
        let len = glb_usize(glb_field(v, "byteLength"), &member(&p, "byteLength"))?
            .ok_or_else(|| invalid(&member(&p, "byteLength")))?;
        let off = glb_usize(glb_field(v, "byteOffset"), &member(&p, "byteOffset"))?.unwrap_or(0);
        let stride = glb_usize(glb_field(v, "byteStride"), &member(&p, "byteStride"))?;
        let range = |v: &Value, p: &str, off: usize, len: usize| {
            let buffer = glb_usize(glb_field(v, "buffer"), &member(p, "buffer"))?.unwrap_or(0);
            let within = buffers
                .get(buffer)
                .map(|buffer| &buffer.within)
                .ok_or(GltfError::BadIndex { kind: "buffer", index: buffer })?;
            if off.checked_add(len).is_none_or(|e| e > within.len()) {
                return Err(GltfError::OutOfRange(p.to_owned()));
            }
            Ok(within.start + off..within.start + off + len)
        };
        if let Some(v) = meshopt_of(v) {
            let p = member(&p, "extensions.EXT_meshopt_compression");
            let number = |key: &str| glb_usize(glb_field(v, key), &member(&p, key));
            let needed = |key: &str| number(key)?.ok_or_else(|| invalid(&member(&p, key)));
            let bytes = range(v, &p, number("byteOffset")?.unwrap_or(0), needed("byteLength")?)?;
            let packed = Packed {
                bytes: &joined[bytes],
                stride: needed("byteStride")?,
                count: needed("count")?,
                mode: glb_str(glb_field(v, "mode")).ok_or_else(|| invalid(&member(&p, "mode")))?,
                filter: glb_str(glb_field(v, "filter")).unwrap_or("NONE"),
            };
            let bytes = unpack(&packed, len).ok_or_else(|| invalid(&p))?;
            views.push(GlbView { offset: joined.len() + unpacked.len(), length: len, stride });
            unpacked.extend(bytes);
            continue;
        }
        let within = range(v, &p, off, len)?;
        views.push(GlbView { offset: within.start, length: len, stride });
    }
    let joined = if unpacked.is_empty() {
        joined
    } else {
        let mut all = joined.into_owned();
        all.extend(unpacked);
        Cow::Owned(all)
    };
    let bin_slice = &joined[..];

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
        let sparse = glb_field(v, "sparse")
            .map(|s| {
                let p = member(&p, "sparse");
                let count = glb_usize(glb_field(s, "count"), &member(&p, "count"))?
                    .ok_or_else(|| invalid(&member(&p, "count")))?;
                let part = |key: &str, component: Option<usize>| {
                    let p = member(&p, key);
                    let v = glb_field(s, key).ok_or_else(|| invalid(&p))?;
                    let stored = glb_usize(glb_field(v, "componentType"), &member(&p, "componentType"))?;
                    Ok::<_, GltfError>(GlbSource {
                        view: glb_usize(glb_field(v, "bufferView"), &member(&p, "bufferView"))?,
                        offset: glb_usize(glb_field(v, "byteOffset"), &member(&p, "byteOffset"))?.unwrap_or(0),
                        component: component.or(stored).ok_or_else(|| invalid(&p))?,
                        count,
                    })
                };
                Ok::<_, GltfError>(GlbSparse {
                    indices: part("indices", None)?,
                    values: part("values", Some(component))?,
                })
            })
            .transpose()?;
        accessors.push(GlbAccessor {
            source: GlbSource { view, offset: off, component, count },
            kind,
            normalized,
            sparse,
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
            let range = view.offset..view.offset + view.length;
            let holds = |b: &&GlbBuffer| b.within.start <= range.start && range.end <= b.within.end;
            // It stays in its file, if there is one.
            let place = buffers.iter().find(holds).and_then(|buffer| {
                let from = buffer.from.as_ref()?;
                let start = from.start + range.start - buffer.within.start;
                let whole = from.bytes.as_ref().map_or(bytes, |bytes| &bytes[..]);
                from.file.part(whole, start..start + range.len())
            });
            place.unwrap_or_else(|| bin_slice[range].into())
        } else if let (Some(uri), Some(read)) = (&uri, &mut read) {
            glb_resource(uri, read)?
        } else {
            FileBytes::from(Vec::new())
        };
        images.push(GlbImage { name, mime_type, uri, data });
    }

    let ways = array(glb_field(&root, "samplers"), "samplers")?
        .iter()
        .enumerate()
        .map(|(i, v)| parse_glb_sampler(v, &format!("samplers[{i}]")))
        .collect::<Result<Vec<_>, _>>()?;

    let mut textures = Vec::new();
    let mut samplers = Vec::new();
    for (i, v) in array(glb_field(&root, "textures"), "textures")?.iter().enumerate() {
        let p = format!("textures[{i}]");
        // Files with KTX2 pictures may name a PNG or JPEG too, for those who cannot read them.
        let ktx2 = glb_field(v, "extensions").and_then(|e| glb_field(e, "KHR_texture_basisu"));
        let src = match glb_usize(ktx2.and_then(|e| glb_field(e, "source")), &member(&p, "source"))? {
            Some(source) => Some(source),
            None => glb_usize(glb_field(v, "source"), &member(&p, "source"))?,
        };
        if let Some(s) = src
            && s >= images.len() {
                return Err(GltfError::BadIndex { kind: "image", index: s });
            }
        textures.push(src);
        samplers.push(match glb_usize(glb_field(v, "sampler"), &member(&p, "sampler"))? {
            Some(s) => *ways.get(s).ok_or(GltfError::BadIndex { kind: "sampler", index: s })?,
            None => GlbSampler::default(),
        });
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
        parse_glb_extensions(v, &p, textures.len(), &mut m)?;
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
            if !(4..=6).contains(&mode) {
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
            let texcoords_1 = match glb_usize(glb_field(attrs, "TEXCOORD_1"), &member(&pp, "attributes.TEXCOORD_1"))? {
                Some(ti) => glb_read_f32_vec::<2>(ti, &accessors, &views, bin_slice)?,
                None => Vec::new(),
            };
            let colors = match glb_usize(glb_field(attrs, "COLOR_0"), &member(&pp, "attributes.COLOR_0"))? {
                Some(ci) => glb_read_colors(ci, &accessors, &views, bin_slice)?,
                None => Vec::new(),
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
            let indices = glb_triangles(mode, indices);
            let names = array(glb_field(v, "extras").and_then(|extras| glb_field(extras, "targetNames")), "").unwrap_or_default();
            let mut morph_targets = Vec::new();
            for (ti, tv) in array(glb_field(pv, "targets"), &member(&pp, "targets"))?.iter().enumerate() {
                let part = |key: &str| -> Result<Vec<[f32; 3]>, GltfError> {
                    let path = format!("{pp}.targets[{ti}].{key}");
                    let Some(ai) = glb_usize(glb_field(tv, key), &path)? else {
                        return Ok(Vec::new());
                    };
                    let part = glb_read_f32_vec::<3>(ai, &accessors, &views, bin_slice)?;
                    if part.len() == positions.len() { Ok(part) } else { Err(invalid(&path)) }
                };
                morph_targets.push(GlbMorphTarget {
                    name: glb_str(names.get(ti)).filter(|name| !name.is_empty()).map(str::to_owned),
                    positions: part("POSITION")?,
                    normals: part("NORMAL")?,
                    tangents: part("TANGENT")?,
                });
            }
            let material = glb_usize(glb_field(pv, "material"), &member(&pp, "material"))?;
            if let Some(mat_idx) = material
                && mat_idx >= materials.len() {
                    return Err(GltfError::BadIndex { kind: "material", index: mat_idx });
                }
            primitives.push(GlbPrimitive {
                positions,
                normals,
                texcoords,
                texcoords_1,
                colors,
                tangents,
                joints,
                weights,
                indices,
                material,
                morph_targets,
            });
        }
        let morph_weights = glb_weights(glb_field(v, "weights"), &member(&p, "weights"))?.unwrap_or_default();
        meshes_out.push(GlbMesh { name, primitives, morph_weights });
    }

    let raw_nodes = array(glb_field(&root, "nodes"), "nodes")?;
    let mut parents = vec![None; raw_nodes.len()];
    let mut nodes_out = Vec::with_capacity(raw_nodes.len());
    for (ni, nv) in raw_nodes.iter().enumerate() {
        let np = format!("nodes[{ni}]");
        let mesh = glb_usize(glb_field(nv, "mesh"), &member(&np, "mesh"))?;
        if let Some(m) = mesh
            && m >= meshes_out.len() {
                return Err(GltfError::BadIndex { kind: "mesh", index: m });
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
        let mut simpler = Vec::new();
        if let Some(versions) = glb_extension(nv, "MSFT_lod") {
            let p = member(&np, "extensions.MSFT_lod.ids");
            for version in array(glb_field(versions, "ids"), &p)? {
                let version = glb_usize(Some(version), &p)?.ok_or_else(|| invalid(&p))?;
                if version >= raw_nodes.len() {
                    return Err(GltfError::BadIndex { kind: "node", index: version });
                }
                simpler.push(version);
            }
        }
        let (place, local_matrix) = if let Some(m) = glb_f32_array::<16>(glb_field(nv, "matrix"), &member(&np, "matrix"))? {
            let rows = [
                [f64::from(m[0]), f64::from(m[4]), f64::from(m[8]), f64::from(m[12])],
                [f64::from(m[1]), f64::from(m[5]), f64::from(m[9]), f64::from(m[13])],
                [f64::from(m[2]), f64::from(m[6]), f64::from(m[10]), f64::from(m[14])],
                [f64::from(m[3]), f64::from(m[7]), f64::from(m[11]), f64::from(m[15])],
            ];
            (glb_place(&rows), rows)
        } else {
            let t = glb_f32_array::<3>(glb_field(nv, "translation"), &member(&np, "translation"))?
                .unwrap_or([0.0, 0.0, 0.0]);
            let r = glb_f32_array::<4>(glb_field(nv, "rotation"), &member(&np, "rotation"))?
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let s = glb_f32_array::<3>(glb_field(nv, "scale"), &member(&np, "scale"))?
                .unwrap_or([1.0, 1.0, 1.0]);
            (GlbPlace { translation: t, rotation: r, scale: s }, glb_trs_to_mat4(t, r, s))
        };
        nodes_out.push(GlbNode {
            name: glb_str(glb_field(nv, "name")).map(str::to_owned),
            parent: None,
            mesh,
            skin,
            morph_weights: glb_weights(glb_field(nv, "weights"), &member(&np, "weights"))?,
            simpler,
            place,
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

    let mut skins = Vec::new();
    for (si, v) in array(glb_field(&root, "skins"), "skins")?.iter().enumerate() {
        let p = format!("skins[{si}]");
        let mut joints = Vec::new();
        for joint in array(glb_field(v, "joints"), &member(&p, "joints"))? {
            let joint = glb_usize(Some(joint), &member(&p, "joints"))?.ok_or_else(|| invalid(&member(&p, "joints")))?;
            if joint >= nodes_out.len() {
                return Err(GltfError::BadIndex { kind: "node", index: joint });
            }
            joints.push(joint);
        }
        let key = member(&p, "inverseBindMatrices");
        let inverse_bind = match glb_usize(glb_field(v, "inverseBindMatrices"), &key)? {
            Some(ai) => {
                let columns = glb_read_f32_vec::<16>(ai, &accessors, &views, bin_slice)?;
                if columns.len() < joints.len() {
                    return Err(invalid(&key));
                }
                let rows = |m: &[f32; 16]| {
                    std::array::from_fn(|r| std::array::from_fn(|c| f64::from(m[c * 4 + r])))
                };
                columns[..joints.len()].iter().map(rows).collect()
            }
            None => vec![glb_trs_to_mat4([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3]); joints.len()],
        };
        skins.push(GlbSkin { name: glb_str(glb_field(v, "name")).map(str::to_owned), joints, inverse_bind });
    }
    if let Some(skin) = nodes_out.iter().filter_map(|n| n.skin).find(|&s| s >= skins.len()) {
        return Err(GltfError::BadIndex { kind: "skin", index: skin });
    }

    let mut animations = Vec::new();
    for (ai, v) in array(glb_field(&root, "animations"), "animations")?.iter().enumerate() {
        let p = format!("animations[{ai}]");
        let samplers = array(glb_field(v, "samplers"), &member(&p, "samplers"))?;
        let mut tracks = Vec::new();
        for (ci, channel) in array(glb_field(v, "channels"), &member(&p, "channels"))?.iter().enumerate() {
            let p = format!("{p}.channels[{ci}]");
            let target = glb_field(channel, "target").ok_or_else(|| invalid(&member(&p, "target")))?;
            // Extensions animate other things than nodes.
            let Some(node) = glb_usize(glb_field(target, "node"), &member(&p, "target.node"))? else {
                continue;
            };
            let moved = nodes_out.get(node).ok_or(GltfError::BadIndex { kind: "node", index: node })?;
            let sampler = glb_usize(glb_field(channel, "sampler"), &member(&p, "sampler"))?
                .ok_or_else(|| invalid(&member(&p, "sampler")))?;
            let sampler = samplers
                .get(sampler)
                .ok_or(GltfError::BadIndex { kind: "animation sampler", index: sampler })?;
            let accessor = |key: &str| {
                glb_usize(glb_field(sampler, key), &member(&p, key))?.ok_or_else(|| invalid(&member(&p, key)))
            };
            let interpolation = match glb_str(glb_field(sampler, "interpolation")) {
                None | Some("LINEAR") => GlbInterpolation::Linear,
                Some("STEP") => GlbInterpolation::Step,
                Some("CUBICSPLINE") => GlbInterpolation::CubicSpline,
                Some(_) => return Err(invalid(&member(&p, "interpolation"))),
            };
            let times = glb_read_f32_vec::<1>(accessor("input")?, &accessors, &views, bin_slice)?;
            let times: Vec<f32> = times.into_iter().flatten().collect();
            if times.is_empty() || times[0] < 0.0 || times.windows(2).any(|pair| pair[1] < pair[0]) {
                return Err(invalid(&member(&p, "input")));
            }
            let output = accessor("output")?;
            let path = glb_str(glb_field(target, "path")).ok_or_else(|| invalid(&member(&p, "target.path")))?;
            let (values, per_key) = match path {
                "translation" | "scale" => {
                    let values = glb_read_f32_vec::<3>(output, &accessors, &views, bin_slice)?;
                    let count = values.len();
                    let kind = if path == "scale" { GlbTrackValues::Scale } else { GlbTrackValues::Translation };
                    (kind(values), (count, 1))
                }
                "rotation" => {
                    let values = glb_read_f32_vec::<4>(output, &accessors, &views, bin_slice)?;
                    let count = values.len();
                    (GlbTrackValues::Rotation(values), (count, 1))
                }
                "weights" => {
                    let values = glb_read_f32_vec::<1>(output, &accessors, &views, bin_slice)?;
                    let mesh = moved.mesh.map(|mesh| &meshes_out[mesh].primitives);
                    let parts = mesh.and_then(|parts| parts.first()).map_or(0, |part| part.morph_targets.len());
                    let count = values.len();
                    (GlbTrackValues::MorphWeights(values.into_iter().flatten().collect()), (count, parts))
                }
                _ => continue,
            };
            let keys = times.len() * if interpolation == GlbInterpolation::CubicSpline { 3 } else { 1 };
            if per_key.0 != keys * per_key.1 {
                return Err(invalid(&member(&p, "output")));
            }
            tracks.push(GlbTrack { node, interpolation, times, values });
        }
        animations.push(GlbAnimation { name: glb_str(glb_field(v, "name")).map(str::to_owned), tracks });
    }

    // The scene the file opens with. A file without scenes shows everything.
    let scenes = array(glb_field(&root, "scenes"), "scenes")?;
    let mut shown = vec![scenes.is_empty(); nodes_out.len()];
    let opened = glb_usize(glb_field(&root, "scene"), "scene")?.unwrap_or(0);
    if let Some(scene) = scenes.get(opened) {
        for root in array(glb_field(scene, "nodes"), "scenes.nodes")? {
            let root = glb_usize(Some(root), "scenes.nodes")?.ok_or_else(|| invalid("scenes.nodes"))?;
            *shown.get_mut(root).ok_or(GltfError::BadIndex { kind: "node", index: root })? = true;
        }
        for start in 0..nodes_out.len() {
            let mut above = std::iter::successors(Some(start), |&n| nodes_out[n].parent);
            // Only roots are marked so far, or nodes that hang below one.
            shown[start] = above.any(|n| shown[n]);
        }
    } else if !scenes.is_empty() {
        return Err(GltfError::BadIndex { kind: "scene", index: opened });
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
        samplers,
        images,
        skins,
        animations,
        shown,
        vrm,
    })
}
