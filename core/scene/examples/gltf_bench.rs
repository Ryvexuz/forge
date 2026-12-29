use scene::gltf::import_glb;
use scene::json;
use std::fmt::Write as _;
use std::time::Instant;

fn build_synthetic_glb(vert_count: usize, tri_count: usize, extra_nodes: usize) -> (Vec<u8>, String) {
    let mut bin = Vec::new();
    let push_pad = |buf: &mut Vec<u8>| {
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
    };

    let pos_off = bin.len();
    for i in 0..vert_count {
        let f = i as f32 * 0.01;
        for v in [f.sin(), f.cos(), (f * 0.5).sin()] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    let pos_len = bin.len() - pos_off;

    let norm_off = bin.len();
    for i in 0..vert_count {
        let f = i as f32 * 0.01;
        let x = f.sin() * 0.5;
        let z = f.cos() * 0.5;
        let y = (1.0 - x * x - z * z).max(0.0).sqrt();
        for v in [x, y, z] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    let norm_len = bin.len() - norm_off;

    let uv_off = bin.len();
    for i in 0..vert_count {
        let u = (i % 512) as f32 / 511.0;
        let v = (i / 512) as f32 / 511.0;
        bin.extend_from_slice(&u.to_le_bytes());
        bin.extend_from_slice(&v.to_le_bytes());
    }
    let uv_len = bin.len() - uv_off;

    let tan_off = bin.len();
    for _ in 0..vert_count {
        for v in [1.0_f32, 0.0, 0.0, 1.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    let tan_len = bin.len() - tan_off;

    let jnt_off = bin.len();
    for i in 0..vert_count {
        bin.extend_from_slice(&[(i & 31) as u8, ((i + 1) & 31) as u8, 0, 0]);
    }
    let jnt_len = bin.len() - jnt_off;
    push_pad(&mut bin);

    let wgt_off = bin.len();
    for _ in 0..vert_count {
        for v in [0.75_f32, 0.25, 0.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    let wgt_len = bin.len() - wgt_off;

    let idx_off = bin.len();
    let idx_count = tri_count * 3;
    for t in 0..tri_count {
        let a = (t % vert_count) as u32;
        let b = ((t + 1) % vert_count) as u32;
        let c = ((t + 2) % vert_count) as u32;
        bin.extend_from_slice(&a.to_le_bytes());
        bin.extend_from_slice(&b.to_le_bytes());
        bin.extend_from_slice(&c.to_le_bytes());
    }
    let idx_len = bin.len() - idx_off;
    push_pad(&mut bin);

    let mut json_str = String::with_capacity(extra_nodes * 160 + 2048);
    write!(
        json_str,
        r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{}}}],"bufferViews":[{{"buffer":0,"byteOffset":{pos_off},"byteLength":{pos_len}}},{{"buffer":0,"byteOffset":{norm_off},"byteLength":{norm_len}}},{{"buffer":0,"byteOffset":{uv_off},"byteLength":{uv_len}}},{{"buffer":0,"byteOffset":{tan_off},"byteLength":{tan_len}}},{{"buffer":0,"byteOffset":{jnt_off},"byteLength":{jnt_len}}},{{"buffer":0,"byteOffset":{wgt_off},"byteLength":{wgt_len}}},{{"buffer":0,"byteOffset":{idx_off},"byteLength":{idx_len}}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":{vert_count},"type":"VEC3"}},{{"bufferView":1,"componentType":5126,"count":{vert_count},"type":"VEC3"}},{{"bufferView":2,"componentType":5126,"count":{vert_count},"type":"VEC2"}},{{"bufferView":3,"componentType":5126,"count":{vert_count},"type":"VEC4"}},{{"bufferView":4,"componentType":5121,"count":{vert_count},"type":"VEC4"}},{{"bufferView":5,"componentType":5126,"count":{vert_count},"type":"VEC4"}},{{"bufferView":6,"componentType":5125,"count":{idx_count},"type":"SCALAR"}}],"meshes":[{{"name":"Hero","primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2,"TANGENT":3,"JOINTS_0":4,"WEIGHTS_0":5}},"indices":6}}]}}],"nodes":["#,
        bin.len()
    )
    .unwrap();

    for i in 0..extra_nodes {
        if i > 0 {
            json_str.push(',');
        }
        let mesh_part = if i == 0 { r#","mesh":0"# } else { "" };
        write!(
            json_str,
            r#"{{"name":"Node_{i:04}","translation":[{:.3},{:.3},{:.3}],"rotation":[0,0,0,1],"scale":[1,1,1]{mesh_part}}}"#,
            i as f32 * 0.25,
            (i % 17) as f32 * 0.1,
            (i / 17) as f32 * 0.5
        )
        .unwrap();
    }
    json_str.push_str(r#"],"scene":0,"scenes":[{"nodes":[0]}]}"#);

    let mut json_bytes = json_str.as_bytes().to_vec();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }
    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2_u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942_u32.to_le_bytes());
    glb.extend_from_slice(&bin);
    (glb, json_str)
}

fn main() {
    let (glb, json_str) = build_synthetic_glb(150_000, 300_000, 2_000);

    let t0 = Instant::now();
    let mut json_nodes = 0usize;
    for _ in 0..10 {
        let val = json::read(&json_str).expect("json::read");
        if let json::Value::Object(entries) = val {
            json_nodes += entries.len();
        }
    }
    let json_ms = t0.elapsed().as_secs_f64() * 1e3 / 10.0;

    let t0 = Instant::now();
    let mut checksum = 0.0_f64;
    let mut total_tris = 0usize;
    for _ in 0..5 {
        let doc = import_glb(&glb).expect("import_glb");
        let p = &doc.meshes[0].primitives[0];
        total_tris = p.indices.len() / 3;
        checksum += f64::from(p.positions[0][0])
            + f64::from(p.positions[p.positions.len() - 1][2])
            + f64::from(p.normals[0][1])
            + f64::from(p.texcoords[p.texcoords.len() - 1][0])
            + f64::from(p.tangents[0][0])
            + f64::from(p.joints[p.joints.len() - 1][0])
            + f64::from(p.weights[0][0])
            + f64::from(p.indices[p.indices.len() - 1]);
    }
    let glb_ms = t0.elapsed().as_secs_f64() * 1e3 / 5.0;

    println!(
        "gltf_bench glb_mb={:.1} json_kb={:.1} json_read_ms={json_ms:.2} import_glb_ms={glb_ms:.2} tris={total_tris} json_keys={json_nodes} chk={checksum:.3}",
        glb.len() as f64 / (1024.0 * 1024.0),
        json_str.len() as f64 / 1024.0,
    );
}
