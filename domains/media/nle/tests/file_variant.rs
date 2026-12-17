//! File-backed proxy and full-resolution scrubbing, relinking and rendering (GAP5-02).
//!
//! Every picture here comes from a real FFV1/Matroska file written with the
//! real `MediaStreamWriter` through `CodecRegistry::royalty_free_only` and
//! decoded back through `FileVariantDecoder`. FFV1 is lossless, so every
//! decoded picture must equal the BT.709 limited-range conversion of the source
//! planes exactly, and its burnt-in pattern index must read back.

use mediaio::{
    codec::{CodecBackendId, CodecRegistry, ColorMetadata, VideoCodec, VideoStreamConfig},
    limits::DecodeLimits,
    pattern::{generate_yuv420_frame, read_index},
    pipeline::MediaStreamWriter,
    yuv::{YuvSpec, yuv420_to_rgba8},
};
use nle::{
    AssetMediaVariant, FileVariantDecoder, FileVariantError, FileVariantSpec, FrameAudioSink,
    FrameCache, FrameSource, NleTimeline, ProxyAssetRegistry, RelinkError, RenderedFrame,
    ResolutionTier, StreamingPreview, StreamingRenderPipeline,
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const FPS: u32 = 30;
/// One tick per millisecond: a frame is 1000 ticks.
const TPS: u64 = 30_000;
const STEP: u64 = TPS / FPS as u64;
const FRAMES: u32 = 8;
const PROXY: (u32, u32) = (320, 180);
const FULL: (u32, u32) = (640, 360);
const ASSET: u32 = 7;
/// Pattern index bases, so every file carries different indices.
const PROXY_BASE: u32 = 0;
const FULL_BASE: u32 = 100;
const RELINK_BASE: u32 = 500;
/// Room for two full-resolution pictures (eight proxy pictures).
const BUDGET: usize = 2 * (FULL.0 * FULL.1 * 4) as usize;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "broadsword_nle_file_variant_{tag}_{}_{seq}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn bt709_limited() -> ColorMetadata {
    ColorMetadata {
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        full_range: Some(false),
    }
}

/// A written file and the RGBA every frame must decode to.
struct Written {
    path: PathBuf,
    rgba: Vec<Vec<u8>>,
    base: u32,
}

/// Writes `pts.len()` FFV1 frames of `size` into a Matroska file with time base
/// `1/time_den`. Frame `i` shows pattern index `base + i` at `pts[i]`.
fn write_mkv_with(
    path: &Path,
    size: (u32, u32),
    base: u32,
    time_den: i32,
    pts: &[i64],
    color: ColorMetadata,
) -> Written {
    let mut cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, size.0, size.1, FPS);
    cfg.time_base = mediaio::codec::Rational::new(1, time_den);
    cfg.color = Some(color);
    let mut writer = MediaStreamWriter::create_with_registry(
        &CodecRegistry::royalty_free_only(),
        path,
        Some("matroska"),
        Some(&cfg),
        None,
    )
    .expect("FFV1/Matroska writer through the royalty-free-only registry");
    assert_eq!(
        writer.video_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    let mut rgba = Vec::new();
    for (i, &p) in pts.iter().enumerate() {
        let mut frame = generate_yuv420_frame(size.0, size.1, base + i as u32);
        frame.pts = p;
        writer.write_video_frame(&frame).expect("write FFV1 frame");
        rgba.push(yuv420_to_rgba8(&frame, YuvSpec::BT709_LIMITED).expect("source rgba"));
    }
    assert_eq!(writer.video_frames_written(), pts.len() as u64);
    writer.finish().expect("finish Matroska file");
    Written {
        path: path.to_path_buf(),
        rgba,
        base,
    }
}

/// Constant 30 fps, time base 1/30, BT.709 limited range.
fn write_mkv(path: &Path, size: (u32, u32), base: u32, frames: u32) -> Written {
    let pts: Vec<i64> = (0..i64::from(frames)).collect();
    write_mkv_with(path, size, base, FPS as i32, &pts, bt709_limited())
}

fn spec(size: (u32, u32)) -> FileVariantSpec {
    FileVariantSpec {
        frame_count: u64::from(FRAMES),
        fps: FPS,
        width: size.0,
        height: size.1,
    }
}

fn assert_picture(rgba: &[u8], size: (u32, u32), file: &Written, frame: u64, what: &str) {
    assert_eq!(rgba.len(), (size.0 * size.1 * 4) as usize, "{what}: size");
    assert_eq!(
        read_index(rgba, size.0, size.1).expect("pattern index"),
        file.base + frame as u32,
        "{what}: pattern index"
    );
    assert!(
        rgba == file.rgba[frame as usize],
        "{what}: RGBA of frame {frame} differs from the source planes"
    );
}

