use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use desktop_studio::DesktopStudioApp;
use desktop_studio::image_import::{
    ExifOrientation, ImageImportError, ImportHistory, PictureFormat, decode_picture_bytes,
    decode_picture_file, default_decode_limits, import_picture_bytes_as_layer,
    import_picture_file_as_layer, parse_exif_orientation, undo_imported_layer,
};
use desktop_studio::project_docs;
use desktop_studio::studio_shell::ImageDocument;
use desktop_studio::studio_shell::image_doc::premul_linear_to_rgba8_srgb;
use mediaio::exr::{
    ExrBounds, ExrChannel, ExrCompression, ExrImage, ExrLayer, ExrLayout, ExrSamples, encode_exr,
};
use mediaio::image::{ColorTag, Image, SampleFormat};
use mediaio::jpeg::{ChromaSubsampling, JpegEncodeOptions, encode_jpeg};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, encode_png, encode_png_raw};
use raster::paint::BrushOptions;
use raster::paint::StylusDab;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "broadsword_w16d_{label}_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn build_tiff_exif(orientation: u16, little_endian: bool) -> Vec<u8> {
    let mut tiff = Vec::with_capacity(26);
    if little_endian {
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42_u16.to_le_bytes());
        tiff.extend_from_slice(&8_u32.to_le_bytes());
        tiff.extend_from_slice(&1_u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112_u16.to_le_bytes());
        tiff.extend_from_slice(&3_u16.to_le_bytes()); // SHORT
        tiff.extend_from_slice(&1_u32.to_le_bytes());
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&0_u16.to_le_bytes());
        tiff.extend_from_slice(&0_u32.to_le_bytes()); // next IFD = 0
    } else {
        tiff.extend_from_slice(b"MM");
        tiff.extend_from_slice(&42_u16.to_be_bytes());
        tiff.extend_from_slice(&8_u32.to_be_bytes());
        tiff.extend_from_slice(&1_u16.to_be_bytes());
        tiff.extend_from_slice(&0x0112_u16.to_be_bytes());
        tiff.extend_from_slice(&3_u16.to_be_bytes()); // SHORT
        tiff.extend_from_slice(&1_u32.to_be_bytes());
        tiff.extend_from_slice(&orientation.to_be_bytes());
        tiff.extend_from_slice(&0_u16.to_be_bytes());
        tiff.extend_from_slice(&0_u32.to_be_bytes()); // next IFD = 0
    }
    tiff
}

fn inject_jpeg_exif(jpeg: &[u8], orientation: u16, little_endian: bool) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    let tiff = build_tiff_exif(orientation, little_endian);
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let seg_len = u16::try_from(payload.len() + 2).expect("APP1 fits u16");

    let mut out = Vec::with_capacity(jpeg.len() + payload.len() + 4);
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn crc32_ieee(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn inject_png_exif(png: &[u8], orientation: u16, little_endian: bool) -> Vec<u8> {
    inject_png_chunk_after_ihdr(png, *b"eXIf", &build_tiff_exif(orientation, little_endian))
}

fn inject_png_chunk_after_ihdr(png: &[u8], chunk_type: [u8; 4], data: &[u8]) -> Vec<u8> {
    // Insert right after IHDR (8-byte sig + 4 len + 4 type + 13 data + 4 crc = 33 bytes).
    let insert_at = 33;
    let len = u32::try_from(data.len()).expect("chunk data fits u32");
    let crc = crc32_ieee(&chunk_type, data);

    let mut out = Vec::with_capacity(png.len() + data.len() + 12);
    out.extend_from_slice(&png[..insert_at]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&png[insert_at..]);
    out
}

fn make_rgba_png(width: u32, height: u32, rgba: Vec<u8>) -> Vec<u8> {
    let img = Image::new(width, height, 4, SampleFormat::U8, ColorTag::Srgb, rgba)
        .expect("valid RGBA image");
    encode_png(&img).expect("encode PNG")
}

fn make_rgb_jpeg(width: u32, height: u32, rgb: Vec<u8>) -> Vec<u8> {
    let img = Image::new(width, height, 3, SampleFormat::U8, ColorTag::Srgb, rgb)
        .expect("valid RGB image");
    encode_jpeg(
        &img,
        JpegEncodeOptions {
            quality: 98,
            subsampling: ChromaSubsampling::Yuv444,
        },
    )
    .expect("encode JPEG")
}

fn make_f32_exr(
    width: u32,
    height: u32,
    r: &[f32],
    g: &[f32],
    b: &[f32],
    a: Option<&[f32]>,
) -> Vec<u8> {
    let to_bits =
        |vals: &[f32]| ExrSamples::F32Bits(vals.iter().copied().map(f32::to_bits).collect());
    let mut channels = vec![
        ExrChannel {
            name: "R".into(),
            samples: to_bits(r),
        },
        ExrChannel {
            name: "G".into(),
            samples: to_bits(g),
        },
        ExrChannel {
            name: "B".into(),
            samples: to_bits(b),
        },
    ];
    if let Some(alpha) = a {
        channels.push(ExrChannel {
            name: "A".into(),
            samples: to_bits(alpha),
        });
    }
    encode_exr(&ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width,
            height,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width,
            height,
            compression: ExrCompression::Zip1,
            layout: ExrLayout::Scanlines,
            channels,
        }],
    })
    .expect("encode EXR")
}

fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127;
    let frac = bits & 0x007F_FFFF;
    if exp > 15 {
        return sign | 0x7C00;
    }
    if exp < -14 {
        return sign;
    }
    let h_exp = ((exp + 15) as u16) << 10;
    let h_frac = (frac >> 13) as u16;
    sign | h_exp | h_frac
}

fn assert_approx(actual: [f32; 4], expected: [f32; 4], eps: f32, label: &str) {
    for c in 0..4 {
        assert!(
            (actual[c] - expected[c]).abs() <= eps,
            "{label} channel {c}: actual={} expected={} (diff={})",
            actual[c],
            expected[c],
            (actual[c] - expected[c]).abs()
        );
    }
}

