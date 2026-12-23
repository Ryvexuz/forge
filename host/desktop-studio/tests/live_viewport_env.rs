//! Captured OpenEXR environment lighting and project material maps for the live path tracer.
mod scratch;

use adaptive_geom::{ClusterDag, SourceMesh};
use desktop_studio::dcc_lookdev::LookdevMaterial;
use desktop_studio::live_viewport::LiveViewportEngine;
use desktop_studio::live_viewport::captured_env::{
    CapturedEnvironment, MAX_ENV_HEIGHT, MAX_ENV_WIDTH, default_env_limits,
};
use desktop_studio::live_viewport::user_scene::{
    NormalMap, ScalarMap, USER_OBJECT_ID_BASE, UserMaterial, UserScene,
};
use desktop_studio::studio_shell::ImageDocument;
use editor_shell::viewport_state::{OrbitCameraState, ViewportAovMode, ViewportInspectorState};
use gpu::rt_types::{GpuHdriEnvMap, INVALID_ID};
use mediaio::exr::{
    ExrBounds, ExrChannel, ExrCompression, ExrImage, ExrLayer, ExrLayout, ExrSamples, encode_exr,
};
use mediaio::limits::DecodeLimits;
use raster::layer::BlendMode;

fn encode_rgb_f32_exr(
    width: u32,
    height: u32,
    compression: ExrCompression,
    layout: ExrLayout,
    mut pixel_fn: impl FnMut(u32, u32) -> [f32; 3],
) -> Vec<u8> {
    let n = (width * height) as usize;
    let mut r = Vec::with_capacity(n);
    let mut g = Vec::with_capacity(n);
    let mut b = Vec::with_capacity(n);
    for y in 0..height {
        for x in 0..width {
            let rgb = pixel_fn(x, y);
            r.push(rgb[0].to_bits());
            g.push(rgb[1].to_bits());
            b.push(rgb[2].to_bits());
        }
    }
    let img = ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width,
            height,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width,
            height,
            compression,
            layout,
            channels: vec![
                ExrChannel {
                    name: "R".into(),
                    samples: ExrSamples::F32Bits(r),
                },
                ExrChannel {
                    name: "G".into(),
                    samples: ExrSamples::F32Bits(g),
                },
                ExrChannel {
                    name: "B".into(),
                    samples: ExrSamples::F32Bits(b),
                },
            ],
        }],
    };
    encode_exr(&img).expect("encode valid EXR")
}

/// Converts finite f32 to IEEE-754 binary16 bits for test EXR generation.
fn f32_to_f16_bits(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let frac = bits & 0x007F_FFFF;
    if exp == 255 {
        return sign | 0x7C00 | u16::from(frac != 0);
    }
    let unbiased = exp - 127;
    if unbiased < -14 {
        return sign;
    }
    if unbiased > 15 {
        return sign | 0x7C00;
    }
    let h_exp = ((unbiased + 15) as u16) << 10;
    let h_frac = (frac >> 13) as u16;
    sign | h_exp | h_frac
}

/// Sphere mesh centered at the origin with uniform neutral gray vertex color.
fn gray_sphere_dag(radius: f32) -> ClusterDag {
    let mut mesh = SourceMesh::icosphere(3, radius);
    mesh.colors.fill([0.65, 0.65, 0.65]);
    ClusterDag::build(&mesh)
}

/// Flat front-facing (+Z) square quad spanning `[-1, 1] x [-1, 1]` at `z = 0`.
fn front_quad_dag() -> ClusterDag {
    let mesh = SourceMesh {
        positions: vec![
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        colors: vec![[0.7, 0.7, 0.7]; 4],
        indices: vec![[0, 1, 2], [0, 2, 3]],
        is_foliage: false,
    };
    ClusterDag::build(&mesh)
}

fn front_camera(distance: f32) -> OrbitCameraState {
    let mut cam = OrbitCameraState::default();
    cam.target = [0.0, 0.0, 0.0];
    cam.target_goal = cam.target;
    cam.yaw = 0.0;
    cam.yaw_goal = 0.0;
    cam.pitch = 0.0;
    cam.pitch_goal = 0.0;
    cam.distance = distance;
    cam.distance_goal = distance;
    cam.focus_distance = distance;
    cam
}

/// Renders the current scene into an `RGBA8` buffer with deterministic seed and sample count.
fn render_rgba8(
    engine: &mut LiveViewportEngine,
    cam: &OrbitCameraState,
    width: u32,
    height: u32,
    spp: u32,
) -> Vec<u8> {
    engine
        .render_benchmark_pass(cam, width, height, spp, true, 0, false)
        .expect("benchmark render")
        .display_rgba8
}

/// Mean absolute per-channel difference in `[0, 255]` over a centered crop (avoiding background).
fn center_crop_mad(a: &[u8], b: &[u8], width: u32, height: u32) -> f64 {
    assert_eq!(a.len(), b.len());
    let x0 = width / 4;
    let x1 = (width * 3) / 4;
    let y0 = height / 4;
    let y1 = (height * 3) / 4;
    let mut sum = 0.0_f64;
    let mut count = 0_u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = ((y * width + x) * 4) as usize;
            for c in 0..3 {
                sum += (f64::from(a[idx + c]) - f64::from(b[idx + c])).abs();
                count += 1;
            }
        }
    }
    sum / count.max(1) as f64
}

