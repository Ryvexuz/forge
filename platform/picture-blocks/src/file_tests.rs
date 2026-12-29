use super::*;

// From the Khronos sample model CarConcept, CC BY 4.0, see tests/media/README.md.
const ETC1S: &[u8] = include_bytes!("../tests/media/Dot_C.ktx2");
const UASTC: &[u8] = include_bytes!("../tests/media/Rib_N.ktx2");
const WIDE: &[u8] = include_bytes!("../tests/media/Hex_N.ktx2");

fn open(bytes: &[u8]) -> Result<File, String> {
    File::open(bytes.to_vec())
}

/// Reads all there is in a file, as whoever shows it would.
fn read(bytes: &[u8]) -> Result<(), String> {
    let file = open(bytes)?;
    for most in [u32::MAX, 16, 1] {
        file.ready(most)?;
        file.pixels(most, Kind::Color)?;
    }
    Ok(())
}

fn pixels(ready: &Ready, level: usize) -> Vec<[f32; 4]> {
    let [width, height] = [ready.width, ready.height].map(|side| (side as usize >> level).max(1));
    let layout = Layout::Blocks(ready.blocks);
    let data = &ready.levels[level];
    let mut out = Vec::new();
    let stored = Stored {
        size: [width, height],
        layout,
        at: 0..data.len(),
    };
    stored.rows(data, |row| out.extend(row.to_vec())).unwrap();
    out
}

/// The largest difference between two pictures from 0 to 255, and the root of the mean square.
fn apart(rgba: &[u8], other: &[[f32; 4]]) -> (f32, f32) {
    assert_eq!(rgba.len(), other.len() * 4);
    let pairs = rgba.iter().zip(other.as_flattened());
    let off = pairs.map(|(a, b)| (f32::from(*a) - b * 255.0).abs());
    let (most, sum) = off.fold((0.0_f32, 0.0), |(most, sum), v| (most.max(v), sum + v * v));
    (most, (sum / rgba.len() as f32).sqrt())
}

/// A KTX2 file from its levels, the largest first, each with its length without zstd.
fn file(format: u32, size: [u32; 2], scheme: u32, levels: &[(Vec<u8>, usize)]) -> Vec<u8> {
    let mut out = MARK.to_vec();
    let numbers = [
        format,
        1,
        size[0],
        size[1],
        0,
        0,
        1,
        levels.len() as u32,
        scheme,
    ];
    out.extend(numbers.iter().flat_map(|n| n.to_le_bytes()));
    out.resize(LEVELS, 0);
    let mut at = LEVELS + levels.len() * ENTRY;
    for (bytes, whole) in levels {
        for number in [at, bytes.len(), *whole] {
            out.extend((number as u64).to_le_bytes());
        }
        at += bytes.len();
    }
    out.extend(levels.iter().flat_map(|(bytes, _)| bytes.clone()));
    out
}

#[test]
fn both_kinds_of_basis_universal_become_blocks_and_pixels() {
    // UASTC was made to become BC7, and nearly nothing is lost. A block of ETC1S has colours that are
    // not on a line where one of them is as dark or bright as can be, and BC7 as it is made from that
    // puts them on one.
    for (name, bytes, size, most_off, mean_off) in [
        ("ETC1S", ETC1S, (128, 128), 45.0, 8.0),
        ("UASTC", UASTC, (32, 32), 5.0, 1.0),
        ("wide", WIDE, (64, 32), 5.0, 1.2),
    ] {
        let file = open(bytes).unwrap();
        assert_eq!(file.size(), size);
        let ready = file.ready(u32::MAX).unwrap().unwrap();
        assert_eq!(
            (ready.blocks, ready.width, ready.height),
            (Blocks::Bc7, size.0, size.1)
        );
        let count = size.0.max(size.1).ilog2() + 1;
        assert_eq!(ready.levels.len(), count as usize);
        for level in 0..count {
            let most = size.0.max(size.1) >> level;
            let (width, height, rgba) = file.pixels(most, Kind::Numbers).unwrap();
            assert_eq!((width, height), file.size_of(level));
            let (most, mean) = apart(&rgba, &pixels(&ready, level as usize));
            assert!(
                most < most_off && mean < mean_off,
                "{name} {level}: {most} {mean}"
            );
        }
        let (.., rgba) = file.pixels(u32::MAX, Kind::Numbers).unwrap();
        let [least, most] = [rgba.iter().min(), rgba.iter().max()].map(|v| *v.unwrap());
        assert!(most - least > 60, "{name} shows something");
    }
}

