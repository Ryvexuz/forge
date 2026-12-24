//! Draws the same scenes with this crate's renderer and with `gpu::visbuffer`, and requires
//! the same pixels and cut counters.
//!
//! Both compile the same rasterization and shading code, `gpu::VISBUFFER_SHARED_WGSL`.
//!
//! The one exception is a pixel where two voxel brick faces are closer together than the
//! rounding error of their depths. Both renderers settle exact ties by whichever write lands
//! last, which can change from frame to frame.
//!
//! Known differences:
//! - Default sun: `gpu` uses `[0.45, 0.85, 0.30]` and has a setter; here it is fixed at [`SUN`].
//! - Edits after an upload: `gpu` uploads them on the next instanced render and keeps the GI
//!   grid. This crate drops the grid when it has to upload the whole scene again, and does not
//!   notice a mesh replaced by one with the same name and the same counts.
//! - Unknown `mesh_id`: `gpu` leaves the instance out, as `DagScene::select_cut` does; this
//!   crate returns an error.
//! - Non-uniform scale, which `DagInstance` does not support: `gpu` blends vertex normals and
//!   then transforms them; this crate transforms and normalizes them first.
//! - Only `gpu` has an albedo texture and partial cluster updates. Only this crate has separate
//!   Hi-Z, culling and cut-selection calls.

use adaptive_geom::{
    BiomePropKind, CameraView, ClusterDag, CutConfig, DagScene, ParametricSolidKind, SourceMesh,
    VoxelGiGrid,
};
use adaptive_render::{AdaptiveVisRenderer, VisDebugMode as AMode};
use gpu::visbuffer::{GpuVisBufferRenderer, VisDebugMode as GMode};

const W: u32 = 320;
const H: u32 = 240;
/// The fixed sun of `AdaptiveVisRenderer`.
const SUN: [f32; 3] = [0.55, 0.78, 0.30];
const MODES: [(AMode, GMode); 4] = [
    (AMode::Shaded, GMode::Shaded),
    (AMode::ClusterIds, GMode::ClusterIds),
    (AMode::VoxelBricks, GMode::VoxelBricks),
    (AMode::GiRadiance, GMode::GiRadiance),
];
const CFG: CutConfig = CutConfig {
    target_err_px: 1.0,
    sw_threshold_px: 8.0,
    voxel_crossover_px: 3.5,
    subpixel_cull_px: 0.5,
};

/// Pixels and the nine cut counters, in declaration order.
type Frame = (Vec<u8>, [u32; 9]);

/// `GpuDagCutStats` is a separate type in each crate.
macro_rules! frame {
    ($pixels:expr, $s:expr) => {
        (
            $pixels,
            [
                $s.hw_clusters,
                $s.sw_clusters,
                $s.voxel_bricks,
                $s.frustum_culled,
                $s.backface_culled,
                $s.subpixel_culled,
                $s.hiz_culled,
                $s.total_on_cut,
                $s.disoccluded_clusters,
            ],
        )
    };
}

struct Pair {
    adaptive: AdaptiveVisRenderer,
    gpu: GpuVisBufferRenderer,
}

impl Pair {
    fn new() -> Self {
        let mut gpu = GpuVisBufferRenderer::new().expect("gpu renderer");
        gpu.set_sun_direction(SUN);
        Self {
            adaptive: AdaptiveVisRenderer::new().expect("adaptive renderer"),
            gpu,
        }
    }

    fn upload(&mut self, scene: &DagScene, gi: &VoxelGiGrid) {
        self.adaptive
            .upload_instanced_scene(scene, Some(gi))
            .expect("upload");
        self.gpu.upload_instanced_scene(scene, Some(gi));
    }
}

fn adaptive_frame(
    r: &mut AdaptiveVisRenderer,
    scene: &DagScene,
    view: &CameraView,
    mode: AMode,
) -> Frame {
    let (f, s) = r
        .render_instanced_two_pass(scene, view, &CFG, mode, W, H)
        .expect("adaptive render");
    frame!(f.pixels, s)
}