/// Mean `(R, G, B)` in `[0, 255]` over a sub-rectangle `[x0..x1, y0..y1)`.
fn region_mean_rgb(rgba: &[u8], width: u32, x0: u32, x1: u32, y0: u32, y1: u32) -> [f64; 3] {
    let mut sum = [0.0_f64; 3];
    let mut count = 0_u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = ((y * width + x) * 4) as usize;
            for c in 0..3 {
                sum[c] += f64::from(rgba[idx + c]);
            }
            count += 1;
        }
    }
    let denom = count.max(1) as f64;
    [sum[0] / denom, sum[1] / denom, sum[2] / denom]
}

/// Peak luminance in `[0, 255]` over the center crop.
fn center_crop_peak_luma(rgba: &[u8], width: u32, height: u32) -> f64 {
    let x0 = width / 4;
    let x1 = (width * 3) / 4;
    let y0 = height / 4;
    let y1 = (height * 3) / 4;
    let mut peak = 0.0_f64;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = ((y * width + x) * 4) as usize;
            let lum = 0.2126 * f64::from(rgba[idx])
                + 0.7152 * f64::from(rgba[idx + 1])
                + 0.0722 * f64::from(rgba[idx + 2]);
            peak = peak.max(lum);
        }
    }
    peak
}

/// Builds a directional spot EXR environment: bright white light centered at spherical
/// direction `spot_dir` against a dim dark ambient dome.
fn directional_spot_exr(spot_dir: [f32; 3], spot_radiance: [f32; 3], ambient: [f32; 3]) -> Vec<u8> {
    let len = (spot_dir[0] * spot_dir[0] + spot_dir[1] * spot_dir[1] + spot_dir[2] * spot_dir[2])
        .sqrt()
        .max(1e-6);
    let sd = [spot_dir[0] / len, spot_dir[1] / len, spot_dir[2] / len];
    let w = 64_u32;
    let h = 32_u32;
    encode_rgb_f32_exr(w, h, ExrCompression::Zip16, ExrLayout::Scanlines, |x, y| {
        let u = (x as f32 + 0.5) / w as f32;
        let v = (y as f32 + 0.5) / h as f32;
        let theta = v * std::f32::consts::PI;
        let phi = u * std::f32::consts::TAU;
        let d = [
            theta.sin() * phi.cos(),
            theta.cos(),
            theta.sin() * phi.sin(),
        ];
        let cos_a = (d[0] * sd[0] + d[1] * sd[1] + d[2] * sd[2]).max(0.0);
        let spot = cos_a.powf(48.0);
        [
            ambient[0] + spot_radiance[0] * spot,
            ambient[1] + spot_radiance[1] * spot,
            ambient[2] + spot_radiance[2] * spot,
        ]
    })
}

