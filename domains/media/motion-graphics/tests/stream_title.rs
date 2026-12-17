//! Exercise a saved title on an actual file-backed edit, including a partial render.
use mediaio::{
    codec::{CodecBackendId, CodecRegistry, ColorMetadata, VideoCodec, VideoStreamConfig},
    limits::DecodeLimits,
    pattern::{generate_yuv420_frame, read_index},
    pipeline::MediaStreamWriter,
    png::{PngColorType, decode_png_raw, export_rgba_png_bytes},
    yuv::{YuvSpec, yuv420_to_rgba8},
};
use motion_graphics::title::{Title, TitleKey};
use nle::{
    FileVariantDecoder, FrameAudioSink, NleTimeline, ProxyAssetRegistry, RenderedFrame,
    ResolutionTier, StreamingPreview, StreamingRenderPipeline,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use timeline::time::{Rate, Time};

const FONT: &[u8] = include_bytes!("../../../../platform/text/tests/fonts/latin_bold.ttf");
const WIDTH: u32 = 320;
const HEIGHT: u32 = 180;
const BYTES: usize = (WIDTH * HEIGHT * 4) as usize;
const FPS: u32 = 30;
const TPS: u64 = 30_000;
const STEP: u64 = TPS / FPS as u64;
const SOURCES: [u32; 6] = [3, 4, 5, 6, 1, 2];

fn frame(i: i64) -> Time {
    Time::from_frames(i, Rate::new(i64::from(FPS), 1).unwrap()).unwrap()
}

fn retimed_title() -> Title {
    let keys = [(0, 0.), (4, 1.), (12, 1.), (16, 0.)]
        .into_iter()
        .map(|(i, amount)| TitleKey {
            tick: frame(i).0,
            amount,
        })
        .collect();
    let original = Title::new(FONT, "LUMEN", "FIELD NOTES", frame(2), keys).unwrap();
    let mut title = Title::load(&original.save().unwrap(), FONT).unwrap();
    assert_eq!(title.spec(), original.spec());
    title.retime(frame(0), frame(8)).unwrap();
    title
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_source(path: &Path) {
    let mut config = VideoStreamConfig::encode(VideoCodec::Ffv1, WIDTH, HEIGHT, FPS);
    config.color = Some(ColorMetadata {
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        full_range: Some(false),
    });
    let mut writer = MediaStreamWriter::create_with_registry(
        &CodecRegistry::royalty_free_only(),
        path,
        Some("matroska"),
        Some(&config),
        None,
    )
    .expect("open FFV1/Matroska writer");
    assert_eq!(
        writer.video_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    for i in 0..8 {
        writer
            .write_video_frame(&generate_yuv420_frame(WIDTH, HEIGHT, i))
            .unwrap();
    }
    assert_eq!(writer.video_frames_written(), 8);
    writer.finish().unwrap();
}

struct TitleSink<'a> {
    title: &'a Title,
    clock: u64,
    directory: PathBuf,
    scratch: Vec<u8>,
    sources: Vec<u64>,
}

impl FrameAudioSink for TitleSink<'_> {
    fn write_frame(&mut self, f: &RenderedFrame<'_>) -> Result<(), String> {
        assert_eq!(f.index, self.sources.len() as u64);
        self.sources.push(f.incoming.expect("no gaps").source_frame);
        self.scratch.copy_from_slice(f.rgba);
        self.title
            .paint_rgba8(f.tick, self.clock, f.width, f.height, &mut self.scratch)?;
        let png = export_rgba_png_bytes(f.width, f.height, &self.scratch)?;
        fs::write(self.directory.join(format!("{}.png", f.index)), png).map_err(|e| e.to_string())
    }
}

fn reopen(path: &Path) -> Vec<u8> {
    let png = decode_png_raw(&fs::read(path).unwrap(), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((png.width, png.height, png.bit_depth), (WIDTH, HEIGHT, 8));
    assert_eq!(png.color_type, PngColorType::Rgba);
    assert_eq!(png.data.len(), BYTES);
    png.data
}

// Independent straight-alpha reference using f64 weights in byte units.
fn over(fg: [u8; 4], bg: [u8; 4]) -> [u8; 4] {
    if fg[3] == 0 {
        return bg;
    }
    let front = f64::from(fg[3]);
    let back = f64::from(bg[3]) * (255. - front) / 255.;
    let alpha = front + back;
    let linear = |byte| {
        let v = f64::from(byte) / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let mut out = [0; 4];
    for i in 0..3 {
        let channel = (front * linear(fg[i]) + back * linear(bg[i])) / alpha;
        let encoded = if channel <= 0.0031308 {
            channel * 12.92
        } else {
            1.055 * channel.powf(1. / 2.4) - 0.055
        };
        out[i] = (255. * encoded).round() as u8;
    }
    out[3] = alpha.round() as u8;
    out
}

#[test]
fn full_and_partial_pngs_follow_absolute_time_across_the_cut() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("forge_stream_title_{}_{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = TempDir(dir);
    let path = dir.0.join("source.mkv");
    write_source(&path);

    let mut edit = NleTimeline::new(TPS, u64::from(FPS), 2, 8);
    let v = edit.add_track("V1").unwrap();
    edit.add_clip(v, 7, 0, 4 * STEP, 3 * STEP, 8 * STEP)
        .unwrap();
    edit.add_clip(v, 7, 4 * STEP, 2 * STEP, STEP, 8 * STEP)
        .unwrap();

    let decoder = FileVariantDecoder::with_registry(
        CodecRegistry::royalty_free_only(),
        DecodeLimits::standard_4k(),
    );
    assert_eq!(
        decoder.registry().restricted_to(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    let mut registry = ProxyAssetRegistry::new(decoder, FPS).unwrap();
    registry.declare_from_timeline(&edit).unwrap();
    let size = (WIDTH, HEIGHT);
    let mut preview = StreamingPreview::new(registry, FPS, size, size, 2 * BYTES).unwrap();
    let tier = ResolutionTier::Full4K;
    preview
        .relink_file(7, tier, &path)
        .expect("reopen eight FFV1 frames");

    let title = retimed_title();
    let mut render = |name: &str, pipeline: StreamingRenderPipeline, expected: &[u32]| {
        let directory = dir.0.join(name);
        fs::create_dir(&directory).unwrap();
        let mut sink = TitleSink {
            title: &title,
            clock: edit.state().ticks_per_sec,
            directory,
            scratch: vec![0; BYTES],
            sources: Vec::new(),
        };
        let report = pipeline
            .render(&edit, &mut preview, None, &mut sink)
            .unwrap();
        assert_eq!(report.frames, expected.len() as u64);
        assert_eq!(report.gap_frames, 0);
        assert_eq!(
            sink.sources,
            expected.iter().copied().map(u64::from).collect::<Vec<_>>()
        );
        sink.directory
    };
    let full = render("full", StreamingRenderPipeline::new(tier), &SOURCES);
    let part = render(
        "part",
        StreamingRenderPipeline::new(tier).with_range(1..5),
        &SOURCES[1..5],
    );

    for (i, source) in SOURCES.into_iter().enumerate() {
        let actual = reopen(&full.join(format!("{i}.png")));
        assert_eq!(read_index(&actual, WIDTH, HEIGHT).unwrap(), source);
        let planes = generate_yuv420_frame(WIDTH, HEIGHT, source);
        let bg = yuv420_to_rgba8(&planes, YuvSpec::BT709_LIMITED).unwrap();
        let fg = title.frame(frame(i as i64), WIDTH, HEIGHT).unwrap();
        let (bg, _) = bg.as_chunks::<4>();
        let (fg, _) = fg.as_chunks::<4>();
        for (j, pixel) in actual.as_chunks::<4>().0.iter().enumerate() {
            let expected = over(fg[j], bg[j]);
            assert_eq!(*pixel, expected, "frame {i}, pixel {j}");
        }
        if (1..5).contains(&i) {
            let partial = reopen(&part.join(format!("{}.png", i - 1)));
            assert!(partial == actual, "range render differs at edit frame {i}");
        }
    }
}

#[test]
fn fade_keeps_straight_ink_and_preserves_neighbors() {
    let title = retimed_title();
    let pixel = |x: usize, y: usize| y * WIDTH as usize + x;
    for (i, alpha) in [(0, 0), (1, 128), (2, 255), (8, 0)] {
        let mut rgba = vec![0; BYTES];
        title
            .paint_rgba8(i * STEP, TPS, WIDTH, HEIGHT, &mut rgba)
            .unwrap();
        assert!(rgba == title.frame(frame(i as i64), WIDTH, HEIGHT).unwrap());
        if alpha == 0 {
            assert!(rgba.iter().all(|&v| v == 0));
        } else {
            assert_eq!(rgba.as_chunks::<4>().0[pixel(22, 122)], [11, 27, 46, alpha]);
        }
    }

    // Same instant as frame one, with a numerator too large for u64 arithmetic.
    let tick = 1_u64 << 59;
    for bg in [[243, 74, 81, 0], [243, 74, 81, 96]] {
        let mut rgba = bg.repeat(BYTES / 4);
        title
            .paint_rgba8(tick, tick * 30, WIDTH, HEIGHT, &mut rgba)
            .unwrap();
        let (pixels, _) = rgba.as_chunks::<4>();
        assert_eq!(pixels[pixel(20, 122)], over([11, 27, 46, 128], bg));
        assert_eq!(pixels[pixel(19, 122)], bg);
        assert_eq!(pixels[pixel(196, 122)], bg);
        assert_eq!(pixels[pixel(22, 117)], bg);
        assert_eq!(pixels[pixel(22, 162)], bg);
    }
}

#[test]
fn invalid_frame_or_edit_time_leaves_all_bytes_unchanged() {
    let mut title = retimed_title();
    let before = [27, 76, 153, 88].repeat(BYTES / 4);
    let mut rgba = before.clone();
    for (tick, clock, len) in [
        (STEP, TPS, BYTES - 1),
        (STEP, 0, BYTES),
        (1, 11, BYTES),
        (u64::MAX, 1, BYTES),
    ] {
        assert!(
            title
                .paint_rgba8(tick, clock, WIDTH, HEIGHT, &mut rgba[..len])
                .is_err()
        );
        assert!(rgba == before);
    }
    assert!(
        title
            .paint_rgba8(STEP, TPS, u32::MAX, u32::MAX, &mut rgba)
            .is_err()
    );
    assert!(rgba == before);

    // A valid document can still fail to evaluate between its keys.
    title
        .script("set title.orbit \"2*sin(4*pi*t/duration)\"")
        .unwrap();
    assert!(
        title
            .paint_rgba8(STEP, TPS, WIDTH, HEIGHT, &mut rgba)
            .is_err()
    );
    assert!(rgba == before);
}
