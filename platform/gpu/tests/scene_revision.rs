//! A single device-owning test in this binary makes weak-cache eviction
//! observable. It exercises the production renderer and offscreen blitter,
//! including real padded-row readback. No window or swapchain is involved.

use adaptive_geom::{CameraView, ClusterDag, CutConfig, DagScene, MutableClusterGrid, SourceMesh};
use gpu::{
    GpuContext, GpuError, OffscreenPresenter, gpu_contexts_created, shared_context,
    visbuffer::{GpuVisBufferRenderer, VisDebugMode},
};
use std::sync::Arc;

const SIZE: (u32, u32) = (193, 129);
const RESIZES: [(u32, u32); 3] = [(347, 181), (113, 73), SIZE];

fn view((width, height): (u32, u32)) -> CameraView {
    CameraView {
        eye: [0.0, 0.0, 8.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: std::f32::consts::FRAC_PI_2,
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: false,
    }
}

fn panels(centres: &[f32]) -> SourceMesh {
    let mut mesh = SourceMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        colors: Vec::new(),
        indices: Vec::new(),
        is_foliage: false,
    };
    for &x in centres {
        let first = mesh.positions.len() as u32;
        mesh.positions.extend([
            [x - 1.0, -1.0, 0.0],
            [x + 1.0, -1.0, 0.0],
            [x + 1.0, 1.0, 0.0],
            [x - 1.0, 1.0, 0.0],
        ]);
        mesh.normals.extend([[0.0, 0.0, 1.0]; 4]);
        let color = if x < 0.0 {
            [1.0, 0.0, 0.0]
        } else if x > 0.0 {
            [0.0, 1.0, 0.0]
        } else {
            [1.0; 3]
        };
        mesh.colors.extend([color; 4]);
        mesh.indices
            .extend([[first, first + 1, first + 2], [first, first + 2, first + 3]]);
    }
    mesh
}

fn equal(label: &str, actual: &[u8], expected: &[u8]) {
    assert_eq!(actual.len(), expected.len(), "{label} size");
    let mut maximum = 0.0_f64;
    let mut first = None;
    for (index, (&a, &b)) in actual.iter().zip(expected).enumerate() {
        if a != b {
            first.get_or_insert(index);
            if index % 4 != 3 {
                let linear = |v: u8| (f64::from(v) / 255.0).powf(2.2);
                maximum = maximum.max((linear(a) - linear(b)).abs());
            }
        }
    }
    println!("{label} display_linear_max={maximum:.9}");
    if let Some(index) = first {
        panic!(
            "{label} byte {index} got {} expected {}",
            actual[index], expected[index]
        );
    }
}

struct Presentation {
    renderer: GpuVisBufferRenderer,
    presenter: OffscreenPresenter,
}

impl Presentation {
    fn new(context: &Arc<GpuContext>) -> Self {
        let renderer = GpuVisBufferRenderer::with_context(context.clone()).unwrap();
        let presenter = OffscreenPresenter::new(context.clone(), SIZE.0, SIZE.1).unwrap();
        assert!(Arc::ptr_eq(renderer.context(), presenter.context()));
        Self {
            renderer,
            presenter,
        }
    }

    fn present(&mut self, pixels: &[u8], (w, h): (u32, u32)) {
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        self.presenter.present_rgba8(pixels, w, h).unwrap();
        equal(
            "presented bytes",
            &self.presenter.read_back_rgba8().unwrap(),
            pixels,
        );
    }

    fn render(&mut self, dag: &ClusterDag, size: (u32, u32)) -> Vec<u8> {
        let (w, h) = size;
        let view = view(size);
        // Select the edited leaves, never their simplified parent.
        let cfg = CutConfig {
            target_err_px: 0.0,
            ..CutConfig::default()
        };
        let cut = dag.select_cut(&view, &cfg);
        assert_eq!(cut.active_tris, 4);
        assert!(cut.voxel_bricks.is_empty());
        let (gpu, stats) = self
            .renderer
            .render_gpu_driven_two_pass(&view, &cfg, VisDebugMode::Shaded, w, h)
            .unwrap();
        assert_eq!(self.renderer.last_dag_cut_stats(), Some(stats));
        assert_eq!(stats.hw_clusters as usize, cut.hw_clusters.len());
        assert_eq!(stats.sw_clusters as usize, cut.sw_clusters.len());
        assert_eq!(stats.voxel_bricks, 0);
        let cpu_cut = self
            .renderer
            .render(&view, &cut, VisDebugMode::Shaded, w, h)
            .unwrap();
        equal("GPU cut against CPU cut", &gpu, &cpu_cut);
        self.present(&gpu, size);
        println!("scene {w}x{h} cut={stats:?}");
        gpu
    }
}

