//! File-backed [`VariantDecoder`] for constant-rate FFV1/Matroska media.
//!
//! [`FileVariantDecoder`] binds each media ID to one validated file on disk and
//! decodes it through an explicit [`CodecRegistry`] (by default
//! [`CodecRegistry::royalty_free_only`], so no GPU driver is probed). Before a
//! file gets an ID it is decoded once, front to back, to build a
//! frame-to-timestamp index. That pass is bounded by the declared frame count
//! and the [`DecodeLimits`], and it checks the real frame count, every frame's
//! size and the cadence against the rational frame clock. Container timestamp
//! rounding is allowed: at 30 fps in a millisecond time base, frames are 33 or
//! 34 ms apart. `TrackInfo::nb_frames` is optional and only cross-checked when
//! present.
//!
//! The decoder keeps only that timing index, an open reader and reusable decode
//! buffers per file. Decoded pictures live in the existing [`crate::FrameCache`].
//! Sequential requests decode forward; any jump is an exact seek whose landing
//! timestamp is checked against the index.
//!
//! Input is limited to BT.709 limited-range 4:2:0 pictures converted with
//! [`yuv420_to_rgba8`]. A file tagged with another matrix, range, primaries or
//! transfer is refused, and so is anything but FFV1 in Matroska. Untagged
//! colorimetry is read as BT.709 limited range.
//!
//! [`StreamingPreview::relink_file`] validates a replacement file completely
//! before publishing a fresh media ID through
//! [`ProxyAssetRegistry::relink_tier`], so a bad file never replaces a good
//! binding.

use crate::{
    AssetMediaVariant, ProxyAssetRegistry, RelinkError, RelinkReport, ResolutionTier,
    StreamingPreview, VariantDecoder,
};
use mediaio::{
    codec::{CodecId, CodecRegistry, Rational, VideoCodec},
    container::probe_file,
    limits::DecodeLimits,
    pipeline::{SeekMode, StreamReaderOptions, VideoStreamReader},
    video::VideoFrame,
    yuv::{YuvSpec, yuv420_to_rgba8},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
};

/// ISO/IEC 23091-4 code for BT.709 primaries, transfer and matrix.
const BT709: u8 = 1;

/// What a file must contain to be bound: exact frame count, rate and size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileVariantSpec {
    pub frame_count: u64,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
}

/// Why a file could not be bound or a frame could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileVariantError {
    /// The spec itself is unusable (zero frames, bad rate, limits exceeded).
    InvalidSpec(String),
    /// Opening, demuxing or decoding failed, including truncated files.
    Decode(String),
    /// Not FFV1 in Matroska, or colorimetry other than BT.709 limited range.
    Unsupported(String),
    /// The file holds a different number of frames than declared.
    FrameCount { expected: u64, found: u64 },
    /// A frame (or the track header) has a different size than declared.
    Dimensions {
        frame: Option<u64>,
        expected: (u32, u32),
        found: (u32, u32),
    },
    /// Timestamps do not follow the constant frame clock.
    Cadence(String),
    /// No file is bound to this media ID.
    UnknownMedia(u64),
    /// The requested frame is past the end of the media.
    OutOfRange {
        media_id: u64,
        frame: u64,
        frame_count: u64,
    },
    /// A seek landed on another frame than the index says.
    SeekMismatch {
        media_id: u64,
        frame: u64,
        expected_pts: i64,
        found_pts: Option<i64>,
    },
    /// The validated file was refused by [`ProxyAssetRegistry::relink_tier`].
    Relink(RelinkError),
}

impl fmt::Display for FileVariantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(why) => write!(f, "invalid file variant spec: {why}"),
            Self::Decode(why) => write!(f, "decode failed: {why}"),
            Self::Unsupported(why) => write!(f, "unsupported media: {why}"),
            Self::FrameCount { expected, found } => {
                write!(f, "file has {found} frames, expected exactly {expected}")
            }
            Self::Dimensions {
                frame,
                expected,
                found,
            } => {
                let at = frame.map_or_else(|| "track".to_string(), |i| format!("frame {i}"));
                write!(
                    f,
                    "{at} is {}x{}, expected {}x{}",
                    found.0, found.1, expected.0, expected.1
                )
            }
            Self::Cadence(why) => write!(f, "not constant frame rate: {why}"),
            Self::UnknownMedia(id) => write!(f, "no file bound to media {id}"),
            Self::OutOfRange {
                media_id,
                frame,
                frame_count,
            } => write!(
                f,
                "media {media_id} frame {frame} out of range (0..{frame_count})"
            ),
            Self::SeekMismatch {
                media_id,
                frame,
                expected_pts,
                found_pts,
            } => write!(
                f,
                "media {media_id} frame {frame}: seek to pts {expected_pts} landed on {found_pts:?}"
            ),
            Self::Relink(e) => write!(f, "relink refused: {e}"),
        }
    }
}

