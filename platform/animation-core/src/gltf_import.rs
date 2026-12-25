//! Minimal std-only glTF 2.0 skeleton, skin, and animation clip importer.

use crate::clip::{AnimationClip, JointTrack};
use crate::math::{Mat4, Quat, Transform, Vec3};
use crate::skeleton::{Joint, Skeleton};
use crate::AnimError;
use foundation::json::{JsonValue, parse_json};
use std::collections::BTreeMap;

/// Imported rigged character asset returned by `import_rigged_gltf`.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedCharacter {
    pub skeleton: Skeleton,
    pub skin_count: usize,
    pub clips: Vec<AnimationClip>,
}

trait GltfJsonExt {
    fn as_obj(&self) -> Result<&BTreeMap<String, JsonValue>, AnimError>;
    fn as_arr(&self) -> Result<&[JsonValue], AnimError>;
    fn as_gltf_str(&self) -> Result<&str, AnimError>;
    fn as_gltf_usize(&self) -> Result<usize, AnimError>;
    fn as_gltf_f64(&self) -> Result<f64, AnimError>;
}

impl GltfJsonExt for JsonValue {
    fn as_obj(&self) -> Result<&BTreeMap<String, JsonValue>, AnimError> {
        self.as_object()
            .ok_or_else(|| AnimError::MalformedFormat("expected JSON object".into()))
    }

    fn as_arr(&self) -> Result<&[JsonValue], AnimError> {
        self.as_array()
            .ok_or_else(|| AnimError::MalformedFormat("expected JSON array".into()))
    }

    fn as_gltf_str(&self) -> Result<&str, AnimError> {
        self.as_str()
            .ok_or_else(|| AnimError::MalformedFormat("expected JSON string".into()))
    }

    fn as_gltf_usize(&self) -> Result<usize, AnimError> {
        self.as_usize()
            .ok_or_else(|| AnimError::MalformedFormat("expected non-negative integer".into()))
    }

    fn as_gltf_f64(&self) -> Result<f64, AnimError> {
        self.as_f64()
            .ok_or_else(|| AnimError::MalformedFormat("expected finite JSON number".into()))
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, AnimError> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(AnimError::MalformedFormat("invalid base64 byte".into())),
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1u32 << bits) - 1;
        }
    }
    Ok(out)
}

fn read_accessor_f32s(
    accessor_idx: usize,
    accessors: &[JsonValue],
    views: &[JsonValue],
    buffers: &[Vec<u8>],
) -> Result<(usize, String, Vec<f32>), AnimError> {
    let acc = accessors
        .get(accessor_idx)
        .ok_or_else(|| AnimError::MalformedFormat("accessor index out of range".into()))?
        .as_obj()?;
    let comp_type = acc
        .get("componentType")
        .ok_or_else(|| AnimError::MalformedFormat("missing componentType".into()))?
        .as_gltf_usize()?;
    if comp_type != 5126 {
        return Err(AnimError::MalformedFormat(format!(
            "only FLOAT (5126) accessors supported, got {comp_type}"
        )));
    }
    let count = acc
        .get("count")
        .ok_or_else(|| AnimError::MalformedFormat("missing accessor count".into()))?
        .as_gltf_usize()?;
    let acc_type = acc
        .get("type")
        .ok_or_else(|| AnimError::MalformedFormat("missing accessor type".into()))?
        .as_gltf_str()?
        .to_owned();
    let lanes = match acc_type.as_str() {
        "SCALAR" => 1,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT4" => 16,
        other => {
            return Err(AnimError::MalformedFormat(format!(
                "unsupported accessor type '{other}'"
            )))
        }
    };
    let bv_idx = acc
        .get("bufferView")
        .ok_or_else(|| AnimError::MalformedFormat("missing bufferView".into()))?
        .as_gltf_usize()?;
    let bv = views
        .get(bv_idx)
        .ok_or_else(|| AnimError::MalformedFormat("bufferView out of range".into()))?
        .as_obj()?;
    let buf_idx = bv
        .get("buffer")
        .ok_or_else(|| AnimError::MalformedFormat("missing buffer index".into()))?
        .as_gltf_usize()?;
    let buf = buffers
        .get(buf_idx)
        .ok_or_else(|| AnimError::MalformedFormat("buffer index out of range".into()))?;
    let bv_offset = bv.get("byteOffset").map(JsonValue::as_gltf_usize).transpose()?.unwrap_or(0);
    let acc_offset = acc.get("byteOffset").map(JsonValue::as_gltf_usize).transpose()?.unwrap_or(0);
    let start = bv_offset + acc_offset;
    let floats = count * lanes;
    let byte_len = floats * 4;
    let slice = buf
        .get(start..start + byte_len)
        .ok_or_else(|| AnimError::MalformedFormat("accessor slice exceeds buffer".into()))?;
    let mut out = Vec::with_capacity(floats);
    for chunk in slice.as_chunks::<4>().0 {
        let v = f32::from_le_bytes(*chunk);
        if !v.is_finite() {
            return Err(AnimError::NonFinite("accessor contains non-finite float".into()));
        }
        out.push(v);
    }
    Ok((count, acc_type, out))
}

