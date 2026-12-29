//! Buffer views of glTF files that `EXT_meshopt_compression` or `KHR_meshopt_compression` has made smaller.
//!
//! The formats are those of [meshoptimizer](https://github.com/zeux/meshoptimizer) (Copyright 2016-2026 Arseny
//! Kapoulkine, MIT), and this is its plain decoder in Rust. Tests in `adaptive-geom` hold it against the original.

/// What a view says of its packed bytes.
pub struct Packed<'a> {
    pub bytes: &'a [u8],
    /// Bytes of one element once it is unpacked.
    pub stride: usize,
    pub count: usize,
    pub mode: &'a str,
    pub filter: &'a str,
}

/// No codec makes anything smaller than this part of what it was: a block of 256 elements takes a quarter of a
/// byte for each of theirs. Whatever says more would only take memory.
const SMALLEST: usize = 1024;

/// Unpacks it to `length` bytes. `None` when it is not what it says, or damaged.
#[must_use]
pub fn unpack(packed: &Packed, length: usize) -> Option<Vec<u8>> {
    let Packed {
        bytes,
        stride,
        count,
        mode,
        filter,
    } = *packed;
    if count.checked_mul(stride) != Some(length) || length / SMALLEST > bytes.len() {
        return None;
    }
    let mut out = match (mode, stride) {
        ("ATTRIBUTES", 4..=256) if stride.is_multiple_of(4) => vertices(bytes, count, stride)?,
        ("TRIANGLES", 2 | 4) if count.is_multiple_of(3) => {
            numbers(&triangles(bytes, count)?, stride)
        }
        ("INDICES", 2 | 4) => numbers(&sequence(bytes, count)?, stride),
        _ => return None,
    };
    match (filter, mode, stride) {
        ("NONE", ..) => {}
        ("OCTAHEDRAL", "ATTRIBUTES", 4) => each(&mut out, |v: [i8; 4]| {
            octahedral(v.map(i32::from), 127.0).map(|v| v as i8)
        }),
        ("OCTAHEDRAL", "ATTRIBUTES", 8) => {
            each_pair(&mut out, |v| {
                octahedral(v.map(|v| i32::from(v as i16)), 32767.0).map(|v| v as u16)
            });
        }
        ("QUATERNION", "ATTRIBUTES", 8) => each_pair(&mut out, |v| quaternion(v.map(|v| v as i16))),
        ("EXPONENTIAL", "ATTRIBUTES", _) => {
            for number in out.as_chunks_mut::<4>().0 {
                *number = exponential(u32::from_le_bytes(*number)).to_le_bytes();
            }
        }
        ("COLOR", "ATTRIBUTES", 4) => each(&mut out, |[y, co, cg, a]: [i8; 4]| {
            let own = [
                i32::from(y as u8),
                i32::from(co),
                i32::from(cg),
                i32::from(a as u8),
            ];
            color(own, 255.0).map(|v| v as i8)
        }),
        ("COLOR", "ATTRIBUTES", 8) => each_pair(&mut out, |[y, co, cg, a]| {
            let own = [
                i32::from(y),
                i32::from(co as i16),
                i32::from(cg as i16),
                i32::from(a),
            ];
            color(own, 65535.0).map(|v| v as u16)
        }),
        _ => return None,
    }
    Some(out)
}

