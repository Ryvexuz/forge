//! Sizes and lengths of images and sounds, from their headers alone.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use super::{Details, Format};

fn problem(e: std::io::Error) -> String {
    e.to_string()
}

/// Up to `len` bytes from `at`. Shorter only at the end of the file.
fn bytes_at(file: &mut File, at: u64, len: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(len.min(64 * 1024) as usize);
    file.seek(SeekFrom::Start(at)).map_err(problem)?;
    file.take(len).read_to_end(&mut out).map_err(problem)?;
    Ok(out)
}

/// Reads up to `buf.len()` bytes from the current position (offset 0 on freshly opened files)
/// without allocating on the heap.
fn read_head_stack(file: &mut File, buf: &mut [u8]) -> Result<usize, String> {
    let n = file.read(buf).map_err(problem)?;
    Ok(n)
}

fn array<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn be16(data: &[u8], at: usize) -> Option<u32> {
    array(data, at).map(|b| u32::from(u16::from_be_bytes(b)))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    array(data, at).map(u32::from_be_bytes)
}

fn le16(data: &[u8], at: usize) -> Option<u32> {
    array(data, at).map(|b| u32::from(u16::from_le_bytes(b)))
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    array(data, at).map(u32::from_le_bytes)
}

fn le24(data: &[u8], at: usize) -> Option<u32> {
    array(data, at).map(|[a, b, c]| u32::from_le_bytes([a, b, c, 0]))
}

/// PNG, JPEG, WebP, BMP, TGA, HDR, EXR, KTX2 and DDS.
pub struct Image;

struct Size {
    width: u32,
    height: u32,
    /// Per channel.
    bits: Option<u32>,
    channels: Option<u32>,
}

impl Size {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            bits: None,
            channels: None,
        }
    }

    fn with(mut self, bits: u32, channels: u32) -> Self {
        (self.bits, self.channels) = (Some(bits), Some(channels));
        self
    }
}

impl Format for Image {
    fn extensions(&self) -> &[&str] {
        &[
            "png", "jpg", "jpeg", "webp", "bmp", "tga", "hdr", "exr", "ktx2", "dds",
        ]
    }

    fn read(&self, path: &str, file: &mut File) -> Result<Details, String> {
        let mut stack = [0_u8; 4096];
        let n = read_head_stack(file, &mut stack)?;
        let head = &stack[..n];
        // By content, because files with the wrong extension are common and open fine.
        let size = if head.starts_with(b"\x89PNG\r\n\x1a\n") {
            png(head)
        } else if head.starts_with(&[0xff, 0xd8]) {
            jpeg(file, head)?
        } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
            webp(head)
        } else if head.starts_with(b"BM") {
            bmp(head)
        } else if head.starts_with(b"#?") {
            match radiance(head) {
                Some(s) => Some(s),
                None if n == stack.len() => radiance(&bytes_at(file, 0, 64 * 1024)?),
                None => None,
            }
        } else if head.starts_with(&[0x76, 0x2f, 0x31, 0x01]) {
            match exr(head) {
                Some(s) => Some(s),
                None if n == stack.len() => exr(&bytes_at(file, 0, 64 * 1024)?),
                None => None,
            }
        } else if head.starts_with(b"\xabKTX 20\xbb\r\n\x1a\n") {
            // The height is 0 for a one-dimensional image.
            (|| Some(Size::new(le32(head, 20)?, le32(head, 24)?.max(1))))()
        } else if head.starts_with(b"DDS ") {
            (|| Some(Size::new(le32(head, 16)?, le32(head, 12)?)))()
        } else if super::extension_of(path).eq_ignore_ascii_case("tga") {
            tga(head)
        } else {
            None
        };
        let size = size
            .filter(|s| s.width > 0 && s.height > 0)
            .ok_or("not an image that can be read, or damaged")?;
        let mut details = Details::default();
        details.number("width", size.width.into());
        details.number("height", size.height.into());
        if let Some(bits) = size.bits {
            details.number("bits", bits.into());
        }
        if let Some(channels) = size.channels {
            details.number("channels", channels.into());
        }
        Ok(details)
    }
}