/// Imports a rigged glTF 2.0 JSON document (with inline data URI or external `bin_bytes`).
pub fn import_rigged_gltf(gltf_text: &str, external_bin: &[u8]) -> Result<ImportedCharacter, AnimError> {
    let root = parse_json(gltf_text).map_err(|e| AnimError::MalformedFormat(e.0))?;
    let obj = root.as_obj()?;

    for key in ["extensionsRequired", "extensionsUsed"] {
        if let Some(ext_val) = obj.get(key)
            && let Some(ext) = ext_val.as_arr()?.first() {
                return Err(AnimError::UnsupportedExtension(ext.as_gltf_str()?.to_owned()));
            }
    }

    let mut buffers = Vec::new();
    if let Some(bufs) = obj.get("buffers") {
        for b in bufs.as_arr()? {
            let bobj = b.as_obj()?;
            match bobj.get("uri") {
                Some(uri) => {
                    let u = uri.as_gltf_str()?;
                    if let Some((_, payload)) = u.split_once(";base64,") {
                        buffers.push(decode_base64(payload)?);
                    } else {
                        buffers.push(external_bin.to_vec());
                    }
                }
                None => buffers.push(external_bin.to_vec()),
            }
        }
    }

    let views = obj
        .get("bufferViews")
        .map(JsonValue::as_arr)
        .transpose()?
        .unwrap_or(&[]);
    let accessors = obj
        .get("accessors")
        .map(JsonValue::as_arr)
        .transpose()?
        .unwrap_or(&[]);
    let nodes = obj
        .get("nodes")
        .ok_or_else(|| AnimError::MalformedFormat("glTF missing nodes".into()))?
        .as_arr()?;

    let skins = obj
        .get("skins")
        .ok_or_else(|| AnimError::MalformedFormat("glTF missing skins".into()))?
        .as_arr()?;
    if skins.is_empty() {
        return Err(AnimError::MalformedFormat("glTF skins array is empty".into()));
    }
    let skin0 = skins[0].as_obj()?;
    let skin_joints: Vec<usize> = skin0
        .get("joints")
        .ok_or_else(|| AnimError::MalformedFormat("skin missing joints".into()))?
        .as_arr()?
        .iter()
        .map(JsonValue::as_gltf_usize)
        .collect::<Result<Vec<_>, _>>()?;

    let inv_binds: Vec<Mat4> = if let Some(ibm_acc) = skin0.get("inverseBindMatrices") {
        let (count, acc_type, vals) =
            read_accessor_f32s(ibm_acc.as_gltf_usize()?, accessors, views, &buffers)?;
        if acc_type != "MAT4" || count != skin_joints.len() {
            return Err(AnimError::MalformedFormat(
                "inverseBindMatrices count/type mismatch".into(),
            ));
        }
        vals.as_chunks::<16>()
            .0
            .iter()
            .map(|m| {
                let mut cols = [[0.0f64; 4]; 4];
                for c in 0..4 {
                    for r in 0..4 {
                        cols[c][r] = f64::from(m[c * 4 + r]);
                    }
                }
                Mat4 { cols }
            })
            .collect()
    } else {
        vec![Mat4::IDENTITY; skin_joints.len()]
    };

    // Map glTF node index -> skeleton joint index.
    let mut node_to_joint = BTreeMap::new();
    for (ji, &ni) in skin_joints.iter().enumerate() {
        node_to_joint.insert(ni, ji);
    }
    let mut parent_node = vec![None; nodes.len()];
    for (ni, n) in nodes.iter().enumerate() {
        if let Some(children) = n.as_obj()?.get("children") {
            for ch in children.as_arr()? {
                let ci = ch.as_gltf_usize()?;
                if ci < parent_node.len() {
                    parent_node[ci] = Some(ni);
                }
            }
        }
    }

    let mut joints = Vec::with_capacity(skin_joints.len());
    for (ji, &ni) in skin_joints.iter().enumerate() {
        let nobj = nodes
            .get(ni)
            .ok_or_else(|| AnimError::MalformedFormat("skin joint node out of range".into()))?
            .as_obj()?;
        let name = match nobj.get("name") {
            Some(v) => v.as_gltf_str()?.to_owned(),
            None => format!("joint_{ji}"),
        };
        let parent = parent_node[ni].and_then(|pn| node_to_joint.get(&pn).copied());
        let translation = match nobj.get("translation") {
            Some(v) => {
                let a = v.as_arr()?;
                Vec3::new(a[0].as_gltf_f64()?, a[1].as_gltf_f64()?, a[2].as_gltf_f64()?)
            }
            None => Vec3::ZERO,
        };
        let rotation = match nobj.get("rotation") {
            Some(v) => {
                let a = v.as_arr()?;
                Quat::new(
                    a[0].as_gltf_f64()?,
                    a[1].as_gltf_f64()?,
                    a[2].as_gltf_f64()?,
                    a[3].as_gltf_f64()?,
                )
                .normalized()
            }
            None => Quat::IDENTITY,
        };
        let scale = match nobj.get("scale") {
            Some(v) => {
                let a = v.as_arr()?;
                Vec3::new(a[0].as_gltf_f64()?, a[1].as_gltf_f64()?, a[2].as_gltf_f64()?)
            }
            None => Vec3::ONE,
        };
        joints.push(Joint {
            name,
            parent,
            rest: Transform {
                translation,
                rotation,
                scale,
            },
            inverse_bind: inv_binds[ji],
        });
    }
    let skeleton = Skeleton::new(joints)?;

    let mut clips = Vec::new();
    if let Some(anims) = obj.get("animations") {
        for (ai, anim) in anims.as_arr()?.iter().enumerate() {
            let aobj = anim.as_obj()?;
            let name = match aobj.get("name") {
                Some(v) => v.as_gltf_str()?.to_owned(),
                None => format!("clip_{ai}"),
            };
            let samplers = aobj
                .get("samplers")
                .ok_or_else(|| AnimError::MalformedFormat("animation missing samplers".into()))?
                .as_arr()?;
            let channels = aobj
                .get("channels")
                .ok_or_else(|| AnimError::MalformedFormat("animation missing channels".into()))?
                .as_arr()?;

            let mut track_map: BTreeMap<usize, JointTrack> = BTreeMap::new();
            let mut max_time = 0.0f64;

            for ch in channels {
                let cobj = ch.as_obj()?;
                let sampler_idx = cobj
                    .get("sampler")
                    .ok_or_else(|| AnimError::MalformedFormat("channel missing sampler".into()))?
                    .as_gltf_usize()?;
                let target = cobj
                    .get("target")
                    .ok_or_else(|| AnimError::MalformedFormat("channel missing target".into()))?
                    .as_obj()?;
                let node_idx = target
                    .get("node")
                    .ok_or_else(|| AnimError::MalformedFormat("target missing node".into()))?
                    .as_gltf_usize()?;
                let Some(&joint_idx) = node_to_joint.get(&node_idx) else {
                    continue;
                };
                let path = target
                    .get("path")
                    .ok_or_else(|| AnimError::MalformedFormat("target missing path".into()))?
                    .as_gltf_str()?;

                let sobj = samplers
                    .get(sampler_idx)
                    .ok_or_else(|| AnimError::MalformedFormat("sampler out of range".into()))?
                    .as_obj()?;
                let in_acc = sobj
                    .get("input")
                    .ok_or_else(|| AnimError::MalformedFormat("sampler missing input".into()))?
                    .as_gltf_usize()?;
                let out_acc = sobj
                    .get("output")
                    .ok_or_else(|| AnimError::MalformedFormat("sampler missing output".into()))?
                    .as_gltf_usize()?;

                let (t_count, t_type, times) =
                    read_accessor_f32s(in_acc, accessors, views, &buffers)?;
                let (v_count, v_type, values) =
                    read_accessor_f32s(out_acc, accessors, views, &buffers)?;
                if t_type != "SCALAR" || t_count != v_count {
                    return Err(AnimError::MalformedFormat(
                        "animation sampler time/value count mismatch".into(),
                    ));
                }
                for &tm in &times {
                    max_time = max_time.max(f64::from(tm));
                }

                let track = track_map.entry(joint_idx).or_insert_with(|| JointTrack {
                    joint: joint_idx,
                    translation: Vec::new(),
                    rotation: Vec::new(),
                    scale: Vec::new(),
                });

                match path {
                    "translation" if v_type == "VEC3" => {
                        for (&tm, xyz) in times.iter().zip(values.as_chunks::<3>().0) {
                            track.translation.push((
                                f64::from(tm),
                                Vec3::new(f64::from(xyz[0]), f64::from(xyz[1]), f64::from(xyz[2])),
                            ));
                        }
                    }
                    "rotation" if v_type == "VEC4" => {
                        for (&tm, xyzw) in times.iter().zip(values.as_chunks::<4>().0) {
                            track.rotation.push((
                                f64::from(tm),
                                Quat::new(
                                    f64::from(xyzw[0]),
                                    f64::from(xyzw[1]),
                                    f64::from(xyzw[2]),
                                    f64::from(xyzw[3]),
                                )
                                .normalized(),
                            ));
                        }
                    }
                    "scale" if v_type == "VEC3" => {
                        for (&tm, xyz) in times.iter().zip(values.as_chunks::<3>().0) {
                            track.scale.push((
                                f64::from(tm),
                                Vec3::new(f64::from(xyz[0]), f64::from(xyz[1]), f64::from(xyz[2])),
                            ));
                        }
                    }
                    other => {
                        return Err(AnimError::MalformedFormat(format!(
                            "unsupported channel path '{other}' ({v_type})"
                        )))
                    }
                }
            }

            clips.push(AnimationClip {
                name,
                duration: max_time,
                tracks: track_map.into_values().collect(),
            });
        }
    }

    Ok(ImportedCharacter {
        skeleton,
        skin_count: skins.len(),
        clips,
    })
}

