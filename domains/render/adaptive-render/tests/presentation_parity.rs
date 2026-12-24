//! W19-A compares two VisBuffer implementations. Here the image of each
//! independently editable panel also has an analytic CPU reference. One-hot
//! albedos identify objects in the pixels. Neither renderer exposes an ID buffer.
//! The common TRS path uses the adaptive renderer's sun and no GI grid.
//! Exact coplanar ties have more than one legal winner in the ID write pass.

use adaptive_geom::{
    CameraView, ClusterDag, CutConfig, DagScene, SourceMesh, decode_oct_normal, encode_oct_normal,
};
use adaptive_render::{AdaptiveVisRenderer, VisDebugMode as AdaptiveMode};
use gpu::{
    GpuContext, OffscreenPresenter, shared_context,
    visbuffer::{GpuDagCutStats, GpuVisBufferRenderer, VisDebugMode},
};
use std::sync::Arc;

const WIDTH: u32 = 193;
const HEIGHT: u32 = 129;
const SUN: [f32; 3] = [0.55, 0.78, 0.30];
const A: u64 = 0x0000_0001_0000_002a;
const B: u64 = 0x0000_0002_0000_002a;
const C: u64 = 0x0000_0003_0000_002a;

#[derive(Clone, Copy)]
struct Panel {
    id: u64,
    channel: usize,
    x: f32,
    depth: f32,
    yaw: f32,
    scale: f32,
}

fn panel(id: u64, channel: usize, x: f32, depth: f32, scale: f32) -> Panel {
    Panel {
        id,
        channel,
        x,
        depth,
        yaw: 0.0,
        scale,
    }
}