fn gpu_frame(
    r: &mut GpuVisBufferRenderer,
    scene: &DagScene,
    view: &CameraView,
    mode: GMode,
) -> Frame {
    let (px, s) = r
        .render_instanced_two_pass(scene, view, &CFG, mode, W, H)
        .expect("gpu render");
    frame!(px, s)
}

fn differing(a: &[u8], b: &[u8]) -> (usize, u8) {
    assert_eq!(a.len(), b.len());
    let deltas = a
        .iter()
        .zip(b)
        .map(|(x, y)| x.abs_diff(*y))
        .collect::<Vec<_>>();
    let pixels = deltas.as_chunks::<4>().0;
    (
        pixels.iter().filter(|d| **d != [0; 4]).count(),
        deltas.iter().copied().max().unwrap_or(0),
    )
}

fn assert_same(what: &str, scene: &DagScene, view: &CameraView, adaptive: &Frame, gpu: &Frame) {
    assert_eq!(adaptive.1, gpu.1, "{what}: cut counters");
    let pairs = adaptive
        .0
        .as_chunks::<4>()
        .0
        .iter()
        .zip(gpu.0.as_chunks::<4>().0);
    for (i, (a, g)) in pairs.enumerate().filter(|(_, (a, g))| a != g) {
        let (x, y) = (i as u32 % W, i as u32 / W);
        assert!(
            bricks_tie(scene, view, x, y),
            "{what}: pixel ({x}, {y}) is {a:?}, but {g:?} in gpu"
        );
    }
}