#[test]
fn a_limit_leaves_out_the_largest_sizes() {
    let file = open(WIDE).unwrap();
    let whole = file.ready(64).unwrap().unwrap();
    for (most, left_out, size) in [(63, 1, (32, 16)), (16, 2, (16, 8)), (9, 3, (8, 4))] {
        let less = file.ready(most).unwrap().unwrap();
        assert_eq!((less.width, less.height), size);
        assert_eq!(less.levels, whole.levels[left_out..]);
        let (width, height, _) = file.pixels(most, Kind::Color).unwrap();
        assert_eq!((width, height), size);
    }
    // 4 by 2 pixels are not whole blocks.
    assert_eq!(file.ready(4).unwrap(), None);
    assert_eq!(file.pixels(4, Kind::Color).unwrap().2.len(), 4 * 2 * 4);
    assert_eq!(file.pixels(0, Kind::Color).unwrap().2.len(), 4);
}

#[test]
fn without_smaller_sizes_they_are_made() {
    // Red on the left and blue on the right, once as it is and once with zstd.
    let rgba: Vec<u8> = (0..64)
        .flat_map(|at| match at % 8 < 4 {
            true => [255, 0, 0, 255],
            false => [0, 0, 255, 255],
        })
        .collect();
    let file = open(&file(43, [8, 8], 0, &[(rgba.clone(), 256)])).unwrap();
    assert_eq!(file.ready(u32::MAX).unwrap(), None);
    assert_eq!(file.pixels(8, Kind::Color).unwrap(), (8, 8, rgba));
    let (2, 2, small) = file.pixels(3, Kind::Color).unwrap() else {
        panic!("another size");
    };
    assert_eq!(small[..8], [255, 0, 0, 255, 0, 0, 255, 255]);
    // Mixed as light.
    let (.., one) = file.pixels(1, Kind::Color).unwrap();
    assert_eq!(one, [188, 0, 188, 255]);
}

#[test]
fn blocks_that_are_ready_stay_as_they_are() {
    let level = |side: usize, bytes: usize| {
        let blocks = side.div_ceil(4).pow(2) * bytes;
        let bytes: Vec<u8> = (0..blocks).map(|at| (at * 7 + side) as u8).collect();
        (bytes, blocks)
    };
    for (format, blocks) in [
        (133, Blocks::Bc1 { holes: true }),
        (138, Blocks::Bc3),
        (139, Blocks::Bc4 { signed: false }),
        (141, Blocks::Bc5 { signed: false }),
        (145, Blocks::Bc7),
        (146, Blocks::Bc7),
    ] {
        let levels = [16, 8, 4, 2, 1].map(|side| level(side, blocks.bytes()));
        let bytes = file(format, [16, 16], 0, &levels);
        let ready = open(&bytes).unwrap().ready(16).unwrap().unwrap();
        assert_eq!(ready.blocks, blocks);
        assert!(
            ready
                .levels
                .iter()
                .eq(levels.iter().map(|(bytes, _)| bytes))
        );
        assert_eq!(
            open(&bytes)
                .unwrap()
                .ready(8)
                .unwrap()
                .unwrap()
                .levels
                .len(),
            4
        );
        // Shaders do not know numbers below zero.
        if let Blocks::Bc5 { .. } = blocks {
            let bytes = file(format + 1, [16, 16], 0, &levels);
            assert_eq!(open(&bytes).unwrap().ready(16).unwrap(), None);
            assert!(open(&bytes).unwrap().pixels(16, Kind::Relief).is_ok());
        }
    }
}

