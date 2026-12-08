//! glTF 2.0 export. The decoder below is independent of the writer: it reads the JSON
//! and the little-endian buffer the way Broadsword's loader does, and it is checked
//! against that renderer's `tests/fixtures/triangle.gltf`.

use crash_sim::gltf_export::{
    export_replay, export_sim, frame_gltf, structure_from, structure_from_mesh, summary,
    write_gltf_replay, DEFAULT_BEAM_RADIUS, GENERATOR, MAX_FRAMES, MAX_FRAME_BYTES, MAX_NODES,
    MAX_TRIANGLES,
};
use crash_sim::mesh::{FaceMaterial, Mesh, Paint};
use crash_sim::replay::Replay;
use crash_sim::vec3::Vec3;
use crash_sim::{format, run_checked_with_contact, Config, Sim};
use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
    if let Some(p) = std::env::var_os("CARGO_BIN_EXE_crash-sim") {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().expect("current_exe");
    let name = format!("crash-sim{}", std::env::consts::EXE_SUFFIX);
    let dir = exe.parent().and_then(|p| p.parent()).unwrap_or_else(|| {
        panic!(
            "CARGO_BIN_EXE_crash-sim is not set and {} has no grandparent folder",
            exe.display()
        )
    });
    let path = dir.join(name);
    assert!(path.is_file(), "missing {}", path.display());
    path
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("crash-sim-gltf-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn body_text(text: &str) -> crash_sim::Body {
    format::parse(text).unwrap()
}

fn two_node_body() -> crash_sim::Body {
    body_text(
        "bsn 1\nmaterial m stiffness 1 damping 0\nnode 0 0 0 0 mass 1\nnode 1 1 0 0 mass 1\nbeam 0 1 m\n",
    )
}

fn pairs(body: &crash_sim::Body) -> Vec<(u32, u32)> {
    body.build()
        .beams
        .iter()
        .map(|b| (b.a as u32, b.b as u32))
        .collect()
}

fn rest(body: &crash_sim::Body) -> Vec<Vec3> {
    body.nodes.iter().map(|n| n.pos).collect()
}

#[derive(Clone, Debug)]
enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn obj(&self) -> &[(String, Json)] {
        match self {
            Json::Obj(o) => o,
            _ => panic!("not an object: {self:?}"),
        }
    }

    fn get(&self, key: &str) -> &Json {
        match self.obj().iter().find(|(k, _)| k == key) {
            Some((_, value)) => value,
            None => panic!("missing {key}"),
        }
    }

    fn opt(&self, key: &str) -> Option<&Json> {
        self.obj().iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(a) => a,
            _ => panic!("not an array"),
        }
    }

    fn str(&self) -> &str {
        match self {
            Json::Str(s) => s,
            _ => panic!("not a string"),
        }
    }

    fn num(&self) -> &str {
        match self {
            Json::Num(s) => s,
            _ => panic!("not a number"),
        }
    }

    fn f32(&self) -> f32 {
        let v: f32 = self.num().parse().unwrap_or_else(|_| panic!("{}", self.num()));
        v
    }

    fn f64(&self) -> f64 {
        self.num().parse().unwrap_or_else(|_| panic!("{}", self.num()))
    }

    fn u64(&self) -> u64 {
        self.num().parse().unwrap_or_else(|_| panic!("{}", self.num()))
    }

    fn bool(&self) -> bool {
        match self {
            Json::Bool(b) => *b,
            _ => panic!("not a bool"),
        }
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

fn parse_json(text: &str) -> Json {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
    };
    p.skip();
    let v = p.value();
    p.skip();
    assert_eq!(p.i, p.s.len(), "trailing bytes at {}", p.i);
    v
}

