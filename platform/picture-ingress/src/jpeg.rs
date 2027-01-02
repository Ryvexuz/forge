//! JPEG decoder: baseline (SOF0/SOF1) and progressive (SOF2).

use crate::error::{Error, malformed, unsupported};
use crate::exif::orientation_from_exif;
use crate::limits::Limits;
use crate::picture::{Color, Depth, Picture};

const ZZ: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

struct Huff {
    maxcode: [i32; 18],
    mincode: [i32; 18],
    valptr: [i32; 18],
    vals: Vec<u8>,
}

impl Huff {
    fn from_bits(bits: &[u8; 16], vals: Vec<u8>) -> Result<Self, Error> {
        let mut huffsize = Vec::new();
        for (i, &n) in bits.iter().enumerate() {
            for _ in 0..n {
                huffsize.push((i + 1) as u8);
            }
        }
        if huffsize.len() != vals.len() {
            return Err(malformed("JPEG Huffman table length mismatch"));
        }
        let mut huffcode = vec![0_u32; huffsize.len()];
        let mut code = 0_u32;
        let mut si = huffsize.first().copied().unwrap_or(0);
        let mut k = 0;
        while k < huffsize.len() {
            while k < huffsize.len() && huffsize[k] == si {
                huffcode[k] = code;
                code += 1;
                k += 1;
            }
            code <<= 1;
            si += 1;
        }
        let mut maxcode = [-1_i32; 18];
        let mut mincode = [0_i32; 18];
        let mut valptr = [0_i32; 18];
        let mut p = 0;
        for l in 1..=16 {
            if bits[l - 1] != 0 {
                valptr[l] = p as i32;
                mincode[l] = huffcode[p] as i32;
                p += bits[l - 1] as usize;
                maxcode[l] = huffcode[p - 1] as i32;
            }
        }
        Ok(Self {
            maxcode,
            mincode,
            valptr,
            vals,
        })
    }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    n: u32,
    hit_marker: bool,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            buf: 0,
            n: 0,
            hit_marker: false,
        }
    }

    fn fill(&mut self) -> Result<(), Error> {
        while self.n <= 24 {
            if self.hit_marker {
                self.buf <<= 8;
                self.n += 8;
                continue;
            }
            if self.pos >= self.data.len() {
                self.hit_marker = true;
                self.buf <<= 8;
                self.n += 8;
                continue;
            }
            let b = self.data[self.pos];
            self.pos += 1;
            if b == 0xff {
                if self.pos >= self.data.len() {
                    return Err(malformed("JPEG truncated after 0xFF"));
                }
                let m = self.data[self.pos];
                if m == 0x00 {
                    self.pos += 1;
                    self.buf = (self.buf << 8) | 0xff;
                    self.n += 8;
                } else if m != 0xff {
                    self.pos -= 1;
                    self.hit_marker = true;
                    self.buf <<= 8;
                    self.n += 8;
                }
                // Otherwise the 0xFF just read is a fill byte. The next one may
                // begin a marker, so it is left for the next pass.
            } else {
                self.buf = (self.buf << 8) | u32::from(b);
                self.n += 8;
            }
        }
        Ok(())
    }

    fn take(&mut self, k: u32) -> Result<u32, Error> {
        if k == 0 {
            return Ok(0);
        }
        self.fill()?;
        self.n -= k;
        Ok((self.buf >> self.n) & ((1 << k) - 1))
    }

    fn decode_huff(&mut self, table: &Huff) -> Result<u8, Error> {
        let mut code = 0_i32;
        for l in 1..=16 {
            code = (code << 1) | self.take(1)? as i32;
            if table.maxcode[l] >= 0 && code <= table.maxcode[l] {
                let idx = table.valptr[l] + (code - table.mincode[l]);
                return table
                    .vals
                    .get(idx as usize)
                    .copied()
                    .ok_or_else(|| malformed("JPEG Huffman index"));
            }
        }
        Err(malformed("JPEG invalid Huffman code"))
    }

    fn receive_extend(&mut self, s: u8) -> Result<i32, Error> {
        if s == 0 {
            return Ok(0);
        }
        let v = self.take(u32::from(s))? as i32;
        let vt = 1 << (s - 1);
        if v < vt { Ok(v - (1 << s) + 1) } else { Ok(v) }
    }
}