/// Whether the two nearest bricks at a pixel are too close for the shaders to order them.
fn bricks_tie(scene: &DagScene, view: &CameraView, px: u32, py: u32) -> bool {
    // A depth goes through about 40 f32 roundings from the eye position to the final dot
    // product, each off by at most half an epsilon of the eye distance. Two are compared.
    let eye = view.eye.map(f64::from);
    let eye_distance = eye.iter().map(|v| v * v).sum::<f64>().sqrt();
    let rounding = 2.0 * 40.0 * 0.5 * f64::from(f32::EPSILON) * eye_distance;

    let cross = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let forward = view.forward.map(f64::from);
    let right = cross(forward, [0.0, 1.0, 0.0]);
    let len = right.iter().map(|v| v * v).sum::<f64>().sqrt();
    let right = right.map(|v| v / len);
    let up = cross(right, forward);
    let tan = (f64::from(view.fov_y_rad) * 0.5).tan();
    let (w, h) = (f64::from(W), f64::from(H));
    let x = (2.0 * (f64::from(px) + 0.5) / w - 1.0) * tan * w / h;
    let y = (1.0 - 2.0 * (f64::from(py) + 0.5) / h) * tan;
    // One unit along this ray is one unit of view depth.
    let ray: [f64; 3] = std::array::from_fn(|k| forward[k] + right[k] * x + up[k] * y);

    let mut depths = Vec::new();
    for (inst, brick) in scene.select_cut(view, &CFG).voxel_items {
        let inst = &scene.instances[inst];
        let brick = &scene.meshes[inst.mesh_id].dag.voxels[brick];
        let m = inst.inv_model_matrix.map(|c| c.map(f64::from));
        let to_local = |v: [f64; 3], w: f64| -> [f64; 3] {
            std::array::from_fn(|k| m[0][k] * v[0] + m[1][k] * v[1] + m[2][k] * v[2] + m[3][k] * w)
        };
        let (origin, dir) = (to_local(eye, 1.0), to_local(ray, 0.0));
        let cell = f64::from(brick.half_extent) * 0.5;
        let entry = (0..64)
            .filter(|bit| (brick.occupancy >> bit) & 1 == 1)
            .filter_map(|bit| {
                let (mut near, mut far) = (0.0_f64, f64::INFINITY);
                for (k, c) in [bit % 4, bit / 4 % 4, bit / 16].into_iter().enumerate() {
                    let lo = f64::from(brick.center[k]) + cell * (f64::from(c) - 2.0);
                    let a = (lo - origin[k]) / dir[k];
                    let b = (lo + cell - origin[k]) / dir[k];
                    near = near.max(a.min(b));
                    far = far.min(a.max(b));
                }
                // A ray that misses a cell by less than the rounding error may hit it.
                (near <= far + rounding).then_some((near, near > far))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        depths.extend(entry);
    }
    depths.sort_by(|a, b| a.0.total_cmp(&b.0));
    match depths[..] {
        [(_, true), ..] => true,
        [(first, _), (second, _), ..] => second - first <= rounding,
        _ => false,
    }
}

fn look(eye: [f32; 3], at: [f32; 3]) -> CameraView {
    let d: [f32; 3] = std::array::from_fn(|k| at[k] - eye[k]);
    let len = d.iter().map(|v| v * v).sum::<f32>().sqrt();
    CameraView {
        eye,
        forward: d.map(|v| v / len),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: W,
        viewport_h: H,
        enable_frustum: true,
        enable_backface: true,
    }
}

fn gi_grid() -> VoxelGiGrid {
    let mut gi = VoxelGiGrid::new(24, 12, 24, [-90.0, -5.0, -90.0], 7.5);
    gi.propagate_sun_sky_bounce(SUN, [3.5, 3.2, 2.7], [0.45, 0.65, 0.95], 2);
    gi
}

fn props() -> DagScene {
    let bracket =
        SourceMesh::parametric_solid(ParametricSolidKind::FilletedBracket, [4.0; 3], 0.4, 4)
            .expect("bracket");
    let pine = SourceMesh::biome_prop(BiomePropKind::AlpinePine, 42);
    let mut s = DagScene::new();
    let ball = s.add_mesh("ball", ClusterDag::build(&SourceMesh::icosphere(4, 5.0)));
    let bracket = s.add_mesh("bracket", ClusterDag::build(&bracket));
    let pine = s.add_mesh("pine", ClusterDag::build(&pine));
    for (id, mesh, at, yaw, scale, tint) in [
        (1, ball, [-9.0, 0.0, 0.0], 0.4, 0.85, [1.0, 0.3, 0.3]),
        (2, bracket, [7.0, 1.0, 2.0], 0.65, 1.35, [0.3, 0.4, 1.0]),
        (3, pine, [0.0, -3.0, 6.0], 1.7, 1.4, [0.9, 1.0, 0.9]),
        (4, ball, [2.0, 0.0, -14.0], -0.8, 1.5, [0.4, 0.9, 0.5]),
    ] {
        s.add_instance_trs(id, mesh, at, yaw, scale, tint)
            .expect("instance");
    }
    s
}

#[test]
fn single_mesh_matches_in_every_mode() {
    let dag = ClusterDag::build_multi(&[
        &SourceMesh::terrain_grid(64, 64, 160.0, 22.0),
        &SourceMesh::canopy_forest(48, 7),
    ]);
    let mut scene = DagScene::new();
    scene.add_mesh("terrain", dag.clone());
    scene
        .add_instance_trs(1, 0, [0.0; 3], 0.0, 1.0, [1.0; 3])
        .expect("instance");
    let gi = gi_grid();
    let mut p = Pair::new();
    p.adaptive.upload_scene(&dag, Some(&gi)).expect("upload");
    p.gpu.upload_scene(&dag, Some(&gi));

    for (name, view) in [
        ("near", look([0.0, 48.0, 115.0], [0.0, 12.0, 0.0])),
        ("inside", look([3.0, 9.0, 5.0], [30.0, 6.0, -40.0])),
        ("far", look([0.0, 320.0, 620.0], [0.0; 3])),
    ] {
        let cut = dag.select_cut(&view, &CFG);
        assert!(cut.active_tris > 0 && !cut.voxel_bricks.is_empty());
        for (am, gm) in MODES {
            let a = p.adaptive.render(&view, &cut, am, W, H).expect("render");
            let g = p.gpu.render(&view, &cut, gm, W, H).expect("render");
            let (count, max) = differing(&a.pixels, &g);
            assert_eq!(count, 0, "{name} {gm:?}, CPU cut: differ by up to {max}");
        }
        for (am, gm) in MODES {
            let (f, s) = p
                .adaptive
                .render_gpu_driven_two_pass(&view, &CFG, am, W, H)
                .expect("render");
            let (px, t) = p
                .gpu
                .render_gpu_driven_two_pass(&view, &CFG, gm, W, H)
                .expect("render");
            let what = format!("{name} {gm:?}, GPU cut");
            assert_same(&what, &scene, &view, &frame!(f.pixels, s), &frame!(px, t));
        }
    }
}

#[test]
fn instanced_scene_matches_in_every_mode() {
    let scene = props();
    let mut p = Pair::new();
    p.upload(&scene, &gi_grid());
    let mut bricks = 0;
    for (name, view) in [
        ("near", look([0.0, 9.0, 32.0], [0.0; 3])),
        ("close", look([-3.0, 1.0, 9.0], [-9.0, 0.0, 0.0])),
        ("far", look([0.0, 60.0, 190.0], [0.0; 3])),
    ] {
        for (am, gm) in MODES {
            let a = adaptive_frame(&mut p.adaptive, &scene, &view, am);
            let g = gpu_frame(&mut p.gpu, &scene, &view, gm);
            assert_same(&format!("{name} {gm:?}"), &scene, &view, &a, &g);
            bricks += g.1[2];
        }
    }
    assert!(bricks > 0, "no view drew voxel bricks");
}

/// The gray of a triangle in this mode comes from its color and normal. Many tints put many
/// pixels close to the boundary between two 8-bit values, where any difference in rounding shows.
#[test]
fn tints_round_to_the_same_gray() {
    let view = look([0.0, 9.0, 32.0], [0.0; 3]);
    let gi = gi_grid();
    let mut scene = props();
    let mut p = Pair::new();
    for step in 0..16 {
        let tint = 0.4 + step as f32 * 0.037;
        for inst in &mut scene.instances {
            inst.color_tint = [tint; 3];
        }
        p.upload(&scene, &gi);
        let a = adaptive_frame(&mut p.adaptive, &scene, &view, AMode::VoxelBricks);
        let g = gpu_frame(&mut p.gpu, &scene, &view, GMode::VoxelBricks);
        assert_same(&format!("tint {tint}"), &scene, &view, &a, &g);
    }
}

#[test]
fn default_sun_is_the_only_default_that_differs() {
    let scene = props();
    let view = look([0.0, 9.0, 32.0], [0.0; 3]);
    let mut p = Pair::new();
    p.gpu = GpuVisBufferRenderer::new().expect("gpu renderer");
    p.upload(&scene, &gi_grid());

    let a = adaptive_frame(&mut p.adaptive, &scene, &view, AMode::Shaded);
    let g = gpu_frame(&mut p.gpu, &scene, &view, GMode::Shaded);
    assert_ne!(differing(&a.0, &g.0).0, 0, "the default suns now agree");
    // This mode does not use the sun.
    let a = adaptive_frame(&mut p.adaptive, &scene, &view, AMode::GiRadiance);
    let g = gpu_frame(&mut p.gpu, &scene, &view, GMode::GiRadiance);
    assert_same("GiRadiance", &scene, &view, &a, &g);

    p.gpu.set_sun_direction(SUN);
    let a = adaptive_frame(&mut p.adaptive, &scene, &view, AMode::Shaded);
    let g = gpu_frame(&mut p.gpu, &scene, &view, GMode::Shaded);
    assert_same("Shaded with the same sun", &scene, &view, &a, &g);
}

/// Each edit is compared with a new `AdaptiveVisRenderer` that has only seen the edited scene.
#[test]
fn gpu_draws_edits_made_after_the_upload() {
    let gi = gi_grid();
    let view = look([0.0, 9.0, 32.0], [0.0; 3]);
    let mut scene = props();
    let mut gpu = Pair::new().gpu;
    gpu.upload_instanced_scene(&scene, Some(&gi));
    let mut before = gpu_frame(&mut gpu, &scene, &view, GMode::Shaded);

    let mut check = |what: &str, scene: &DagScene| {
        let after = gpu_frame(&mut gpu, scene, &view, GMode::Shaded);
        let mut fresh = AdaptiveVisRenderer::new().expect("adaptive renderer");
        fresh
            .upload_instanced_scene(scene, Some(&gi))
            .expect("upload");
        let expected = adaptive_frame(&mut fresh, scene, &view, AMode::Shaded);
        assert_same(what, scene, &view, &expected, &after);
        assert_ne!(before.0, after.0, "{what}: the edit is not visible");
        before = after;
    };

    let moved = scene.instances[0].mesh_id;
    scene.instances.remove(0);
    scene
        .add_instance_trs(1, moved, [-4.0, 5.0, 3.0], 1.0, 0.5, [0.2, 0.9, 0.9])
        .expect("instance");
    check("moved, scaled and tinted", &scene);

    scene.instances.pop();
    check("removed", &scene);

    for i in 0..9 {
        let at = [i as f32 * 3.0 - 12.0, 7.0, -3.0];
        scene
            .add_instance_trs(20 + i, moved, at, 0.0, 0.3, [1.0, 1.0, 0.2])
            .expect("instance");
    }
    check("added past the buffer size", &scene);

    scene.meshes[moved].dag = ClusterDag::build(&SourceMesh::icosphere(4, 3.0));
    check("mesh replaced by a smaller one", &scene);

    scene.instances.clear();
    check("emptied", &scene);
}

#[test]
fn gpu_leaves_out_instances_of_unknown_meshes() {
    let gi = gi_grid();
    let view = look([0.0, 9.0, 32.0], [0.0; 3]);
    let mut scene = props();
    scene.instances[1].mesh_id = 99;
    let mut p = Pair::new();
    let refused = p.adaptive.upload_instanced_scene(&scene, Some(&gi));
    assert!(refused.is_err());
    p.gpu.upload_instanced_scene(&scene, Some(&gi));
    let g = gpu_frame(&mut p.gpu, &scene, &view, GMode::Shaded);

    scene.instances.remove(1);
    p.adaptive
        .upload_instanced_scene(&scene, Some(&gi))
        .expect("upload");
    let a = adaptive_frame(&mut p.adaptive, &scene, &view, AMode::Shaded);
    assert_same("unknown mesh", &scene, &view, &a, &g);
}

/// With one normal for the whole mesh there is nothing to blend, and the difference is gone.
#[test]
fn stretched_instances_differ_only_through_normal_blending() {
    let view = look([0.0, 4.0, 22.0], [0.0; 3]);
    let ball = SourceMesh::icosphere(3, 5.0);
    let mut one_normal = ball.clone();
    one_normal.normals.fill([0.6, 0.8, 0.0]);

    let [blended, constant] = [ball, one_normal].map(|mesh| {
        let mut scene = DagScene::new();
        let id = scene.add_mesh("ball", ClusterDag::build(&mesh));
        scene
            .add_instance_trs(1, id, [0.0; 3], 0.0, 1.0, [1.0; 3])
            .expect("instance");
        let inst = &mut scene.instances[0];
        inst.model_matrix[0][0] = 2.0;
        inst.inv_model_matrix[0][0] = 0.5;
        inst.uniform_scale = 2.0;
        inst.world_bounds_radius *= 2.0;
        let mut p = Pair::new();
        p.upload(&scene, &gi_grid());
        let a = adaptive_frame(&mut p.adaptive, &scene, &view, AMode::Shaded);
        let g = gpu_frame(&mut p.gpu, &scene, &view, GMode::Shaded);
        assert_eq!((a.1, a.1[2]), (g.1, 0), "cut counters, no bricks");
        differing(&a.0, &g.0).0
    });
    assert_ne!(blended, 0, "normals are now blended the same way");
    assert_eq!(constant, 0, "pixels differ with a constant normal");
}