impl<'a> Parser<'a> {
    fn skip(&mut self) {
        while let Some(c) = self.peek() {
            if c == b' ' || c == b'\n' || c == b'\r' || c == b'\t' {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn bump(&mut self) -> u8 {
        let c = self.peek().expect("eof");
        self.i += 1;
        c
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Json {
        self.skip();
        match self.peek().expect("value") {
            b'n' => self.lit(b"null", Json::Null),
            b't' => self.lit(b"true", Json::Bool(true)),
            b'f' => self.lit(b"false", Json::Bool(false)),
            b'"' => Json::Str(self.string()),
            b'[' => self.array(),
            b'{' => self.object(),
            b'-' | b'0'..=b'9' => self.number(),
            c => panic!("bad value {}", c as char),
        }
    }

    fn lit(&mut self, word: &[u8], v: Json) -> Json {
        for &c in word {
            assert_eq!(self.bump(), c);
        }
        v
    }

    fn string(&mut self) -> String {
        assert_eq!(self.bump(), b'"');
        let mut out = String::new();
        loop {
            match self.bump() {
                b'"' => return out,
                b'\\' => match self.bump() {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let mut hex = 0u32;
                        for _ in 0..4 {
                            hex = (hex << 4) | hex_val(self.bump());
                        }
                        out.push(char::from_u32(hex).expect("bad unicode"));
                    }
                    c => panic!("bad escape {}", c as char),
                },
                c => out.push(c as char),
            }
        }
    }

    fn array(&mut self) -> Json {
        assert_eq!(self.bump(), b'[');
        let mut items = Vec::new();
        self.skip();
        if self.eat(b']') {
            return Json::Arr(items);
        }
        loop {
            items.push(self.value());
            self.skip();
            if self.eat(b']') {
                return Json::Arr(items);
            }
            assert_eq!(self.bump(), b',');
        }
    }

    fn object(&mut self) -> Json {
        assert_eq!(self.bump(), b'{');
        let mut items = Vec::new();
        self.skip();
        if self.eat(b'}') {
            return Json::Obj(items);
        }
        loop {
            self.skip();
            let key = self.string();
            self.skip();
            assert_eq!(self.bump(), b':');
            let value = self.value();
            items.push((key, value));
            self.skip();
            if self.eat(b'}') {
                return Json::Obj(items);
            }
            assert_eq!(self.bump(), b',');
        }
    }

    fn number(&mut self) -> Json {
        let start = self.i;
        self.eat(b'-');
        if self.eat(b'0') {
            assert!(!matches!(self.peek(), Some(b'0'..=b'9')), "leading zero");
        } else {
            assert!(matches!(self.peek(), Some(b'1'..=b'9')), "digit");
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if self.eat(b'.') {
            assert!(matches!(self.peek(), Some(b'0'..=b'9')), "fraction");
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            assert!(matches!(self.peek(), Some(b'0'..=b'9')), "exponent");
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).unwrap();
        text.parse::<f64>().expect(text);
        Json::Num(text.to_string())
    }
}

fn hex_val(c: u8) -> u32 {
    match c {
        b'0'..=b'9' => (c - b'0') as u32,
        b'a'..=b'f' => (c - b'a' + 10) as u32,
        b'A'..=b'F' => (c - b'A' + 10) as u32,
        _ => panic!("bad hex {}", c as char),
    }
}

fn b64_decode(s: &str) -> Vec<u8> {
    fn val(c: u8) -> u8 {
        match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("bad base64 {}", c as char),
        }
    }
    let bytes = s.as_bytes();
    assert_eq!(bytes.len() % 4, 0, "base64 length");
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        let mut n_pad = 0;
        let mut buf = [0u8; 4];
        for i in 0..4 {
            if chunk[i] == b'=' {
                n_pad += 1;
            } else {
                assert_eq!(n_pad, 0, "data after padding");
                buf[i] = val(chunk[i]);
            }
        }
        assert!(n_pad <= 2, "padding");
        let n = ((buf[0] as u32) << 18)
            | ((buf[1] as u32) << 12)
            | ((buf[2] as u32) << 6)
            | (buf[3] as u32);
        out.push((n >> 16) as u8);
        if n_pad < 2 {
            out.push((n >> 8) as u8);
        }
        if n_pad < 1 {
            out.push(n as u8);
        }
    }
    out
}

struct Prim {
    mode: u64,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    indices: Vec<u32>,
}

struct Matl {
    name: String,
    base: [f64; 4],
    metallic: f64,
    roughness: f64,
    double_sided: bool,
    alpha: String,
}

struct Decoded {
    generator: String,
    frame: Option<u64>,
    structure: Option<String>,
    dt: Option<f64>,
    nodes: Option<u64>,
    materials: Vec<Matl>,
    prims: Vec<Prim>,
    /// Translation of each node that owns a mesh, when the node has one.
    mesh_translation: Vec<[f64; 3]>,
}

fn decode(text: &str) -> Decoded {
    assert!(!text.contains('\r'), "CR in a glTF file");
    assert!(text.ends_with('\n'));
    assert!(!text.contains("\"animations\""));
    assert!(!text.contains("\"skins\""));
    let root = parse_json(text);
    assert_eq!(root.get("asset").get("version").str(), "2.0");
    let generator = root
        .get("asset")
        .opt("generator")
        .map(|g| g.str().to_string())
        .unwrap_or_default();
    let (frame, structure, dt, nodes) = match root.get("asset").opt("extras") {
        None => (None, None, None, None),
        Some(extras) => (
            Some(extras.get("frame").u64()),
            Some(extras.get("structure").str().to_string()),
            Some(extras.get("dt").f64()),
            Some(extras.get("nodes").u64()),
        ),
    };
    let scene = root.get("scene").u64() as usize;
    let scene_nodes = root.get("scenes").arr()[scene].get("nodes").arr();
    let bin_json = &root.get("buffers").arr()[0];
    let uri = bin_json.get("uri").str();
    let prefix = "data:application/octet-stream;base64,";
    assert!(
        uri.starts_with(prefix),
        "buffer is not an embedded data URI"
    );
    let bin = b64_decode(&uri[prefix.len()..]);
    assert_eq!(bin.len(), bin_json.get("byteLength").u64() as usize);
    let views = root.get("bufferViews").arr();
    let accs = root.get("accessors").arr();
    let materials = root
        .get("materials")
        .arr()
        .iter()
        .map(|m| {
            let pbr = m.get("pbrMetallicRoughness");
            let factor = pbr.get("baseColorFactor").arr();
            Matl {
                name: m
                    .opt("name")
                    .map(|n| n.str().to_string())
                    .unwrap_or_default(),
                base: [
                    factor[0].f64(),
                    factor[1].f64(),
                    factor[2].f64(),
                    factor[3].f64(),
                ],
                metallic: pbr.get("metallicFactor").f64(),
                roughness: pbr.get("roughnessFactor").f64(),
                double_sided: m.opt("doubleSided").map(|b| b.bool()).unwrap_or(false),
                alpha: m
                    .opt("alphaMode")
                    .map(|s| s.str().to_string())
                    .unwrap_or_else(|| "OPAQUE".into()),
            }
        })
        .collect();
    let mut decoded = Decoded {
        generator,
        frame,
        structure,
        dt,
        nodes,
        materials,
        prims: Vec::new(),
        mesh_translation: Vec::new(),
    };
    let nodes_json = root.get("nodes");
    let meshes = root.get("meshes");
    for node in scene_nodes {
        walk(
            node.u64() as usize,
            nodes_json,
            meshes,
            accs,
            views,
            &bin,
            &mut decoded,
        );
    }
    decoded
}

fn walk(
    index: usize,
    nodes: &Json,
    meshes: &Json,
    accs: &[Json],
    views: &[Json],
    bin: &[u8],
    out: &mut Decoded,
) {
    let node = &nodes.arr()[index];
    if let Some(mesh_index) = node.opt("mesh") {
        if let Some(t) = node.opt("translation") {
            let t = t.arr();
            out.mesh_translation
                .push([t[0].f64(), t[1].f64(), t[2].f64()]);
        }
        let mesh = &meshes.arr()[mesh_index.u64() as usize];
        for prim in mesh.get("primitives").arr() {
            let mode = prim.opt("mode").map(|m| m.u64()).unwrap_or(4);
            assert_eq!(mode, 4, "mode is not TRIANGLES");
            let material = prim.get("material").u64() as usize;
            assert!(
                material < out.materials.len(),
                "material {material} is missing"
            );
            let pos_acc = prim.get("attributes").get("POSITION").u64() as usize;
            let nrm_acc = prim.get("attributes").get("NORMAL").u64() as usize;
            let idx_acc = prim.get("indices").u64() as usize;
            let positions = read_vec3(accs, views, bin, pos_acc);
            let normals = read_vec3(accs, views, bin, nrm_acc);
            let indices = read_indices(accs, views, bin, idx_acc);
            assert_eq!(positions.len(), normals.len());
            assert_eq!(indices.len() % 3, 0);
            assert!(!indices.is_empty());
            let n = positions.len() as u32;
            assert!(indices.iter().all(|&i| i < n));
            let lo = accs[pos_acc].get("min").arr();
            let hi = accs[pos_acc].get("max").arr();
            let pos_min = [lo[0].f32(), lo[1].f32(), lo[2].f32()];
            let pos_max = [hi[0].f32(), hi[1].f32(), hi[2].f32()];
            for p in &positions {
                for k in 0..3 {
                    assert!(p[k] >= pos_min[k] && p[k] <= pos_max[k]);
                }
            }
            out.prims.push(Prim {
                mode,
                positions,
                normals,
                indices,
            });
        }
    }
    if let Some(children) = node.opt("children") {
        let kids: Vec<usize> = children.arr().iter().map(|c| c.u64() as usize).collect();
        for kid in kids {
            walk(kid, nodes, meshes, accs, views, bin, out);
        }
    }
}

fn view_bytes<'a>(
    accs: &'a [Json],
    views: &[Json],
    bin: &'a [u8],
    acc: usize,
) -> (&'a [u8], &'a Json) {
    let accessor = &accs[acc];
    let view = &views[accessor.get("bufferView").u64() as usize];
    let start = view.opt("byteOffset").map(|n| n.u64()).unwrap_or(0) as usize
        + accessor.opt("byteOffset").map(|n| n.u64()).unwrap_or(0) as usize;
    let len = view.get("byteLength").u64() as usize;
    (&bin[start..start + len], accessor)
}

fn read_vec3(accs: &[Json], views: &[Json], bin: &[u8], acc: usize) -> Vec<[f32; 3]> {
    let (bytes, accessor) = view_bytes(accs, views, bin, acc);
    assert_eq!(accessor.get("componentType").u64(), 5126);
    assert_eq!(accessor.get("type").str(), "VEC3");
    let count = accessor.get("count").u64() as usize;
    assert_eq!(bytes.len(), count * 12);
    (0..count)
        .map(|i| {
            let o = i * 12;
            [
                f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()),
                f32::from_le_bytes(bytes[o + 4..o + 8].try_into().unwrap()),
                f32::from_le_bytes(bytes[o + 8..o + 12].try_into().unwrap()),
            ]
        })
        .collect()
}