#[derive(Clone)]
struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    td: usize,
    ta: usize,
    dc_pred: i32,
    blocks_x: usize,
    blocks_y: usize,
    coeffs: Vec<i16>,
}

/// Colour space named by an Adobe APP14 marker.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Adobe {
    Absent,
    Cmyk,
    /// Transform 1. Before the frame header a four-component file still reads
    /// as CMYK, because the frame header then replaces YCbCr with CMYK.
    YCbCr {
        after_sof: bool,
    },
    Ycck,
}

fn parse_adobe(payload: &[u8], after_sof: bool) -> Result<Option<Adobe>, Error> {
    if payload.len() < 12 {
        return Err(malformed("JPEG APP14 segment too short"));
    }
    if !payload.starts_with(b"Adobe") {
        return Ok(None);
    }
    match payload[11] {
        0 => Ok(Some(Adobe::Cmyk)),
        1 => Ok(Some(Adobe::YCbCr { after_sof })),
        2 => Ok(Some(Adobe::Ycck)),
        other => Err(malformed(format!("JPEG unknown Adobe transform {other}"))),
    }
}

/// Decode JPEG to 8-bit grey or RGB. Returns EXIF orientation when present.
pub fn decode(bytes: &[u8], limits: &Limits) -> Result<(Picture, Option<u16>), Error> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return Err(malformed("missing JPEG SOI"));
    }
    let mut pos = 2;
    let mut qt = [[0_u16; 64]; 4];
    let mut dc: [Option<Huff>; 4] = [None, None, None, None];
    let mut ac: [Option<Huff>; 4] = [None, None, None, None];
    let mut width = 0_u32;
    let mut height = 0_u32;
    let mut comps: Vec<Comp> = Vec::new();
    let mut progressive = false;
    let mut restart = 0_u16;
    let mut orientation = None;
    let mut adobe = Adobe::Absent;
    let mut seen_sof = false;

    loop {
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] != 0xff {
            return Err(malformed("JPEG expected marker"));
        }
        while pos < bytes.len() && bytes[pos] == 0xff {
            pos += 1;
        }
        if pos >= bytes.len() {
            return Err(malformed("JPEG truncated marker"));
        }
        let marker = bytes[pos];
        pos += 1;
        match marker {
            0xd8 => {}
            0xd9 => break,
            0x00 => return Err(malformed("JPEG stuffed zero outside scan")),
            0xda => {
                if !seen_sof {
                    return Err(malformed("JPEG SOS before SOF"));
                }
                if pos + 2 > bytes.len() {
                    return Err(malformed("JPEG SOS truncated"));
                }
                let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                if len < 6 || pos + len > bytes.len() {
                    return Err(malformed("JPEG SOS length"));
                }
                let ns = bytes[pos + 2] as usize;
                if ns == 0 || ns > comps.len() || len != 6 + 2 * ns {
                    return Err(malformed("JPEG SOS component count"));
                }
                let mut scan_ids = Vec::new();
                for i in 0..ns {
                    let id = bytes[pos + 3 + i * 2];
                    let tdta = bytes[pos + 4 + i * 2];
                    let Some(c) = comps.iter_mut().find(|c| c.id == id) else {
                        return Err(malformed("JPEG SOS unknown component"));
                    };
                    c.td = (tdta >> 4) as usize;
                    c.ta = (tdta & 0x0f) as usize;
                    scan_ids.push(id);
                }
                let ss = bytes[pos + 3 + ns * 2];
                let se = bytes[pos + 4 + ns * 2];
                let ahal = bytes[pos + 5 + ns * 2];
                // Baseline scans ignore these, so only their range is checked,
                // as the old decoder did.
                if ss > 63 || se > 63 || (ahal >> 4) > 13 || (ahal & 0x0f) > 13 {
                    return Err(malformed("JPEG scan parameters"));
                }
                if progressive {
                    if ss > se {
                        return Err(malformed("JPEG progressive scan parameters"));
                    }
                    if ss == 0 && se != 0 {
                        return Err(malformed("JPEG DC scan must have Se = 0"));
                    }
                }
                pos += len;
                pos = decode_scan(
                    bytes,
                    pos,
                    &mut comps,
                    &ScanContext {
                        scan_ids: &scan_ids,
                        dc: &dc,
                        ac: &ac,
                        mode: ScanMode {
                            progressive,
                            ss,
                            se,
                            ah: ahal >> 4,
                            al: ahal & 0x0f,
                        },
                        restart,
                        width,
                        height,
                    },
                )?;
            }
            0xc0..=0xc2 => {
                progressive = marker == 0xc2;
                let (w, h, c, next) = parse_sof(bytes, pos, limits)?;
                width = w;
                height = h;
                comps = c;
                pos = next;
                seen_sof = true;
            }
            0xc4 => pos = parse_dht(bytes, pos, &mut dc, &mut ac)?,
            0xdb => pos = parse_dqt(bytes, pos, &mut qt)?,
            0xdd => {
                if pos + 4 > bytes.len() {
                    return Err(malformed("JPEG DRI truncated"));
                }
                let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                if len != 4 {
                    return Err(malformed("JPEG DRI length"));
                }
                restart = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]);
                pos += 4;
            }
            0xd0..=0xd7 => {}
            0xe0..=0xef | 0xfe => {
                if pos + 2 > bytes.len() {
                    return Err(malformed("JPEG segment truncated"));
                }
                let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                if len < 2 || pos + len > bytes.len() {
                    return Err(malformed("JPEG segment length"));
                }
                let payload = &bytes[pos + 2..pos + len];
                if marker == 0xe1 {
                    // Bad EXIF must not reject a picture the old decoder accepted.
                    if let Ok(Some(o)) = orientation_from_exif(payload) {
                        orientation = Some(o);
                    }
                }
                if marker == 0xee {
                    adobe = parse_adobe(payload, seen_sof)?.unwrap_or(adobe);
                }
                pos += len;
            }
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                return Err(unsupported(format!("JPEG SOF marker {marker:#x}")));
            }
            _ => {
                if pos + 2 <= bytes.len() {
                    let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                    if len >= 2 && pos + len <= bytes.len() {
                        pos += len;
                        continue;
                    }
                }
                return Err(malformed(format!("JPEG unexpected marker {marker:#x}")));
            }
        }
    }

    if !seen_sof || comps.is_empty() {
        return Err(malformed("JPEG missing frame"));
    }
    for c in &comps {
        if qt[c.tq].iter().all(|&q| q == 0) {
            return Err(malformed("JPEG missing quantization table"));
        }
    }
    Ok((render(&comps, &qt, width, height, adobe)?, orientation))
}

