use brush_engine::dab::RoundDab;
use raster::layer::{BlendMode, Document, Layer};
use raster::paint::{PaintError, PaintSurface, PressureDab};
use raster::tile::{TILE_PIXEL_COUNT, Tile, TileStore};

const MIB: usize = 1 << 20;
const INK: [f32; 4] = [0.5, 0.125, 0.0, 0.5];

fn dab(x: f64, y: f64, pressure: f32) -> PressureDab {
    PressureDab {
        center: [x, y],
        pressure,
    }
}

fn surface(width: u32, height: u32, layers: usize, history: usize) -> PaintSurface {
    let mut doc = Document::new(width, height).unwrap();
    for _ in 0..layers {
        doc.push_layer(Layer::new(TileStore::new(), 1.0, BlendMode::Normal, None).unwrap());
    }
    PaintSurface::new(doc, history)
}

fn tiles(editor: &PaintSurface, layer: usize) -> &TileStore {
    editor.document().layers()[layer].tiles()
}

fn at(editor: &PaintSurface, layer: usize, x: u32, y: u32) -> [f32; 4] {
    tiles(editor, layer)
        .tile_at((x / 256) as i32, (y / 256) as i32)
        .map_or([0.0; 4], |t| {
            t.pixel((x % 256) as usize, (y % 256) as usize).unwrap()
        })
}

#[test]
fn pressure_is_mapped_once_and_matches_dense_brush_coverage() {
    for (p, diameter) in [(0.0, 1.0), (0.5, 32.5), (1.0, 64.0)] {
        let mut editor = surface(512, 512, 1, 4 * MIB);
        let change = editor.stroke(0, &[dab(256.0, 256.0, p)], INK, 0.6).unwrap();
        assert_eq!(change.tiles.len(), if p == 0.0 { 0 } else { 4 });
        assert_eq!(at(&editor, 0, 256, 256), INK.map(|c| c * p));
        let mut pixels = vec![0; 67 * 67 * 4];
        RoundDab::new(diameter, 1.0, 0.6, f64::from(p) * 0.5)
            .unwrap()
            .stamp(&mut pixels, 67, 67, [33.0; 2], [255, 64, 0])
            .unwrap();
        for y in 0..67u32 {
            for x in 0..67u32 {
                let i = ((y * 67 + x) * 4) as usize;
                let [r, g, b, a] = at(&editor, 0, x + 223, y + 223);
                assert!((255.0 * a - f32::from(pixels[i + 3])).abs() <= 0.5001);
                assert_eq!([r, g, b], [a, 0.25 * a, 0.0]);
            }
        }
        assert_eq!(at(&editor, 0, 287, 256)[3] > 0.0, p == 1.0);
        assert_eq!(at(&editor, 0, 288, 256), [0.0; 4]);
    }
}

#[test]
fn full_canvas_four_tile_undo_restores_nonuniform_layer_and_sparse_absence() {
    let mut doc = Document::new(16384, 16384).unwrap();
    let before = Tile::from_pixels(
        (0..TILE_PIXEL_COUNT)
            .map(|i| [0.0, (i % 11) as f32 / 32.0, 0.25, 0.5])
            .collect(),
    )
    .unwrap();
    for k in 0..50 {
        let mut store = TileStore::new();
        store.write_tile(31, 31, before.clone());
        doc.push_layer(Layer::new(store, 0.5, BlendMode::ALL[k % 12], None).unwrap());
    }
    let mut s = PaintSurface::new(doc, 4 * MIB);
    let edit = s
        .stroke(
            49,
            &[dab(8191.0, 8191.0, 0.5), dab(8193.0, 8193.0, 1.0)],
            INK,
            1.0,
        )
        .unwrap();
    assert_eq!(edit.layer, 49);
    assert_eq!(edit.tiles, [(31, 31), (32, 31), (31, 32), (32, 32)].into());
    assert_eq!(s.history_bytes(), 4 * MIB);
    let [_, g, _, _] = before.pixel(255, 255).unwrap();
    assert_eq!(
        at(&s, 49, 8191, 8191),
        [0.625, 0.15625 + 0.375 * g, 0.09375, 0.8125]
    );
    assert_eq!(at(&s, 49, 8192, 8192), [0.625, 0.15625, 0.0, 0.625]);
    assert_eq!(tiles(&s, 48).tile_at(31, 31), Some(&before));
    assert_eq!(tiles(&s, 48).len(), 1);
    let after = tiles(&s, 49).clone();
    assert_eq!(s.undo().unwrap(), edit);
    assert_eq!(tiles(&s, 49).len(), 1);
    assert_eq!(tiles(&s, 49).tile_at(31, 31), Some(&before));
    assert_eq!(s.history_bytes(), 4 * MIB);
    assert!(s.undo().is_none());
    assert_eq!(s.redo().unwrap(), edit);
    assert_eq!(tiles(&s, 49).len(), 4);
    for (x, y) in edit.tiles {
        assert_eq!(tiles(&s, 49).tile_at(x, y), after.tile_at(x, y));
    }
    assert!(s.redo().is_none());
}