use crate::clip::{CubicKey, InterpolationMode, SampledClip, SampledJointTrack, TrackKeys};
use crate::skeleton::Pose;

const GLB_MAGIC: u32 = 0x4654_6C67; // b"glTF" little-endian
const GLB_CHUNK_JSON: u32 = 0x4E4F_534A; // b"JSON" little-endian
const GLB_CHUNK_BIN: u32 = 0x004E_4942; // b"BIN\0" little-endian

/// Imported rigged character asset with rich interpolation modes returned by
/// `import_rigged_gltf_rich` and `import_rigged_glb_rich`.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedRichCharacter {
    pub skeleton: Skeleton,
    pub rest_pose: Pose,
    pub inverse_bind: Vec<Mat4>,
    pub clips: Vec<SampledClip>,
    pub joint_nodes: Vec<usize>,
}

/// Parses a GLB 2.0 binary container into its UTF-8 JSON chunk and optional BIN chunk.
///
/// Validates header magic (`glTF`), version (`2`), exact total length, 4-byte chunk
/// alignment, strict bounds checks, non-empty leading JSON chunk, and rejects duplicate
/// JSON or BIN chunks. Unknown chunk types are bounds- and alignment-checked and skipped.
pub fn parse_glb(glb_bytes: &[u8]) -> Result<(String, Vec<u8>), AnimError> {
    if glb_bytes.len() < 12 {
        return Err(AnimError::MalformedFormat("GLB header truncated".into()));
    }
    let magic = u32::from_le_bytes([glb_bytes[0], glb_bytes[1], glb_bytes[2], glb_bytes[3]]);
    if magic != GLB_MAGIC {
        return Err(AnimError::MalformedFormat(format!(
            "invalid GLB magic: 0x{magic:08x}"
        )));
    }
    let version = u32::from_le_bytes([glb_bytes[4], glb_bytes[5], glb_bytes[6], glb_bytes[7]]);
    if version != 2 {
        return Err(AnimError::UnsupportedVersion(version));
    }
    let length = u32::from_le_bytes([glb_bytes[8], glb_bytes[9], glb_bytes[10], glb_bytes[11]]);
    let total_len = usize::try_from(length)
        .map_err(|_| AnimError::MalformedFormat("GLB length overflows usize".into()))?;
    if total_len < 12 || total_len != glb_bytes.len() {
        return Err(AnimError::MalformedFormat(format!(
            "GLB header length {total_len} does not match buffer size {}",
            glb_bytes.len()
        )));
    }

    let mut offset = 12usize;
    let mut json_chunk: Option<String> = None;
    let mut bin_chunk: Option<Vec<u8>> = None;

    while offset < glb_bytes.len() {
        let header_end = offset
            .checked_add(8)
            .ok_or_else(|| AnimError::MalformedFormat("GLB chunk header offset overflow".into()))?;
        if header_end > glb_bytes.len() {
            return Err(AnimError::MalformedFormat(
                "GLB chunk header truncated".into(),
            ));
        }
        let chunk_length_u32 = u32::from_le_bytes([
            glb_bytes[offset],
            glb_bytes[offset + 1],
            glb_bytes[offset + 2],
            glb_bytes[offset + 3],
        ]);
        let chunk_type = u32::from_le_bytes([
            glb_bytes[offset + 4],
            glb_bytes[offset + 5],
            glb_bytes[offset + 6],
            glb_bytes[offset + 7],
        ]);
        let chunk_length = usize::try_from(chunk_length_u32)
            .map_err(|_| AnimError::MalformedFormat("GLB chunk length overflows usize".into()))?;
        if chunk_length % 4 != 0 {
            return Err(AnimError::MalformedFormat(format!(
                "GLB chunk length {chunk_length} is not 4-byte aligned"
            )));
        }
        let data_end = header_end
            .checked_add(chunk_length)
            .ok_or_else(|| AnimError::MalformedFormat("GLB chunk length overflow".into()))?;
        if data_end > glb_bytes.len() {
            return Err(AnimError::MalformedFormat(
                "GLB chunk exceeds container length".into(),
            ));
        }
        let data = &glb_bytes[header_end..data_end];

        if offset == 12 {
            if chunk_type != GLB_CHUNK_JSON {
                return Err(AnimError::MalformedFormat(
                    "first GLB chunk must be JSON".into(),
                ));
            }
            if data.is_empty() {
                return Err(AnimError::MalformedFormat("GLB JSON chunk is empty".into()));
            }
            let text = std::str::from_utf8(data).map_err(|_| {
                AnimError::MalformedFormat("GLB JSON chunk is invalid UTF-8".into())
            })?;
            let trimmed = text.trim_end_matches(' ');
            if trimmed.is_empty() {
                return Err(AnimError::MalformedFormat("GLB JSON chunk is empty".into()));
            }
            json_chunk = Some(trimmed.to_owned());
        } else {
            match chunk_type {
                GLB_CHUNK_JSON => {
                    return Err(AnimError::MalformedFormat(
                        "duplicate GLB JSON chunk".into(),
                    ));
                }
                GLB_CHUNK_BIN => {
                    if bin_chunk.is_some() {
                        return Err(AnimError::MalformedFormat("duplicate GLB BIN chunk".into()));
                    }
                    bin_chunk = Some(data.to_vec());
                }
                _ => {
                    // Per glTF 2.0 spec, skip unknown chunk types after alignment/bounds checks.
                }
            }
        }

        offset = data_end;
    }

    let json =
        json_chunk.ok_or_else(|| AnimError::MalformedFormat("GLB missing JSON chunk".into()))?;
    Ok((json, bin_chunk.unwrap_or_default()))
}

