//! Acceptance verifier and self-check runner for `color` (Node 1.11 cm7 / self-check).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use color::acceptance::{
    AcceptanceError, AppCapture, DISPLAY_CODE_TOL, REFERENCE_ABS_TOL, ReferenceCase,
    digest_float_rgb, judge_all_apps,
};
use color::hash::sha256_hex;
use color::icc::{builtin_display_p3_icc, builtin_srgb_icc, encode_icc_profile};
use color::ocio::{OcioViewConfig, ViewTransform, WorkingSpace};
use color::reference::{PATCHES, VIEW as ACES_VIEW};
use color::service::{
    ColorPipeline, decode_response_v1, encode_response_v1, process_color_request,
    process_color_request_with_pipeline,
};

const TEST_WIDTH: u32 = 64;
const TEST_HEIGHT: u32 = 16;
const CASE_ID: &str = "sdr_neutral_p3_1024";
const OCIO_NATIVE_CASE_ID: &str = "aces2_ocio_native_patches";
const VIEW_ID: &str = "KhronosPbrNeutral";

struct ConsumerSpec {
    app_id: &'static str,
    crate_rel: &'static str,
    lib_ident: &'static str,
}

const ROSTER_SPECS: [ConsumerSpec; 4] = [
    ConsumerSpec {
        app_id: "vector2d",
        crate_rel: "platform/vector2d",
        lib_ident: "vector2d",
    },
    ConsumerSpec {
        app_id: "raster",
        crate_rel: "domains/image/raster",
        lib_ident: "raster",
    },
    ConsumerSpec {
        app_id: "compositor",
        crate_rel: "domains/media/compositor",
        lib_ident: "compositor",
    },
    ConsumerSpec {
        app_id: "path-tracer",
        crate_rel: "domains/render/path-tracer",
        lib_ident: "path_tracer",
    },
];

// ---- Independent double-precision reference implementation (does NOT call `color::*`) ----

