use vector2d::png::{PngError, decode_png};

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut s1 = 1_u32;
    let mut s2 = 0_u32;
    for &b in bytes {
        s1 = (s1 + (b as u32)) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let mut crc_in = Vec::with_capacity(4 + data.len());
    crc_in.extend_from_slice(tag);
    crc_in.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
}

fn build_png(
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    interlace: u8,
    zlib: &[u8],
) -> Vec<u8> {
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(bit_depth);
    ihdr.push(color_type);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(interlace);
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", zlib);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    out.push(0x01); // BFINAL=1, BTYPE=00
    let len = raw.len() as u16;
    let nlen = !len;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(raw);
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

struct BitWriter {
    bytes: Vec<u8>,
    buf: u32,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            buf: 0,
            bits: 0,
        }
    }

    fn write_bits(&mut self, val: u32, n: u8) {
        self.buf |= val << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.bytes.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    fn write_huff_msb(&mut self, code: u32, len: u8) {
        // Deflate Huffman codes are transmitted MSB-first.
        for i in (0..len).rev() {
            self.write_bits((code >> i) & 1, 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf & 0xff) as u8);
        }
        self.bytes
    }
}

fn zlib_fixed(raw: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(1, 1); // BFINAL=1
    bw.write_bits(1, 2); // BTYPE=01 (fixed Huffman)
    for &b in raw {
        let sym = b as u32;
        if sym <= 143 {
            bw.write_huff_msb(0b0011_0000 + sym, 8);
        } else {
            bw.write_huff_msb(0b1_1001_0000 + (sym - 144), 9);
        }
    }
    bw.write_huff_msb(0, 7); // End-of-block 256 -> 7-bit 0000000
    let mut out = vec![0x78, 0x9C];
    out.extend_from_slice(&bw.finish());
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

fn zlib_dynamic_single_repeat_demo(raw: &[u8]) -> Vec<u8> {
    // Build a valid dynamic Huffman block where every literal byte 0..=256 has 9-bit canonical code
    // Wait: HLIT=257 (codes 0..=256). To keep a valid prefix code of 257 symbols:
    // 255 symbols of length 8 + 2 symbols of length 9 -> 255/256 + 2/512 = 1.0!
    // Lengths: 0..255 => 8, 255 => 9, 256 (EOB) => 9.
    // Code-length alphabet: we only use symbol 8 and symbol 9!
    // Give cl sym 8 length 1 (code 0), cl sym 9 length 1 (code 1)!
    // Wait: HCLEN = 19 (send all 19 3-bit code lengths so order indices 8 and 9 are included).
    let mut bw = BitWriter::new();
    bw.write_bits(1, 1); // BFINAL=1
    bw.write_bits(2, 2); // BTYPE=10 (dynamic)
    bw.write_bits(0, 5); // HLIT = 257 - 257 = 0
    bw.write_bits(0, 5); // HDIST = 1 - 1 = 0
    bw.write_bits(15, 4); // HCLEN = 19 - 4 = 15

    // ORDER: [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15]
    // Give symbol 8 (at order pos 4) length 1, symbol 9 (at order pos 6) length 1.
    for idx in 0..19 {
        let cl = if idx == 4 || idx == 6 { 1 } else { 0 };
        bw.write_bits(cl, 3);
    }
    // Emit 255 code lengths of 8 (code 0b0, len 1), then 2 code lengths of 9 (code 0b1, len 1).
    for _ in 0..255 {
        bw.write_huff_msb(0, 1);
    }
    bw.write_huff_msb(1, 1);
    bw.write_huff_msb(1, 1);
    // Distance length (1 symbol): length 0? Wait: a single unused distance code needs length 0 or 1;
    // Let's check: if HDIST=1 and dist length = 0, wait: we need symbol 0 in cl tree? No, only length 8 or 9 if we don't have 0!
    // Give dist 0 length 8 (code 0b0, len 1) -> single-symbol HuffTree still has count[8]=1 and works if unused!
    bw.write_huff_msb(0, 1);

    // Canonical codes for lit/len:
    // len 8: symbols 0..=254 -> codes 0..=254
    // len 9: symbol 255 -> 0b1_1111_1110 (510), symbol 256 -> 0b1_1111_1111 (511)
    for &b in raw {
        if b < 255 {
            bw.write_huff_msb(b as u32, 8);
        } else {
            bw.write_huff_msb(510, 9);
        }
    }
    bw.write_huff_msb(511, 9);

    let mut out = vec![0x78, 0x9C];
    out.extend_from_slice(&bw.finish());
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

#[test]
fn png_decode_known_files() {
    // Test 1: 2x2 RGB with stored deflate and filter=0 (None) & filter=1 (Sub)
    let raw_rgb = vec![
        0, 10, 20, 30, 40, 50, 60, // row 0: (10,20,30), (40,50,60)
        1, 100, 110, 120, 5, 5, 5, // row 1 Sub: (100,110,120), (105,115,125)
    ];
    let png_stored = build_png(2, 2, 8, 2, 0, &zlib_stored(&raw_rgb));
    let img1 = decode_png(&png_stored, 1024).unwrap();
    assert_eq!(img1.pixel(0, 0), [10, 20, 30, 255]);
    assert_eq!(img1.pixel(1, 0), [40, 50, 60, 255]);
    assert_eq!(img1.pixel(0, 1), [100, 110, 120, 255]);
    assert_eq!(img1.pixel(1, 1), [105, 115, 125, 255]);

    // Test 2: 2x3 RGBA testing Up (2), Average (3), and Paeth (4) filters + fixed Huffman
    // Row 0 (None): (20, 40, 60, 255), (80, 100, 120, 255)
    // Row 1 (Up): delta (10, 10, 10, 0), (20, 20, 20, 0) -> (30,50,70,255), (100,120,140,255)
    // Row 2 (Average & Paeth):
    // Let's use filter=3 (Average) on row 2:
    //   px 0: a=0, b=(30,50,70,255) -> avg=(15,25,35,127). With raw (5,5,5,128) -> (20,30,40,255)
    //   px 1: a=(20,30,40,255), b=(100,120,140,255) -> avg=(60,75,90,255). With raw (10,10,10,0) -> (70,85,100,255)
    let raw_rgba = vec![
        0, 20, 40, 60, 255, 80, 100, 120, 255,
        2, 10, 10, 10, 0, 20, 20, 20, 0,
        3, 5, 5, 5, 128, 10, 10, 10, 0,
    ];
    let png_fixed = build_png(2, 3, 8, 6, 0, &zlib_fixed(&raw_rgba));
    let img2 = decode_png(&png_fixed, 1024).unwrap();
    assert_eq!(img2.pixel(0, 1), [30, 50, 70, 255]);
    assert_eq!(img2.pixel(1, 1), [100, 120, 140, 255]);
    assert_eq!(img2.pixel(0, 2), [20, 30, 40, 255]);
    assert_eq!(img2.pixel(1, 2), [70, 85, 100, 255]);

    // Test 3: Paeth filter (4) + dynamic Huffman block
    // Row 0 (None): (50, 60, 70, 255), (100, 110, 120, 255)
    // Row 1 (Paeth):
    //   px 0: a=0, b=(50,60,70,255), c=0 -> paeth=(50,60,70,255). With raw (1,2,3,0) -> (51,62,73,255)
    //   px 1: a=(51,62,73,255), b=(100,110,120,255), c=(50,60,70,255) -> p = a+b-c = (101,112,123,255); closest is b=(100,110,120,255). With raw (4,5,6,0) -> (104,115,126,255)
    let raw_paeth = vec![
        0, 50, 60, 70, 255, 100, 110, 120, 255,
        4, 1, 2, 3, 0, 4, 5, 6, 0,
    ];
    let png_dyn = build_png(2, 2, 8, 6, 0, &zlib_dynamic_single_repeat_demo(&raw_paeth));
    let img3 = decode_png(&png_dyn, 1024).unwrap();
    assert_eq!(img3.pixel(0, 1), [51, 62, 73, 255]);
    assert_eq!(img3.pixel(1, 1), [104, 115, 126, 255]);
}

#[test]
fn png_rejects_unsupported_and_truncated() {
    let valid_zlib = zlib_stored(&[0, 0, 0, 0, 255]);

    // Interlaced (method 1)
    let interlaced = build_png(1, 1, 8, 6, 1, &valid_zlib);
    assert_eq!(
        decode_png(&interlaced, 1024).unwrap_err(),
        PngError::UnsupportedInterlace(1)
    );

    // 16-bit depth
    let bit16 = build_png(1, 1, 16, 6, 0, &valid_zlib);
    assert_eq!(
        decode_png(&bit16, 1024).unwrap_err(),
        PngError::UnsupportedBitDepth(16)
    );

    // Palette color type (3)
    let palette = build_png(1, 1, 8, 3, 0, &valid_zlib);
    assert_eq!(
        decode_png(&palette, 1024).unwrap_err(),
        PngError::UnsupportedColorType(3)
    );

    // Oversized image > max_pixels
    let huge = build_png(100, 100, 8, 6, 0, &valid_zlib);
    assert!(matches!(
        decode_png(&huge, 5000).unwrap_err(),
        PngError::ImageTooLarge { .. }
    ));

    // Truncated PNG
    let valid = build_png(1, 1, 8, 6, 0, &valid_zlib);
    let truncated = &valid[..valid.len() - 10];
    assert!(decode_png(truncated, 1024).is_err());
}