#[test]
fn default_lighting_and_material_stay_unchanged_without_overrides() {
    let mut engine = LiveViewportEngine::new(None).expect("live engine");
    assert!(!engine.has_captured_env());
    assert!(engine.captured_env().is_none());
    assert_eq!(engine.hdri, GpuHdriEnvMap::studio_softbox_dome(64, 32));
    assert!(engine.env.hdri_enabled);
    assert!((engine.env.hdri_intensity - 0.95).abs() < 1e-6);
    assert!((engine.env.hdri_rotation_rad - 0.35).abs() < 1e-6);

    let dag = gray_sphere_dag(1.0);
    let scene = UserScene::from_dag("Sphere", &dag, 10_000).unwrap();
    engine.show_user_scene(scene, false).unwrap();

    let cam = front_camera(3.0);
    let baseline = render_rgba8(&mut engine, &cam, 64, 64, 8);

    // Setting an explicitly default UserMaterial must keep the exact same render.
    let default_scene = UserScene::from_dag("Sphere", &dag, 10_000)
        .unwrap()
        .with_material(UserMaterial::default())
        .unwrap();
    engine.show_user_scene(default_scene, false).unwrap();
    let with_default_mat = render_rgba8(&mut engine, &cam, 64, 64, 8);
    assert_eq!(baseline, with_default_mat);

    // Loading a captured EXR and clearing it restores the exact default dome and output.
    let red_exr = encode_rgb_f32_exr(16, 8, ExrCompression::None, ExrLayout::Scanlines, |_, _| {
        [12.0, 0.2, 0.2]
    });
    engine
        .load_captured_env_from_bytes("red.exr", &red_exr)
        .unwrap();
    assert!(engine.has_captured_env());
    let with_red_env = render_rgba8(&mut engine, &cam, 64, 64, 8);
    assert_ne!(baseline, with_red_env);

    assert!(engine.clear_captured_env().unwrap());
    assert!(!engine.has_captured_env());
    assert_eq!(engine.hdri, GpuHdriEnvMap::studio_softbox_dome(64, 32));
    let restored_env = render_rgba8(&mut engine, &cam, 64, 64, 8);
    assert_eq!(baseline, restored_env);

    // Applying a material map and clearing it restores the exact default render.
    let rough_map = ScalarMap::new(4, 4, vec![0.08; 16]).unwrap();
    engine
        .set_user_material(None, UserMaterial::default().with_roughness_map(rough_map))
        .unwrap();
    let with_map = render_rgba8(&mut engine, &cam, 64, 64, 8);
    assert_ne!(baseline, with_map);

    assert!(engine.clear_user_material(None).unwrap());
    let restored_mat = render_rgba8(&mut engine, &cam, 64, 64, 8);
    assert_eq!(baseline, restored_mat);
}

#[test]
fn exr_environment_visibly_lights_user_scene_from_bytes_and_file() {
    let mut engine = LiveViewportEngine::new(None).expect("live engine");
    let dag = gray_sphere_dag(1.0);
    engine
        .show_user_scene(UserScene::from_dag("Sphere", &dag, 10_000).unwrap(), false)
        .unwrap();
    let cam = front_camera(3.0);
    let default_img = render_rgba8(&mut engine, &cam, 64, 64, 8);

    // Warm-red scanline ZIP16 EXR loaded from a file on disk.
    let warm_exr = encode_rgb_f32_exr(
        32,
        16,
        ExrCompression::Zip16,
        ExrLayout::Scanlines,
        |_, _| [10.0, 0.6, 0.2],
    );
    let dir = scratch::create_dir(std::env::temp_dir(), "live-viewport-env");
    let warm_path = dir.join("warm_studio.exr");
    std::fs::write(&warm_path, &warm_exr).unwrap();

    engine.load_captured_env_from_path(&warm_path).unwrap();
    let meta = engine.captured_env().expect("captured env metadata");
    assert_eq!(meta.label, "warm_studio.exr");
    assert_eq!(meta.source_path.as_deref(), Some(warm_path.as_path()));
    assert_eq!((meta.width, meta.height), (32, 16));
    assert!(meta.max_luminance > 1.0);
    let warm_img = render_rgba8(&mut engine, &cam, 64, 64, 8);
    std::fs::remove_dir_all(&dir).unwrap();

    // Cool-blue tiled PIZ EXR loaded from bytes.
    let cool_exr = encode_rgb_f32_exr(
        32,
        16,
        ExrCompression::Piz,
        ExrLayout::Tiles(16, 16),
        |_, _| [0.2, 0.6, 10.0],
    );
    engine
        .load_captured_env_from_bytes("cool_sky.exr", &cool_exr)
        .unwrap();
    let cool_img = render_rgba8(&mut engine, &cam, 64, 64, 8);

    let warm_rgb = region_mean_rgb(&warm_img, 64, 20, 44, 20, 44);
    let cool_rgb = region_mean_rgb(&cool_img, 64, 20, 44, 20, 44);
    assert!(
        warm_rgb[0] > warm_rgb[2] + 40.0,
        "warm EXR should dominate red channel: {warm_rgb:?}"
    );
    assert!(
        cool_rgb[2] > cool_rgb[0] + 40.0,
        "cool EXR should dominate blue channel: {cool_rgb:?}"
    );
    assert!(
        center_crop_mad(&default_img, &warm_img, 64, 64) > 20.0,
        "warm EXR must visibly differ from default dome"
    );
    assert!(
        center_crop_mad(&warm_img, &cool_img, 64, 64) > 40.0,
        "warm and cool EXRs must visibly differ"
    );

    // Grayscale f16 luminance (`Y` channel) EXR is also supported.
    let y_samples = vec![f32_to_f16_bits(4.0); 16 * 8];
    let y_exr = encode_exr(&ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width: 16,
            height: 8,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width: 16,
            height: 8,
            compression: ExrCompression::Zip1,
            layout: ExrLayout::Scanlines,
            channels: vec![ExrChannel {
                name: "Y".into(),
                samples: ExrSamples::F16Bits(y_samples),
            }],
        }],
    })
    .unwrap();
    let y_env = CapturedEnvironment::from_exr_bytes("gray_f16.exr", &y_exr).unwrap();
    assert!((y_env.mean_luminance - 4.0).abs() < 0.05);
}

