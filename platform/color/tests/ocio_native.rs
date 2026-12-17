use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use color::boundary::BoundaryError;
use color::ocio::Lut3D;
use color::ocio_native::{
    BUILTIN_CG_CONFIG_V5, BUILTIN_STUDIO_CONFIG_V5, ExposureContrastParams, ExposureContrastStyle,
    LutDomain, LutInterpolation, OcioConfig, OcioNativeError, OcioStaticCpuProcessor,
    TransformDirection, ocio_version, ocio_version_hex, resolve_ocio_bin_dir,
};

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "broadsword_color_ocio_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn assert_send_sync<T: Send + Sync>() {}

#[cfg(windows)]
fn current_rss_bytes() -> Option<usize> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct ProcessMemoryCounters {
        cb: u32,
        PageFaultCount: u32,
        PeakWorkingSetSize: usize,
        WorkingSetSize: usize,
        QuotaPeakPagedPoolUsage: usize,
        QuotaPagedPoolUsage: usize,
        QuotaPeakNonPagedPoolUsage: usize,
        QuotaNonPagedPoolUsage: usize,
        PagefileUsage: usize,
        PeakPagefileUsage: usize,
    }

    #[link(name = "psapi")]
    unsafe extern "system" {
        fn GetProcessMemoryInfo(
            Process: isize,
            ppsmemCounters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
    }

    let mut pmc = std::mem::MaybeUninit::<ProcessMemoryCounters>::zeroed();
    let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `pmc` matches `PROCESS_MEMORY_COUNTERS`.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), pmc.as_mut_ptr(), cb) };
    if ok != 0 {
        // SAFETY: `GetProcessMemoryInfo` succeeded and initialized `pmc`.
        let pmc = unsafe { pmc.assume_init() };
        Some(pmc.WorkingSetSize)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn current_rss_bytes() -> Option<usize> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: usize = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

// ---- Independent analytical f64 RGB->XYZ & Bradford chromatic adaptation ----

fn inv3x3(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    let inv = 1.0 / det;
    [
        [
            c00 * inv,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv,
        ],
        [
            c01 * inv,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv,
        ],
        [
            c02 * inv,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv,
        ],
    ]
}

fn mul3x3(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0_f64; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

fn mul3(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn xy_to_xyz(xy: (f64, f64)) -> [f64; 3] {
    [xy.0 / xy.1, 1.0, (1.0 - xy.0 - xy.1) / xy.1]
}

fn rgb_to_xyz_matrix(primaries: [(f64, f64); 3], white_xy: (f64, f64)) -> [[f64; 3]; 3] {
    let r = xy_to_xyz(primaries[0]);
    let g = xy_to_xyz(primaries[1]);
    let b = xy_to_xyz(primaries[2]);
    let w = xy_to_xyz(white_xy);
    let m = [
        [r[0], g[0], b[0]],
        [r[1], g[1], b[1]],
        [r[2], g[2], b[2]],
    ];
    let s = mul3(inv3x3(m), w);
    [
        [r[0] * s[0], g[0] * s[1], b[0] * s[2]],
        [r[1] * s[0], g[1] * s[1], b[1] * s[2]],
        [r[2] * s[0], g[2] * s[1], b[2] * s[2]],
    ]
}

fn bradford_adapt(src_white_xy: (f64, f64), dst_white_xy: (f64, f64)) -> [[f64; 3]; 3] {
    const BRADFORD: [[f64; 3]; 3] = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let src_cone = mul3(BRADFORD, xy_to_xyz(src_white_xy));
    let dst_cone = mul3(BRADFORD, xy_to_xyz(dst_white_xy));
    let scale = [
        [dst_cone[0] / src_cone[0], 0.0, 0.0],
        [0.0, dst_cone[1] / src_cone[1], 0.0],
        [0.0, 0.0, dst_cone[2] / src_cone[2]],
    ];
    mul3x3(inv3x3(BRADFORD), mul3x3(scale, BRADFORD))
}

fn analytical_rgb_transform_matrix(
    src_prim: [(f64, f64); 3],
    src_white: (f64, f64),
    dst_prim: [(f64, f64); 3],
    dst_white: (f64, f64),
) -> [[f64; 3]; 3] {
    let m_src = rgb_to_xyz_matrix(src_prim, src_white);
    let m_dst_inv = inv3x3(rgb_to_xyz_matrix(dst_prim, dst_white));
    if (src_white.0 - dst_white.0).abs() < 1e-12 && (src_white.1 - dst_white.1).abs() < 1e-12 {
        mul3x3(m_dst_inv, m_src)
    } else {
        let adapt = bradford_adapt(src_white, dst_white);
        mul3x3(m_dst_inv, mul3x3(adapt, m_src))
    }
}

fn build_test_grid_16x16x16() -> Vec<[f32; 4]> {
    let mut pixels = Vec::with_capacity(16 * 16 * 16);
    for r in 0..16 {
        for g in 0..16 {
            for b in 0..16 {
                // Span [-0.1, 4.0] so negative/HDR scene-referred values are tested alongside [0, 1].
                let fr = -0.1 + (r as f32 / 15.0) * 4.1;
                let fg = -0.1 + (g as f32 / 15.0) * 4.1;
                let fb = -0.1 + (b as f32 / 15.0) * 4.1;
                pixels.push([fr, fg, fb, 0.75]);
            }
        }
    }
    pixels
}

fn error_metrics(got: &[[f32; 4]], expected: &[[f64; 3]]) -> (f64, f64) {
    assert_eq!(got.len(), expected.len());
    let mut max_abs = 0.0_f64;
    let mut sq_sum = 0.0_f64;
    let mut count = 0_usize;
    for (g, e) in got.iter().zip(expected.iter()) {
        assert!((g[3] - 0.75).abs() < 1e-6, "alpha channel was unexpectedly modified: {}", g[3]);
        for ch in 0..3 {
            let err = (f64::from(g[ch]) - e[ch]).abs();
            if err > max_abs {
                max_abs = err;
            }
            sq_sum += err * err;
            count += 1;
        }
    }
    let rms = (sq_sum / count as f64).sqrt();
    (max_abs, rms)
}

fn parse_ctf_matrices(ctf_xml: &str) -> Vec<[[f64; 3]; 3]> {
    let mut matrices = Vec::new();
    let mut rest = ctf_xml;
    while let Some(start) = rest.find("<Array dim=\"3 3 3\">") {
        let after = &rest[start + "<Array dim=\"3 3 3\">".len()..];
        let end = after.find("</Array>").expect("closing </Array> in CTF");
        let nums: Vec<f64> = after[..end]
            .split_whitespace()
            .map(|tok| tok.parse::<f64>().expect("float in CTF matrix"))
            .collect();
        assert_eq!(nums.len(), 9, "expected 9 floats in 3x3 CTF matrix");
        matrices.push([
            [nums[0], nums[1], nums[2]],
            [nums[3], nums[4], nums[5]],
            [nums[6], nums[7], nums[8]],
        ]);
        rest = &after[end + "</Array>".len()..];
    }
    matrices
}

#[cfg(target_os = "linux")]
fn expected_linux_bridge(lib_dir: &Path) -> PathBuf {
    std::env::var("FORGE_OCIO_BRIDGE_DIR")
        .ok()
        .filter(|dir| !dir.is_empty())
        .map(|dir| {
            let locator =
                foundation::native::NativeLocator::discover(Path::new(env!("CARGO_MANIFEST_DIR")))
                    .unwrap();
            foundation::native::resolve_under_root(locator.root(), "FORGE_OCIO_BRIDGE_DIR", &dir)
                .unwrap()
        })
        .unwrap_or_else(|| lib_dir.ancestors().nth(2).unwrap().join("bridges/opencolorio"))
        .join("libocio_c_bridge.so")
}

#[cfg(target_os = "linux")]
#[test]
fn linux_maps_the_selected_ocio_runtime_and_bridge() {
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let lib_dir = color::ocio_native::loaded_bin_dir().unwrap();
    let runtime = lib_dir
        .join("libOpenColorIO.so.2.6")
        .canonicalize()
        .or_else(|_| lib_dir.join("libOpenColorIO.so").canonicalize())
        .unwrap();
    let bridge = expected_linux_bridge(lib_dir).canonicalize().unwrap();
    let maps = fs::read("/proc/self/maps").unwrap();
    // Each library has several mapped segments. Keep full paths, including spaces.
    let paths: BTreeSet<_> = maps
        .split(|&byte| byte == b'\n')
        .filter_map(|line| {
            let start = line.iter().position(|&b| b == b'/')?;
            Some(Path::new(OsStr::from_bytes(&line[start..])))
        })
        .collect();
    assert!(paths.contains(bridge.as_path()), "missing mapping for {}", bridge.display());
    // The relocation test requires this pass signal because --exact can succeed with zero tests.
    println!("Mapped {}", bridge.display());
    let runtimes: Vec<_> = paths
        .into_iter()
        .filter(|path| {
            path.file_name().is_some_and(|name| name.as_bytes().starts_with(b"libOpenColorIO"))
        })
        .collect();
    assert_eq!(runtimes, [runtime.as_path()], "expected only the selected OCIO runtime");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_default_bridge_follows_relocated_native_root() {
    let tmp = TempTestDir::new("relocated");
    let native = tmp.path.join("shared/native");
    let sdk = native.join("opencolorio-2.6.0/lib");
    let bridges = native.join("bridges/opencolorio");
    fs::create_dir_all(&sdk).unwrap();
    fs::create_dir_all(&bridges).unwrap();
    let source = resolve_ocio_bin_dir().unwrap();
    let soname = "libOpenColorIO.so.2.6";
    let runtime = source.join(soname);
    let runtime = if runtime.is_file() {
        runtime
    } else {
        source.join("libOpenColorIO.so")
    };
    fs::copy(runtime, sdk.join(soname)).unwrap();
    fs::copy(expected_linux_bridge(&source), bridges.join("libocio_c_bridge.so")).unwrap();

    // Each process gets a fresh loader cache and an independent environment.
    for root in [&native, &tmp.path] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "linux_maps_the_selected_ocio_runtime_and_bridge", "--nocapture"])
            .env_remove("FORGE_OCIO_DIR")
            .env_remove("BROADSWORD_OCIO_DIR")
            .env_remove("FORGE_OCIO_BRIDGE_DIR")
            .env("FORGE_NATIVE_ROOT", root)
            .output()
            .unwrap();
        let expected = bridges.join("libocio_c_bridge.so").canonicalize().unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains(&format!("Mapped {}", expected.display())),
            "failed to load OCIO under {}: {output:?}",
            root.display()
        );
    }
}

