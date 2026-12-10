use std::fs;
use std::path::PathBuf;

use texture_author::{
    bake_high_to_low, decode_rgba8_png, export_wear_bundle, BakeOptions, MaterialStack, MeshSurface,
    MeshTriangle, MeshVertex, PbrLayer, SmartWearParams, TextureAuthorConfig, Vec2, Vec3,
};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = TextureAuthorConfig::load_from_crate_dir(&crate_dir).expect("load config");

    let n = Vec3::new(0.0, 0.0, 1.0);
    let t = Vec3::new(1.0, 0.0, 0.0);
    let low = MeshSurface {
        vertices: vec![
            MeshVertex { pos: Vec3::new(-0.3, -0.3, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.1, 0.1) },
            MeshVertex { pos: Vec3::new(0.3, -0.3, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.9, 0.1) },
            MeshVertex { pos: Vec3::new(0.3, 0.3, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.9, 0.9) },
            MeshVertex { pos: Vec3::new(-0.3, 0.3, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.1, 0.9) },
        ],
        triangles: vec![
            MeshTriangle { indices: [0, 1, 2], island_id: 1, material_id: 1 },
            MeshTriangle { indices: [0, 2, 3], island_id: 1, material_id: 1 },
        ],
    };

    // Curved dome high-poly patch for real curvature + normal + wear mask bake
    let nx = 20_usize;
    let ny = 20_usize;
    let radius = 1.5_f64;
    let mut high_verts = Vec::new();
    for iy in 0..=ny {
        let fy = iy as f64 / ny as f64;
        let y = -0.4 + 0.8 * fy;
        for ix in 0..=nx {
            let fx = ix as f64 / nx as f64;
            let x = -0.4 + 0.8 * fx;
            let z = (radius * radius - x * x - y * y).sqrt() - radius + 0.02;
            let hn = Vec3::new(x, y, z + radius - 0.02).try_normalize(1e-12).unwrap();
            let ht = (t - hn * t.dot(hn)).try_normalize(1e-12).unwrap();
            high_verts.push(MeshVertex {
                pos: Vec3::new(x, y, z),
                normal: hn,
                tangent: ht,
                bitangent_sign: 1.0,
                uv: Vec2::new(fx, fy),
            });
        }
    }
    let mut high_tris = Vec::new();
    let stride = nx + 1;
    for iy in 0..ny {
        for ix in 0..nx {
            let a = iy * stride + ix;
            let b = a + 1;
            let c = b + stride;
            let d = a + stride;
            high_tris.push(MeshTriangle { indices: [a, b, c], island_id: 1, material_id: 1 });
            high_tris.push(MeshTriangle { indices: [a, c, d], island_id: 1, material_id: 1 });
        }
    }
    let high = MeshSurface { vertices: high_verts, triangles: high_tris };

    let dim = 64_usize;
    let bake = bake_high_to_low(
        &low,
        &high,
        &BakeOptions {
            width: dim,
            height: dim,
            max_dim: cfg.max_dim,
            padding_px: cfg.bake_padding_px,
            cage_distance: cfg.cage_distance,
            ao_samples: 32,
            ao_radius: 0.5,
            compute_curvature: true,
            compute_ao: true,
            compute_thickness: false,
            curvature_step: 0.01,
        },
    )
    .expect("bake failed");

    let mut stack = MaterialStack::new(dim, dim, cfg.max_layers, cfg.max_dim).unwrap();
    stack.push_layer(PbrLayer::solid("painted_steel", dim, dim, [0.18, 0.28, 0.42, 1.0], 0.55, 0.05).unwrap()).unwrap();
    stack
        .add_smart_wear_layer(
            "edge_wear",
            &bake.curvature,
            &bake.ao,
            &bake.island_ids,
            &SmartWearParams {
                edge_curvature_gain: 0.7,
                cavity_ao_gain: 0.5,
                wear_albedo: [0.78, 0.78, 0.80],
                wear_roughness: 0.25,
                wear_metallic: 0.95,
                cavity_albedo: [0.05, 0.04, 0.03],
                cavity_roughness: 0.88,
            },
        )
        .unwrap();

    let flat = stack.flatten();
    let out_dir = crate_dir
        .join("..")
        .join("..")
        .join("..")
        .join("..")
        .join("scratch")
        .join(&cfg.artifact_subdir);
    let manifest = export_wear_bundle(&out_dir, &cfg.run_id, &flat, &bake).expect("export failed");

    // Independent PNG decode verification
    for file in ["albedo.png", "orm.png", "normal.png"] {
        let raw = fs::read(out_dir.join(file)).expect("read png");
        let (pw, ph, pixels) = decode_rgba8_png(&raw).expect("decode png");
        assert_eq!((pw, ph), (dim, dim));
        assert_eq!(pixels.len(), dim * dim);
    }

    println!(
        "export_wear: ok dim={}x{} albedo_hash={:016x} orm_hash={:016x} normal_hash={:016x}",
        manifest.width, manifest.height, manifest.albedo_hash, manifest.orm_hash, manifest.normal_hash
    );
}