#[test]
fn normal_map_visibly_affects_shading_and_normal_aov() {
    let mut engine = LiveViewportEngine::new(None).expect("live engine");
    // Bright directional light from the +X right side, dark on the -X side.
    let side_light =
        directional_spot_exr([0.92, 0.1, 0.35], [40.0, 40.0, 40.0], [0.02, 0.02, 0.02]);
    engine
        .load_captured_env_from_bytes("side_key.exr", &side_light)
        .unwrap();
    engine.env.hdri_rotation_rad = 0.0;

    let dag = front_quad_dag();
    let cam = front_camera(2.4);

    let flat_normal = NormalMap::from_xyz(4, 4, &[[0.0, 0.0, 1.0]; 16]).unwrap();
    let right_normal = NormalMap::from_xyz(4, 4, &[[0.85, 0.0, 0.52]; 16]).unwrap();
    let left_normal = NormalMap::from_xyz(4, 4, &[[-0.85, 0.0, 0.52]; 16]).unwrap();

    let scene = UserScene::from_dag("Quad", &dag, 100)
        .unwrap()
        .with_material(
            UserMaterial::default()
                .with_base_color([0.75, 0.75, 0.75])
                .with_roughness(0.75)
                .with_normal_map(flat_normal, 1.0),
        )
        .unwrap();
    engine.show_user_scene(scene, false).unwrap();
    assert_ne!(engine.rt_scene.materials[0].normal_tex, INVALID_ID);
    let flat_img = render_rgba8(&mut engine, &cam, 64, 64, 16);

    engine
        .set_user_material(
            Some(USER_OBJECT_ID_BASE),
            UserMaterial::default()
                .with_base_color([0.75, 0.75, 0.75])
                .with_roughness(0.75)
                .with_normal_map(right_normal, 1.0),
        )
        .unwrap();
    let right_img = render_rgba8(&mut engine, &cam, 64, 64, 16);

    // Check Normal AOV reflects the tilted tangent-space normal.
    let mut inspector = ViewportInspectorState {
        camera: cam.clone(),
        aov_mode: ViewportAovMode::Normal,
        ..Default::default()
    };
    inspector.lighting.hdri_rotation_rad = 0.0;
    inspector.reset_accumulation();
    let (aw, ah, right_aov) = engine.render_step(&mut inspector, 64, 64).unwrap();
    let right_aov_mean = region_mean_rgb(right_aov, aw, aw / 3, (aw * 2) / 3, ah / 3, (ah * 2) / 3);

    engine
        .set_user_material(
            Some(USER_OBJECT_ID_BASE),
            UserMaterial::default()
                .with_base_color([0.75, 0.75, 0.75])
                .with_roughness(0.75)
                .with_normal_map(left_normal, 1.0),
        )
        .unwrap();
    let left_img = render_rgba8(&mut engine, &cam, 64, 64, 16);
    inspector.reset_accumulation();
    let (aw, ah, left_aov) = engine.render_step(&mut inspector, 64, 64).unwrap();
    let left_aov_mean = region_mean_rgb(left_aov, aw, aw / 3, (aw * 2) / 3, ah / 3, (ah * 2) / 3);

    let flat_luma = region_mean_rgb(&flat_img, 64, 20, 44, 20, 44)[0];
    let right_luma = region_mean_rgb(&right_img, 64, 20, 44, 20, 44)[0];
    let left_luma = region_mean_rgb(&left_img, 64, 20, 44, 20, 44)[0];

    assert!(
        right_luma > left_luma + 20.0,
        "normal tilted toward key light must render brighter than tilted away: \
         right={right_luma:.1}, flat={flat_luma:.1}, left={left_luma:.1}"
    );
    assert!(
        center_crop_mad(&flat_img, &left_img, 64, 64) > 8.0
            || center_crop_mad(&flat_img, &right_img, 64, 64) > 8.0,
        "tilted normal map must visibly differ from flat normal"
    );
    assert!(
        (right_aov_mean[0] - left_aov_mean[0]).abs() > 60.0,
        "normal AOV X channel must shift with normal map: right={right_aov_mean:?}, left={left_aov_mean:?}"
    );
}