#[test]
fn ocio_native_version_and_builtin_configs() {
    assert_send_sync::<OcioStaticCpuProcessor>();

    let ver = ocio_version().expect("OpenColorIO and ocio_c_bridge must load");
    let hex = ocio_version_hex().unwrap();
    println!("OCIO runtime version={ver} hex=0x{hex:08x}");
    assert!(ver.starts_with("2.6."), "expected OCIO 2.6.x, got {ver}");
    assert_eq!(hex >> 16, 0x0206);

    for uri in [BUILTIN_STUDIO_CONFIG_V5, BUILTIN_CG_CONFIG_V5] {
        let cfg = OcioConfig::from_builtin(uri).expect("load built-in OCIO v2.6 config");
        cfg.validate().expect("built-in OCIO config must validate");
        let cache_id = cfg.cache_id().unwrap();
        let spaces = cfg.color_spaces().unwrap();
        let displays = cfg.displays().unwrap();
        let def_disp = cfg.default_display().unwrap();
        let def_view = cfg.default_view(&def_disp).unwrap();
        println!(
            "config={uri} cache_id={cache_id} color_spaces={} displays={displays:?} default=({def_disp}, {def_view})",
            spaces.len()
        );
        assert!(spaces.iter().any(|s| s == "ACEScg"), "missing ACEScg in {uri}");
        assert!(spaces.iter().any(|s| s == "ACES2065-1"), "missing ACES2065-1 in {uri}");
        assert!(
            spaces.iter().any(|s| s == "Linear Rec.709 (sRGB)"),
            "missing Linear Rec.709 (sRGB) in {uri}"
        );
        assert!(displays.iter().any(|d| d == "sRGB - Display"));
        assert!(displays.iter().any(|d| d == "Display P3 - Display"));

        let srgb_views = cfg.views("sRGB - Display").unwrap();
        let p3_views = cfg.views("Display P3 - Display").unwrap();
        println!("  sRGB - Display views={srgb_views:?}");
        println!("  Display P3 - Display views={p3_views:?}");
        assert!(
            srgb_views
                .iter()
                .any(|v| v == "ACES 2.0 - SDR 100 nits (Rec.709)"),
            "missing ACES 2.0 - SDR 100 nits (Rec.709) view"
        );
        assert!(
            p3_views
                .iter()
                .any(|v| v == "ACES 2.0 - SDR 100 nits (P3 D65)"),
            "missing ACES 2.0 - SDR 100 nits (P3 D65) view"
        );
    }
}