fn scene(panels: &[Panel], side: f32) -> DagScene {
    let mesh = SourceMesh {
        positions: vec![
            [-side, -side, 0.0],
            [side, -side, 0.0],
            [side, side, 0.0],
            [-side, side, 0.0],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        colors: vec![[1.0; 3]; 4],
        indices: vec![[0, 1, 2], [0, 2, 3]],
        is_foliage: false,
    };
    let mut scene = DagScene::new();
    let mesh = scene.add_mesh("shared panel", ClusterDag::build(&mesh));
    for panel in panels {
        let mut tint = [0.0; 3];
        tint[panel.channel] = 1.0;
        scene
            .add_instance_trs(
                panel.id,
                mesh,
                [panel.x, 0.0, -panel.depth],
                panel.yaw,
                panel.scale,
                tint,
            )
            .unwrap();
    }
    assert_eq!(scene.unique_source_tri_count(), 2);
    assert_eq!(scene.total_instanced_tri_count(), 2 * panels.len());
    scene
}

fn view(eye_x: f32) -> CameraView {
    CameraView {
        eye: [eye_x, 0.0, 0.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: std::f32::consts::FRAC_PI_2,
        viewport_w: WIDTH,
        viewport_h: HEIGHT,
        enable_frustum: true,
        enable_backface: true,
    }
}

/// Intersect the pixel-centre ray with each authored plane in f64, without
/// either renderer's matrices, triangle rasterization or visibility history.
/// One bit per channel records every winner at the *exact* minimum depth.
fn coverage(panels: &[Panel], side: f32, eye_x: f32) -> Vec<u8> {
    let mut nearest = vec![f64::INFINITY; (WIDTH * HEIGHT) as usize];
    let mut owners = vec![0; nearest.len()];
    for p in panels {
        let (sin, cos) = f64::from(p.yaw).sin_cos();
        let offset = f64::from(eye_x) - f64::from(p.x);
        let depth = f64::from(p.depth);
        let half = f64::from(side) * f64::from(p.scale);
        for x in 0..WIDTH {
            let dx = (f64::from(2 * x + 1) - f64::from(WIDTH)) / f64::from(HEIGHT);
            let t = (sin * offset + cos * depth) / (cos - sin * dx);
            let local_x = cos * (offset + t * dx) - sin * (depth - t);
            if t <= 0.0 || local_x.abs() > half {
                continue;
            }
            for y in 0..HEIGHT {
                let dy = (f64::from(HEIGHT) - f64::from(2 * y + 1)) / f64::from(HEIGHT);
                if (t * dy).abs() > half {
                    continue;
                }
                let i = (y * WIDTH + x) as usize;
                match t.total_cmp(&nearest[i]) {
                    std::cmp::Ordering::Less => {
                        nearest[i] = t;
                        owners[i] = 1 << p.channel;
                    }
                    std::cmp::Ordering::Equal => owners[i] |= 1 << p.channel,
                    std::cmp::Ordering::Greater => {}
                }
            }
        }
    }
    owners
}

/// The inverse-transpose normal of a uniform TRS after normalization is the
/// yaw rotation of the stored normal. Evaluate the shared lighting model in
/// linear RGB, then apply the shader's Reinhard curve and 1/2.2 transfer.
fn shade(p: Panel) -> [u8; 4] {
    let (sin, cos) = f64::from(p.yaw).sin_cos();
    let [x, y, z] = decode_oct_normal(encode_oct_normal([0.0, 0.0, 1.0])).map(f64::from);
    let [sx, sy, sz] = SUN.map(f64::from);
    let direct = ((sx * (cos * x + sin * z) + sy * y + sz * (cos * z - sin * x))
        / sx.hypot(sy).hypot(sz))
    .max(0.0);
    let c = p.channel;
    let floor = [0.12, 0.14, 0.11][c];
    let sky = [0.35, 0.48, 0.72][c];
    let bounce = floor + (sky - floor) * (0.5 + 0.5 * y);
    let hdr = direct * [2.6, 2.4, 2.0][c] + 0.45 * bounce + [0.04, 0.05, 0.07][c];
    let mut rgba = [0, 0, 0, 255];
    rgba[c] = ((hdr / (1.0 + hdr)).powf(1.0 / 2.2) * 255.0).round() as u8;
    rgba
}

fn split() -> [Panel; 2] {
    [panel(A, 0, -2.5, 8.0, 1.5), panel(B, 1, 2.5, 8.0, 1.5)]
}

fn layers(depth: f32, green_depth: f32) -> [Panel; 3] {
    [
        panel(A, 0, 0.0, depth, depth * 0.25),
        panel(B, 1, 0.0, green_depth, green_depth * 0.25),
        panel(C, 2, 0.0, depth * 1.25, depth * 0.3125),
    ]
}

#[test]
fn cpu_reference_tracks_full_ids_cut_membership_and_exact_depth_winners() {
    let panels = split();
    let scene = scene(&panels, 1.0);
    let cut = scene.select_cut(&view(0.0), &CutConfig::default());
    assert_eq!(cut.active_tris, 4);
    let ids: Vec<_> = cut
        .hw_items
        .iter()
        .chain(&cut.sw_items)
        .map(|&(index, _)| scene.instances[index].id)
        .collect();
    assert_eq!(ids, [A, B]);
    let mask = coverage(&panels, 1.0, 0.0);
    let center = (HEIGHT / 2 * WIDTH + WIDTH / 2) as usize;
    assert_eq!(
        [mask[center - 20], mask[center], mask[center + 20]],
        [1, 0, 2]
    );
    for distance in [0.25, 65_536.0] {
        for (green, winner) in [(distance, 3), (distance * 1.25, 1), (distance * 0.75, 2)] {
            let stack = layers(distance, green);
            let mask = coverage(&stack, 1.0, 0.0);
            assert_eq!(mask[center], winner);
            assert!(mask.iter().all(|&pixel| pixel == 0 || pixel == winner));
            assert_eq!(mask, coverage(&[stack[2], stack[1], stack[0]], 1.0, 0.0));
        }
    }
}

fn rgba_pixels(bytes: &[u8]) -> &[[u8; 4]] {
    let (pixels, remainder) = bytes.as_chunks::<4>();
    assert!(remainder.is_empty());
    assert_eq!(pixels.len(), (WIDTH * HEIGHT) as usize);
    pixels
}

// Linearize the two displayed RGB outputs with the renderer's own transfer.
// Report differences even on tied pixels, without allowing any image tolerance.
fn linear_errors(label: &str, left: &[u8], right: &[u8]) {
    assert_eq!(left.len(), right.len());
    let mut changed = 0;
    let mut max = 0.0_f64;
    let mut squared = 0.0;
    for (a, b) in rgba_pixels(left).iter().zip(rgba_pixels(right)) {
        if a != b {
            changed += 1;
            for c in 0..3 {
                let linear = |v: u8| (f64::from(v) / 255.0).powf(2.2);
                let delta = linear(a[c]) - linear(b[c]);
                max = max.max(delta.abs());
                squared += delta * delta;
            }
        }
    }
    let rms = (squared / (3.0 * f64::from(WIDTH * HEIGHT))).sqrt();
    println!(
        "{label} changed_pixels={changed} display_linear_max={max:.9} display_linear_rms={rms:.9}"
    );
}

struct Pair {
    adaptive: AdaptiveVisRenderer,
    gpu: GpuVisBufferRenderer,
    presenter: OffscreenPresenter,
}

impl Pair {
    fn new(ctx: &Arc<GpuContext>) -> Self {
        let mut gpu = GpuVisBufferRenderer::with_context(ctx.clone()).unwrap();
        gpu.set_sun_direction(SUN);
        let adaptive = AdaptiveVisRenderer::with_context(ctx.clone()).unwrap();
        let presenter = OffscreenPresenter::new(ctx.clone(), WIDTH, HEIGHT).unwrap();
        assert!(Arc::ptr_eq(adaptive.context(), gpu.context()));
        assert!(Arc::ptr_eq(presenter.context(), gpu.context()));
        Self {
            adaptive,
            gpu,
            presenter,
        }
    }

    fn upload(&mut self, scene: &DagScene) {
        self.adaptive.upload_instanced_scene(scene, None).unwrap();
        self.gpu.upload_instanced_scene(scene, None);
        assert!(!self.adaptive.has_valid_hiz());
        assert_eq!(self.gpu.last_dag_cut_stats(), None);
    }

    fn draw(
        &mut self,
        label: &str,
        panels: &[Panel],
        side: f32,
        eye_x: f32,
    ) -> (Vec<u8>, GpuDagCutStats) {
        let scene = scene(panels, side);
        let view = view(eye_x);
        let cfg = CutConfig::default();
        let cut = scene.select_cut(&view, &cfg);
        assert!(cut.voxel_items.is_empty());
        assert_eq!(cut.active_tris, 2 * panels.len());
        let (adaptive, a) = self
            .adaptive
            .render_instanced_two_pass(&scene, &view, &cfg, AdaptiveMode::Shaded, WIDTH, HEIGHT)
            .unwrap();
        let (gpu, g) = self
            .gpu
            .render_instanced_two_pass(&scene, &view, &cfg, VisDebugMode::Shaded, WIDTH, HEIGHT)
            .unwrap();
        assert_eq!((adaptive.width, adaptive.height), (WIDTH, HEIGHT));
        assert_eq!(gpu.len(), (WIDTH * HEIGHT * 4) as usize);
        assert!(self.adaptive.has_valid_hiz());
        assert_eq!(self.gpu.last_dag_cut_stats(), Some(g));
        assert_eq!(
            [
                a.hw_clusters,
                a.sw_clusters,
                a.voxel_bricks,
                a.frustum_culled,
                a.backface_culled,
                a.subpixel_culled,
                a.hiz_culled,
                a.total_on_cut,
                a.disoccluded_clusters
            ],
            [
                g.hw_clusters,
                g.sw_clusters,
                g.voxel_bricks,
                g.frustum_culled,
                g.backface_culled,
                g.subpixel_culled,
                g.hiz_culled,
                g.total_on_cut,
                g.disoccluded_clusters
            ],
            "{label} cut counters"
        );
        assert_eq!(g.voxel_bricks, 0);
        linear_errors(label, &adaptive.pixels, &gpu);
        let owners = coverage(panels, side, eye_x);
        let shades: Vec<_> = panels
            .iter()
            .map(|p| (p.id, 1_u8 << p.channel, shade(*p)))
            .collect();
        for (i, ((left, right), mask)) in rgba_pixels(&adaptive.pixels)
            .iter()
            .zip(rgba_pixels(&gpu))
            .zip(owners.iter().copied())
            .enumerate()
        {
            if mask.count_ones() < 2 {
                assert_eq!(left, right, "{label} unique result at pixel {i}");
            }
            if mask == 0 {
                // The sky has three positive components, each panel exactly one.
                assert!(
                    left[..3].iter().all(|&v| v > 0),
                    "{label} unexpected coverage at {i}"
                );
                assert_eq!(left[3], 255);
            } else {
                for px in [left, right] {
                    assert!(
                        shades
                            .iter()
                            .any(|(_, bit, rgba)| mask & *bit != 0 && px == rgba),
                        "{label} pixel {i} was {px:?}, CPU winners {mask:b} from {shades:?}"
                    );
                }
            }
        }
        let visible: Vec<_> = shades
            .iter()
            .map(|(id, bit, _)| {
                (
                    *id,
                    owners.iter().filter(|&&winner| winner & *bit != 0).count(),
                )
            })
            .collect();
        println!("{label} cpu_visible_pixels_by_id={visible:?} cut={g:?}");
        for pixels in [&adaptive.pixels, &gpu] {
            self.presenter.present_rgba8(pixels, WIDTH, HEIGHT).unwrap();
            let readback = self.presenter.read_back_rgba8().unwrap();
            assert!(&readback == pixels, "{label} presented bytes changed");
        }
        (gpu, g)
    }
}

fn edit_shared_mesh(pair: &mut Pair) {
    let mut panels = split();
    pair.upload(&scene(&panels, 1.0));
    let (first, _) = pair.draw("placements", &panels, 1.0, 0.0);
    panels.swap(0, 1);
    let (permuted, _) = pair.draw("instance order", &panels, 1.0, 0.0);
    assert!(permuted == first);
    // Both 64-bit IDs have the same low 32 bits. Target the named instance
    // after reordering, and check every pixel belonging to its neighbour.
    panels.iter_mut().find(|p| p.id == A).unwrap().channel = 2;
    let (tinted, _) = pair.draw("recolour A", &panels, 1.0, 0.0);
    assert!(first != tinted);
    for (green, (before, after)) in coverage(&panels, 1.0, 0.0)
        .into_iter()
        .zip(rgba_pixels(&first).iter().zip(rgba_pixels(&tinted)))
    {
        if green == 2 {
            assert_eq!(before, after);
        }
    }
    let moved = panels.iter_mut().find(|p| p.id == A).unwrap();
    moved.yaw = 0.55;
    moved.x = -2.7;
    moved.scale = 1.75;
    panels.iter_mut().find(|p| p.id == B).unwrap().yaw = -0.55;
    let (rotated, _) = pair.draw("move and transform normals", &panels, 1.0, 0.0);
    assert!(rotated != tinted);

    // W19-A documented that the fork's automatic mesh signature only
    // includes names and counts. Measure that path, then explicitly upload
    // the new geometry there. The production renderer notices changed bounds.
    let panels = split();
    let (before, _) = pair.draw("before mesh edit", &panels, 1.0, 0.0);
    assert!(before == first);
    let changed = scene(&panels, 0.75);
    let (implicit, _) = pair
        .adaptive
        .render_instanced_two_pass(
            &changed,
            &view(0.0),
            &CutConfig::default(),
            AdaptiveMode::Shaded,
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    let (auto, _) = pair
        .gpu
        .render_instanced_two_pass(
            &changed,
            &view(0.0),
            &CutConfig::default(),
            VisDebugMode::Shaded,
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    linear_errors(
        "same-count mesh before explicit fork upload",
        &implicit.pixels,
        &auto,
    );
    assert!(auto != before);
    assert!(implicit.pixels == before || implicit.pixels == auto);
    pair.adaptive
        .upload_instanced_scene(&changed, None)
        .unwrap();
    let (after, _) = pair.draw(
        "same-count mesh after explicit fork upload",
        &panels,
        0.75,
        0.0,
    );
    assert!(after == auto);
}

fn camera_cut(pair: &mut Pair) {
    let panels = [panel(A, 0, 0.0, 6.0, 3.5), panel(B, 1, 0.0, 24.0, 1.5)];
    let scene = scene(&panels, 1.0);
    pair.upload(&scene);
    let (initial, cold) = pair.draw("cold occluder", &panels, 1.0, 0.0);
    assert_eq!(cold.hiz_culled, 0);
    let (stationary, warm) = pair.draw("warm occluder", &panels, 1.0, 0.0);
    assert!(stationary == initial);
    assert!(warm.hiz_culled > 0);
    assert_eq!(warm.disoccluded_clusters, 0);
    let (cut, stats) = pair.draw("camera cut", &panels, 1.0, 7.0);
    assert!(cut != initial);
    assert!(stats.hiz_culled > 0 && stats.disoccluded_clusters > 0);
    pair.upload(&scene);
    let (fresh, stats) = pair.draw("camera cut without history", &panels, 1.0, 7.0);
    assert_eq!((stats.hiz_culled, stats.disoccluded_clusters), (0, 0));
    assert!(fresh == cut);
}

#[test]
fn edited_presentations_match_the_cpu_and_each_other_except_exact_depth_ties() {
    let ctx = shared_context().expect("VisBuffer needs a headless wgpu adapter");
    println!(
        "presentation adapter={:?} backend={}",
        ctx.adapter.get_info(),
        ctx.backend_label()
    );
    ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut pair = Pair::new(&ctx);
    edit_shared_mesh(&mut pair);
    camera_cut(&mut pair);
    // A third, strictly deeper blue panel must never be selected. Check
    // both orders of a strict separation beside an exact red/green tie.
    for d in [0.25, 65_536.0] {
        for delta in [0.0, d / 1024.0, -d / 1024.0] {
            let stack = layers(d, d + delta);
            pair.upload(&scene(&stack, 1.0));
            let label = format!("depth={d} offset={delta}");
            pair.draw(&label, &stack, 1.0, 0.0);
        }
    }
    drop(pair);
    ctx.device.poll(wgpu::Maintain::Wait);
    let error = pollster::block_on(ctx.device.pop_error_scope());
    assert!(error.is_none(), "VisBuffer validation failed: {error:?}");
}