fn png(head: &[u8]) -> Option<Size> {
    let channels = match head.get(25)? {
        0 => 1,
        2 | 3 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    // A palette image stores indices of a few bits but shows 8-bit colours.
    let bits = if head[25] == 3 { 8 } else { head[24] };
    Some(Size::new(be32(head, 16)?, be32(head, 20)?).with(bits.into(), channels))
}

/// The size sits behind the metadata, which can be megabytes long. So this hops over it.
fn jpeg(file: &mut File, head: &[u8]) -> Result<Option<Size>, String> {
    let mut at: u64 = 2;
    let mut scratch;
    loop {
        let part: &[u8] = if at as usize + 16 <= head.len() {
            &head[at as usize..at as usize + 16]
        } else {
            scratch = bytes_at(file, at, 16)?;
            &scratch
        };
        let (Some(0xff), Some(&marker)) = (part.first(), part.get(1)) else {
            return Ok(None);
        };
        if marker == 0xff {
            at += 1;
            continue;
        }
        // Every start-of-frame marker, leaving out the tables that share its range.
        if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return Ok((|| {
                let size = Size::new(be16(part, 7)?, be16(part, 5)?);
                Some(size.with((*part.get(4)?).into(), (*part.get(9)?).into()))
            })());
        }
        let len = be16(part, 2).unwrap_or(0);
        if len < 2 || marker == 0xda || marker == 0xd9 {
            return Ok(None);
        }
        at += 2 + u64::from(len);
    }
}

fn webp(head: &[u8]) -> Option<Size> {
    match head.get(12..16)? {
        b"VP8X" => {
            let alpha = head.get(20)? & 0x10 != 0;
            let size = Size::new(le24(head, 24)? + 1, le24(head, 27)? + 1);
            Some(size.with(8, if alpha { 4 } else { 3 }))
        }
        b"VP8L" => {
            let packed = le32(head, 21)?;
            let size = Size::new((packed & 0x3fff) + 1, ((packed >> 14) & 0x3fff) + 1);
            Some(size.with(8, if packed & (1 << 28) != 0 { 4 } else { 3 }))
        }
        b"VP8 " => Some(Size::new(le16(head, 26)? & 0x3fff, le16(head, 28)? & 0x3fff).with(8, 3)),
        _ => None,
    }
}

fn bmp(head: &[u8]) -> Option<Size> {
    // A negative height means that the rows run from the top down.
    let height = (le32(head, 22)? as i32).unsigned_abs();
    let channels = if le16(head, 28)? == 32 { 4 } else { 3 };
    Some(Size::new(le32(head, 18)?, height).with(8, channels))
}

fn tga(head: &[u8]) -> Option<Size> {
    if !matches!(head.get(2)?, 1..=3 | 9..=11) {
        return None;
    }
    let channels = match head.get(16)? {
        8 => 1,
        15 | 16 | 24 => 3,
        32 => 4,
        _ => return None,
    };
    Some(Size::new(le16(head, 12)?, le16(head, 14)?).with(8, channels))
}

fn radiance(head: &[u8]) -> Option<Size> {
    // The header ends at the first empty line, and the size is the line after it.
    let end = head.windows(2).position(|two| two == b"\n\n")? + 2;
    let line = head[end..].split(|&b| b == b'\n').next()?;
    let mut words = std::str::from_utf8(line).ok()?.split_ascii_whitespace();
    let (first, a) = (words.next()?, words.next()?.parse().ok()?);
    let b = words.nth(1)?.parse().ok()?;
    let size = if first.ends_with('Y') {
        Size::new(b, a)
    } else {
        Size::new(a, b)
    };
    Some(size.with(32, 3))
}

fn exr(head: &[u8]) -> Option<Size> {
    let text = |at: &mut usize| {
        let start = *at;
        let len = head.get(start..)?.iter().position(|&b| b == 0)?;
        *at += len + 1;
        Some(&head[start..start + len])
    };
    let mut at = 8;
    loop {
        let name = text(&mut at)?;
        if name.is_empty() {
            return None;
        }
        let _kind = text(&mut at)?;
        let len = le32(head, at)? as usize;
        at += 4;
        if name == b"dataWindow" {
            let corner = |i: usize| le32(head, at + 4 * i).map(|v| i64::from(v as i32));
            let width = corner(2)? - corner(0)? + 1;
            let height = corner(3)? - corner(1)? + 1;
            return Some(Size::new(width.try_into().ok()?, height.try_into().ok()?));
        }
        at = at.checked_add(len)?;
    }
}

