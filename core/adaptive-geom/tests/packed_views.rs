//! What `scene` unpacks from glTF files, beside what meshoptimizer itself unpacks.
use meshopt::ffi;
use scene::gltf_packed::{Packed, unpack};
use std::time::Instant;

/// Numbers that look like chance and are the same every time.
struct Luck(u32);

impl Luck {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

fn own(bytes: &[u8], (count, stride): (usize, usize), mode: &str, filter: &str) -> Option<Vec<u8>> {
    let packed = Packed {
        bytes,
        stride,
        count,
        mode,
        filter,
    };
    unpack(&packed, count * stride)
}

fn theirs(bytes: &[u8], (count, stride): (usize, usize), mode: &str) -> Option<Vec<u8>> {
    let mut out = vec![0_u32; (count * stride).div_ceil(4)];
    let to = out.as_mut_ptr().cast();
    let (from, size) = (bytes.as_ptr(), bytes.len());
    // SAFETY: there is room for all elements, and the decoders check what they read.
    let result = unsafe {
        match mode {
            "ATTRIBUTES" => ffi::meshopt_decodeVertexBuffer(to, count, stride, from, size),
            "TRIANGLES" => ffi::meshopt_decodeIndexBuffer(to, count, stride, from, size),
            _ => ffi::meshopt_decodeIndexSequence(to, count, stride, from, size),
        }
    };
    let mut out: Vec<u8> = out.iter().flat_map(|v| v.to_ne_bytes()).collect();
    out.truncate(count * stride);
    (result == 0).then_some(out)
}

/// Both say the same of it, and of it with some bytes changed or cut off. Damage that theirs does not see gives
/// the same garbage in both.
fn compare(bytes: &[u8], size: (usize, usize), mode: &str, luck: &mut Luck) -> Vec<u8> {
    let whole = theirs(bytes, size, mode).expect("it was packed by the same library");
    assert!(
        own(bytes, size, mode, "NONE").as_ref() == Some(&whole),
        "{mode} {size:?}"
    );
    for round in 0..12 {
        let mut broken = bytes.to_vec();
        if round % 3 == 0 {
            broken.truncate(luck.next() as usize % bytes.len());
        } else {
            for _ in 0..=round % 4 {
                let at = luck.next() as usize % bytes.len();
                broken[at] = luck.next() as u8;
            }
        }
        let ours = own(&broken, size, mode, "NONE");
        if let Some(theirs) = theirs(&broken, size, mode) {
            assert!(ours == Some(theirs), "damaged {mode} {size:?}");
        }
    }
    whole
}

#[test]
fn vertices_are_the_same() {
    let mut luck = Luck(7);
    for stride in [4_usize, 12, 16, 20, 48, 100, 256] {
        for count in [1_usize, 16, 17, 256, 257, 1400] {
            for kind in 0..5 {
                let words = stride / 4;
                let mut data = vec![0_u32; count * words];
                for (i, word) in data.iter_mut().enumerate() {
                    let (vertex, k) = ((i / words) as u32, (i % words) as u32);
                    *word = match kind {
                        0 => 0x0102_0304,
                        1 => vertex * (k + 1),
                        2 => ((vertex as f32 * 0.01 + k as f32).sin() * 3.0).to_bits(),
                        3 => ((vertex * 7) & 0xffff) | (luck.next() & 0xff) << 16,
                        _ => luck.next(),
                    };
                }
                for (version, level) in [(0, 0), (1, 0), (1, 1), (1, 2), (1, 3)] {
                    // SAFETY: the sizes are those of the slices.
                    let packed = unsafe {
                        let most = ffi::meshopt_encodeVertexBufferBound(count, stride);
                        let mut out = vec![0; most];
                        let from = data.as_ptr().cast();
                        let size = ffi::meshopt_encodeVertexBufferLevel(
                            out.as_mut_ptr(),
                            most,
                            from,
                            count,
                            stride,
                            level,
                            version,
                        );
                        out.truncate(size);
                        out
                    };
                    let out = compare(&packed, (count, stride), "ATTRIBUTES", &mut luck);
                    assert!(out == meshopt::typed_to_bytes(&data));
                }
            }
        }
    }
}

#[test]
fn indices_are_the_same() {
    let mut luck = Luck(11);
    let side = 90;
    let mut grid: Vec<u32> = Vec::new();
    for y in 0..side {
        for x in 0..side {
            let a = y * (side + 1) + x;
            grid.extend([a, a + 1, a + side + 1, a + 1, a + side + 2, a + side + 1]);
        }
    }
    let far: Vec<u32> = (0..999).map(|_| luck.next()).collect();
    let near: Vec<u32> = (0..3000).map(|_| luck.next() % 40).collect();
    let sorted = meshopt::optimize_vertex_cache(&grid, (side as usize + 1).pow(2));
    for version in [0, 1] {
        // SAFETY: no other test of this program packs indices.
        unsafe { meshopt::encode_index_version(version) };
        for all in [&grid, &far, &near, &sorted] {
            for count in [3, 30, all.len()] {
                let some = &all[..count];
                let triangles = meshopt::encode_index_buffer(some, usize::MAX >> 33).unwrap();
                let row = meshopt::encode_index_sequence(some, usize::MAX >> 33).unwrap();
                for stride in [2, 4] {
                    compare(&triangles, (count, stride), "TRIANGLES", &mut luck);
                    compare(&row, (count, stride), "INDICES", &mut luck);
                }
            }
        }
    }
}

#[test]
fn filters_do_the_same() {
    let mut luck = Luck(13);
    let count = 40_000;
    for (filter, stride) in [
        ("OCTAHEDRAL", 4),
        ("OCTAHEDRAL", 8),
        ("QUATERNION", 8),
        ("EXPONENTIAL", 4),
        ("EXPONENTIAL", 12),
        ("COLOR", 4),
        ("COLOR", 8),
    ] {
        let words = count * stride / 4;
        let mut data: Vec<u32> = match (filter, stride) {
            // Numbers that a packer writes: others are not directions, turns and colours.
            ("OCTAHEDRAL" | "QUATERNION" | "COLOR", _) => {
                let mut floats: Vec<f32> = Vec::new();
                for _ in 0..count {
                    let mut v: [f32; 4] =
                        std::array::from_fn(|_| (luck.next() % 2001) as f32 / 1000.0 - 1.0);
                    let long = match filter {
                        "OCTAHEDRAL" => v[0].hypot(v[1]).hypot(v[2]),
                        _ => v[0].hypot(v[1]).hypot(v[2]).hypot(v[3]),
                    };
                    if filter == "COLOR" {
                        v = v.map(f32::abs);
                    } else if long > 0.0 {
                        v = v.map(|v| v / long);
                        if filter == "OCTAHEDRAL" {
                            v[3] = 0.0;
                        }
                    }
                    floats.extend(v);
                }
                let mut out = vec![0; words];
                let to = out.as_mut_ptr().cast();
                let bits = if stride == 4 { 8 } else { 14 };
                // SAFETY: there are four floats for each element, and room for all of them.
                unsafe {
                    match filter {
                        "OCTAHEDRAL" => {
                            ffi::meshopt_encodeFilterOct(to, count, stride, bits, floats.as_ptr())
                        }
                        "QUATERNION" => {
                            ffi::meshopt_encodeFilterQuat(to, count, stride, bits, floats.as_ptr())
                        }
                        _ => {
                            ffi::meshopt_encodeFilterColor(to, count, stride, bits, floats.as_ptr())
                        }
                    }
                }
                out
            }
            // Powers whose results are ordinary numbers, in the highest byte.
            _ => (0..words)
                .map(|_| {
                    let power = (luck.next() % 200) as i32 - 100;
                    luck.next() & 0xff_ffff | (power as u32) << 24
                })
                .collect(),
        };
        // SAFETY: the sizes are those of the slices.
        let packed = unsafe {
            let most = ffi::meshopt_encodeVertexBufferBound(count, stride);
            let mut out = vec![0; most];
            let size = ffi::meshopt_encodeVertexBuffer(
                out.as_mut_ptr(),
                most,
                data.as_ptr().cast(),
                count,
                stride,
            );
            out.truncate(size);
            out
        };
        let ours = own(&packed, (count, stride), "ATTRIBUTES", filter).unwrap();
        let to = data.as_mut_ptr().cast();
        // SAFETY: `data` has all elements.
        unsafe {
            match filter {
                "OCTAHEDRAL" => ffi::meshopt_decodeFilterOct(to, count, stride),
                "QUATERNION" => ffi::meshopt_decodeFilterQuat(to, count, stride),
                "COLOR" => ffi::meshopt_decodeFilterColor(to, count, stride),
                _ => ffi::meshopt_decodeFilterExp(to, count, stride),
            }
        }
        let theirs = meshopt::typed_to_bytes(&data);
        if filter == "EXPONENTIAL" {
            assert!(ours == theirs, "{filter} {stride}");
            continue;
        }
        // Several numbers at a time are rounded by other rules than one alone: halves go to the even side.
        let wide = stride / 4;
        let off = ours.chunks(wide).zip(theirs.chunks(wide)).map(|(a, b)| {
            let read = |v: &[u8]| match v {
                [a] => i32::from(*a as i8),
                _ => i32::from(i16::from_le_bytes([v[0], v[1]])),
            };
            let bits = 8 * wide as u32;
            let gap = read(a).abs_diff(read(b));
            gap.min((1 << bits) - gap)
        });
        assert!(off.max() <= Some(1), "{filter} {stride}");
    }
}

#[test]
fn what_cannot_be_is_refused() {
    let vertices = vec![[1_u32, 2, 3]; 64];
    let packed = meshopt::encode_vertex_buffer(&vertices).unwrap();
    assert!(own(&packed, (64, 12), "ATTRIBUTES", "NONE").is_some());
    for (size, mode, filter) in [
        ((64, 10), "ATTRIBUTES", "NONE"),
        ((64, 0), "ATTRIBUTES", "NONE"),
        ((64, 260), "ATTRIBUTES", "NONE"),
        ((64, 12), "ATTRIBUTES", "OCTAHEDRAL"),
        ((64, 12), "ATTRIBUTES", "SOMETHING"),
        ((64, 4), "TRIANGLES", "NONE"),
        ((1 << 30, 12), "ATTRIBUTES", "NONE"),
    ] {
        assert_eq!(
            own(&packed, size, mode, filter),
            None,
            "{size:?} {mode} {filter}"
        );
    }
    let short = Packed {
        bytes: &packed,
        stride: 12,
        count: 64,
        mode: "ATTRIBUTES",
        filter: "NONE",
    };
    assert_eq!(unpack(&short, 64 * 12 - 4), None);
}

#[test]
#[ignore = "measures"]
fn how_fast_it_is() {
    let count = 1_000_000;
    let data: Vec<[f32; 4]> = (0..count)
        .map(|i| [0.001, 0.002, 0.0003, 0.01].map(|k| (i as f32 * k).sin()))
        .collect();
    let packed = meshopt::encode_vertex_buffer(&data).unwrap();
    for (name, run) in [
        ("ours", own as fn(&[u8], _, &str, &str) -> _),
        ("theirs", |b, s, m, _| theirs(b, s, m)),
    ] {
        let begin = Instant::now();
        assert!(run(&packed, (count, 16), "ATTRIBUTES", "NONE").is_some());
        println!(
            "{name}: 16 MB from {} MB in {:?}",
            packed.len() / 1_000_000,
            begin.elapsed()
        );
    }
}