fn parse_sof(
    bytes: &[u8],
    pos: usize,
    limits: &Limits,
) -> Result<(u32, u32, Vec<Comp>, usize), Error> {
    if pos + 8 > bytes.len() {
        return Err(malformed("JPEG SOF truncated"));
    }
    let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
    if len < 8 || pos + len > bytes.len() {
        return Err(malformed("JPEG SOF length"));
    }
    if bytes[pos + 2] != 8 {
        return Err(unsupported("JPEG sample precision other than 8"));
    }
    let height = u32::from(u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]));
    let width = u32::from(u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]));
    let nf = bytes[pos + 7] as usize;
    if nf == 0 || nf > 4 || len != 8 + 3 * nf {
        return Err(malformed("JPEG SOF component count"));
    }
    if width == 0 || height == 0 {
        return Err(malformed("JPEG zero dimension"));
    }
    // Check limits before allocating coefficient buffers.
    let channels = if nf == 1 { 1 } else { 3 };
    limits.check(width, height, channels)?;
    let mut comps = Vec::new();
    let mut h_max = 1;
    let mut v_max = 1;
    for i in 0..nf {
        let id = bytes[pos + 8 + i * 3];
        let hv = bytes[pos + 9 + i * 3];
        let tq = bytes[pos + 10 + i * 3] as usize;
        let h = (hv >> 4) as usize;
        let v = (hv & 0x0f) as usize;
        // Factors of 3 are refused, as zune-jpeg refuses them.
        if !h.is_power_of_two() || !v.is_power_of_two() || h > 4 || v > 4 || tq > 3 {
            return Err(malformed("JPEG invalid sampling or quant table"));
        }
        h_max = h_max.max(h);
        v_max = v_max.max(v);
        comps.push(Comp {
            id,
            h,
            v,
            tq,
            td: 0,
            ta: 0,
            dc_pred: 0,
            blocks_x: 0,
            blocks_y: 0,
            coeffs: Vec::new(),
        });
    }
    let mcus_x = (width as usize).div_ceil(8 * h_max);
    let mcus_y = (height as usize).div_ceil(8 * v_max);
    for c in &mut comps {
        c.blocks_x = mcus_x * c.h;
        c.blocks_y = mcus_y * c.v;
        let n = c
            .blocks_x
            .checked_mul(c.blocks_y)
            .and_then(|b| b.checked_mul(64))
            .ok_or_else(|| malformed("JPEG coefficient buffer overflow"))?;
        c.coeffs = vec![0; n];
    }
    Ok((width, height, comps, pos + len))
}