#[test]
fn ocio_native_aces_display_view_and_spaces() {
    let cfg = OcioConfig::from_builtin(BUILTIN_STUDIO_CONFIG_V5).unwrap();
    let srgb_view = "ACES 2.0 - SDR 100 nits (Rec.709)";
    let p3_view = "ACES 2.0 - SDR 100 nits (P3 D65)";

    let dv_acescg_srgb = cfg
        .processor_display_view("ACEScg", "sRGB - Display", srgb_view, TransformDirection::Forward)
        .unwrap()
        .default_cpu_processor()
        .unwrap();
    let dv_ap0_srgb = cfg
        .processor_display_view(
            "ACES2065-1",
            "sRGB - Display",
            srgb_view,
            TransformDirection::Forward,
        )
        .unwrap()
        .default_cpu_processor()
        .unwrap();
    let dv_rec709_srgb = cfg
        .processor_display_view(
            "Linear Rec.709 (sRGB)",
            "sRGB - Display",
            srgb_view,
            TransformDirection::Forward,
        )
        .unwrap()
        .default_cpu_processor()
        .unwrap();
    let dv_acescg_p3 = cfg
        .processor_display_view(
            "ACEScg",
            "Display P3 - Display",
            p3_view,
            TransformDirection::Forward,
        )
        .unwrap()
        .default_cpu_processor()
        .unwrap();

    // Convert Linear Rec.709 (sRGB) -> ACEScg and ACES2065-1 first, then apply each DisplayView;
    // all three pipelines represent the same physical stimulus and must agree!
    let rec709_samples = [
        [0.18_f32, 0.18, 0.18, 1.0],
        [0.80, 0.25, 0.10, 0.5],
        [0.05, 0.45, 0.70, 0.25],
        [2.50, 1.20, 0.60, 1.0],
    ];
    let mut buf_rec709 = rec709_samples.to_vec();
    dv_rec709_srgb.apply_rgba_f32(4, 1, &mut buf_rec709).unwrap();

    let mut buf_acescg = rec709_samples.to_vec();
    cfg.processor_colorspace("Linear Rec.709 (sRGB)", "ACEScg")
        .unwrap()
        .default_cpu_processor()
        .unwrap()
        .apply_rgba_f32(4, 1, &mut buf_acescg)
        .unwrap();
    dv_acescg_srgb.apply_rgba_f32(4, 1, &mut buf_acescg).unwrap();

    let mut buf_ap0 = rec709_samples.to_vec();
    cfg.processor_colorspace("Linear Rec.709 (sRGB)", "ACES2065-1")
        .unwrap()
        .default_cpu_processor()
        .unwrap()
        .apply_rgba_f32(4, 1, &mut buf_ap0)
        .unwrap();
    dv_ap0_srgb.apply_rgba_f32(4, 1, &mut buf_ap0).unwrap();

    for i in 0..rec709_samples.len() {
        for ch in 0..3 {
            assert!(
                (buf_rec709[i][ch] - buf_acescg[i][ch]).abs() < 2e-4,
                "Rec709 vs ACEScg DisplayView mismatch px={i} ch={ch}: {} vs {}",
                buf_rec709[i][ch],
                buf_acescg[i][ch]
            );
            assert!(
                (buf_rec709[i][ch] - buf_ap0[i][ch]).abs() < 2e-4,
                "Rec709 vs ACES2065-1 DisplayView mismatch px={i} ch={ch}: {} vs {}",
                buf_rec709[i][ch],
                buf_ap0[i][ch]
            );
        }
        assert!((buf_rec709[i][3] - rec709_samples[i][3]).abs() < 1e-6);
    }

    // Compare Display P3 - Display vs sRGB - Display on saturated red & neutral grey.
    let mut red_srgb = [[0.8_f32, 0.05, 0.05, 1.0], [0.18, 0.18, 0.18, 1.0]];
    let mut red_p3 = red_srgb;
    dv_acescg_srgb.apply_rgba_f32(2, 1, &mut red_srgb).unwrap();
    dv_acescg_p3.apply_rgba_f32(2, 1, &mut red_p3).unwrap();
    assert!(
        (red_p3[1][0] - red_p3[1][1]).abs() < 5e-4 && (red_p3[1][1] - red_p3[1][2]).abs() < 5e-4,
        "neutral ACEScg 0.18 not neutral on Display P3: {:?}",
        red_p3[1]
    );
    assert!(
        (red_srgb[0][0] - red_p3[0][0]).abs() > 0.02,
        "sRGB vs Display P3 red unexpectedly identical: srgb={:?} p3={:?}",
        red_srgb[0],
        red_p3[0]
    );

    // RGB 3-channel packed buffer matches RGBA 4-channel output.
    let mut rgb3 = [[0.18_f32, 0.18, 0.18], [0.8, 0.25, 0.1]];
    let mut rgba4 = [[0.18_f32, 0.18, 0.18, 0.42], [0.8, 0.25, 0.1, 0.99]];
    dv_acescg_srgb.apply_rgb_f32(2, 1, &mut rgb3).unwrap();
    dv_acescg_srgb.apply_rgba_f32(2, 1, &mut rgba4).unwrap();
    for i in 0..2 {
        for ch in 0..3 {
            assert!((rgb3[i][ch] - rgba4[i][ch]).abs() < 1e-6);
        }
    }

    // Inverse DisplayViewTransform round-trips an in-gamut display value back to scene-linear.
    let inv_dv = cfg
        .processor_display_view("ACEScg", "sRGB - Display", srgb_view, TransformDirection::Inverse)
        .unwrap()
        .default_cpu_processor()
        .unwrap();
    let mut round = [[0.18_f32, 0.25, 0.12, 1.0]];
    let orig = round[0];
    dv_acescg_srgb.apply_rgba_f32(1, 1, &mut round).unwrap();
    inv_dv.apply_rgba_f32(1, 1, &mut round).unwrap();
    for ch in 0..3 {
        assert!(
            (round[0][ch] - orig[ch]).abs() < 2e-3,
            "DisplayView round-trip ch={ch}: got={} orig={}",
            round[0][ch],
            orig[ch]
        );
    }
}

