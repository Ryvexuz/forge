//! glTF 2.0 loader. The bytes are parsed by the `gltf` crate (MIT OR Apache-2.0); this module turns
//! the result into meshes and metallic-roughness materials the rasterizer can draw.
//!
//! Supported: the default scene, node trees with a matrix or with translation/rotation/scale, triangle
//! primitives, positions, normals, the first texture coordinate, indices, and metallic-roughness
//! materials including base-color and metallic-roughness textures (PNG or JPEG, decoded here).
//! Not supported, and refused by name when a primitive uses them: any primitive mode other than
//! TRIANGLES. Skins, animations, morph targets and punctual lights are ignored.

use crate::math::{Mat4, Vec3};
use crate::mesh::Mesh;
use crate::pbr::{Coverage, PbrMaterial, RgbaTexture};
use std::fmt;

/// One drawable primitive in world space.
#[derive(Clone, Debug)]
pub struct GltfPrimitive {
    pub mesh: Mesh,
    pub material: PbrMaterial,
    pub model: Mat4,
    pub name: String,
}

/// Why a glTF file was refused. Nothing here panics on a bad file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GltfError {
    /// The crate could not parse the JSON, GLB or an embedded image.
    Parse(String),
    /// The file parsed, but a value this loader does not accept is present.
    Unsupported(String),
    /// A buffer, index or texture does not match what it claims.
    BadData(String),
}

impl fmt::Display for GltfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GltfError::Parse(s) => write!(f, "glTF parse error: {s}"),
            GltfError::Unsupported(s) => write!(f, "glTF unsupported: {s}"),
            GltfError::BadData(s) => write!(f, "glTF bad data: {s}"),
        }
    }
}

impl std::error::Error for GltfError {}

/// Loads the default scene from a glTF JSON or GLB byte slice. External file URIs are resolved
/// against the process's current directory; a self-contained file (buffers as data URIs, or a GLB)
/// does not touch the disk.
pub fn load_gltf(bytes: &[u8]) -> Result<Vec<GltfPrimitive>, GltfError> {
    let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| GltfError::Parse(e.to_string()))?;
    let document = gltf.document;
    let version = document.as_json().asset.version.as_str();
    if version != "2.0" {
        return Err(GltfError::BadData(format!(
            "asset.version is {version}, only 2.0 is supported"
        )));
    }
    let buffers = load_buffers(&document, gltf.blob)?;
    let images = load_images(&document, &buffers)?;
    let scene = document
        .default_scene()
        .ok_or_else(|| GltfError::BadData("the file has no default scene".into()))?;
    let mut out = Vec::new();
    for node in scene.nodes() {
        walk(node, Mat4::IDENTITY, &buffers, &images, &mut out)?;
    }
    Ok(out)
}

fn load_buffers(
    document: &gltf::Document,
    mut blob: Option<Vec<u8>>,
) -> Result<Vec<Vec<u8>>, GltfError> {
    let mut buffers = Vec::new();
    for buffer in document.buffers() {
        let mut data = match buffer.source() {
            gltf::buffer::Source::Bin => blob
                .take()
                .ok_or_else(|| GltfError::BadData("GLB is missing its binary chunk".into()))?,
            gltf::buffer::Source::Uri(uri) => {
                if !uri.starts_with("data:") {
                    return Err(GltfError::Parse(
                        "external buffer references are not supported".into(),
                    ));
                }
                read_uri(uri)?
            }
        };
        while data.len() % 4 != 0 {
            data.push(0);
        }
        if data.len() < buffer.length() {
            return Err(GltfError::BadData(format!(
                "buffer {} is {} bytes, expected {}",
                buffer.index(),
                data.len(),
                buffer.length()
            )));
        }
        buffers.push(data);
    }
    Ok(buffers)
}

fn load_images(
    document: &gltf::Document,
    buffers: &[Vec<u8>],
) -> Result<Vec<RgbaTexture>, GltfError> {
    let mut images = Vec::new();
    for image in document.images() {
        let encoded = match image.source() {
            gltf::image::Source::View { view, .. } => {
                let buf = buffers.get(view.buffer().index()).ok_or_else(|| {
                    GltfError::BadData(format!("image {} names a missing buffer", image.index()))
                })?;
                let start = view.offset();
                let end = start.saturating_add(view.length());
                buf.get(start..end)
                    .ok_or_else(|| {
                        GltfError::BadData(format!("image {} view is out of range", image.index()))
                    })?
                    .to_vec()
            }
            gltf::image::Source::Uri { uri, .. } => {
                // `gltf::import_slice` refused filesystem image paths. Keep that refusal.
                if !uri.starts_with("data:") {
                    return Err(GltfError::Parse(
                        "external image references are not supported".into(),
                    ));
                }
                read_uri(uri)?
            }
        };
        let picture =
            picture_ingress::decode(&encoded, &picture_ingress::Limits::textures(), false)
                .map_err(|e| GltfError::BadData(format!("image {}: {e}", image.index())))?;
        images.push(RgbaTexture {
            width: picture.width,
            height: picture.height,
            rgba: picture.to_rgba8(),
        });
    }
    Ok(images)
}

