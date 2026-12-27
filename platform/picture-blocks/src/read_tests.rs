use super::*;
use crate::{File, Kind};

/// Random blocks, each followed by the pixels that Pillow 12.1 reads from them. The 512 of BC7
/// have every mode with every way to divide a block.
const KNOWN: &[u8] = include_bytes!("../tests/media/blocks.bin");

/// Takes `count` blocks, and compares them where `test` says so.
fn check(
    known: &mut &[u8],
    count: usize,
    blocks: Blocks,
    channels: usize,
    test: impl Fn(usize, Pixel, &[u8]) -> Result<(), String>,
) {
    let (data, rest) = known.split_at(count * blocks.bytes());
    let (pixels, rest) = rest.split_at(count * 16 * channels);
    *known = rest;
    let pairs = data.chunks_exact(blocks.bytes());
    for (number, (block, wanted)) in pairs.zip(pixels.chunks_exact(16 * channels)).enumerate() {
        let got = blocks.read(block);
        for (at, (got, wanted)) in got.iter().zip(wanted.chunks_exact(channels)).enumerate() {
            if let Err(error) = test(number, *got, wanted) {
                panic!("{blocks:?}, block {number}, pixel {at}: {got:?}, not {wanted:?} {error}");
            }
        }
    }
}

fn within(most: f32) -> impl Fn(usize, Pixel, &[u8]) -> Result<(), String> {
    move |_, got, wanted| {
        let far = |(got, wanted): (&f32, &u8)| (got * 255.0 - f32::from(*wanted)).abs() > most;
        match got.iter().zip(wanted).any(far) {
            true => Err(format!("within {most}")),
            false => Ok(()),
        }
    }
}

#[test]
fn blocks_are_read_as_others_read_them() {
    let mut known = KNOWN;
    // This one is exact by its specification. For the others, Pillow rounds the ends of BC1 to
    // whole numbers, which is half a step, and cuts off what is between them, up to a whole one.
    check(&mut known, 512, Blocks::Bc7, 4, within(0.01));
    check(&mut known, 64, Blocks::Bc1 { holes: true }, 4, within(1.5));
    check(&mut known, 64, Blocks::Bc3, 4, within(1.5));
    check(&mut known, 64, Blocks::Bc2, 4, within(1.5));
    check(
        &mut known,
        64,
        Blocks::Bc4 { signed: false },
        1,
        within(1.01),
    );
    // The third channel is worked out here.
    let two = |_, got: Pixel, wanted: &[u8]| within(1.01)(0, got, &wanted[..2]);
    check(&mut known, 64, Blocks::Bc5 { signed: false }, 3, two);
    check(&mut known, 64, Blocks::Bc5 { signed: true }, 3, two);
    assert!(known.is_empty());
}

#[test]
fn directions_have_their_third_part() {
    // Straight up: both channels in the middle.
    let mut block = [0; 16];
    for at in [0, 1, 8, 9] {
        block[at] = 128;
    }
    let up = Blocks::Bc5 { signed: false }.read(&block)[0];
    assert!((up[0] - 0.5).abs() < 0.01 && up[2] > 0.99, "{up:?}");
    let up = Blocks::Bc5 { signed: true }.read(&[0; 16])[0];
    assert_eq!(up, [0.5, 0.5, 1.0, 1.0]);
}

#[test]
fn what_is_not_allowed_is_nothing() {
    assert_eq!(Blocks::Bc7.read(&[0; 16]), [[0.0; 4]; 16]);
    let [solid, hole] = [false, true].map(|holes| Blocks::Bc1 { holes }.read(&[0xff; 8])[0]);
    assert_eq!((solid, hole), ([0.0, 0.0, 0.0, 1.0], [0.0; 4]));
}

fn dds_file(size: [u32; 2], name: &[u8; 4], format: Option<u32>) -> Vec<u8> {
    let mut out = vec![0; 128];
    out[..4].copy_from_slice(b"DDS ");
    out[12..16].copy_from_slice(&size[1].to_le_bytes());
    out[16..20].copy_from_slice(&size[0].to_le_bytes());
    out[80] = 4;
    out[84..88].copy_from_slice(name);
    if let Some(format) = format {
        out.extend(format.to_le_bytes());
        out.extend([0; 16]);
    }
    out
}