impl std::error::Error for FileVariantError {}

impl From<RelinkError> for FileVariantError {
    fn from(e: RelinkError) -> Self {
        Self::Relink(e)
    }
}

fn decode_err(e: impl fmt::Display) -> FileVariantError {
    FileVariantError::Decode(e.to_string())
}

/// One bound file: its timing index, open reader and reusable decode buffer.
struct FileMedia {
    path: PathBuf,
    spec: FileVariantSpec,
    /// Presentation timestamp of every frame, in the track time base.
    pts: Vec<i64>,
    reader: VideoStreamReader,
    frame: VideoFrame,
    /// Index of the frame the reader produces next without seeking.
    next: Option<u64>,
}

/// Checks that the colorimetry tags, if any, describe BT.709 limited range.
fn check_color(track: &mediaio::container::TrackInfo) -> Result<(), FileVariantError> {
    let Some(c) = track.color else {
        return Ok(());
    };
    let bad = |what: &str, v: u8| {
        Err(FileVariantError::Unsupported(format!(
            "{what} code {v}; only BT.709 limited range is supported"
        )))
    };
    if c.full_range == Some(true) {
        return Err(FileVariantError::Unsupported(
            "full-range video; only BT.709 limited range is supported".into(),
        ));
    }
    match (c.matrix, c.primaries, c.transfer) {
        (Some(m), _, _) if m != BT709 => bad("matrix", m),
        (_, Some(p), _) if p != BT709 => bad("primaries", p),
        (_, _, Some(t)) if t != BT709 => bad("transfer", t),
        _ => Ok(()),
    }
}

/// Checks `pts` (frame `index`, relative to `first`) against the frame clock.
/// The offset from the ideal time must be under one time-base tick, which
/// allows a container to round each timestamp either way.
fn check_cadence(
    index: u64,
    first: i64,
    pts: i64,
    tb: Rational,
    fps: u32,
) -> Result<(), FileVariantError> {
    // Ideal: (pts - first) * num / den == index / fps, so compare
    // (pts - first) * num * fps with index * den, scaled by num * fps per tick.
    let tick = i128::from(tb.num) * i128::from(fps);
    let offset =
        (i128::from(pts) - i128::from(first)) * tick - i128::from(index) * i128::from(tb.den);
    if offset.abs() >= tick {
        return Err(FileVariantError::Cadence(format!(
            "frame {index} at pts {pts} (time base {}/{}) is off the {fps} fps clock",
            tb.num, tb.den
        )));
    }
    Ok(())
}

