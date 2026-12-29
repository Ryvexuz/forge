use super::*;
use crate::read::Blocks;

/// Soft shapes with fine grain on them, different in every channel, as pictures of surfaces are.
fn surface(width: u32, height: u32) -> Vec<u8> {
    let mut chance = 1_u32;
    let mut out = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let [x, y] = [x, y].map(|v| v as f32);
            chance = chance.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let grain = (chance >> 24) as f32 / 255.0 - 0.5;
            let wave = |a: f32, b: f32| (x * a + y * b).sin() * 0.5 + 0.5;
            let [r, g, b] = [wave(0.03, 0.01), wave(0.031, 0.012), wave(0.02, 0.02)];
            out.extend([r, g, b].map(|v| (40.0 + v * 150.0 + grain * 12.0) as u8));
            out.push(255);
        }
    }
    out
}

fn blocks(kind: Kind) -> Blocks {
    match kind {
        Kind::Color | Kind::Numbers => Blocks::Bc7,
        Kind::Single => Blocks::Bc4 { signed: false },
        Kind::Relief => Blocks::Bc5 { signed: false },
        Kind::Light => unreachable!(),
    }
}

/// The pixels of a level as a graphics card reads them.
fn read(packed: &Packed, level: usize) -> (usize, Vec<[f32; 4]>) {
    let [w, h] = [packed.width, packed.height].map(|side| (side >> level).max(1) as usize);
    let mut out = vec![[0.0; 4]; w * h];
    let across = w.div_ceil(4);
    let all = packed.levels[level].chunks_exact(packed.kind.block());
    assert_eq!(all.len(), across * h.div_ceil(4));
    for (at, block) in all.enumerate() {
        for (i, pixel) in blocks(packed.kind).read(block).into_iter().enumerate() {
            let [x, y] = [at % across * 4 + i % 4, at / across * 4 + i / 4];
            if x < w && y < h {
                out[y * w + x] = pixel.map(|v| v * 255.0);
            }
        }
    }
    (w, out)
}

/// How near `got` is to `want` in decibels. More is better, and 40 is hard to see.
fn near(got: &[[f32; 4]], want: &[u8], channels: usize) -> f64 {
    let pairs = got.iter().zip(want.as_chunks::<4>().0);
    let lost: f64 = pairs
        .flat_map(|(got, want)| (0..channels).map(|c| f64::from(got[c]) - f64::from(want[c])))
        .map(|off| off * off)
        .sum();
    10.0 * (255.0 * 255.0 * (got.len() * channels) as f64 / lost.max(1e-9)).log10()
}

#[test]
fn every_kind_stays_close_to_what_it_is_made_from() {
    let rgba = surface(256, 128);
    for (kind, care, channels, least) in [
        (Kind::Color, Care::Good, 4, 40.0),
        (Kind::Color, Care::Quick, 4, 38.0),
        (Kind::Numbers, Care::Good, 4, 40.0),
        (Kind::Single, Care::Good, 1, 46.0),
    ] {
        let packed = pack(256, 128, &rgba, kind, care);
        let size: usize = 256 * 128 / 16 * kind.block();
        assert_eq!(packed.levels.len(), 9);
        assert_eq!(packed.levels[0].len(), size);
        // A third more for the smaller ones, and whole blocks for the smallest.
        assert!(packed.bytes() < size * 4 / 3 + 64, "{}", packed.bytes());
        let near = near(&read(&packed, 0).1, &rgba, channels);
        assert!(near > least, "{kind:?}: {near:.1} dB");
    }
}