fn read_indices(accs: &[Json], views: &[Json], bin: &[u8], acc: usize) -> Vec<u32> {
    let (bytes, accessor) = view_bytes(accs, views, bin, acc);
    assert_eq!(accessor.get("type").str(), "SCALAR");
    let count = accessor.get("count").u64() as usize;
    match accessor.get("componentType").u64() {
        5123 => {
            assert_eq!(bytes.len(), count * 2);
            (0..count)
                .map(|i| u16::from_le_bytes(bytes[i * 2..i * 2 + 2].try_into().unwrap()) as u32)
                .collect()
        }
        5125 => {
            assert_eq!(bytes.len(), count * 4);
            (0..count)
                .map(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
                .collect()
        }
        other => panic!("index component {other}"),
    }
}

fn f32_of(p: Vec3) -> [f32; 3] {
    [p.x as f32, p.y as f32, p.z as f32]
}

fn has_point(prims: &[Prim], p: [f32; 3]) -> bool {
    prims
        .iter()
        .any(|prim| prim.positions.iter().any(|q| q == &p))
}

fn triangle_count(decoded: &Decoded) -> usize {
    decoded.prims.iter().map(|p| p.indices.len() / 3).sum()
}

fn outward(decoded: &Decoded, center: Vec3) -> bool {
    let c = f32_of(center);
    decoded.prims.iter().all(|prim| {
        prim.indices.chunks(3).all(|ix| {
            let a = prim.positions[ix[0] as usize];
            let b = prim.positions[ix[1] as usize];
            let n = prim.normals[ix[0] as usize];
            let mid = [
                (a[0] + b[0] + prim.positions[ix[2] as usize][0]) / 3.0,
                (a[1] + b[1] + prim.positions[ix[2] as usize][1]) / 3.0,
                (a[2] + b[2] + prim.positions[ix[2] as usize][2]) / 3.0,
            ];
            let d = [mid[0] - c[0], mid[1] - c[1], mid[2] - c[2]];
            n[0] * d[0] + n[1] * d[1] + n[2] * d[2] > 0.0
        })
    })
}

const BROADSWORD_TRIANGLE: &str = r#"{
  "asset": { "version": "2.0" },
  "scene": 0,
  "scenes": [{ "nodes": [0] }],
  "nodes": [
    { "translation": [1, 0, 0], "children": [1] },
    { "translation": [0, 2, 0], "mesh": 0 }
  ],
  "meshes": [{
    "name": "tri",
    "primitives": [{
      "attributes": { "POSITION": 0, "NORMAL": 1 },
      "indices": 2,
      "material": 0
    }]
  }],
  "materials": [{
    "pbrMetallicRoughness": {
      "baseColorFactor": [0.8, 0.1, 0.1, 1],
      "metallicFactor": 0.25,
      "roughnessFactor": 0.5
    }
  }],
  "accessors": [
    { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0] },
    { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" },
    { "bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR" }
  ],
  "bufferViews": [
    { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
    { "buffer": 0, "byteOffset": 36, "byteLength": 36 },
    { "buffer": 0, "byteOffset": 72, "byteLength": 6 }
  ],
  "buffers": [{
    "byteLength": 80,
    "uri": "data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAACAPwAAAAAAAAAAAAAAAAAAgD8AAAAAAAAAAAAAAAAAAIA/AAAAAAAAAAAAAIA/AAAAAAAAAAAAAIA/AAABAAIAAAA="
  }]
}
"#;

/// The five records `parse_gltf_manifest` accepts on Broadsword `render-master`
/// (`src/dir_play.rs` at merge `238a9c2`, PR #5 and PR #8). Kept here so the check
/// does not link the renderer. The rejection strings below are the ones that test uses.
const PLAYER_HEADER: &str = "gltf-replay 1";
const PLAYER_MAX_FRAMES: u32 = 2000;
const PLAYER_MAX_NODES: u32 = 100_000;

#[derive(Debug)]
struct PlayerManifest {
    dt: f64,
    frames: u32,
    nodes: u32,
    structure: String,
}

fn parse_player_manifest(text: &str) -> Result<PlayerManifest, String> {
    if text.is_empty() {
        return Err("the file is empty".into());
    }
    if text.contains('\r') {
        return Err("a carriage return is not allowed".into());
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() || body.ends_with('\n') {
        return Err("a blank line is not allowed".into());
    }
    let lines: Vec<&str> = body.split('\n').collect();
    if lines.len() != 5 {
        return Err(format!("expected 5 records, found {}", lines.len()));
    }
    if lines[0] != PLAYER_HEADER {
        return Err(format!("the first record must be `{PLAYER_HEADER}`"));
    }
    let dt_text = player_field(lines[1], "dt")?;
    let frames_text = player_field(lines[2], "frames")?;
    let nodes_text = player_field(lines[3], "nodes")?;
    let structure = player_field(lines[4], "structure")?;
    let dt: f64 = dt_text
        .parse()
        .map_err(|_| format!("dt `{dt_text}` is not a number"))?;
    if !dt.is_finite() || dt <= 0.0 {
        return Err("dt must be a finite number greater than 0".into());
    }
    let frames = player_whole(frames_text, "frames")?;
    let nodes = player_whole(nodes_text, "nodes")?;
    if frames == 0 {
        return Err("frames must be at least 1".into());
    }
    if frames > PLAYER_MAX_FRAMES {
        return Err(format!("frames {frames} is above {PLAYER_MAX_FRAMES}"));
    }
    if nodes == 0 {
        return Err("nodes must be at least 1".into());
    }
    if nodes > PLAYER_MAX_NODES {
        return Err(format!("nodes {nodes} is above {PLAYER_MAX_NODES}"));
    }
    if !player_structure_token(structure) {
        return Err(format!("structure `{structure}` is not a single token"));
    }
    Ok(PlayerManifest {
        dt,
        frames,
        nodes,
        structure: structure.to_string(),
    })
}

fn player_field<'a>(line: &'a str, key: &str) -> Result<&'a str, String> {
    let mut parts = line.split(' ');
    let got = parts.next().unwrap_or("");
    if got != key {
        return Err(format!("expected `{key}`, found `{got}`"));
    }
    let value = parts
        .next()
        .ok_or_else(|| format!("`{key}` has no value"))?;
    if value.is_empty() || parts.next().is_some() {
        return Err(format!("`{key}` must be one token"));
    }
    Ok(value)
}

