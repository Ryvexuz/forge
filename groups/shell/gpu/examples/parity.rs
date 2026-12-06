use std::path::PathBuf;
use std::process::ExitCode;

use gpu::reference::{
    COMPUTE_INT_COUNT, MATMUL_DIM, RENDER_SIZE, compare_rgba8, count_u32_mismatches,
    cpu_matmul_256, cpu_prefix_sum_histogram, cpu_raster_triangles, fixed_12_triangles,
    generate_mat_pair, generate_u32_input, max_ulp_diff, write_ppm_p6,
};
use gpu::{BackendKind, GpuDevice, list_backends, shader_hashes};

struct Args {
    list_backends: bool,
    shader_hash: bool,
    case: Option<String>,
    backend_a: Option<BackendKind>,
    backend_b: Option<BackendKind>,
    max_ulp: u32,
    max_diff: u8,
    max_bad_frac: f64,
    inject_fault: bool,
    dump: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        list_backends: false,
        shader_hash: false,
        case: None,
        backend_a: None,
        backend_b: None,
        max_ulp: 0,
        max_diff: 2,
        max_bad_frac: 0.001,
        inject_fault: false,
        dump: None,
    };

    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--list-backends" => args.list_backends = true,
            "--shader-hash" => args.shader_hash = true,
            "--inject-fault" => args.inject_fault = true,
            "--case" => {
                args.case = Some(it.next().ok_or("--case requires a value")?);
            }
            "--a" => {
                let v = it.next().ok_or("--a requires a value")?;
                args.backend_a = Some(v.parse().map_err(|e: gpu::GpuError| e.to_string())?);
            }
            "--b" => {
                let v = it.next().ok_or("--b requires a value")?;
                args.backend_b = Some(v.parse().map_err(|e: gpu::GpuError| e.to_string())?);
            }
            "--max-ulp" => {
                let v = it.next().ok_or("--max-ulp requires a value")?;
                args.max_ulp = v.parse().map_err(|_| format!("invalid --max-ulp: {v}"))?;
            }
            "--max-diff" => {
                let v = it.next().ok_or("--max-diff requires a value")?;
                args.max_diff = v.parse().map_err(|_| format!("invalid --max-diff: {v}"))?;
            }
            "--max-bad-frac" => {
                let v = it.next().ok_or("--max-bad-frac requires a value")?;
                args.max_bad_frac = v.parse().map_err(|_| format!("invalid --max-bad-frac: {v}"))?;
            }
            "--dump" => {
                let v = it.next().ok_or("--dump requires a directory path")?;
                args.dump = Some(PathBuf::from(v));
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(args)
}

