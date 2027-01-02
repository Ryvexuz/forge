//! Files the previous decoders accepted (or refused), compared with the `image` crate.
//! The progressive fixtures are our own ramps and stripes, written by libjpeg.

use foundation::hash::{adler32, crc32};
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use picture_ingress::{Color, Limits, Picture, decode};

const PROGRESSIVE_420: &[u8] = include_bytes!("fixtures/progressive_420_37x23.jpg");
// The same pixels with a restart marker every four MCUs, and every MCU.
const PROGRESSIVE_422_RESTART: &[u8] =
    include_bytes!("fixtures/progressive_422_restart4_43x19.jpg");
const PROGRESSIVE_422_RESTART_EVERY_MCU: &[u8] =
    include_bytes!("fixtures/progressive_422_restart1_43x19.jpg");

fn ours(bytes: &[u8]) -> Picture {
    decode(bytes, &Limits::standard(), false).expect("owned decode")
}

fn theirs(bytes: &[u8]) -> image::DynamicImage {
    image::load_from_memory(bytes).expect("image crate must decode the fixture")
}

/// Same size, colour type and pixels, each channel within `tol`.
#[track_caller]
fn assert_same(bytes: &[u8], tol: u8) {
    let (a, b) = (ours(bytes), theirs(bytes));
    assert_eq!((a.width, a.height), (b.width(), b.height()));
    assert_eq!(a.color.channels(), usize::from(b.color().channel_count()));
    assert_eq!(a.data.len(), b.as_bytes().len());
    let max = a
        .data
        .iter()
        .zip(b.as_bytes())
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0);
    assert!(max <= tol, "max per-channel delta {max} > {tol}");
}

#[track_caller]
fn assert_both_refuse(bytes: &[u8]) {
    assert!(image::load_from_memory(bytes).is_err(), "image accepts it");
    assert!(decode(bytes, &Limits::standard(), false).is_err());
}

// ---- JPEG ----

/// Vertical chroma stripes two pixels wide, so a wrong edge column shows.
fn striped(w: u16, h: u16, sampling: SamplingFactor, restart: Option<u16>) -> Vec<u8> {
    let mut rgb = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let (r, b) = if (x / 2) % 2 == 0 {
                (200, 60)
            } else {
                (60, 200)
            };
            rgb.extend_from_slice(&[r, (y * 7 % 256) as u8, b]);
        }
    }
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 90);
    enc.set_sampling_factor(sampling);
    if let Some(interval) = restart {
        enc.set_restart_interval(interval);
    }
    enc.encode(&rgb, w, h, ColorType::Rgb).unwrap();
    out
}

fn flat_grey(w: u16, h: u16, restart: u16) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 90);
    enc.set_restart_interval(restart);
    enc.encode(
        &vec![128; usize::from(w) * usize::from(h)],
        w,
        h,
        ColorType::Luma,
    )
    .unwrap();
    out
}

fn find(bytes: &[u8], marker: u8) -> Option<usize> {
    bytes.windows(2).position(|p| p == [0xff, marker])
}

#[test]
fn jpeg_one_mcu_restart_intervals() {
    for bytes in [
        flat_grey(40, 24, 1),
        striped(40, 24, SamplingFactor::R_4_2_0, Some(1)),
        striped(33, 17, SamplingFactor::R_4_2_2, Some(1)),
        striped(19, 11, SamplingFactor::R_4_4_4, Some(1)),
    ] {
        assert!(find(&bytes, 0xd0).is_some(), "fixture has no RST marker");
        assert_same(&bytes, 4);
    }
}

#[test]
fn jpeg_subsampled_edges_at_uneven_sizes() {
    for sampling in [
        SamplingFactor::R_4_2_0,
        SamplingFactor::R_4_2_2,
        SamplingFactor::R_4_4_0,
    ] {
        for (w, h) in [(8, 8), (17, 9), (24, 16), (31, 23), (33, 5), (50, 31)] {
            assert_same(&striped(w, h, sampling, None), 4);
        }
    }
}

#[test]
fn jpeg_progressive_refinement_scans() {
    assert_same(PROGRESSIVE_420, 4);
    assert!(find(PROGRESSIVE_422_RESTART, 0xd0).is_some());
    assert_same(PROGRESSIVE_422_RESTART, 4);
    // zune-jpeg 0.4.21, under `image`, wants a restart marker after a scan's last
    // MCU when the interval divides the MCU count, so it cannot be the reference
    // here. The interval does not change the pixels.
    assert!(find(PROGRESSIVE_422_RESTART_EVERY_MCU, 0xd0).is_some());
    assert_eq!(
        ours(PROGRESSIVE_422_RESTART_EVERY_MCU),
        ours(PROGRESSIVE_422_RESTART)
    );
}

