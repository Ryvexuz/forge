use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mediaio::exr::decode_exr;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use path_tracer::color_pipeline::compare_display_rgba8;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "studio_render_dcc_cli_{}_{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn cli_usd_gpu_and_cpu_ocio_aces2_exr_png_and_json_report() {
    let dir = TempDir::new("usd_cli");
    let usda = dir.path().join("mini_studio.usda");
    let usda_text = r#"#usda 1.0
(
    defaultPrim = "Stage"
    upAxis = "Y"
    metersPerUnit = 1.0
)

def Xform "Stage"
{
    def Camera "Cam"
    {
        float focalLength = 42.0
        float horizontalAperture = 36.0
        float verticalAperture = 24.0
        float fStop = 4.0
        float focusDistance = 3.2
        double3 xformOp:translate = (0, 1.0, 3.2)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }

    def RectLight "Softbox"
    {
        float width = 2.0
        float height = 1.5
        color3f inputs:color = (1.0, 0.96, 0.90)
        float inputs:intensity = 12.0
        double3 xformOp:translate = (0.0, 2.8, 1.5)
        float3 xformOp:rotateXYZ = (-65, 0, 0)
        uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
    }

    def Material "Ceramic"
    {
        token outputs:surface.connect = </Stage/Ceramic/PBR.outputs:surface>
        def Shader "PBR"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (0.76, 0.34, 0.24)
            float inputs:metallic = 0.0
            float inputs:roughness = 0.28
            token outputs:surface
        }
    }

    def Mesh "QuadFloor"
    {
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(-3, 0, 3), (3, 0, 3), (3, 0, -3), (-3, 0, -3)]
    }

    def Mesh "Box" (
        prepend apiSchemas = ["MaterialBindingAPI"]
    )
    {
        rel material:binding = </Stage/Ceramic>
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
            (-0.5, 0.0, 0.5), (0.5, 0.0, 0.5), (0.5, 1.0, 0.5), (-0.5, 1.0, 0.5),
            (-0.5, 0.0, -0.5), (0.5, 0.0, -0.5), (0.5, 1.0, -0.5), (-0.5, 1.0, -0.5)
        ]
    }
}
"#;
    fs::write(&usda, usda_text).expect("write usda");

    let gpu_png = dir.path().join("gpu.png");
    let gpu_exr = dir.path().join("gpu.exr");
    let gpu_json = dir.path().join("gpu_report.json");
    let cpu_png = dir.path().join("cpu.png");
    let cpu_json = dir.path().join("cpu_report.json");

    let bin = env!("CARGO_BIN_EXE_studio_render");
    let gpu_status = Command::new(bin)
        .args([
            "--usd",
            usda.to_str().unwrap(),
            "--out",
            gpu_png.to_str().unwrap(),
            "--exr",
            gpu_exr.to_str().unwrap(),
            "--json-report",
            gpu_json.to_str().unwrap(),
            "--width",
            "80",
            "--height",
            "60",
            "--spp",
            "8",
            "--backend",
            "gpu",
            "--color-pipeline",
            "ocio-aces2",
            "--focal-mm",
            "40",
            "--fstop",
            "2.8",
            "--focus-dist",
            "3.2",
            "--seed",
            "101",
        ])
        .status()
        .expect("run studio-render GPU");
    assert!(gpu_status.success(), "studio-render GPU failed: {gpu_status}");

    let cpu_status = Command::new(bin)
        .args([
            "--usd",
            usda.to_str().unwrap(),
            "--out",
            cpu_png.to_str().unwrap(),
            "--json-report",
            cpu_json.to_str().unwrap(),
            "--width",
            "80",
            "--height",
            "60",
            "--spp",
            "8",
            "--backend",
            "cpu",
            "--color-pipeline",
            "ocio-aces2",
            "--focal-mm",
            "40",
            "--fstop",
            "2.8",
            "--focus-dist",
            "3.2",
            "--seed",
            "101",
        ])
        .status()
        .expect("run studio-render CPU");
    assert!(cpu_status.success(), "studio-render CPU failed: {cpu_status}");

    let g_png = decode_png(&fs::read(&gpu_png).unwrap(), &DecodeLimits::standard_4k()).unwrap();
    let c_png = decode_png(&fs::read(&cpu_png).unwrap(), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((g_png.width, g_png.height, g_png.channels), (80, 60, 4));
    assert_eq!((c_png.width, c_png.height, c_png.channels), (80, 60, 4));

    let (psnr_db, rgba8_rmse) =
        compare_display_rgba8(80, 60, &g_png.data, &c_png.data).expect("PSNR");
    assert!(
        psnr_db > 30.0,
        "CLI USD GPU vs CPU PSNR too low: {psnr_db:.2} dB (rmse={rgba8_rmse})"
    );

    let g_exr = decode_exr(&fs::read(&gpu_exr).unwrap(), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((g_exr.display_window.width, g_exr.display_window.height), (80, 60));

    let rep = fs::read_to_string(&gpu_json).expect("read GPU json report");
    for key in [
        "\"backend\": \"gpu\"",
        "\"color_pipeline\": \"ocio-aces2\"",
        "\"triangles\":",
        "\"rays\":",
        "\"mrays_per_sec\":",
        "\"wall_ms\":",
        "\"peak_rss_mib\":",
        "\"output_sha256\":",
        "\"camera_count\":",
        "\"light_count\":",
        "\"focal_length_mm\": 40.000",
        "\"f_stop\": 2.800",
        "\"focus_distance_m\": 3.2000",
    ] {
        assert!(rep.contains(key), "missing `{key}` in JSON report:\n{rep}");
    }
}