fn scene_pixels(bytes: &[u8]) -> &[[u8; 4]] {
    let (pixels, tail) = bytes.as_chunks::<4>();
    assert!(tail.is_empty());
    assert_eq!(pixels.len(), (SIZE.0 * SIZE.1) as usize);
    pixels
}

fn changed_channels(before: &[u8], after: &[u8], moving: bool) {
    assert_eq!(before.len(), after.len());
    let (mut changed, mut retained, mut entered, mut exited) = (0, 0, 0, 0);
    for (a, b) in scene_pixels(before).iter().zip(scene_pixels(after)) {
        let red = |px: &[u8]| px[0] > 0 && px[1] == 0 && px[2] == 0;
        match (red(a), red(b)) {
            (true, true) => {
                if moving {
                    assert_eq!(a, b);
                } else {
                    assert!(b[0] > a[0]);
                }
                changed += usize::from(a != b);
            }
            (true, false) => exited += 1,
            (false, true) => entered += 1,
            (false, false) => {
                assert_eq!(a, b, "the untouched panel or background changed");
                retained += usize::from(a[0] == 0 && a[1] > 0 && a[2] == 0);
            }
        }
    }
    assert!(retained > 0);
    if moving {
        assert!(entered > 0 && exited > 0);
    } else {
        assert_eq!((entered, exited), (0, 0));
        assert!(changed > 0);
    }
}

fn apply_edits(frame: &mut Presentation, grid: &mut MutableClusterGrid) -> Vec<u8> {
    frame.renderer.upload_scene(&grid.dag, None);
    let mut before = frame.render(&grid.dag, SIZE);
    let dirty = grid.clusters_in_chunk(0, 0).to_vec();
    assert_eq!(dirty.len(), 1);
    assert_eq!(grid.clusters_in_chunk(1, 0).len(), 1);
    for moving in [false, true] {
        let mut positions = grid.mesh.positions.clone();
        let mut normals = grid.mesh.normals.clone();
        for (p, n) in positions.iter_mut().zip(&mut normals) {
            if p[0] < 0.0 {
                if moving {
                    p[1] += 1.5;
                } else {
                    *n = [0.0, 0.8, 0.6];
                }
            }
        }
        let stats = grid.refit_dirty_chunks(&[[0, 0]], &positions, &normals);
        assert_eq!((stats.clusters_updated, stats.verts_updated), (1, 4));
        let uploads = frame.renderer.partial_upload_count();
        frame.renderer.update_dirty_clusters(&grid.dag, &dirty);
        assert_eq!(frame.renderer.partial_upload_count(), uploads + 1);
        assert!(frame.renderer.last_partial_upload_bytes() > 0);
        let after = frame.render(&grid.dag, SIZE);
        changed_channels(&before, &after, moving);
        let mut full =
            GpuVisBufferRenderer::with_context(frame.renderer.context().clone()).unwrap();
        full.upload_scene(&grid.dag, None);
        let cfg = CutConfig {
            target_err_px: 0.0,
            ..CutConfig::default()
        };
        let (fresh, _) = full
            .render_gpu_driven_two_pass(&view(SIZE), &cfg, VisDebugMode::Shaded, SIZE.0, SIZE.1)
            .unwrap();
        equal("dirty upload against fresh full upload", &after, &fresh);
        before = after;
    }
    before
}