fn ktx2_file(size: [u32; 2], format: u32, start: u64, length: u64) -> Vec<u8> {
    let mut out = vec![0; 104];
    out[..12].copy_from_slice(b"\xabKTX 20\xbb\r\n\x1a\n");
    out[12..16].copy_from_slice(&format.to_le_bytes());
    out[20..24].copy_from_slice(&size[0].to_le_bytes());
    out[24..28].copy_from_slice(&size[1].to_le_bytes());
    (out[36], out[40]) = (1, 1);
    out[80..88].copy_from_slice(&start.to_le_bytes());
    out[88..96].copy_from_slice(&length.to_le_bytes());
    out
}

#[test]
fn files_of_both_kinds_are_put_together_from_their_blocks() {
    // 6 by 5 pixels are 2 by 2 blocks, of which some pixels are not in the picture.
    let blocks = &KNOWN[..64];
    let mut one = dds_file([6, 5], b"DX10", Some(98));
    let mut two = ktx2_file([6, 5], 145, 104, 64);
    one.extend(blocks);
    two.extend(blocks);
    let read: Vec<_> = blocks
        .as_chunks::<16>()
        .0
        .iter()
        .map(|it| Blocks::Bc7.read(it))
        .collect();
    let stored = dds(&one).unwrap().unwrap();
    assert_eq!(stored.size, [6, 5]);
    let mut rows = Vec::new();
    stored.rows(&one, |row| rows.push(row.to_vec())).unwrap();
    assert_eq!(rows.len(), 5);
    let mut bytes = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        assert_eq!(row.len(), 6);
        for (x, pixel) in row.iter().enumerate() {
            let wanted = read[y / 4 * 2 + x / 4][y % 4 * 4 + x % 4];
            assert_eq!(*pixel, wanted, "{x}, {y}");
            bytes.extend(wanted.map(|v| (v * 255.0).round() as u8));
        }
    }
    let two = File::open(two).unwrap();
    assert_eq!(two.pixels(6, Kind::Numbers).unwrap(), (6, 5, bytes));
    // Without compression.
    let mut plain = ktx2_file([1, 2], 44, 104, 8);
    plain.extend([255, 0, 0, 255, 0, 0, 255, 0]);
    let plain = File::open(plain).unwrap();
    let pixels = plain.pixels(2, Kind::Numbers).unwrap();
    assert_eq!(pixels, (1, 2, vec![0, 0, 255, 255, 255, 0, 0, 0]));
}

#[test]
fn damaged_files_are_refused() {
    let mut whole = dds_file([8, 8], b"ATI2", None);
    whole.extend([0; 64]);
    for length in 0..whole.len() {
        let file = &whole[..length];
        let read = dds(file).map(|stored| stored.and_then(|it| it.rows(file, |_| {})));
        assert!(!matches!(read, Some(Ok(()))), "{length} bytes");
    }
    let mut whole = ktx2_file([8, 8], 133, 104, 32);
    whole.extend([0; 32]);
    for length in 0..whole.len() {
        let file = &whole[..length];
        assert!(File::open(file.to_vec()).is_err(), "{length} bytes");
    }
    // Sizes and places that cannot be.
    for size in [[0, 8], [u32::MAX, u32::MAX], [40_000, 1]] {
        assert!(dds(&dds_file(size, b"DXT1", None)).unwrap().is_err());
    }
    let far = ktx2_file([8, 8], 133, u64::MAX, 32);
    assert!(File::open(far).is_err());
    // Zstandard where there is none, and BC6H.
    whole[44] = 2;
    whole[96] = 32;
    let packed = File::open(whole).unwrap();
    assert!(packed.pixels(8, Kind::Color).is_err());
    assert!(dds(&dds_file([4, 4], b"DX10", Some(95))).unwrap().is_err());
}