impl FileMedia {
    /// Opens `path` and validates it against `spec` in one sequential pass.
    fn open(
        registry: &CodecRegistry,
        limits: &DecodeLimits,
        path: &Path,
        spec: FileVariantSpec,
    ) -> Result<Self, FileVariantError> {
        if spec.frame_count == 0 || spec.frame_count > limits.max_frames {
            return Err(FileVariantError::InvalidSpec(format!(
                "frame count {} outside 1..={}",
                spec.frame_count, limits.max_frames
            )));
        }
        if !(1..=240).contains(&spec.fps) {
            return Err(FileVariantError::InvalidSpec(format!(
                "frame rate {} outside 1..=240",
                spec.fps
            )));
        }
        limits
            .check_dimensions(spec.width, spec.height, 4)
            .map_err(FileVariantError::InvalidSpec)?;

        let info = probe_file(path, limits).map_err(decode_err)?;
        if !info.format_name.split(',').any(|n| n == "matroska") {
            return Err(FileVariantError::Unsupported(format!(
                "container {:?} is not Matroska",
                info.format_name
            )));
        }
        let mut reader = VideoStreamReader::open_with_registry(
            registry,
            path,
            limits,
            StreamReaderOptions::default(),
        )
        .map_err(decode_err)?;
        let track = reader.track().clone();
        if track.codec != CodecId::Video(VideoCodec::Ffv1) {
            return Err(FileVariantError::Unsupported(format!(
                "codec {} is not FFV1",
                track.codec
            )));
        }
        check_color(&track)?;
        let expected = (spec.width, spec.height);
        if let (Some(w), Some(h)) = (track.width, track.height)
            && (w, h) != expected
        {
            return Err(FileVariantError::Dimensions {
                frame: None,
                expected,
                found: (w, h),
            });
        }
        if let Some(n) = track.nb_frames
            && n != spec.frame_count
        {
            return Err(FileVariantError::FrameCount {
                expected: spec.frame_count,
                found: n,
            });
        }
        let tb = track.time_base;
        // One tick must be at most one frame period. The cadence check allows
        // less than one tick of rounding, so a skipped or repeated frame (at
        // least one period off) is then always caught.
        if i128::from(tb.num) * i128::from(spec.fps) > i128::from(tb.den) {
            return Err(FileVariantError::Cadence(format!(
                "time base {}/{} is too coarse for {} fps",
                tb.num, tb.den, spec.fps
            )));
        }

        let mut frame = VideoFrame {
            width: 0,
            height: 0,
            y: Vec::new(),
            u: Vec::new(),
            v: Vec::new(),
            pts: 0,
        };
        let mut pts = Vec::new();
        // Read at most one frame past the declared count: that frame alone
        // proves the file is too long.
        while (pts.len() as u64) <= spec.frame_count {
            if !reader.read_frame_into(&mut frame).map_err(decode_err)? {
                break;
            }
            let index = pts.len() as u64;
            if index == spec.frame_count {
                return Err(FileVariantError::FrameCount {
                    expected: spec.frame_count,
                    found: index + 1,
                });
            }
            if (frame.width, frame.height) != expected {
                return Err(FileVariantError::Dimensions {
                    frame: Some(index),
                    expected,
                    found: (frame.width, frame.height),
                });
            }
            let first = pts.first().copied().unwrap_or(frame.pts);
            if pts.last().is_some_and(|&p| frame.pts <= p) {
                return Err(FileVariantError::Cadence(format!(
                    "frame {index} pts {} does not increase",
                    frame.pts
                )));
            }
            check_cadence(index, first, frame.pts, tb, spec.fps)?;
            pts.push(frame.pts);
        }
        if pts.len() as u64 != spec.frame_count {
            return Err(FileVariantError::FrameCount {
                expected: spec.frame_count,
                found: pts.len() as u64,
            });
        }
        reader.rewind().map_err(decode_err)?;
        Ok(Self {
            path: path.to_path_buf(),
            spec,
            pts,
            reader,
            frame,
            next: Some(0),
        })
    }

    fn decode(&mut self, media_id: u64, index: u64) -> Result<Vec<u8>, FileVariantError> {
        if index >= self.spec.frame_count {
            return Err(FileVariantError::OutOfRange {
                media_id,
                frame: index,
                frame_count: self.spec.frame_count,
            });
        }
        let want = self.pts[index as usize];
        // Cleared until this frame is verified, so a failed read forces a seek.
        if self.next.take() != Some(index) {
            self.reader
                .seek_to_pts(want, SeekMode::Exact)
                .map_err(decode_err)?;
        }
        let got = self
            .reader
            .read_frame_into(&mut self.frame)
            .map_err(decode_err)?;
        if !got || self.frame.pts != want {
            return Err(FileVariantError::SeekMismatch {
                media_id,
                frame: index,
                expected_pts: want,
                found_pts: got.then_some(self.frame.pts),
            });
        }
        let size = (self.spec.width, self.spec.height);
        if (self.frame.width, self.frame.height) != size {
            return Err(FileVariantError::Dimensions {
                frame: Some(index),
                expected: size,
                found: (self.frame.width, self.frame.height),
            });
        }
        let rgba = yuv420_to_rgba8(&self.frame, YuvSpec::BT709_LIMITED).map_err(decode_err)?;
        self.next = Some(index + 1);
        Ok(rgba)
    }
}

/// [`VariantDecoder`] over validated FFV1/Matroska files.
pub struct FileVariantDecoder {
    registry: CodecRegistry,
    limits: DecodeLimits,
    next_id: u64,
    media: BTreeMap<u64, FileMedia>,
    /// IDs published by [`StreamingPreview::relink_file`], each bound to
    /// exactly one asset tier and closed when that tier is relinked again.
    published: BTreeSet<u64>,
}

impl FileVariantDecoder {
    /// Decode through [`CodecRegistry::royalty_free_only`].
    #[must_use]
    pub fn new(limits: DecodeLimits) -> Self {
        Self::with_registry(CodecRegistry::royalty_free_only(), limits)
    }

    /// Decode through an explicit registry.
    #[must_use]
    pub fn with_registry(registry: CodecRegistry, limits: DecodeLimits) -> Self {
        Self {
            registry,
            limits,
            next_id: 1,
            media: BTreeMap::new(),
            published: BTreeSet::new(),
        }
    }