#[test]
fn rejected_partial_strokes_and_noops_preserve_redo_and_pixels() {
    let mut s = surface(1024, 1024, 1, MIB);
    let good = dab(50.0, 50.0, 0.5);
    let saved = s.stroke(0, &[good], INK, 1.0).unwrap();
    assert_eq!(s.undo().unwrap(), saved);
    for pressure in [-0.1, 1.01, f32::NAN, f32::INFINITY] {
        assert_eq!(
            s.stroke(0, &[good, dab(0.0, 1.0, pressure)], INK, 1.0),
            Err(PaintError::InvalidPressure)
        );
    }
    for x in [-1.0, 1024.0, f64::NAN, f64::MAX, f64::NEG_INFINITY] {
        assert_eq!(
            s.stroke(0, &[good, dab(x, 10.0, 1.0)], INK, 1.0),
            Err(PaintError::InvalidCenter)
        );
    }
    assert_eq!(
        s.stroke(0, &[good, dab(256.0, 256.0, 1.0)], INK, 1.0),
        Err(PaintError::HistoryLimit)
    );
    assert_eq!(
        s.stroke(1, &[good], INK, 1.0),
        Err(PaintError::MissingLayer)
    );
    assert_eq!(s.stroke(0, &[], INK, 1.0), Err(PaintError::EmptyStroke));
    assert_eq!(
        s.stroke(0, &[good], INK, f64::NAN),
        Err(PaintError::InvalidHardness)
    );
    assert!(matches!(
        s.stroke(0, &[good], [0.7, 0.0, 0.0, 0.5], 1.0),
        Err(PaintError::InvalidPixel(_))
    ));
    assert!(
        s.stroke(0, &[good], [0.0; 4], 1.0)
            .unwrap()
            .tiles
            .is_empty()
    );
    assert!(
        s.stroke(0, &[dab(0.0, 0.0, 0.0)], INK, 1.0)
            .unwrap()
            .tiles
            .is_empty()
    );
    assert!(tiles(&s, 0).is_empty());
    assert_eq!(s.history_bytes(), MIB);
    assert!(s.undo().is_none());
    assert_eq!(s.redo().unwrap(), saved);
    assert_eq!(at(&s, 0, 50, 50), INK.map(|c| c * 0.5));
}

#[test]
fn evicts_oldest_whole_stroke_and_discards_only_branched_redo() {
    let mut s = surface(768, 768, 2, 3 * MIB + 37);
    let first = s.stroke(0, &[dab(255.0, 5.0, 0.5)], INK, 1.0).unwrap();
    assert_eq!(first.tiles.len(), 2);
    let second = s.stroke(1, &[dab(5.0, 5.0, 1.0)], INK, 1.0).unwrap();
    let third = s.stroke(1, &[dab(300.0, 300.0, 1.0)], INK, 1.0).unwrap();
    assert_eq!(s.history_bytes(), 2 * MIB);
    assert_eq!(s.undo().unwrap(), third);
    assert_eq!(s.undo().unwrap(), second);
    assert!(s.undo().is_none());
    assert_eq!(at(&s, 0, 255, 5), INK.map(|c| c * 0.5));
    assert_eq!(at(&s, 0, 256, 5), INK.map(|c| c * 0.5));
    assert!(tiles(&s, 1).is_empty());
    s.stroke(1, &[dab(400.0, 500.0, 0.25)], INK, 1.0).unwrap();
    assert_eq!(s.history_bytes(), MIB);
    assert!(s.redo().is_none());
}

#[test]
fn clips_without_allocating_outside_partial_and_extreme_canvas_edges() {
    for n in [1, 257, u32::MAX] {
        let mut s = surface(n, n, 1, 4 * MIB);
        let end = n - 1;
        let edge = f64::from(end);
        s.stroke(0, &[dab(edge, edge, 1.0)], INK, 1.0).unwrap();
        assert_eq!(at(&s, 0, end, end), INK);
        assert_eq!(at(&s, 0, n, n), [0.0; 4]);
        assert!(tiles(&s, 0).tiles().all(|(&(x, y), _)| x >= 0
            && y >= 0
            && x <= (end / 256) as i32
            && y <= (end / 256) as i32));
        assert!(s.undo().is_some());
        assert!(tiles(&s, 0).is_empty());
    }
    let mut tiny = surface(1, 1, 1, MIB - 1);
    assert_eq!(
        tiny.stroke(0, &[dab(0.0, 0.0, 1.0)], INK, 1.0),
        Err(PaintError::HistoryLimit)
    );
    assert!(tiles(&tiny, 0).is_empty());
}
