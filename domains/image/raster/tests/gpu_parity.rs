use raster::adjust::Adjustment;
use raster::gpu_compose::{GpuLayerInput, GpuLayerMeta, GpuTileCompositor};
use raster::layer::{BlendMode, Document, Layer, composite_document};
use raster::mask::compose_alpha;
use raster::tile::{TILE_PIXEL_COUNT, Tile, TileStore};

fn check_tiled_viewport(gpu: &GpuTileCompositor) {
    let meta: Vec<_> = [BlendMode::Normal, BlendMode::Multiply, BlendMode::Screen]
        .into_iter()
        .map(|mode| GpuLayerMeta { mode, coverage: 0.8 })
        .collect();
    let mut slots: Vec<Vec<_>> = (0..3)
        .map(|layer| {
            let tile = Tile::from_pixels(
                (0..TILE_PIXEL_COUNT)
                    .map(|i| {
                        let v = ((i * 7 + layer * 43) % 251) as f32 / 512.0;
                        [v, v * 0.5, 0.125, 0.5 + v]
                    })
                    .collect(),
            )
            .unwrap();
            vec![tile.clone(), tile]
        })
        .collect();
    let mut viewport = gpu.create_tiled_viewport_stack(&meta, &slots, 1).unwrap();
    for frame in 0..3 {
        if frame == 1 {
            slots[0][1].set_pixel(17, 42, [1.0, 0.0, 0.0, 1.0]).unwrap();
            gpu.upload_shared_viewport_tile(&mut viewport, 0, 1, &slots[0][1]);
        } else if frame == 2 {
            slots[2][0].set_pixel(11, 221, [0.0, 0.0, 1.0, 1.0]).unwrap();
            gpu.upload_viewport_tile(&mut viewport, 2, 0, slots[2][0].pixels());
        }
        gpu.render_viewport_frame(&mut viewport, 0.08, 1.0);
        let actual = gpu.readback_viewport(&viewport).unwrap();
        assert_eq!(actual.len(), 2 * TILE_PIXEL_COUNT);
        let mut doc = Document::new(512, 256).unwrap();
        for (layer, row) in slots.iter().enumerate() {
            let mut store = TileStore::new();
            for (x, raw) in row.iter().enumerate() {
                let tile = if layer == 1 {
                    Adjustment::BrightnessContrast { brightness: 0.08, contrast: 1.0 }
                        .apply(raw)
                        .unwrap()
                } else {
                    raw.clone()
                };
                store.write_tile(x as i32, 0, tile);
            }
            doc.push_layer(Layer::new(store, 0.8, meta[layer].mode, None).unwrap());
        }
        let expected = composite_document(&doc).unwrap();
        for (x, pixels) in actual.as_chunks::<TILE_PIXEL_COUNT>().0.iter().enumerate() {
            let slot = expected.tile_at(x as i32, 0).unwrap();
            for (i, (a, b)) in pixels.iter().flatten().zip(slot.pixels().iter().flatten()).enumerate() {
                assert!((a - b).abs() <= 1e-5, "frame {frame}, slot {x}, channel {i}: {a} != {b}");
            }
        }
    }
}

#[test]
fn tiled_viewport_matches_document_after_lower_and_upper_edits() {
    let gpu = GpuTileCompositor::new().unwrap();
    println!("tiled viewport backend: {}", gpu.adapter_name());
    check_tiled_viewport(&gpu);
}

#[test]
fn cpu_tiled_viewport_matches_document_after_lower_and_upper_edits() {
    check_tiled_viewport(&GpuTileCompositor::new_cpu_fallback(3));
}

#[test]
fn gpu_composite_all_12_modes_and_adjustment_match_cpu() {
    let gpu = GpuTileCompositor::new().expect("hardware GPU required for parity test");
    let size = TILE_PIXEL_COUNT;
    let mut doc = Document::new(256, 256).unwrap();
    let mut bufs = Vec::new();
    let mut modes = Vec::new();
    let mut covs = Vec::new();

    for k in 0..14 {
        let a = 0.25 + 0.05 * ((k % 5) as f32);
        let px = [
            ((k * 19 + 11) % 100) as f32 / 100.0 * a,
            ((k * 31 + 7) % 100) as f32 / 100.0 * a,
            ((k * 43 + 17) % 100) as f32 / 100.0 * a,
            a,
        ];
        let mut raw_pixels = vec![[0.0; 4]; size];
        for (i, slot) in raw_pixels.iter_mut().enumerate() {
            let v = 0.5 + 0.5 * ((i % 7) as f32 / 6.0);
            *slot = [px[0] * v, px[1] * v, px[2] * v, px[3] * v];
        }
        let tile = Tile::from_pixels(raw_pixels.clone()).unwrap();
        let cpu_tile = if k == 6 {
            Adjustment::BrightnessContrast {
                brightness: 0.08,
                contrast: 1.15,
            }
            .apply(&tile)
            .unwrap()
        } else {
            tile
        };
        let mut store = TileStore::new();
        store.write_tile(0, 0, cpu_tile);
        let mode = BlendMode::ALL[k % 12];
        let opacity = 0.7;
        doc.push_layer(Layer::new(store, opacity, mode, None).unwrap());
        bufs.push(raw_pixels);
        modes.push(mode);
        covs.push(compose_alpha(opacity, 1.0, 1.0).unwrap());
    }

    let inputs: Vec<GpuLayerInput<'_>> = (0..14)
        .map(|k| GpuLayerInput {
            pixels: &bufs[k],
            mode: modes[k],
            coverage: covs[k],
            brightness_contrast: (k == 6).then_some((0.08, 1.15)),
        })
        .collect();
    let gpu_out = gpu.composite_stack_rgba32f(size, &inputs).unwrap();
    let cpu_out = composite_document(&doc).unwrap();
    let expected = cpu_out.tile_at(0, 0).unwrap().pixels();

    let mut max_diff = 0.0_f32;
    for (g, c) in gpu_out.iter().zip(expected.iter()) {
        for ch in 0..4 {
            max_diff = max_diff.max((g[ch] - c[ch]).abs());
        }
    }
    assert!(max_diff <= 1e-5, "max_diff={max_diff}");
}
