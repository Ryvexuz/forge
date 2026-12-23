//! What a changed-vertices-only upload could save while Desktop Studio plays the hero.
//!
//! The hero here has the parts and the 45-frame walk cycle of the app's hero. Every pose
//! is clustered from scratch, so vertices move between clusters and the buffer layout
//! changes on every frame. Most of the geometry has to be written again either way.
//!
//! Timings: `cargo test --release -p gpu --test visbuffer_vertex_update -- --ignored --nocapture`
use std::time::Instant;

use adaptive_geom::{
    CameraView, ClusterDag, CutConfig, ParametricSolidKind, SourceMesh, VoxelGiGrid,
};
use gpu::visbuffer::{GpuVisBufferRenderer, VisDebugMode};

/// Size of Desktop Studio's 3D viewport.
const W: u32 = 922;
const H: u32 = 568;
const FRAMES: usize = 45;

fn hero_dag(frame: usize) -> ClusterDag {
    let phase = frame as f32 * std::f32::consts::TAU / FRAMES as f32;
    let bob = (phase * 2.0).sin().abs() * 0.04;
    let stride = phase.sin() * 0.22;
    let arm_swing = phase.sin() * 0.18;
    let solid =
        |kind, size, r, n| SourceMesh::parametric_solid(kind, size, r, n).expect("hero part");
    let arm = solid(
        ParametricSolidKind::ChamferedBlock,
        [0.16, 0.54, 0.16],
        0.02,
        2,
    );
    let leg = solid(
        ParametricSolidKind::ChamferedBlock,
        [0.20, 0.72, 0.22],
        0.02,
        2,
    );
    let bracket = solid(
        ParametricSolidKind::FilletedBracket,
        [0.78, 0.16, 0.26],
        0.03,
        4,
    );
    let one = [1.0; 3];
    let parts = [
        (
            SourceMesh::icosphere(2, 0.35),
            [0.0, 0.95 + bob, 0.0],
            [1.0, 1.35, 0.72],
            [0.24, 0.56, 0.92],
        ),
        (
            SourceMesh::icosphere(2, 0.22),
            [0.0, 1.62 + bob, 0.0],
            one,
            [0.88, 0.92, 0.96],
        ),
        (bracket, [0.0, 1.24 + bob, 0.0], one, [0.92, 0.52, 0.18]),
        (
            arm.clone(),
            [0.44, 0.94 + bob, -arm_swing],
            one,
            [0.72, 0.78, 0.86],
        ),
        (arm, [-0.44, 0.94 + bob, arm_swing], one, [0.72, 0.78, 0.86]),
        (
            leg.clone(),
            [0.16, 0.36 + bob * 0.5, stride],
            one,
            [0.16, 0.20, 0.28],
        ),
        (
            leg,
            [-0.16, 0.36 + bob * 0.5, -stride],
            one,
            [0.16, 0.20, 0.28],
        ),
    ];
    let mut hero = SourceMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        colors: Vec::new(),
        indices: Vec::new(),
        is_foliage: false,
    };
    for (mesh, offset, scale, tint) in parts {
        let base = hero.positions.len() as u32;
        for p in &mesh.positions {
            hero.positions
                .push(std::array::from_fn(|k| p[k] * scale[k] + offset[k]));
            hero.colors.push(tint);
        }
        hero.normals.extend_from_slice(&mesh.normals);
        hero.indices
            .extend(mesh.indices.iter().map(|t| t.map(|i| base + i)));
    }
    ClusterDag::build(&hero)
}

/// Packed vertices in the order `upload_scene` stores them.
fn packed_vertices(dag: &ClusterDag) -> Vec<[u32; 4]> {
    let mut words = Vec::new();
    for c in &dag.clusters {
        for ((q, n), color) in c.verts_q.iter().zip(&c.normals_oct).zip(&c.colors) {
            let rgb = color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u32);
            words.push([
                u32::from(q[0]) | (u32::from(q[1]) << 16),
                u32::from(q[2]),
                u32::from(n[0]) | (u32::from(n[1]) << 16),
                rgb[0] | (rgb[1] << 8) | (rgb[2] << 16),
            ]);
        }
    }
    words
}

/// If this fails because poses now keep their layout, updating only changed vertices
/// is worth measuring again.
#[test]
fn every_hero_pose_changes_the_vertex_layout() {
    let dags: Vec<_> = (0..FRAMES).map(hero_dag).collect();
    let (mut changed, mut total) = (0, 0);
    for frame in 0..FRAMES {
        let (from, to) = (&dags[frame], &dags[(frame + 1) % FRAMES]);
        let layout = |dag: &ClusterDag| -> Vec<(usize, usize)> {
            let sizes = dag.clusters.iter().map(|c| (c.verts_q.len(), c.tris.len()));
            sizes.collect()
        };
        assert_ne!(layout(from), layout(to), "frame {frame} kept its layout");

        let (old, new) = (packed_vertices(from), packed_vertices(to));
        let kept = old.iter().zip(&new).filter(|(a, b)| a == b).count();
        changed += new.len() - kept;
        total += new.len();
    }
    println!("{changed} of {total} vertices differ in place over one cycle");
    assert!(changed * 2 > total, "most vertices stayed in place");
}

#[test]
#[ignore = "timing measurement; run in release"]
fn measure_hero_upload_share_of_a_frame() {
    let dags: Vec<_> = (0..FRAMES).map(hero_dag).collect();
    let mut gi = VoxelGiGrid::new(24, 12, 24, [-52.0, -2.0, -52.0], 4.5);
    gi.propagate_sun_sky_bounce([0.45, 0.85, 0.30], [2.4, 2.25, 1.95], [0.45, 0.65, 0.95], 2);
    let view = CameraView {
        eye: [0.0, 1.0, 3.2],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 0.9,
        viewport_w: W,
        viewport_h: H,
        enable_frustum: true,
        enable_backface: true,
    };
    let cfg = CutConfig::default();
    let mut r = GpuVisBufferRenderer::new().expect("renderer");
    println!("{}", r.backend_label());

    let median = |us: &mut Vec<f64>| {
        us.sort_by(f64::total_cmp);
        us[us.len() / 2]
    };
    for round in 0..3 {
        let (mut upload, mut render) = (Vec::new(), Vec::new());
        for i in 0..FRAMES * 6 {
            let start = Instant::now();
            r.upload_scene(&dags[i % FRAMES], Some(&gi));
            upload.push(start.elapsed().as_secs_f64() * 1e6);
            let start = Instant::now();
            r.render_gpu_driven_two_pass(&view, &cfg, VisDebugMode::Shaded, W, H)
                .expect("render");
            render.push(start.elapsed().as_secs_f64() * 1e6);
        }
        let (upload, render) = (median(&mut upload), median(&mut render));
        println!(
            "round {round}: upload {upload:.0} us, render {render:.0} us, upload share {:.1}%",
            100.0 * upload / (upload + render)
        );
    }
}