type FilePreview = StreamingPreview<ProxyAssetRegistry<FileVariantDecoder>>;

/// Two clips of asset 7 on V1, both with a nonzero source offset: source
/// frames 3..7 at timeline 0..4, then source frames 1..3 at timeline 4..6.
fn edit() -> NleTimeline {
    let mut tl = NleTimeline::new(TPS, u64::from(FPS), 2, 8);
    let v = tl.add_track("V1").unwrap();
    let total = u64::from(FRAMES) * STEP;
    tl.add_clip(v, ASSET, 0, 4 * STEP, 3 * STEP, total).unwrap();
    tl.add_clip(v, ASSET, 4 * STEP, 2 * STEP, STEP, total)
        .unwrap();
    tl
}

/// Source frame shown at each output frame of [`edit`].
const EDIT_SOURCE: [u64; 6] = [3, 4, 5, 6, 1, 2];

fn preview(tl: &NleTimeline) -> FilePreview {
    let mut registry =
        ProxyAssetRegistry::new(FileVariantDecoder::new(DecodeLimits::standard_4k()), FPS).unwrap();
    registry.declare_from_timeline(tl).unwrap();
    assert_eq!(registry.frame_count(ASSET), Some(u64::from(FRAMES)));
    StreamingPreview::new(registry, FPS, FULL, PROXY, BUDGET).unwrap()
}

/// Keeps every delivered picture.
#[derive(Default)]
struct Recorder {
    pixels: Vec<Vec<u8>>,
    sources: Vec<Option<u64>>,
}

impl FrameAudioSink for Recorder {
    fn write_frame(&mut self, f: &RenderedFrame<'_>) -> Result<(), String> {
        assert_eq!(f.index, self.pixels.len() as u64, "frames arrive in order");
        self.pixels.push(f.rgba.to_vec());
        self.sources.push(f.incoming.map(|s| s.source_frame));
        Ok(())
    }
}

fn render(preview: &mut FilePreview, tl: &NleTimeline, tier: ResolutionTier) -> Recorder {
    let mut sink = Recorder::default();
    let report = StreamingRenderPipeline::new(tier)
        .render(tl, preview, None, &mut sink)
        .expect("render from files");
    assert_eq!(report.frames, EDIT_SOURCE.len() as u64);
    assert_eq!(report.gap_frames, 0);
    assert!(report.peak_cache_bytes > 0);
    assert!(
        report.peak_cache_bytes <= report.cache_budget_bytes,
        "peak {} over budget {}",
        report.peak_cache_bytes,
        report.cache_budget_bytes
    );
    assert_eq!(report.cache_budget_bytes, BUDGET);
    let sources: Vec<Option<u64>> = EDIT_SOURCE.iter().map(|&s| Some(s)).collect();
    assert_eq!(sink.sources, sources);
    sink
}

fn check_render(sink: &Recorder, size: (u32, u32), file: &Written, what: &str) {
    for (i, (px, &src)) in sink.pixels.iter().zip(&EDIT_SOURCE).enumerate() {
        assert_picture(px, size, file, src, &format!("{what} output frame {i}"));
    }
}