/// Puts `count` fill bytes before every marker `wanted` picks after the first scan starts.
fn with_fill(bytes: &[u8], count: usize, wanted: impl Fn(u8) -> bool) -> Vec<u8> {
    let scan = find(bytes, 0xda).expect("scan");
    let mut out = bytes[..scan].to_vec();
    let mut added = 0;
    for i in scan..bytes.len() {
        if bytes[i] == 0xff && bytes.get(i + 1).is_some_and(|&m| wanted(m)) {
            out.extend(std::iter::repeat_n(0xff, count));
            added += 1;
        }
        out.push(bytes[i]);
    }
    assert!(added > 0, "no marker to pad");
    out
}

#[test]
fn jpeg_fill_bytes_before_markers() {
    let restarts = striped(40, 24, SamplingFactor::R_4_2_0, Some(1));
    for count in 1..=2 {
        for (plain, filled) in [
            (
                restarts.as_slice(),
                with_fill(&restarts, count, |m| (0xd0..=0xd7).contains(&m)),
            ),
            (
                restarts.as_slice(),
                with_fill(&restarts, count, |m| m == 0xd9),
            ),
            // libjpeg writes new Huffman tables between progressive scans.
            (
                PROGRESSIVE_420,
                with_fill(PROGRESSIVE_420, count, |m| m == 0xc4),
            ),
            (
                PROGRESSIVE_422_RESTART,
                with_fill(PROGRESSIVE_422_RESTART, count, |m| m != 0x00),
            ),
            (
                PROGRESSIVE_422_RESTART_EVERY_MCU,
                with_fill(PROGRESSIVE_422_RESTART_EVERY_MCU, count, |m| m != 0x00),
            ),
        ] {
            assert_eq!(ours(&filled), ours(plain), "{count} fill bytes");
        }
    }
}

fn four_components(color: ColorType) -> Vec<u8> {
    let (w, h) = (19_u16, 11_u16);
    let mut data = Vec::new();
    for i in 0..(w * h) {
        data.extend_from_slice(&[i as u8, (i * 2) as u8, 255 - i as u8, 80 + (i % 150) as u8]);
    }
    let mut out = Vec::new();
    Encoder::new(&mut out, 95)
        .encode(&data, w, h, color)
        .unwrap();
    out
}

#[test]
fn jpeg_four_component_colour_transforms() {
    let cmyk = four_components(ColorType::Cmyk);
    assert_same(&cmyk, 4);
    assert_same(&four_components(ColorType::CmykAsYcck), 4);
    assert_same(&four_components(ColorType::Ycck), 4);

    // The APP14 segment is 16 bytes: marker, length, "Adobe", six bytes, transform.
    let at = find(&cmyk, 0xee).expect("Adobe marker");
    let transform = at + 15;
    assert_eq!(cmyk[transform], 0);

    let mut unmarked = cmyk.clone();
    unmarked.drain(at..at + 16);
    assert_same(&unmarked, 4);

    // Transform 1 before the frame header reads as CMYK.
    let mut early = cmyk.clone();
    early[transform] = 1;
    assert_same(&early, 4);

    // After the frame header it reads as YCbCr, without K.
    let mut late = unmarked.clone();
    let scan = find(&late, 0xda).expect("scan");
    late.splice(scan..scan, early[at..at + 16].iter().copied());
    assert_same(&late, 4);

    let mut unknown = cmyk.clone();
    unknown[transform] = 3;
    assert_both_refuse(&unknown);
}

#[test]
fn jpeg_baseline_ignores_unusual_scan_parameters() {
    let mut bytes = striped(24, 16, SamplingFactor::R_4_2_0, None);
    let sos = find(&bytes, 0xda).expect("scan");
    let components = usize::from(bytes[sos + 4]);
    let ss = sos + 5 + components * 2;
    assert_eq!(bytes[ss..ss + 3], [0, 63, 0]);
    bytes[ss..ss + 3].copy_from_slice(&[5, 1, 0x21]);
    assert_same(&bytes, 4);

    bytes[ss + 1] = 64;
    assert!(decode(&bytes, &Limits::standard(), false).is_err());
}