fn parse_dqt(bytes: &[u8], mut pos: usize, qt: &mut [[u16; 64]; 4]) -> Result<usize, Error> {
    if pos + 2 > bytes.len() {
        return Err(malformed("JPEG DQT truncated"));
    }
    let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
    if len < 2 || pos + len > bytes.len() {
        return Err(malformed("JPEG DQT length"));
    }
    let end = pos + len;
    pos += 2;
    while pos < end {
        let pq_tq = bytes[pos];
        pos += 1;
        let pq = pq_tq >> 4;
        let tq = (pq_tq & 0x0f) as usize;
        if tq > 3 {
            return Err(malformed("JPEG DQT table id"));
        }
        if pq == 0 {
            if pos + 64 > end {
                return Err(malformed("JPEG DQT truncated"));
            }
            for i in 0..64 {
                qt[tq][ZZ[i]] = u16::from(bytes[pos + i]);
            }
            pos += 64;
        } else if pq == 1 {
            if pos + 128 > end {
                return Err(malformed("JPEG DQT truncated"));
            }
            for i in 0..64 {
                qt[tq][ZZ[i]] = u16::from_be_bytes([bytes[pos + i * 2], bytes[pos + i * 2 + 1]]);
            }
            pos += 128;
        } else {
            return Err(malformed("JPEG DQT precision"));
        }
    }
    Ok(end)
}

fn parse_dht(
    bytes: &[u8],
    mut pos: usize,
    dc: &mut [Option<Huff>; 4],
    ac: &mut [Option<Huff>; 4],
) -> Result<usize, Error> {
    if pos + 2 > bytes.len() {
        return Err(malformed("JPEG DHT truncated"));
    }
    let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
    if len < 2 || pos + len > bytes.len() {
        return Err(malformed("JPEG DHT length"));
    }
    let end = pos + len;
    pos += 2;
    while pos < end {
        if pos + 17 > end {
            return Err(malformed("JPEG DHT table truncated"));
        }
        let tc_th = bytes[pos];
        pos += 1;
        let tc = tc_th >> 4;
        let th = (tc_th & 0x0f) as usize;
        if th > 3 || tc > 1 {
            return Err(malformed("JPEG DHT table id"));
        }
        let mut bits = [0_u8; 16];
        bits.copy_from_slice(&bytes[pos..pos + 16]);
        pos += 16;
        let n: usize = bits.iter().map(|&b| b as usize).sum();
        if pos + n > end {
            return Err(malformed("JPEG DHT values truncated"));
        }
        let vals = bytes[pos..pos + n].to_vec();
        pos += n;
        let table = Huff::from_bits(&bits, vals)?;
        if tc == 0 {
            dc[th] = Some(table);
        } else {
            ac[th] = Some(table);
        }
    }
    Ok(end)
}

#[derive(Clone, Copy)]
struct ScanMode {
    progressive: bool,
    ss: u8,
    se: u8,
    ah: u8,
    al: u8,
}

struct ScanContext<'a> {
    scan_ids: &'a [u8],
    dc: &'a [Option<Huff>; 4],
    ac: &'a [Option<Huff>; 4],
    mode: ScanMode,
    restart: u16,
    width: u32,
    height: u32,
}