#[test]
fn roughness_map_visibly_affects_specular_response() {
    let mut engine = LiveViewportEngine::new(None).expect("live engine");
    let spot = directional_spot_exr([0.15, 0.2, 0.96], [60.0, 60.0, 60.0], [0.05, 0.05, 0.05]);
    engine
        .load_captured_env_from_bytes("front_spot.exr", &spot)
        .unwrap();
    engine.env.hdri_rotation_rad = 0.0;

    let dag = gray_sphere_dag(1.0);
    let cam = front_camera(2.9);

    let smooth_map = ScalarMap::new(8, 8, vec![0.06; 64]).unwrap();
    let rough_map = ScalarMap::new(8, 8, vec![0.95; 64]).unwrap();

    let scene = UserScene::from_dag("Sphere", &dag, 10_000)
        .unwrap()
        .with_material(
            UserMaterial::default()
                .with_base_color([0.85, 0.85, 0.85])
                .with_metallic(1.0)
                .with_roughness_map(smooth_map),
        )
        .unwrap();
    engine.show_user_scene(scene, false).unwrap();
    assert_ne!(engine.rt_scene.materials[0].roughness_tex, INVALID_ID);
    let smooth_img = render_rgba8(&mut engine, &cam, 64, 64, 16);

    engine
        .set_user_material(
            None,
            UserMaterial::default()
                .with_base_color([0.85, 0.85, 0.85])
                .with_metallic(1.0)
                .with_roughness_map(rough_map),
        )
        .unwrap();
    let rough_img = render_rgba8(&mut engine, &cam, 64, 64, 16);

    let mad = center_crop_mad(&smooth_img, &rough_img, 64, 64);
    let smooth_peak = center_crop_peak_luma(&smooth_img, 64, 64);
    let rough_peak = center_crop_peak_luma(&rough_img, 64, 64);
    assert!(
        mad > 10.0,
        "roughness map (0.06 vs 0.95) must visibly change render (mad={mad:.2})"
    );
    assert!(
        smooth_peak > rough_peak + 15.0,
        "low roughness map should produce sharper brighter specular highlight: \
         smooth_peak={smooth_peak:.1}, rough_peak={rough_peak:.1}"
    );
}

#[test]
fn metallic_map_visibly_changes_dielectric_vs_conductor_reflection() {
    let mut engine = LiveViewportEngine::new(None).expect("live engine");
    // Uniform white environment dome so dielectric (bright diffuse + white F0=0.04) and
    // colored gold conductor (colored reflection, zero diffuse) differ sharply.
    let env_exr = encode_rgb_f32_exr(
        32,
        16,
        ExrCompression::Zip16,
        ExrLayout::Scanlines,
        |x, y| {
            let band = if (x + y) % 4 == 0 { 6.0 } else { 0.4 };
            [band, band, band]
        },
    );
    engine
        .load_captured_env_from_bytes("studio_bands.exr", &env_exr)
        .unwrap();

    let dag = gray_sphere_dag(1.0);
    let cam = front_camera(2.9);

    let dielectric_map = ScalarMap::new(8, 8, vec![0.0; 64]).unwrap();
    let conductor_map = ScalarMap::new(8, 8, vec![1.0; 64]).unwrap();

    let scene = UserScene::from_dag("Sphere", &dag, 10_000)
        .unwrap()
        .with_material(
            UserMaterial::default()
                .with_base_color([0.95, 0.72, 0.14])
                .with_roughness(0.18)
                .with_metallic_map(dielectric_map),
        )
        .unwrap();
    engine.show_user_scene(scene, false).unwrap();
    assert_ne!(engine.rt_scene.materials[0].metallic_tex, INVALID_ID);
    let dielectric_img = render_rgba8(&mut engine, &cam, 64, 64, 16);

    engine
        .set_user_material(
            None,
            UserMaterial::default()
                .with_base_color([0.95, 0.72, 0.14])
                .with_roughness(0.18)
                .with_metallic_map(conductor_map),
        )
        .unwrap();
    let conductor_img = render_rgba8(&mut engine, &cam, 64, 64, 16);

    let mad = center_crop_mad(&dielectric_img, &conductor_img, 64, 64);
    assert!(
        mad > 12.0,
        "metallic map (0.0 vs 1.0) must visibly change render (mad={mad:.2})"
    );
}