#[test]
fn jpeg_baseline_dc_sum_cannot_overflow() {
    // One DC code of size 15 and one end-of-block code, each a single zero bit.
    let (w, h) = (2112_u16, 2048_u16);
    let blocks = usize::from(w / 8) * usize::from(h / 8);
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xdb, 0x00, 0x43, 0x00];
    jpeg.extend_from_slice(&[1; 64]);
    for (class, symbol) in [(0x00, 15), (0x10, 0)] {
        jpeg.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, class, 1]);
        jpeg.extend_from_slice(&[0; 15]);
        jpeg.push(symbol);
    }
    jpeg.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 8]);
    jpeg.extend_from_slice(&h.to_be_bytes());
    jpeg.extend_from_slice(&w.to_be_bytes());
    jpeg.extend_from_slice(&[1, 1, 0x11, 0]);
    jpeg.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 1, 1, 0x00, 0, 63, 0]);
    // Per block: DC code 0, the largest 15-bit difference, then end of block 0.
    let (mut acc, mut n) = (0_u32, 0);
    for _ in 0..blocks {
        acc = (acc << 17) | (0x7fff << 1);
        n += 17;
        while n >= 8 {
            n -= 8;
            let byte = (acc >> n) as u8;
            jpeg.push(byte);
            if byte == 0xff {
                jpeg.push(0);
            }
        }
        acc &= (1 << n) - 1;
    }
    jpeg.extend_from_slice(&[0xff, 0xd9]);
    // 32767 times this many blocks is past i32; it must wrap rather than panic.
    assert!(blocks > 65_539);
    assert_eq!(ours(&jpeg).width, u32::from(w));
}

#[test]
fn jpeg_exif_orientation_turns_the_picture() {
    let plain = striped(24, 16, SamplingFactor::R_4_4_4, None);
    let mut turned = plain.clone();
    // APP1: little-endian TIFF with one entry, orientation 6.
    let mut app1 = vec![0xff, 0xe1, 0x00, 0x22];
    app1.extend_from_slice(b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0");
    app1.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
    turned.splice(2..2, app1);

    assert_eq!(ours(&turned), ours(&plain));
    let applied = decode(&turned, &Limits::standard(), true).unwrap();
    let expected = theirs(&plain).rotate90();
    assert_eq!((applied.width, applied.height), (16, 24));
    for (a, b) in applied.data.iter().zip(expected.as_bytes()) {
        assert!(a.abs_diff(*b) <= 4);
    }
}

// ---- PNG ----

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[4..]);
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

fn damaged(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = chunk(kind, data);
    *out.last_mut().unwrap() ^= 0xff;
    out
}

