use super::tests::assert_layers_bit_exact;
use super::*;
use crate::StudioDoc;

const WIDTH: u32 = 1024;
const HEIGHT: u32 = 512;

/// Deterministic values in `[0, 1)` that run-length encoding cannot shrink.
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / (1u32 << 24) as f32
    }
}

fn noise_layer() -> ImageLayer {
    let mut noise = Noise(0x9E37_79B9);
    let mut layer = ImageLayer::new("Noise", BlendMode::Screen, 0.75).unwrap();
    let mut mask = Mask::new();
    for ty in 0..2 {
        for tx in 0..4 {
            let pixels = (0..TILE_PIXEL_COUNT)
                .map(|_| {
                    let a = 0.5 + noise.next() * 0.5;
                    [noise.next() * a, noise.next() * a, noise.next() * a, a]
                })
                .collect();
            layer
                .tiles
                .write_tile(tx, ty, Tile::from_pixels(pixels).unwrap());
            let values = (0..TILE_PIXEL_COUNT).map(|_| noise.next()).collect();
            mask.write_tile(tx, ty, values).unwrap();
        }
    }
    layer.mask = Some(mask);
    layer
}

fn app_with(layers: Vec<ImageLayer>) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let interactive = &mut app.workspace.interactive;
    interactive.image_active_layer = layers.len() - 1;
    interactive.image_preview_channel = ImagePreviewChannel::ActiveLayer;
    interactive.image_stabilize = true;
    interactive.image_doc =
        Some(ImageDocument::from_restored_parts(WIDTH, HEIGHT, layers, 7).unwrap());
    app
}

fn large_layers() -> Vec<ImageLayer> {
    vec![
        ImageLayer::new("Base", BlendMode::Normal, 1.0).unwrap(),
        noise_layer(),
    ]
}

#[test]
fn archive_roundtrips_a_document_the_embedded_format_refuses() {
    let src = app_with(large_layers());
    let src_doc = src.workspace.interactive.image_doc.as_ref().unwrap();
    assert!(capture(&src).unwrap_err().contains("maximum size"));
    assert!(validate_encoded_size(src_doc, 1, ImagePreviewChannel::ActiveLayer, true).is_err());

    let text = capture_archive(&src).unwrap().unwrap();
    assert!(text.len() > MAX_PAYLOAD_BYTES && text.len() <= ARCHIVE_BYTES);
    assert!(prepare(&text).unwrap_err().contains("maximum size"));

    let mut dst = DesktopStudioApp::new_cpu_preview();
    install(&mut dst, prepare_archive(&text).unwrap());
    let interactive = &dst.workspace.interactive;
    assert_layers_bit_exact(src_doc, interactive.image_doc.as_ref().unwrap());
    assert_eq!(interactive.image_active_layer, 1);
    assert_eq!(
        interactive.image_preview_channel,
        ImagePreviewChannel::ActiveLayer
    );
    assert!(interactive.image_stabilize);
    assert!(
        capture_archive(&dst).unwrap().unwrap() == text,
        "recapture must be byte-identical"
    );
}

#[test]
fn archive_text_matches_the_embedded_text_when_both_fit() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(capture_archive(&app).unwrap(), None);
    app.workspace
        .interactive
        .ensure_image_doc(300, 270)
        .unwrap();
    let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
    doc.set_layer_mask_rect(0, 16, 16, 260, 240, 0.85, 0.15)
        .unwrap();
    let text = capture(&app).unwrap().unwrap();
    assert!(capture_archive(&app).unwrap().unwrap() == text);
    assert_layers_bit_exact(
        prepare(&text).unwrap().document(),
        prepare_archive(&text).unwrap().document(),
    );
}

#[test]
fn archive_keeps_every_other_format_check() {
    let text = capture_archive(&app_with(large_layers())).unwrap().unwrap();
    let rejects = |from: &str, to: &str| {
        assert!(text.contains(from), "missing {from}");
        assert!(
            prepare_archive(&text.replacen(from, to, 1)).is_err(),
            "{from} -> {to}"
        );
    };
    rejects("BSIMG 1", "BSIMG 2");
    rejects("width=1024", "width=4097");
    rejects("layers=2", "layers=65");
    rejects("active_layer=1", "active_layer=2");
    rejects("tiles=8", "tiles=9");
    rejects("\ntile=3,1 ", "\ntile=4,1 ");
    rejects("\ntile=1,0 ", "\ntile=0,0 ");
    rejects("\nmtile=3,1 ", "\nmtile=3,1 !");
    rejects("mask=some 8", "mask=some 7");
    assert!(prepare_archive("").is_err());
    assert!(prepare_archive(&format!("{text}\n")).is_err());
    assert!(prepare_archive(&text[..text.len() - "\nend".len()]).is_err());
    // Losing the end of the last large tile must not go unnoticed.
    assert!(prepare_archive(&text[..text.len() - 1000]).is_err());
}

