//! KTX2 files, for example from glTF with `KHR_texture_basisu`: compressed once for all kinds of
//! graphics cards by Basis Universal (UASTC and ETC1S), or already as BC1 to BC7.
//!
//! [`File::open`] checks everything that says how large something is, so that no broken file makes
//! anything else ask for more memory than its picture needs.

use crate::pack::{Kind, smaller};
use crate::read::{Blocks, Layout, Stored, ktx2_layout};
use basisu::{DecodeFlags, SourceFormat, TargetFormat, Transcoder};
use std::borrow::Cow;
use std::io::Read;
use std::sync::Arc;

const MARK: &[u8] = b"\xabKTX 20\xbb\r\n\x1a\n";
/// The longest side, and the most pixels, that a picture may have.
const SIDE: u32 = 16_384;
const PIXELS: u64 = 1 << 26;
/// Where the list of levels begins, and how long each of its entries is.
const LEVELS: usize = 80;
const ENTRY: usize = 24;

const DAMAGED: &str = "is a damaged KTX2 file";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inside {
    /// For all kinds of cards. The other kind of Basis Universal, ETC1S, keeps what all levels need
    /// in one place.
    Uastc,
    Etc1s,
    Ready(Layout),
}

/// A KTX2 file with one picture.
#[derive(Clone, PartialEq, Eq)]
pub struct File {
    bytes: Arc<[u8]>,
    width: u32,
    height: u32,
    levels: u32,
    inside: Inside,
    /// Whether each level is compressed once more, with zstd.
    zstd: bool,
}

/// Blocks as a graphics card reads them, the largest size first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready {
    pub blocks: Blocks,
    pub width: u32,
    pub height: u32,
    pub levels: Vec<Vec<u8>>,
}

impl std::fmt::Debug for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("File")
            .field("size", &[self.width, self.height])
            .field("levels", &self.levels)
            .field("inside", &self.inside)
            .finish_non_exhaustive()
    }
}

fn number(bytes: &[u8], at: usize) -> Result<u32, String> {
    let four = bytes.get(at..).and_then(|rest| rest.first_chunk::<4>());
    four.map(|four| u32::from_le_bytes(*four))
        .ok_or_else(|| DAMAGED.to_owned())
}

fn long(bytes: &[u8], at: usize) -> Result<usize, String> {
    let eight = bytes.get(at..).and_then(|rest| rest.first_chunk::<8>());
    let value = eight.map(|eight| u64::from_le_bytes(*eight));
    value
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| DAMAGED.to_owned())
}

impl File {
    #[must_use]
    pub fn is_one(bytes: &[u8]) -> bool {
        bytes.starts_with(MARK)
    }