fn read_uri(uri: &str) -> Result<Vec<u8>, GltfError> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let payload = rest
            .split_once(";base64,")
            .map(|(_, data)| data)
            .unwrap_or(rest);
        return decode_base64(payload).map_err(GltfError::Parse);
    }
    if uri.contains(':') {
        return Err(GltfError::Parse(format!("unsupported URI scheme in {uri}")));
    }
    std::fs::read(uri).map_err(|e| GltfError::Parse(e.to_string()))
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.len() % 4 != 0 {
        return Err("base64 length is not a multiple of 4".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        let n = [
            val(chunk[0]).ok_or("bad base64")?,
            val(chunk[1]).ok_or("bad base64")?,
            if chunk[2] == b'=' {
                0
            } else {
                val(chunk[2]).ok_or("bad base64")?
            },
            if chunk[3] == b'=' {
                0
            } else {
                val(chunk[3]).ok_or("bad base64")?
            },
        ];
        let triple = (u32::from(n[0]) << 18)
            | (u32::from(n[1]) << 12)
            | (u32::from(n[2]) << 6)
            | u32::from(n[3]);
        out.push((triple >> 16) as u8);
        if pad < 2 {
            out.push((triple >> 8) as u8);
        }
        if pad < 1 {
            out.push(triple as u8);
        }
    }
    Ok(out)
}

/// [`load_gltf`] with glTF `alphaMode: BLEND` materials mapped to [`Coverage::Blend`], so they are
/// alpha-blended instead of drawn opaque. Every other field, and every other alpha mode, is exactly
/// what [`load_gltf`] returns; `load_gltf` itself keeps mapping BLEND to [`Coverage::BlendAsOpaque`].
pub fn load_gltf_with_blending(bytes: &[u8]) -> Result<Vec<GltfPrimitive>, GltfError> {
    let mut prims = load_gltf(bytes)?;
    for prim in &mut prims {
        // `load_material` produces `BlendAsOpaque` only for `AlphaMode::Blend`.
        if prim.material.coverage == Coverage::BlendAsOpaque {
            prim.material.coverage = Coverage::Blend;
        }
    }
    Ok(prims)
}

fn walk(
    node: gltf::Node<'_>,
    parent: Mat4,
    buffers: &[Vec<u8>],
    images: &[RgbaTexture],
    out: &mut Vec<GltfPrimitive>,
) -> Result<(), GltfError> {
    let local = transform_of(node.transform());
    let world = parent.mul(&local);
    if let Some(mesh) = node.mesh() {
        let mesh_name = mesh.name().unwrap_or("").to_string();
        for prim in mesh.primitives() {
            out.push(load_primitive(&prim, world, &mesh_name, buffers, images)?);
        }
    }
    let children: Vec<_> = node.children().collect();
    for child in children {
        walk(child, world, buffers, images, out)?;
    }
    Ok(())
}

fn transform_of(t: gltf::scene::Transform) -> Mat4 {
    match t {
        gltf::scene::Transform::Matrix { matrix } => {
            // glTF stores columns. Our matrix is row-major and multiplies a column vector.
            let mut m = Mat4::IDENTITY;
            for col in 0..4 {
                for row in 0..4 {
                    m.m[row][col] = matrix[col][row];
                }
            }
            m
        }
        gltf::scene::Transform::Decomposed {
            translation,
            rotation,
            scale,
        } => {
            let t = Mat4::translation(Vec3::new(translation[0], translation[1], translation[2]));
            let r = quat_to_mat(rotation);
            let s = scale_mat(scale);
            t.mul(&r).mul(&s)
        }
    }
}