#[test]
fn a_file_on_the_disk_says_the_same_as_one_in_memory() {
    let levels = [16, 8, 4, 2, 1].map(|side: usize| {
        let bytes: Vec<u8> = (0..side.div_ceil(4).pow(2) * 16)
            .map(|at| (at * 5 + side) as u8)
            .collect();
        (bytes.clone(), bytes.len())
    });
    let blocks = file(145, [16, 16], 0, &levels);
    let path = std::env::temp_dir().join(format!("picture-file-{}", std::process::id()));
    for bytes in [ETC1S, UASTC, WIDE, &blocks] {
        std::fs::write(&path, bytes).unwrap();
        let (there, _) = FileBytes::open(&path, u64::MAX).unwrap();
        let (there, here) = (File::open(there).unwrap(), open(bytes).unwrap());
        assert_eq!(there.size(), here.size());
        for most in [u32::MAX, 16, 8, 1] {
            assert_eq!(there.ready(most), here.ready(most));
            let pixels = [&there, &here].map(|file| file.pixels(most, Kind::Color).unwrap());
            assert_eq!(pixels[0], pixels[1]);
        }
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn zstd_is_undone_to_the_length_that_the_picture_needs() {
    // What the sample holds without zstd shows the same.
    let first = open(UASTC).unwrap();
    let levels: Vec<_> = (0..first.count())
        .map(|level| {
            let held = &UASTC[first.levels[level as usize].clone()];
            first.plain(held, level).unwrap().into_owned()
        })
        .map(|bytes| (bytes.clone(), bytes.len()))
        .collect();
    let mut plain = file(0, [32, 32], 0, &levels);
    // Its description comes along.
    let from = number(UASTC, 48).unwrap() as usize;
    let length = number(UASTC, 52).unwrap() as usize;
    let at = plain.len() as u32;
    plain[48..52].copy_from_slice(&at.to_le_bytes());
    plain[52..56].copy_from_slice(&(length as u32).to_le_bytes());
    plain.extend(&UASTC[from..from + length]);
    let second = open(&plain).unwrap();
    assert!(!second.zstd && first.zstd);
    assert_eq!(second.ready(32), first.ready(32));

    // A level that says it is longer, or is.
    let place = LEVELS + 16;
    for wrong in [0, 1023, 1025, u64::MAX, 1 << 40] {
        let mut bytes = UASTC.to_vec();
        bytes[place..place + 8].copy_from_slice(&u64::to_le_bytes(wrong));
        assert!(open(&bytes).is_err(), "{wrong}");
    }
}

#[test]
fn broken_files_are_refused_without_harm() {
    for bytes in [ETC1S, UASTC, WIDE] {
        assert!(read(bytes).is_ok());
        for length in 0..bytes.len() {
            let _ = read(&bytes[..length]);
        }
        assert!(read(&bytes[..bytes.len() / 2]).is_err());
        // Any byte may be wrong. The description at the start matters most.
        let mut chance = 7_u32;
        for turn in 0..3000 {
            chance = chance.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let within = if turn % 2 == 0 { 300 } else { bytes.len() };
            let at = (chance >> 8) as usize % within.min(bytes.len());
            let mut wrong = bytes.to_vec();
            wrong[at] = match turn % 3 {
                0 => 0xff,
                1 => 0,
                _ => chance as u8,
            };
            let _ = read(&wrong);
        }
    }
    let good = |size| file(145, size, 0, &[(vec![0; 16], 16)]);
    assert!(open(&good([4, 4])).is_ok());
    for size in [[0, 4], [4, 0], [16_385, 1], [16_384, 16_384], [u32::MAX; 2]] {
        assert!(open(&good(size)).is_err(), "{size:?}");
    }
    // Depth, layers, faces, too many levels, and an unknown way to compress.
    for (at, value) in [
        (28, 1),
        (32, 2),
        (36, 6),
        (40, 4),
        (40, u32::MAX),
        (44, 1),
        (44, 3),
    ] {
        let mut bytes = good([4, 4]);
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        assert!(open(&bytes).is_err(), "{value} at {at}");
    }
}

#[test]
fn parallel_uastc_and_bc7_bytes_of_match_reference() {
    let sample = open(UASTC).unwrap();
    let held = &UASTC[sample.levels[0].clone()];
    let raw_32 = sample.plain(held, 0).unwrap();
    // Tile 32x32 (64 blocks) into 256x256 (4096 blocks) to exercise parallel chunks.
    let mut raw_256 = Vec::with_capacity(4096 * 16);
    for _ in 0..64 {
        raw_256.extend_from_slice(&raw_32);
    }
    let bc7 = transcode_uastc_level_bc7(&raw_256).unwrap();
    let mut seq_bc7 = vec![0_u8; raw_256.len()];
    for (s, d) in raw_256
        .as_chunks::<16>()
        .0
        .iter()
        .zip(seq_bc7.as_chunks_mut::<16>().0)
    {
        *d = basisu::uastc::bc7::transcode_uastc_to_bc7(s).unwrap();
    }
    assert_eq!(bc7, seq_bc7);

    let rgba = unpack_uastc_level_rgba(&raw_256, 256, 256).unwrap();
    let mut seq_rgba = vec![0_u8; 256 * 256 * 4];
    basisu::dispatch::transcode_uastc(
        &raw_256,
        true,
        64,
        64,
        256,
        256,
        basisu::dispatch::target::RGBA32,
        0,
        &mut seq_rgba,
    )
    .unwrap();
    assert_eq!(rgba, seq_rgba);

    // Direct u8 BC7 bytes_of must match Stored::rows float-roundtrip bit-for-bit.
    let fast_bytes = bytes_of(&bc7, Layout::Blocks(Blocks::Bc7), (256, 256)).unwrap();
    let mut ref_bytes = Vec::with_capacity(256 * 256 * 4);
    Stored {
        size: [256, 256],
        layout: Layout::Blocks(Blocks::Bc7),
        at: 0..bc7.len(),
    }
    .rows(&bc7, |row| {
        ref_bytes.extend(row.as_flattened().iter().map(|v| (v * 255.0 + 0.5) as u8));
    })
    .unwrap();
    assert_eq!(fast_bytes, ref_bytes);
}
