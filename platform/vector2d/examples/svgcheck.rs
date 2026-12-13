use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use vector2d::gpu_render::GpuVectorRenderer;
use vector2d::image::{Rgba8Image, diff};
use vector2d::png::decode_png;
use vector2d::render::render;
use vector2d::svg::parse_svg;

struct Args {
    suite: PathBuf,
    backend: String,
    max_diff: u8,
    max_bad_frac: f64,
    max_image_pixels: u64,
    inject_fault: bool,
    sheet: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut suite: Option<PathBuf> = None;
    let mut backend: Option<String> = None;
    let mut max_diff: Option<u8> = None;
    let mut max_bad_frac: Option<f64> = None;
    let mut max_image_pixels: Option<u64> = None;
    let mut inject_fault = false;
    let mut sheet: Option<PathBuf> = None;

    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--suite" => {
                let v = it.next().ok_or("--suite requires a directory")?;
                suite = Some(PathBuf::from(v));
            }
            "--backend" => {
                let v = it.next().ok_or("--backend requires a value")?;
                backend = Some(v);
            }
            "--max-diff" => {
                let v = it.next().ok_or("--max-diff requires a value")?;
                max_diff = Some(v.parse().map_err(|_| format!("invalid --max-diff: {v}"))?);
            }
            "--max-bad-frac" => {
                let v = it.next().ok_or("--max-bad-frac requires a value")?;
                max_bad_frac = Some(
                    v.parse()
                        .map_err(|_| format!("invalid --max-bad-frac: {v}"))?,
                );
            }
            "--max-image-pixels" => {
                let v = it.next().ok_or("--max-image-pixels requires a value")?;
                max_image_pixels = Some(
                    v.parse()
                        .map_err(|_| format!("invalid --max-image-pixels: {v}"))?,
                );
            }
            "--inject-fault" => inject_fault = true,
            "--sheet" => {
                let v = it.next().ok_or("--sheet requires a directory")?;
                sheet = Some(PathBuf::from(v));
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }

    Ok(Args {
        suite: suite.ok_or("--suite is required")?,
        backend: backend.ok_or("--backend is required")?,
        max_diff: max_diff.ok_or("--max-diff is required")?,
        max_bad_frac: max_bad_frac.ok_or("--max-bad-frac is required")?,
        max_image_pixels: max_image_pixels.ok_or("--max-image-pixels is required")?,
        inject_fault,
        sheet,
    })
}

fn resolve_suite_path(p: &Path) -> PathBuf {
    if p.is_absolute() || p.exists() {
        return p.to_path_buf();
    }
    let fallback = Path::new(env!("CARGO_MANIFEST_DIR")).join(p);
    if fallback.exists() {
        fallback
    } else {
        p.to_path_buf()
    }
}

fn resolve_sheet_dir(p: &Path) -> PathBuf {
    if p.is_absolute() {
        return p.to_path_buf();
    }
    // Check if path already targets Broadsword root scratch/
    let s = p.to_string_lossy();
    if s.contains("scratch") {
        return p.to_path_buf();
    }
    // Resolve under Broadsword root scratch/<p>
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest_dir.ancestors().nth(4) {
        return root.join("scratch").join(p);
    }
    PathBuf::from("scratch").join(p)
}

fn write_ppm_p6(path: &Path, img: &Rgba8Image) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = fs::File::create(path)?;
    writeln!(f, "P6\n{} {}\n255", img.width, img.height)?;
    let mut rgb = Vec::with_capacity((img.width as usize) * (img.height as usize) * 3);
    for px in img.data.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[0..3]);
    }
    f.write_all(&rgb)
}

fn shift_image_x(img: &Rgba8Image, shift: u32) -> Rgba8Image {
    let mut out = Rgba8Image::new(img.width, img.height);
    for y in 0..img.height {
        for x in 0..img.width {
            let sx = x.saturating_sub(shift);
            out.set_pixel(x, y, img.pixel(sx, y));
        }
    }
    out
}

struct CaseEntry {
    name: String,
    svg_rel: String,
    ref_rel: String,
    fault_target: bool,
}