    #[must_use]
    pub fn registry(&self) -> &CodecRegistry {
        &self.registry
    }

    #[must_use]
    pub fn limits(&self) -> DecodeLimits {
        self.limits
    }

    /// Validate `path` against `spec` and bind it to a fresh media ID. Nothing
    /// is bound when validation fails.
    pub fn open(
        &mut self,
        path: &Path,
        spec: FileVariantSpec,
    ) -> Result<AssetMediaVariant, FileVariantError> {
        let media = FileMedia::open(&self.registry, &self.limits, path, spec)?;
        let media_id = self.next_id;
        self.next_id += 1;
        self.media.insert(media_id, media);
        Ok(AssetMediaVariant {
            media_id,
            frame_count: spec.frame_count,
            fps: spec.fps,
            width: spec.width,
            height: spec.height,
        })
    }

    /// Close the file behind `media_id`. Returns whether it was bound.
    pub fn release(&mut self, media_id: u64) -> bool {
        self.published.remove(&media_id);
        self.media.remove(&media_id).is_some()
    }

    #[must_use]
    pub fn path(&self, media_id: u64) -> Option<&Path> {
        self.media.get(&media_id).map(|m| m.path.as_path())
    }

    /// Presentation timestamps of every frame, in the track time base.
    #[must_use]
    pub fn frame_pts(&self, media_id: u64) -> Option<&[i64]> {
        self.media.get(&media_id).map(|m| m.pts.as_slice())
    }

    /// Number of files currently bound.
    #[must_use]
    pub fn len(&self) -> usize {
        self.media.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.media.is_empty()
    }

    /// [`VariantDecoder::decode_variant`] with a typed error.
    pub fn decode_frame(
        &mut self,
        variant: &AssetMediaVariant,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, FileVariantError> {
        let media = self
            .media
            .get_mut(&variant.media_id)
            .ok_or(FileVariantError::UnknownMedia(variant.media_id))?;
        let bound = AssetMediaVariant {
            media_id: variant.media_id,
            frame_count: media.spec.frame_count,
            fps: media.spec.fps,
            width: media.spec.width,
            height: media.spec.height,
        };
        if *variant != bound {
            return Err(FileVariantError::InvalidSpec(format!(
                "variant {variant:?} differs from the bound file {bound:?}"
            )));
        }
        if (width, height) != (bound.width, bound.height) {
            return Err(FileVariantError::Dimensions {
                frame: Some(frame),
                expected: (bound.width, bound.height),
                found: (width, height),
            });
        }
        media.decode(variant.media_id, frame)
    }
}

impl VariantDecoder for FileVariantDecoder {
    fn decode_variant(
        &mut self,
        variant: &AssetMediaVariant,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        self.decode_frame(variant, frame, width, height)
            .map_err(|e| e.to_string())
    }
}

impl StreamingPreview<ProxyAssetRegistry<FileVariantDecoder>> {
    /// Validate `path` as the `tier` media of `asset_id` and relink to it.
    ///
    /// The file must hold exactly the asset's declared frame count at the
    /// registry frame rate and the preview size of `tier`. It is bound to a
    /// fresh media ID only after the whole file has been checked, and that ID
    /// is published through [`StreamingPreview::relink_tier`], which drops the
    /// asset's cached pictures. On any failure the previous binding stays and
    /// the new file is closed. On success the previous file of that tier is
    /// closed when it was itself published by `relink_file`; IDs from
    /// [`FileVariantDecoder::open`] stay open for the caller to release.
    pub fn relink_file(
        &mut self,
        asset_id: u32,
        tier: ResolutionTier,
        path: &Path,
    ) -> Result<RelinkReport, FileVariantError> {
        let (width, height) = self.size(tier);
        let registry = self.source_mut();
        let frame_count = crate::FrameSource::frame_count(&*registry, asset_id)
            .ok_or(RelinkError::UnknownAsset(asset_id))?;
        let spec = FileVariantSpec {
            frame_count,
            fps: registry.fps(),
            width,
            height,
        };
        let variant = registry.decoder_mut().open(path, spec)?;
        match self.relink_tier(asset_id, tier, variant) {
            Ok(report) => {
                let decoder = self.source_mut().decoder_mut();
                decoder.published.insert(variant.media_id);
                if let Some(old) = report.previous
                    && decoder.published.contains(&old.media_id)
                {
                    decoder.release(old.media_id);
                }
                Ok(report)
            }
            Err(e) => {
                self.source_mut().decoder_mut().release(variant.media_id);
                Err(e.into())
            }
        }
    }
}