/// Bytes from the first to the last.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (own, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(own)
    }

    #[inline(always)]
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    /// Seven bits in each byte, the lowest first. The highest bit says that more follow.
    #[inline(always)]
    fn number(&mut self) -> Option<u32> {
        let b0 = self.byte()?;
        if b0 < 128 {
            return Some(u32::from(b0));
        }
        let mut out = u32::from(b0 & 127);
        for k in 1..5 {
            let byte = self.byte()?;
            out |= u32::from(byte & 127) << (7 * k);
            if byte < 128 {
                break;
            }
        }
        Some(out)
    }

    /// Sixteen bytes that take so many bits each. All bits set mean that the whole byte comes after them.
    fn group(&mut self, bits: u32, out: &mut [u8; 16]) -> Option<()> {
        match bits {
            0 => *out = [0; 16],
            8 => out.copy_from_slice(self.take(16)?),
            _ => {
                let packed = self.take(2 * bits as usize)?;
                let (most, each) = ((1_u8 << bits) - 1, 8 / bits as usize);
                for (i, out) in out.iter_mut().enumerate() {
                    let at = (i % each) as u32 * bits;
                    // Single bits begin at the other end.
                    let shift = if bits == 1 { at } else { 8 - bits - at };
                    let value = packed[i / each] >> shift & most;
                    *out = if value == most { self.byte()? } else { value };
                }
            }
        }
        Some(())
    }

    /// One byte of each vertex, in groups that each have one of four sizes.
    fn column(&mut self, sizes: &[u32], out: &mut [u8]) -> Option<()> {
        let groups = out.len().div_ceil(16);
        let kinds = self.take(groups.div_ceil(4))?;
        for (i, out) in out.chunks_mut(16).enumerate() {
            let mut own = [0; 16];
            self.group(
                sizes[usize::from(kinds[i / 4] >> (i % 4 * 2) & 3)],
                &mut own,
            )?;
            out.copy_from_slice(&own[..out.len()]);
        }
        Some(())
    }
}

/// The most vertices of a block, and its most bytes.
const BLOCK: (usize, usize) = (256, 8192);

fn vertices(bytes: &[u8], count: usize, stride: usize) -> Option<Vec<u8>> {
    let mut reader = Reader(bytes);
    let version = match reader.byte()? {
        0xa0 => 0,
        0xa1 => 1,
        _ => return None,
    };
    let mut out = vec![0; count * stride];
    // At the end are the first vertex and what kind of number each four bytes hold, after some room.
    let (kinds, least) = if version == 0 {
        (0, 32)
    } else {
        (stride / 4, 24)
    };
    let end = reader.0.len().checked_sub((stride + kinds).max(least))?;
    let (packed, tail) = reader.0.split_at(end);
    let (first, kinds) = tail[tail.len() - stride - kinds..].split_at(stride);
    let mut last: [u8; 256] = [0; 256];
    last[..stride].copy_from_slice(first);

    let mut reader = Reader(packed);
    let block = ((BLOCK.1 / stride) & !15).min(BLOCK.0);
    let mut columns = [[0_u8; BLOCK.0]; 4];
    for out in out.chunks_mut(block * stride) {
        let count = out.len() / stride;
        let how = reader.take(kinds.len())?;
        for k in (0..stride).step_by(4) {
            for (j, column) in columns.iter_mut().enumerate() {
                let column = &mut column[..count];
                match how.get(k / 4).map(|how| how >> (2 * j) & 3) {
                    None => reader.column(&[0, 2, 4, 8], column)?,
                    Some(0) => reader.column(&[0, 1, 2, 4], column)?,
                    Some(1) => reader.column(&[1, 2, 4, 8], column)?,
                    Some(2) => column.fill(0),
                    _ => column.copy_from_slice(reader.take(count)?),
                }
            }
            let kind = kinds.get(k / 4).copied().unwrap_or(0);
            let last: &mut [u8; 4] = last[k..].first_chunk_mut()?;
            let each = out.chunks_exact_mut(stride).enumerate();
            let each = each.filter_map(|(i, out)| Some((i, out[k..].first_chunk_mut::<4>()?)));
            match kind & 3 {
                0 => each.for_each(|(i, out)| {
                    for j in 0..4 {
                        let v = columns[j][i];
                        last[j] = last[j].wrapping_add(v >> 1 ^ (v & 1).wrapping_neg());
                    }
                    *out = *last;
                }),
                1 => each.for_each(|(i, out)| {
                    for j in [0, 2] {
                        let v = u16::from_le_bytes([columns[j][i], columns[j + 1][i]]);
                        let before = u16::from_le_bytes([last[j], last[j + 1]]);
                        let now = before.wrapping_add(v >> 1 ^ (v & 1).wrapping_neg());
                        [last[j], last[j + 1]] = now.to_le_bytes();
                    }
                    *out = *last;
                }),
                2 => each.for_each(|(i, out)| {
                    let v = u32::from_le_bytes([0, 1, 2, 3].map(|j| columns[j][i]));
                    let turned = v.rotate_right(u32::from(kind >> 4));
                    *last = (turned ^ u32::from_le_bytes(*last)).to_le_bytes();
                    *out = *last;
                }),
                _ => return None,
            }
        }
    }
    reader.0.is_empty().then_some(out)
}

