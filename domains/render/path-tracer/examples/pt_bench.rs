use path_tracer::bvh::{Bvh, Triangle};
use path_tracer::denoise::denoise_atrous;
use path_tracer::hash::sha256_hex;
use path_tracer::integrator::{RenderParams, render_candidate};
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Ray, Rng, RngExt, Vec3, Vec3Ext};
use path_tracer::scene::{Camera, build_cornell_box};
use path_tracer::studio::{
    AreaLightQuad, RichMaterial, StudioBackdrop, StudioScene, TileRenderParams, render_tile_mt,
};
use path_tracer::studio_bvh::{CompactTriangle, StudioBvh};
use std::time::Instant;

fn hash_vec3s(vs: &[Vec3]) -> String {
    let mut bytes = Vec::with_capacity(vs.len() * 24);
    for v in vs {
        bytes.extend_from_slice(&v.x.to_bits().to_le_bytes());
        bytes.extend_from_slice(&v.y.to_bits().to_le_bytes());
        bytes.extend_from_slice(&v.z.to_bits().to_le_bytes());
    }
    sha256_hex(&bytes)[..16].to_owned()
}

fn hash_f32s(vs: &[[f32; 3]]) -> String {
    let mut bytes = Vec::with_capacity(vs.len() * 12);
    for v in vs {
        bytes.extend_from_slice(&v[0].to_bits().to_le_bytes());
        bytes.extend_from_slice(&v[1].to_bits().to_le_bytes());
        bytes.extend_from_slice(&v[2].to_bits().to_le_bytes());
    }
    sha256_hex(&bytes)[..16].to_owned()
}

fn terrain_triangles(nx: usize, nz: usize) -> Vec<Triangle> {
    let vx = nx + 1;
    let vz = nz + 1;
    let mut verts = Vec::with_capacity(vx * vz);
    for iz in 0..vz {
        let z = (iz as f64 / nz as f64) * 20.0 - 10.0;
        for ix in 0..vx {
            let x = (ix as f64 / nx as f64) * 20.0 - 10.0;
            let y = (x * 0.5).sin() * (z * 0.5).cos() * 1.5;
            verts.push(Vec3::new(x, y, z));
        }
    }
    let mut tris = Vec::with_capacity(nx * nz * 2);
    for iz in 0..nz {
        for ix in 0..nx {
            let i00 = iz * vx + ix;
            let i10 = i00 + 1;
            let i01 = (iz + 1) * vx + ix;
            let i11 = i01 + 1;
            tris.push(
                Triangle::from_vertices_flat(verts[i00], verts[i01], verts[i10], 0, 1e4).unwrap(),
            );
            tris.push(
                Triangle::from_vertices_flat(verts[i10], verts[i01], verts[i11], 0, 1e4).unwrap(),
            );
        }
    }
    tris
}

fn uv_sphere_compact(rings: usize, sectors: usize, center: [f32; 3], radius: f32, mat_id: u32) -> Vec<CompactTriangle> {
    let mut pts = Vec::with_capacity((rings + 1) * (sectors + 1));
    let mut nrms = Vec::with_capacity((rings + 1) * (sectors + 1));
    for r in 0..=rings {
        let phi = std::f64::consts::PI * (r as f64) / (rings as f64);
        let (sp, cp) = phi.sin_cos();
        for s in 0..=sectors {
            let theta = 2.0 * std::f64::consts::PI * (s as f64) / (sectors as f64);
            let (st, ct) = theta.sin_cos();
            let nx = (sp * ct) as f32;
            let ny = cp as f32;
            let nz = (sp * st) as f32;
            let bump = 1.0 + 0.04 * (nx * 7.0).sin() * (ny * 6.0).cos();
            let rr = radius * bump;
            pts.push([center[0] + nx * rr, center[1] + ny * rr, center[2] + nz * rr]);
            nrms.push([nx, ny, nz]);
        }
    }
    let stride = sectors + 1;
    let mut tris = Vec::with_capacity(rings * sectors * 2);
    let push_tri = |tris: &mut Vec<CompactTriangle>, a: usize, b: usize, c: usize| {
        let t = CompactTriangle {
            v: [pts[a], pts[b], pts[c]],
            n: [nrms[a], nrms[b], nrms[c]],
            uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            tangent: [[1.0, 0.0, 0.0, 1.0]; 3],
            material_id: mat_id,
            sss_group_id: 0,
        };
        if t.area() > 1e-12 {
            tris.push(t);
        }
    };
    for r in 0..rings {
        for s in 0..sectors {
            let i00 = r * stride + s;
            let i10 = i00 + 1;
            let i01 = (r + 1) * stride + s;
            let i11 = i01 + 1;
            if r > 0 {
                push_tri(&mut tris, i00, i01, i10);
            }
            if r + 1 < rings {
                push_tri(&mut tris, i10, i01, i11);
            }
        }
    }
    tris
}