#[test]
fn reliefs_point_where_they_did() {
    let [w, h] = [128_usize, 64];
    // Waves, and as in many files not quite of the length 1.
    let mut rgba = Vec::new();
    let mut wanted = Vec::new();
    for at in 0..w * h {
        let [x, y] = [at % w, at / w].map(|v| v as f32);
        let n = [(x * 0.2).sin() * 0.7, (y * 0.13).cos() * 0.6, 0.9];
        let size = n.iter().map(|v| v * v).sum::<f32>().sqrt();
        wanted.push(n.map(|v| v / size));
        rgba.extend(n.map(|v| (v * 0.8 * 127.0 + 128.5) as u8));
        rgba.push(255);
    }
    let packed = pack(w as u32, h as u32, &rgba, Kind::Relief, Care::Good);
    let mut worst = 1.0_f32;
    for (got, want) in read(&packed, 0).1.iter().zip(wanted) {
        let [x, y] = [got[0], got[1]].map(|v| (v - 128.0) / 127.0);
        let z = (1.0 - x * x - y * y).max(0.0).sqrt();
        worst = worst.min(x * want[0] + y * want[1] + z * want[2]);
    }
    assert!(
        worst > 3_f32.to_radians().cos(),
        "{}°",
        worst.acos().to_degrees()
    );
    // Seen from afar the waves are gone, and every normal still has the length 1.
    let (_, last) = read(&packed, packed.levels.len() - 1);
    let [x, y] = [last[0][0], last[0][1]].map(|v| (v - 128.0) / 127.0);
    assert!(x.hypot(y) < 0.2, "{x} {y}");
}

#[test]
fn reliefs_of_two_numbers_are_the_same_without_the_third() {
    let mut whole = Vec::new();
    for at in 0..64 * 64_usize {
        let [x, y] = [at % 64, at / 64].map(|v| v as f32);
        let n = [(x * 0.2).sin() * 0.7, (y * 0.13).cos() * 0.6, 0.9];
        let size = n.iter().map(|v| v * v).sum::<f32>().sqrt();
        whole.extend(n.map(|v| (v / size * 127.0 + 128.5) as u8));
        whole.push(255);
    }
    let want = straightened(&whole);
    // Empty, or as good as that after some other compression.
    for blue in [0, 3, 128] {
        let mut two = whole.clone();
        for pixel in two.as_chunks_mut::<4>().0 {
            pixel[2] = blue;
        }
        for (at, (got, want)) in straightened(&two).iter().zip(&want).enumerate() {
            assert!(got.abs_diff(*want) <= 2, "{blue}, byte {at}: {got} {want}");
        }
    }
}

#[test]
fn smaller_sizes_are_mixed_as_light() {
    // Black and white in turn are a grey of half the light, which is 188 in sRGB.
    let checks: Vec<u8> = (0..64 * 64_usize)
        .flat_map(|at| {
            let v = if (at % 64 + at / 64) % 2 == 0 { 255 } else { 0 };
            [v, v, v, 255]
        })
        .collect();
    for (kind, grey) in [(Kind::Color, 188.0), (Kind::Numbers, 128.0)] {
        let packed = pack(64, 64, &checks, kind, Care::Good);
        for level in 1..packed.levels.len() {
            for pixel in read(&packed, level).1 {
                assert!(
                    (pixel[0] - grey).abs() <= 1.5,
                    "{kind:?} {level}: {pixel:?}"
                );
            }
        }
    }
}

#[test]
fn sides_that_are_no_powers_of_two_keep_their_picture() {
    // 100 by 60 has levels of 25 by 15 and 3 by 1, which end in the middle of a block.
    let (width, height) = (100, 60);
    let slope = |x: f32, y: f32| [x * 200.0, y * 200.0, 100.0];
    let rgba: Vec<u8> = (0..width * height)
        .flat_map(|at| {
            let [x, y] = [at % width, at / width].map(|v| v as f32 + 0.5);
            let [r, g, b] = slope(x / width as f32, y / height as f32).map(|v| (v + 0.5) as u8);
            [r, g, b, 255]
        })
        .collect();
    let packed = pack(width, height, &rgba, Kind::Numbers, Care::Good);
    assert_eq!(packed.levels.len(), 7);
    let close = |pixels: &[[f32; 4]], w: usize, most: f32| {
        let h = pixels.len() / w;
        for (at, got) in pixels.iter().enumerate() {
            let [x, y] = [(at % w, w), (at / w, h)].map(|(v, n)| (v as f32 + 0.5) / n as f32);
            for (got, want) in got.iter().zip(slope(x, y)) {
                assert!((got - want).abs() < most, "{w} by {h}: {at} {got} {want}");
            }
        }
    };
    // Where blocks end. The smallest ones hold more change than a block can say.
    for level in 0..4 {
        let (w, pixels) = read(&packed, level);
        close(&pixels, w, 6.0);
    }
    // What goes into the blocks is right at every size.
    let mut from = (rgba, [width as usize, height as usize]);
    while from.1 != [3, 1] {
        let to = from.1.map(|side| side / 2);
        let half = halved(&from.0, from.1, to, Kind::Numbers);
        let texels = half.as_chunks::<4>().0.iter();
        let texels: Vec<_> = texels.map(|texel| texel.map(f32::from)).collect();
        close(&texels, to[0], 3.0);
        from = (half, to);
    }
}

