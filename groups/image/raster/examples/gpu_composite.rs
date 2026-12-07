use raster::gpu_compose::{GpuLayerInput, GpuTileCompositor};
use raster::layer::{BlendMode, Document, Layer, composite_document};
use raster::mask::compose_alpha;
use raster::tile::{TILE_PIXEL_COUNT, TILE_SIZE, Tile, TileStore};

struct Args {
    layers: usize,
    size: u32,
    max_abs: f32,
    inject_fault: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut layers = None;
    let mut size = None;
    let mut max_abs = None;
    let mut inject_fault = false;
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--layers" => {
                let v = it.next().ok_or("--layers requires value")?;
                layers = Some(v.parse().map_err(|_| format!("invalid --layers {v}"))?);
            }
            "--size" => {
                let v = it.next().ok_or("--size requires value")?;
                size = Some(v.parse().map_err(|_| format!("invalid --size {v}"))?);
            }
            "--max-abs" => {
                let v = it.next().ok_or("--max-abs requires value")?;
                max_abs = Some(v.parse().map_err(|_| format!("invalid --max-abs {v}"))?);
            }
            "--inject-fault" => inject_fault = true,
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(Args {
        layers: layers.ok_or("missing --layers")?,
        size: size.ok_or("missing --size")?,
        max_abs: max_abs.ok_or("missing --max-abs")?,
        inject_fault,
    })
}

fn main() -> std::process::ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            println!("gpu_composite: FAIL args {e}");
            return std::process::ExitCode::from(2);
        }
    };
    if args.size == 0 || !(args.size as usize).is_multiple_of(TILE_SIZE) {
        println!("gpu_composite: FAIL --size must be a positive multiple of {TILE_SIZE}");
        return std::process::ExitCode::from(2);
    }
    let compositor = match GpuTileCompositor::new() {
        Ok(c) => c,
        Err(e) => {
            println!("gpu_composite: FAIL gpu {e}");
            return std::process::ExitCode::from(1);
        }
    };

    let tiles_per_side = (args.size as usize) / TILE_SIZE;
    let total_pixels = (args.size as usize) * (args.size as usize);
    let mut doc = Document::new(args.size, args.size).expect("valid dimensions");
    let mut layer_buffers = Vec::with_capacity(args.layers);
    let mut modes = Vec::with_capacity(args.layers);
    let mut coverages = Vec::with_capacity(args.layers);

    for k in 0..args.layers {
        let a = 0.20 + 0.05 * ((k % 6) as f32);
        let c0 = ((37 * (k + 1)) % 97) as f32 / 100.0;
        let c1 = ((53 * (k + 3)) % 97) as f32 / 100.0;
        let c2 = ((71 * (k + 5)) % 97) as f32 / 100.0;
        let px = [c0 * a, c1 * a, c2 * a, a];
        let tile = Tile::from_pixels(vec![px; TILE_PIXEL_COUNT]).expect("valid tile");
        let mut store = TileStore::new();
        for ty in 0..tiles_per_side as i32 {
            for tx in 0..tiles_per_side as i32 {
                store.write_tile(tx, ty, tile.clone());
            }
        }
        let opacity = 0.45 + 0.05 * ((k % 5) as f32);
        let mode = BlendMode::ALL[k % 12];
        doc.push_layer(Layer::new(store, opacity, mode, None).expect("valid layer"));
        layer_buffers.push(vec![px; total_pixels]);
        modes.push(mode);
        coverages.push(compose_alpha(opacity, 1.0, 1.0).expect("valid coverage"));
    }

    let inputs: Vec<GpuLayerInput<'_>> = (0..args.layers)
        .map(|k| GpuLayerInput {
            pixels: &layer_buffers[k],
            mode: modes[k],
            coverage: coverages[k],
            brightness_contrast: None,
        })
        .collect();

    let mut gpu_out = match compositor.composite_stack_rgba32f(total_pixels, &inputs) {
        Ok(out) => out,
        Err(e) => {
            println!("gpu_composite: FAIL compute {e}");
            return std::process::ExitCode::from(1);
        }
    };
    if args.inject_fault && !gpu_out.is_empty() {
        gpu_out[0][0] += 0.01;
    }

    let cpu_store = composite_document(&doc).expect("cpu composite");
    let mut max_abs_diff = 0.0_f32;
    for ty in 0..tiles_per_side {
        for tx in 0..tiles_per_side {
            let cpu_tile = cpu_store
                .tile_at(tx as i32, ty as i32)
                .expect("tile present");
            for py in 0..TILE_SIZE {
                for px in 0..TILE_SIZE {
                    let tile_idx = py * TILE_SIZE + px;
                    let gx = tx * TILE_SIZE + px;
                    let gy = ty * TILE_SIZE + py;
                    let g_idx = gy * (args.size as usize) + gx;
                    for (ga, ca) in gpu_out[g_idx].iter().zip(cpu_tile.pixels()[tile_idx].iter()) {
                        let d = (ga - ca).abs();
                        if d > max_abs_diff {
                            max_abs_diff = d;
                        }
                    }
                }
            }
        }
    }

    if max_abs_diff <= args.max_abs {
        println!(
            "gpu_composite: ok layers={} size={} max_abs_diff={max_abs_diff:.6e} backend={}",
            args.layers,
            args.size,
            compositor.adapter_name()
        );
        std::process::ExitCode::SUCCESS
    } else {
        println!(
            "gpu_composite: FAIL diff max_abs_diff={max_abs_diff:.6e} max_abs={:.6e}",
            args.max_abs
        );
        std::process::ExitCode::from(1)
    }
}