fn player_whole(text: &str, key: &str) -> Result<u32, String> {
    if text.starts_with('+') || text.starts_with('-') {
        return Err(format!("`{key}` must be a whole number"));
    }
    text.parse::<u32>()
        .map_err(|_| format!("`{key}` `{text}` is not a whole number"))
}

fn player_structure_token(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    s.len() <= 32 && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn assert_directory_matches_manifest(
    dir: &std::path::Path,
    replay: &crash_sim::gltf_export::GltfReplay,
) {
    let on_disk = std::fs::read_to_string(dir.join("manifest.txt")).unwrap();
    assert_eq!(on_disk, replay.manifest);
    assert!(on_disk.ends_with('\n'));
    assert!(!on_disk.contains('\r'));
    let parsed = parse_player_manifest(&on_disk).unwrap();
    assert_eq!(parsed.frames as usize, replay.frames.len());
    assert_eq!(parsed.nodes as usize, replay.nodes);
    assert_eq!(parsed.structure, replay.structure);
    assert_eq!(parsed.dt.to_bits(), replay.dt.to_bits());
    for index in 0..parsed.frames {
        let name = format!("frame_{index:06}.gltf");
        let text = std::fs::read_to_string(dir.join(&name)).unwrap();
        assert_eq!(text, replay.frames[index as usize]);
        assert!(
            text.len() <= MAX_FRAME_BYTES,
            "{name} is {} bytes",
            text.len()
        );
        let decoded = decode(&text);
        assert!(!decoded.prims.is_empty(), "{name} has no triangle");
        assert!(triangle_count(&decoded) > 0);
        assert_eq!(decoded.generator, GENERATOR);
        assert_eq!(decoded.frame, Some(index as u64));
        assert_eq!(
            decoded.structure.as_deref(),
            Some(parsed.structure.as_str())
        );
        assert_eq!(decoded.nodes, Some(parsed.nodes as u64));
        assert_eq!(decoded.dt.unwrap().to_bits(), parsed.dt.to_bits());
        assert!(decoded.mesh_translation.is_empty());
    }
}

#[test]
fn base64_decoder_reads_hello() {
    assert_eq!(b64_decode("aGVsbG8="), b"hello");
}

#[test]
fn decoder_reads_the_broadsword_triangle_fixture() {
    let decoded = decode(BROADSWORD_TRIANGLE);
    assert!(decoded.generator.is_empty());
    assert!(decoded.frame.is_none());
    assert_eq!(decoded.prims.len(), 1);
    assert_eq!(decoded.mesh_translation, vec![[0.0, 2.0, 0.0]]);
    let prim = &decoded.prims[0];
    assert_eq!(prim.mode, 4);
    assert_eq!(
        prim.positions,
        vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
    );
    assert!(prim.normals.iter().all(|n| n == &[0.0, 0.0, 1.0]));
    assert_eq!(prim.indices, vec![0, 1, 2]);
    assert_eq!(decoded.materials[0].metallic, 0.25);
    assert_eq!(decoded.materials[0].roughness, 0.5);
    assert_eq!(decoded.materials[0].base, [0.8, 0.1, 0.1, 1.0]);
    assert_eq!(decoded.materials[0].alpha, "OPAQUE");
    assert!(!decoded.materials[0].double_sided);
}

#[test]
fn a_cube_fall_matches_the_csv_run_and_lands_in_the_file() {
    let cfg = Config {
        duration: 0.04,
        ..Default::default()
    };
    let (samples, _, result) = run_checked_with_contact(&cfg);
    assert!(result.is_ok(), "{result:?}");
    let mut sim = Sim::new(cfg.clone());
    let mut recorded = vec![sim.pos.clone()];
    for _ in 0..samples.len() - 1 {
        sim.advance();
        recorded.push(sim.pos.clone());
    }
    for (frame, sample) in recorded.iter().zip(&samples) {
        let min_y = frame.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
        assert_eq!(min_y, sample.min_y);
    }
    let exported = export_sim(Sim::new(cfg), false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(exported.structure, "cube");
    assert_eq!(exported.nodes, 8);
    assert_eq!(exported.frames.len(), samples.len());
    assert_eq!(
        exported.manifest,
        "gltf-replay 1\ndt 0.01\nframes 5\nnodes 8\nstructure cube\n"
    );
    assert!(recorded[0][0].y > recorded[4][0].y, "the cube did not fall");
    for (i, frame) in exported.frames.iter().enumerate() {
        let decoded = decode(frame);
        assert_eq!(decoded.generator, GENERATOR);
        assert_eq!(decoded.frame, Some(i as u64));
        assert_eq!(decoded.structure.as_deref(), Some("cube"));
        assert_eq!(decoded.dt, Some(0.01));
        assert_eq!(decoded.nodes, Some(8));
        assert!(decoded.mesh_translation.is_empty());
        assert_eq!(triangle_count(&decoded), 12);
        assert_eq!(decoded.materials.len(), 1);
        assert_eq!(decoded.materials[0].name, "default");
        assert_eq!(decoded.materials[0].metallic, 0.0);
        assert_eq!(decoded.materials[0].roughness, 0.5);
        assert_eq!(decoded.materials[0].base[0], 0.75);
        assert!(!decoded.materials[0].double_sided);
        assert_eq!(decoded.materials[0].alpha, "OPAQUE");
        assert!(
            frame.contains("\"componentType\": 5123"),
            "cube indices should be u16"
        );
        assert!(!frame.contains("\"componentType\": 5125"));
        for p in &recorded[i] {
            assert!(
                has_point(&decoded.prims, f32_of(*p)),
                "frame {i} is missing {p:?}"
            );
        }
        let center = recorded[i].iter().fold(Vec3::ZERO, |a, p| a + *p) * (1.0 / 8.0);
        assert!(outward(&decoded, center), "frame {i} winds inward");
    }
    let again = export_sim(
        Sim::new(Config {
            duration: 0.04,
            ..Default::default()
        }),
        false,
        DEFAULT_BEAM_RADIUS,
    )
    .unwrap();
    assert_eq!(again.frames, exported.frames);
}

#[test]
fn an_untilted_cube_is_the_lattice_skin() {
    let cfg = Config {
        duration: 0.0,
        tilt: false,
        ..Default::default()
    };
    let exported = export_sim(Sim::new(cfg), false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(exported.structure, "skin");
    assert_eq!(exported.frames.len(), 1);
    assert_eq!(triangle_count(&decode(&exported.frames[0])), 12);
}

#[test]
fn box_skin_drops_nothing_on_the_surface_and_a_nudge_moves_one_corner() {
    let text = std::fs::read_to_string(root().join("scenarios/box.bsn")).unwrap();
    let body = body_text(&text);
    let mut replay = Replay::new(0.01).unwrap();
    let start = rest(&body);
    replay.push(&start).unwrap();
    let mut nudged = start.clone();
    nudged[0].y += 0.25;
    replay.push(&nudged).unwrap();
    let exported = export_replay(&replay, &body, false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(exported.structure, "skin");
    assert_eq!(exported.nodes, 12);
    let first = decode(&exported.frames[0]);
    let second = decode(&exported.frames[1]);
    assert_eq!(triangle_count(&first), 20);
    for p in &start {
        assert!(has_point(&first.prims, f32_of(*p)));
    }
    assert!(has_point(&second.prims, f32_of(nudged[0])));
    assert!(!has_point(&second.prims, f32_of(start[0])));
    assert!(has_point(&second.prims, f32_of(start[11])));
    let center = start.iter().fold(Vec3::ZERO, |a, p| a + *p) * (1.0 / 12.0);
    assert!(outward(&first, center));
}

#[test]
fn a_3x3x3_lattice_omits_the_centre_node() {
    let mut points = Vec::new();
    for iz in 0..3 {
        for iy in 0..3 {
            for ix in 0..3 {
                points.push(Vec3::new(ix as f64, iy as f64, iz as f64));
            }
        }
    }
    let structure = structure_from(&points, &[], false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(structure.name(), "skin");
    let frame = frame_gltf(&structure, &points, None, 0, 0.01).unwrap();
    let decoded = decode(&frame);
    assert_eq!(triangle_count(&decoded), 48);
    assert!(!has_point(&decoded.prims, [1.0, 1.0, 1.0]));
    assert!(has_point(&decoded.prims, [0.0, 0.0, 0.0]));
    let unique: std::collections::BTreeSet<_> = decoded
        .prims
        .iter()
        .flat_map(|p| p.positions.iter().copied())
        .map(|p| (p[0].to_bits(), p[1].to_bits(), p[2].to_bits()))
        .collect();
    assert_eq!(unique.len(), 26);
}

#[test]
fn car_basic_exports_the_chassis_skin() {
    let text = std::fs::read_to_string(root().join("scenarios/car_basic.bsn")).unwrap();
    let body = body_text(&text);
    assert!(!body.wheels.is_empty());
    let mut replay = Replay::new(0.01).unwrap();
    replay.push(&rest(&body)).unwrap();
    let exported = export_replay(&replay, &body, false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(exported.structure, "skin");
    assert_eq!(exported.nodes, 40);
    let decoded = decode(&exported.frames[0]);
    assert_eq!(triangle_count(&decoded), 76);
    for n in &body.nodes {
        assert!(has_point(&decoded.prims, f32_of(n.pos)));
    }
    let unique: std::collections::BTreeSet<_> = decoded
        .prims
        .iter()
        .flat_map(|p| p.positions.iter().copied())
        .map(|p| (p[0].to_bits(), p[1].to_bits(), p[2].to_bits()))
        .collect();
    assert_eq!(unique.len(), 40);
}

#[test]
fn beams_are_outward_prisms_and_a_broken_one_is_dropped() {
    let body = two_node_body();
    let beams = pairs(&body);
    let structure = structure_from(&rest(&body), &beams, true, 0.02).unwrap();
    assert_eq!(structure.name(), "beams");
    let frame = frame_gltf(&structure, &rest(&body), None, 0, 0.01).unwrap();
    let decoded = decode(&frame);
    assert_eq!(triangle_count(&decoded), 8);
    assert_eq!(decoded.materials[0].name, "beam");
    assert_eq!(decoded.materials[0].metallic, 1.0);
    assert_eq!(decoded.materials[0].roughness, 0.35);
    assert_eq!(decoded.materials[0].base[0], 0.55);
    assert!(outward(&decoded, Vec3::new(0.5, 0.0, 0.0)));
    for axis in [
        (Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)),
        (Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 2.0)),
    ] {
        let pts = vec![axis.0, axis.1];
        let mid = (axis.0 + axis.1) * 0.5;
        let text = frame_gltf(&structure, &pts, None, 0, 0.01).unwrap();
        assert!(outward(&decode(&text), mid), "inward prism {axis:?}");
    }
    let broken = frame_gltf(&structure, &rest(&body), Some(&[true]), 1, 0.01);
    assert!(broken.unwrap_err().contains("no triangle"));
    let beams = vec![(0u32, 1u32), (0, 1)];
    let pts = vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0)];
    let structure = structure_from(&pts, &beams, true, DEFAULT_BEAM_RADIUS).unwrap();
    let both = decode(&frame_gltf(&structure, &pts, Some(&[false, false]), 0, 0.01).unwrap());
    let one = decode(&frame_gltf(&structure, &pts, Some(&[true, false]), 0, 0.01).unwrap());
    assert_eq!(triangle_count(&both), 16);
    assert_eq!(triangle_count(&one), 8);
}

#[test]
fn painted_faces_are_two_metallic_roughness_materials() {
    let mesh = Mesh {
        pos: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ],
        faces: vec![vec![0, 1, 2], vec![0, 2, 3]],
        materials: vec![
            FaceMaterial::plain(),
            FaceMaterial::new("paint", Paint::new(0.8, 0.1, 0.1).unwrap()).unwrap(),
        ],
    };
    let structure = structure_from_mesh(&mesh).unwrap();
    assert_eq!(structure.name(), "mesh");
    let decoded = decode(&frame_gltf(&structure, &mesh.pos, None, 0, 0.01).unwrap());
    assert_eq!(decoded.prims.len(), 2);
    assert_eq!(decoded.materials[0].name, "default");
    assert_eq!(decoded.materials[1].name, "paint");
    assert_eq!(decoded.materials[1].base, [0.8, 0.1, 0.1, 1.0]);
    assert_eq!(decoded.materials[1].metallic, 0.0);
    assert_eq!(triangle_count(&decoded), 2);
}

#[test]
fn wide_index_buffers_use_unsigned_int() {
    let pts = vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0)];
    let beams = vec![(0u32, 1u32); 2731];
    let structure = structure_from(&pts, &beams, true, 0.02).unwrap();
    let text = frame_gltf(&structure, &pts, None, 0, 0.01).unwrap();
    assert!(text.contains("\"componentType\": 5125"));
    assert!(!text.contains("\"componentType\": 5123"));
    let decoded = decode(&text);
    assert!(triangle_count(&decoded) * 3 > 65536);
    assert_eq!(decoded.prims[0].indices.len(), 2731 * 8 * 3);
    assert_eq!(
        *decoded.prims[0].indices.iter().max().unwrap(),
        decoded.prims[0].indices.len() as u32 - 1
    );
}