#[test]
fn png_imports_as_new_layer_preserving_alpha_and_orientation() {
    // 2x2 RGBA8:
    // top-left: opaque red, top-right: semi-transparent green (alpha=128)
    // bottom-left: fully transparent blue, bottom-right: opaque white
    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 128, // row 0 (top)
        0, 0, 255, 0, 255, 255, 255, 255, // row 1 (bottom)
    ];
    let png = make_rgba_png(2, 2, rgba);

    let bg = [20, 40, 200, 255];
    let mut doc = ImageDocument::with_background_srgb(2, 2, bg).unwrap();
    let baseline = doc.composite_rgba8_pixels().unwrap();
    let mut history = ImportHistory::default();

    let imported = import_picture_bytes_as_layer(
        &mut doc,
        &mut history,
        "overlay.png",
        &png,
        &default_decode_limits(),
    )
    .expect("import PNG");

    assert_eq!(imported.format, PictureFormat::Png);
    assert_eq!(imported.layer_index, 1);
    assert_eq!(imported.layer_name, "overlay.png");
    assert_eq!((imported.width, imported.height), (2, 2));
    assert!(imported.has_alpha);
    assert_eq!(imported.orientation, ExifOrientation::Normal);
    assert_eq!(doc.layer_count(), 2);

    // Check raw imported layer pixels directly (top-to-bottom + premultiplied alpha).
    let layer_tiles = &doc.layer(1).unwrap().tiles;
    let tile = layer_tiles.tile_at(0, 0).expect("tile (0,0)");
    let px = |x: usize, y: usize| tile.pixels()[y * 256 + x];
    assert_approx(px(0, 0), [1.0, 0.0, 0.0, 1.0], 1e-4, "top-left red");
    let a_half = 128.0 / 255.0;
    assert_approx(
        px(1, 0),
        [0.0, a_half, 0.0, a_half],
        1e-4,
        "top-right green@half",
    );
    assert_approx(
        px(0, 1),
        [0.0, 0.0, 0.0, 0.0],
        1e-6,
        "bottom-left transparent",
    );
    assert_approx(px(1, 1), [1.0, 1.0, 1.0, 1.0], 1e-4, "bottom-right white");

    // Composited bottom-left pixel preserves base background identically.
    let composited = doc.composite_rgba8_pixels().unwrap();
    assert_eq!(composited[0], [255, 0, 0, 255]);
    assert_eq!(composited[2], bg);
    assert_eq!(composited[3], [255, 255, 255, 255]);
    assert!(composited[1][1] > bg[1] && composited[1][2] < bg[2]);

    // Undo removes the imported layer cleanly and restores baseline composite.
    let removed = undo_imported_layer(&mut doc, &mut history).expect("undo PNG import");
    assert_eq!(removed.name, "overlay.png");
    assert_eq!(doc.layer_count(), 1);
    assert!(history.is_empty());
    assert_eq!(doc.composite_rgba8_pixels().unwrap(), baseline);
    assert_eq!(
        undo_imported_layer(&mut doc, &mut history).unwrap_err(),
        ImageImportError::UndoEmpty
    );
}

#[test]
fn png_indexed_trns_and_16bit_preserve_alpha() {
    // 2x1 indexed PNG with palette: idx 0 = red (alpha 0), idx 1 = blue (alpha 128)
    let palette = vec![255, 0, 0, 0, 0, 255];
    let trns = vec![0, 128];
    let indexed_png = encode_png_raw(
        2,
        1,
        8,
        &PngColorType::Indexed {
            palette_rgb: palette,
            trns_alpha: Some(trns),
        },
        &[0, 1],
    )
    .expect("encode indexed PNG");

    let pic = decode_picture_bytes(&indexed_png, &default_decode_limits()).expect("decode indexed");
    assert!(pic.has_alpha);
    assert_approx(
        pic.pixel(0, 0).unwrap(),
        [0.0, 0.0, 0.0, 0.0],
        1e-6,
        "indexed transparent",
    );
    let half = 128.0 / 255.0;
    assert_approx(
        pic.pixel(1, 0).unwrap(),
        [0.0, 0.0, half, half],
        1e-4,
        "indexed translucent",
    );

    // 1x1 16-bit RGBA PNG (big-endian on wire).
    let mut raw16 = Vec::new();
    for v in [65535_u16, 0, 32768, 32768] {
        raw16.extend_from_slice(&v.to_be_bytes());
    }
    let png16 = encode_png_raw(1, 1, 16, &PngColorType::Rgba, &raw16).expect("encode 16-bit PNG");
    let pic16 = decode_picture_bytes(&png16, &default_decode_limits()).expect("decode 16-bit");
    assert!(pic16.has_alpha);
    let p = pic16.pixel(0, 0).unwrap();
    let expected_a = 32768.0 / 65535.0;
    assert!((p[3] - expected_a).abs() < 1e-5);
    assert!((p[0] - expected_a).abs() < 1e-5);
    assert!(p[1].abs() < 1e-5);
}

#[test]
fn jpeg_imports_as_new_layer_and_preserves_orientation() {
    // 16x16 JPEG with 4 colored 8x8 quadrants (aligned to MCU blocks so JPEG preserves colors cleanly).
    let mut rgb = Vec::with_capacity(16 * 16 * 3);
    for y in 0..16 {
        for x in 0..16 {
            let color = match (x < 8, y < 8) {
                (true, true) => [240, 20, 20],    // top-left: red
                (false, true) => [20, 240, 20],   // top-right: green
                (true, false) => [20, 20, 240],   // bottom-left: blue
                (false, false) => [240, 240, 20], // bottom-right: yellow
            };
            rgb.extend_from_slice(&color);
        }
    }
    let jpeg = make_rgb_jpeg(16, 16, rgb);

    let mut doc = ImageDocument::with_background_srgb(16, 16, [0, 0, 0, 255]).unwrap();
    let mut history = ImportHistory::default();
    let imported = import_picture_bytes_as_layer(
        &mut doc,
        &mut history,
        "photo.jpg",
        &jpeg,
        &default_decode_limits(),
    )
    .expect("import JPEG");

    assert_eq!(imported.format, PictureFormat::Jpeg);
    assert!(!imported.has_alpha);
    assert_eq!(imported.orientation, ExifOrientation::Normal);
    assert_eq!(doc.layer_count(), 2);

    let comp = doc.composite_rgba8_pixels().unwrap();
    let px = |x: usize, y: usize| comp[y * 16 + x];
    assert!(
        px(2, 2)[0] > 200 && px(2, 2)[1] < 60 && px(2, 2)[3] == 255,
        "TL red"
    );
    assert!(
        px(13, 2)[1] > 200 && px(13, 2)[0] < 60 && px(13, 2)[3] == 255,
        "TR green"
    );
    assert!(
        px(2, 13)[2] > 200 && px(2, 13)[0] < 60 && px(2, 13)[3] == 255,
        "BL blue"
    );
    assert!(
        px(13, 13)[0] > 200 && px(13, 13)[1] > 200 && px(13, 13)[2] < 60,
        "BR yellow"
    );
}