    /// Looks at what the file says about itself. Its pixels are not read yet.
    pub fn open(bytes: impl Into<Arc<[u8]>>) -> Result<Self, String> {
        let bytes = bytes.into();
        if !Self::is_one(&bytes) {
            return Err("is not a KTX2 file".to_owned());
        }
        let at = |place| number(&bytes, place);
        let (width, height) = (at(20)?, at(24)?);
        if width == 0 || height == 0 || at(28)? > 0 || at(32)? > 1 || at(36)? != 1 {
            return Err("is not a flat picture".to_owned());
        }
        if width.max(height) > SIDE || u64::from(width) * u64::from(height) > PIXELS {
            return Err(format!("has {width} by {height} pixels, which is too many"));
        }
        let levels = at(40)?.max(1);
        if levels > width.max(height).ilog2() + 1 {
            return Err(DAMAGED.to_owned());
        }
        let scheme = at(44)?;
        let inside = match at(12)? {
            // The description of the format says which kind it is.
            0 => match (at(48)? as usize)
                .checked_add(12)
                .and_then(|at| bytes.get(at))
            {
                Some(163) if scheme == 1 => Inside::Etc1s,
                Some(166) if scheme != 1 => Inside::Uastc,
                _ => return Err("has an unknown format".to_owned()),
            },
            format => Inside::Ready(ktx2_layout(format).ok_or("has an unknown format")?),
        };
        if scheme > 2 || (scheme == 1 && inside != Inside::Etc1s) {
            return Err("is compressed in an unknown way".to_owned());
        }
        let out = Self {
            width,
            height,
            levels,
            inside,
            zstd: scheme == 2,
            bytes,
        };
        for level in 0..levels {
            let (range, whole) = out.place(level)?;
            let held = out.bytes.get(range).ok_or(DAMAGED)?.len();
            // What a level takes follows from its size. ETC1S leaves the number out.
            let right = match inside {
                Inside::Etc1s => true,
                _ if out.zstd => whole == out.expected(level),
                _ => held == out.expected(level),
            };
            if !right {
                return Err(DAMAGED.to_owned());
            }
        }
        if let Inside::Etc1s | Inside::Uastc = inside {
            out.transcoder()?;
        }
        Ok(out)
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn size_of(&self, level: u32) -> (u32, u32) {
        ((self.width >> level).max(1), (self.height >> level).max(1))
    }

    /// Bytes of a level without zstd.
    fn expected(&self, level: u32) -> usize {
        let (width, height) = self.size_of(level);
        let layout = match self.inside {
            Inside::Ready(layout) => layout,
            Inside::Uastc | Inside::Etc1s => Layout::Blocks(Blocks::Bc7),
        };
        layout.bytes(width as usize, height as usize)
    }

    /// Where a level is in the file, and its length without zstd as the file says.
    fn place(&self, level: u32) -> Result<(std::ops::Range<usize>, usize), String> {
        let entry = LEVELS + level as usize * ENTRY;
        let [start, length, whole] = [0, 8, 16].map(|at| long(&self.bytes, entry + at));
        let start = start?;
        let end = start.checked_add(length?).ok_or(DAMAGED)?;
        Ok((start..end, whole?))
    }

    fn transcoder(&self) -> Result<Transcoder<'_>, String> {
        let out = Transcoder::new(&self.bytes).map_err(|e| format!("{DAMAGED}: {e:?}"))?;
        let right = match out.source_format() {
            SourceFormat::Etc1s => self.inside == Inside::Etc1s,
            SourceFormat::UastcLdr => self.inside == Inside::Uastc,
            _ => false,
        };
        if !right || out.is_video() {
            return Err("has an unknown format".to_owned());
        }
        Ok(out)
    }