#[test]
fn a_huge_duration_is_refused_and_one_frame_past_the_cap_is_too() {
    let huge = Config {
        duration: 1e20,
        ..Default::default()
    };
    let err = export_sim(Sim::new(huge), false, DEFAULT_BEAM_RADIUS).unwrap_err();
    assert!(err.contains("too many frames"), "{err}");
    assert!(err.contains(&MAX_FRAMES.to_string()), "{err}");
    assert!(!err.contains("overflow"), "{err}");

    // dt 0.01 and duration 20 s is 2000 steps plus the pose at t = 0: 2001 frames.
    let over = Config {
        duration: 20.0,
        dt: 0.01,
        ..Default::default()
    };
    let err = export_sim(Sim::new(over), false, DEFAULT_BEAM_RADIUS).unwrap_err();
    assert!(
        err.contains(&format!("too many frames: {} ", MAX_FRAMES + 1)),
        "{err}"
    );
    assert!(err.contains(&format!("at most {MAX_FRAMES}")), "{err}");
}

#[test]
fn a_zero_length_beam_is_skipped_and_a_frame_of_only_those_is_refused() {
    let body = body_text(
        "bsn 1\nmaterial m stiffness 1 damping 0\nnode 0 0 0 0 mass 1\nnode 1 1 0 0 mass 1\nnode 2 0 1 0 mass 1\nnode 3 0 2 0 mass 1\nbeam 0 1 m\nbeam 2 3 m\n",
    );
    let mut replay = Replay::new(0.01).unwrap();
    replay
        .push(&[
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 2.0, 0.0),
        ])
        .unwrap();
    let exported = export_replay(&replay, &body, false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(exported.structure, "beams");
    assert_eq!(triangle_count(&decode(&exported.frames[0])), 8);

    let mut collapsed = Replay::new(0.01).unwrap();
    collapsed.push(&[Vec3::ZERO; 4]).unwrap();
    let err = export_replay(&collapsed, &body, false, DEFAULT_BEAM_RADIUS).unwrap_err();
    assert!(err.contains("no triangle"), "{err}");
    assert!(!err.contains("zero length"), "{err}");
}