#[test]
fn exif_orientation_transforms_match_spec_for_jpeg_and_png() {
    // Distinct 2x3 PNG (width=2, height=3):
    // A=(0,0) Red,    B=(1,0) Green
    // C=(0,1) Blue,   D=(1,1) Yellow
    // E=(0,2) Cyan,   F=(1,2) Magenta
    let a = [255, 0, 0, 255];
    let b = [0, 255, 0, 255];
    let c = [0, 0, 255, 255];
    let d = [255, 255, 0, 255];
    let e = [0, 255, 255, 255];
    let f = [255, 0, 255, 255];
    let rgba: Vec<u8> = [a, b, c, d, e, f].into_iter().flatten().collect();
    let base_png = make_rgba_png(2, 3, rgba);

    let limits = default_decode_limits();

    // Test both endiannesses on all 8 EXIF orientations via PNG eXIf.
    struct OrientCase {
        orient: u16,
        out_w: u32,
        out_h: u32,
        corners: [[u8; 4]; 4], // [TL, TR, BL, BR]
    }
    let cases = [
        OrientCase {
            orient: 1,
            out_w: 2,
            out_h: 3,
            corners: [a, b, e, f],
        },
        OrientCase {
            orient: 2,
            out_w: 2,
            out_h: 3,
            corners: [b, a, f, e],
        },
        OrientCase {
            orient: 3,
            out_w: 2,
            out_h: 3,
            corners: [f, e, b, a],
        },
        OrientCase {
            orient: 4,
            out_w: 2,
            out_h: 3,
            corners: [e, f, a, b],
        },
        OrientCase {
            orient: 5,
            out_w: 3,
            out_h: 2,
            corners: [a, e, b, f],
        },
        OrientCase {
            orient: 6,
            out_w: 3,
            out_h: 2,
            corners: [e, a, f, b],
        },
        OrientCase {
            orient: 7,
            out_w: 3,
            out_h: 2,
            corners: [f, b, e, a],
        },
        OrientCase {
            orient: 8,
            out_w: 3,
            out_h: 2,
            corners: [b, f, a, e],
        },
    ];

    for case in &cases {
        let (orient, ew, eh) = (case.orient, case.out_w, case.out_h);
        let [tl, tr, bl, br] = case.corners;
        for &le in &[true, false] {
            let png = inject_png_exif(&base_png, orient, le);
            assert_eq!(
                parse_exif_orientation(&png, PictureFormat::Png).as_u16(),
                orient
            );
            let pic = decode_picture_bytes(&png, &limits).expect("decode oriented PNG");
            assert_eq!((pic.width, pic.height), (ew, eh), "orient={orient} le={le}");
            assert_eq!(pic.orientation.as_u16(), orient);

            let got = |x, y| premul_linear_to_rgba8_srgb(pic.pixel(x, y).unwrap());
            assert_eq!(got(0, 0), tl, "orient={orient} le={le} TL");
            assert_eq!(got(ew - 1, 0), tr, "orient={orient} le={le} TR");
            assert_eq!(got(0, eh - 1), bl, "orient={orient} le={le} BL");
            assert_eq!(got(ew - 1, eh - 1), br, "orient={orient} le={le} BR");
        }
    }

    // Verify JPEG APP1 EXIF orientation (90° CW: 8x16 -> 16x8, red top-left rotates to top-right).
    let mut rgb = Vec::with_capacity(8 * 16 * 3);
    for y in 0..16 {
        for _x in 0..8 {
            if y < 8 {
                rgb.extend_from_slice(&[240, 20, 20]); // top half red
            } else {
                rgb.extend_from_slice(&[20, 20, 240]); // bottom half blue
            }
        }
    }
    let base_jpeg = make_rgb_jpeg(8, 16, rgb);
    let rot_jpeg = inject_jpeg_exif(&base_jpeg, 6, true);
    assert_eq!(
        parse_exif_orientation(&rot_jpeg, PictureFormat::Jpeg),
        ExifOrientation::Rotate90Cw
    );
    let pic = decode_picture_bytes(&rot_jpeg, &limits).expect("decode rotated JPEG");
    assert_eq!((pic.width, pic.height), (16, 8));
    let left_px = premul_linear_to_rgba8_srgb(pic.pixel(2, 4).unwrap());
    let right_px = premul_linear_to_rgba8_srgb(pic.pixel(13, 4).unwrap());
    assert!(
        left_px[2] > 200 && left_px[0] < 60,
        "rotated left should be blue, got {left_px:?}"
    );
    assert!(
        right_px[0] > 200 && right_px[2] < 60,
        "rotated right should be red, got {right_px:?}"
    );
}

#[test]
fn exr_imports_linear_rgba_f32_and_f16_preserving_alpha_and_clamping_extremes() {
    // 2x2 f32 EXR:
    // (0,0): premul (0.4, 0.2, 0.0, 0.5)
    // (1,0): opaque (0.8, 0.1, 0.2, 1.0)
    // (0,1): transparent (0.0, 0.0, 0.0, 0.0)
    // (1,1): extreme HDR / NaN / neg values safely clamped to [0, alpha]
    let exr = make_f32_exr(
        2,
        2,
        &[0.4, 0.8, 0.0, 5.0],
        &[0.2, 0.1, 0.0, f32::NAN],
        &[0.0, 0.2, 0.0, -2.0],
        Some(&[0.5, 1.0, 0.0, 0.75]),
    );

    let mut doc = ImageDocument::with_background_srgb(2, 2, [0, 0, 255, 255]).unwrap();
    let mut history = ImportHistory::default();
    let imported = import_picture_bytes_as_layer(
        &mut doc,
        &mut history,
        "plate.exr",
        &exr,
        &default_decode_limits(),
    )
    .expect("import EXR");

    assert_eq!(imported.format, PictureFormat::Exr);
    assert!(imported.has_alpha);
    assert_eq!((imported.width, imported.height), (2, 2));
    assert_eq!(doc.layer_count(), 2);

    let tile = doc.layer(1).unwrap().tiles.tile_at(0, 0).unwrap();
    let px = |x: usize, y: usize| tile.pixels()[y * 256 + x];
    assert_approx(px(0, 0), [0.4, 0.2, 0.0, 0.5], 1e-6, "EXR premul");
    assert_approx(px(1, 0), [0.8, 0.1, 0.2, 1.0], 1e-6, "EXR opaque");
    assert_approx(px(0, 1), [0.0, 0.0, 0.0, 0.0], 1e-6, "EXR transparent");
    assert_approx(px(1, 1), [0.75, 0.0, 0.0, 0.75], 1e-6, "EXR clamped");

    // Verify bottom-left transparent pixel leaves blue base untouched.
    let comp = doc.composite_rgba8_pixels().unwrap();
    assert_eq!(comp[2], [0, 0, 255, 255]);

    // f16 Y + A EXR.
    let exr_f16 = encode_exr(&ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width: 2,
            height: 1,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width: 2,
            height: 1,
            compression: ExrCompression::Rle,
            layout: ExrLayout::Scanlines,
            channels: vec![
                ExrChannel {
                    name: "Y".into(),
                    samples: ExrSamples::F16Bits(vec![f32_to_f16_bits(0.25), f32_to_f16_bits(0.5)]),
                },
                ExrChannel {
                    name: "A".into(),
                    samples: ExrSamples::F16Bits(vec![f32_to_f16_bits(0.5), f32_to_f16_bits(1.0)]),
                },
            ],
        }],
    })
    .expect("encode f16 YA EXR");
    let pic = decode_picture_bytes(&exr_f16, &default_decode_limits()).expect("decode f16 YA EXR");
    assert!(pic.has_alpha);
    assert_approx(
        pic.pixel(0, 0).unwrap(),
        [0.25, 0.25, 0.25, 0.5],
        1e-3,
        "EXR f16 YA 0",
    );
    assert_approx(
        pic.pixel(1, 0).unwrap(),
        [0.5, 0.5, 0.5, 1.0],
        1e-3,
        "EXR f16 YA 1",
    );
}