fn decode_scan(
    bytes: &[u8],
    pos: usize,
    comps: &mut [Comp],
    scan: &ScanContext<'_>,
) -> Result<usize, Error> {
    let &ScanContext {
        scan_ids,
        restart,
        width,
        height,
        ..
    } = scan;
    let interleaved = scan_ids.len() > 1;
    let mut h_max = 1;
    let mut v_max = 1;
    for c in comps.iter() {
        h_max = h_max.max(c.h);
        v_max = v_max.max(c.v);
    }
    let (mcus_x, mcus_y) = if interleaved {
        (
            (width as usize).div_ceil(8 * h_max),
            (height as usize).div_ceil(8 * v_max),
        )
    } else {
        let c = comps
            .iter()
            .find(|c| c.id == scan_ids[0])
            .ok_or_else(|| malformed("JPEG scan component"))?;
        (
            ((width as usize) * c.h).div_ceil(h_max * 8),
            ((height as usize) * c.v).div_ceil(v_max * 8),
        )
    };

    let mut bits = Bits::new(bytes, pos);
    let mut mcu_count = 0_u32;
    let mut eobrun = 0_u32;
    for c in comps.iter_mut() {
        c.dc_pred = 0;
    }

    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            if restart > 0 && mcu_count > 0 && mcu_count.is_multiple_of(u32::from(restart)) {
                bits.hit_marker = false;
                bits.n = 0;
                bits.buf = 0;
                while bits.pos + 1 < bits.data.len() {
                    if bits.data[bits.pos] == 0xff
                        && (0xd0..=0xd7).contains(&bits.data[bits.pos + 1])
                    {
                        bits.pos += 2;
                        break;
                    }
                    bits.pos += 1;
                }
                for c in comps.iter_mut() {
                    c.dc_pred = 0;
                }
                eobrun = 0;
            }
            if interleaved {
                for &id in scan_ids {
                    let ci = comps.iter().position(|c| c.id == id).unwrap();
                    let (hs, vs) = (comps[ci].h, comps[ci].v);
                    for vy in 0..vs {
                        for hx in 0..hs {
                            decode_block(
                                &mut bits,
                                &mut comps[ci],
                                mx * hs + hx,
                                my * vs + vy,
                                scan,
                                &mut eobrun,
                            )?;
                        }
                    }
                }
            } else {
                let ci = comps.iter().position(|c| c.id == scan_ids[0]).unwrap();
                decode_block(&mut bits, &mut comps[ci], mx, my, scan, &mut eobrun)?;
            }
            mcu_count += 1;
        }
    }

    // The reader never moves past a marker, so the next one is at or after
    // `bits.pos`. Buffered bits may be zero padding and are not counted back.
    let mut p = bits.pos;
    while p + 1 < bytes.len() {
        if bytes[p] == 0xff && bytes[p + 1] != 0x00 && bytes[p + 1] != 0xff {
            return Ok(p);
        }
        p += 1;
    }
    Ok(bytes.len())
}