/// The last sixteen of something, seen from the newest one.
struct Recent<T>([T; 16], usize);

impl<T: Copy> Recent<T> {
    fn back(&self, by: u8) -> T {
        self.0[self.1.wrapping_sub(1 + usize::from(by)) & 15]
    }

    fn push(&mut self, value: T) {
        self.0[self.1] = value;
        self.1 = (self.1 + 1) & 15;
    }
}

/// The next number, counted up.
fn fresh(next: &mut u32) -> u32 {
    let own = *next;
    *next = own.wrapping_add(1);
    own
}

/// The number after or before `last` by a difference whose lowest bit says which.
fn moved(last: u32, by: u32) -> u32 {
    last.wrapping_add(by >> 1 ^ (by & 1).wrapping_neg())
}

fn triangles(bytes: &[u8], count: usize) -> Option<Vec<u32>> {
    let (most, body) = match bytes.split_first()? {
        (0xe0, body) => (15, body),
        (0xe1, body) => (13, body),
        _ => return None,
    };
    // A byte for each triangle, then what some of them need, then a table of common pairs.
    let (codes, body) = body.split_at_checked(count / 3)?;
    let (body, table) = body.split_at(body.len().checked_sub(16)?);
    let mut reader = Reader(body);
    let mut out = Vec::with_capacity(count);
    let mut edges = Recent([[u32::MAX; 2]; 16], 0);
    let mut corners = Recent([u32::MAX; 16], 0);
    let (mut next, mut last) = (0_u32, 0_u32);
    // Zero is a vertex that nobody has named, fifteen one far away, and the others were named lately.
    for &code in codes {
        if code < 0xf0 {
            let [a, b] = edges.back(code >> 4);
            let c = match code & 15 {
                0 => fresh(&mut next),
                k if k < most => corners.back(k),
                k => {
                    last = match k {
                        13 => last.wrapping_sub(1),
                        14 => last.wrapping_add(1),
                        _ => moved(last, reader.number()?),
                    };
                    last
                }
            };
            if code & 15 == 0 || code & 15 >= most {
                corners.push(c);
            }
            edges.push([c, b]);
            edges.push([a, c]);
            out.extend([a, b, c]);
            continue;
        }
        let listed = code < 0xfe;
        let pair = if listed {
            table[usize::from(code & 15)]
        } else {
            reader.byte()?
        };
        if !listed && pair == 0 {
            next = 0;
        }
        let kinds = [if code == 0xff { 15 } else { 0 }, pair >> 4, pair & 15];
        // Those that nobody has named come before those far away.
        let mut own = [0; 3];
        for (own, kind) in own.iter_mut().zip(kinds) {
            *own = match kind {
                0 => fresh(&mut next),
                15 if !listed => 0,
                // Counted from before this triangle.
                k => corners.back(k - 1),
            };
        }
        for (own, kind) in own.iter_mut().zip(kinds) {
            if kind == 15 && !listed {
                last = moved(last, reader.number()?);
                *own = last;
            }
        }
        for (k, own) in own.iter().enumerate() {
            if k == 0 || kinds[k] == 0 || kinds[k] == 15 && !listed {
                corners.push(*own);
            }
        }
        let [a, b, c] = own;
        edges.push([b, a]);
        edges.push([c, b]);
        edges.push([a, c]);
        out.extend(own);
    }
    reader.0.is_empty().then_some(out)
}

