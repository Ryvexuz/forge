use raster::adjust::Adjustment;
use raster::gpu_compose::{GpuLayerInput, GpuTileCompositor};
use raster::layer::{BlendMode, Document, Layer, composite_document};
use raster::mask::compose_alpha;
use raster::tile::{TILE_PIXEL_COUNT, Tile, TileStore};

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