fn texture_and_resize(frame: &mut Presentation, dag: &ClusterDag, edited: &[u8]) {
    // The live albedo belongs to the production renderer only. Explicitly
    // clear it, as callers must do before switching back to a plain scene.
    frame
        .renderer
        .set_albedo_texture_rgba8(2, 2, &[0, 0, 255, 255].repeat(4), 1.0, 1.0)
        .unwrap();
    let blue = frame.render(dag, SIZE);
    assert!(blue != edited);
    for (raw, lit) in scene_pixels(edited).iter().zip(scene_pixels(&blue)) {
        if raw[2] == 0 {
            assert!(lit[0] == 0 && lit[1] == 0 && lit[2] > 0);
        } else {
            assert_eq!(lit, raw);
        }
    }
    assert!(matches!(
        frame
            .renderer
            .set_albedo_texture_rgba8(3, 2, &[0; 4], 1.0, 1.0),
        Err(GpuError::InvalidInput(_))
    ));
    equal(
        "failed texture replacement",
        &frame.render(dag, SIZE),
        &blue,
    );
    frame.renderer.clear_albedo_texture();
    equal("cleared overlay", &frame.render(dag, SIZE), edited);
    for size in RESIZES {
        let actual = frame.render(dag, size);
        assert!(matches!(
            frame
                .presenter
                .present_rgba8(&actual[..actual.len() - 1], size.0, size.1),
            Err(GpuError::InvalidInput(_))
        ));
        equal(
            "failed presentation kept the last frame",
            &frame.presenter.read_back_rgba8().unwrap(),
            &actual,
        );
        if size == SIZE {
            equal("resized back", &actual, edited);
        }
    }
}

fn resize_discards_previous_depth(frame: &mut Presentation) {
    let mut scene = DagScene::new();
    let mesh = scene.add_mesh("occluder", ClusterDag::build(&panels(&[0.0])));
    scene
        .add_instance_trs(1, mesh, [0.0, 0.0, 2.0], 0.0, 3.5, [1.0, 0.0, 0.0])
        .unwrap();
    scene
        .add_instance_trs(2, mesh, [0.0, 0.0, -16.0], 0.0, 2.0, [0.0, 1.0, 0.0])
        .unwrap();
    frame.renderer.upload_instanced_scene(&scene, None);
    let mut original = None;
    for size in [SIZE, RESIZES[0], SIZE] {
        let (w, h) = size;
        let mut draw = || {
            frame
                .renderer
                .render_instanced_two_pass(
                    &scene,
                    &view(size),
                    &CutConfig::default(),
                    VisDebugMode::Shaded,
                    w,
                    h,
                )
                .unwrap()
        };
        let (cold, first) = draw();
        assert_eq!(first.hiz_culled, 0, "a resized frame reused stale depth");
        let (warm, second) = draw();
        assert!(
            second.hiz_culled > 0,
            "the test must exercise a warm pyramid"
        );
        equal("Hi-Z occlusion", &cold, &warm);
        frame.present(&warm, size);
        if size == SIZE {
            equal(
                "same edit after depth eviction",
                &warm,
                original.get_or_insert(cold),
            );
        }
    }
}

fn validated<T>(context: &GpuContext, draw: impl FnOnce() -> T) -> T {
    println!(
        "scene_revision adapter={:?} backend={}",
        context.adapter.get_info(),
        context.backend_label()
    );
    context
        .device
        .push_error_scope(wgpu::ErrorFilter::Validation);
    let result = draw();
    context.device.poll(wgpu::Maintain::Wait);
    let error = pollster::block_on(context.device.pop_error_scope());
    assert!(error.is_none(), "scene validation failed: {error:?}");
    result
}

#[test]
fn edits_present_exactly_after_dirty_upload_resize_and_shared_device_reacquisition() {
    let mut grid = MutableClusterGrid::with_chunks(panels(&[-2.5, 2.5]), 2, 1);
    let created = gpu_contexts_created();
    let (retired, edited) = {
        let context = shared_context().expect("headless wgpu adapter");
        let weak = Arc::downgrade(&context);
        let pixels = validated(&context, || {
            let mut frame = Presentation::new(&context);
            let edited = apply_edits(&mut frame, &mut grid);
            texture_and_resize(&mut frame, &grid.dag, &edited);
            resize_discards_previous_depth(&mut frame);
            assert!(Arc::ptr_eq(&context, &shared_context().unwrap()));
            edited
        });
        assert_eq!(gpu_contexts_created() - created, 1);
        (weak, pixels)
    };
    assert!(
        retired.upgrade().is_none(),
        "last owner did not release the device"
    );
    let replacement = shared_context().unwrap();
    assert_eq!(gpu_contexts_created() - created, 2);
    validated(&replacement, || {
        let mut next = Presentation::new(&replacement);
        next.renderer.upload_scene(&grid.dag, None);
        for size in RESIZES {
            let actual = next.render(&grid.dag, size);
            if size == SIZE {
                equal("reacquired device", &actual, &edited);
            }
        }
    });
}