fn sequence(bytes: &[u8], count: usize) -> Option<Vec<u32>> {
    let (0xd0 | 0xd1, body) = bytes.split_first()? else {
        return None;
    };
    let mut reader = Reader(&body[..body.len().checked_sub(4)?]);
    if reader.0.len() < count {
        return None;
    }
    let mut last = [0; 2];
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let v = reader.number()?;
        let last = &mut last[(v & 1) as usize];
        *last = moved(*last, v >> 1);
        out.push(*last);
    }
    reader.0.is_empty().then_some(out)
}

fn numbers(all: &[u32], stride: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(all.len() * stride);
    if stride == 2 {
        for &v in all {
            out.extend_from_slice(&(v as u16).to_le_bytes());
        }
    } else {
        for &v in all {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

fn each(all: &mut [u8], change: impl Fn([i8; 4]) -> [i8; 4]) {
    for own in all.as_chunks_mut::<4>().0 {
        *own = change(own.map(|v| v as i8)).map(|v| v as u8);
    }
}

fn each_pair(all: &mut [u8], change: impl Fn([u16; 4]) -> [u16; 4]) {
    for own in all.as_chunks_mut::<8>().0 {
        let [a, b, c, d, e, f, g, h] = *own;
        let changed = change([[a, b], [c, d], [e, f], [g, h]].map(u16::from_le_bytes));
        let [[a, b], [c, d], [e, f], [g, h]] = changed.map(u16::to_le_bytes);
        *own = [a, b, c, d, e, f, g, h];
    }
}

/// To the nearest whole number, halves away from zero.
fn whole(v: f32) -> i32 {
    (v + if v >= 0.0 { 0.5 } else { -0.5 }) as i32
}

/// A direction from its place on an octahedron that is folded open. The third number says what one is.
fn octahedral([x, y, one, w]: [i32; 4], most: f32) -> [i32; 4] {
    let (x, y) = (x as f32, y as f32);
    let z = one as f32 - x.abs() - y.abs();
    let back = z.min(0.0);
    let x = x + if x >= 0.0 { back } else { -back };
    let y = y + if y >= 0.0 { back } else { -back };
    let scale = most / (x * x + y * y + z * z).sqrt();
    let [x, y, z] = [x, y, z].map(|v| whole(v * scale));
    [x, y, z, w]
}

/// A turn from three of its numbers. The fourth holds their scale, and which one is missing.
fn quaternion([x, y, z, last]: [i16; 4]) -> [u16; 4] {
    let one = f32::from(last | 3);
    let [x, y, z] = [x, y, z].map(f32::from);
    let w = (one * one * 2.0 - x * x - y * y - z * z).max(0.0).sqrt();
    let scale = 32767.0 / 2.0_f32.sqrt() / one;
    let mut out = [0; 4];
    for (i, v) in [w, x, y, z].into_iter().enumerate() {
        out[(last as usize + i) & 3] = whole(v * scale) as u16;
    }
    out
}

/// A number from a whole one of 24 bits, times two to the power of one of 8 bits.
fn exponential(v: u32) -> f32 {
    let (by, power) = ((v as i32) << 8 >> 8, v as i32 >> 24);
    f32::from_bits(((power + 127) as u32) << 23) * by as f32
}

/// Red, green and blue from brightness and two differences. The highest bit of the cover says how large one is.
fn color([y, co, cg, a]: [i32; 4], most: f32) -> [i32; 4] {
    let one = (1 << (32 - a.leading_zeros())) - 1;
    let cover = a << 1 & one | a & 1;
    let scale = most / one as f32;
    [y + co - cg, y + cg, y - co - cg, cover].map(|v| (v as f32 * scale + 0.5) as i32)
}