/// WAV, FLAC and Ogg. An MP3 is listed without its length, which only decoding would tell.
pub struct Sound;

impl Format for Sound {
    fn extensions(&self) -> &[&str] {
        &["wav", "flac", "ogg"]
    }

    fn read(&self, _path: &str, file: &mut File) -> Result<Details, String> {
        let mut stack = [0_u8; 4096];
        let n = read_head_stack(file, &mut stack)?;
        let head = &stack[..n];
        let found = if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE") {
            wav(file, head)?
        } else if head.starts_with(b"fLaC") {
            flac(head)
        } else if head.starts_with(b"OggS") {
            ogg(file, head)?
        } else {
            None
        };
        let (rate, channels, frames) = found
            .filter(|&(rate, channels, _)| rate > 0 && channels > 0)
            .ok_or("not a sound that can be read, or damaged")?;
        let mut details = Details::default();
        details.number("seconds", frames as f64 / f64::from(rate));
        details.number("rate", rate.into());
        details.number("channels", channels.into());
        Ok(details)
    }
}

/// Samples a second, channels, and samples for each channel.
type Length = Option<(u32, u32, u64)>;

fn wav(file: &mut File, head: &[u8]) -> Result<Length, String> {
    let end = file.metadata().map_err(problem)?.len();
    let mut at: u64 = 12;
    let mut format = None;
    let mut scratch;
    loop {
        let part: &[u8] = if at as usize + 24 <= head.len() {
            &head[at as usize..at as usize + 24]
        } else {
            scratch = bytes_at(file, at, 24)?;
            &scratch
        };
        let (Some(name), Some(len)) = (part.get(..4), le32(part, 4)) else {
            return Ok(None);
        };
        if name == b"fmt " {
            format = (|| Some((le32(part, 12)?, le16(part, 10)?, le16(part, 20)?)))();
        } else if name == b"data" {
            return Ok(format.and_then(|(rate, channels, frame)| {
                // A recorder that crashed leaves a length of 0 or 4 GB. The file knows better.
                let there = end - (at + 8);
                let len = if len == 0 {
                    there
                } else {
                    there.min(len.into())
                };
                Some((rate, channels, len.checked_div(frame.into())?))
            }));
        }
        at += 8 + u64::from(len) + u64::from(len % 2);
    }
}

fn flac(head: &[u8]) -> Length {
    // Packed as 20 bits of rate, 3 of channels, 5 of depth and 36 of length.
    let packed = u64::from_be_bytes(array(head, 18)?);
    Some((
        (packed >> 44) as u32,
        ((packed >> 41) & 7) as u32 + 1,
        packed & 0xf_ffff_ffff,
    ))
}

fn ogg(file: &mut File, head: &[u8]) -> Result<Length, String> {
    let start = 27 + usize::from(head.get(26).copied().unwrap_or(0));
    let packet = head.get(start..).unwrap_or(&[]);
    // Opus counts at 48 kHz whatever was recorded, and starts with samples to throw away.
    let (rate, channels, skip) = if packet.starts_with(b"\x01vorbis") {
        (le32(packet, 12), packet.get(11), 0)
    } else if packet.starts_with(b"OpusHead") {
        (Some(48_000), packet.get(9), le16(packet, 10).unwrap_or(0))
    } else {
        return Ok(None);
    };
    let len = file.metadata().map_err(problem)?.len();
    // A page is at most 65,307 bytes long, so the last one starts within this.
    let tail_len = len.min(65_307);
    let tail = bytes_at(file, len - tail_len, tail_len)?;
    let last = tail
        .windows(4)
        .rposition(|four| four == b"OggS")
        .and_then(|at| array(&tail, at + 6))
        .map(u64::from_le_bytes);
    Ok((|| {
        let frames = last?.saturating_sub(skip.into());
        Some((rate?, u32::from(*channels?), frames))
    })())
}