#[test]
fn coat_scalar_and_coat_map_visibly_add_clearcoat_highlight() {
    let mut engine = LiveViewportEngine::new(None).expect("live engine");
    let spot = directional_spot_exr([0.1, 0.15, 0.98], [70.0, 70.0, 70.0], [0.06, 0.06, 0.06]);
    engine
        .load_captured_env_from_bytes("coat_spot.exr", &spot)
        .unwrap();
    engine.env.hdri_rotation_rad = 0.0;

    let dag = gray_sphere_dag(1.0);
    let cam = front_camera(2.9);

    // Matte dark red dielectric without clearcoat.
    let base_mat = UserMaterial::default()
        .with_base_color([0.22, 0.06, 0.06])
        .with_roughness(0.92)
        .with_metallic(0.0);
    let scene = UserScene::from_dag("Sphere", &dag, 10_000)
        .unwrap()
        .with_material(base_mat.clone())
        .unwrap();
    engine.show_user_scene(scene, false).unwrap();
    assert_eq!(engine.rt_scene.materials[0].coat_weight, 0.0);
    let uncoated_img = render_rgba8(&mut engine, &cam, 64, 64, 16);

    // Same rough base with scalar clearcoat enabled.
    engine
        .set_user_material(None, base_mat.clone().with_coat(1.0, 0.05))
        .unwrap();
    assert!((engine.rt_scene.materials[0].coat_weight - 1.0).abs() < 1e-5);
    assert!((engine.rt_scene.materials[0].coat_roughness - 0.05).abs() < 1e-5);
    let scalar_coated_img = render_rgba8(&mut engine, &cam, 64, 64, 16);

    let uncoated_peak = center_crop_peak_luma(&uncoated_img, 64, 64);
    let coated_peak = center_crop_peak_luma(&scalar_coated_img, 64, 64);
    let scalar_mad = center_crop_mad(&uncoated_img, &scalar_coated_img, 64, 64);
    assert!(
        coated_peak > uncoated_peak + 15.0 || scalar_mad > 6.0,
        "scalar clearcoat must visibly add glossy reflection: \
         uncoated_peak={uncoated_peak:.1}, coated_peak={coated_peak:.1}, mad={scalar_mad:.2}"
    );

    // Spatially varying coat map: uncoated left half vs fully coated right half on a quad.
    let quad_dag = front_quad_dag();
    let mut split_coat = Vec::with_capacity(8 * 8);
    for _y in 0..8 {
        for x in 0..8 {
            split_coat.push(if x < 4 { 0.0 } else { 1.0 });
        }
    }
    let coat_map = ScalarMap::new(8, 8, split_coat).unwrap();
    let quad_scene = UserScene::from_dag("Quad", &quad_dag, 100)
        .unwrap()
        .with_material(base_mat.with_coat_map(coat_map, 0.05))
        .unwrap();
    engine.show_user_scene(quad_scene, false).unwrap();
    assert!((engine.rt_scene.materials[0].coat_weight - 0.5).abs() < 1e-5);
    let split_img = render_rgba8(&mut engine, &front_camera(2.3), 64, 64, 16);
    let left_rgb = region_mean_rgb(&split_img, 64, 18, 28, 22, 42);
    let right_rgb = region_mean_rgb(&split_img, 64, 36, 46, 22, 42);
    let diff = (right_rgb[0] - left_rgb[0]).abs()
        + (right_rgb[1] - left_rgb[1]).abs()
        + (right_rgb[2] - left_rgb[2]).abs();
    assert!(
        diff > 8.0,
        "split coat map must visibly separate coated and uncoated halves: \
         left={left_rgb:?}, right={right_rgb:?}"
    );
}