fn decode_block(
    bits: &mut Bits<'_>,
    comp: &mut Comp,
    bx: usize,
    by: usize,
    scan: &ScanContext<'_>,
    eobrun: &mut u32,
) -> Result<(), Error> {
    let dc_tables = scan.dc;
    let ac_tables = scan.ac;
    let ScanMode {
        progressive,
        ss,
        se,
        ah,
        al,
    } = scan.mode;
    if bx >= comp.blocks_x || by >= comp.blocks_y {
        return Err(malformed("JPEG block out of range"));
    }
    let base = (by * comp.blocks_x + bx) * 64;

    if !progressive {
        let dc = dc_tables
            .get(comp.td)
            .and_then(|t| t.as_ref())
            .ok_or_else(|| malformed("JPEG missing DC table"))?;
        let ac = ac_tables
            .get(comp.ta)
            .and_then(|t| t.as_ref())
            .ok_or_else(|| malformed("JPEG missing AC table"))?;
        let t = bits.decode_huff(dc)?;
        if t > 15 {
            return Err(malformed("JPEG DC size"));
        }
        comp.dc_pred = comp.dc_pred.wrapping_add(bits.receive_extend(t)?);
        comp.coeffs[base] = comp.dc_pred as i16;
        let mut k = 1;
        while k < 64 {
            let rs = bits.decode_huff(ac)?;
            let r = rs >> 4;
            let s = rs & 0x0f;
            if s == 0 {
                if r == 15 {
                    k += 16;
                    continue;
                }
                break;
            }
            k += r as usize;
            if k > 63 {
                return Err(malformed("JPEG AC index"));
            }
            if s > 15 {
                return Err(malformed("JPEG AC size"));
            }
            comp.coeffs[base + ZZ[k]] = bits.receive_extend(s)? as i16;
            k += 1;
        }
        return Ok(());
    }

    if ss == 0 {
        let dc = dc_tables
            .get(comp.td)
            .and_then(|t| t.as_ref())
            .ok_or_else(|| malformed("JPEG missing DC table"))?;
        if ah == 0 {
            let t = bits.decode_huff(dc)?;
            if t > 15 {
                return Err(malformed("JPEG DC size"));
            }
            comp.dc_pred = comp.dc_pred.wrapping_add(bits.receive_extend(t)?);
            comp.coeffs[base] = (comp.dc_pred as i16).wrapping_mul(1_i16 << al);
        } else if bits.take(1)? == 1 {
            comp.coeffs[base] |= 1i16.checked_shl(u32::from(al)).unwrap_or(0);
        }
        return Ok(());
    }

    let ac = ac_tables
        .get(comp.ta)
        .and_then(|t| t.as_ref())
        .ok_or_else(|| malformed("JPEG missing AC table"))?;

    if ah == 0 {
        if *eobrun > 0 {
            *eobrun -= 1;
            return Ok(());
        }
        let mut k = usize::from(ss);
        while k <= usize::from(se) {
            let rs = bits.decode_huff(ac)?;
            let r = rs >> 4;
            let s = rs & 0x0f;
            if s == 0 {
                if r < 15 {
                    *eobrun = (1 << r) + bits.take(u32::from(r))?;
                    *eobrun = eobrun.saturating_sub(1);
                    break;
                }
                k += 16;
                continue;
            }
            k += r as usize;
            if k > usize::from(se) || k > 63 {
                return Err(malformed("JPEG progressive AC index"));
            }
            let value = bits.receive_extend(s)?;
            let shifted = value.checked_shl(u32::from(al)).unwrap_or(0);
            comp.coeffs[base + ZZ[k]] =
                shifted.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            k += 1;
        }
        return Ok(());
    }

    refine_ac(bits, comp, base, ac, scan.mode, eobrun)
}

fn refine_ac(
    bits: &mut Bits<'_>,
    comp: &mut Comp,
    base: usize,
    ac: &Huff,
    mode: ScanMode,
    eobrun: &mut u32,
) -> Result<(), Error> {
    let ScanMode { ss, se, al, .. } = mode;
    if ss > se || se > 63 || al > 13 {
        return Err(malformed("JPEG progressive scan parameters"));
    }
    let p1 = 1_i16 << al;
    let m1 = -p1;
    let mut k = usize::from(ss);
    let se = usize::from(se);

    let corr = |bits: &mut Bits<'_>, coef: &mut i16| -> Result<(), Error> {
        if *coef != 0 && bits.take(1)? == 1 {
            if *coef > 0 {
                *coef = coef.saturating_add(p1);
            } else {
                *coef = coef.saturating_add(m1);
            }
        }
        Ok(())
    };

    if *eobrun > 0 {
        while k <= se {
            if k > 63 {
                return Err(malformed("JPEG progressive AC index"));
            }
            corr(bits, &mut comp.coeffs[base + ZZ[k]])?;
            k += 1;
        }
        *eobrun -= 1;
        return Ok(());
    }

    while k <= se {
        let rs = bits.decode_huff(ac)?;
        let mut r = rs >> 4;
        let s = rs & 0x0f;
        if s == 0 {
            if r < 15 {
                *eobrun = (1 << r) + bits.take(u32::from(r))?;
                while k <= se {
                    if k > 63 {
                        return Err(malformed("JPEG progressive AC index"));
                    }
                    corr(bits, &mut comp.coeffs[base + ZZ[k]])?;
                    k += 1;
                }
                *eobrun = eobrun.saturating_sub(1);
                return Ok(());
            }
            let mut zeros = 16;
            while k <= se && zeros > 0 {
                if k > 63 {
                    return Err(malformed("JPEG progressive AC index"));
                }
                let coef = &mut comp.coeffs[base + ZZ[k]];
                if *coef != 0 {
                    corr(bits, coef)?;
                } else {
                    zeros -= 1;
                }
                k += 1;
            }
            continue;
        }
        if s != 1 {
            return Err(malformed("JPEG refine AC size"));
        }
        let newv = if bits.take(1)? == 1 { p1 } else { m1 };
        while k <= se {
            if k > 63 {
                return Err(malformed("JPEG progressive AC index"));
            }
            let coef = &mut comp.coeffs[base + ZZ[k]];
            if *coef != 0 {
                corr(bits, coef)?;
                k += 1;
            } else if r == 0 {
                *coef = newv;
                k += 1;
                break;
            } else {
                r -= 1;
                k += 1;
            }
        }
    }
    Ok(())
}

