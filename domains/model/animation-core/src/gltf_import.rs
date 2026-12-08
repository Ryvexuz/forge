//! Minimal std-only glTF 2.0 skeleton, skin, and animation clip importer.

use crate::clip::{AnimationClip, JointTrack};
use crate::math::{Mat4, Quat, Transform, Vec3};
use crate::skeleton::{Joint, Skeleton};
use crate::AnimError;
use std::collections::BTreeMap;

/// Imported rigged character asset returned by `import_rigged_gltf`.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedCharacter {
    pub skeleton: Skeleton,
    pub skin_count: usize,
    pub clips: Vec<AnimationClip>,
}

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    fn as_obj(&self) -> Result<&BTreeMap<String, Json>, AnimError> {
        match self {
            Self::Obj(m) => Ok(m),
            _ => Err(AnimError::MalformedFormat("expected JSON object".into())),
        }
    }

    fn as_arr(&self) -> Result<&[Json], AnimError> {
        match self {
            Self::Arr(a) => Ok(a),
            _ => Err(AnimError::MalformedFormat("expected JSON array".into())),
        }
    }

    fn as_str(&self) -> Result<&str, AnimError> {
        match self {
            Self::Str(s) => Ok(s),
            _ => Err(AnimError::MalformedFormat("expected JSON string".into())),
        }
    }

    fn as_usize(&self) -> Result<usize, AnimError> {
        match self {
            Self::Num(n) if n.is_finite() && *n >= 0.0 && (*n - n.trunc()).abs() == 0.0 => {
                Ok(*n as usize)
            }
            _ => Err(AnimError::MalformedFormat("expected non-negative integer".into())),
        }
    }

    fn as_f64(&self) -> Result<f64, AnimError> {
        match self {
            Self::Num(n) if n.is_finite() => Ok(*n),
            _ => Err(AnimError::MalformedFormat("expected finite JSON number".into())),
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), AnimError> {
        self.skip_ws();
        if self.bytes.get(self.pos).copied() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(AnimError::MalformedFormat(format!(
                "expected '{}' at byte {}",
                byte as char, self.pos
            )))
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, AnimError> {
        if depth > 64 {
            return Err(AnimError::MalformedFormat("JSON nesting depth exceeded".into()));
        }
        let b = self
            .peek()
            .ok_or_else(|| AnimError::MalformedFormat("unexpected end of JSON".into()))?;
        match b {
            b'{' => {
                self.pos += 1;
                let mut map = BTreeMap::new();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(Json::Obj(map));
                }
                loop {
                    let key = self.parse_string()?;
                    self.expect(b':')?;
                    let val = self.parse_value(depth + 1)?;
                    map.insert(key, val);
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return Err(AnimError::MalformedFormat("expected ',' or '}'".into())),
                    }
                }
                Ok(Json::Obj(map))
            }
            b'[' => {
                self.pos += 1;
                let mut arr = Vec::new();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(Json::Arr(arr));
                }
                loop {
                    arr.push(self.parse_value(depth + 1)?);
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return Err(AnimError::MalformedFormat("expected ',' or ']'".into())),
                    }
                }
                Ok(Json::Arr(arr))
            }
            b'"' => Ok(Json::Str(self.parse_string()?)),
            b't' => self.parse_lit(b"true", Json::Bool(true)),
            b'f' => self.parse_lit(b"false", Json::Bool(false)),
            b'n' => self.parse_lit(b"null", Json::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(AnimError::MalformedFormat(format!(
                "unexpected token '{}' at {}",
                b as char, self.pos
            ))),
        }
    }

    fn parse_lit(&mut self, lit: &[u8], val: Json) -> Result<Json, AnimError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(AnimError::MalformedFormat("invalid literal".into()))
        }
    }

    fn parse_string(&mut self) -> Result<String, AnimError> {
        self.expect(b'"')?;
        let mut s = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(s),
                b'\\' => {
                    let esc = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| AnimError::MalformedFormat("dangling escape".into()))?;
                    self.pos += 1;
                    match esc {
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        b'/' => s.push('/'),
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        _ => return Err(AnimError::MalformedFormat("unsupported escape".into())),
                    }
                }
                _ => s.push(b as char),
            }
        }
        Err(AnimError::MalformedFormat("unterminated string".into()))
    }

    fn parse_number(&mut self) -> Result<Json, AnimError> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
            )
        {
            self.pos += 1;
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| AnimError::MalformedFormat("non-utf8 number".into()))?;
        let val: f64 = slice
            .parse()
            .map_err(|_| AnimError::MalformedFormat(format!("invalid number '{slice}'")))?;
        if !val.is_finite() {
            return Err(AnimError::NonFinite("JSON number is non-finite".into()));
        }
        Ok(Json::Num(val))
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
    accessors: &[Json],
    views: &[Json],
    buffers: &[Vec<u8>],
) -> Result<(usize, String, Vec<f32>), AnimError> {
    let acc = accessors
        .get(accessor_idx)
        .ok_or_else(|| AnimError::MalformedFormat("accessor index out of range".into()))?
        .as_obj()?;
    let comp_type = acc
        .get("componentType")
        .ok_or_else(|| AnimError::MalformedFormat("missing componentType".into()))?
        .as_usize()?;
    if comp_type != 5126 {
        return Err(AnimError::MalformedFormat(format!(
            "only FLOAT (5126) accessors supported, got {comp_type}"
        )));
    }
    let count = acc
        .get("count")
        .ok_or_else(|| AnimError::MalformedFormat("missing accessor count".into()))?
        .as_usize()?;
    let acc_type = acc
        .get("type")
        .ok_or_else(|| AnimError::MalformedFormat("missing accessor type".into()))?
        .as_str()?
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
        .as_usize()?;
    let bv = views
        .get(bv_idx)
        .ok_or_else(|| AnimError::MalformedFormat("bufferView out of range".into()))?
        .as_obj()?;
    let buf_idx = bv
        .get("buffer")
        .ok_or_else(|| AnimError::MalformedFormat("missing buffer index".into()))?
        .as_usize()?;
    let buf = buffers
        .get(buf_idx)
        .ok_or_else(|| AnimError::MalformedFormat("buffer index out of range".into()))?;
    let bv_offset = bv.get("byteOffset").map(Json::as_usize).transpose()?.unwrap_or(0);
    let acc_offset = acc.get("byteOffset").map(Json::as_usize).transpose()?.unwrap_or(0);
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
    let mut parser = Parser::new(gltf_text);
    let root = parser.parse_value(0)?;
    let obj = root.as_obj()?;

    for key in ["extensionsRequired", "extensionsUsed"] {
        if let Some(ext_val) = obj.get(key) {
            if let Some(ext) = ext_val.as_arr()?.first() {
                return Err(AnimError::UnsupportedExtension(ext.as_str()?.to_owned()));
            }
        }
    }

    let mut buffers = Vec::new();
    if let Some(bufs) = obj.get("buffers") {
        for b in bufs.as_arr()? {
            let bobj = b.as_obj()?;
            match bobj.get("uri") {
                Some(uri) => {
                    let u = uri.as_str()?;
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
        .map(Json::as_arr)
        .transpose()?
        .unwrap_or(&[]);
    let accessors = obj
        .get("accessors")
        .map(Json::as_arr)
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
        .map(Json::as_usize)
        .collect::<Result<Vec<_>, _>>()?;

    let inv_binds: Vec<Mat4> = if let Some(ibm_acc) = skin0.get("inverseBindMatrices") {
        let (count, acc_type, vals) =
            read_accessor_f32s(ibm_acc.as_usize()?, accessors, views, &buffers)?;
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
                let ci = ch.as_usize()?;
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
            Some(v) => v.as_str()?.to_owned(),
            None => format!("joint_{ji}"),
        };
        let parent = parent_node[ni].and_then(|pn| node_to_joint.get(&pn).copied());
        let translation = match nobj.get("translation") {
            Some(v) => {
                let a = v.as_arr()?;
                Vec3::new(a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?)
            }
            None => Vec3::ZERO,
        };
        let rotation = match nobj.get("rotation") {
            Some(v) => {
                let a = v.as_arr()?;
                Quat::new(a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?, a[3].as_f64()?)
                    .normalized()
            }
            None => Quat::IDENTITY,
        };
        let scale = match nobj.get("scale") {
            Some(v) => {
                let a = v.as_arr()?;
                Vec3::new(a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?)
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
                Some(v) => v.as_str()?.to_owned(),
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
                    .as_usize()?;
                let target = cobj
                    .get("target")
                    .ok_or_else(|| AnimError::MalformedFormat("channel missing target".into()))?
                    .as_obj()?;
                let node_idx = target
                    .get("node")
                    .ok_or_else(|| AnimError::MalformedFormat("target missing node".into()))?
                    .as_usize()?;
                let Some(&joint_idx) = node_to_joint.get(&node_idx) else {
                    continue;
                };
                let path = target
                    .get("path")
                    .ok_or_else(|| AnimError::MalformedFormat("target missing path".into()))?
                    .as_str()?;

                let sobj = samplers
                    .get(sampler_idx)
                    .ok_or_else(|| AnimError::MalformedFormat("sampler out of range".into()))?
                    .as_obj()?;
                let in_acc = sobj
                    .get("input")
                    .ok_or_else(|| AnimError::MalformedFormat("sampler missing input".into()))?
                    .as_usize()?;
                let out_acc = sobj
                    .get("output")
                    .ok_or_else(|| AnimError::MalformedFormat("sampler missing output".into()))?
                    .as_usize()?;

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
