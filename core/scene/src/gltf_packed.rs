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
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: `is_x86_feature_detected!("avx2")` guarantees AVX2 (and SSE2/SSSE3/SSE4.1/BMI1)
        // instructions are supported on this CPU.
        return unsafe { x86_avx2::vertices_avx2(bytes, count, stride) };
    }
    vertices_scalar(bytes, count, stride)
}

fn vertices_scalar(bytes: &[u8], count: usize, stride: usize) -> Option<Vec<u8>> {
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

#[cfg(target_arch = "x86_64")]
mod x86_avx2 {
    use super::{BLOCK, Reader};
    use std::arch::x86_64::*;

    /// Decodes one 16-byte group using SSE2/SSSE3/AVX2 instructions.
    ///
    /// # Safety
    /// Caller must guarantee the CPU supports AVX2 (and SSSE3/SSE4.1).
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn group_avx2(reader: &mut Reader<'_>, bits: u32, out: &mut [u8; 16]) -> Option<()> {
        // SAFETY: `out` is a valid 16-byte array and AVX2/SSSE3 is enabled by target_feature.
        unsafe {
            match bits {
                0 => {
                    _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_setzero_si128());
                }
                1 => {
                    let p = reader.take(2)?;
                    let mut mask = u32::from(u16::from_le_bytes([p[0], p[1]]));
                    _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_setzero_si128());
                    while mask != 0 {
                        let idx = mask.trailing_zeros() as usize;
                        out[idx] = reader.byte()?;
                        mask &= mask - 1;
                    }
                }
                2 => {
                    let p = reader.take(4)?;
                    let w = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                    let v = _mm_cvtsi32_si128(w as i32);
                    let m3 = _mm_set1_epi8(3);
                    let v0 = _mm_and_si128(_mm_srli_epi16(v, 6), m3);
                    let v1 = _mm_and_si128(_mm_srli_epi16(v, 4), m3);
                    let v2 = _mm_and_si128(_mm_srli_epi16(v, 2), m3);
                    let v3 = _mm_and_si128(v, m3);
                    let v01 = _mm_unpacklo_epi8(v0, v1);
                    let v23 = _mm_unpacklo_epi8(v2, v3);
                    let res = _mm_unpacklo_epi16(v01, v23);
                    _mm_storeu_si128(out.as_mut_ptr().cast(), res);
                    let mut esc = _mm_movemask_epi8(_mm_cmpeq_epi8(res, m3)) as u32;
                    while esc != 0 {
                        let idx = esc.trailing_zeros() as usize;
                        out[idx] = reader.byte()?;
                        esc &= esc - 1;
                    }
                }
                4 => {
                    let p = reader.take(8)?;
                    // SAFETY: `p` has length 8, so an unaligned 64-bit load is in-bounds.
                    let v = _mm_loadl_epi64(p.as_ptr().cast());
                    let m15 = _mm_set1_epi8(15);
                    let hi = _mm_and_si128(_mm_srli_epi16(v, 4), m15);
                    let lo = _mm_and_si128(v, m15);
                    let res = _mm_unpacklo_epi8(hi, lo);
                    _mm_storeu_si128(out.as_mut_ptr().cast(), res);
                    let mut esc = _mm_movemask_epi8(_mm_cmpeq_epi8(res, m15)) as u32;
                    while esc != 0 {
                        let idx = esc.trailing_zeros() as usize;
                        out[idx] = reader.byte()?;
                        esc &= esc - 1;
                    }
                }
                8 => {
                    out.copy_from_slice(reader.take(16)?);
                }
                _ => unreachable!(),
            }
        }
        Some(())
    }

    #[target_feature(enable = "avx2")]
    unsafe fn column_avx2(reader: &mut Reader<'_>, sizes: &[u32; 4], out: &mut [u8]) -> Option<()> {
        let groups = out.len().div_ceil(16);
        let kinds = reader.take(groups.div_ceil(4))?;
        let (full, tail) = out.as_chunks_mut::<16>();
        for (i, chunk) in full.iter_mut().enumerate() {
            let bits = sizes[usize::from((kinds[i >> 2] >> ((i & 3) * 2)) & 3)];
            // SAFETY: AVX2 target_feature is active.
            unsafe { group_avx2(reader, bits, chunk)? };
        }
        if !tail.is_empty() {
            let i = full.len();
            let bits = sizes[usize::from((kinds[i >> 2] >> ((i & 3) * 2)) & 3)];
            let mut own = [0_u8; 16];
            // SAFETY: AVX2 target_feature is active.
            unsafe { group_avx2(reader, bits, &mut own)? };
            tail.copy_from_slice(&own[..tail.len()]);
        }
        Some(())
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn unzigzag_prefix_u8(v: __m128i, prev: &mut __m128i) -> __m128i {
        let zero = _mm_setzero_si128();
        let one = _mm_set1_epi8(1);
        let mask7f = _mm_set1_epi8(0x7f);
        let neg = _mm_sub_epi8(zero, _mm_and_si128(v, one));
        let mut d = _mm_xor_si128(_mm_and_si128(_mm_srli_epi16(v, 1), mask7f), neg);
        d = _mm_add_epi8(d, _mm_slli_si128::<1>(d));
        d = _mm_add_epi8(d, _mm_slli_si128::<2>(d));
        d = _mm_add_epi8(d, _mm_slli_si128::<4>(d));
        d = _mm_add_epi8(d, _mm_slli_si128::<8>(d));
        let res = _mm_add_epi8(d, *prev);
        *prev = _mm_shuffle_epi8(res, _mm_set1_epi8(15));
        res
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn unzigzag_prefix_u16(v: __m128i, prev: &mut __m128i) -> __m128i {
        let zero = _mm_setzero_si128();
        let one = _mm_set1_epi16(1);
        let neg = _mm_sub_epi16(zero, _mm_and_si128(v, one));
        let mut d = _mm_xor_si128(_mm_srli_epi16(v, 1), neg);
        d = _mm_add_epi16(d, _mm_slli_si128::<2>(d));
        d = _mm_add_epi16(d, _mm_slli_si128::<4>(d));
        d = _mm_add_epi16(d, _mm_slli_si128::<8>(d));
        let res = _mm_add_epi16(d, *prev);
        *prev = _mm_shuffle_epi8(
            res,
            _mm_setr_epi8(14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15),
        );
        res
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn store_16_quads(
        out: &mut [u8],
        base_vert: usize,
        stride: usize,
        k: usize,
        rows: [__m128i; 4],
    ) {
        // SAFETY: `base_vert + 16 <= out.len() / stride` and `k + 4 <= stride`.
        unsafe {
            if stride == 4 {
                let ptr = out.as_mut_ptr().add(base_vert * 4);
                _mm_storeu_si128(ptr.cast(), rows[0]);
                _mm_storeu_si128(ptr.add(16).cast(), rows[1]);
                _mm_storeu_si128(ptr.add(32).cast(), rows[2]);
                _mm_storeu_si128(ptr.add(48).cast(), rows[3]);
                return;
            }
            let mut tmp = [0_u32; 16];
            _mm_storeu_si128(tmp.as_mut_ptr().cast(), rows[0]);
            _mm_storeu_si128(tmp.as_mut_ptr().add(4).cast(), rows[1]);
            _mm_storeu_si128(tmp.as_mut_ptr().add(8).cast(), rows[2]);
            _mm_storeu_si128(tmp.as_mut_ptr().add(12).cast(), rows[3]);
            let mut ptr = out.as_mut_ptr().add(base_vert * stride + k);
            for &word in &tmp {
                std::ptr::copy_nonoverlapping(word.to_le_bytes().as_ptr(), ptr, 4);
                ptr = ptr.add(stride);
            }
        }
    }

    /// AVX2 vertex buffer decoder matching `vertices_scalar` byte-for-byte.
    ///
    /// # Safety
    /// Caller must verify `is_x86_feature_detected!("avx2")`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn vertices_avx2(bytes: &[u8], count: usize, stride: usize) -> Option<Vec<u8>> {
        let mut reader = Reader(bytes);
        let version = match reader.byte()? {
            0xa0 => 0,
            0xa1 => 1,
            _ => return None,
        };
        let mut out = vec![0; count * stride];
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
                        None => {
                            // SAFETY: AVX2 target_feature is enabled on this function.
                            unsafe { column_avx2(&mut reader, &[0, 2, 4, 8], column)? };
                        }
                        Some(0) => {
                            // SAFETY: AVX2 target_feature is enabled on this function.
                            unsafe { column_avx2(&mut reader, &[0, 1, 2, 4], column)? };
                        }
                        Some(1) => {
                            // SAFETY: AVX2 target_feature is enabled on this function.
                            unsafe { column_avx2(&mut reader, &[1, 2, 4, 8], column)? };
                        }
                        Some(2) => column.fill(0),
                        _ => column.copy_from_slice(reader.take(count)?),
                    }
                }
                let kind = kinds.get(k / 4).copied().unwrap_or(0);
                let last_ref: &mut [u8; 4] = last[k..].first_chunk_mut()?;
                let full = count & !15;
                match kind & 3 {
                    0 => {
                        // SAFETY: `full <= count <= BLOCK.0` and `out.len() == count * stride`.
                        unsafe {
                            let mut p0 = _mm_set1_epi8(last_ref[0] as i8);
                            let mut p1 = _mm_set1_epi8(last_ref[1] as i8);
                            let mut p2 = _mm_set1_epi8(last_ref[2] as i8);
                            let mut p3 = _mm_set1_epi8(last_ref[3] as i8);
                            let mut i = 0;
                            while i < full {
                                let c0 = _mm_loadu_si128(columns[0].as_ptr().add(i).cast());
                                let c1 = _mm_loadu_si128(columns[1].as_ptr().add(i).cast());
                                let c2 = _mm_loadu_si128(columns[2].as_ptr().add(i).cast());
                                let c3 = _mm_loadu_si128(columns[3].as_ptr().add(i).cast());
                                let s0 = unzigzag_prefix_u8(c0, &mut p0);
                                let s1 = unzigzag_prefix_u8(c1, &mut p1);
                                let s2 = unzigzag_prefix_u8(c2, &mut p2);
                                let s3 = unzigzag_prefix_u8(c3, &mut p3);
                                let t0 = _mm_unpacklo_epi8(s0, s1);
                                let t1 = _mm_unpackhi_epi8(s0, s1);
                                let t2 = _mm_unpacklo_epi8(s2, s3);
                                let t3 = _mm_unpackhi_epi8(s2, s3);
                                let r0 = _mm_unpacklo_epi16(t0, t2);
                                let r1 = _mm_unpackhi_epi16(t0, t2);
                                let r2 = _mm_unpacklo_epi16(t1, t3);
                                let r3 = _mm_unpackhi_epi16(t1, t3);
                                store_16_quads(out, i, stride, k, [r0, r1, r2, r3]);
                                i += 16;
                            }
                            if full > 0 {
                                *last_ref = [
                                    _mm_extract_epi8::<0>(p0) as u8,
                                    _mm_extract_epi8::<0>(p1) as u8,
                                    _mm_extract_epi8::<0>(p2) as u8,
                                    _mm_extract_epi8::<0>(p3) as u8,
                                ];
                            }
                        }
                        for i in full..count {
                            for (j, col) in columns.iter().enumerate() {
                                let v = col[i];
                                last_ref[j] = last_ref[j].wrapping_add((v >> 1) ^ (v & 1).wrapping_neg());
                            }
                            let base = i * stride + k;
                            out[base..base + 4].copy_from_slice(last_ref);
                        }
                    }
                    1 => {
                        // SAFETY: `full <= count <= BLOCK.0` and `out.len() == count * stride`.
                        unsafe {
                            let mut p0 = _mm_set1_epi16(i16::from_le_bytes([last_ref[0], last_ref[1]]));
                            let mut p1 = _mm_set1_epi16(i16::from_le_bytes([last_ref[2], last_ref[3]]));
                            let mut i = 0;
                            while i < full {
                                let c0 = _mm_loadu_si128(columns[0].as_ptr().add(i).cast());
                                let c1 = _mm_loadu_si128(columns[1].as_ptr().add(i).cast());
                                let c2 = _mm_loadu_si128(columns[2].as_ptr().add(i).cast());
                                let c3 = _mm_loadu_si128(columns[3].as_ptr().add(i).cast());
                                let a_lo = unzigzag_prefix_u16(_mm_unpacklo_epi8(c0, c1), &mut p0);
                                let a_hi = unzigzag_prefix_u16(_mm_unpackhi_epi8(c0, c1), &mut p0);
                                let b_lo = unzigzag_prefix_u16(_mm_unpacklo_epi8(c2, c3), &mut p1);
                                let b_hi = unzigzag_prefix_u16(_mm_unpackhi_epi8(c2, c3), &mut p1);
                                let r0 = _mm_unpacklo_epi16(a_lo, b_lo);
                                let r1 = _mm_unpackhi_epi16(a_lo, b_lo);
                                let r2 = _mm_unpacklo_epi16(a_hi, b_hi);
                                let r3 = _mm_unpackhi_epi16(a_hi, b_hi);
                                store_16_quads(out, i, stride, k, [r0, r1, r2, r3]);
                                i += 16;
                            }
                            if full > 0 {
                                let w0 = (_mm_extract_epi16::<0>(p0) as u16).to_le_bytes();
                                let w1 = (_mm_extract_epi16::<0>(p1) as u16).to_le_bytes();
                                *last_ref = [w0[0], w0[1], w1[0], w1[1]];
                            }
                        }
                        for i in full..count {
                            for j in [0, 2] {
                                let v = u16::from_le_bytes([columns[j][i], columns[j + 1][i]]);
                                let before = u16::from_le_bytes([last_ref[j], last_ref[j + 1]]);
                                let now = before.wrapping_add((v >> 1) ^ (v & 1).wrapping_neg());
                                [last_ref[j], last_ref[j + 1]] = now.to_le_bytes();
                            }
                            let base = i * stride + k;
                            out[base..base + 4].copy_from_slice(last_ref);
                        }
                    }
                    2 => {
                        let rot = i32::from(kind >> 4);
                        // SAFETY: `full <= count <= BLOCK.0` and `out.len() == count * stride`.
                        unsafe {
                            let sr = _mm_cvtsi32_si128(rot);
                            let sl = _mm_cvtsi32_si128(32 - rot);
                            let mut prev = _mm_set1_epi32(i32::from_le_bytes(*last_ref));
                            let mut i = 0;
                            while i < full {
                                let c0 = _mm_loadu_si128(columns[0].as_ptr().add(i).cast());
                                let c1 = _mm_loadu_si128(columns[1].as_ptr().add(i).cast());
                                let c2 = _mm_loadu_si128(columns[2].as_ptr().add(i).cast());
                                let c3 = _mm_loadu_si128(columns[3].as_ptr().add(i).cast());
                                let t0 = _mm_unpacklo_epi8(c0, c1);
                                let t1 = _mm_unpackhi_epi8(c0, c1);
                                let t2 = _mm_unpacklo_epi8(c2, c3);
                                let t3 = _mm_unpackhi_epi8(c2, c3);
                                let mut rs = [
                                    _mm_unpacklo_epi16(t0, t2),
                                    _mm_unpackhi_epi16(t0, t2),
                                    _mm_unpacklo_epi16(t1, t3),
                                    _mm_unpackhi_epi16(t1, t3),
                                ];
                                for r in &mut rs {
                                    let mut v = if rot != 0 {
                                        _mm_or_si128(_mm_srl_epi32(*r, sr), _mm_sll_epi32(*r, sl))
                                    } else {
                                        *r
                                    };
                                    v = _mm_xor_si128(v, _mm_slli_si128::<4>(v));
                                    v = _mm_xor_si128(v, _mm_slli_si128::<8>(v));
                                    v = _mm_xor_si128(v, prev);
                                    prev = _mm_shuffle_epi32::<0xff>(v);
                                    *r = v;
                                }
                                store_16_quads(out, i, stride, k, rs);
                                i += 16;
                            }
                            if full > 0 {
                                *last_ref = _mm_cvtsi128_si32(prev).to_le_bytes();
                            }
                        }
                        let rot_u = u32::from(kind >> 4);
                        for i in full..count {
                            let v = u32::from_le_bytes([
                                columns[0][i],
                                columns[1][i],
                                columns[2][i],
                                columns[3][i],
                            ]);
                            let turned = v.rotate_right(rot_u);
                            *last_ref = (turned ^ u32::from_le_bytes(*last_ref)).to_le_bytes();
                            let base = i * stride + k;
                            out[base..base + 4].copy_from_slice(last_ref);
                        }
                    }
                    _ => return None,
                }
            }
        }
        reader.0.is_empty().then_some(out)
    }
}