fn render(
    comps: &[Comp],
    qt: &[[u16; 64]; 4],
    width: u32,
    height: u32,
    adobe: Adobe,
) -> Result<Picture, Error> {
    let w = width as usize;
    let h = height as usize;
    let mut h_max = 1;
    let mut v_max = 1;
    for c in comps {
        h_max = h_max.max(c.h);
        v_max = v_max.max(c.v);
    }

    let mut planes = Vec::new();
    for c in comps {
        let pw = c.blocks_x * 8;
        let ph = c.blocks_y * 8;
        let mut plane = vec![0_u8; pw * ph];
        for by in 0..c.blocks_y {
            for bx in 0..c.blocks_x {
                let base = (by * c.blocks_x + bx) * 64;
                let mut block = [0_f32; 64];
                for i in 0..64 {
                    block[i] = f32::from(c.coeffs[base + i]) * f32::from(qt[c.tq][i]);
                }
                idct(&mut block);
                for y in 0..8 {
                    for x in 0..8 {
                        let v = (block[y * 8 + x] + 128.0).round().clamp(0.0, 255.0) as u8;
                        plane[(by * 8 + y) * pw + bx * 8 + x] = v;
                    }
                }
            }
        }
        let up = upsample(&plane, c, Sampling { w, h, h_max, v_max });
        planes.push(up);
    }

    if comps.len() == 1 {
        return Picture::new(width, height, Color::Grey, Depth::U8, planes.remove(0));
    }
    // Adobe transform 1 after the frame header means YCbCr, and K is ignored.
    if comps.len() == 4 && adobe != (Adobe::YCbCr { after_sof: true }) {
        return cmyk_to_rgb(&planes, width, height, adobe == Adobe::Ycck);
    }
    if comps.len() < 3 {
        return Err(unsupported("JPEG with two components"));
    }

    let y = &planes[0];
    let cb = &planes[1];
    let cr = &planes[2];
    let mut rgb = vec![0_u8; w * h * 3];
    let rgb_direct = comps.len() == 3 && (adobe == Adobe::Cmyk || comps[0].id == b'R');
    for i in 0..w * h {
        let (r, g, b) = if rgb_direct {
            (y[i], cb[i], cr[i])
        } else {
            ycbcr(y[i], cb[i], cr[i])
        };
        rgb[i * 3] = r;
        rgb[i * 3 + 1] = g;
        rgb[i * 3 + 2] = b;
    }
    Picture::new(width, height, Color::Rgb, Depth::U8, rgb)
}