#[test]
fn refusals_name_the_problem() {
    let err = structure_from(&[Vec3::ZERO; 1], &[], false, 0.02).unwrap_err();
    assert!(err.contains("no lattice skin and no beam"), "{err}");
    let err = structure_from(&[Vec3::ZERO; 2], &[(0, 0)], true, 0.02).unwrap_err();
    assert!(err.contains("joins a node to itself"), "{err}");
    let err = structure_from(&[Vec3::ZERO; 2], &[(0, 5)], true, 0.02).unwrap_err();
    assert!(err.contains("names a node"), "{err}");
    let err = structure_from(
        &[Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0)],
        &[(0, 1)],
        true,
        0.0,
    )
    .unwrap_err();
    assert!(err.contains("beam radius"), "{err}");
    let err = structure_from(&[Vec3::ZERO; MAX_NODES + 1], &[], false, 0.02).unwrap_err();
    assert!(err.contains("too many nodes"), "{err}");
    let mut faces = Vec::new();
    let mut materials = Vec::new();
    for _ in 0..MAX_TRIANGLES + 1 {
        faces.push(vec![0, 1, 2]);
        materials.push(FaceMaterial::plain());
    }
    let mesh = Mesh {
        pos: vec![
            Vec3::ZERO,
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ],
        faces,
        materials,
    };
    let err = structure_from_mesh(&mesh).unwrap_err();
    assert!(err.contains("too many triangles"), "{err}");

    let cfg = Config {
        duration: 30.0,
        ..Default::default()
    };
    let err = export_sim(Sim::new(cfg), false, DEFAULT_BEAM_RADIUS).unwrap_err();
    assert!(err.contains("too many frames"), "{err}");
    assert!(err.contains(&MAX_FRAMES.to_string()));

    let body = two_node_body();
    let mut replay = Replay::new(0.01).unwrap();
    replay.push(&[Vec3::ZERO]).unwrap();
    let err = export_replay(&replay, &body, false, DEFAULT_BEAM_RADIUS).unwrap_err();
    assert!(err.contains("the replay has 1 nodes"), "{err}");

    replay.frames.clear();
    replay.push(&rest(&body)).unwrap();
    replay.frames[0][0].x = f64::NAN;
    let err = export_replay(&replay, &body, false, DEFAULT_BEAM_RADIUS).unwrap_err();
    assert!(err.contains("not finite"), "{err}");

    let mut huge = Replay::new(0.01).unwrap();
    let pose = rest(&body);
    for _ in 0..=MAX_FRAMES {
        huge.push(&pose).unwrap();
    }
    let err = export_replay(&huge, &body, true, DEFAULT_BEAM_RADIUS).unwrap_err();
    assert!(err.contains("too many frames"), "{err}");
}