#[test]
fn ocio_native_file_transform_cube_lut_and_exposure_contrast() {
    let tmp = TempTestDir::new("lut_and_ec");
    let cube_rel = "look_test.cube";
    let cube_path = tmp.path.join(cube_rel);

    // Build a smooth non-linear 9x9x9 3D LUT and verify OCIO FileTransform matches Lut3D::sample_trilinear.
    let n = 9_usize;
    let mut cube_text = format!("TITLE \"Broadsword Test LUT\"\nLUT_3D_SIZE {n}\n");
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let rf = r as f64 / (n - 1) as f64;
                let gf = g as f64 / (n - 1) as f64;
                let bf = b as f64 / (n - 1) as f64;
                let out_r = (0.85 * rf + 0.10 * gf).powf(0.9);
                let out_g = (0.90 * gf + 0.05 * bf).powf(1.05);
                let out_b = (0.88 * bf + 0.08 * rf).powf(0.95);
                cube_text.push_str(&format!("{out_r:.7} {out_g:.7} {out_b:.7}\n"));
            }
        }
    }
    fs::write(&cube_path, &cube_text).unwrap();
    let rust_lut = Lut3D::parse_cube(&cube_text).unwrap();

    let raw_cfg = OcioConfig::create_raw().unwrap();
    let lut_cpu = raw_cfg
        .processor_relative_file_transform(
            &tmp.path,
            cube_rel,
            None,
            LutInterpolation::Linear,
            TransformDirection::Forward,
        )
        .unwrap()
        .default_cpu_processor()
        .unwrap()
        .into_static()
        .unwrap();

    let probes = [
        [0.0_f32, 0.0, 0.0, 1.0],
        [0.18, 0.42, 0.77, 0.5],
        [0.91, 0.23, 0.64, 1.0],
        [1.0, 1.0, 1.0, 1.0],
    ];
    let mut ocio_out = probes.to_vec();
    lut_cpu.apply_rgba_f32(4, 1, &mut ocio_out).unwrap();
    for (i, px) in probes.iter().enumerate() {
        let ref_rgb = rust_lut.sample_trilinear([f64::from(px[0]), f64::from(px[1]), f64::from(px[2])]);
        for ch in 0..3 {
            let err = (f64::from(ocio_out[i][ch]) - ref_rgb[ch]).abs();
            assert!(err < 1e-5, "FileTransform vs Lut3D mismatch px={i} ch={ch}: err={err}");
        }
    }

    // Static ExposureContrastTransform (+2.0 stops => 4.0x in linear style).
    let ec_static = raw_cfg
        .processor_exposure_contrast(ExposureContrastParams {
            style: ExposureContrastStyle::Linear,
            exposure: 2.0,
            ..ExposureContrastParams::default()
        })
        .unwrap()
        .default_cpu_processor()
        .unwrap();
    assert!(!ec_static.is_dynamic().unwrap());
    let ec_static = ec_static.into_static().unwrap();
    let mut ec_buf = [[0.18_f32, 0.25, 0.5, 0.8]];
    ec_static.apply_rgba_f32(1, 1, &mut ec_buf).unwrap();
    assert!((ec_buf[0][0] - 0.72).abs() < 1e-5);
    assert!((ec_buf[0][1] - 1.00).abs() < 1e-5);
    assert!((ec_buf[0][2] - 2.00).abs() < 1e-5);
    assert!((ec_buf[0][3] - 0.80).abs() < 1e-6);

    // Dynamic ExposureContrastTransform: !Send + !Sync enforced; into_static() MUST reject!
    let mut ec_dyn = raw_cfg
        .processor_exposure_contrast(ExposureContrastParams {
            style: ExposureContrastStyle::Linear,
            exposure: 0.0,
            exposure_dynamic: true,
            ..ExposureContrastParams::default()
        })
        .unwrap()
        .default_cpu_processor()
        .unwrap();
    assert!(ec_dyn.is_dynamic().unwrap());

    ec_dyn.set_dynamic_exposure(-1.0).unwrap();
    let mut dyn_buf = [[0.8_f32, 0.4, 0.2, 1.0]];
    ec_dyn.apply_rgba_f32(1, 1, &mut dyn_buf).unwrap();
    assert!((dyn_buf[0][0] - 0.4).abs() < 1e-5);
    assert!((dyn_buf[0][1] - 0.2).abs() < 1e-5);
    assert!((dyn_buf[0][2] - 0.1).abs() < 1e-5);

    assert!(matches!(
        ec_dyn.into_static(),
        Err(OcioNativeError::DynamicProcessorNotThreadSafe)
    ));
}