#[test]
fn oversized_files_and_dimensions_are_refused_cleanly() {
    let dir = TempDirGuard::new("limits");
    let tight = DecodeLimits {
        max_width: 16,
        max_height: 16,
        max_pixels: 200,
        max_bytes: 512,
        ..default_decode_limits()
    };

    // 1. Oversized file on disk rejected before reading whole buffer.
    let big_path = dir.path.join("huge.png");
    let mut big = Vec::from(*b"\x89PNG\r\n\x1a\n");
    big.resize(1024, 0);
    fs::write(&big_path, &big).unwrap();
    assert!(matches!(
        decode_picture_file(&big_path, &tight),
        Err(ImageImportError::LimitsExceeded(_))
    ));
    assert!(matches!(
        decode_picture_bytes(&big, &tight),
        Err(ImageImportError::LimitsExceeded(_))
    ));

    // 2. Small encoded PNG exceeding max_width/max_height.
    let wide_png = make_rgba_png(32, 4, vec![128; 32 * 4 * 4]);
    assert!(wide_png.len() <= tight.max_bytes);
    assert!(matches!(
        decode_picture_bytes(&wide_png, &tight),
        Err(ImageImportError::LimitsExceeded(_))
    ));

    // 3. Small encoded PNG within max_width/max_height but exceeding max_pixels (15x15=225 > 200).
    let px_png = make_rgba_png(15, 15, vec![128; 15 * 15 * 4]);
    assert!(matches!(
        decode_picture_bytes(&px_png, &tight),
        Err(ImageImportError::LimitsExceeded(_))
    ));

    // 4. JPEG exceeding limits.
    let wide_jpeg = make_rgb_jpeg(32, 4, vec![100; 32 * 4 * 3]);
    assert!(matches!(
        decode_picture_bytes(&wide_jpeg, &tight),
        Err(ImageImportError::LimitsExceeded(_))
    ));

    // 5. EXR exceeding limits.
    let wide_exr = make_f32_exr(32, 2, &[0.5; 64], &[0.5; 64], &[0.5; 64], Some(&[1.0; 64]));
    assert!(matches!(
        decode_picture_bytes(&wide_exr, &tight),
        Err(ImageImportError::LimitsExceeded(_))
    ));

    // 6. Oriented dimensions exceeding asymmetric max_width / max_height.
    let asym = DecodeLimits {
        max_width: 4,
        max_height: 8,
        max_pixels: 64,
        max_bytes: 4096,
        ..default_decode_limits()
    };
    let tall_png = make_rgba_png(4, 6, vec![200; 4 * 6 * 4]);
    let rotated_png = inject_png_exif(&tall_png, 6, true); // becomes 6x4 > max_width=4
    assert!(matches!(
        decode_picture_bytes(&rotated_png, &asym),
        Err(ImageImportError::LimitsExceeded(_))
    ));

    // 7. Unsupported magic bytes & malformed EXIF never panic.
    assert_eq!(
        decode_picture_bytes(b"NOT_AN_IMAGE", &default_decode_limits()).unwrap_err(),
        ImageImportError::UnsupportedFormat
    );
    assert_eq!(
        parse_exif_orientation(
            &[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x04, 0x45],
            PictureFormat::Jpeg
        ),
        ExifOrientation::Normal
    );
}

#[test]
fn desktop_studio_app_file_import_and_lifo_undo() {
    let dir = TempDirGuard::new("app_undo");
    let png_path = dir.path.join("layer_a.png");
    let jpg_path = dir.path.join("layer_b.jpg");
    let exr_path = dir.path.join("layer_c.exr");

    fs::write(&png_path, make_rgba_png(4, 4, [255, 0, 0, 255].repeat(16))).unwrap();
    fs::write(&jpg_path, make_rgb_jpeg(4, 4, [0, 255, 0].repeat(16))).unwrap();
    fs::write(
        &exr_path,
        make_f32_exr(4, 4, &[0.0; 16], &[0.0; 16], &[1.0; 16], Some(&[1.0; 16])),
    )
    .unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    let limits = default_decode_limits();

    let a = app
        .import_image_file(&png_path, &limits)
        .expect("import PNG file");
    assert_eq!(a.layer_index, 1);
    assert_eq!(a.layer_name, "layer_a.png");
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 1);
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer_count(),
        2
    );

    let b = app
        .import_image_file(&jpg_path, &limits)
        .expect("import JPEG file");
    assert_eq!(b.layer_index, 2);
    assert_eq!(b.layer_name, "layer_b.jpg");
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 2);

    let c = app
        .import_image_file(&exr_path, &limits)
        .expect("import EXR file");
    assert_eq!(c.layer_index, 3);
    assert_eq!(c.layer_name, "layer_c.exr");
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer_count(),
        4
    );

    // Undo LIFO removes C, then B, then A, restoring active layer index each step.
    assert_eq!(app.undo_image_import().unwrap().name, "layer_c.exr");
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 2);
    assert_eq!(app.undo_image_import().unwrap().name, "layer_b.jpg");
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 1);
    assert_eq!(app.undo_image_import().unwrap().name, "layer_a.png");
    assert_eq!(app.workspace.interactive.active_image_layer_index(), 0);
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer_count(),
        1
    );
    assert_eq!(
        app.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );

    // Direct helper file import onto standalone ImageDocument.
    let mut doc = ImageDocument::new(4, 4).unwrap();
    let mut history = ImportHistory::default();
    let r = import_picture_file_as_layer(&mut doc, &mut history, &png_path, &limits).unwrap();
    assert_eq!(r.layer_index, 1);
    assert_eq!(doc.layer_count(), 2);
    let _ = undo_imported_layer(&mut doc, &mut history).unwrap();
    assert_eq!(doc.layer_count(), 1);
}

#[test]
fn multi_tile_image_preserves_pixels_across_tile_boundaries() {
    let w = 260_u32;
    let h = 258_u32;
    let mut rgba = vec![0_u8; (w * h * 4) as usize];
    let set = |buf: &mut [u8], x: u32, y: u32, px: [u8; 4]| {
        let i = ((y * w + x) * 4) as usize;
        buf[i..i + 4].copy_from_slice(&px);
    };
    set(&mut rgba, 0, 0, [10, 20, 30, 255]);
    set(&mut rgba, 255, 255, [40, 50, 60, 255]);
    set(&mut rgba, 256, 0, [70, 80, 90, 200]);
    set(&mut rgba, 259, 257, [200, 150, 100, 180]);

    let png = make_rgba_png(w, h, rgba);
    let pic = decode_picture_bytes(&png, &default_decode_limits()).expect("decode multi-tile PNG");
    assert_eq!((pic.width, pic.height), (w, h));
    assert_eq!(
        premul_linear_to_rgba8_srgb(pic.pixel(0, 0).unwrap()),
        [10, 20, 30, 255]
    );
    assert_eq!(
        premul_linear_to_rgba8_srgb(pic.pixel(255, 255).unwrap()),
        [40, 50, 60, 255]
    );
    assert_eq!(
        premul_linear_to_rgba8_srgb(pic.pixel(256, 0).unwrap()),
        [70, 80, 90, 200]
    );
    assert_eq!(
        premul_linear_to_rgba8_srgb(pic.pixel(259, 257).unwrap()),
        [200, 150, 100, 180]
    );
    // Verify sparse interior pixel in tile (0,1) stays transparent.
    assert_eq!(pic.pixel(10, 257).unwrap(), [0.0; 4]);
}