/// Imports a rigged GLB 2.0 container by validating its chunks and delegating to
/// [`import_rigged_gltf`].
pub fn import_rigged_glb(glb_bytes: &[u8]) -> Result<ImportedCharacter, AnimError> {
    let (json_str, bin) = parse_glb(glb_bytes)?;
    import_rigged_gltf(&json_str, &bin)
}

fn read_accessor_values(
    accessor_idx: usize,
    accessors: &[JsonValue],
    views: &[JsonValue],
    buffers: &[Vec<u8>],
) -> Result<(usize, String, Vec<f32>), AnimError> {
    let acc = accessors
        .get(accessor_idx)
        .ok_or_else(|| AnimError::MalformedFormat("accessor index out of range".into()))?
        .as_obj()?;
    let comp_type = acc
        .get("componentType")
        .ok_or_else(|| AnimError::MalformedFormat("missing componentType".into()))?
        .as_gltf_usize()?;
    let comp_size: usize = match comp_type {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5126 => 4,
        other => {
            return Err(AnimError::MalformedFormat(format!(
                "unsupported accessor componentType {other}"
            )));
        }
    };
    let normalized = match acc.get("normalized") {
        Some(v) => v.as_bool().ok_or_else(|| {
            AnimError::MalformedFormat("accessor normalized must be boolean".into())
        })?,
        None => false,
    };
    let count = acc
        .get("count")
        .ok_or_else(|| AnimError::MalformedFormat("missing accessor count".into()))?
        .as_gltf_usize()?;
    let acc_type = acc
        .get("type")
        .ok_or_else(|| AnimError::MalformedFormat("missing accessor type".into()))?
        .as_gltf_str()?
        .to_owned();
    let lanes = match acc_type.as_str() {
        "SCALAR" => 1usize,
        "VEC3" => 3usize,
        "VEC4" => 4usize,
        "MAT4" => 16usize,
        other => {
            return Err(AnimError::MalformedFormat(format!(
                "unsupported accessor type '{other}'"
            )));
        }
    };
    let bv_idx = acc
        .get("bufferView")
        .ok_or_else(|| AnimError::MalformedFormat("missing bufferView".into()))?
        .as_gltf_usize()?;
    let bv = views
        .get(bv_idx)
        .ok_or_else(|| AnimError::MalformedFormat("bufferView out of range".into()))?
        .as_obj()?;
    let buf_idx = bv
        .get("buffer")
        .ok_or_else(|| AnimError::MalformedFormat("missing buffer index".into()))?
        .as_gltf_usize()?;
    let buf = buffers
        .get(buf_idx)
        .ok_or_else(|| AnimError::MalformedFormat("buffer index out of range".into()))?;
    let bv_offset = bv
        .get("byteOffset")
        .map(JsonValue::as_gltf_usize)
        .transpose()?
        .unwrap_or(0);
    let bv_byte_len = bv
        .get("byteLength")
        .map(JsonValue::as_gltf_usize)
        .transpose()?;
    if let Some(bv_len) = bv_byte_len {
        let bv_end = bv_offset
            .checked_add(bv_len)
            .ok_or_else(|| AnimError::MalformedFormat("bufferView range overflow".into()))?;
        if bv_end > buf.len() {
            return Err(AnimError::MalformedFormat(
                "bufferView exceeds buffer length".into(),
            ));
        }
    }
    let acc_offset = acc
        .get("byteOffset")
        .map(JsonValue::as_gltf_usize)
        .transpose()?
        .unwrap_or(0);
    let elem_size = lanes
        .checked_mul(comp_size)
        .ok_or_else(|| AnimError::MalformedFormat("accessor element size overflow".into()))?;
    let byte_stride = match bv.get("byteStride") {
        Some(v) => {
            let stride = v.as_gltf_usize()?;
            if stride < elem_size {
                return Err(AnimError::MalformedFormat(
                    "bufferView byteStride smaller than accessor element size".into(),
                ));
            }
            stride
        }
        None => elem_size,
    };

    if count == 0 {
        if let Some(bv_len) = bv_byte_len
            && acc_offset > bv_len
        {
            return Err(AnimError::MalformedFormat(
                "accessor byteOffset exceeds bufferView length".into(),
            ));
        }
        let start = bv_offset
            .checked_add(acc_offset)
            .ok_or_else(|| AnimError::MalformedFormat("accessor offset overflow".into()))?;
        if start > buf.len() {
            return Err(AnimError::MalformedFormat(
                "accessor byteOffset exceeds buffer length".into(),
            ));
        }
        return Ok((0, acc_type, Vec::new()));
    }

    let stride_span = (count - 1)
        .checked_mul(byte_stride)
        .ok_or_else(|| AnimError::MalformedFormat("accessor stride span overflow".into()))?;
    let end_in_view = acc_offset
        .checked_add(stride_span)
        .and_then(|v| v.checked_add(elem_size))
        .ok_or_else(|| AnimError::MalformedFormat("accessor byte range overflow".into()))?;
    if let Some(bv_len) = bv_byte_len
        && end_in_view > bv_len
    {
        return Err(AnimError::MalformedFormat(
            "accessor slice exceeds bufferView byteLength".into(),
        ));
    }
    let start = bv_offset
        .checked_add(acc_offset)
        .ok_or_else(|| AnimError::MalformedFormat("accessor start offset overflow".into()))?;
    let end = bv_offset
        .checked_add(end_in_view)
        .ok_or_else(|| AnimError::MalformedFormat("accessor end offset overflow".into()))?;
    if end > buf.len() {
        return Err(AnimError::MalformedFormat(
            "accessor slice exceeds buffer".into(),
        ));
    }

    let total_vals = count
        .checked_mul(lanes)
        .ok_or_else(|| AnimError::MalformedFormat("accessor value count overflow".into()))?;
    let mut out = Vec::with_capacity(total_vals);
    for i in 0..count {
        let elem_start = start + i * byte_stride;
        for lane in 0..lanes {
            let off = elem_start + lane * comp_size;
            let v = match comp_type {
                5120 => {
                    let raw = buf[off] as i8;
                    if normalized {
                        (f32::from(raw) / 127.0).max(-1.0)
                    } else {
                        f32::from(raw)
                    }
                }
                5121 => {
                    let raw = buf[off];
                    if normalized {
                        f32::from(raw) / 255.0
                    } else {
                        f32::from(raw)
                    }
                }
                5122 => {
                    let raw = i16::from_le_bytes([buf[off], buf[off + 1]]);
                    if normalized {
                        (f32::from(raw) / 32767.0).max(-1.0)
                    } else {
                        f32::from(raw)
                    }
                }
                5123 => {
                    let raw = u16::from_le_bytes([buf[off], buf[off + 1]]);
                    if normalized {
                        f32::from(raw) / 65535.0
                    } else {
                        f32::from(raw)
                    }
                }
                5126 => {
                    let raw =
                        f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
                    if !raw.is_finite() {
                        return Err(AnimError::NonFinite(
                            "accessor contains non-finite float".into(),
                        ));
                    }
                    raw
                }
                _ => unreachable!("componentType validated above"),
            };
            out.push(v);
        }
    }
    Ok((count, acc_type, out))
}