#[test]
fn files_round_trip_byte_for_byte() {
    let body = two_node_body();
    let mut replay = Replay::new(0.02).unwrap();
    replay.push(&rest(&body)).unwrap();
    let exported = export_replay(&replay, &body, true, DEFAULT_BEAM_RADIUS).unwrap();
    let dir = scratch("round");
    write_gltf_replay(&dir, &exported).unwrap();
    let manifest = std::fs::read_to_string(dir.join("manifest.txt")).unwrap();
    let frame = std::fs::read_to_string(dir.join("frame_000000.gltf")).unwrap();
    assert_eq!(manifest, exported.manifest);
    assert_eq!(frame, exported.frames[0]);
    assert_eq!(summary(&exported), "frames=1 structure=beams dt=0.02\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cli_writes_a_skin_and_refuses_a_bad_flag() {
    let dir = scratch("cli-box");
    let out = Command::new(bin())
        .arg("gltf")
        .arg("--body")
        .arg(root().join("scenarios/box.bsn"))
        .arg("--out")
        .arg(&dir)
        .arg("--duration")
        .arg("0.02")
        .arg("--dt")
        .arg("0.01")
        .arg("--substeps")
        .arg("10")
        .arg("--gravity")
        .arg("0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout, "frames=3 structure=skin dt=0.01\n");
    assert!(!stdout.contains("min_y"));
    let manifest = std::fs::read_to_string(dir.join("manifest.txt")).unwrap();
    assert!(manifest.starts_with("gltf-replay 1\n"));
    let parsed = parse_player_manifest(&manifest).unwrap();
    assert_eq!(parsed.frames, 3);
    assert_eq!(parsed.nodes, 12);
    assert_eq!(parsed.structure, "skin");
    assert_eq!(parsed.dt.to_bits(), 0.01_f64.to_bits());
    for index in 0..parsed.frames {
        let text = std::fs::read_to_string(dir.join(format!("frame_{index:06}.gltf"))).unwrap();
        assert!(text.len() <= MAX_FRAME_BYTES);
        let decoded = decode(&text);
        assert!(triangle_count(&decoded) > 0);
        assert_eq!(decoded.frame, Some(index as u64));
        assert_eq!(decoded.structure.as_deref(), Some("skin"));
    }
    assert!(dir.join("frame_000002.gltf").is_file());
    assert!(!dir.join("frame_000003.gltf").exists());
    let _ = std::fs::remove_dir_all(&dir);

    let huge = scratch("huge");
    let out = Command::new(bin())
        .arg("gltf")
        .arg("--out")
        .arg(&huge)
        .arg("--duration")
        .arg("1e20")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "stderr {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("too many frames"), "{err}");
    assert!(!err.contains("overflow"), "{err}");
    assert!(!err.contains("panicked"), "{err}");
    assert!(
        !huge.exists(),
        "a refused run must not create the directory"
    );

    let missing = Command::new(bin()).arg("gltf").output().unwrap();
    assert_eq!(missing.status.code(), Some(2));
    let err = String::from_utf8_lossy(&missing.stderr);
    assert!(err.contains("missing --out"), "{err}");

    let mixed = Command::new(bin())
        .args([
            "gltf",
            "--body",
            "x.bsn",
            "--out",
            "out",
            "--duration",
            "0.01",
            "--no-tilt",
        ])
        .output()
        .unwrap();
    assert_eq!(mixed.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&mixed.stderr).contains("--no-tilt"));
}

#[test]
fn the_cli_cube_falls_between_the_first_and_last_frame() {
    let dir = scratch("cli-cube");
    let out = Command::new(bin())
        .arg("gltf")
        .arg("--out")
        .arg(&dir)
        .arg("--duration")
        .arg("0.04")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "frames=5 structure=cube dt=0.01\n"
    );
    let first = decode(&std::fs::read_to_string(dir.join("frame_000000.gltf")).unwrap());
    let last = decode(&std::fs::read_to_string(dir.join("frame_000004.gltf")).unwrap());
    let min_y = |d: &Decoded| {
        d.prims
            .iter()
            .flat_map(|p| p.positions.iter().map(|v| v[1]))
            .fold(f32::MAX, f32::min)
    };
    assert!(min_y(&last) < min_y(&first));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_player_grammar_rejects_the_dir_play_corpus() {
    assert_eq!(MAX_FRAMES, PLAYER_MAX_FRAMES as usize);
    assert_eq!(MAX_NODES, PLAYER_MAX_NODES as usize);
    assert_eq!(MAX_FRAME_BYTES, 32 * 1024 * 1024);
    let over_frames = format!(
        "{PLAYER_HEADER}\ndt 0.01\nframes {}\nnodes 8\nstructure cube\n",
        PLAYER_MAX_FRAMES + 1
    );
    let over_nodes = format!(
        "{PLAYER_HEADER}\ndt 0.01\nframes 1\nnodes {}\nstructure cube\n",
        PLAYER_MAX_NODES + 1
    );
    let long_structure = format!(
        "{PLAYER_HEADER}\ndt 0.01\nframes 1\nnodes 8\nstructure {}\n",
        "a".repeat(33)
    );
    let cases = [
        ("", "empty"),
        (
            "gltf-replay 1\r\ndt 0.01\nframes 1\nnodes 8\nstructure cube\n",
            "carriage",
        ),
        (
            "gltf-replay 2\ndt 0.01\nframes 1\nnodes 8\nstructure cube\n",
            "first record",
        ),
        (
            "gltf-replay 1\nframes 1\ndt 0.01\nnodes 8\nstructure cube\n",
            "expected `dt`",
        ),
        (
            "gltf-replay 1\ndt 0\nframes 1\nnodes 8\nstructure cube\n",
            "greater than 0",
        ),
        (
            "gltf-replay 1\ndt 0.01\nframes 0\nnodes 8\nstructure cube\n",
            "at least 1",
        ),
        (over_frames.as_str(), "above"),
        (
            "gltf-replay 1\ndt 0.01\nframes 1\nnodes 0\nstructure cube\n",
            "nodes",
        ),
        (over_nodes.as_str(), "above"),
        (
            "gltf-replay 1\ndt 0.01\nframes 1\nnodes 8\nstructure ../cube\n",
            "token",
        ),
        (long_structure.as_str(), "token"),
        (
            "gltf-replay 1\ndt 0.01\nframes +1\nnodes 8\nstructure cube\n",
            "whole number",
        ),
        (
            "gltf-replay 1\ndt 0.01\nframes 1\nnodes 8\nstructure cube\nextra\n",
            "5 records",
        ),
        (
            "gltf-replay 1\ndt 0.01\nframes 1\nnodes 8\nstructure cube\n\n",
            "blank",
        ),
    ];
    for (text, needle) in cases {
        let err = parse_player_manifest(text).unwrap_err();
        assert!(
            err.contains(needle),
            "{err} does not contain {needle} for {text:?}"
        );
    }
    let missing_newline = "gltf-replay 1\ndt 0.01\nframes 1\nnodes 8\nstructure cube";
    let parsed = parse_player_manifest(missing_newline).unwrap();
    assert_eq!(parsed.frames, 1);
    assert_eq!(parsed.structure, "cube");
}

#[test]
fn exported_directories_round_trip_through_the_player_grammar() {
    let single_material_bytes = MAX_TRIANGLES * (3 * 12 + 3 * 12 + 3 * 4);
    let encoded = single_material_bytes.div_ceil(3) * 4;
    assert!(
        encoded + 2_000_000 <= MAX_FRAME_BYTES,
        "a single-material frame at the triangle cap stays within the player's 32 MiB file cap"
    );

    let cfg = Config {
        duration: 0.04,
        ..Default::default()
    };
    let sim = Sim::new(cfg.clone());
    let start = sim.pos.clone();
    let exported = export_sim(Sim::new(cfg.clone()), false, DEFAULT_BEAM_RADIUS).unwrap();
    let again = export_sim(Sim::new(cfg), false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(again.manifest, exported.manifest);
    assert_eq!(again.frames, exported.frames);
    assert_eq!(exported.structure, "cube");
    assert_eq!(exported.frames.len(), 5);
    let dir = scratch("grammar-cube");
    write_gltf_replay(&dir, &exported).unwrap();
    assert_directory_matches_manifest(&dir, &exported);
    let first = decode(&exported.frames[0]);
    for p in &start {
        assert!(
            has_point(&first.prims, f32_of(*p)),
            "frame 0 is missing {p:?}"
        );
    }
    let last = decode(exported.frames.last().unwrap());
    let min_y = |d: &Decoded| {
        d.prims
            .iter()
            .flat_map(|p| p.positions.iter().map(|v| v[1]))
            .fold(f32::MAX, f32::min)
    };
    assert!(min_y(&last) < min_y(&first), "the cube did not fall");

    let held = Config {
        duration: 0.0,
        ..Default::default()
    };
    let short = export_sim(Sim::new(held), false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(short.frames.len(), 1);
    let stale = std::fs::read(dir.join("frame_000004.gltf")).unwrap();
    write_gltf_replay(&dir, &short).unwrap();
    assert_eq!(std::fs::read(dir.join("frame_000004.gltf")).unwrap(), stale);
    let listed =
        parse_player_manifest(&std::fs::read_to_string(dir.join("manifest.txt")).unwrap()).unwrap();
    assert_eq!(listed.frames, 1);
    assert_eq!(listed.structure, "cube");
    assert_eq!(
        std::fs::read_to_string(dir.join("frame_000000.gltf")).unwrap(),
        short.frames[0]
    );
    let _ = std::fs::remove_dir_all(&dir);

    let mut text = String::from("bsn 1\nmaterial m stiffness 1 damping 0\n");
    let mut points = Vec::new();
    let mut index = 0;
    for z in 0..3 {
        for y in 0..3 {
            for x in 0..3 {
                text.push_str(&format!("node {index} {x} {y} {z} mass 1\n"));
                points.push(Vec3::new(x as f64, y as f64, z as f64));
                index += 1;
            }
        }
    }
    let body = body_text(&text);
    let mut replay = Replay::new(0.01).unwrap();
    replay.push(&points).unwrap();
    let skin = export_replay(&replay, &body, false, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(skin.structure, "skin");
    assert_eq!(skin.nodes, 27);
    let skin_dir = scratch("grammar-skin");
    write_gltf_replay(&skin_dir, &skin).unwrap();
    assert_directory_matches_manifest(&skin_dir, &skin);
    let decoded = decode(&skin.frames[0]);
    assert!(!has_point(&decoded.prims, [1.0, 1.0, 1.0]));
    assert!(has_point(&decoded.prims, [0.0, 0.0, 0.0]));
    let unique: std::collections::BTreeSet<_> = decoded
        .prims
        .iter()
        .flat_map(|p| p.positions.iter().copied())
        .map(|p| (p[0].to_bits(), p[1].to_bits(), p[2].to_bits()))
        .collect();
    assert_eq!(unique.len(), 26);
    let _ = std::fs::remove_dir_all(&skin_dir);

    let beams_body = two_node_body();
    let mut beams = Replay::new(0.02).unwrap();
    beams.push(&rest(&beams_body)).unwrap();
    let beams_export = export_replay(&beams, &beams_body, true, DEFAULT_BEAM_RADIUS).unwrap();
    assert_eq!(beams_export.structure, "beams");
    assert_eq!(beams_export.nodes, 2);
    let beams_dir = scratch("grammar-beams");
    write_gltf_replay(&beams_dir, &beams_export).unwrap();
    assert_directory_matches_manifest(&beams_dir, &beams_export);
    assert_eq!(triangle_count(&decode(&beams_export.frames[0])), 8);
    let _ = std::fs::remove_dir_all(&beams_dir);
}