#[test]
fn scrubs_proxy_and_full_files_and_renders_an_offset_edit() {
    let dir = TempDir::new("scrub");
    let proxy = write_mkv(&dir.file("proxy.mkv"), PROXY, PROXY_BASE, FRAMES);
    let full = write_mkv(&dir.file("full.mkv"), FULL, FULL_BASE, FRAMES);

    // The decoder on its own: index, timestamps and exact seeks on each tier.
    let mut decoder = FileVariantDecoder::new(DecodeLimits::standard_4k());
    assert_eq!(
        decoder.registry().restricted_to(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    for (file, size) in [(&proxy, PROXY), (&full, FULL)] {
        let variant = decoder.open(&file.path, spec(size)).expect("bind file");
        assert_eq!(
            variant,
            AssetMediaVariant {
                media_id: variant.media_id,
                frame_count: u64::from(FRAMES),
                fps: FPS,
                width: size.0,
                height: size.1,
            }
        );
        assert_eq!(decoder.path(variant.media_id), Some(file.path.as_path()));
        // Matroska stores millisecond timestamps, so 30 fps frames land 33 or
        // 34 ms apart and the index keeps the container's rounded values.
        let pts = decoder.frame_pts(variant.media_id).unwrap();
        assert_eq!(pts, [0, 33, 67, 100, 133, 167, 200, 233]);
        assert!(pts.windows(2).all(|d| matches!(d[1] - d[0], 33 | 34)));
        // Jumps are exact seeks; 0 -> 1 is a sequential read.
        for frame in [0, 6, 2, 7, 0, 1] {
            let rgba = decoder
                .decode_frame(&variant, frame, size.0, size.1)
                .expect("decode frame");
            assert_picture(&rgba, size, file, frame, &format!("{size:?} seek {frame}"));
        }
        let err = decoder
            .decode_frame(&variant, u64::from(FRAMES), size.0, size.1)
            .unwrap_err();
        assert_eq!(
            err,
            FileVariantError::OutOfRange {
                media_id: variant.media_id,
                frame: u64::from(FRAMES),
                frame_count: u64::from(FRAMES),
            }
        );
        // The reader is still usable after the refused request.
        let rgba = decoder.decode_frame(&variant, 7, size.0, size.1).unwrap();
        assert_picture(&rgba, size, file, 7, "after out of range");
    }
    assert_eq!(decoder.len(), 2);

    // Through the relinking registry and the bounded streaming preview.
    let tl = edit();
    let mut preview = preview(&tl);
    assert_eq!(
        preview.source_mut().missing(ResolutionTier::Proxy720p),
        vec![ASSET]
    );
    let r = preview
        .relink_file(ASSET, ResolutionTier::Proxy720p, &proxy.path)
        .unwrap();
    assert_eq!((r.previous, r.revision), (None, 1));
    preview
        .relink_file(ASSET, ResolutionTier::Full4K, &full.path)
        .unwrap();
    assert!(
        preview
            .source_mut()
            .missing(ResolutionTier::Full4K)
            .is_empty()
    );

    // Scrub 0, 6, 2, 7, 0 on each tier in timeline frames. A single clip
    // with source offset 0 makes timeline frame == source frame.
    let mut flat = NleTimeline::new(TPS, u64::from(FPS), 2, 8);
    let v = flat.add_track("V1").unwrap();
    let total = u64::from(FRAMES) * STEP;
    flat.add_clip(v, ASSET, 0, total, 0, total).unwrap();
    for (tier, file, size) in [
        (ResolutionTier::Proxy720p, &proxy, PROXY),
        (ResolutionTier::Full4K, &full, FULL),
    ] {
        for frame in [0, 6, 2, 7, 0] {
            let shown = preview.seek_frame(&flat, frame, tier).unwrap();
            assert_eq!(shown.sample.source_frame, frame);
            assert_eq!((shown.width, shown.height), size);
            assert_picture(
                &shown.rgba,
                size,
                file,
                frame,
                &format!("{tier:?} scrub {frame}"),
            );
        }
    }
    let stats = preview.stats();
    assert!(stats.peak_bytes <= BUDGET);

    // The offset edit renders the right source frames at both tiers.
    let proxy_out = render(&mut preview, &tl, ResolutionTier::Proxy720p);
    check_render(&proxy_out, PROXY, &proxy, "proxy render");
    let full_out = render(&mut preview, &tl, ResolutionTier::Full4K);
    check_render(&full_out, FULL, &full, "full render");
}

#[test]
fn relinks_a_warmed_proxy_to_a_new_file_within_the_cache_budget() {
    let dir = TempDir::new("relink");
    let proxy = write_mkv(&dir.file("proxy.mkv"), PROXY, PROXY_BASE, FRAMES);
    let full = write_mkv(&dir.file("full.mkv"), FULL, FULL_BASE, FRAMES);
    let regenerated = write_mkv(&dir.file("proxy_v2.mkv"), PROXY, RELINK_BASE, FRAMES);

    let tl = edit();
    let mut preview = preview(&tl);
    preview
        .relink_file(ASSET, ResolutionTier::Proxy720p, &proxy.path)
        .unwrap();
    preview
        .relink_file(ASSET, ResolutionTier::Full4K, &full.path)
        .unwrap();
    let old = preview
        .source_mut()
        .variant(ASSET, ResolutionTier::Proxy720p)
        .unwrap();

    // Warm both tiers. Six full pictures cannot fit next to six proxies in a
    // two-full-picture budget, so the cache must evict.
    let before = preview.stats();
    let warm_proxy = render(&mut preview, &tl, ResolutionTier::Proxy720p);
    check_render(&warm_proxy, PROXY, &proxy, "warm proxy");
    let full_before = render(&mut preview, &tl, ResolutionTier::Full4K);
    check_render(&full_before, FULL, &full, "full before relink");
    let warmed = preview.stats();
    assert!(
        warmed.evictions > before.evictions,
        "the budget forced evictions"
    );
    assert!(warmed.peak_bytes <= BUDGET);
    // Re-render the proxy so its pictures are resident when the relink lands.
    render(&mut preview, &tl, ResolutionTier::Proxy720p);
    let cached = preview.cache().len();
    assert!(cached > 0);

    let report = preview
        .relink_file(ASSET, ResolutionTier::Proxy720p, &regenerated.path)
        .unwrap();
    assert_eq!(report.previous, Some(old));
    assert_eq!(report.revision, 3);
    assert!(report.invalidated_frames > 0);
    assert_eq!(report.invalidated_frames, cached);
    assert!(preview.cache().is_empty());
    let new = preview
        .source_mut()
        .variant(ASSET, ResolutionTier::Proxy720p)
        .unwrap();
    assert_ne!(new.media_id, old.media_id, "a fresh media ID is published");
    let decoder = preview.source_mut().decoder_mut();
    assert_eq!(
        decoder.path(old.media_id),
        None,
        "the old proxy file is closed"
    );
    assert_eq!(decoder.path(new.media_id), Some(regenerated.path.as_path()));
    assert_eq!(decoder.len(), 2);

    // The proxy now shows the regenerated file; full media is unchanged.
    let misses = preview.stats().misses;
    let revised = render(&mut preview, &tl, ResolutionTier::Proxy720p);
    check_render(&revised, PROXY, &regenerated, "relinked proxy");
    assert_eq!(
        preview.stats().misses,
        misses + EDIT_SOURCE.len() as u64,
        "every relinked proxy picture is decoded afresh"
    );
    let full_after = render(&mut preview, &tl, ResolutionTier::Full4K);
    check_render(&full_after, FULL, &full, "full after relink");
    assert!(
        full_after.pixels == full_before.pixels,
        "full content stable"
    );
    let end = preview.stats();
    assert!(end.peak_bytes <= BUDGET);
    assert!(end.resident_bytes <= BUDGET);
    assert!(end.evictions > warmed.evictions);
}

/// Relinking `path` must fail with an error matching `check` and leave the
/// good proxy binding, its revision, the open files and the pictures intact.
fn refuse(
    preview: &mut FilePreview,
    good: &Written,
    path: &Path,
    what: &str,
    check: impl Fn(&FileVariantError) -> bool,
) {
    let tier = ResolutionTier::Proxy720p;
    let variant = preview.source_mut().variant(ASSET, tier).unwrap();
    let revision = preview.source_mut().revision(ASSET);
    let open = preview.source_mut().decoder_mut().len();
    let err = preview.relink_file(ASSET, tier, path).unwrap_err();
    assert!(check(&err), "{what}: unexpected error {err:?}");
    let registry = preview.source_mut();
    assert_eq!(
        registry.variant(ASSET, tier),
        Some(variant),
        "{what}: binding kept"
    );
    assert_eq!(registry.revision(ASSET), revision, "{what}: revision kept");
    assert_eq!(
        registry.decoder_mut().len(),
        open,
        "{what}: no file left open"
    );
    let rgba = registry
        .decode_tier(ASSET, tier, 5, PROXY.0, PROXY.1)
        .unwrap_or_else(|e| panic!("{what}: good binding broken: {e}"));
    assert_picture(&rgba, PROXY, good, 5, what);
}

#[test]
fn bad_files_and_frames_fail_without_replacing_a_good_binding() {
    let dir = TempDir::new("refuse");
    let good = write_mkv(&dir.file("proxy.mkv"), PROXY, PROXY_BASE, FRAMES);
    let tl = edit();
    let mut preview = preview(&tl);
    preview
        .relink_file(ASSET, ResolutionTier::Proxy720p, &good.path)
        .unwrap();
    let shown = preview
        .seek_frame(&tl, 0, ResolutionTier::Proxy720p)
        .unwrap();
    assert_picture(&shown.rgba, PROXY, &good, 3, "before refusals");

    // Wrong frame counts, short and long.
    let short = write_mkv(&dir.file("short.mkv"), PROXY, 200, FRAMES - 1);
    refuse(&mut preview, &good, &short.path, "short", |e| {
        *e == FileVariantError::FrameCount {
            expected: 8,
            found: 7,
        }
    });
    let long = write_mkv(&dir.file("long.mkv"), PROXY, 200, FRAMES + 1);
    refuse(&mut preview, &good, &long.path, "long", |e| {
        *e == FileVariantError::FrameCount {
            expected: 8,
            found: 9,
        }
    });

    // Wrong size: full-resolution media offered as the proxy, and a proxy of
    // another aspect ratio.
    let big = write_mkv(&dir.file("big.mkv"), FULL, 200, FRAMES);
    refuse(&mut preview, &good, &big.path, "full-size proxy", |e| {
        matches!(
            e,
            FileVariantError::Dimensions {
                expected: (320, 180),
                found: (640, 360),
                ..
            }
        )
    });
    let square = write_mkv(&dir.file("square.mkv"), (320, 320), 200, FRAMES);
    refuse(&mut preview, &good, &square.path, "square", |e| {
        matches!(
            e,
            FileVariantError::Dimensions {
                found: (320, 320),
                ..
            }
        )
    });

    // Wrong cadence: a skipped frame at 30 fps, and 25 fps footage.
    let gap: Vec<i64> = vec![0, 1, 2, 3, 5, 6, 7, 8];
    let skipped = write_mkv_with(
        &dir.file("skipped.mkv"),
        PROXY,
        200,
        FPS as i32,
        &gap,
        bt709_limited(),
    );
    refuse(
        &mut preview,
        &good,
        &skipped.path,
        "skipped frame",
        |e| matches!(e, FileVariantError::Cadence(why) if why.contains("frame 4")),
    );
    let pal: Vec<i64> = (0..i64::from(FRAMES)).collect();
    let slow = write_mkv_with(
        &dir.file("25fps.mkv"),
        PROXY,
        200,
        25,
        &pal,
        bt709_limited(),
    );
    refuse(
        &mut preview,
        &good,
        &slow.path,
        "25 fps",
        |e| matches!(e, FileVariantError::Cadence(why) if why.contains("frame 1")),
    );

    // Truncation: the first 60% of a good file.
    let bytes = std::fs::read(&good.path).unwrap();
    let cut = dir.file("truncated.mkv");
    std::fs::write(&cut, &bytes[..bytes.len() * 6 / 10]).unwrap();
    refuse(&mut preview, &good, &cut, "truncated", |e| {
        matches!(
            e,
            FileVariantError::Decode(_) | FileVariantError::FrameCount { expected: 8, .. }
        )
    });
    refuse(
        &mut preview,
        &good,
        &dir.file("missing.mkv"),
        "missing",
        |e| matches!(e, FileVariantError::Decode(_)),
    );

    // Colorimetry other than BT.709 limited range.
    let full_range = write_mkv_with(
        &dir.file("full_range.mkv"),
        PROXY,
        200,
        FPS as i32,
        &pal,
        ColorMetadata {
            full_range: Some(true),
            ..bt709_limited()
        },
    );
    refuse(&mut preview, &good, &full_range.path, "full range", |e| {
        matches!(e, FileVariantError::Unsupported(_))
    });
    let bt601 = write_mkv_with(
        &dir.file("bt601.mkv"),
        PROXY,
        200,
        FPS as i32,
        &pal,
        ColorMetadata {
            matrix: Some(6),
            ..bt709_limited()
        },
    );
    refuse(
        &mut preview,
        &good,
        &bt601.path,
        "BT.601 matrix",
        |e| matches!(e, FileVariantError::Unsupported(why) if why.contains("matrix")),
    );

    // A file the registry refuses after validation (unknown asset) is closed.
    let other = write_mkv(&dir.file("other.mkv"), PROXY, 300, FRAMES);
    let open = preview.source_mut().decoder_mut().len();
    let err = preview
        .relink_file(99, ResolutionTier::Proxy720p, &other.path)
        .unwrap_err();
    assert_eq!(err, FileVariantError::Relink(RelinkError::UnknownAsset(99)));
    assert_eq!(preview.source_mut().decoder_mut().len(), open);

    // Out-of-range frames fail at the registry and at the decoder.
    let variant = preview
        .source_mut()
        .variant(ASSET, ResolutionTier::Proxy720p)
        .unwrap();
    let registry = preview.source_mut();
    assert!(
        registry
            .decode_tier(ASSET, ResolutionTier::Proxy720p, 8, PROXY.0, PROXY.1)
            .is_err()
    );
    let decoder = registry.decoder_mut();
    assert!(matches!(
        decoder.decode_frame(&variant, 8, PROXY.0, PROXY.1),
        Err(FileVariantError::OutOfRange { frame: 8, .. })
    ));
    assert!(matches!(
        decoder.decode_frame(&variant, u64::MAX, PROXY.0, PROXY.1),
        Err(FileVariantError::OutOfRange { .. })
    ));
    // A request at another size or for an unbound ID is refused too.
    assert!(matches!(
        decoder.decode_frame(&variant, 0, FULL.0, FULL.1),
        Err(FileVariantError::Dimensions { .. })
    ));
    let stale = AssetMediaVariant {
        media_id: 12_345,
        ..variant
    };
    assert_eq!(
        decoder.decode_frame(&stale, 0, PROXY.0, PROXY.1),
        Err(FileVariantError::UnknownMedia(12_345))
    );

    // After every refusal the edit still renders from the good file.
    let out = render(&mut preview, &tl, ResolutionTier::Proxy720p);
    check_render(&out, PROXY, &good, "after refusals");
    assert_eq!(preview.source_mut().revision(ASSET), Some(1));
}

/// Decodes `frames` of `variant` in order (every jump is a seek that reopens
/// the container) and checks each against `file`.
fn assert_decodes(
    decoder: &mut FileVariantDecoder,
    variant: &AssetMediaVariant,
    file: &Written,
    frames: &[u64],
    what: &str,
) {
    for &frame in frames {
        let rgba = decoder
            .decode_frame(variant, frame, PROXY.0, PROXY.1)
            .unwrap_or_else(|e| panic!("{what}: frame {frame}: {e}"));
        assert_picture(&rgba, PROXY, file, frame, &format!("{what} frame {frame}"));
    }
}

#[test]
fn path_indirection_is_refused_and_a_bound_file_survives_path_replacement() {
    let dir = TempDir::new("pin");
    let good = write_mkv(&dir.file("proxy.mkv"), PROXY, PROXY_BASE, FRAMES);
    let other = write_mkv(&dir.file("other.mkv"), PROXY, 300, FRAMES);
    let untrusted = |e: &FileVariantError| matches!(e, FileVariantError::UntrustedPath(_));

    let tl = edit();
    let mut preview = preview(&tl);
    preview
        .relink_file(ASSET, ResolutionTier::Proxy720p, &good.path)
        .unwrap();

    // `..` and a directory are refused before anything is opened.
    std::fs::create_dir_all(dir.file("sub")).unwrap();
    let dotdot = dir.path.join("sub").join("..").join("other.mkv");
    refuse(&mut preview, &good, &dotdot, "`..` component", untrusted);
    refuse(
        &mut preview,
        &good,
        &dir.file("sub"),
        "directory",
        untrusted,
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        // A symbolic link to a valid file, and a valid file reached through a
        // symbolically linked directory.
        let link = dir.file("link.mkv");
        symlink(&other.path, &link).unwrap();
        refuse(&mut preview, &good, &link, "file symlink", untrusted);
        std::fs::create_dir_all(dir.file("real")).unwrap();
        std::fs::copy(&other.path, dir.path.join("real").join("clip.mkv")).unwrap();
        // The same file through the real directory is accepted.
        let mut decoder = FileVariantDecoder::new(DecodeLimits::standard_4k());
        let direct = decoder
            .open(&dir.path.join("real").join("clip.mkv"), spec(PROXY))
            .expect("real directory");
        assert_decodes(&mut decoder, &direct, &other, &[0, 5], "real directory");
        symlink(dir.file("real"), dir.file("alias")).unwrap();
        let via_alias = dir.path.join("alias").join("clip.mkv");
        refuse(
            &mut preview,
            &good,
            &via_alias,
            "directory symlink",
            untrusted,
        );
        assert!(matches!(
            decoder.open(&via_alias, spec(PROXY)),
            Err(FileVariantError::UntrustedPath(why)) if why.contains("alias")
        ));
        assert_eq!(decoder.len(), 1, "nothing bound through a symlink");
    }

    // Bind a copy of `good`, then replace that path on disk. Later seeks must
    // still read the validated file. (The unit test
    // `rewind_after_path_replacement_reopens_the_pinned_file` covers the
    // reopen that follows validation.)
    let bound_path = dir.file("bound.mkv");
    std::fs::copy(&good.path, &bound_path).unwrap();
    let mut decoder = FileVariantDecoder::new(DecodeLimits::standard_4k());
    let bound = decoder.open(&bound_path, spec(PROXY)).unwrap();
    assert_decodes(&mut decoder, &bound, &good, &[0, 1], "before replacement");

    let replaced = std::fs::rename(&other.path, &bound_path);
    #[cfg(windows)]
    assert!(replaced.is_err(), "a bound file cannot be replaced");
    #[cfg(unix)]
    {
        replaced.expect("rename over the bound path");
        assert_decodes(
            &mut decoder,
            &bound,
            &good,
            &[6, 2, 7, 0, 3],
            "after rename over the path",
        );
        // Now make the path a symbolic link to yet another file.
        let third = write_mkv(&dir.file("third.mkv"), PROXY, 400, FRAMES);
        std::fs::remove_file(&bound_path).unwrap();
        std::os::unix::fs::symlink(&third.path, &bound_path).unwrap();
        assert_decodes(
            &mut decoder,
            &bound,
            &good,
            &[5, 1, 4],
            "after the path became a symlink",
        );
        assert_eq!(decoder.path(bound.media_id), Some(bound_path.as_path()));
        // A fresh open of the replaced path is refused.
        assert!(matches!(
            decoder.open(&bound_path, spec(PROXY)),
            Err(FileVariantError::UntrustedPath(_))
        ));
    }
}

#[test]
fn every_frame_interval_must_be_a_rounded_frame_period() {
    let dir = TempDir::new("interval");
    let good = write_mkv(&dir.file("proxy.mkv"), PROXY, PROXY_BASE, FRAMES);
    let tl = edit();
    let mut preview = preview(&tl);
    preview
        .relink_file(ASSET, ResolutionTier::Proxy720p, &good.path)
        .unwrap();
    let ms = |name: &str, pts: &[i64]| {
        write_mkv_with(&dir.file(name), PROXY, 200, 1000, pts, bt709_limited())
    };

    // Every timestamp is within one millisecond of i * 33.3 ms, but frame 2
    // comes only 32 ms after frame 1.
    let jitter = ms("jitter.mkv", &[0, 34, 66, 100, 133, 167, 200, 233]);
    refuse(
        &mut preview,
        &good,
        &jitter.path,
        "32 ms interval",
        |e| matches!(e, FileVariantError::Cadence(why) if why.contains("frame 2 is 32 ticks after frame 1")),
    );
    // Every interval is a valid 34 ms, but the clock drifts by frame 2.
    let drift = ms("drift.mkv", &[0, 34, 68, 102, 136, 170, 204, 238]);
    refuse(
        &mut preview,
        &good,
        &drift.path,
        "drift",
        |e| matches!(e, FileVariantError::Cadence(why) if why.contains("frame 2 at pts 68")),
    );

    // Rounding every timestamp down is as valid as rounding to nearest.
    let floor = [0, 33, 66, 100, 133, 166, 200, 233];
    let floored = ms("floor.mkv", &floor);
    preview
        .relink_file(ASSET, ResolutionTier::Proxy720p, &floored.path)
        .expect("floor-rounded timestamps");
    let variant = preview
        .source_mut()
        .variant(ASSET, ResolutionTier::Proxy720p)
        .unwrap();
    let decoder = preview.source_mut().decoder_mut();
    assert_eq!(decoder.frame_pts(variant.media_id).unwrap(), floor);
    assert_decodes(decoder, &variant, &floored, &[0, 7, 2, 3], "floor-rounded");
}

#[test]
fn relinking_keeps_a_published_file_that_another_asset_still_shares() {
    const SHARER: u32 = 8;
    let dir = TempDir::new("shared");
    let proxy = write_mkv(&dir.file("proxy.mkv"), PROXY, PROXY_BASE, FRAMES);
    let regenerated = write_mkv(&dir.file("proxy_v2.mkv"), PROXY, RELINK_BASE, FRAMES);
    let other = write_mkv(&dir.file("other.mkv"), PROXY, 300, FRAMES);
    let tier = ResolutionTier::Proxy720p;
    let tl = edit();
    let mut preview = preview(&tl);
    preview
        .source_mut()
        .declare_asset(SHARER, u64::from(FRAMES))
        .unwrap();

    preview.relink_file(ASSET, tier, &proxy.path).unwrap();
    let shared = preview.source_mut().variant(ASSET, tier).unwrap();
    preview.relink_tier(SHARER, tier, shared).unwrap();
    assert!(preview.source_mut().binds_media(shared.media_id));

    // Relink the first asset: the shared file stays open for the second.
    let report = preview.relink_file(ASSET, tier, &regenerated.path).unwrap();
    assert_eq!(report.previous, Some(shared));
    let fresh = preview.source_mut().variant(ASSET, tier).unwrap();
    let registry = preview.source_mut();
    assert_eq!(registry.variant(SHARER, tier), Some(shared));
    assert_eq!(
        registry.decoder_mut().path(shared.media_id),
        Some(proxy.path.as_path()),
        "a file still bound elsewhere stays open"
    );
    assert_eq!(registry.decoder_mut().len(), 2);
    for frame in [5, 0, 7] {
        let rgba = registry
            .decode_tier(SHARER, tier, frame, PROXY.0, PROXY.1)
            .unwrap_or_else(|e| panic!("shared binding broken: {e}"));
        assert_picture(&rgba, PROXY, &proxy, frame, "sharer");
        let rgba = registry
            .decode_tier(ASSET, tier, frame, PROXY.0, PROXY.1)
            .unwrap();
        assert_picture(&rgba, PROXY, &regenerated, frame, "relinked asset");
    }

    // Relinking its last holder closes it.
    preview.relink_file(SHARER, tier, &other.path).unwrap();
    let theirs = preview.source_mut().variant(SHARER, tier).unwrap();
    let registry = preview.source_mut();
    assert!(!registry.binds_media(shared.media_id));
    assert_eq!(registry.decoder_mut().path(shared.media_id), None);
    assert_eq!(registry.decoder_mut().len(), 2);

    // A published file whose last binding is replaced through relink_tier is
    // closed by the next relink_file, while the file now shared stays open.
    preview.relink_tier(SHARER, tier, fresh).unwrap();
    assert_eq!(preview.source_mut().decoder_mut().len(), 2);
    preview.relink_file(ASSET, tier, &other.path).unwrap();
    let registry = preview.source_mut();
    assert_eq!(registry.decoder_mut().path(theirs.media_id), None);
    assert_eq!(
        registry.decoder_mut().path(fresh.media_id),
        Some(regenerated.path.as_path())
    );
    assert_eq!(registry.decoder_mut().len(), 2);
    let rgba = registry
        .decode_tier(SHARER, tier, 3, PROXY.0, PROXY.1)
        .unwrap();
    assert_picture(&rgba, PROXY, &regenerated, 3, "sharer after relink_tier");
    let rgba = registry
        .decode_tier(ASSET, tier, 3, PROXY.0, PROXY.1)
        .unwrap();
    assert_picture(&rgba, PROXY, &other, 3, "asset after final relink");
}

#[test]
fn a_validated_file_refused_at_publication_is_closed() {
    const OTHER_ASSET: u32 = 8;
    let dir = TempDir::new("publish");
    let file = write_mkv(&dir.file("proxy.mkv"), PROXY, PROXY_BASE, FRAMES);
    let tl = edit();
    let mut preview = preview(&tl);
    let registry = preview.source_mut();
    registry
        .declare_asset(OTHER_ASSET, u64::from(FRAMES))
        .unwrap();
    // Full media of a 4:3 aspect ratio, bound without any file behind it, so
    // a 16:9 proxy passes file validation and is then refused by relink_tier.
    let four_three = AssetMediaVariant {
        media_id: 9_999,
        frame_count: u64::from(FRAMES),
        fps: FPS,
        width: 480,
        height: 360,
    };
    let mut scratch = FrameCache::new(4, BUDGET).unwrap();
    registry
        .relink_tier(
            OTHER_ASSET,
            ResolutionTier::Full4K,
            four_three,
            &mut scratch,
        )
        .unwrap();
    let revision = registry.revision(OTHER_ASSET);
    assert!(registry.decoder_mut().is_empty());

    let err = preview
        .relink_file(OTHER_ASSET, ResolutionTier::Proxy720p, &file.path)
        .unwrap_err();
    assert_eq!(
        err,
        FileVariantError::Relink(RelinkError::InvalidDimensions(
            OTHER_ASSET,
            "proxy and full media differ in aspect ratio"
        ))
    );
    let registry = preview.source_mut();
    assert!(
        registry.decoder_mut().is_empty(),
        "the validated file is closed after the refusal"
    );
    assert_eq!(
        registry.variant(OTHER_ASSET, ResolutionTier::Proxy720p),
        None
    );
    assert_eq!(registry.revision(OTHER_ASSET), revision);

    // The same file then publishes for an asset without conflicting media and
    // gets ID 2, so the refused attempt did open the file and take ID 1.
    let report = preview
        .relink_file(ASSET, ResolutionTier::Proxy720p, &file.path)
        .unwrap();
    assert_eq!(report.revision, 1);
    let variant = preview
        .source_mut()
        .variant(ASSET, ResolutionTier::Proxy720p)
        .unwrap();
    assert_eq!(variant.media_id, 2);
    assert_eq!(preview.source_mut().decoder_mut().len(), 1);
}