#[test]
fn ocio_native_oracle_crosscheck_cli_and_analytical_f64() {
    // SMPTE ST 2065-1 AP0, ACEScg AP1, and Rec.709 / sRGB primaries + white points.
    const AP0_PRIM: [(f64, f64); 3] = [(0.7347, 0.2653), (0.0000, 1.0000), (0.0001, -0.0770)];
    const AP1_PRIM: [(f64, f64); 3] = [(0.713, 0.293), (0.165, 0.830), (0.128, 0.044)];
    const REC709_PRIM: [(f64, f64); 3] = [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)];
    const D60_ACES: (f64, f64) = (0.32168, 0.33767);
    const D65_709: (f64, f64) = (0.3127, 0.3290);

    let cfg = OcioConfig::from_builtin(BUILTIN_STUDIO_CONFIG_V5).unwrap();
    let grid = build_test_grid_16x16x16();

    let cases: [(&str, &str, [[f64; 3]; 3]); 3] = [
        (
            "ACEScg",
            "Linear Rec.709 (sRGB)",
            analytical_rgb_transform_matrix(AP1_PRIM, D60_ACES, REC709_PRIM, D65_709),
        ),
        (
            "ACES2065-1",
            "ACEScg",
            analytical_rgb_transform_matrix(AP0_PRIM, D60_ACES, AP1_PRIM, D60_ACES),
        ),
        (
            "Linear Rec.709 (sRGB)",
            "ACEScg",
            analytical_rgb_transform_matrix(REC709_PRIM, D65_709, AP1_PRIM, D60_ACES),
        ),
    ];

    for (src, dst, m) in cases {
        let cpu = cfg
            .processor_colorspace(src, dst)
            .unwrap()
            .default_cpu_processor()
            .unwrap()
            .into_static()
            .unwrap();
        let mut got = grid.clone();
        cpu.apply_rgba_f32(64, 64, &mut got).unwrap();

        let expected: Vec<[f64; 3]> = grid
            .iter()
            .map(|px| mul3(m, [f64::from(px[0]), f64::from(px[1]), f64::from(px[2])]))
            .collect();
        let (max_abs_err, rms_err) = error_metrics(&got, &expected);
        println!(
            "ANALYTICAL ORACLE {src} -> {dst}: pixels={} max_abs_err={max_abs_err:.3e} rms_err={rms_err:.3e}",
            grid.len()
        );
        assert!(
            max_abs_err < 1e-5 && rms_err < 1e-6,
            "analytical error exceeded for {src}->{dst}: max={max_abs_err} rms={rms_err}"
        );

        // Both interpolators reproduce a linear color transform. Offset the
        // 16^3 probes from the 17^3 lattice and use the same independent f64
        // oracle to catch axis swaps, clamping and incorrect domain mapping.
        let domain = LutDomain::Linear {
            min: [-0.25; 3],
            max: [4.25; 3],
        };
        let lut = cpu.bake_lut3d(17, domain).unwrap();
        for tetrahedral in [false, true] {
            let mut sampled = grid.clone();
            for px in &mut sampled {
                let rgb = [px[0], px[1], px[2]];
                let result = if tetrahedral {
                    lut.sample_tetrahedral(rgb)
                } else {
                    lut.sample_trilinear(rgb)
                };
                px[..3].copy_from_slice(&result);
            }
            let (max, rms) = error_metrics(&sampled, &expected);
            println!("LUT {src}->{dst} tetrahedral={tetrahedral} max={max:.3e} rms={rms:.3e}");
            assert!(
                max < 1e-5 && rms < 1e-6,
                "LUT error for {src}->{dst} tetrahedral={tetrahedral}: max={max} rms={rms}"
            );
        }
    }

    // Use the tools from the same SDK as the loaded OCIO runtime.
    let bin_dir = resolve_ocio_bin_dir().unwrap();
    #[cfg(target_os = "linux")]
    let bin_dir = bin_dir.with_file_name("bin");
    let ocioconvert = bin_dir.join(if cfg!(windows) { "ocioconvert.exe" } else { "ocioconvert" });
    if ocioconvert.is_file() {
        let probe = Command::new(&ocioconvert)
            .arg("--help")
            .env("PATH", &bin_dir)
            .output()
            .expect("spawn ocioconvert");
        println!(
            "ocioconvert probe: status={:?} code={:?}",
            probe.status,
            probe.status.code()
        );
    }

    // Export OCIO's ProcessList (.ctf) matrices for ACEScg -> Linear Rec.709 (sRGB).
    let ociowrite = bin_dir.join(if cfg!(windows) { "ociowrite.exe" } else { "ociowrite" });
    assert!(ociowrite.is_file(), "expected ociowrite at {}", ociowrite.display());
    let tmp = TempTestDir::new("ociowrite_oracle");
    let ctf_path = tmp.path.join("acescg_to_rec709.ctf");
    let out = Command::new(&ociowrite)
        .args(["--colorspaces", "ACEScg", "Linear Rec.709 (sRGB)", "--file"])
        .arg(&ctf_path)
        .env("OCIO", BUILTIN_STUDIO_CONFIG_V5)
        .env("PATH", &bin_dir)
        .output()
        .expect("run ociowrite");
    assert!(
        out.status.success(),
        "ociowrite failed ({:?}): stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let ctf_xml = fs::read_to_string(&ctf_path).unwrap();
    let mats = parse_ctf_matrices(&ctf_xml);
    assert!(
        !mats.is_empty(),
        "expected Matrix elements in ociowrite CTF output:\n{ctf_xml}"
    );
    let combined = mats.into_iter().fold(
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        |acc, m| mul3x3(m, acc),
    );

    let cpu = cfg
        .processor_colorspace("ACEScg", "Linear Rec.709 (sRGB)")
        .unwrap()
        .default_cpu_processor()
        .unwrap();
    let mut got = grid.clone();
    cpu.apply_rgba_f32(64, 64, &mut got).unwrap();
    let oracle_expected: Vec<[f64; 3]> = grid
        .iter()
        .map(|px| mul3(combined, [f64::from(px[0]), f64::from(px[1]), f64::from(px[2])]))
        .collect();
    let (max_abs_err, rms_err) = error_metrics(&got, &oracle_expected);
    println!(
        "CLI ORACLE (ociowrite CTF) ACEScg -> Linear Rec.709 (sRGB): max_abs_err={max_abs_err:.3e} rms_err={rms_err:.3e}"
    );
    assert!(
        max_abs_err < 2e-6 && rms_err < 5e-7,
        "bridge diverged from ociowrite CTF oracle: max={max_abs_err} rms={rms_err}"
    );
}

