use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;

use gpu::compute_rt::RayTracingBackend;
use gpu::ray_query::RayQueryInput;
use mediaio::denoise::DenoiserSelector;
use mediaio::exr::decode_exr;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use path_tracer::camera::ThinLensCamera;
use path_tracer::color_pipeline::{
    Aces2ColorContext, ColorPipeline, compare_display_rgba8, compare_hdr_rgba32f,
    write_hdr_exr, write_srgb_png,
};
use path_tracer::env::EnvironmentMap;
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Ray, Rng, RngExt, Vec3, Vec3Ext};
use path_tracer::scene::Camera;
use path_tracer::studio::{RichMaterial, StudioBackdrop, StudioScene, TileRenderParams, render_tile_dcc};
use path_tracer::studio_bvh::{CompactTriangle, StudioBvh};
use path_tracer::usd_rt::{DenoiserMode, PreparedRtScene, RenderBackend, RenderSession, RtJobParams};
use scene::openusd_bridge::UsdLoadOptions;
use scene::usd_backend::{PureRustUsdBackend, UsdBackend, UsdBackendKind};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "path_tracer_dcc_test_{name}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn add_box_tris(
    tris: &mut Vec<CompactTriangle>,
    min: [f32; 3],
    max: [f32; 3],
    mat_id: u32,
) {
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    let mut quad = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| {
        tris.push(CompactTriangle::from_vertices_flat(a, b, c, mat_id, 0).unwrap());
        tris.push(CompactTriangle::from_vertices_flat(a, c, d, mat_id, 0).unwrap());
    };
    quad([x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]);
    quad([x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]);
    quad([x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]);
    quad([x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]);
    quad([x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0]);
    quad([x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]);
}