#[test]
fn project_material_adapters_extract_maps_and_coat() {
    // 1. Live ImageDocument with Normal, Roughness, Metallic, and Coat layers.
    let mut doc = ImageDocument::with_background_srgb(8, 8, [180, 180, 180, 255]).unwrap();
    let n_idx = doc.add_layer("Normal", BlendMode::Normal, 1.0).unwrap();
    doc.fill_layer_srgb(n_idx, [200, 128, 220, 255]).unwrap();
    let r_idx = doc.add_layer("Roughness", BlendMode::Normal, 1.0).unwrap();
    doc.fill_layer_srgb(r_idx, [51, 51, 51, 255]).unwrap();
    let m_idx = doc.add_layer("Metallic", BlendMode::Normal, 1.0).unwrap();
    doc.fill_layer_srgb(m_idx, [230, 230, 230, 255]).unwrap();
    let c_idx = doc.add_layer("Coat", BlendMode::Normal, 1.0).unwrap();
    doc.fill_layer_srgb(c_idx, [204, 204, 204, 255]).unwrap();

    let mat = UserMaterial::from_image_document(&doc).unwrap();
    assert!(mat.normal_map.is_some());
    assert!(mat.roughness_map.is_some());
    assert!(mat.metallic_map.is_some());
    assert!(mat.coat_map.is_some());
    assert!((mat.roughness_map.as_ref().unwrap().values[0] - 0.2).abs() < 0.02);
    assert!((mat.metallic_map.as_ref().unwrap().values[0] - 0.9).abs() < 0.02);
    assert!((mat.coat_map.as_ref().unwrap().values[0] - 0.8).abs() < 0.02);

    // 2. LookdevMaterial adapter carries base_color, roughness, metallic, and coat.
    let lookdev = LookdevMaterial {
        coat_weight: 0.65,
        coat_roughness: 0.12,
        roughness: 0.45,
        metallic: 0.0,
        ..LookdevMaterial::neutral_clay()
    };
    let from_lookdev = UserMaterial::from_lookdev_material(&lookdev).unwrap();
    assert!((from_lookdev.coat_weight - 0.65).abs() < 1e-6);
    assert!((from_lookdev.coat_roughness - 0.12).abs() < 1e-6);
}