#[test]
fn ocio_native_benchmark_4k_throughput_and_rss() {
    const W: u32 = 3840;
    const H: u32 = 2160;
    const PIXELS: usize = (W as usize) * (H as usize);
    const PASSES: usize = 3;

    let rss_before = current_rss_bytes();
    let cfg = OcioConfig::from_builtin(BUILTIN_STUDIO_CONFIG_V5).unwrap();
    let proc_dv = cfg
        .processor_display_view(
            "ACEScg",
            "sRGB - Display",
            "ACES 2.0 - SDR 100 nits (Rec.709)",
            TransformDirection::Forward,
        )
        .unwrap()
        .default_cpu_processor()
        .unwrap()
        .into_static()
        .unwrap();
    let proc_cs = cfg
        .processor_colorspace("ACEScg", "Linear Rec.709 (sRGB)")
        .unwrap()
        .default_cpu_processor()
        .unwrap()
        .into_static()
        .unwrap();
    let rss_after_init = current_rss_bytes();

    let mut base_img = Vec::with_capacity(PIXELS);
    for i in 0..PIXELS {
        let u = (i % 1024) as f32 / 1023.0;
        let v = ((i / 1024) % 512) as f32 / 511.0;
        base_img.push([0.05 + u * 2.5, 0.03 + v * 1.8, 0.02 + (1.0 - u) * 1.2, 1.0]);
    }

    // 1. Matrix colorspace transform benchmark (ACEScg -> Linear Rec.709 (sRGB)).
    let mut cs_single = base_img.clone();
    proc_cs.apply_rgba_f32(W, H, &mut cs_single).unwrap(); // warmup
    let t0 = Instant::now();
    for _ in 0..PASSES {
        cs_single.copy_from_slice(&base_img);
        proc_cs.apply_rgba_f32(W, H, &mut cs_single).unwrap();
    }
    let cs_single_secs = t0.elapsed().as_secs_f64();
    let cs_single_mpix_s = ((PIXELS * PASSES) as f64 / 1e6) / cs_single_secs;

    // 2. ACES 2.0 DisplayView benchmark (single-threaded vs multi-threaded OcioStaticCpuProcessor).
    let mut dv_single = base_img.clone();
    proc_dv.apply_rgba_f32(W, H, &mut dv_single).unwrap(); // warmup
    let t1 = Instant::now();
    for _ in 0..PASSES {
        dv_single.copy_from_slice(&base_img);
        proc_dv.apply_rgba_f32(W, H, &mut dv_single).unwrap();
    }
    let dv_single_secs = t1.elapsed().as_secs_f64();
    let dv_single_mpix_s = ((PIXELS * PASSES) as f64 / 1e6) / dv_single_secs;

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(4, 8);
    let proc_dv_arc = Arc::new(proc_dv);
    let mut dv_multi = base_img.clone();
    let rows_per_chunk = (H as usize).div_ceil(threads);

    let t2 = Instant::now();
    for _ in 0..PASSES {
        dv_multi.copy_from_slice(&base_img);
        std::thread::scope(|scope| {
            let mut remaining = dv_multi.as_mut_slice();
            let mut row_start = 0_u32;
            while !remaining.is_empty() {
                let rows = (rows_per_chunk as u32).min(H - row_start);
                let elems = (rows as usize) * (W as usize);
                let (chunk, rest) = remaining.split_at_mut(elems);
                remaining = rest;
                row_start += rows;
                let proc_ref = Arc::clone(&proc_dv_arc);
                scope.spawn(move || {
                    proc_ref.apply_rgba_f32(W, rows, chunk).unwrap();
                });
            }
        });
    }
    let dv_multi_secs = t2.elapsed().as_secs_f64();
    let dv_multi_mpix_s = ((PIXELS * PASSES) as f64 / 1e6) / dv_multi_secs;
    let rss_after_4k = current_rss_bytes();

    // Multi-threaded output must be bit-for-bit identical to single-threaded output.
    assert_eq!(dv_single, dv_multi);
    assert!(threads >= 4);

    println!(
        "BENCH 4K (3840x2160 = {:.2} MPix, {PASSES} passes): \
         ACEScg->LinRec709 1T={cs_single_mpix_s:.2} MPix/s ({cs_single_secs:.3}s); \
         ACES2_DisplayView 1T={dv_single_mpix_s:.2} MPix/s ({dv_single_secs:.3}s), \
         {threads}T={dv_multi_mpix_s:.2} MPix/s ({dv_multi_secs:.3}s, speedup={:.2}x)",
        PIXELS as f64 / 1e6,
        dv_multi_mpix_s / dv_single_mpix_s
    );
    if let (Some(b), Some(i), Some(a)) = (rss_before, rss_after_init, rss_after_4k) {
        println!(
            "RSS: before={:.2} MiB, after_ocio_init={:.2} MiB (+{:.2} MiB), peak_with_4k={:.2} MiB",
            b as f64 / (1024.0 * 1024.0),
            i as f64 / (1024.0 * 1024.0),
            i.saturating_sub(b) as f64 / (1024.0 * 1024.0),
            a as f64 / (1024.0 * 1024.0),
        );
    }
}