fn load_manifest(path: &Path) -> Result<Vec<CaseEntry>, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            return Err(format!("MANIFEST.txt line {}: expected 3+ fields", idx + 1));
        }
        let fault_target = parts.iter().skip(3).any(|&t| t == "fault_target");
        out.push(CaseEntry {
            name: parts[0].to_owned(),
            svg_rel: parts[1].to_owned(),
            ref_rel: parts[2].to_owned(),
            fault_target,
        });
    }
    Ok(out)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("svgcheck: {msg}");
            return ExitCode::from(2);
        }
    };

    let gpu = match args.backend.as_str() {
        "cpu" => None,
        "gpu" => match GpuVectorRenderer::new() {
            Ok(g) => {
                println!("adapter={}", g.adapter_name());
                Some(g)
            },
            Err(e) => {
                eprintln!("svgcheck: {e}");
                return ExitCode::from(2);
            }
        },
        other => {
            eprintln!("svgcheck: unknown backend '{other}'");
            return ExitCode::from(2);
        }
    };

    let suite_dir = resolve_suite_path(&args.suite);
    let manifest_path = suite_dir.join("MANIFEST.txt");
    let cases = match load_manifest(&manifest_path) {
        Ok(c) if !c.is_empty() => c,
        Ok(_) => {
            eprintln!("svgcheck: empty MANIFEST.txt");
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("svgcheck: {e}");
            return ExitCode::from(2);
        }
    };

    let sheet_dir = args.sheet.as_deref().map(resolve_sheet_dir);
    let fault_idx = cases
        .iter()
        .position(|c| c.fault_target)
        .unwrap_or(cases.len() - 1);

    let mut passed = 0_usize;
    let total = cases.len();

    for (idx, case) in cases.iter().enumerate() {
        let svg_path = suite_dir.join(&case.svg_rel);
        let ref_path = suite_dir.join(&case.ref_rel);

        let svg_text = match fs::read_to_string(&svg_path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("case {} missing svg {}: {e}", case.name, svg_path.display());
                return ExitCode::from(1);
            }
        };
        let ref_bytes = match fs::read(&ref_path) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("case {} missing ref {}: {e}", case.name, ref_path.display());
                return ExitCode::from(1);
            }
        };
        let ref_img = match decode_png(&ref_bytes, args.max_image_pixels) {
            Ok(img) => img,
            Err(e) => {
                eprintln!("case {} png decode failed: {e}", case.name);
                return ExitCode::from(1);
            }
        };
        let scene = match parse_svg(&svg_text) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("case {} svg parse failed: {e}", case.name);
                return ExitCode::from(1);
            }
        };
        let rendered_res = match &gpu {
            Some(g) => g.render(&scene, ref_img.width, ref_img.height),
            None => render(&scene, ref_img.width, ref_img.height),
        };
        let mut rendered = match rendered_res {
            Ok(img) => img,
            Err(e) => {
                eprintln!("case {} render failed: {e}", case.name);
                return ExitCode::from(1);
            }
        };

        if args.inject_fault && idx == fault_idx {
            rendered = shift_image_x(&rendered, 3);
        }

        if let Some(dir) = &sheet_dir {
            let sw = ref_img.width * 2;
            let sh = ref_img.height;
            let mut sheet_img = Rgba8Image::new(sw, sh);
            for y in 0..sh {
                for x in 0..ref_img.width {
                    sheet_img.set_pixel(x, y, ref_img.pixel(x, y));
                    sheet_img.set_pixel(x + ref_img.width, y, rendered.pixel(x, y));
                }
            }
            let _ = write_ppm_p6(&dir.join(format!("{}.ppm", case.name)), &sheet_img);
        }

        let d = match diff(&rendered, &ref_img, args.max_diff) {
            Some(d) => d,
            None => {
                eprintln!("case {} dimension mismatch", case.name);
                return ExitCode::from(1);
            }
        };
        let ok = d.bad_fraction() <= args.max_bad_frac;
        if ok {
            passed += 1;
        }
        println!(
            "case {} bad={} max_diff={} result={}",
            case.name,
            d.bad_pixels,
            d.max_diff,
            if ok { "PASS" } else { "FAIL" }
        );
    }

    if passed == total {
        println!(
            "conformance: ok backend={} cases={} passed={}",
            args.backend, total, passed
        );
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "conformance: FAIL backend={} cases={} passed={}",
            args.backend, total, passed
        );
        ExitCode::from(1)
    }
}