    /// A level as it was before zstd.
    fn plain(&self, level: u32) -> Result<Cow<'_, [u8]>, String> {
        let (range, _) = self.place(level)?;
        let held = self.bytes.get(range).ok_or(DAMAGED)?;
        if !self.zstd {
            return Ok(Cow::Borrowed(held));
        }
        let length = self.expected(level);
        let damaged = |_| DAMAGED.to_owned();
        let mut from = ruzstd::decoding::StreamingDecoder::new(held).map_err(|_| DAMAGED)?;
        let mut out = vec![0; length];
        from.read_exact(&mut out).map_err(damaged)?;
        Ok(Cow::Owned(out))
    }

    /// The first level that is no larger than this on any side, or else the smallest.
    fn first(&self, most: u32) -> u32 {
        let small = |level: &u32| {
            let (width, height) = self.size_of(*level);
            width.max(height) <= most
        };
        (0..self.levels).find(small).unwrap_or(self.levels - 1)
    }

    /// Whether its blocks are good enough for numbers that have nothing to do with each other, such as
    /// roughness beside metalness. ETC1S keeps one brightness for all of them, and what BC7 makes of
    /// that is off by up to half of the whole range. Its pixels are better.
    #[must_use]
    pub fn keeps_channels_apart(&self) -> bool {
        self.inside != Inside::Etc1s
    }

    /// Its blocks for a graphics card, no larger than `most` pixels on any side. `None` if there are
    /// none in the file that a card could take as they are: it has no smaller sizes, its sides are
    /// not multiples of 4, or it holds pixels. Then [`Self::pixels`] helps.
    pub fn ready(&self, most: u32) -> Result<Option<Ready>, String> {
        let first = self.first(most);
        let (width, height) = self.size_of(first);
        let whole = self.levels == self.width.max(self.height).ilog2() + 1;
        let fits = width.max(height) <= most && width % 4 == 0 && height % 4 == 0;
        if !whole || !fits {
            return Ok(None);
        }
        let blocks = match self.inside {
            Inside::Uastc | Inside::Etc1s => Blocks::Bc7,
            // Shaders expect numbers from 0 to 1.
            Inside::Ready(Layout::Blocks(
                Blocks::Bc4 { signed: true } | Blocks::Bc5 { signed: true },
            )) => return Ok(None),
            Inside::Ready(Layout::Blocks(blocks)) => blocks,
            Inside::Ready(_) => return Ok(None),
        };
        let levels = if let Inside::Ready(_) = self.inside {
            let all = (first..self.levels).map(|level| Ok(self.plain(level)?.into_owned()));
            all.collect::<Result<_, String>>()?
        } else {
            let from = self.transcoder()?;
            let all = (first..self.levels).map(|level| {
                let made = from.transcode(level, TargetFormat::Bc7Rgba, DecodeFlags::NONE);
                made.map_err(|e| format!("{DAMAGED}: {e:?}"))
            });
            all.collect::<Result<_, String>>()?
        };
        Ok(Some(Ready {
            blocks,
            width,
            height,
            levels,
        }))
    }

    /// Its pixels, four bytes for each, no larger than `most` on any side. Where the file has no
    /// size that small, it is made smaller as `kind` asks for.
    pub fn pixels(&self, most: u32, kind: Kind) -> Result<(u32, u32, Vec<u8>), String> {
        let level = self.first(most);
        let (width, height) = self.size_of(level);
        let rgba = match self.inside {
            Inside::Uastc | Inside::Etc1s => {
                let from = self.transcoder()?;
                let made = from.transcode(level, TargetFormat::Rgba32, DecodeFlags::NONE);
                made.map_err(|e| format!("{DAMAGED}: {e:?}"))?
            }
            Inside::Ready(layout) => bytes_of(&self.plain(level)?, layout, (width, height))?,
        };
        if let Some(less) = smaller((width, height), &rgba, most, kind) {
            return Ok(less);
        }
        Ok((width, height, rgba))
    }
}

impl Ready {
    /// Its pixels where no side is longer than `most`, four bytes for each. `None` if it has no size
    /// that small, or is not whole.
    #[must_use]
    pub fn small(&self, most: u32) -> Option<(u32, u32, Vec<u8>)> {
        let size = |level: usize| [self.width, self.height].map(|side| (side >> level).max(1));
        let level = (0..self.levels.len()).find(|&level| size(level).iter().all(|v| *v <= most))?;
        let [width, height] = size(level);
        let layout = Layout::Blocks(self.blocks);
        let rgba = bytes_of(&self.levels[level], layout, (width, height)).ok()?;
        Some((width, height, rgba))
    }
}

/// Pixels with four bytes for each.
fn bytes_of(data: &[u8], layout: Layout, (width, height): (u32, u32)) -> Result<Vec<u8>, String> {
    let size = [width, height].map(|side| side as usize);
    let at = 0..layout.bytes(size[0], size[1]);
    let mut out = Vec::with_capacity(size[0] * size[1] * 4);
    Stored { size, layout, at }.rows(data, |row| {
        out.extend(row.as_flattened().iter().map(|v| (v * 255.0 + 0.5) as u8));
    })?;
    Ok(out)
}

#[cfg(test)]
#[path = "file_tests.rs"]
mod tests;