#[test]
fn project_save_limits_refused_before_mutation_and_valid_import_saves() {
    let limits = default_decode_limits(); // standard_4k allows up to 8192 px

    // 1. Valid import into fresh app succeeds and round-trips through project_docs::capture_all.
    let mut app = DesktopStudioApp::new_cpu_preview();
    let valid_png = make_rgba_png(8, 8, [255, 0, 0, 255].repeat(64));
    let imported = app
        .import_image_bytes("valid.png", &valid_png, &limits)
        .expect("valid import should succeed");
    assert_eq!(imported.layer_index, 1);

    let mut session = app.capture_session();
    project_docs::capture_all(&app, &mut session).expect("project save after import");
    let prepared = project_docs::prepare_all(&session).expect("prepare saved project");
    let saved_doc = prepared
        .image_doc
        .as_ref()
        .expect("image_doc present")
        .document();
    assert_eq!(saved_doc.layer_count(), 2);
    assert_eq!(saved_doc.layer(1).unwrap().name, "valid.png");

    // 2. Oversized dimension (> 4096 px) refused cleanly before creating image_doc.
    let mut fresh_app = DesktopStudioApp::new_cpu_preview();
    let over_dim_png = make_rgba_png(4097, 1, vec![255; 4097 * 4]);
    let err = fresh_app
        .import_image_bytes("too_wide.png", &over_dim_png, &limits)
        .unwrap_err();
    assert!(
        matches!(err, ImageImportError::LimitsExceeded(_)),
        "expected LimitsExceeded, got {err:?}"
    );
    assert!(fresh_app.workspace.interactive.image_doc.is_none());
    assert_eq!(
        fresh_app.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );

    // 3. Total pixel tile limit (> 256 tiles) refused cleanly without mutating doc.
    // Default Habit paint canvas is 64x64 opaque, so a 4096x4096 photo would yield 256 + 256 tiles.
    let mut opaque_app = DesktopStudioApp::new_cpu_preview();
    let full_4k = make_rgba_png(4096, 4096, vec![255; 4096 * 4096 * 4]);
    let err = opaque_app
        .import_image_bytes("full_4k.png", &full_4k, &limits)
        .unwrap_err();
    assert!(
        matches!(err, ImageImportError::LimitsExceeded(_)),
        "expected tile LimitsExceeded on fresh opaque app, got {err:?}"
    );
    assert!(opaque_app.workspace.interactive.image_doc.is_none());

    // On a transparent 1024x1024 doc (4x4 = 16 tiles per opaque layer), 16 layers fit (256 tiles),
    // and the 17th non-empty layer (272 tiles) is refused cleanly without mutating the document.
    let mut tile_doc = ImageDocument::new(1024, 1024).unwrap();
    let mut tile_history = ImportHistory::default();
    let tile_png = make_rgba_png(1024, 1024, vec![255; 1024 * 1024 * 4]);
    for i in 0..16 {
        import_picture_bytes_as_layer(
            &mut tile_doc,
            &mut tile_history,
            format!("t{i}.png"),
            &tile_png,
            &limits,
        )
        .expect("layer within 256-tile budget");
    }
    let count_before = tile_doc.layer_count();
    let hist_before = tile_history.len();
    let err = import_picture_bytes_as_layer(
        &mut tile_doc,
        &mut tile_history,
        "overflow.png",
        &tile_png,
        &limits,
    )
    .unwrap_err();
    assert!(
        matches!(err, ImageImportError::LimitsExceeded(_)),
        "expected tile LimitsExceeded, got {err:?}"
    );
    assert_eq!(tile_doc.layer_count(), count_before);
    assert_eq!(tile_history.len(), hist_before);

    // 4. Layer count limit (max 64 layers) refused cleanly before mutation.
    let mut layer_doc = ImageDocument::new(8, 8).unwrap();
    let mut layer_history = ImportHistory::default();
    let tiny_png = make_rgba_png(8, 8, [0, 255, 0, 255].repeat(64));
    for i in 1..64 {
        layer_doc
            .add_layer(format!("L{i}"), raster::layer::BlendMode::Normal, 1.0)
            .unwrap();
    }
    assert_eq!(layer_doc.layer_count(), 64);
    let err = import_picture_bytes_as_layer(
        &mut layer_doc,
        &mut layer_history,
        "layer_65.png",
        &tiny_png,
        &limits,
    )
    .unwrap_err();
    assert!(
        matches!(err, ImageImportError::LimitsExceeded(_)),
        "expected layer-count LimitsExceeded, got {err:?}"
    );
    assert_eq!(layer_doc.layer_count(), 64);
    assert!(layer_history.is_empty());

    // 5. Layer name limit (max 1024 bytes) refused cleanly before mutation.
    let mut name_doc = ImageDocument::new(8, 8).unwrap();
    let mut name_history = ImportHistory::default();
    let long_name = "a".repeat(1025);
    let err = import_picture_bytes_as_layer(
        &mut name_doc,
        &mut name_history,
        long_name,
        &tiny_png,
        &limits,
    )
    .unwrap_err();
    assert!(matches!(err, ImageImportError::LimitsExceeded(_)));
    assert_eq!(name_doc.layer_count(), 1);
    assert!(name_history.is_empty());
}

#[test]
fn import_undo_is_tied_to_document_and_layer_identity() {
    let limits = default_decode_limits();
    let png = make_rgba_png(8, 8, [255, 128, 0, 255].repeat(64));

    // 1. Replacing document with another doc of identical dimensions/layer count refuses and clears.
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.import_image_bytes("photo.png", &png, &limits).unwrap();
    let mut other_doc = ImageDocument::new(8, 8).unwrap();
    other_doc
        .add_layer("photo.png", raster::layer::BlendMode::Normal, 1.0)
        .unwrap();
    app.workspace.interactive.image_doc = Some(other_doc);
    app.workspace.interactive.image_active_layer = 1;

    let err = app.undo_image_import().unwrap_err();
    assert!(matches!(err, ImageImportError::UndoMismatch { .. }));
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer_count(),
        2
    );
    // Subsequent undo sees history was cleared.
    assert_eq!(
        app.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );

    // 2. Setting image_doc to None refuses and clears stale history.
    app.workspace.interactive.image_doc = Some(ImageDocument::new(8, 8).unwrap());
    app.import_image_bytes("photo.png", &png, &limits).unwrap();
    app.workspace.interactive.image_doc = None;
    assert!(matches!(
        app.undo_image_import().unwrap_err(),
        ImageImportError::UndoMismatch { .. }
    ));
    assert_eq!(
        app.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );

    // 3. Same document, imported layer replaced by unrelated layer with same name -> refused.
    let mut doc = ImageDocument::new(8, 8).unwrap();
    let mut history = ImportHistory::default();
    import_picture_bytes_as_layer(&mut doc, &mut history, "same.png", &png, &limits).unwrap();
    let _ = doc.remove_layer(1).unwrap();
    doc.add_layer("same.png", raster::layer::BlendMode::Normal, 1.0)
        .unwrap();
    assert!(matches!(
        undo_imported_layer(&mut doc, &mut history).unwrap_err(),
        ImageImportError::UndoMismatch { .. }
    ));
    assert_eq!(doc.layer_count(), 2);
    assert!(history.is_empty());

    // 4. Reloaded project via prepare_all assigns a new doc_id, so prior undo entries cannot match.
    let mut app2 = DesktopStudioApp::new_cpu_preview();
    app2.import_image_bytes("saved.png", &png, &limits).unwrap();
    let mut session = app2.capture_session();
    project_docs::capture_all(&app2, &mut session).unwrap();
    let prepared = project_docs::prepare_all(&session).unwrap();
    app2.workspace.interactive.image_doc = Some(prepared.image_doc.unwrap().document().clone());
    assert!(matches!(
        app2.undo_image_import().unwrap_err(),
        ImageImportError::UndoMismatch { .. }
    ));
    assert_eq!(
        app2.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer_count(),
        2
    );
}

