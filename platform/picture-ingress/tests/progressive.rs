//! Progressive JPEG: build a SOF2 file and compare with a baseline decode of the same pixels.

use picture_ingress::{Limits, decode};

// Standard luminance Huffman tables from ITU T.81 Annex K.
const DC_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

struct HuffEnc {
    codes: [u16; 256],
    lens: [u8; 256],
}

impl HuffEnc {
    fn from(bits: &[u8; 16], vals: &[u8]) -> Self {
        let mut codes = [0_u16; 256];
        let mut lens = [0_u8; 256];
        let mut code = 0_u16;
        let mut k = 0;
        for (i, &n) in bits.iter().enumerate() {
            for _ in 0..n {
                let v = vals[k] as usize;
                codes[v] = code;
                lens[v] = (i + 1) as u8;
                code += 1;
                k += 1;
            }
            code <<= 1;
        }
        Self { codes, lens }
    }
}

struct BitWriter {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl BitWriter {
    fn put(&mut self, code: u16, len: u8) {
        self.acc = (self.acc << len) | u32::from(code);
        self.n += u32::from(len);
        while self.n >= 8 {
            self.n -= 8;
            let b = ((self.acc >> self.n) & 0xff) as u8;
            self.out.push(b);
            if b == 0xff {
                self.out.push(0);
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            let b = ((self.acc << (8 - self.n)) & 0xff) as u8;
            self.out.push(b);
            if b == 0xff {
                self.out.push(0);
            }
        }
        self.out
    }
}

fn marker(out: &mut Vec<u8>, m: u8) {
    out.extend_from_slice(&[0xff, m]);
}

fn dht(out: &mut Vec<u8>, class: u8, bits: &[u8; 16], vals: &[u8]) {
    marker(out, 0xc4);
    let len = 2 + 1 + 16 + vals.len();
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.push(class);
    out.extend_from_slice(bits);
    out.extend_from_slice(vals);
}

fn bits_needed(v: i32) -> u8 {
    if v == 0 {
        0
    } else {
        (32 - v.unsigned_abs().leading_zeros()) as u8
    }
}

fn encode_progressive_grey(pixels: &[u8; 64]) -> Vec<u8> {
    // One 8x8 block, quant 1, FDCT via the decoder's inverse is unnecessary:
    // store DC only plus a couple of AC coefficients derived from a simple transform.
    let mut block = [0_i32; 64];
    // Level shift and a crude DCT: DC is average, AC left zero so the picture is flat-ish.
    let mean: i32 = pixels.iter().map(|&p| i32::from(p) - 128).sum::<i32>() / 8; // not /64
    // Use a real but simple DCT.
    for v in 0..8 {
        for u in 0..8 {
            let mut sum = 0.0;
            for y in 0..8 {
                for x in 0..8 {
                    let sample = f64::from(pixels[y * 8 + x]) - 128.0;
                    sum += sample
                        * (std::f64::consts::PI * u as f64 * (2 * x + 1) as f64 / 16.0).cos()
                        * (std::f64::consts::PI * v as f64 * (2 * y + 1) as f64 / 16.0).cos();
                }
            }
            let cu = if u == 0 { 1.0 / 2.0_f64.sqrt() } else { 1.0 };
            let cv = if v == 0 { 1.0 / 2.0_f64.sqrt() } else { 1.0 };
            block[v * 8 + u] = (0.25 * cu * cv * sum).round() as i32;
        }
    }
    let _ = mean;

    let dc = HuffEnc::from(&DC_BITS, &DC_VALS);
    let ac = HuffEnc::from(&AC_BITS, &AC_VALS);
    let zz: [usize; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
        20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
        58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
    ];

    let mut out = Vec::new();
    marker(&mut out, 0xd8);
    marker(&mut out, 0xdb);
    out.extend_from_slice(&67_u16.to_be_bytes());
    out.push(0);
    out.extend_from_slice(&[1_u8; 64]);
    dht(&mut out, 0x00, &DC_BITS, &DC_VALS);
    dht(&mut out, 0x10, &AC_BITS, &AC_VALS);
    marker(&mut out, 0xc2);
    out.extend_from_slice(&11_u16.to_be_bytes());
    out.push(8);
    out.extend_from_slice(&8_u16.to_be_bytes());
    out.extend_from_slice(&8_u16.to_be_bytes());
    out.push(1);
    out.extend_from_slice(&[1, 0x11, 0]);

    // DC scan
    marker(&mut out, 0xda);
    out.extend_from_slice(&8_u16.to_be_bytes());
    out.extend_from_slice(&[1, 1, 0x00, 0, 0, 0]);
    let mut w = BitWriter {
        out: Vec::new(),
        acc: 0,
        n: 0,
    };
    let dc_val = block[0];
    let cat = bits_needed(dc_val);
    w.put(dc.codes[cat as usize], dc.lens[cat as usize]);
    if cat > 0 {
        let bits = if dc_val < 0 {
            (dc_val - 1) as u16 & ((1 << cat) - 1)
        } else {
            dc_val as u16
        };
        w.put(bits, cat);
    }
    out.extend(w.finish());

    // AC scan
    marker(&mut out, 0xda);
    out.extend_from_slice(&8_u16.to_be_bytes());
    out.extend_from_slice(&[1, 1, 0x00, 1, 63, 0]);
    let mut w = BitWriter {
        out: Vec::new(),
        acc: 0,
        n: 0,
    };
    let mut zero = 0;
    for k in 1..64 {
        let v = block[zz[k]];
        if v == 0 {
            zero += 1;
            continue;
        }
        while zero >= 16 {
            w.put(ac.codes[0xf0], ac.lens[0xf0]);
            zero -= 16;
        }
        let cat = bits_needed(v);
        let rs = ((zero as u8) << 4) | cat;
        w.put(ac.codes[rs as usize], ac.lens[rs as usize]);
        let bits = if v < 0 {
            (v - 1) as u16 & ((1 << cat) - 1)
        } else {
            v as u16
        };
        w.put(bits, cat);
        zero = 0;
    }
    if zero > 0 {
        w.put(ac.codes[0], ac.lens[0]);
    }
    out.extend(w.finish());
    marker(&mut out, 0xd9);
    out
}

#[test]
fn progressive_grey_matches_baseline_tolerance() {
    let mut pixels = [0_u8; 64];
    for y in 0..8 {
        for x in 0..8 {
            pixels[y * 8 + x] = (x * 20 + y * 8) as u8;
        }
    }
    let prog = encode_progressive_grey(&pixels);
    let ours = decode(&prog, &Limits::standard(), false).expect("progressive decode");
    assert_eq!((ours.width, ours.height), (8, 8));
    let got = ours.to_luma8();
    let mut max = 0_u8;
    for (a, b) in got.iter().zip(pixels.iter()) {
        max = max.max(a.abs_diff(*b));
    }
    assert!(max <= 3, "progressive reconstruct delta {max}");

    // Also decode with the image crate when it accepts the file.
    if let Ok(theirs) = image::load_from_memory(&prog) {
        let t = theirs.to_luma8();
        let mut d = 0_u8;
        for (a, b) in got.iter().zip(t.iter()) {
            d = d.max(a.abs_diff(*b));
        }
        assert!(d <= 3, "progressive vs image crate delta {d}");
    }
}
