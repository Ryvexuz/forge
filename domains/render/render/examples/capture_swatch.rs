//! Captures Node 2.5 linear HDR swatch frames via `Renderer::render_pbr_hdr`
//! for Node 3.5 path-tracer material parity verification.
//!
//! Writes `<case>.meta.txt` (`capture_v1`) and `<case>.f64rgb` (raw LE f64 RGB)
//! into `<broadsword_root>/scratch/path-tracer/realtime_25_captures/`.

use render::{
    AntiAlias, Camera, Coverage, ImageLight, Mat4, Mesh, PbrLight, PbrMaterial, PbrObject,
    PbrScene, Renderer, Vec3,
};
use std::env;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

const WIDTH: usize = 24;
const HEIGHT: usize = 24;

struct SwatchSpec {
    case_id: &'static str,
    base_color: [f32; 3],
    metallic: f32,
    roughness: f32,
}

const SWATCHES: [SwatchSpec; 3] = [
    SwatchSpec {
        case_id: "swatch-mid",
        base_color: [0.72, 0.54, 0.36],
        metallic: 0.40,
        roughness: 0.35,
    },
    SwatchSpec {
        case_id: "swatch-diffuse",
        base_color: [0.65, 0.25, 0.20],
        metallic: 0.0,
        roughness: 0.80,
    },
    SwatchSpec {
        case_id: "swatch-near-black",
        base_color: [0.04, 0.04, 0.04],
        metallic: 0.0,
        roughness: 0.90,
    },
];

fn main() {
    let mut out_override: Option<PathBuf> = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                let p = args.next().unwrap_or_else(|| fail("--out requires a directory argument"));
                out_override = Some(PathBuf::from(p));
            }
            other => fail(&format!("unknown argument `{other}`")),
        }
    }

    let out_dir = match out_override {
        Some(dir) => dir,
        None => discover_capture_dir().unwrap_or_else(|e| fail(&e)),
    };
    fs::create_dir_all(&out_dir)
        .unwrap_or_else(|e| fail(&format!("create_dir_all {}: {e}", out_dir.display())));

    let mesh = swatch_quad_mesh();
    let cam = Camera {
        position: Vec3::new(0.0, 0.0, 2.6),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 36.0_f32.to_radians(),
        aspect: WIDTH as f32 / HEIGHT as f32,
        near: 0.1,
        far: 100.0,
        move_speed: 0.0,
        turn_speed: 0.0,
    };
    let light = PbrLight {
        to_light: Vec3::new(0.35, 0.65, 1.0).normalize_recip(),
        color: [3.0, 3.0, 3.0],
    };
    let image = ImageLight::constant([0.18, 0.18, 0.18]);
    let mut renderer = Renderer::new();

    for spec in &SWATCHES {
        let material = PbrMaterial {
            base_color: spec.base_color,
            alpha: 1.0,
            metallic: spec.metallic,
            roughness: spec.roughness,
            emissive: [0.0; 3],
            base_color_tex: None,
            metallic_roughness_tex: None,
            double_sided: false,
            coverage: Coverage::Opaque,
        };
        let objects = [PbrObject {
            mesh: &mesh,
            model: Mat4::IDENTITY,
            material,
            casts_shadow: false,
        }];
        let scene = PbrScene {
            objects: &objects,
            light,
            shadow: None,
            pcf_radius: 0,
            image: image.clone(),
            background_srgb: 0,
            exposure: 1.0,
            aa: AntiAlias::None,
        };

        // Shift screen vertices by (-0.5, -0.5) so fill_triangle at (x, y) samples pixel centers.
        let hdr = renderer
            .render_pbr_hdr(WIDTH, HEIGHT, &cam, &scene, [-0.5, -0.5])
            .unwrap_or_else(|e| fail(&format!("render_pbr_hdr {}: {e}", spec.case_id)));

        if hdr.width != WIDTH || hdr.height != HEIGHT || hdr.radiance.len() != WIDTH * HEIGHT {
            fail(&format!("unexpected HDR dimensions for {}", spec.case_id));
        }

        let mut payload = Vec::with_capacity(hdr.radiance.len() * 24);
        for (idx, (&rgb, &covered)) in hdr.radiance.iter().zip(&hdr.covered).enumerate() {
            if !covered {
                fail(&format!("{} pixel {idx} was uncovered", spec.case_id));
            }
            for ch in rgb {
                let v = f64::from(ch);
                if !v.is_finite() {
                    fail(&format!("{} pixel {idx} non-finite channel {v}", spec.case_id));
                }
                payload.extend_from_slice(&v.to_bits().to_le_bytes());
            }
        }

        let pixel_sha256 = sha256_hex(&payload);
        let manifest = format!(
            "schema=capture_v1\n\
             renderer_id=realtime_2.5\n\
             case_id={}\n\
             material_rev=mat-v1\n\
             scene_rev=scene-v1\n\
             camera_rev=cam-v1\n\
             light_rev=light-v1\n\
             color_space=linear_rec709\n\
             width={WIDTH}\n\
             height={HEIGHT}\n\
             roughness={:.6}\n\
             metallic={:.6}\n\
             pixel_sha256={pixel_sha256}\n",
            spec.case_id,
            f64::from(spec.roughness),
            f64::from(spec.metallic),
        );

        write_atomic(&out_dir.join(format!("{}.f64rgb", spec.case_id)), &payload)
            .unwrap_or_else(|e| fail(&e));
        write_atomic(
            &out_dir.join(format!("{}.meta.txt", spec.case_id)),
            manifest.as_bytes(),
        )
        .unwrap_or_else(|e| fail(&e));

        println!(
            "capture_swatch: case={} {}x{} sha256={pixel_sha256}",
            spec.case_id, WIDTH, HEIGHT
        );
    }
    println!("capture_swatch: wrote {} captures to {}", SWATCHES.len(), out_dir.display());
}