#[test]
fn thin_lens_camera_optics_bokeh_and_usd_conversion() {
    let cam = ThinLensCamera::new(
        Vec3::new(0.0, 1.0, 4.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        50.0,
        36.0,
        2.0,
        4.0,
    );
    // Physical aperture radius = 0.5 * 0.050m / 2.0 = 0.0125m
    assert!((cam.aperture_radius_m() - 0.0125).abs() < 1e-9);
    // 50mm on 24mm height (aspect 1.5 -> 36/1.5 = 24) => 2 * atan(12/50) = 26.991 deg
    let fov = cam.fov_y_deg(1.5);
    assert!((fov - 26.991466).abs() < 1e-4, "fov={fov}");

    // All rays through exact image center (32.0, 32.0) converge precisely at focus plane (z = 0.0)
    for (u1, u2) in [(0.1, 0.2), (0.9, 0.8), (0.3, 0.7), (0.75, 0.25)] {
        let ray: Ray = cam.generate_ray(32, 32, 64, 64, 0.0, 0.0, u1, u2);
        let t_focus = (0.0 - ray.origin.z) / ray.dir.z;
        let hit_focus = ray.at(t_focus);
        assert!(hit_focus.x.abs() < 1e-4 && (hit_focus.y - 1.0).abs() < 1e-4);
    }

    // Build scene with near box (focus plane z=2.0) and far box (out-of-focus z=-1.5)
    let mut tris = Vec::new();
    add_box_tris(&mut tris, [-0.5, 0.5, 1.8], [0.5, 1.5, 2.2], 0);
    add_box_tris(&mut tris, [0.4, 0.2, -2.0], [1.4, 1.8, -1.5], 1);
    let bvh = StudioBvh::build(tris, Vec::new(), 1e4).unwrap();
    let scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 1.0, 4.0),
            look_at: Vec3::new(0.0, 1.0, 0.0),
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 40.0,
        },
        bvh,
        materials: vec![
            RichMaterial::from_pbr(
                PbrMaterial::new(Vec3::new(0.85, 0.25, 0.20), 0.0, 0.7, 1.0, Vec3::ZERO).unwrap(),
            ),
            RichMaterial::from_pbr(
                PbrMaterial::new(Vec3::new(0.20, 0.55, 0.85), 0.0, 0.7, 1.0, Vec3::ZERO).unwrap(),
            ),
        ],
        textures: Vec::new(),
        lights: Vec::new(),
        backdrop: StudioBackdrop::default(),
        character_aabb: None,
        lights_visible_to_camera: false,
    };

    let tile_params = TileRenderParams {
        full_width: 48,
        full_height: 48,
        tile_x: 0,
        tile_y: 0,
        tile_w: 48,
        tile_h: 48,
        spp: 16,
        min_spp: 16,
        denoise: false,
        ..TileRenderParams::default()
    };

    let pinhole = ThinLensCamera::new(
        Vec3::new(0.0, 1.0, 4.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        45.0,
        36.0,
        0.0,
        2.0,
    );
    let wide_aperture = ThinLensCamera::new(
        Vec3::new(0.0, 1.0, 4.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        45.0,
        36.0,
        0.95,
        2.0,
    );
    let out_pin = render_tile_dcc(&scene, tile_params, Some(&pinhole), None);
    let out_dof = render_tile_dcc(&scene, tile_params, Some(&wide_aperture), None);

    let mut diff_sum = 0.0_f64;
    for (a, b) in out_pin.radiance.iter().zip(out_dof.radiance.iter()) {
        diff_sum += (f64::from(a[0]) - f64::from(b[0])).abs()
            + (f64::from(a[1]) - f64::from(b[1])).abs()
            + (f64::from(a[2]) - f64::from(b[2])).abs();
    }
    assert!(diff_sum > 1.0, "wide aperture bokeh must visibly differ from pinhole");

    // Verify RtCamera conversion preserves origin, aperture, focus distance
    let rt_cam = wide_aperture.to_rt_camera(1.0);
    assert!((rt_cam.aperture_radius - wide_aperture.aperture_radius_m() as f32).abs() < 1e-6);
    assert!((rt_cam.focus_distance - 2.0).abs() < 1e-6);
}

#[test]
fn hdri_dome_2d_cdf_importance_sampling_and_exr_roundtrip() {
    let dome = EnvironmentMap::from_procedural_sky(
        64,
        32,
        Vec3::new(0.25, 0.45, 0.90),
        Vec3::new(0.65, 0.72, 0.85),
        Vec3::new(0.45, 0.75, 0.48),
        Vec3::new(80.0, 70.0, 55.0),
        4.0_f64.to_radians(),
    );

    // 1. Monte Carlo integral of E[L(w) / pdf(w)] must match uniform spherical integral of L(w)
    let mut rng = Rng::from_seed(7777);
    let n_samples = 24_000_usize;
    let mut is_sum = Vec3::ZERO;
    let mut uni_sum = Vec3::ZERO;
    for _ in 0..n_samples {
        let s = dome.sample(rng.next_f64(), rng.next_f64());
        assert!(s.pdf > 0.0 && s.pdf.is_finite());
        is_sum += s.radiance / s.pdf;

        // Uniform sphere sample
        let z = 1.0 - 2.0 * rng.next_f64();
        let r = (1.0 - z * z).max(0.0).sqrt();
        let phi = 2.0 * PI * rng.next_f64();
        let u_dir = Vec3::new(r * phi.cos(), z, r * phi.sin());
        uni_sum += dome.eval(u_dir) * (4.0 * PI);
    }
    let is_est = is_sum / (n_samples as f64);
    let uni_est = uni_sum / (n_samples as f64);
    let rel_err = (is_est - uni_est).length() / is_est.length().max(1e-6);
    assert!(
        rel_err < 0.08,
        "HDRI 2D-CDF importance sampling integral {is_est:?} diverged from uniform {uni_est:?} (rel_err={rel_err:.4})"
    );

    // 2. EXR round-trip via mediaio::exr -> EnvironmentMap::from_exr_bytes
    let dir = temp_dir("hdri_exr");
    let exr_path = dir.join("dome.exr");
    let (w, h) = (32_u32, 16_u32);
    let mut rgba32f = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let v = (f32::from(y as u16) + 0.5) / (h as f32);
            let u = (f32::from(x as u16) + 0.5) / (w as f32);
            rgba32f.push([0.4 + u, 0.2 + v, 0.6, 1.0]);
        }
    }
    write_hdr_exr(&exr_path, w, h, &rgba32f).expect("write dome EXR");
    let exr_bytes = fs::read(&exr_path).expect("read dome EXR");
    let decoded_dome =
        EnvironmentMap::from_exr_bytes(&exr_bytes, Vec3::ONE, &DecodeLimits::standard_4k())
            .expect("decode dome EXR");
    assert_eq!(decoded_dome.dimensions(), (w, h));
    let sample_check = decoded_dome.eval(Vec3::new(0.0, 1.0, 0.0));
    assert!(sample_check.is_finite() && sample_check.max_component() > 0.1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn usd_stage_gpu_vs_cpu_ocio_aces2_parity_and_exr_png_export() {
    let dir = temp_dir("usd_gpu_cpu");
    let usda_path = dir.join("dcc_test_scene.usda");
    let usda = r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1.0
)

def Xform "World"
{
    def Camera "MainCam"
    {
        float focalLength = 38.0
        float horizontalAperture = 36.0
        float verticalAperture = 24.0
        float fStop = 5.6
        float focusDistance = 4.0
        double3 xformOp:translate = (0, 1.2, 4.0)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }

    def DomeLight "SkyDome"
    {
        color3f inputs:color = (0.7, 0.85, 1.0)
        float inputs:intensity = 0.8
    }

    def DistantLight "KeySun"
    {
        color3f inputs:color = (1.0, 0.94, 0.86)
        float inputs:intensity = 4.0
        float inputs:angle = 2.0
        float3 xformOp:rotateXYZ = (-50, 35, 0)
        uniform token[] xformOpOrder = ["xformOp:rotateXYZ"]
    }

    def Material "GoldMat"
    {
        token outputs:surface.connect = </World/GoldMat/Preview.outputs:surface>
        def Shader "Preview"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (0.94, 0.75, 0.32)
            float inputs:metallic = 0.95
            float inputs:roughness = 0.22
            token outputs:surface
        }
    }

    def Material "FloorMat"
    {
        token outputs:surface.connect = </World/FloorMat/Preview.outputs:surface>
        def Shader "Preview"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (0.62, 0.60, 0.58)
            float inputs:metallic = 0.0
            float inputs:roughness = 0.78
            token outputs:surface
        }
    }

    def Mesh "Floor" (
        prepend apiSchemas = ["MaterialBindingAPI"]
    )
    {
        rel material:binding = </World/FloorMat>
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(-5, 0, 5), (5, 0, 5), (5, 0, -5), (-5, 0, -5)]
    }

    def Mesh "GoldPedestal" (
        prepend apiSchemas = ["MaterialBindingAPI"]
    )
    {
        rel material:binding = </World/GoldMat>
        int[] faceVertexCounts = [4, 4, 4, 4, 4, 4]
        int[] faceVertexIndices = [
            0, 1, 2, 3,
            4, 7, 6, 5,
            0, 4, 5, 1,
            2, 6, 7, 3,
            1, 5, 6, 2,
            0, 3, 7, 4
        ]
        point3f[] points = [
            (-0.6, 0.0, 0.6), (0.6, 0.0, 0.6), (0.6, 1.2, 0.6), (-0.6, 1.2, 0.6),
            (-0.6, 0.0, -0.6), (0.6, 0.0, -0.6), (0.6, 1.2, -0.6), (-0.6, 1.2, -0.6)
        ]
    }
}
"#;
    fs::write(&usda_path, usda).expect("write test usda");

    // Verify PureRustUsdBackend trait usage + PreparedRtScene conversion
    let backend: &dyn UsdBackend = &PureRustUsdBackend::new(false);
    let usd_scene = backend
        .load_render_scene(&usda_path, &UsdLoadOptions::default())
        .expect("load USD");
    assert_eq!(usd_scene.cameras.len(), 1);
    assert_eq!(usd_scene.lights.len(), 2);

    let mut prepared = PreparedRtScene::from_usd_render_scene(&usd_scene).expect("prepare RtScene");
    assert_eq!(prepared.authored_camera_count, 1);
    assert_eq!(prepared.authored_light_count, 2);
    assert!((prepared.camera.focal_length_mm - 38.0).abs() < 1e-4);
    assert!((prepared.camera.f_stop - 5.6).abs() < 1e-4);

    let gpu_params = RtJobParams {
        width: 96,
        height: 64,
        spp: 16,
        max_bounces: 4,
        seed: 2026,
        exposure_scale: 1.0,
        backend: RenderBackend::Gpu,
        color_pipeline: ColorPipeline::OcioAces2,
        ..RtJobParams::default()
    };
    let gpu_a = prepared.render(&gpu_params).expect("GPU render A");
    let gpu_b = prepared.render(&gpu_params).expect("GPU render B");
    assert_eq!(
        gpu_a.output_sha256, gpu_b.output_sha256,
        "GPU render with identical seed must produce identical output_sha256"
    );

    let cpu_params = RtJobParams {
        backend: RenderBackend::Cpu,
        ..gpu_params
    };
    let cpu_out = prepared.render(&cpu_params).expect("CPU render");

    let (hdr_rmse, _) = compare_hdr_rgba32f(&gpu_a.hdr_rgba32f, &cpu_out.hdr_rgba32f);
    let (psnr_db, rgba8_rmse) =
        compare_display_rgba8(96, 64, &gpu_a.display_rgba8, &cpu_out.display_rgba8)
            .expect("PSNR compare");
    assert!(
        hdr_rmse < 0.03,
        "USD GPU vs CPU HDR RMSE too high: {hdr_rmse}"
    );
    assert!(
        psnr_db > 30.0,
        "USD GPU vs CPU OCIO ACES 2.0 PSNR too low: {psnr_db:.2} dB (rmse={rgba8_rmse})"
    );

    // Export EXR + PNG via mediaio and verify lossless round-trip
    let exr_path = dir.join("out.exr");
    let png_path = dir.join("out.png");
    write_hdr_exr(&exr_path, 96, 64, &gpu_a.hdr_rgba32f).expect("write EXR");
    write_srgb_png(&png_path, 96, 64, 4, &gpu_a.display_rgba8).expect("write PNG");

    let decoded_exr = decode_exr(&fs::read(&exr_path).unwrap(), &DecodeLimits::standard_4k())
        .expect("decode EXR");
    assert_eq!(decoded_exr.display_window.width, 96);
    assert_eq!(decoded_exr.display_window.height, 64);
    assert_eq!(decoded_exr.layers[0].channels.len(), 4);

    let decoded_png = decode_png(&fs::read(&png_path).unwrap(), &DecodeLimits::standard_4k())
        .expect("decode PNG");
    assert_eq!((decoded_png.width, decoded_png.height, decoded_png.channels), (96, 64, 4));
    assert_eq!(decoded_png.data, gpu_a.display_rgba8);

    // Also verify OCIO context initializes cleanly directly
    let aces_ctx = Aces2ColorContext::new(33).expect("init Aces2ColorContext");
    assert_eq!(aces_ctx.gpu_lut.size, 33);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wave2_denoiser_aovs_ray_query_and_rt_backend_parity() {
    let dir = temp_dir("wave2_rt_denoise");
    let usda_path = dir.join("cornell_wave2.usda");
    let usd_text = r#"#usda 1.0
(
    upAxis = "Y"
    metersPerUnit = 1.0
    defaultPrim = "World"
)

def Xform "World" {
    def Camera "MainCam" {
        float focalLength = 35.0
        float horizontalAperture = 36.0
        double3 xformOp:translate = (0.0, 1.0, 3.6)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }

    def RectLight "CeilingKey" {
        color3f inputs:color = (1.0, 0.96, 0.90)
        float inputs:intensity = 10.0
        float inputs:width = 1.2
        float inputs:height = 1.2
        double3 xformOp:translate = (0.0, 2.15, 0.0)
        float3 xformOp:rotateXYZ = (90.0, 0.0, 0.0)
        uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
    }

    def Scope "Looks" {
        def Material "MatRed" {
            token outputs:surface.connect = </World/Looks/MatRed/Pbr.outputs:surface>
            def Shader "Pbr" {
                uniform token info:id = "UsdPreviewSurface"
                color3f inputs:diffuseColor = (0.72, 0.14, 0.12)
                float inputs:roughness = 0.55
            }
        }
        def Material "MatWhite" {
            token outputs:surface.connect = </World/Looks/MatWhite/Pbr.outputs:surface>
            def Shader "Pbr" {
                uniform token info:id = "UsdPreviewSurface"
                color3f inputs:diffuseColor = (0.78, 0.78, 0.76)
                float inputs:roughness = 0.75
            }
        }
    }

    def Mesh "Floor" {
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(-1.4, 0, -1.4), (1.4, 0, -1.4), (1.4, 0, 1.4), (-1.4, 0, 1.4)]
        rel material:binding = </World/Looks/MatWhite>
    }

    def Mesh "Box" {
        int[] faceVertexCounts = [4, 4, 4, 4, 4, 4]
        int[] faceVertexIndices = [
            0, 1, 2, 3,
            4, 7, 6, 5,
            0, 4, 5, 1,
            1, 5, 6, 2,
            2, 6, 7, 3,
            3, 7, 4, 0
        ]
        point3f[] points = [
            (-0.5, 0.0, -0.5), (0.5, 0.0, -0.5), (0.5, 0.0, 0.5), (-0.5, 0.0, 0.5),
            (-0.5, 1.0, -0.5), (0.5, 1.0, -0.5), (0.5, 1.0, 0.5), (-0.5, 1.0, 0.5)
        ]
        rel material:binding = </World/Looks/MatRed>
    }
}
"#;
    fs::write(&usda_path, usd_text).expect("write usda");

    let mut prepared = PreparedRtScene::load_usd(&usda_path, &UsdLoadOptions::default())
        .expect("load USD");
    prepared.camera.eye = Vec3::new(0.0, 1.0, 3.6);
    prepared.camera.look_at = Vec3::new(0.0, 0.55, 0.0);

    let auto_denoised = prepared
        .render(&RtJobParams {
            width: 96,
            height: 64,
            spp: 4,
            max_bounces: 4,
            seed: 42,
            exposure_scale: 1.0,
            backend: RenderBackend::Gpu,
            rt_backend: RayTracingBackend::Auto,
            color_pipeline: ColorPipeline::OcioAces2,
            denoise: true,
            output_aovs: true,
            ..RtJobParams::default()
        })
        .expect("Auto denoised render");
    assert!(auto_denoised.denoised);
    assert!(auto_denoised.denoise_ms >= 0.0);
    assert!(auto_denoised.albedo_aov.is_some());
    assert!(auto_denoised.normal_aov.is_some());
    assert!(auto_denoised.noisy_hdr_rgba32f.is_some());
    assert!(auto_denoised.accel_stats.bvh_build_ms >= 0.0);

    let bvh_denoised = prepared
        .render(&RtJobParams {
            width: 96,
            height: 64,
            spp: 4,
            max_bounces: 4,
            seed: 42,
            exposure_scale: 1.0,
            backend: RenderBackend::Gpu,
            rt_backend: RayTracingBackend::ComputeBvh,
            color_pipeline: ColorPipeline::OcioAces2,
            denoise: true,
            output_aovs: true,
            ..RtJobParams::default()
        })
        .expect("ComputeBvh denoised render");

    let (psnr_db, _rmse) = compare_display_rgba8(
        96,
        64,
        &auto_denoised.display_rgba8,
        &bvh_denoised.display_rgba8,
    )
    .expect("Auto vs ComputeBvh PSNR");
    assert!(
        psnr_db > 30.0,
        "Auto ({:?}) vs ComputeBvh PSNR too low: {psnr_db:.2} dB",
        auto_denoised.active_rt_backend
    );

    let mut rq = prepared
        .ray_query_service(RayTracingBackend::Auto)
        .expect("RayQueryService");
    let rays = [
        RayQueryInput {
            origin: [0.0, 0.5, 2.0],
            t_min: 1e-4,
            dir: [0.0, 0.0, -1.0],
            t_max: 100.0,
        },
        RayQueryInput {
            origin: [0.0, 5.0, 2.0],
            t_min: 1e-4,
            dir: [0.0, 1.0, 0.0],
            t_max: 100.0,
        },
    ];
    let hits = rq.batch_closest_hit(&rays).expect("batch_closest_hit");
    assert_eq!(hits.results.len(), 2);
    assert_eq!(hits.results[0].hit, 1, "center ray must hit box");
    assert_eq!(hits.results[1].hit, 0, "upward sky ray must miss");
    let any = rq.batch_any_hit(&rays).expect("batch_any_hit");
    assert_eq!(any.results, vec![1, 0]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dcc_denoiser_modes_and_oidn_251_integration() {
    let dir = temp_dir("oidn_modes");
    let usda_path = dir.join("cornell_box.usda");
    let usd_text = r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
)
def Xform "World" {
    def Cube "RedBox" {
        float3[] extent = [(-0.5, -0.5, -0.5), (0.5, 0.5, 0.5)]
        double size = 1.0
        double3 xformOp:translate = (0, 0.5, 0)
        uniform token[] xformOpOrder = ["xformOp:translate"]
        color3f[] primvars:displayColor = [(0.75, 0.22, 0.16)]
    }
    def Mesh "Floor" {
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(-3, 0, -3), (3, 0, -3), (3, 0, 3), (-3, 0, 3)]
        color3f[] primvars:displayColor = [(0.55, 0.55, 0.55)]
    }
}
"#;
    fs::write(&usda_path, usd_text).expect("write usda");

    let mut prepared =
        PreparedRtScene::load_usd(&usda_path, &UsdLoadOptions::default()).expect("load USD");
    prepared.camera.eye = Vec3::new(0.0, 1.1, 3.2);
    prepared.camera.look_at = Vec3::new(0.0, 0.45, 0.0);

    // 280x240 = 67,200 px (> 65,536 threshold), so Auto prefers OIDN CUDA > OIDN CPU when staged.
    let w = 280;
    let h = 240;
    let mut session = RenderSession::new();

    let raw = session
        .render(
            &mut prepared,
            &RtJobParams {
                width: w,
                height: h,
                spp: 4,
                max_bounces: 4,
                seed: 9,
                backend: RenderBackend::Gpu,
                rt_backend: RayTracingBackend::ComputeBvh,
                denoiser_mode: DenoiserMode::None,
                ..RtJobParams::default()
            },
        )
        .expect("None render");
    assert!(!raw.denoised);
    assert_eq!(raw.denoiser_used, "none");

    let atrous = session
        .render(
            &mut prepared,
            &RtJobParams {
                width: w,
                height: h,
                spp: 4,
                max_bounces: 4,
                seed: 9,
                backend: RenderBackend::Gpu,
                rt_backend: RayTracingBackend::ComputeBvh,
                denoiser_mode: DenoiserMode::ATrous,
                ..RtJobParams::default()
            },
        )
        .expect("ATrous render");
    assert!(atrous.denoised);
    assert_eq!(atrous.denoiser_used, "joint-atrous");

    let own = session
        .render(
            &mut prepared,
            &RtJobParams {
                width: w,
                height: h,
                spp: 4,
                max_bounces: 4,
                seed: 9,
                backend: RenderBackend::Gpu,
                rt_backend: RayTracingBackend::ComputeBvh,
                denoiser_mode: DenoiserMode::Own,
                ..RtJobParams::default()
            },
        )
        .expect("a picture cleaned by our own net");
    assert!(own.denoised);
    assert_eq!(own.denoiser_used, "own");
    // Traced in two halves, and still the same picture before it was cleaned, but for how sums are rounded.
    let noisy = own.noisy_hdr_rgba32f.as_deref().expect("as it was before");
    let (noisy, whole) = (noisy.as_flattened(), raw.hdr_rgba32f.as_flattened());
    assert_eq!(noisy.len(), whole.len());
    assert!(noisy.iter().zip(whole).all(|(a, b)| (a - b).abs() <= 1e-5 * b.abs()));

    let auto_out = session
        .render(
            &mut prepared,
            &RtJobParams {
                width: w,
                height: h,
                spp: 4,
                max_bounces: 4,
                seed: 9,
                backend: RenderBackend::Gpu,
                rt_backend: RayTracingBackend::ComputeBvh,
                denoise: true,
                denoiser_mode: DenoiserMode::Auto,
                ..RtJobParams::default()
            },
        )
        .expect("Auto denoised render");
    assert!(auto_out.denoised);

    let caps = DenoiserSelector::probe_runtime().capabilities();
    if !caps.oidn_cuda_supported && !caps.oidn_cpu_supported {
        assert_eq!(auto_out.denoiser_used, "own");
        assert_eq!(auto_out.output_sha256, own.output_sha256);
    }
    if caps.oidn_cuda_supported {
        assert_eq!(auto_out.denoiser_used, "oidn-detail-cuda");
        let oidn_cuda = session
            .render(
                &mut prepared,
                &RtJobParams {
                    width: w,
                    height: h,
                    spp: 4,
                    max_bounces: 4,
                    seed: 9,
                    backend: RenderBackend::Gpu,
                    rt_backend: RayTracingBackend::ComputeBvh,
                    denoiser_mode: DenoiserMode::OidnCuda,
                    ..RtJobParams::default()
                },
            )
            .expect("OidnCuda render");
        assert_eq!(oidn_cuda.denoiser_used, "oidn-cuda");
        assert!(oidn_cuda.denoise_ms > 0.0);

        let oidn_detail = session
            .render(
                &mut prepared,
                &RtJobParams {
                    width: w,
                    height: h,
                    spp: 4,
                    max_bounces: 4,
                    seed: 9,
                    backend: RenderBackend::Gpu,
                    rt_backend: RayTracingBackend::ComputeBvh,
                    denoiser_mode: DenoiserMode::OidnDetail,
                    ..RtJobParams::default()
                },
            )
            .expect("OidnDetail render");
        assert_eq!(oidn_detail.denoiser_used, "oidn-detail");
        assert!(oidn_detail.denoise_ms > 0.0);
    }
    if caps.oidn_cpu_supported {
        let oidn_cpu = session
            .render(
                &mut prepared,
                &RtJobParams {
                    width: w,
                    height: h,
                    spp: 4,
                    max_bounces: 4,
                    seed: 9,
                    backend: RenderBackend::Gpu,
                    rt_backend: RayTracingBackend::ComputeBvh,
                    denoiser_mode: DenoiserMode::OidnCpu,
                    ..RtJobParams::default()
                },
            )
            .expect("OidnCpu render");
        assert_eq!(oidn_cpu.denoiser_used, "oidn-cpu");
        assert!(oidn_cpu.denoise_ms > 0.0);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persistent_render_session_warm_reuse_and_usd_backend_parity() {
    let dir = temp_dir("render_session_warm");
    let usda_path = dir.join("instanced_boxes.usda");
    let usd_text = r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1.0
)
def Xform "World" {
    def Camera "MainCam" {
        float focalLength = 35.0
        float horizontalAperture = 36.0
        double3 xformOp:translate = (0.0, 1.2, 4.2)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }
    def RectLight "Key" {
        color3f inputs:color = (1.0, 0.96, 0.92)
        float inputs:intensity = 10.0
        float inputs:width = 1.5
        float inputs:height = 1.5
        double3 xformOp:translate = (0.0, 2.5, 0.5)
        float3 xformOp:rotateXYZ = (90.0, 0.0, 0.0)
        uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
    }
    def Mesh "Floor" {
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(-3, 0, -3), (3, 0, -3), (3, 0, 3), (-3, 0, 3)]
    }
    def Mesh "BoxA" {
        int[] faceVertexCounts = [4, 4, 4, 4, 4, 4]
        int[] faceVertexIndices = [0,1,2,3, 4,7,6,5, 0,4,5,1, 1,5,6,2, 2,6,7,3, 3,7,4,0]
        point3f[] points = [(-0.4,0,-0.4),(0.4,0,-0.4),(0.4,0,0.4),(-0.4,0,0.4),(-0.4,0.8,-0.4),(0.4,0.8,-0.4),(0.4,0.8,0.4),(-0.4,0.8,0.4)]
        double3 xformOp:translate = (-0.9, 0.0, 0.0)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }
    def Mesh "BoxB" {
        int[] faceVertexCounts = [4, 4, 4, 4, 4, 4]
        int[] faceVertexIndices = [0,1,2,3, 4,7,6,5, 0,4,5,1, 1,5,6,2, 2,6,7,3, 3,7,4,0]
        point3f[] points = [(-0.4,0,-0.4),(0.4,0,-0.4),(0.4,0,0.4),(-0.4,0,0.4),(-0.4,0.8,-0.4),(0.4,0.8,-0.4),(0.4,0.8,0.4),(-0.4,0.8,0.4)]
        double3 xformOp:translate = (0.9, 0.0, 0.0)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }
}
"#;
    fs::write(&usda_path, usd_text).expect("write usda");

    let (mut scene_pr, dec_pr) = PreparedRtScene::load_usd_with_backend(
        &usda_path,
        &UsdLoadOptions::default(),
        Some(UsdBackendKind::PureRust),
    )
    .expect("load PureRust");
    assert_eq!(dec_pr.chosen, UsdBackendKind::PureRust);
    assert_eq!(scene_pr.bvh_prep_ms, 0.0, "scene prep must skip eager CPU BVH2");
    assert_eq!(
        scene_pr.prototype_count, 3,
        "BoxA+BoxB share 1 proto + 1 static Floor proto + 1 Key light quad proto"
    );
    assert_eq!(scene_pr.instance_count, 4, "Floor + BoxA + BoxB + Key light quad");

    let mut session = RenderSession::new();
    let job = RtJobParams {
        width: 280,
        height: 240,
        spp: 8,
        max_bounces: 4,
        seed: 7,
        backend: RenderBackend::Gpu,
        rt_backend: RayTracingBackend::Auto,
        denoise: true,
        denoiser_mode: DenoiserMode::Auto,
        ..RtJobParams::default()
    };
    let cold = session.render(&mut scene_pr, &job).expect("cold render");
    let warm = session.render(&mut scene_pr, &job).expect("warm render");
    assert_eq!(cold.output_sha256, warm.output_sha256);
    assert_eq!(warm.stage_timings.gpu_upload_ms, 0.0, "warm frame must skip GPU upload");
    assert_eq!(warm.stage_timings.bvh_prep_ms, 0.0, "warm frame must skip BVH prep");
    if cold.active_rt_backend == RayTracingBackend::HardwareRayQuery {
        assert_eq!(cold.stage_timings.bvh_prep_ms, 0.0, "HW RT must never build CPU BVH2");
        assert_eq!(cold.accel_stats.bvh_build_ms, 0.0);
        assert!(cold.accel_stats.blas_count < cold.accel_stats.instance_count);
    }

    if let Ok((mut scene_px, dec_px)) = PreparedRtScene::load_usd_with_backend(
        &usda_path,
        &UsdLoadOptions::default(),
        Some(UsdBackendKind::PixarNative),
    ) {
        assert_eq!(dec_px.chosen, UsdBackendKind::PixarNative);
        assert_eq!(scene_px.triangle_count, scene_pr.triangle_count);
        let px_out = session.render(&mut scene_px, &job).expect("PixarNative render");
        let (psnr_db, _rmse) = compare_display_rgba8(
            280,
            240,
            &cold.display_rgba8,
            &px_out.display_rgba8,
        )
        .unwrap();
        assert!(psnr_db > 45.0, "PureRust vs PixarNative PSNR too low: {psnr_db:.2} dB");
    }

    let _ = fs::remove_dir_all(&dir);
}