fn main() {
    // 1. Cornell Box render_candidate + denoise_atrous
    let cornell = build_cornell_box(true, 10_000, 1e4).expect("cornell");
    let c_params = RenderParams {
        width: 128,
        height: 128,
        spp: 64,
        max_depth: 5,
        seed: 0xC04E_1101,
        allow_indirect: true,
    };
    let t0 = Instant::now();
    let c_out = render_candidate(&cornell, c_params);
    let cornell_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let c_den = denoise_atrous(&c_out, 0.35, 0.2, 0.15);
    let denoise_ms = t0.elapsed().as_secs_f64() * 1e3;

    // 2. Bvh build + trace (50k tris, 50k rays)
    let tris = terrain_triangles(160, 160); // 51,200 tris
    let t0 = Instant::now();
    let bvh = Bvh::build(tris, 100_000, 1e4).expect("bvh build");
    let bvh_build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let mut rng = Rng::from_seed(0xB440_9999);
    let rays: Vec<Ray> = (0..50_000)
        .map(|_| {
            let o = Vec3::new(
                rng.next_f64() * 22.0 - 11.0,
                3.0 + rng.next_f64() * 8.0,
                rng.next_f64() * 22.0 - 11.0,
            );
            let target = Vec3::new(
                rng.next_f64() * 20.0 - 10.0,
                rng.next_f64() * 3.0 - 1.5,
                rng.next_f64() * 20.0 - 10.0,
            );
            Ray {
                origin: o,
                dir: (target - o).normalize_checked().unwrap(),
                t_min: 1e-5,
                t_max: 1e4,
            }
        })
        .collect();
    let t0 = Instant::now();
    let mut hits = 0usize;
    let mut t_sum = 0.0_f64;
    for r in &rays {
        if let Some(h) = bvh.intersect(r) {
            hits += 1;
            t_sum += h.t;
        }
    }
    let bvh_trace_ms = t0.elapsed().as_secs_f64() * 1e3;

    // 3. StudioBvh build + StudioScene render_tile_mt (20k-tri bumpy sphere + floor, 128x128 @ 32 spp)
    let mut s_tris = uv_sphere_compact(100, 100, [0.0, 1.0, 0.0], 0.9, 0);
    // Floor quad
    let floor_pts = [[-4.0_f32, 0.0, -4.0], [4.0, 0.0, -4.0], [4.0, 0.0, 4.0], [-4.0, 0.0, 4.0]];
    s_tris.push(CompactTriangle::from_vertices_flat(floor_pts[0], floor_pts[2], floor_pts[1], 1, 0).unwrap());
    s_tris.push(CompactTriangle::from_vertices_flat(floor_pts[0], floor_pts[3], floor_pts[2], 1, 0).unwrap());
    let s_tri_count = s_tris.len();

    let t0 = Instant::now();
    let sbvh = StudioBvh::build(s_tris, Vec::new(), 1e4).expect("studio bvh");
    let sbvh_build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let mat_sphere = RichMaterial {
        coat_weight: 0.35,
        coat_roughness: 0.08,
        ..RichMaterial::from_pbr(
            PbrMaterial::new(Vec3::new(0.76, 0.52, 0.42), 0.15, 0.32, 1.0, Vec3::ZERO).unwrap(),
        )
    };
    let mat_floor = RichMaterial::from_pbr(
        PbrMaterial::new(Vec3::new(0.65, 0.64, 0.62), 0.0, 0.75, 0.5, Vec3::ZERO).unwrap(),
    );
    let light_key = AreaLightQuad::from_center_target(
        Vec3::new(2.2, 3.0, 2.2),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        1.6,
        1.6,
        Vec3::new(14.0, 13.0, 11.5),
    );
    let light_fill = AreaLightQuad::from_center_target(
        Vec3::new(-2.6, 2.0, 1.8),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        2.0,
        1.4,
        Vec3::new(4.5, 5.0, 6.0),
    );
    let studio_scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 1.35, 3.2),
            look_at: Vec3::new(0.0, 0.95, 0.0),
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 42.0,
        },
        bvh: sbvh,
        materials: vec![mat_sphere, mat_floor],
        textures: Vec::new(),
        lights: vec![light_key, light_fill],
        backdrop: StudioBackdrop::default(),
        character_aabb: None,
        lights_visible_to_camera: false,
    };
    let t_params = TileRenderParams {
        full_width: 128,
        full_height: 128,
        tile_x: 0,
        tile_y: 0,
        tile_w: 128,
        tile_h: 128,
        halo_px: 0,
        spp: 32,
        min_spp: 32,
        variance_threshold: 0.0,
        max_depth: 5,
        seed: 0x570D_1001,
        denoise: true,
        ..TileRenderParams::default()
    };
    let t0 = Instant::now();
    let s_out = render_tile_mt(&studio_scene, t_params);
    let studio_ms = t0.elapsed().as_secs_f64() * 1e3;

    println!(
        "pt_bench cornell_128x128x64_ms={cornell_ms:.2} denoise_ms={denoise_ms:.2} c_sha={} d_sha={} | bvh_51k build_ms={bvh_build_ms:.2} trace_50k_ms={bvh_trace_ms:.2} hits={hits} t_sum={t_sum:.3} | studio_{s_tri_count}t sbvh_build_ms={sbvh_build_ms:.2} render_128x128x32_ms={studio_ms:.2} s_sha={}",
        hash_vec3s(&c_out.radiance),
        hash_vec3s(&c_den),
        hash_f32s(&s_out.radiance),
    );
}