fn parse_vec3_field(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    default: Vec3,
) -> Result<Vec3, AnimError> {
    match obj.get(key) {
        Some(v) => {
            let a = v.as_arr()?;
            if a.len() != 3 {
                return Err(AnimError::MalformedFormat(format!(
                    "expected 3 elements for node '{key}'"
                )));
            }
            Ok(Vec3::new(
                a[0].as_gltf_f64()?,
                a[1].as_gltf_f64()?,
                a[2].as_gltf_f64()?,
            ))
        }
        None => Ok(default),
    }
}

fn parse_quat_field(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    default: Quat,
) -> Result<Quat, AnimError> {
    match obj.get(key) {
        Some(v) => {
            let a = v.as_arr()?;
            if a.len() != 4 {
                return Err(AnimError::MalformedFormat(format!(
                    "expected 4 elements for node '{key}'"
                )));
            }
            Ok(Quat::new(
                a[0].as_gltf_f64()?,
                a[1].as_gltf_f64()?,
                a[2].as_gltf_f64()?,
                a[3].as_gltf_f64()?,
            )
            .normalized())
        }
        None => Ok(default),
    }
}

/// Imports a rigged glTF 2.0 JSON document with `LINEAR`, `STEP`, and `CUBICSPLINE`
/// sampler interpolation and normalized integer accessor decoding (`5120`/`5121`/`5122`/`5123`).
pub fn import_rigged_gltf_rich(
    gltf_text: &str,
    external_bin: &[u8],
) -> Result<ImportedRichCharacter, AnimError> {
    let root = parse_json(gltf_text).map_err(|e| AnimError::MalformedFormat(e.0))?;
    let obj = root.as_obj()?;

    for key in ["extensionsRequired", "extensionsUsed"] {
        if let Some(ext_val) = obj.get(key)
            && let Some(ext) = ext_val.as_arr()?.first()
        {
            return Err(AnimError::UnsupportedExtension(
                ext.as_gltf_str()?.to_owned(),
            ));
        }
    }

    let mut buffers = Vec::new();
    if let Some(bufs) = obj.get("buffers") {
        for b in bufs.as_arr()? {
            let bobj = b.as_obj()?;
            match bobj.get("uri") {
                Some(uri) => {
                    let u = uri.as_gltf_str()?;
                    if let Some((_, payload)) = u.split_once(";base64,") {
                        buffers.push(decode_base64(payload)?);
                    } else {
                        buffers.push(external_bin.to_vec());
                    }
                }
                None => buffers.push(external_bin.to_vec()),
            }
        }
    }

    let views = obj
        .get("bufferViews")
        .map(JsonValue::as_arr)
        .transpose()?
        .unwrap_or(&[]);
    let accessors = obj
        .get("accessors")
        .map(JsonValue::as_arr)
        .transpose()?
        .unwrap_or(&[]);
    let nodes = obj
        .get("nodes")
        .ok_or_else(|| AnimError::MalformedFormat("glTF missing nodes".into()))?
        .as_arr()?;

    let skins = obj
        .get("skins")
        .ok_or_else(|| AnimError::MalformedFormat("glTF missing skins".into()))?
        .as_arr()?;
    if skins.is_empty() {
        return Err(AnimError::MalformedFormat(
            "glTF skins array is empty".into(),
        ));
    }
    let skin0 = skins[0].as_obj()?;
    let skin_joints: Vec<usize> = skin0
        .get("joints")
        .ok_or_else(|| AnimError::MalformedFormat("skin missing joints".into()))?
        .as_arr()?
        .iter()
        .map(JsonValue::as_gltf_usize)
        .collect::<Result<Vec<_>, _>>()?;

    let inv_binds: Vec<Mat4> = if let Some(ibm_acc) = skin0.get("inverseBindMatrices") {
        let (count, acc_type, vals) =
            read_accessor_values(ibm_acc.as_gltf_usize()?, accessors, views, &buffers)?;
        if acc_type != "MAT4" || count != skin_joints.len() {
            return Err(AnimError::MalformedFormat(
                "inverseBindMatrices count/type mismatch".into(),
            ));
        }
        vals.as_chunks::<16>()
            .0
            .iter()
            .map(|m| {
                let mut cols = [[0.0f64; 4]; 4];
                for c in 0..4 {
                    for r in 0..4 {
                        cols[c][r] = f64::from(m[c * 4 + r]);
                    }
                }
                Mat4 { cols }
            })
            .collect()
    } else {
        vec![Mat4::IDENTITY; skin_joints.len()]
    };

    let mut node_to_joint = BTreeMap::new();
    for (ji, &ni) in skin_joints.iter().enumerate() {
        node_to_joint.insert(ni, ji);
    }
    let mut parent_node = vec![None; nodes.len()];
    for (ni, n) in nodes.iter().enumerate() {
        if let Some(children) = n.as_obj()?.get("children") {
            for ch in children.as_arr()? {
                let ci = ch.as_gltf_usize()?;
                if ci < parent_node.len() {
                    parent_node[ci] = Some(ni);
                }
            }
        }
    }

    let mut joints = Vec::with_capacity(skin_joints.len());
    for (ji, &ni) in skin_joints.iter().enumerate() {
        let nobj = nodes
            .get(ni)
            .ok_or_else(|| AnimError::MalformedFormat("skin joint node out of range".into()))?
            .as_obj()?;
        let name = match nobj.get("name") {
            Some(v) => v.as_gltf_str()?.to_owned(),
            None => format!("joint_{ji}"),
        };
        let parent = parent_node[ni].and_then(|pn| node_to_joint.get(&pn).copied());
        let translation = parse_vec3_field(nobj, "translation", Vec3::ZERO)?;
        let rotation = parse_quat_field(nobj, "rotation", Quat::IDENTITY)?;
        let scale = parse_vec3_field(nobj, "scale", Vec3::ONE)?;
        joints.push(Joint {
            name,
            parent,
            rest: Transform {
                translation,
                rotation,
                scale,
            },
            inverse_bind: inv_binds[ji],
        });
    }
    let skeleton = Skeleton::new(joints)?;
    let rest_pose = skeleton.rest_pose();

    let mut clips = Vec::new();
    if let Some(anims) = obj.get("animations") {
        for (ai, anim) in anims.as_arr()?.iter().enumerate() {
            let aobj = anim.as_obj()?;
            let name = match aobj.get("name") {
                Some(v) => v.as_gltf_str()?.to_owned(),
                None => format!("clip_{ai}"),
            };
            let samplers = aobj
                .get("samplers")
                .ok_or_else(|| AnimError::MalformedFormat("animation missing samplers".into()))?
                .as_arr()?;
            let channels = aobj
                .get("channels")
                .ok_or_else(|| AnimError::MalformedFormat("animation missing channels".into()))?
                .as_arr()?;

            let mut track_map: BTreeMap<usize, SampledJointTrack> = BTreeMap::new();
            let mut max_time = 0.0f64;

            for ch in channels {
                let cobj = ch.as_obj()?;
                let sampler_idx = cobj
                    .get("sampler")
                    .ok_or_else(|| AnimError::MalformedFormat("channel missing sampler".into()))?
                    .as_gltf_usize()?;
                let target = cobj
                    .get("target")
                    .ok_or_else(|| AnimError::MalformedFormat("channel missing target".into()))?
                    .as_obj()?;
                let node_idx = target
                    .get("node")
                    .ok_or_else(|| AnimError::MalformedFormat("target missing node".into()))?
                    .as_gltf_usize()?;
                let Some(&joint_idx) = node_to_joint.get(&node_idx) else {
                    continue;
                };
                let path = target
                    .get("path")
                    .ok_or_else(|| AnimError::MalformedFormat("target missing path".into()))?
                    .as_gltf_str()?;

                let sobj = samplers
                    .get(sampler_idx)
                    .ok_or_else(|| AnimError::MalformedFormat("sampler out of range".into()))?
                    .as_obj()?;
                let mode = match sobj.get("interpolation") {
                    None => InterpolationMode::Linear,
                    Some(v) => match v.as_gltf_str()? {
                        "LINEAR" => InterpolationMode::Linear,
                        "STEP" => InterpolationMode::Step,
                        "CUBICSPLINE" => InterpolationMode::CubicSpline,
                        other => {
                            return Err(AnimError::MalformedFormat(format!(
                                "unsupported sampler interpolation '{other}'"
                            )));
                        }
                    },
                };
                let in_acc = sobj
                    .get("input")
                    .ok_or_else(|| AnimError::MalformedFormat("sampler missing input".into()))?
                    .as_gltf_usize()?;
                let out_acc = sobj
                    .get("output")
                    .ok_or_else(|| AnimError::MalformedFormat("sampler missing output".into()))?
                    .as_gltf_usize()?;

                let (t_count, t_type, times) =
                    read_accessor_values(in_acc, accessors, views, &buffers)?;
                let (v_count, v_type, values) =
                    read_accessor_values(out_acc, accessors, views, &buffers)?;
                if t_type != "SCALAR" {
                    return Err(AnimError::MalformedFormat(
                        "animation sampler input accessor must be SCALAR".into(),
                    ));
                }
                if times.windows(2).any(|w| w[1] < w[0]) {
                    return Err(AnimError::MalformedFormat(
                        "animation sampler timestamps must be non-decreasing".into(),
                    ));
                }
                match mode {
                    InterpolationMode::Linear | InterpolationMode::Step => {
                        if t_count != v_count {
                            return Err(AnimError::MalformedFormat(
                                "animation sampler time/value count mismatch".into(),
                            ));
                        }
                    }
                    InterpolationMode::CubicSpline => {
                        if t_count.checked_mul(3) != Some(v_count) {
                            return Err(AnimError::MalformedFormat(
                                "CUBICSPLINE sampler output count must equal 3 * input count"
                                    .into(),
                            ));
                        }
                    }
                }
                for &tm in &times {
                    max_time = max_time.max(f64::from(tm));
                }

                let track = track_map
                    .entry(joint_idx)
                    .or_insert_with(|| SampledJointTrack {
                        joint_name: skeleton.joints[joint_idx].name.clone(),
                        translation: None,
                        rotation: None,
                        scale: None,
                    });

                match path {
                    "translation" if v_type == "VEC3" => {
                        track.translation = Some(build_vec3_track(mode, &times, &values));
                    }
                    "rotation" if v_type == "VEC4" => {
                        track.rotation = Some(build_quat_track(mode, &times, &values));
                    }
                    "scale" if v_type == "VEC3" => {
                        track.scale = Some(build_vec3_track(mode, &times, &values));
                    }
                    other => {
                        return Err(AnimError::MalformedFormat(format!(
                            "unsupported channel path '{other}' ({v_type})"
                        )));
                    }
                }
            }

            clips.push(SampledClip {
                name,
                duration: max_time,
                tracks: track_map.into_values().collect(),
                recording: None,
            });
        }
    }

    Ok(ImportedRichCharacter {
        skeleton,
        rest_pose,
        inverse_bind: inv_binds,
        clips,
        joint_nodes: skin_joints,
    })
}