fn blinn_8x8(a: u8, b: u8) -> u8 {
    let t = i32::from(a) * i32::from(b) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

fn cmyk_to_rgb(planes: &[Vec<u8>], width: u32, height: u32, ycck: bool) -> Result<Picture, Error> {
    let n = (width as usize) * (height as usize);
    let mut rgb = vec![0_u8; n * 3];
    for i in 0..n {
        let (c, m, y, k) = if ycck {
            let (r, g, b) = ycbcr(planes[0][i], planes[1][i], planes[2][i]);
            (255 - r, 255 - g, 255 - b, planes[3][i])
        } else {
            (planes[0][i], planes[1][i], planes[2][i], planes[3][i])
        };
        rgb[i * 3] = blinn_8x8(c, k);
        rgb[i * 3 + 1] = blinn_8x8(m, k);
        rgb[i * 3 + 2] = blinn_8x8(y, k);
    }
    Picture::new(width, height, Color::Rgb, Depth::U8, rgb)
}

fn ycbcr(y: u8, cb: u8, cr: u8) -> (u8, u8, u8) {
    let y = f32::from(y);
    let cb = f32::from(cb) - 128.0;
    let cr = f32::from(cr) - 128.0;
    let r = (y + 1.402 * cr).round().clamp(0.0, 255.0) as u8;
    let g = (y - 0.344_136 * cb - 0.714_136 * cr)
        .round()
        .clamp(0.0, 255.0) as u8;
    let b = (y + 1.772 * cb).round().clamp(0.0, 255.0) as u8;
    (r, g, b)
}

#[derive(Clone, Copy)]
struct Sampling {
    w: usize,
    h: usize,
    h_max: usize,
    v_max: usize,
}

/// Expands one component plane to the picture size. `pw` and `ph` are the
/// padded plane dimensions: as in zune-jpeg, the filters run over the whole
/// padded plane and the result is cropped afterwards.
fn upsample(plane: &[u8], c: &Comp, sampling: Sampling) -> Vec<u8> {
    let pw = c.blocks_x * 8;
    let ph = c.blocks_y * 8;
    let hs = c.h;
    let vs = c.v;
    let Sampling { w, h, h_max, v_max } = sampling;
    let hx = h_max / hs;
    let vx = v_max / vs;
    let mut out = vec![0_u8; w * h];
    if hx > 2 || vx > 2 {
        for y in 0..h {
            let sy = (y / vx).min(ph - 1);
            for x in 0..w {
                out[y * w + x] = plane[sy * pw + (x / hx).min(pw - 1)];
            }
        }
        return out;
    }
    // Triangle filter: vertical first, then horizontal.
    let mut mid = vec![0_u8; pw];
    let mut wide = vec![0_u8; pw * hx];
    for y in 0..h {
        let row = (y / vx).min(ph - 1);
        let far_row = if vx == 1 {
            row
        } else if y % 2 == 0 {
            row.saturating_sub(1)
        } else {
            (row + 1).min(ph - 1)
        };
        for x in 0..pw {
            mid[x] = blend(plane[row * pw + x], plane[far_row * pw + x]);
        }
        if hx == 1 {
            wide.copy_from_slice(&mid);
        } else {
            upsample_h_row(&mid, &mut wide);
        }
        out[y * w..(y + 1) * w].copy_from_slice(&wide[..w]);
    }
    out
}

fn blend(near: u8, far: u8) -> u8 {
    ((3 * u16::from(near) + u16::from(far) + 2) >> 2) as u8
}

/// Doubles a row of at least two samples. The second-to-last output weights the
/// second-to-last input, as zune-jpeg does.
fn upsample_h_row(input: &[u8], output: &mut [u8]) {
    let n = input.len();
    output[0] = input[0];
    output[1] = blend(input[0], input[1]);
    for i in 1..n - 1 {
        output[i * 2] = blend(input[i], input[i - 1]);
        output[i * 2 + 1] = blend(input[i], input[i + 1]);
    }
    output[n * 2 - 2] = blend(input[n - 2], input[n - 1]);
    output[n * 2 - 1] = input[n - 1];
}

fn idct(block: &mut [f32; 64]) {
    let mut tmp = [0_f32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0;
            for u in 0..8 {
                let cu = if u == 0 {
                    std::f32::consts::FRAC_1_SQRT_2
                } else {
                    1.0
                };
                sum += cu
                    * block[y * 8 + u]
                    * ((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI / 16.0).cos();
            }
            tmp[y * 8 + x] = sum * 0.5;
        }
    }
    for x in 0..8 {
        for y in 0..8 {
            let mut sum = 0.0;
            for v in 0..8 {
                let cv = if v == 0 {
                    std::f32::consts::FRAC_1_SQRT_2
                } else {
                    1.0
                };
                sum += cv
                    * tmp[v * 8 + x]
                    * ((2 * y + 1) as f32 * v as f32 * std::f32::consts::PI / 16.0).cos();
            }
            block[y * 8 + x] = sum * 0.5;
        }
    }
}
