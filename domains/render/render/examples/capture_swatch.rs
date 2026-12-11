//! Captures Node 2.5 linear HDR swatch frames via `Renderer::render_pbr_hdr`
//! for Node 3.5 path-tracer material parity verification.
//!
//! Writes `<case>.meta.txt` (`capture_v1`) and `<case>.f64rgb` (raw LE f64 RGB)
//! into `<broadsword_root>/scratch/path-tracer/realtime_25_captures/`.

use foundation::sha256::sha256_hex;
use render::{
    AntiAlias, Camera, Coverage, ImageLight, Mat4, Mesh, PbrLight, PbrMaterial, PbrObject,
    PbrScene, Renderer, Vec3,
};
use std::env;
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
    Ok(foundation::native::resolve_scratch_dir(Some(Path::new(env!("CARGO_MANIFEST_DIR"))))
        .join("path-tracer")
        .join("realtime_25_captures"))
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
