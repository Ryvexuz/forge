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
        if let Some(ext_val) = obj.get(key) {
            if let Some(ext) = ext_val.as_arr()?.first() {
                return Err(AnimError::UnsupportedExtension(ext.as_gltf_str()?.to_owned()));
            }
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