#[test]
fn paint_undo_redo_and_habit_sync_preserved_across_import_and_undo() {
    let limits = default_decode_limits();
    let png = make_rgba_png(64, 64, [0, 255, 0, 255].repeat(64 * 64));

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.ensure_image_doc(64, 64).unwrap();
    let opts = BrushOptions {
        size_scale: 1.0,
        hardness: 1.0,
        opacity_scale: 1.0,
        stabilize: false,
    };
    let dab1 = [StylusDab {
        center: [16.0, 16.0],
        pressure: 1.0,
        tilt_x: 0.0,
        tilt_y: 0.0,
        rotation: 0.0,
    }];
    let dab2 = [StylusDab {
        center: [48.0, 48.0],
        pressure: 1.0,
        tilt_x: 0.0,
        tilt_y: 0.0,
        rotation: 0.0,
    }];

    {
        let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
        doc.paint_stylus_stroke(0, &dab1, [255, 0, 0, 255], opts)
            .unwrap();
        doc.paint_stylus_stroke(0, &dab2, [0, 0, 255, 255], opts)
            .unwrap();
        // Leave 1 stroke on undo and 1 stroke on redo.
        assert!(doc.undo().is_some());
        assert_eq!(doc.undo_len(), 1);
        assert_eq!(doc.redo_len(), 1);
    }

    let base_before_px = app
        .workspace
        .interactive
        .image_doc
        .as_ref()
        .unwrap()
        .composite_rgba8_pixels()
        .unwrap();

    app.import_image_bytes("overlay.png", &png, &limits)
        .expect("import overlay");
    {
        let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
        assert_eq!(doc.undo_len(), 1, "import must preserve paint undo stack");
        assert_eq!(doc.redo_len(), 1, "import must preserve paint redo stack");
    }

    // Paint an extra stroke on the imported layer itself; undoing import must drop only that layer's revision.
    app.workspace
        .interactive
        .image_doc
        .as_mut()
        .unwrap()
        .paint_stylus_stroke(1, &dab2, [255, 255, 0, 255], opts)
        .unwrap();
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .undo_len(),
        2
    );

    let removed = app.undo_image_import().expect("undo overlay import");
    assert_eq!(removed.name, "overlay.png");
    let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
    assert_eq!(
        doc.undo_len(),
        1,
        "undo import must preserve surviving layer undo stack"
    );
    assert_eq!(doc.redo_len(), 0);
    assert_eq!(doc.layer_count(), 1);
    assert_eq!(doc.composite_rgba8_pixels().unwrap(), base_before_px);

    // Exiting Image Studio mode sees undo_len() > 0 and syncs Base stroke back to Habit paint canvas.
    let before_exit_px = app.workspace.interactive.paint.pixels[16 * 64 + 16];
    assert_ne!(before_exit_px, [255, 0, 0, 255]);
    app.workspace
        .interactive
        .disable_image_doc()
        .expect("exit image doc");
    assert_eq!(
        app.workspace.interactive.paint.pixels[16 * 64 + 16],
        [255, 0, 0, 255],
        "painted stroke must sync back to Habit canvas"
    );

    // Also verify redo stack is preserved when no stroke was painted on the imported layer.
    let mut doc2 = ImageDocument::new(64, 64).unwrap();
    let mut hist2 = ImportHistory::default();
    doc2.paint_stylus_stroke(0, &dab1, [255, 0, 0, 255], opts)
        .unwrap();
    doc2.paint_stylus_stroke(0, &dab2, [0, 0, 255, 255], opts)
        .unwrap();
    assert!(doc2.undo().is_some());
    assert_eq!(doc2.undo_len(), 1);
    assert_eq!(doc2.redo_len(), 1);
    import_picture_bytes_as_layer(&mut doc2, &mut hist2, "layer.png", &png, &limits).unwrap();
    assert_eq!(doc2.undo_len(), 1);
    assert_eq!(doc2.redo_len(), 1);
    undo_imported_layer(&mut doc2, &mut hist2).unwrap();
    assert_eq!(doc2.undo_len(), 1);
    assert_eq!(doc2.redo_len(), 1);
    assert!(doc2.redo().is_some());
    assert_eq!(doc2.undo_len(), 2);
}

#[test]
fn first_import_preserves_existing_habit_artwork_on_base_layer() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert!(app.workspace.interactive.image_doc.is_none());

    // Paint distinctive magenta & cyan artwork into the 64x64 Habit canvas.
    let magenta = [255, 0, 255, 255];
    let cyan = [0, 255, 255, 255];
    app.workspace.interactive.paint.pixels.fill(cyan);
    app.workspace.interactive.paint.pixels[0] = magenta;

    // Import a 64x64 PNG with transparent top-left pixel and opaque red top-right pixel.
    let mut rgba = vec![0_u8; 64 * 64 * 4];
    rgba[4..8].copy_from_slice(&[255, 0, 0, 255]); // (1,0) opaque red
    let png = make_rgba_png(64, 64, rgba);

    app.import_image_bytes("overlay.png", &png, &default_decode_limits())
        .expect("first import");

    let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
    assert_eq!(doc.layer_count(), 2);
    let comp = doc.composite_rgba8_pixels().unwrap();
    assert_eq!(
        comp[0], magenta,
        "Habit artwork visible through transparent imported pixel"
    );
    assert_eq!(
        comp[1],
        [255, 0, 0, 255],
        "imported opaque pixel covers base"
    );
    assert_eq!(comp[63], cyan, "Habit artwork preserved across base layer");

    app.undo_image_import().unwrap();
    let after_undo = app
        .workspace
        .interactive
        .image_doc
        .as_ref()
        .unwrap()
        .composite_rgba8_pixels()
        .unwrap();
    assert_eq!(after_undo[0], magenta);
    assert_eq!(after_undo[1], cyan);
}