fn build_vec3_track(mode: InterpolationMode, times: &[f32], values: &[f32]) -> TrackKeys<Vec3> {
    let chunks = values.as_chunks::<3>().0;
    let to_vec3 =
        |xyz: &[f32; 3]| Vec3::new(f64::from(xyz[0]), f64::from(xyz[1]), f64::from(xyz[2]));
    match mode {
        InterpolationMode::Linear => TrackKeys::Linear(
            times
                .iter()
                .zip(chunks)
                .map(|(&tm, xyz)| (f64::from(tm), to_vec3(xyz)))
                .collect(),
        ),
        InterpolationMode::Step => TrackKeys::Step(
            times
                .iter()
                .zip(chunks)
                .map(|(&tm, xyz)| (f64::from(tm), to_vec3(xyz)))
                .collect(),
        ),
        InterpolationMode::CubicSpline => TrackKeys::CubicSpline(
            times
                .iter()
                .enumerate()
                .map(|(i, &tm)| {
                    (
                        f64::from(tm),
                        CubicKey {
                            in_tangent: to_vec3(&chunks[3 * i]),
                            value: to_vec3(&chunks[3 * i + 1]),
                            out_tangent: to_vec3(&chunks[3 * i + 2]),
                        },
                    )
                })
                .collect(),
        ),
    }
}