#[test]
fn bad_and_oversized_exr_files_fail_cleanly_without_panicking() {
    // 1. Empty input.
    let err = CapturedEnvironment::from_exr_bytes("empty.exr", &[]).unwrap_err();
    assert!(err.to_lowercase().contains("empty"), "{err}");

    // 2. Non-EXR bytes (PNG header and ASCII text).
    let err =
        CapturedEnvironment::from_exr_bytes("not_exr.png", b"\x89PNG\r\n\x1a\n12345").unwrap_err();
    assert!(err.contains("OpenEXR"), "{err}");
    let err = CapturedEnvironment::from_exr_bytes("text.exr", b"hello world").unwrap_err();
    assert!(err.contains("OpenEXR"), "{err}");

    // 3. Truncated valid EXR at several cut points.
    let valid = encode_rgb_f32_exr(
        16,
        8,
        ExrCompression::Zip16,
        ExrLayout::Scanlines,
        |_, _| [1.0, 2.0, 3.0],
    );
    for cut in [4, 8, 16, valid.len() / 2, valid.len() - 4] {
        let err = CapturedEnvironment::from_exr_bytes("truncated.exr", &valid[..cut]).unwrap_err();
        assert!(!err.is_empty(), "cut={cut}");
    }

    // 4. Corrupted payload bytes.
    let mut corrupted = valid.clone();
    let tail = corrupted.len() - 8;
    for b in &mut corrupted[tail..] {
        *b ^= 0xFF;
    }
    assert!(CapturedEnvironment::from_exr_bytes("corrupt.exr", &corrupted).is_err());

    // 5. Missing RGB / Y radiance channels (depth-only Z EXR).
    let depth_only = encode_exr(&ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width: 4,
            height: 4,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width: 4,
            height: 4,
            compression: ExrCompression::None,
            layout: ExrLayout::Scanlines,
            channels: vec![ExrChannel {
                name: "Z".into(),
                samples: ExrSamples::F32Bits(vec![1.0_f32.to_bits(); 16]),
            }],
        }],
    })
    .unwrap();
    let err = CapturedEnvironment::from_exr_bytes("depth.exr", &depth_only).unwrap_err();
    assert!(err.contains("RGB") || err.contains("radiance"), "{err}");

    // 6. Non-finite radiance values (NaN and +Inf).
    let nan_exr = encode_rgb_f32_exr(4, 4, ExrCompression::None, ExrLayout::Scanlines, |x, y| {
        if x == 1 && y == 1 {
            [f32::NAN, 1.0, 1.0]
        } else {
            [1.0, 1.0, 1.0]
        }
    });
    let err = CapturedEnvironment::from_exr_bytes("nan.exr", &nan_exr).unwrap_err();
    assert!(err.contains("non-finite"), "{err}");

    let inf_exr = encode_rgb_f32_exr(4, 4, ExrCompression::None, ExrLayout::Scanlines, |x, y| {
        if x == 0 && y == 0 {
            [f32::INFINITY, 1.0, 1.0]
        } else {
            [1.0, 1.0, 1.0]
        }
    });
    let err = CapturedEnvironment::from_exr_bytes("inf.exr", &inf_exr).unwrap_err();
    assert!(err.contains("non-finite"), "{err}");

    // 7. Oversized dimensions, pixel count, and byte limits (checked before decoding pixels).
    let small_limits = DecodeLimits {
        max_width: 8,
        max_height: 8,
        max_pixels: 64,
        max_bytes: 1024 * 1024,
        ..default_env_limits()
    };
    let err =
        CapturedEnvironment::from_exr_bytes_with_limits("too_wide.exr", &valid, &small_limits)
            .unwrap_err();
    assert!(err.contains("limit") || err.contains("exceed"), "{err}");

    let tiny_byte_limit = DecodeLimits {
        max_bytes: 32,
        ..default_env_limits()
    };
    let err = CapturedEnvironment::from_exr_bytes_with_limits(
        "too_large_bytes.exr",
        &valid,
        &tiny_byte_limit,
    )
    .unwrap_err();
    assert!(err.contains("size limit"), "{err}");

    // Real default-limit rejection: a tiny RLE-compressed EXR whose header declares width > MAX_ENV_WIDTH.
    let wide_w = MAX_ENV_WIDTH + 1;
    let wide_h = 2_u32;
    let wide_exr = encode_rgb_f32_exr(
        wide_w,
        wide_h,
        ExrCompression::Rle,
        ExrLayout::Scanlines,
        |_, _| [1.0, 1.0, 1.0],
    );
    let err = CapturedEnvironment::from_exr_bytes("over_default_width.exr", &wide_exr).unwrap_err();
    assert!(
        err.contains("limit") || err.contains("exceed"),
        "expected default width ({MAX_ENV_WIDTH}) limit error, got: {err}"
    );
    let _ = MAX_ENV_HEIGHT;

    // 8. Missing file & directory path errors.
    let dir = scratch::create_dir(std::env::temp_dir(), "live-viewport-env-bad");
    let missing_err =
        CapturedEnvironment::from_exr_file(&dir.join("does_not_exist.exr")).unwrap_err();
    assert!(missing_err.contains("Cannot open"), "{missing_err}");
    let dir_err = CapturedEnvironment::from_exr_file(&dir).unwrap_err();
    assert!(dir_err.contains("not a regular file"), "{dir_err}");

    // Oversized file on disk is rejected by metadata check before reading.
    let big_file = dir.join("over_limit.exr");
    std::fs::write(&big_file, &valid).unwrap();
    let err =
        CapturedEnvironment::from_exr_file_with_limits(&big_file, &tiny_byte_limit).unwrap_err();
    assert!(err.contains("size limit"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();

    // 9. A failed load on LiveViewportEngine leaves the existing environment untouched.
    let mut engine = LiveViewportEngine::new(None).expect("live engine");
    assert!(
        engine
            .load_captured_env_from_bytes("bad.exr", b"not an exr")
            .is_err()
    );
    assert!(!engine.has_captured_env());
    assert_eq!(engine.hdri, GpuHdriEnvMap::studio_softbox_dome(64, 32));
}