#[test]
fn png_greyscale_and_rgb_trns_preserve_transparency() {
    let limits = default_decode_limits();

    // 1. Greyscale 8-bit PNG with tRNS key = 42.
    let base_grey8 = encode_png_raw(3, 1, 8, &PngColorType::Grey, &[42, 200, 42]).unwrap();
    let trns_grey8 = inject_png_chunk_after_ihdr(&base_grey8, *b"tRNS", &42_u16.to_be_bytes());
    let pic_g8 = decode_picture_bytes(&trns_grey8, &limits).expect("decode grey8 tRNS");
    assert!(pic_g8.has_alpha);
    assert_eq!(pic_g8.pixel(0, 0).unwrap(), [0.0; 4]);
    assert_eq!(pic_g8.pixel(2, 0).unwrap(), [0.0; 4]);
    assert_eq!(
        premul_linear_to_rgba8_srgb(pic_g8.pixel(1, 0).unwrap()),
        [200, 200, 200, 255]
    );

    // 2. Greyscale 16-bit PNG with tRNS key = 12345.
    let mut g16_data = Vec::new();
    for v in [12345_u16, 65535_u16] {
        g16_data.extend_from_slice(&v.to_be_bytes());
    }
    let base_grey16 = encode_png_raw(2, 1, 16, &PngColorType::Grey, &g16_data).unwrap();
    let trns_grey16 = inject_png_chunk_after_ihdr(&base_grey16, *b"tRNS", &12345_u16.to_be_bytes());
    let pic_g16 = decode_picture_bytes(&trns_grey16, &limits).expect("decode grey16 tRNS");
    assert!(pic_g16.has_alpha);
    assert_eq!(pic_g16.pixel(0, 0).unwrap(), [0.0; 4]);
    assert_approx(
        pic_g16.pixel(1, 0).unwrap(),
        [1.0, 1.0, 1.0, 1.0],
        1e-4,
        "g16 opaque",
    );

    // 3. RGB 8-bit PNG with tRNS key = (10, 20, 30).
    let rgb8_data = [10, 20, 30, 255, 0, 0, 10, 20, 31];
    let base_rgb8 = encode_png_raw(3, 1, 8, &PngColorType::Rgb, &rgb8_data).unwrap();
    let mut rgb8_key = Vec::new();
    for v in [10_u16, 20_u16, 30_u16] {
        rgb8_key.extend_from_slice(&v.to_be_bytes());
    }
    let trns_rgb8 = inject_png_chunk_after_ihdr(&base_rgb8, *b"tRNS", &rgb8_key);
    let pic_r8 = decode_picture_bytes(&trns_rgb8, &limits).expect("decode rgb8 tRNS");
    assert!(pic_r8.has_alpha);
    assert_eq!(pic_r8.pixel(0, 0).unwrap(), [0.0; 4]);
    assert_eq!(
        premul_linear_to_rgba8_srgb(pic_r8.pixel(1, 0).unwrap()),
        [255, 0, 0, 255]
    );
    assert_eq!(
        premul_linear_to_rgba8_srgb(pic_r8.pixel(2, 0).unwrap()),
        [10, 20, 31, 255]
    );

    // 4. RGB 16-bit PNG with tRNS key = (1000, 2000, 3000).
    let mut rgb16_data = Vec::new();
    for v in [1000_u16, 2000, 3000, 0, 65535, 0] {
        rgb16_data.extend_from_slice(&v.to_be_bytes());
    }
    let base_rgb16 = encode_png_raw(2, 1, 16, &PngColorType::Rgb, &rgb16_data).unwrap();
    let mut rgb16_key = Vec::new();
    for v in [1000_u16, 2000_u16, 3000_u16] {
        rgb16_key.extend_from_slice(&v.to_be_bytes());
    }
    let trns_rgb16 = inject_png_chunk_after_ihdr(&base_rgb16, *b"tRNS", &rgb16_key);
    let pic_r16 = decode_picture_bytes(&trns_rgb16, &limits).expect("decode rgb16 tRNS");
    assert!(pic_r16.has_alpha);
    assert_eq!(pic_r16.pixel(0, 0).unwrap(), [0.0; 4]);
    assert_approx(
        pic_r16.pixel(1, 0).unwrap(),
        [0.0, 1.0, 0.0, 1.0],
        1e-4,
        "rgb16 opaque",
    );

    // 5. Verify compositing preserves base color behind tRNS transparent pixels.
    let bg = [0, 50, 200, 255];
    let mut doc = ImageDocument::with_background_srgb(3, 1, bg).unwrap();
    let mut history = ImportHistory::default();
    import_picture_bytes_as_layer(&mut doc, &mut history, "trns.png", &trns_rgb8, &limits).unwrap();
    let comp = doc.composite_rgba8_pixels().unwrap();
    assert_eq!(comp[0], bg);
    assert_eq!(comp[1], [255, 0, 0, 255]);
    assert_eq!(comp[2], [10, 20, 31, 255]);
}

fn make_noisy_rgba_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next_u8 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 24) as u8
    };
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        rgba.push(next_u8());
        rgba.push(next_u8());
        rgba.push(next_u8());
        rgba.push(255);
    }
    rgba
}