fn build_quat_track(mode: InterpolationMode, times: &[f32], values: &[f32]) -> TrackKeys<Quat> {
    let chunks = values.as_chunks::<4>().0;
    let to_quat = |xyzw: &[f32; 4]| {
        Quat::new(
            f64::from(xyzw[0]),
            f64::from(xyzw[1]),
            f64::from(xyzw[2]),
            f64::from(xyzw[3]),
        )
    };
    match mode {
        InterpolationMode::Linear => TrackKeys::Linear(
            times
                .iter()
                .zip(chunks)
                .map(|(&tm, xyzw)| (f64::from(tm), to_quat(xyzw).normalized()))
                .collect(),
        ),
        InterpolationMode::Step => TrackKeys::Step(
            times
                .iter()
                .zip(chunks)
                .map(|(&tm, xyzw)| (f64::from(tm), to_quat(xyzw).normalized()))
                .collect(),
        ),
        InterpolationMode::CubicSpline => TrackKeys::CubicSpline(
            times
                .iter()
                .enumerate()
                .map(|(i, &tm)| {
                    (
                        f64::from(tm),
                        CubicKey {
                            in_tangent: to_quat(&chunks[3 * i]),
                            value: to_quat(&chunks[3 * i + 1]).normalized(),
                            out_tangent: to_quat(&chunks[3 * i + 2]),
                        },
                    )
                })
                .collect(),
        ),
    }
}

/// Imports a rigged GLB 2.0 container with rich interpolation modes and normalized integer
/// accessor decoding by validating its chunks and delegating to [`import_rigged_gltf_rich`].
pub fn import_rigged_glb_rich(glb_bytes: &[u8]) -> Result<ImportedRichCharacter, AnimError> {
    let (json_str, bin) = parse_glb(glb_bytes)?;
    import_rigged_gltf_rich(&json_str, &bin)
}