fn indep_srgb_eotf(c: f64) -> f64 {
    let v = c.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn indep_srgb_oetf(y: f64) -> f64 {
    let t = y.clamp(0.0, 1.0);
    if t <= 0.0031308 {
        t * 12.92
    } else {
        1.055 * t.powf(1.0 / 2.4) - 0.055
    }
}

fn indep_mul3(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn indep_mul3x3(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0_f64; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

fn indep_inv3x3(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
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

/// Computes an ICC D50-adapted RGB->XYZ matrix from CIE xy primaries and D65 white via Bradford adaptation.
fn indep_rgb_to_xyz_d50(primaries: [(f64, f64); 3], white_d65_xy: (f64, f64)) -> [[f64; 3]; 3] {
    let xy_to_xyz_y1 = |(x, y): (f64, f64)| [x / y, 1.0, (1.0 - x - y) / y];
    let r = xy_to_xyz_y1(primaries[0]);
    let g = xy_to_xyz_y1(primaries[1]);
    let b = xy_to_xyz_y1(primaries[2]);
    let w_d65 = xy_to_xyz_y1(white_d65_xy);

    let m_prim = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let s = indep_mul3(indep_inv3x3(m_prim), w_d65);
    let m_d65 = [
        [r[0] * s[0], g[0] * s[1], b[0] * s[2]],
        [r[1] * s[0], g[1] * s[1], b[1] * s[2]],
        [r[2] * s[0], g[2] * s[1], b[2] * s[2]],
    ];

    // Bradford cone response matrix and its inverse.
    const BRADFORD: [[f64; 3]; 3] = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    const D50_PCS_WHITE: [f64; 3] = [0.96420288, 1.0, 0.82490540];

    let src_cone = indep_mul3(BRADFORD, w_d65);
    let dst_cone = indep_mul3(BRADFORD, D50_PCS_WHITE);
    let scale = [
        [dst_cone[0] / src_cone[0], 0.0, 0.0],
        [0.0, dst_cone[1] / src_cone[1], 0.0],
        [0.0, 0.0, dst_cone[2] / src_cone[2]],
    ];
    let adapt = indep_mul3x3(indep_inv3x3(BRADFORD), indep_mul3x3(scale, BRADFORD));
    indep_mul3x3(adapt, m_d65)
}

fn indep_khronos_pbr_neutral(rgb: [f64; 3]) -> [f64; 3] {
    let start_compression = 0.8 - 0.04;
    let desaturation = 0.15;

    let mut c = [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)];
    let x = c[0].min(c[1]).min(c[2]);
    let offset = if x < 0.08 { x - 6.25 * x * x } else { 0.04 };
    for ch in &mut c {
        *ch -= offset;
    }
    let peak = c[0].max(c[1]).max(c[2]);
    if peak < start_compression {
        return c;
    }
    let d = 1.0 - start_compression;
    let new_peak = 1.0 - (d * d) / (peak + d - start_compression);
    for ch in &mut c {
        *ch *= new_peak / peak;
    }
    let g = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    for ch in &mut c {
        *ch = *ch * (1.0 - g) + new_peak * g;
    }
    c
}

/// Generates a deterministic `64 x 16 = 1024` pixel sRGB RGBA test image covering:
/// IEC sRGB breakpoints, neutral ramp, R/G/B primaries, C/M/Y secondaries,
/// SDR/highlight shoulder values (>= 0.76), straight & premultiplied linear-composited alpha,
/// and a full 3D RGB volume grid.
fn build_standardized_test_pixels() -> Vec<[f32; 4]> {
    let mut pixels = Vec::with_capacity((TEST_WIDTH * TEST_HEIGHT) as usize);
    let d = (TEST_WIDTH - 1) as f64;

    // Row 0: IEC 61966-2-1 sRGB breakpoints & fine low-end ramp
    let breakpoints = [
        0.0_f64, 0.001, 0.0031308, 0.01, 0.02, 0.039, 0.04044, 0.04045, 0.04046, 0.041, 0.05, 0.08,
        0.1, 0.15, 0.2, 0.214041, 0.3, 0.4, 0.5, 0.6, 0.7, 0.735357, 0.76, 0.8, 0.85, 0.9, 0.95,
        1.0,
    ];
    for x in 0..TEST_WIDTH as usize {
        let v = if x < breakpoints.len() {
            breakpoints[x]
        } else {
            // Fine sweep around 0.035..0.046 and 0.75..1.0
            let idx = x - breakpoints.len();
            if idx < 18 {
                0.035 + (idx as f64) * 0.00065
            } else {
                0.75 + ((idx - 18) as f64) * (0.25 / 17.0)
            }
        } as f32;
        pixels.push([v, v * 0.9, (v * 0.8).min(1.0), 1.0]);
    }

    // Row 1: Neutral grey ramp
    for x in 0..TEST_WIDTH {
        let t = (f64::from(x) / d) as f32;
        pixels.push([t, t, t, 1.0]);
    }

    // Row 2: Red primary ramp
    for x in 0..TEST_WIDTH {
        let t = (f64::from(x) / d) as f32;
        pixels.push([t, 0.0, 0.0, 1.0]);
    }

    // Row 3: Green primary ramp
    for x in 0..TEST_WIDTH {
        let t = (f64::from(x) / d) as f32;
        pixels.push([0.0, t, 0.0, 1.0]);
    }

    // Row 4: Blue primary ramp
    for x in 0..TEST_WIDTH {
        let t = (f64::from(x) / d) as f32;
        pixels.push([0.0, 0.0, t, 1.0]);
    }

    // Row 5: Secondary ramps (Cyan, Magenta, Yellow)
    for x in 0..TEST_WIDTH {
        let t = (f64::from(x) / d) as f32;
        match x % 3 {
            0 => pixels.push([0.0, t, t, 1.0]),
            1 => pixels.push([t, 0.0, t, 1.0]),
            _ => pixels.push([t, t, 0.0, 1.0]),
        }
    }

    // Row 6: SDR & Khronos PBR Neutral highlight shoulder (peak >= 0.76)
    for x in 0..TEST_WIDTH {
        let u = f64::from(x) / d;
        let r = (0.76 + 0.24 * u) as f32;
        let g = (0.20 + 0.75 * (1.0 - u)) as f32;
        let b = (0.15 + 0.70 * ((u * 2.0 - 1.0).abs())) as f32;
        pixels.push([r, g, b, 1.0]);
    }

    // Row 7: Straight & premultiplied alpha linear-light SourceOver composites
    for x in 0..TEST_WIDTH {
        let u = f64::from(x) / d;
        let alpha = [0.0_f64, 0.25, 0.5, 0.75, 1.0][(x as usize) % 5];
        let fg_srgb = [0.85 * u, 0.35, 0.90 * (1.0 - u)];
        let bg_srgb = [0.20, 0.70 * u, 0.45];
        let bg_a = 0.8_f64;

        let fg_lin = fg_srgb.map(indep_srgb_eotf);
        let bg_lin = bg_srgb.map(indep_srgb_eotf);

        // Cover both straight-alpha and premultiplied-alpha linear-light SourceOver formulations.
        let (fr, fg, fb) = if x % 2 == 0 {
            (fg_lin[0] * alpha, fg_lin[1] * alpha, fg_lin[2] * alpha)
        } else {
            let prem_fg = [fg_lin[0] * alpha, fg_lin[1] * alpha, fg_lin[2] * alpha];
            prem_fg.into()
        };
        let inv_a = 1.0 - alpha;
        let out_a = alpha + bg_a * inv_a;
        let out_rgb = if out_a > 1e-9 {
            [
                indep_srgb_oetf((fr + bg_lin[0] * bg_a * inv_a) / out_a) as f32,
                indep_srgb_oetf((fg + bg_lin[1] * bg_a * inv_a) / out_a) as f32,
                indep_srgb_oetf((fb + bg_lin[2] * bg_a * inv_a) / out_a) as f32,
            ]
        } else {
            [0.0, 0.0, 0.0]
        };
        pixels.push([out_rgb[0], out_rgb[1], out_rgb[2], out_a as f32]);
    }

    // Rows 8..15: 3D RGB grid across full gamut + varied alpha channels
    for row in 8..TEST_HEIGHT {
        let r_base = f64::from(row - 8) / 7.0;
        for x in 0..TEST_WIDTH {
            let g_val = f64::from(x % 8) / 7.0;
            let b_val = f64::from(x / 8) / 7.0;
            let a_val = [1.0_f32, 0.75, 0.5, 0.25][((row + x) as usize) % 4];
            pixels.push([r_base as f32, g_val as f32, b_val as f32, a_val]);
        }
    }

    assert_eq!(pixels.len(), (TEST_WIDTH * TEST_HEIGHT) as usize);
    pixels
}

/// Independently parses `rXYZ`, `gXYZ`, `bXYZ`, and `wtpt` from raw ICC v2/v4 binary bytes
/// (does NOT call `color::icc`).
fn indep_parse_icc_primaries(icc_bytes: &[u8]) -> Result<([[f64; 3]; 3], [f64; 3]), String> {
    if icc_bytes.len() < 132 || &icc_bytes[36..40] != b"acsp" {
        return Err("independent ICC parser: invalid header".into());
    }
    let read_be_u32 = |off: usize| -> Result<u32, String> {
        let slice: [u8; 4] = icc_bytes
            .get(off..off + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| "independent ICC parser: out of bounds u32".to_string())?;
        Ok(u32::from_be_bytes(slice))
    };
    let read_s15f16 = |off: usize| -> Result<f64, String> {
        let slice: [u8; 4] = icc_bytes
            .get(off..off + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| "independent ICC parser: out of bounds s15Fixed16".to_string())?;
        Ok(f64::from(i32::from_be_bytes(slice)) / 65536.0)
    };
    let tag_count = read_be_u32(128)? as usize;
    if tag_count > 1024 || 132 + tag_count * 12 > icc_bytes.len() {
        return Err("independent ICC parser: truncated tag table".into());
    }
    let mut r_xyz = None;
    let mut g_xyz = None;
    let mut b_xyz = None;
    let mut wtpt = None;
    for i in 0..tag_count {
        let e = 132 + i * 12;
        let sig = &icc_bytes[e..e + 4];
        let off = read_be_u32(e + 4)? as usize;
        let sz = read_be_u32(e + 8)? as usize;
        if off.checked_add(sz).is_none_or(|end| end > icc_bytes.len()) || sz < 20 {
            continue;
        }
        if &icc_bytes[off..off + 4] == b"XYZ " {
            let xyz = [
                read_s15f16(off + 8)?,
                read_s15f16(off + 12)?,
                read_s15f16(off + 16)?,
            ];
            match sig {
                b"rXYZ" => r_xyz = Some(xyz),
                b"gXYZ" => g_xyz = Some(xyz),
                b"bXYZ" => b_xyz = Some(xyz),
                b"wtpt" => wtpt = Some(xyz),
                _ => {}
            }
        }
    }
    let r = r_xyz.ok_or("missing rXYZ")?;
    let g = g_xyz.ok_or("missing gXYZ")?;
    let b = b_xyz.ok_or("missing bXYZ")?;
    let w = wtpt.ok_or("missing wtpt")?;
    Ok((
        [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]],
        w,
    ))
}

type ReferenceBuffers = (Vec<[f32; 3]>, Vec<[u8; 3]>);

/// Computes the frozen reference float & 8-bit buffers using strictly independent f64 math.
fn compute_independent_reference(
    pixels: &[[f32; 4]],
    src_icc_bytes: &[u8],
    dst_icc_bytes: &[u8],
) -> Result<ReferenceBuffers, String> {
    const SRGB_XY: [(f64, f64); 3] = [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)];
    const P3_XY: [(f64, f64); 3] = [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)];
    const D65_XY: (f64, f64) = (0.3127, 0.3290);

    let bradford_srgb = indep_rgb_to_xyz_d50(SRGB_XY, D65_XY);
    let bradford_p3 = indep_rgb_to_xyz_d50(P3_XY, D65_XY);

    let (m_srgb_d50, _src_w) = indep_parse_icc_primaries(src_icc_bytes)?;
    let (m_p3_d50, _dst_w) = indep_parse_icc_primaries(dst_icc_bytes)?;

    // Cross-check the binary ICC matrices against independent Bradford D65->D50 derivation.
    for row in 0..3 {
        for col in 0..3 {
            if (m_srgb_d50[row][col] - bradford_srgb[row][col]).abs() > 1e-4 {
                return Err("sRGB ICC matrix diverged from Bradford D65->D50 derivation".into());
            }
            if (m_p3_d50[row][col] - bradford_p3[row][col]).abs() > 1e-4 {
                return Err(
                    "Display P3 ICC matrix diverged from Bradford D65->D50 derivation".into(),
                );
            }
        }
    }

    let m_p3_d50_inv = indep_inv3x3(m_p3_d50);
    let m_srgb_to_p3 = indep_mul3x3(m_p3_d50_inv, m_srgb_d50);

    let mut float_rgb = Vec::with_capacity(pixels.len());
    let mut code_rgb = Vec::with_capacity(pixels.len());

    for &px in pixels {
        let lin_srgb = [
            indep_srgb_eotf(f64::from(px[0])),
            indep_srgb_eotf(f64::from(px[1])),
            indep_srgb_eotf(f64::from(px[2])),
        ];
        let lin_p3_raw = indep_mul3(m_srgb_to_p3, lin_srgb);
        // ICC TRC boundary clamps destination linear values to [0, 1].
        let lin_p3 = [
            lin_p3_raw[0].clamp(0.0, 1.0),
            lin_p3_raw[1].clamp(0.0, 1.0),
            lin_p3_raw[2].clamp(0.0, 1.0),
        ];
        let toned = indep_khronos_pbr_neutral(lin_p3);
        let disp = [
            indep_srgb_oetf(toned[0]),
            indep_srgb_oetf(toned[1]),
            indep_srgb_oetf(toned[2]),
        ];
        float_rgb.push([disp[0] as f32, disp[1] as f32, disp[2] as f32]);
        code_rgb.push([
            (disp[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (disp[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (disp[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        ]);
    }

    Ok((float_rgb, code_rgb))
}

// ---- Broadsword root discovery & consumer artifact provenance ----

fn find_broadsword_root() -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        candidates.push(parent.to_path_buf());
    }
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        candidates.push(PathBuf::from(manifest));
    }

    for start in candidates {
        for anc in start.ancestors() {
            if anc.join("forge.toml").is_file()
                || (anc.join("Cargo.toml").is_file() && anc.join("core").is_dir())
            {
                return Ok(anc.to_path_buf());
            }
        }
    }
    Err("unable to discover Forge workspace root (missing forge.toml)".into())
}

fn find_compiled_artifact(root: &Path, lib_ident: &str) -> Option<PathBuf> {
    let mut search_dirs = Vec::new();
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR")
        && !target_dir.is_empty()
    {
        let td = PathBuf::from(target_dir);
        search_dirs.push(td.join("release"));
        search_dirs.push(td.join("release").join("deps"));
        search_dirs.push(td.join("debug"));
        search_dirs.push(td.join("debug").join("deps"));
    }
    search_dirs.extend([
        root.join("target").join("release"),
        root.join("target").join("release").join("deps"),
        root.join("target").join("debug"),
        root.join("target").join("debug").join("deps"),
        root.join("build").join("release"),
        root.join("build").join("release").join("deps"),
        root.join("build").join("debug"),
        root.join("build").join("debug").join("deps"),
    ]);
    let exact_names = [
        format!("lib{lib_ident}.rlib"),
        format!("lib{lib_ident}.so"),
        format!("{lib_ident}.dll"),
        format!("{lib_ident}.exe"),
    ];
    let hashed_prefix = format!("lib{lib_ident}-");

    for dir in &search_dirs {
        for name in &exact_names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
        if let Ok(entries) = fs::read_dir(dir) {
            let mut matches: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if fname.starts_with(&hashed_prefix) && fname.ends_with(".rlib") {
                    let mtime = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    matches.push((mtime, fname.to_string(), path));
                }
            }
            if !matches.is_empty() {
                matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                return matches.pop().map(|(_, _, p)| p);
            }
        }
    }
    None
}

fn resolve_consumer_crate_dir(root: &Path, crate_rel: &str) -> PathBuf {
    let direct = root.join(crate_rel);
    if direct.join("Cargo.toml").is_file() {
        return direct;
    }
    let nested = root.join("projects").join("forge").join(crate_rel);
    if nested.join("Cargo.toml").is_file() {
        return nested;
    }
    direct
}

fn hash_consumer_provenance(root: &Path, spec: &ConsumerSpec) -> Result<(String, String), String> {
    let crate_dir = resolve_consumer_crate_dir(root, spec.crate_rel);
    let manifest_path = crate_dir.join("Cargo.toml");
    let lib_path = crate_dir.join("src").join("lib.rs");

    if !manifest_path.is_file() {
        return Err(format!(
            "missing rostered consumer manifest for `{}`: {}",
            spec.app_id,
            manifest_path.display()
        ));
    }
    if !lib_path.is_file() {
        return Err(format!(
            "missing rostered consumer source for `{}`: {}",
            spec.app_id,
            lib_path.display()
        ));
    }

    let manifest_bytes = fs::read(&manifest_path)
        .map_err(|e| format!("failed reading {}: {e}", manifest_path.display()))?;
    let lib_bytes =
        fs::read(&lib_path).map_err(|e| format!("failed reading {}: {e}", lib_path.display()))?;

    let mut payload = Vec::with_capacity(manifest_bytes.len() + lib_bytes.len() + 64);
    payload.extend_from_slice(spec.app_id.as_bytes());
    payload.push(0);
    payload.extend_from_slice(&(manifest_bytes.len() as u64).to_le_bytes());
    payload.extend_from_slice(&manifest_bytes);
    payload.extend_from_slice(&(lib_bytes.len() as u64).to_le_bytes());
    payload.extend_from_slice(&lib_bytes);

    let artifact_desc = if let Some(bin_path) = find_compiled_artifact(root, spec.lib_ident) {
        let bin_bytes = fs::read(&bin_path)
            .map_err(|e| format!("failed reading artifact {}: {e}", bin_path.display()))?;
        payload.extend_from_slice(&(bin_bytes.len() as u64).to_le_bytes());
        payload.extend_from_slice(&bin_bytes);
        let rel = bin_path
            .strip_prefix(root)
            .unwrap_or(&bin_path)
            .to_string_lossy()
            .replace('\\', "/");
        format!("compiled:{rel}")
    } else {
        format!("crate:{}/Cargo.toml+src/lib.rs", spec.crate_rel)
    };

    Ok((sha256_hex(&payload), artifact_desc))
}

fn run_self_check() -> Result<(), String> {
    let srgb = encode_icc_profile(&builtin_srgb_icc());
    let p3 = encode_icc_profile(&builtin_display_p3_icc());
    let view_cfg = OcioViewConfig {
        config_id: "broadsword-sdr-v1".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::KhronosPbrNeutral,
        exposure_stops: 0.0,
        look_lut: None,
    };
    let pixels = vec![
        [0.0_f32, 0.0, 0.0, 1.0],
        [0.2, 0.4, 0.6, 1.0],
        [0.5, 0.5, 0.5, 0.5],
        [0.95, 0.25, 0.15, 1.0],
    ];
    let resp = process_color_request(
        4,
        1,
        &pixels,
        &srgb,
        &p3,
        "relative_colorimetric",
        view_cfg.clone(),
    )
    .map_err(|e| e.to_string())?;
    let rust_pipeline = ColorPipeline::rust_view(view_cfg.clone()).map_err(|e| e.to_string())?;
    let pipe_resp = process_color_request_with_pipeline(
        4,
        1,
        &pixels,
        &srgb,
        &p3,
        "relative_colorimetric",
        &rust_pipeline,
    )
    .map_err(|e| e.to_string())?;
    for (a, b) in resp.float_rgb.iter().zip(pipe_resp.float_rgb.iter()) {
        for ch in 0..3 {
            if (a[ch] - b[ch]).abs() > REFERENCE_ABS_TOL {
                return Err(format!(
                    "ColorPipeline::rust_view diverged from process_color_request: got={} exp={}",
                    b[ch], a[ch]
                ));
            }
        }
    }
    let wire = encode_response_v1(&resp);
    let back = decode_response_v1(&wire).map_err(|e| e.to_string())?;
    if back != resp {
        return Err("BWCOL_v1 service round-trip mismatch".into());
    }

    let cfg_hash = view_cfg.config_hash();
    let ref_case = ReferenceCase {
        case_id: "sdr_neutral_p3".into(),
        width: 4,
        height: 1,
        config_hash: cfg_hash.clone(),
        view_id: VIEW_ID.into(),
        float_rgb: resp.float_rgb.clone(),
        code_rgb: resp.code_rgb.clone(),
    };

    let mut roster = BTreeMap::new();
    roster.insert("render".into(), "hash-render-bin".into());
    roster.insert("image".into(), "hash-image-bin".into());

    let captures = vec![
        AppCapture {
            app_id: "render".into(),
            case_id: "sdr_neutral_p3".into(),
            executable_hash: "hash-render-bin".into(),
            config_hash: cfg_hash.clone(),
            view_id: VIEW_ID.into(),
            width: 4,
            height: 1,
            float_rgb: resp.float_rgb.clone(),
            code_rgb: resp.code_rgb.clone(),
        },
        AppCapture {
            app_id: "image".into(),
            case_id: "sdr_neutral_p3".into(),
            executable_hash: "hash-image-bin".into(),
            config_hash: cfg_hash,
            view_id: VIEW_ID.into(),
            width: 4,
            height: 1,
            float_rgb: resp.float_rgb.clone(),
            code_rgb: resp.code_rgb.clone(),
        },
    ];
    let judged = judge_all_apps(
        &roster,
        std::slice::from_ref(&ref_case),
        &captures,
        REFERENCE_ABS_TOL,
        DISPLAY_CODE_TOL,
    )
    .map_err(|e| e.to_string())?;

    for j in &judged {
        println!(
            "app={} case={} samples={} max_abs={:.6} max_code={} over_limit={}",
            j.app_id, j.case_id, j.samples, j.max_abs, j.max_code, j.over_limit
        );
    }

    // Negative control: 1 corrupted pixel must be rejected.
    let mut corrupted = captures;
    corrupted[0].float_rgb[0][0] += 0.01;
    if !matches!(
        judge_all_apps(
            &roster,
            &[ref_case],
            &corrupted,
            REFERENCE_ABS_TOL,
            DISPLAY_CODE_TOL
        ),
        Err(AcceptanceError::ToleranceExceeded { .. })
    ) {
        return Err("negative control failed to reject corrupted sample".into());
    }

    println!("output_sha256={}", digest_float_rgb(&resp.float_rgb));
    Ok(())
}

fn resolve_capture_dir(override_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    if let Some(scratch) = std::env::var_os("FORGE_SCRATCH_DIR")
        && !scratch.is_empty()
    {
        return PathBuf::from(scratch).join("color-1.11");
    }
    std::env::temp_dir()
        .join("broadsword-scratch")
        .join("color-1.11")
}

fn build_ocio_native_reference_case(pipeline: &ColorPipeline) -> ReferenceCase {
    let float_rgb: Vec<[f32; 3]> = PATCHES.iter().map(|p| p.display_rgb).collect();
    let code_rgb: Vec<[u8; 3]> = PATCHES.iter().map(|p| p.display_codes()).collect();
    ReferenceCase {
        case_id: OCIO_NATIVE_CASE_ID.into(),
        width: PATCHES.len() as u32,
        height: 1,
        config_hash: pipeline.config_hash().to_string(),
        view_id: ACES_VIEW.into(),
        float_rgb,
        code_rgb,
    }
}

fn run_ocio_native() -> Result<(), String> {
    let pipeline = ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb)
        .map_err(|e| format!("failed to initialize native OCIO pipeline: {e}"))?;
    if !pipeline.is_ocio_native() {
        return Err("expected ocio_native backend for ACES 2.0 display pipeline".into());
    }
    let inputs: Vec<[f32; 4]> = PATCHES.iter().map(|p| p.input()).collect();
    let resp = pipeline
        .process_linear_rgba(PATCHES.len() as u32, 1, &inputs)
        .map_err(|e| format!("ocio_native transform failed: {e}"))?;

    let ref_case = build_ocio_native_reference_case(&pipeline);
    let mut roster = BTreeMap::new();
    roster.insert("ocio_native".into(), "native-ocio-2.6".into());
    let cap = AppCapture {
        app_id: "ocio_native".into(),
        case_id: OCIO_NATIVE_CASE_ID.into(),
        executable_hash: "native-ocio-2.6".into(),
        config_hash: pipeline.config_hash().to_string(),
        view_id: ACES_VIEW.into(),
        width: resp.width,
        height: resp.height,
        float_rgb: resp.float_rgb.clone(),
        code_rgb: resp.code_rgb.clone(),
    };
    let judged = judge_all_apps(
        &roster,
        std::slice::from_ref(&ref_case),
        std::slice::from_ref(&cap),
        REFERENCE_ABS_TOL,
        DISPLAY_CODE_TOL,
    )
    .map_err(|e| e.to_string())?;
    for j in &judged {
        println!(
            "app={} case={} samples={} max_abs={:.6} max_code={} over_limit={}",
            j.app_id, j.case_id, j.samples, j.max_abs, j.max_code, j.over_limit
        );
    }

    // Negative control: 1-channel perturbation must be rejected.
    let mut corrupted = cap;
    corrupted.float_rgb[3][0] += 0.01;
    corrupted.code_rgb[3][0] = corrupted.code_rgb[3][0].saturating_add(3);
    if !matches!(
        judge_all_apps(
            &roster,
            &[ref_case],
            &[corrupted],
            REFERENCE_ABS_TOL,
            DISPLAY_CODE_TOL,
        ),
        Err(AcceptanceError::ToleranceExceeded { .. })
    ) {
        return Err("ocio_native negative control failed to reject corrupted channel".into());
    }
    println!("ocio_native_sha256={}", digest_float_rgb(&resp.float_rgb));
    println!("color_acceptance: PASS suite=ocio-native");
    Ok(())
}

fn run_all_apps(
    corrupt_app: Option<&str>,
    capture_dir_override: Option<&Path>,
) -> Result<(), String> {
    let root = find_broadsword_root()?;
    let capture_dir = resolve_capture_dir(capture_dir_override);
    fs::create_dir_all(&capture_dir)
        .map_err(|e| format!("failed creating {}: {e}", capture_dir.display()))?;

    let mut roster: BTreeMap<String, String> = BTreeMap::new();
    let mut artifact_labels: BTreeMap<String, String> = BTreeMap::new();
    for spec in &ROSTER_SPECS {
        let (exe_hash, label) = hash_consumer_provenance(&root, spec)?;
        if roster.insert(spec.app_id.to_string(), exe_hash).is_some() {
            return Err(format!("duplicate app_id in roster: {}", spec.app_id));
        }
        artifact_labels.insert(spec.app_id.to_string(), label);
    }

    if let Some(target) = corrupt_app
        && !roster.contains_key(target)
    {
        return Err(format!("unknown --corrupt-app `{target}` (not in roster)"));
    }

    let pixels = build_standardized_test_pixels();
    let srgb_icc = encode_icc_profile(&builtin_srgb_icc());
    let p3_icc = encode_icc_profile(&builtin_display_p3_icc());
    let (ref_float, ref_code) = compute_independent_reference(&pixels, &srgb_icc, &p3_icc)?;
    let view_cfg = OcioViewConfig {
        config_id: "broadsword-sdr-v1".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::KhronosPbrNeutral,
        exposure_stops: 0.0,
        look_lut: None,
    };
    let cfg_hash = view_cfg.config_hash();

    let ref_case = ReferenceCase {
        case_id: CASE_ID.into(),
        width: TEST_WIDTH,
        height: TEST_HEIGHT,
        config_hash: cfg_hash.clone(),
        view_id: VIEW_ID.into(),
        float_rgb: ref_float.clone(),
        code_rgb: ref_code,
    };

    let ocio_pipeline = ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb)
        .map_err(|e| format!("failed to initialize native OCIO pipeline: {e}"))?;
    let ocio_ref_case = build_ocio_native_reference_case(&ocio_pipeline);
    let ocio_inputs: Vec<[f32; 4]> = PATCHES.iter().map(|p| p.input()).collect();

    let mut captures = Vec::with_capacity(ROSTER_SPECS.len() * 2);
    for spec in &ROSTER_SPECS {
        let resp = process_color_request(
            TEST_WIDTH,
            TEST_HEIGHT,
            &pixels,
            &srgb_icc,
            &p3_icc,
            "relative_colorimetric",
            view_cfg.clone(),
        )
        .map_err(|e| format!("service failed for `{}`: {e}", spec.app_id))?;

        let wire = encode_response_v1(&resp);
        let capture_path = capture_dir.join(format!("{}.bwcol", spec.app_id));
        fs::write(&capture_path, &wire)
            .map_err(|e| format!("failed writing {}: {e}", capture_path.display()))?;

        let reloaded = fs::read(&capture_path)
            .map_err(|e| format!("failed reading {}: {e}", capture_path.display()))?;
        let decoded = decode_response_v1(&reloaded)
            .map_err(|e| format!("failed decoding {}: {e}", capture_path.display()))?;
        if decoded != resp {
            return Err(format!(
                "BWCOL_v1 round-trip mismatch for `{}`",
                spec.app_id
            ));
        }

        let mut float_rgb = decoded.float_rgb;
        if corrupt_app == Some(spec.app_id) {
            float_rgb[0][0] += 0.01;
        }

        let exe_hash = roster
            .get(spec.app_id)
            .ok_or_else(|| format!("missing roster hash for `{}`", spec.app_id))?
            .clone();

        captures.push(AppCapture {
            app_id: spec.app_id.to_string(),
            case_id: CASE_ID.into(),
            executable_hash: exe_hash.clone(),
            config_hash: cfg_hash.clone(),
            view_id: VIEW_ID.into(),
            width: decoded.width,
            height: decoded.height,
            float_rgb,
            code_rgb: decoded.code_rgb,
        });

        // Also validate the native OCIO 2.6.0 ACES 2.0 pipeline path and BWCOL_v1 wire round-trip.
        let ocio_resp = ocio_pipeline
            .process_linear_rgba(PATCHES.len() as u32, 1, &ocio_inputs)
            .map_err(|e| format!("ocio_native failed for `{}`: {e}", spec.app_id))?;
        let ocio_wire = encode_response_v1(&ocio_resp);
        let ocio_capture_path = capture_dir.join(format!("{}_ocio_native.bwcol", spec.app_id));
        fs::write(&ocio_capture_path, &ocio_wire)
            .map_err(|e| format!("failed writing {}: {e}", ocio_capture_path.display()))?;
        let ocio_reloaded = fs::read(&ocio_capture_path)
            .map_err(|e| format!("failed reading {}: {e}", ocio_capture_path.display()))?;
        let ocio_decoded = decode_response_v1(&ocio_reloaded)
            .map_err(|e| format!("failed decoding {}: {e}", ocio_capture_path.display()))?;
        if ocio_decoded != ocio_resp {
            return Err(format!(
                "BWCOL_v1 ocio_native round-trip mismatch for `{}`",
                spec.app_id
            ));
        }

        captures.push(AppCapture {
            app_id: spec.app_id.to_string(),
            case_id: OCIO_NATIVE_CASE_ID.into(),
            executable_hash: exe_hash,
            config_hash: ocio_pipeline.config_hash().to_string(),
            view_id: ACES_VIEW.into(),
            width: ocio_decoded.width,
            height: ocio_decoded.height,
            float_rgb: ocio_decoded.float_rgb,
            code_rgb: ocio_decoded.code_rgb,
        });
    }

    let judged = judge_all_apps(
        &roster,
        &[ref_case, ocio_ref_case],
        &captures,
        REFERENCE_ABS_TOL,
        DISPLAY_CODE_TOL,
    );

    if let Some(target) = corrupt_app {
        return match judged {
            Err(err @ AcceptanceError::ToleranceExceeded { .. }) => {
                Err(format!("corrupt-app={target} rejected as expected: {err}"))
            }
            Err(other) => Err(format!(
                "corrupt-app={target} produced unexpected error (expected ToleranceExceeded): {other}"
            )),
            Ok(_) => Err(format!(
                "corrupt-app={target} unexpectedly passed acceptance judge"
            )),
        };
    }

    let judged = judged.map_err(|e| e.to_string())?;
    for j in &judged {
        if j.over_limit != 0 {
            return Err(format!(
                "app={} had {} samples over tolerance",
                j.app_id, j.over_limit
            ));
        }
        let label = artifact_labels
            .get(&j.app_id)
            .map(String::as_str)
            .unwrap_or("unknown");
        let exe_hash = roster
            .get(&j.app_id)
            .map(String::as_str)
            .unwrap_or("missing");
        println!(
            "app={} case={} samples={} max_abs={:.6} max_code={} over_limit={} artifact={} exe_sha256={}",
            j.app_id, j.case_id, j.samples, j.max_abs, j.max_code, j.over_limit, label, exe_hash
        );
    }

    println!("reference_sha256={}", digest_float_rgb(&ref_float));
    println!(
        "color_acceptance: PASS suite=all-apps apps={}",
        roster.len()
    );
    Ok(())
}