fn open_pair(a: BackendKind, b: BackendKind) -> Result<(GpuDevice, GpuDevice), String> {
    let dev_a = GpuDevice::new(a).map_err(|e| e.to_string())?;
    let dev_b = GpuDevice::new(b).map_err(|e| e.to_string())?;
    Ok((dev_a, dev_b))
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("parity: {msg}");
            return ExitCode::from(2);
        }
    };

    if args.list_backends {
        let backends = list_backends();
        if backends.is_empty() {
            println!("no adapters");
            return ExitCode::from(2);
        }
        for info in backends {
            println!(
                "{} | {} | {} | vendor=0x{:04x} device=0x{:04x} driver={}",
                info.backend, info.name, info.device_type, info.vendor, info.device, info.driver
            );
        }
        return ExitCode::SUCCESS;
    }

    if args.shader_hash {
        let (a, b) = match (args.backend_a, args.backend_b) {
            (Some(a), Some(b)) => (a, b),
            _ => {
                eprintln!("parity: --shader-hash requires --a <backend> --b <backend>");
                return ExitCode::from(2);
            }
        };
        let (dev_a, dev_b) = match open_pair(a, b) {
            Ok(pair) => pair,
            Err(msg) => {
                eprintln!("parity: {msg}");
                return ExitCode::from(2);
            }
        };
        if let Err(e) = dev_a.validate_wgsl_sources() {
            eprintln!("parity: {} WGSL validation failed: {e}", dev_a.backend());
            return ExitCode::from(1);
        }
        if let Err(e) = dev_b.validate_wgsl_sources() {
            eprintln!("parity: {} WGSL validation failed: {e}", dev_b.backend());
            return ExitCode::from(1);
        }
        for (name, hash) in shader_hashes() {
            println!("{name} ({a} == {b}): 0x{hash:016x}");
        }
        println!("shader-hash: ok");
        return ExitCode::SUCCESS;
    }

    let case = match args.case.as_deref() {
        Some(c) => c,
        None => {
            eprintln!("parity: specify --list-backends, --shader-hash, or --case <compute-int|compute-float|render>");
            return ExitCode::from(2);
        }
    };
    let (a, b) = match (args.backend_a, args.backend_b) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            eprintln!("parity: --case requires --a <backend> --b <backend>");
            return ExitCode::from(2);
        }
    };
    let (dev_a, dev_b) = match open_pair(a, b) {
        Ok(pair) => pair,
        Err(msg) => {
            eprintln!("parity: {msg}");
            return ExitCode::from(2);
        }
    };

    match case {
        "compute-int" => {
            let input = generate_u32_input(COMPUTE_INT_COUNT);
            let (cpu_scan, cpu_hist) = cpu_prefix_sum_histogram(&input);
            let (scan_a, hist_a) = match dev_a.run_compute_int(&input) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("parity: {a} compute-int error: {e}");
                    return ExitCode::from(1);
                }
            };
            let (mut scan_b, hist_b) = match dev_b.run_compute_int(&input) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("parity: {b} compute-int error: {e}");
                    return ExitCode::from(1);
                }
            };
            if args.inject_fault {
                scan_b[123] ^= 1;
            }
            let mis_ab = count_u32_mismatches(&scan_a, &scan_b);
            let mis_acpu = count_u32_mismatches(&scan_a, &cpu_scan);
            let hist_ok = hist_a == hist_b && hist_a == cpu_hist;
            if mis_ab == 0 && mis_acpu == 0 && hist_ok {
                println!(
                    "compute-int: PASS a={a} ({}) b={b} ({}) count={COMPUTE_INT_COUNT} mismatches=0",
                    dev_a.adapter_info().name,
                    dev_b.adapter_info().name
                );
                ExitCode::SUCCESS
            } else {
                eprintln!(
                    "compute-int: FAIL mis_ab={mis_ab} mis_acpu={mis_acpu} hist_ok={hist_ok}"
                );
                ExitCode::from(1)
            }
        }
        "compute-float" => {
            let (mat_a, mat_b) = generate_mat_pair(MATMUL_DIM);
            let cpu = cpu_matmul_256(&mat_a, &mat_b, MATMUL_DIM);
            let out_a = match dev_a.run_compute_float(&mat_a, &mat_b, MATMUL_DIM as u32) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("parity: {a} compute-float error: {e}");
                    return ExitCode::from(1);
                }
            };
            let mut out_b = match dev_b.run_compute_float(&mat_a, &mat_b, MATMUL_DIM as u32) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("parity: {b} compute-float error: {e}");
                    return ExitCode::from(1);
                }
            };
            if args.inject_fault {
                out_b[500] += 0.25;
            }
            let ulp_ab = max_ulp_diff(&out_a, &out_b);
            let ulp_acpu = max_ulp_diff(&out_a, &cpu);
            let ulp_bcpu = max_ulp_diff(&out_b, &cpu);
            let worst = ulp_ab.max(ulp_acpu).max(ulp_bcpu);
            if worst <= args.max_ulp {
                println!(
                    "compute-float: PASS a={a} b={b} dim={MATMUL_DIM} ulp_ab={ulp_ab} ulp_acpu={ulp_acpu} ulp_bcpu={ulp_bcpu} max_ulp={}",
                    args.max_ulp
                );
                ExitCode::SUCCESS
            } else {
                eprintln!(
                    "compute-float: FAIL ulp_ab={ulp_ab} ulp_acpu={ulp_acpu} ulp_bcpu={ulp_bcpu} limit={}",
                    args.max_ulp
                );
                ExitCode::from(1)
            }
        }
        "render" => {
            let verts = fixed_12_triangles();
            let cpu = cpu_raster_triangles(RENDER_SIZE, &verts);
            let img_a = match dev_a.run_render_triangles(&verts, RENDER_SIZE) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("parity: {a} render error: {e}");
                    return ExitCode::from(1);
                }
            };
            let mut img_b = match dev_b.run_render_triangles(&verts, RENDER_SIZE) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("parity: {b} render error: {e}");
                    return ExitCode::from(1);
                }
            };
            if args.inject_fault {
                for px in img_b.as_chunks_mut::<4>().0.iter_mut().take(1024) {
                    px[0] = px[0].wrapping_add(80);
                }
            }
            if let Some(dir) = &args.dump {
                if let Err(e) = std::fs::create_dir_all(dir) {
                    eprintln!("parity: create dump dir failed: {e}");
                    return ExitCode::from(2);
                }
                let _ = write_ppm_p6(&dir.join(format!("render_{a}.ppm")), RENDER_SIZE, RENDER_SIZE, &img_a);
                let _ = write_ppm_p6(&dir.join(format!("render_{b}.ppm")), RENDER_SIZE, RENDER_SIZE, &img_b);
                let _ = write_ppm_p6(&dir.join("render_cpu.ppm"), RENDER_SIZE, RENDER_SIZE, &cpu);
            }
            let total_px = (RENDER_SIZE as usize) * (RENDER_SIZE as usize);
            let (bad_ab, worst_ab) = compare_rgba8(&img_a, &img_b, args.max_diff);
            let (bad_acpu, worst_acpu) = compare_rgba8(&img_a, &cpu, args.max_diff);
            let frac_ab = (bad_ab as f64) / (total_px as f64);
            let frac_acpu = (bad_acpu as f64) / (total_px as f64);
            if frac_ab <= args.max_bad_frac && frac_acpu <= args.max_bad_frac {
                println!(
                    "render: PASS a={a} b={b} {RENDER_SIZE}x{RENDER_SIZE} bad_ab={bad_ab} ({frac_ab:.6}) bad_acpu={bad_acpu} ({frac_acpu:.6}) worst_ab={worst_ab} worst_acpu={worst_acpu}"
                );
                ExitCode::SUCCESS
            } else {
                eprintln!(
                    "render: FAIL bad_ab={bad_ab} ({frac_ab:.6}) bad_acpu={bad_acpu} ({frac_acpu:.6}) limit_frac={}",
                    args.max_bad_frac
                );
                ExitCode::from(1)
            }
        }
        other => {
            eprintln!("parity: unknown --case '{other}'");
            ExitCode::from(2)
        }
    }
}