#[test]
fn ocio_native_error_paths_and_boundary_safety() {
    let tmp = TempTestDir::new("errors");

    // 1. Missing config file -> OcioNativeError::MissingFile (caught OCIO::ExceptionMissingFile).
    let missing_cfg = tmp.path.join("does_not_exist.ocio");
    assert!(matches!(
        OcioConfig::from_file(&missing_cfg),
        Err(OcioNativeError::MissingFile(_))
    ));

    // 2. Malformed YAML config file -> OcioNativeError::Ocio (caught OCIO::Exception).
    let bad_cfg = tmp.path.join("malformed.ocio");
    fs::write(&bad_cfg, "ocio_profile_version: 2\nnot_valid_yaml: [unclosed\n").unwrap();
    assert!(matches!(
        OcioConfig::from_file(&bad_cfg),
        Err(OcioNativeError::Ocio(_))
    ));

    // 3. Invalid built-in config URI -> OcioNativeError::Ocio.
    assert!(matches!(
        OcioConfig::from_builtin("ocio://definitely-not-a-valid-builtin-config"),
        Err(OcioNativeError::Ocio(_))
    ));

    // 4. Path traversal & UNC paths rejected before touching OCIO.
    assert!(matches!(
        OcioConfig::from_file(Path::new("../escape.ocio")),
        Err(OcioNativeError::Boundary(BoundaryError::UnsafePath(_)))
    ));
    assert!(matches!(
        OcioConfig::from_file(Path::new(r"\\server\share\evil.ocio")),
        Err(OcioNativeError::Boundary(BoundaryError::UnsafePath(_)))
    ));
    assert!(matches!(
        OcioConfig::from_relative_file(&tmp.path, "sub/../evil.ocio"),
        Err(OcioNativeError::Boundary(BoundaryError::UnsafePath(_)))
    ));

    // 5. Invalid color space / display / view / missing LUT file.
    let cfg = OcioConfig::from_builtin(BUILTIN_CG_CONFIG_V5).unwrap();
    assert!(matches!(
        cfg.processor_colorspace("NoSuchColorSpace", "ACEScg"),
        Err(OcioNativeError::Ocio(_))
    ));
    assert!(matches!(
        cfg.processor_display_view(
            "ACEScg",
            "NoSuchDisplay",
            "ACES 2.0 - SDR 100 nits (Rec.709)",
            TransformDirection::Forward
        ),
        Err(OcioNativeError::Ocio(_))
    ));
    assert!(matches!(
        cfg.processor_file_transform(
            &tmp.path.join("missing.cube"),
            None,
            LutInterpolation::Linear,
            TransformDirection::Forward
        ),
        Err(OcioNativeError::MissingFile(_))
    ));

    // 6. Buffer dimension mismatch & zero-dimension boundary errors.
    let cpu = cfg
        .processor_colorspace("ACEScg", "Linear Rec.709 (sRGB)")
        .unwrap()
        .default_cpu_processor()
        .unwrap();
    let mut one_px = [[0.5_f32, 0.5, 0.5, 1.0]];
    assert!(matches!(
        cpu.apply_rgba_f32(0, 1, &mut one_px),
        Err(OcioNativeError::Boundary(BoundaryError::InvalidDimensions(_)))
    ));
    assert!(matches!(
        cpu.apply_rgba_f32(2, 2, &mut one_px),
        Err(OcioNativeError::Boundary(BoundaryError::InvalidDimensions(_)))
    ));
}