#[test]
fn holes_keep_their_edges() {
    let [w, h] = [128_usize, 128];
    let mut rgba = surface(w as u32, h as u32);
    let inside = |at: usize| {
        let [x, y] = [at % w, at / w].map(|v| v as f32 - 63.5);
        x.hypot(y) < 40.0
    };
    for (at, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        pixel[3] = if inside(at) { 255 } else { 0 };
    }
    let packed = pack(w as u32, h as u32, &rgba, Kind::Color, Care::Good);
    let (_, pixels) = read(&packed, 0);
    let wrong = (pixels.iter().enumerate()).filter(|(at, pixel)| (pixel[3] > 127.5) != inside(*at));
    assert_eq!(wrong.count(), 0);
}

#[test]
fn only_sizes_that_cards_take_fit() {
    assert!(fits(64, 64) && fits(2048, 1024) && fits(100, 60) && fits(1024, 4));
    for (width, height) in [(4, 4), (32, 32), (66, 64), (1023, 1024), (0, 64), (0, 0)] {
        assert!(!fits(width, height), "{width} {height}");
    }
}

#[test]
fn fast_halved_and_straightened_match_scalar_reference() {
    // Odd-multiple width (e.g. 26 -> 13) exercises both AVX2 vector body and scalar tail.
    let rgba = surface(26, 18);
    let mut scalar_lin = vec![0_u8; 13 * 9 * 4];
    for y in 0..9 {
        let r0 = &rgba[(2 * y) * 26 * 4..(2 * y + 1) * 26 * 4];
        let r1 = &rgba[(2 * y + 1) * 26 * 4..(2 * y + 2) * 26 * 4];
        halved_2x2_linear_row_scalar(r0, r1, &mut scalar_lin[y * 13 * 4..(y + 1) * 13 * 4]);
    }
    assert_eq!(
        halved_on(&rgba, [26, 18], [13, 9], Kind::Numbers, false),
        scalar_lin
    );
    assert_eq!(
        halved_on(&rgba, [26, 18], [13, 9], Kind::Numbers, true),
        scalar_lin
    );

    // Large size exercises parallel band splitting for both sRGB and linear paths.
    let big = surface(256, 256);
    assert_eq!(
        halved_on(&big, [256, 256], [128, 128], Kind::Numbers, true),
        halved_on(&big, [256, 256], [128, 128], Kind::Numbers, false)
    );
    assert_eq!(
        halved_on(&big, [256, 256], [128, 128], Kind::Color, true),
        halved_on(&big, [256, 256], [128, 128], Kind::Color, false)
    );

    // Straightened normals: mix z == 0, z == 128, z == 255 and non-multiple-of-8 length (37 px).
    let mut norm = vec![0_u8; 37 * 4];
    for (i, px) in norm.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px[0] = ((i * 37) % 256) as u8;
        px[1] = ((i * 73 + 19) % 256) as u8;
        px[2] = match i % 4 {
            0 => 0,
            1 => 128,
            2 => 200,
            _ => 255,
        };
        px[3] = (i * 11) as u8;
    }
    let mut scalar_norm = vec![0_u8; norm.len()];
    straightened_slice_scalar(&norm, &mut scalar_norm);
    assert_eq!(straightened_on(&norm, false), scalar_norm);

    let mut big_scalar = vec![0_u8; big.len()];
    straightened_slice_scalar(&big, &mut big_scalar);
    assert_eq!(straightened_on(&big, true), big_scalar);
}