fn swatch_quad_mesh() -> Mesh {
    Mesh {
        positions: vec![
            Vec3::new(-1.0, -1.0, 0.0),
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(-1.0, 1.0, 0.0),
        ],
        normals: vec![Vec3::new(0.0, 0.0, 1.0); 4],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        triangles: vec![[0, 1, 2], [0, 2, 3]],
    }
}

fn discover_capture_dir() -> Result<PathBuf, String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut cur = fs::canonicalize(&manifest_dir)
        .map_err(|e| format!("canonicalize {}: {e}", manifest_dir.display()))?;
    for _ in 0..8 {
        let candidate = cur.join("broadsword.toml");
        if candidate.is_file() {
            let text = fs::read_to_string(&candidate)
                .map_err(|e| format!("read {}: {e}", candidate.display()))?;
            if text.contains("scratch_dir") && text.contains("projects_dir") {
                for line in text.lines() {
                    let t = line.trim();
                    if let Some((k, v)) = t.split_once('=') {
                        if k.trim() == "scratch_dir" {
                            let val = v.split('#').next().unwrap_or("").trim().trim_matches('"');
                            if !val.is_empty() && !val.contains("..") && !val.contains(':') {
                                return Ok(cur
                                    .join(val)
                                    .join("path-tracer")
                                    .join("realtime_25_captures"));
                            }
                        }
                    }
                }
            }
        }
        if !cur.pop() {
            break;
        }
    }
    Err("could not locate Broadsword root broadsword.toml".into())
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("missing parent for {}", path.display()))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("invalid filename {}", path.display()))?;
    let tmp = parent.join(format!("{name}.tmp.{}", std::process::id()));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| format!("open {}: {e}", tmp.display()))?;
        f.write_all(data)
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.flush()
            .map_err(|e| format!("flush {}: {e}", tmp.display()))?;
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), path.display())
    })
}

fn fail(msg: &str) -> ! {
    eprintln!("capture_swatch: FAIL {msg}");
    std::process::exit(1);
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_hex(data: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.chunks_exact(64) {
        let mut w = [0_u32; 64];
        for (i, ch) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([ch[0], ch[1], ch[2], ch[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let next = [a, b, c, d, e, f, g, h];
        for (s, x) in state.iter_mut().zip(next) {
            *s = s.wrapping_add(x);
        }
    }

    let mut out = String::with_capacity(64);
    for s in state {
        for b in s.to_be_bytes() {
            let _ = write!(&mut out, "{b:02x}");
        }
    }
    out
}