#[test]
fn encoded_8mib_save_cap_refuses_noisy_import_without_mutating_state() {
    let limits = default_decode_limits();

    // 1024x768 noisy image passes dimension (<=4096), layer (<=64), and tile (12<=256)
    // checks, yet encodes to ~16 MiB as RLE f32 RGBA + base64 (> 8 MiB save cap).
    let noisy_png = make_rgba_png(1024, 768, make_noisy_rgba_bytes(1024, 768));

    // 1. Fresh DesktopStudioApp stays with image_doc = None and empty import history.
    let mut fresh_app = DesktopStudioApp::new_cpu_preview();
    let err = fresh_app
        .import_image_bytes("noisy_1024x768.png", &noisy_png, &limits)
        .unwrap_err();
    assert!(
        matches!(err, ImageImportError::LimitsExceeded(_)),
        "expected LimitsExceeded for noisy 1024x768 import, got {err:?}"
    );
    assert!(fresh_app.workspace.interactive.image_doc.is_none());
    assert_eq!(
        fresh_app.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );

    // 2. Existing DesktopStudioApp with a valid 1024x768 layer, active stroke, and history is untouched.
    let mut app = DesktopStudioApp::new_cpu_preview();
    let solid_valid_png = make_rgba_png(1024, 768, [40, 180, 90, 255].repeat(1024 * 768));
    let ok = app
        .import_image_bytes("valid_first.png", &solid_valid_png, &limits)
        .expect("valid saveable import should succeed");
    assert_eq!(ok.layer_index, 1);

    let mut valid_session = app.capture_session();
    project_docs::capture_all(&app, &mut valid_session)
        .expect("capture_all succeeds after valid import");

    {
        let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
        let opts = BrushOptions {
            size_scale: 1.0,
            hardness: 1.0,
            opacity_scale: 1.0,
            stabilize: true,
        };
        doc.begin_interactive_stroke(0, [255, 0, 0, 255], opts)
            .unwrap();
        doc.push_interactive_dab(StylusDab {
            center: [2.0, 2.0],
            pressure: 1.0,
            tilt_x: 0.0,
            tilt_y: 0.0,
            rotation: 0.0,
        })
        .unwrap();
    }

    let doc_before = app.workspace.interactive.image_doc.as_ref().unwrap();
    let layers_before = doc_before.layer_count();
    let active_before = app.workspace.interactive.active_image_layer_index();
    let strokes_before = doc_before.stroke_count();
    let undo_before = doc_before.undo_len();
    let redo_before = doc_before.redo_len();
    let has_active_stroke_before = doc_before.has_active_stroke();
    let composite_before = doc_before.composite_rgba8_pixels().unwrap();

    let err = app
        .import_image_bytes("noisy_1024x768.png", &noisy_png, &limits)
        .unwrap_err();
    assert!(
        matches!(err, ImageImportError::LimitsExceeded(_)),
        "expected LimitsExceeded for noisy 1024x768 import on existing doc, got {err:?}"
    );

    let doc_after = app.workspace.interactive.image_doc.as_ref().unwrap();
    assert_eq!(doc_after.layer_count(), layers_before);
    assert_eq!(
        app.workspace.interactive.active_image_layer_index(),
        active_before
    );
    assert_eq!(doc_after.stroke_count(), strokes_before);
    assert_eq!(doc_after.undo_len(), undo_before);
    assert_eq!(doc_after.redo_len(), redo_before);
    assert_eq!(doc_after.has_active_stroke(), has_active_stroke_before);
    assert_eq!(
        doc_after.composite_rgba8_pixels().unwrap(),
        composite_before
    );

    // Import history still points only at the earlier valid layer and capture_all still succeeds.
    let mut after_session = app.capture_session();
    project_docs::capture_all(&app, &mut after_session)
        .expect("capture_all still succeeds after refused import");
    assert_eq!(app.undo_image_import().unwrap().name, "valid_first.png");
    assert_eq!(
        app.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );

    // 3. Standalone ImageDocument import also refuses noisy 1024x768 without mutating doc/history.
    let mut doc = ImageDocument::new(1024, 768).unwrap();
    let mut history = ImportHistory::default();
    let err = import_picture_bytes_as_layer(
        &mut doc,
        &mut history,
        "noisy_standalone.png",
        &noisy_png,
        &limits,
    )
    .unwrap_err();
    assert!(
        matches!(err, ImageImportError::LimitsExceeded(_)),
        "expected LimitsExceeded for standalone noisy import, got {err:?}"
    );
    assert_eq!(doc.layer_count(), 1);
    assert!(history.is_empty());

    // 4. Combined 8 MiB cap across existing studio_docs is enforced before committing import.
    // A single 256x256 noisy tile encodes to ~1.4 MiB (well under 8 MiB alone),
    // but exceeds 8 MiB when paired with an existing 7.5 MiB studio document.
    let mut budgeted_app = DesktopStudioApp::new_cpu_preview();
    budgeted_app
        .set_project_doc("daw", "d".repeat(7_500_000))
        .expect("install large existing studio doc");
    let tile_noisy_png = make_rgba_png(256, 256, make_noisy_rgba_bytes(256, 256));
    let err = budgeted_app
        .import_image_bytes("tile_noisy.png", &tile_noisy_png, &limits)
        .unwrap_err();
    assert!(
        matches!(err, ImageImportError::LimitsExceeded(_)),
        "expected LimitsExceeded when combined studio_docs exceed 8 MiB, got {err:?}"
    );
    assert!(budgeted_app.workspace.interactive.image_doc.is_none());
    assert_eq!(
        budgeted_app.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );

    // A small solid import still fits inside the remaining ~0.9 MiB budget and saves cleanly.
    let small_ok_png = make_rgba_png(16, 16, [12, 34, 56, 255].repeat(256));
    budgeted_app
        .import_image_bytes("small_ok.png", &small_ok_png, &limits)
        .expect("small import fits remaining studio_docs budget");
    let mut budgeted_session = budgeted_app.capture_session();
    project_docs::capture_all(&budgeted_app, &mut budgeted_session)
        .expect("capture_all succeeds when combined studio_docs fit within 8 MiB");
}

/// Noise that encodes to about 16 MiB, over the 8 MiB embedded size.
fn oversized_noise_png() -> Vec<u8> {
    make_rgba_png(1024, 768, make_noisy_rgba_bytes(1024, 768))
}

#[test]
fn bsproject_import_over_the_embedded_size_saves_and_reopens() {
    let dir = TempDirGuard::new("bsproject_large");
    let path = dir.path.join("large.bsproject");
    let limits = default_decode_limits();
    let png = oversized_noise_png();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&path).expect("name the project");

    let imported = app
        .import_image_bytes("noisy.png", &png, &limits)
        .expect("a .bsproject stores the image separately");
    assert_eq!(imported.layer_index, 1);
    // The same document is still over the embedded size.
    let mut session = app.capture_session();
    project_docs::capture_all(&app, &mut session).unwrap_err();

    app.save_project().expect("save the large image");
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened
        .load_session_from_path(&path)
        .expect("reopen the large image");
    let saved = reopened.workspace.interactive.image_doc.as_ref().unwrap();
    let picture = decode_picture_bytes(&png, &limits).unwrap();
    assert_eq!((saved.width(), saved.height()), (1024, 768));
    assert_eq!(saved.layers()[1].name, "noisy.png");
    for y in 0..3 {
        for x in 0..4 {
            let pixels = saved.layers()[1].tiles.tile_at(x, y).unwrap().pixels();
            assert!(
                pixels == picture.tiles.tile_at(x, y).unwrap().pixels(),
                "tile {x},{y} changed"
            );
        }
    }
    assert_eq!(app.undo_image_import().unwrap().name, "noisy.png");

    // The format's own limits still apply to a .bsproject.
    let wide = make_rgba_png(4097, 1, [9, 9, 9, 255].repeat(4097));
    assert!(matches!(
        app.import_image_bytes("wide.png", &wide, &limits),
        Err(ImageImportError::LimitsExceeded(_))
    ));
}

#[test]
fn bsproject_import_does_not_share_the_embedded_document_budget() {
    let dir = TempDirGuard::new("bsproject_budget");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&dir.path.join("budget.bsproject"))
        .expect("name the project");
    app.set_project_doc("daw", "d".repeat(7_500_000)).unwrap();
    let png = make_rgba_png(256, 256, make_noisy_rgba_bytes(256, 256));
    app.import_image_bytes("noisy.png", &png, &default_decode_limits())
        .expect("each .bsproject document has its own budget");
    // The same documents do not fit together in a session file.
    let mut session = app.capture_session();
    project_docs::capture_all(&app, &mut session).unwrap_err();
}

#[test]
fn only_the_active_project_kind_allows_a_large_import() {
    let dir = TempDirGuard::new("bssession_large");
    let png = oversized_noise_png();
    let mut app = DesktopStudioApp::new_cpu_preview();
    // Having saved a .bsproject earlier does not matter once a session is active.
    app.save_project_as(&dir.path.join("earlier.bsproject"))
        .unwrap();
    let active = app
        .save_project_as(&dir.path.join("active.bssession"))
        .unwrap();
    assert_eq!(app.project_path(), Some(active));
    let err = app
        .import_image_bytes("noisy.png", &png, &default_decode_limits())
        .unwrap_err();
    assert!(matches!(err, ImageImportError::LimitsExceeded(_)), "{err}");
    assert!(app.workspace.interactive.image_doc.is_none());
    assert_eq!(
        app.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );
}