fn quat_to_mat(q: [f32; 4]) -> Mat4 {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let (x2, y2, z2) = (x + x, y + y, z + z);
    let (xx, xy, xz) = (x * x2, x * y2, x * z2);
    let (yy, yz, zz) = (y * y2, y * z2, z * z2);
    let (wx, wy, wz) = (w * x2, w * y2, w * z2);
    Mat4 {
        m: [
            [1.0 - (yy + zz), xy - wz, xz + wy, 0.0],
            [xy + wz, 1.0 - (xx + zz), yz - wx, 0.0],
            [xz - wy, yz + wx, 1.0 - (xx + yy), 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    }
}

fn scale_mat(s: [f32; 3]) -> Mat4 {
    let mut m = Mat4::IDENTITY;
    m.m[0][0] = s[0];
    m.m[1][1] = s[1];
    m.m[2][2] = s[2];
    m
}

fn load_primitive(
    prim: &gltf::Primitive<'_>,
    model: Mat4,
    mesh_name: &str,
    buffers: &[Vec<u8>],
    images: &[RgbaTexture],
) -> Result<GltfPrimitive, GltfError> {
    if prim.mode() != gltf::mesh::Mode::Triangles {
        return Err(GltfError::Unsupported(format!(
            "primitive mode {:?} is not TRIANGLES",
            prim.mode()
        )));
    }
    let reader = prim.reader(|buffer| buffers.get(buffer.index()).map(Vec::as_slice));
    let positions: Vec<[f32; 3]> = reader
        .read_positions()
        .ok_or_else(|| GltfError::BadData("a primitive has no POSITION accessor".into()))?
        .collect();
    if positions.is_empty() || positions.iter().any(|p| p.iter().any(|c| !c.is_finite())) {
        return Err(GltfError::BadData(
            "POSITION values must be finite and not empty".into(),
        ));
    }
    let normals: Vec<[f32; 3]> = reader
        .read_normals()
        .map(|it| it.collect())
        .unwrap_or_default();
    if !normals.is_empty() && normals.len() != positions.len() {
        return Err(GltfError::BadData(format!(
            "{} normals for {} positions",
            normals.len(),
            positions.len()
        )));
    }
    if normals.iter().any(|n| n.iter().any(|c| !c.is_finite())) {
        return Err(GltfError::BadData("a normal is not finite".into()));
    }
    let uvs: Vec<[f32; 2]> = reader
        .read_tex_coords(0)
        .map(|set| set.into_f32().collect())
        .unwrap_or_default();
    if !uvs.is_empty() && uvs.len() != positions.len() {
        return Err(GltfError::BadData(format!(
            "{} texture coordinates for {} positions",
            uvs.len(),
            positions.len()
        )));
    }
    let indices: Vec<u32> = match reader.read_indices() {
        Some(iter) => iter.into_u32().collect(),
        None => (0..positions.len() as u32).collect(),
    };
    if indices.len() % 3 != 0 || indices.is_empty() {
        return Err(GltfError::BadData(format!(
            "index count {} is not a positive multiple of 3",
            indices.len()
        )));
    }
    let n = positions.len() as u32;
    if let Some(bad) = indices.iter().find(|&&i| i >= n) {
        return Err(GltfError::BadData(format!(
            "index {bad} is out of range for {n} positions"
        )));
    }
    let mut mesh = Mesh::default();
    mesh.positions = positions
        .into_iter()
        .map(|p| Vec3::new(p[0], p[1], p[2]))
        .collect();
    mesh.normals = normals
        .into_iter()
        .map(|v| Vec3::new(v[0], v[1], v[2]).normalize_recip())
        .collect();
    mesh.uvs = uvs;
    mesh.triangles = indices
        .chunks_exact(3)
        .map(|c| [c[0], c[1], c[2]])
        .collect();
    let material = load_material(&prim.material(), images)?;
    Ok(GltfPrimitive {
        mesh,
        material,
        model,
        name: mesh_name.to_string(),
    })
}

fn load_material(
    mat: &gltf::Material<'_>,
    images: &[RgbaTexture],
) -> Result<PbrMaterial, GltfError> {
    let pbr = mat.pbr_metallic_roughness();
    let factor = pbr.base_color_factor();
    let mut material = PbrMaterial::gltf_default();
    material.base_color = [factor[0], factor[1], factor[2]];
    material.alpha = factor[3];
    material.metallic = pbr.metallic_factor();
    material.roughness = pbr.roughness_factor();
    material.emissive = mat.emissive_factor();
    material.double_sided = mat.double_sided();
    material.coverage = match mat.alpha_mode() {
        gltf::material::AlphaMode::Opaque => Coverage::Opaque,
        gltf::material::AlphaMode::Mask => Coverage::Mask {
            cutoff: mat.alpha_cutoff().unwrap_or(0.5),
        },
        gltf::material::AlphaMode::Blend => Coverage::BlendAsOpaque,
    };
    if let Some(info) = pbr.base_color_texture() {
        material.base_color_tex = Some(take_image(
            info.texture().source().index(),
            images,
            "base color",
        )?);
    }
    if let Some(info) = pbr.metallic_roughness_texture() {
        material.metallic_roughness_tex = Some(take_image(
            info.texture().source().index(),
            images,
            "metallic-roughness",
        )?);
    }
    Ok(material)
}

fn take_image(index: usize, images: &[RgbaTexture], name: &str) -> Result<RgbaTexture, GltfError> {
    images
        .get(index)
        .cloned()
        .ok_or_else(|| GltfError::BadData(format!("{name} texture source {index} is missing")))
}