/// A zlib stream holding `raw` in one stored block.
fn zlib(raw: &[u8]) -> Vec<u8> {
    let len = raw.len() as u16;
    let mut out = vec![0x78, 0x01, 0x01];
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(raw);
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

/// A 3x2 8-bit PNG with `extra` chunks between IHDR and IDAT.
fn png(color_type: u8, extra: &[Vec<u8>], idat: &[u8]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend(chunk(
        b"IHDR",
        &[0, 0, 0, 3, 0, 0, 0, 2, 8, color_type, 0, 0, 0],
    ));
    for c in extra {
        out.extend_from_slice(c);
    }
    out.extend(chunk(b"IDAT", idat));
    out.extend(chunk(b"IEND", &[]));
    out
}

const GREY_ROWS: [u8; 8] = [0, 10, 20, 30, 0, 40, 50, 60];

#[test]
fn png_damaged_ancillary_chunks_are_skipped() {
    let text = png(0, &[damaged(b"tEXt", b"a\0b")], &zlib(&GREY_ROWS));
    assert_same(&text, 0);

    // The png crate under `image` reads tRNS before checking its CRC.
    let trns = png(0, &[damaged(b"tRNS", &[0, 20])], &zlib(&GREY_ROWS));
    assert_same(&trns, 0);
    assert_eq!(ours(&trns).color, Color::GreyAlpha);

    let mut critical = png(0, &[], &zlib(&GREY_ROWS));
    let iend = critical.len() - 12;
    critical[iend - 1] ^= 0xff;
    assert_both_refuse(&critical);
}

#[test]
fn png_wrong_adler32_is_ignored() {
    let mut stream = zlib(&GREY_ROWS);
    *stream.last_mut().unwrap() ^= 0xff;
    assert_same(&png(0, &[], &stream), 0);
}

#[test]
fn png_bytes_after_the_deflate_stream_are_ignored() {
    let mut stream = zlib(&GREY_ROWS);
    stream.extend_from_slice(b"trailing bytes");
    assert_same(&png(0, &[], &stream), 0);
}

#[test]
fn png_extra_inflated_data_is_ignored() {
    let mut raw = GREY_ROWS.to_vec();
    raw.extend_from_slice(&[7; 40]);
    assert_same(&png(0, &[], &zlib(&raw)), 0);
    // Too little data is still an error.
    assert_both_refuse(&png(0, &[], &zlib(&GREY_ROWS[..6])));
}

#[test]
fn png_palette_indices_past_the_end_are_black() {
    let rows = [0, 0, 1, 2, 0, 3, 200, 0];
    let plte = chunk(b"PLTE", &[9, 8, 7, 6, 5, 4]);
    assert_same(&png(3, std::slice::from_ref(&plte), &zlib(&rows)), 0);
    for trns in [&[10, 20][..], &[10], &[10, 20, 30]] {
        let chunks = [plte.clone(), chunk(b"tRNS", trns)];
        assert_same(&png(3, &chunks, &zlib(&rows)), 0);
    }
}

#[test]
fn png_filter_bytes_do_not_count_against_the_byte_limit() {
    let bytes = png(0, &[], &zlib(&GREY_ROWS));
    let exact = Limits {
        max_bytes: 6,
        ..Limits::standard()
    };
    assert!(decode(&bytes, &exact, false).is_ok());
}

#[test]
fn texture_limits_match_the_old_allocation_limit() {
    let limits = Limits::textures();
    assert_eq!(limits.max_bytes, 512 * 1024 * 1024);
    assert!(limits.check(20_000, 20_000, 1).is_ok());
    assert!(limits.check(16_384, 8_192, 3).is_ok());
    assert!(limits.check(8_192, 8_192, 8).is_ok());
    assert!(limits.check(12_000, 12_000, 4).is_err());
    assert!(limits.check(65_535, 65_535, 1).is_err());
}

// ---- BMP ----

/// A BMP with a DIB header of `dib` bytes. `masks` are written for bit fields.
fn bmp(dib: u32, bpp: u16, masks: Option<[u32; 4]>, w: i32, h: i32, pixels: &[u8]) -> Vec<u8> {
    let mut header = dib.to_le_bytes().to_vec();
    header.extend_from_slice(&w.to_le_bytes());
    header.extend_from_slice(&h.to_le_bytes());
    header.extend_from_slice(&1_u16.to_le_bytes());
    header.extend_from_slice(&bpp.to_le_bytes());
    header.extend_from_slice(&(if masks.is_some() { 3_u32 } else { 0 }).to_le_bytes());
    header.resize(40, 0);
    if let Some(masks) = masks {
        // A 40-byte header is followed by three masks; longer ones hold them.
        let count = if dib >= 56 { 4 } else { 3 };
        for mask in &masks[..count] {
            header.extend_from_slice(&mask.to_le_bytes());
        }
    }
    header.resize(header.len().max(dib as usize), 0);
    let offset = 14 + header.len() as u32;
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&(offset + pixels.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend(header);
    out.extend_from_slice(pixels);
    out
}

/// Every 16-bit value once, as a 256x256 picture.
fn all_words() -> Vec<u8> {
    (0..=u16::MAX).flat_map(u16::to_le_bytes).collect()
}

#[test]
fn bmp_16bit_channels_match() {
    let words = all_words();
    assert_same(&bmp(40, 16, None, 256, 256, &words), 0);
    for (dib, masks) in [
        (40, [0xf800, 0x07e0, 0x001f, 0]),
        (40, [0x7c00, 0x03e0, 0x001f, 0]),
        (56, [0x0f00, 0x00f0, 0x000f, 0xf000]),
        (56, [0x7c00, 0x03e0, 0x001f, 0x8000]),
        (108, [0xe000, 0x1c00, 0x0300, 0x00fe]),
    ] {
        assert_same(&bmp(dib, 16, Some(masks), 256, 256, &words), 0);
    }
    // An odd width has two bytes of row padding.
    assert_same(&bmp(40, 16, None, 3, 2, &words[600..616]), 0);
}

#[test]
fn bmp_32bit_bitfields_match() {
    let pixels: Vec<u8> = (0..64_u32)
        .flat_map(|i| i.wrapping_mul(0x9e37_79b9).to_le_bytes())
        .collect();
    for (dib, masks) in [
        (40, [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0]),
        (108, [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000]),
        (124, [0x3ff0_0000, 0x000f_fc00, 0x0000_03ff, 0xc000_0000]),
        (108, [0xff00_0000, 0x00ff_0000, 0x0000_ff00, 0]),
    ] {
        assert_same(&bmp(dib, 32, Some(masks), 8, -8, &pixels), 0);
    }
}

#[test]
fn bmp_bad_masks_are_refused() {
    let pixels = [0xff; 16];
    for (bpp, masks) in [
        (32, [0x8000_0001, 0x0000_ff00, 0x0000_00ff, 0]),
        (32, [0, 0x0000_ff00, 0x0000_00ff, 0]),
        (32, [0x00ff_0000, 0x0000_ff00, 0, 0]),
        (16, [0x001f_0000, 0x0000_03e0, 0x0000_001f, 0]),
        (16, [0x7c00, 0x03e0, 0x001f, 0x0001_8000]),
    ] {
        assert_both_refuse(&bmp(108, bpp, Some(masks), 2, 2, &pixels));
    }
}