#[test]
fn archive_capture_keeps_the_tile_count_limit() {
    let tile = Tile::from_pixels(vec![[0.25, 0.25, 0.25, 0.5]; TILE_PIXEL_COUNT]).unwrap();
    let mut full = ImageLayer::new("Full", BlendMode::Normal, 1.0).unwrap();
    for ty in 0..16 {
        for tx in 0..16 {
            full.tiles.write_tile(tx, ty, tile.clone());
        }
    }
    let mut extra = ImageLayer::new("Extra", BlendMode::Normal, 1.0).unwrap();
    extra.tiles.write_tile(0, 0, tile);

    let mut app = DesktopStudioApp::new_cpu_preview();
    let mut capture_layers = |layers| {
        app.workspace.interactive.image_doc =
            Some(ImageDocument::from_restored_parts(MAX_DIM, MAX_DIM, layers, 0).unwrap());
        capture_archive(&app)
    };
    assert!(capture_layers(vec![full.clone()]).unwrap().is_some());
    assert!(
        capture_layers(vec![full, extra])
            .unwrap_err()
            .contains("pixel tile count exceeds limit")
    );
}

#[test]
fn size_bound_is_inclusive_for_capture_and_prepare() {
    let app = app_with(vec![
        ImageLayer::new("Base", BlendMode::Normal, 1.0).unwrap(),
    ]);
    let text = capture(&app).unwrap().unwrap();
    assert_eq!(
        capture_within(&app, text.len()).unwrap().as_ref(),
        Some(&text)
    );
    assert!(capture_within(&app, text.len() - 1).is_err());
    assert!(prepare_within(&text, text.len()).is_ok());
    assert!(prepare_within(&text, text.len() - 1).is_err());
}

#[test]
fn archive_bound_covers_the_widest_text_of_every_field() {
    let longest_channel = [
        ImagePreviewChannel::Composite,
        ImagePreviewChannel::ActiveLayer,
        ImagePreviewChannel::Orm,
        ImagePreviewChannel::Normal,
    ]
    .into_iter()
    .max_by_key(|channel| channel.as_key().len())
    .unwrap();
    let longest_blend = BlendMode::ALL
        .into_iter()
        .max_by_key(|&mode| blend_mode_key(mode).len())
        .unwrap();

    // The widest document without tiles, from the real encoder.
    let mut layer = ImageLayer::new("n".repeat(MAX_LAYER_NAME_BYTES), longest_blend, 1.0).unwrap();
    layer.mask = Some(Mask::new());
    let doc =
        ImageDocument::from_restored_parts(MAX_DIM, MAX_DIM, vec![layer; MAX_LAYERS], u64::MAX)
            .unwrap();
    let text = encode_document(&doc, MAX_LAYERS - 1, longest_channel, true).unwrap();
    // Each layer wrote one-digit tile and mask counts here.
    let count_digits = MAX_LAYERS
        * (MAX_TOTAL_PIXEL_TILES.to_string().len() + MAX_TOTAL_MASK_TILES.to_string().len() - 2);

    let last = MAX_DIM.div_ceil(TILE_SIZE as u32) - 1;
    let line = |prefix: &str, compressed: usize| {
        let b64 = encode_base64(&vec![0; compressed]);
        assert!(decode_base64_strict(&b64, compressed).is_ok());
        format!("{prefix}{last},{last} {b64}\n").len()
    };
    assert_eq!(
        ARCHIVE_BYTES,
        text.len()
            + count_digits
            + MAX_TOTAL_PIXEL_TILES * line("tile=", MAX_COMPRESSED_RGBA_TILE_BYTES)
            + MAX_TOTAL_MASK_TILES * line("mtile=", MAX_COMPRESSED_MASK_TILE_BYTES)
    );
}

#[test]
fn dirty_tracking_sees_single_value_edits_in_a_large_document() {
    let layers = large_layers();
    let mut app = app_with(layers.clone());
    let set_layers = |app: &mut DesktopStudioApp, layers| {
        app.workspace.interactive.image_doc =
            Some(ImageDocument::from_restored_parts(WIDTH, HEIGHT, layers, 7).unwrap());
    };
    let dirty = |app: &DesktopStudioApp| app.dirty_documents().contains(&StudioDoc::ImageDoc);

    assert!(
        capture(&app).is_err(),
        "document must exceed the embedded size"
    );
    app.mark_project_saved();
    assert!(!dirty(&app));

    let mut pixel_edit = layers.clone();
    let mut tile = pixel_edit[1].tiles.tile_at(3, 1).unwrap().clone();
    tile.set_pixel(TILE_SIZE - 1, TILE_SIZE - 1, [0.0, 0.0, 0.0, 1.0])
        .unwrap();
    pixel_edit[1].tiles.write_tile(3, 1, tile);
    set_layers(&mut app, pixel_edit);
    assert!(dirty(&app));

    let mut mask_edit = layers.clone();
    let mask = mask_edit[1].mask.as_mut().unwrap();
    let mut values = mask.tile_at(3, 1).unwrap().to_vec();
    values[TILE_PIXEL_COUNT - 1] = 1.0;
    mask.write_tile(3, 1, values).unwrap();
    set_layers(&mut app, mask_edit);
    assert!(dirty(&app));

    set_layers(&mut app, layers);
    assert!(!dirty(&app), "restored content matches the saved baseline");

    // A project reopened from its archive text starts clean too.
    let text = capture_archive(&app).unwrap().unwrap();
    install(&mut app, prepare_archive(&text).unwrap());
    assert!(!dirty(&app));
}