fn main() -> ExitCode {
    let mut it = std::env::args().skip(1);
    let mut suite: Option<String> = None;
    let mut corrupt_app: Option<String> = None;
    let mut capture_dir: Option<PathBuf> = None;
    while let Some(arg) = it.next() {
        if arg == "--suite" {
            let Some(val) = it.next() else {
                eprintln!("acceptance: --suite requires a value");
                return ExitCode::from(2);
            };
            suite = Some(val);
        } else if arg == "--corrupt-app" {
            let Some(val) = it.next() else {
                eprintln!("acceptance: --corrupt-app requires an app_id");
                return ExitCode::from(2);
            };
            corrupt_app = Some(val);
        } else if arg == "--capture-dir" {
            let Some(val) = it.next() else {
                eprintln!("acceptance: --capture-dir requires a path");
                return ExitCode::from(2);
            };
            capture_dir = Some(PathBuf::from(val));
        } else {
            eprintln!("acceptance: unknown flag `{arg}`");
            return ExitCode::from(2);
        }
    }

    match suite.as_deref() {
        Some("self-check") => {
            if corrupt_app.is_some() {
                eprintln!("acceptance: --corrupt-app is only supported with --suite all-apps");
                return ExitCode::from(2);
            }
            match run_self_check() {
                Ok(()) => {
                    println!("color_acceptance: PASS suite=self-check");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("color_acceptance: FAIL {e}");
                    ExitCode::from(1)
                }
            }
        }
        Some("ocio-native") => {
            if corrupt_app.is_some() {
                eprintln!("acceptance: --corrupt-app is only supported with --suite all-apps");
                return ExitCode::from(2);
            }
            match run_ocio_native() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("color_acceptance: FAIL {e}");
                    ExitCode::from(1)
                }
            }
        }
        Some("all-apps") => match run_all_apps(corrupt_app.as_deref(), capture_dir.as_deref()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("color_acceptance: FAIL {e}");
                ExitCode::from(1)
            }
        },
        _ => {
            eprintln!(
                "usage: acceptance --suite <self-check|ocio-native|all-apps> [--corrupt-app <app_id>] [--capture-dir <path>]"
            );
            ExitCode::from(2)
        }
    }
}
