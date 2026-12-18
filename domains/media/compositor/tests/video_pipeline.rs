use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use color::ocio::{OcioViewConfig, ViewTransform, WorkingSpace};
use color::{ColorPipeline, ColorPipelineSpec};
use compositor::{
    ChromaKeyParams, ColorWheelsGrade, CompGraph, CompOp, Homography, ImageRgba, MergeMode, NodeId,
    PlanarQuad, PlanarTrackBinding, PlanarTrackParams, VideoCompConfig, VideoCompError,
    VideoPlateBinding, decode_exr, encode_exr, render_video_comp,
};
use foundation::sha256::sha256_reader;
use mediaio::codec::{
    CodecBackendId, CodecRegistry, ColorMetadata, EncodedPacket, Rational, VideoCodec,
    VideoStreamConfig,
};
use mediaio::container::Muxer;
use mediaio::image::{ColorTag, Image, SampleFormat};
use mediaio::jpeg::{ChromaSubsampling, JpegEncodeOptions, encode_jpeg};
use mediaio::limits::DecodeLimits;
use mediaio::pipeline::{MediaStreamWriter, StreamReaderOptions, VideoStreamReader};
use mediaio::video::VideoFrame;
use mediaio::yuv::{YuvMatrix, YuvRange, YuvSpec, rgb_to_yuv_bt709_limited, yuv420_to_rgba8};

const WIDTH: u32 = 128;
const HEIGHT: u32 = 128;
const FPS: u32 = 24;
const CLIP_FRAMES: usize = 6;
const MAX_DIM: usize = 4096;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "forge-compositor-vp-{}-{}-{id}",
            std::process::id(),
            tag
        ));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn base_quad() -> PlanarQuad {
    PlanarQuad {
        corners: [[34.0, 34.0], [90.0, 34.0], [90.0, 90.0], [34.0, 90.0]],
    }
}

/// Smooth analytical projective trajectory (translation + tilt + perspective keystone)
/// across frames `0..CLIP_FRAMES`. Frame 0 is exact identity.
fn ground_truth_corners(frame_idx: usize) -> [[f64; 2]; 4] {
    let t = frame_idx as f64;
    let base = base_quad().corners;
    [
        [base[0][0] + 1.6 * t, base[0][1] - 0.6 * t],
        [base[1][0] + 1.8 * t, base[1][1] + 0.5 * t],
        [base[2][0] + 1.2 * t, base[2][1] + 0.9 * t],
        [base[3][0] + 0.9 * t, base[3][1] - 0.3 * t],
    ]
}

fn ground_truth_homography(frame_idx: usize) -> Homography {
    if frame_idx == 0 {
        return Homography::identity();
    }
    Homography::from_quad_correspondences(base_quad().corners, ground_truth_corners(frame_idx))
        .expect("ground-truth homography must be non-degenerate")
}

fn max_corner_error(a: &[[f64; 2]; 4], b: &[[f64; 2]; 4]) -> f64 {
    let mut max_err = 0.0_f64;
    for i in 0..4 {
        let dx = a[i][0] - b[i][0];
        let dy = a[i][1] - b[i][1];
        max_err = max_err.max((dx * dx + dy * dy).sqrt());
    }
    max_err
}

/// High-contrast multi-frequency linear texture with distinct spatial features so
/// 8-DOF planar homography tracking is well-conditioned across all frames.
fn synthetic_bg_texture(x: f64, y: f64) -> [f32; 4] {
    let cx = x - 62.0;
    let cy = y - 62.0;
    let env = (-(cx * cx + cy * cy) / (46.0 * 46.0)).exp();
    let w1 = (0.19 * cx + 0.07 * cy).cos() * (0.17 * cy - 0.05 * cx).sin();
    let w2 = 0.5 * (0.37 * cx - 0.13 * cy).sin() * (0.29 * cy + 0.11 * cx).cos();
    let blob1 = 0.42 * (-(((x - 46.0).powi(2) + (y - 50.0).powi(2)) / 36.0)).exp();
    let blob2 = -0.34 * (-(((x - 76.0).powi(2) + (y - 72.0).powi(2)) / 42.0)).exp();
    let blob3 = 0.28 * (-(((x - 74.0).powi(2) + (y - 44.0).powi(2)) / 28.0)).exp();
    let v = (0.36 + env * (0.28 * w1 + 0.18 * w2) + blob1 + blob2 + blob3).clamp(0.03, 0.92) as f32;
    [
        (v * 0.45 + 0.04).clamp(0.02, 0.95),
        (v * 0.65 + 0.06).clamp(0.02, 0.95),
        (v * 0.95 + 0.08).clamp(0.02, 0.95),
        1.0,
    ]
}

fn render_moving_bg_frame(width: usize, height: usize, frame_idx: usize) -> ImageRgba {
    let inv_h = ground_truth_homography(frame_idx)
        .inverse()
        .expect("invertible ground-truth homography");
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let p = if let Some([sx, sy]) = inv_h.transform_point(x as f64, y as f64) {
                synthetic_bg_texture(sx, sy)
            } else {
                [0.02, 0.02, 0.04, 1.0]
            };
            pixels.push(p);
        }
    }
    ImageRgba::from_pixels(width, height, MAX_DIM, pixels).expect("valid bg image")
}

/// Linear green-screen insert plate: screen green `[0.05, 0.85, 0.12]` everywhere
/// except a vivid warm-magenta/amber inset inside `[44..80, 44..80]` that varies
/// smoothly with `frame_idx`.
fn render_greenscreen_insert_frame(width: usize, height: usize, frame_idx: usize) -> ImageRgba {
    let screen = ChromaKeyParams::default().screen_rgb;
    let t = frame_idx as f32 / (CLIP_FRAMES.max(2) - 1) as f32;
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            if (44..80).contains(&x) && (44..80).contains(&y) {
                let u = (x - 44) as f32 / 35.0;
                let v = (y - 44) as f32 / 35.0;
                let r = (0.72 + 0.18 * u - 0.08 * t).clamp(0.05, 0.95);
                let g = (0.06 + 0.08 * v).clamp(0.02, 0.20);
                let b = (0.48 + 0.25 * (1.0 - v) + 0.12 * t).clamp(0.05, 0.95);
                pixels.push([r, g, b, 1.0]);
            } else {
                pixels.push([screen[0], screen[1], screen[2], 1.0]);
            }
        }
    }
    ImageRgba::from_pixels(width, height, MAX_DIM, pixels).expect("valid insert image")
}

fn render_exr_insert_image(width: usize, height: usize) -> ImageRgba {
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            if (44..80).contains(&x) && (44..80).contains(&y) {
                let u = (x - 44) as f32 / 35.0;
                let v = (y - 44) as f32 / 35.0;
                // Includes bright > 1.0 linear highlights so tone-mapped ColorPipeline differs clearly from default sRGB.
                pixels.push([1.45 + 0.4 * u, 0.32 + 0.25 * v, 0.18, 1.0]);
            } else {
                pixels.push([0.0, 0.0, 0.0, 0.0]);
            }
        }
    }
    ImageRgba::from_pixels(width, height, MAX_DIM, pixels).expect("valid exr insert image")
}

fn linear_image_to_srgb_rgba8(img: &ImageRgba) -> Vec<[u8; 4]> {
    img.pixels
        .iter()
        .map(|p| {
            [
                linear_to_srgb_u8(p[0]),
                linear_to_srgb_u8(p[1]),
                linear_to_srgb_u8(p[2]),
                (p[3].clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        })
        .collect()
}

fn rgba8_to_yuv420_frame(width: u32, height: u32, rgba: &[[u8; 4]], pts: i64) -> VideoFrame {
    let w = width as usize;
    let h = height as usize;
    assert_eq!(rgba.len(), w * h);
    let (cw_u32, ch_u32) = VideoFrame::chroma_dimensions(width, height);
    let cw = cw_u32 as usize;
    let ch = ch_u32 as usize;

    let mut y_plane = vec![0u8; w * h];
    let mut cb_full = vec![0u8; w * h];
    let mut cr_full = vec![0u8; w * h];
    for (idx, p) in rgba.iter().enumerate() {
        let (yv, cb, cr) = rgb_to_yuv_bt709_limited(p[0], p[1], p[2]);
        y_plane[idx] = yv;
        cb_full[idx] = cb;
        cr_full[idx] = cr;
    }

    let mut u_plane = vec![0u8; cw * ch];
    let mut v_plane = vec![0u8; cw * ch];
    for cy in 0..ch {
        let y0 = cy * 2;
        let y1 = (y0 + 1).min(h - 1);
        for cx in 0..cw {
            let x0 = cx * 2;
            let x1 = (x0 + 1).min(w - 1);
            let i00 = y0 * w + x0;
            let i01 = y0 * w + x1;
            let i10 = y1 * w + x0;
            let i11 = y1 * w + x1;
            let cb_sum = u32::from(cb_full[i00])
                + u32::from(cb_full[i01])
                + u32::from(cb_full[i10])
                + u32::from(cb_full[i11]);
            let cr_sum = u32::from(cr_full[i00])
                + u32::from(cr_full[i01])
                + u32::from(cr_full[i10])
                + u32::from(cr_full[i11]);
            u_plane[cy * cw + cx] = ((cb_sum + 2) / 4) as u8;
            v_plane[cy * cw + cx] = ((cr_sum + 2) / 4) as u8;
        }
    }

    VideoFrame {
        width,
        height,
        y: y_plane,
        u: u_plane,
        v: v_plane,
        pts,
    }
}

fn write_ffv1_plate_with_color(
    path: &Path,
    frames: &[ImageRgba],
    fps: u32,
    color: Option<ColorMetadata>,
) -> CodecBackendId {
    assert!(!frames.is_empty());
    let width = frames[0].width as u32;
    let height = frames[0].height as u32;
    let registry = CodecRegistry::royalty_free_only();
    let mut cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, width, height, fps);
    cfg.color = color;
    let mut writer = MediaStreamWriter::create_with_registry(
        &registry,
        path,
        Some("matroska"),
        Some(&cfg),
        None,
    )
    .expect("create FFV1 Matroska plate");
    let backend = writer
        .video_backend()
        .expect("video writer must report backend");
    assert_eq!(backend, CodecBackendId::FfmpegRoyaltyFree);
    for (i, img) in frames.iter().enumerate() {
        assert_eq!(img.width as u32, width);
        assert_eq!(img.height as u32, height);
        let rgba8 = linear_image_to_srgb_rgba8(img);
        let frame = rgba8_to_yuv420_frame(width, height, &rgba8, i as i64);
        writer
            .write_video_frame(&frame)
            .expect("write FFV1 plate frame");
    }
    writer.finish().expect("finish FFV1 plate");
    backend
}

fn write_ffv1_plate(path: &Path, frames: &[ImageRgba], fps: u32) -> CodecBackendId {
    write_ffv1_plate_with_color(path, frames, fps, None)
}

fn write_mjpeg_plate_any_dims(path: &Path, width: u32, height: u32, frame_count: usize, fps: u32) {
    let mut muxer = Muxer::create(path, Some("matroska")).expect("create Matroska muxer");
    let cfg = VideoStreamConfig::encode(VideoCodec::Mjpeg, width, height, fps);
    let stream = muxer
        .add_video_stream(&cfg, &[])
        .expect("add MJPEG video stream");
    muxer.start().expect("start Matroska muxer");
    let time_base = Rational::new(1, fps as i32);
    let rgb = vec![128u8; (width as usize) * (height as usize) * 3];
    let img = Image::new(width, height, 3, SampleFormat::U8, ColorTag::Srgb, rgb)
        .expect("valid RGB image");
    let jpeg = encode_jpeg(
        &img,
        JpegEncodeOptions {
            quality: 90,
            subsampling: ChromaSubsampling::Yuv420,
        },
    )
    .expect("encode odd-dimension MJPEG frame");
    for i in 0..frame_count {
        let pkt = EncodedPacket {
            data: &jpeg,
            pts: i as i64,
            dts: Some(i as i64),
            duration: Some(1),
            is_keyframe: true,
        };
        muxer
            .write_packet(stream, &pkt, time_base)
            .expect("write MJPEG packet");
    }
    muxer.finish().expect("finish MJPEG Matroska");
}

fn read_all_frames_royalty_free(path: &Path) -> (CodecBackendId, Vec<VideoFrame>) {
    let registry = CodecRegistry::royalty_free_only();
    let limits = DecodeLimits::standard_4k();
    let mut reader = VideoStreamReader::open_with_registry(
        &registry,
        path,
        &limits,
        StreamReaderOptions::default(),
    )
    .expect("reopen MKV with royalty-free registry");
    let backend = reader.backend();
    let mut frames = Vec::new();
    while let Some(frame) = reader.next_frame().expect("decode next MKV frame") {
        frames.push(frame.clone());
    }
    (backend, frames)
}

fn video_frame_to_linear_image(frame: &VideoFrame) -> ImageRgba {
    let rgba = yuv420_to_rgba8(frame, YuvSpec::BT709_LIMITED).expect("yuv420_to_rgba8");
    let (chunks, rem) = rgba.as_chunks::<4>();
    assert!(rem.is_empty());
    let pixels = chunks
        .iter()
        .map(|px| {
            [
                srgb_to_linear_f32(f32::from(px[0]) / 255.0),
                srgb_to_linear_f32(f32::from(px[1]) / 255.0),
                srgb_to_linear_f32(f32::from(px[2]) / 255.0),
                f32::from(px[3]) / 255.0,
            ]
        })
        .collect();
    ImageRgba::from_pixels(frame.width as usize, frame.height as usize, MAX_DIM, pixels)
        .expect("linear ImageRgba from decoded VideoFrame")
}

fn file_sha256(path: &Path) -> String {
    let mut f = File::open(path).expect("open output for sha256");
    let (_, hex) = sha256_reader(&mut f).expect("hash output file");
    hex
}

fn non_trivial_grade() -> ColorWheelsGrade {
    ColorWheelsGrade {
        lift: [0.01, 0.0, -0.005],
        gamma: [1.05, 1.0, 0.95],
        gain: [1.14, 1.02, 0.90],
        saturation: 1.15,
        exposure_stops: 0.15,
    }
}

struct ShotNodes {
    bg: NodeId,
    fg: NodeId,
    warp: NodeId,
    merge: NodeId,
    grade: NodeId,
}

fn build_shot_graph(
    width: usize,
    height: usize,
    grade: ColorWheelsGrade,
) -> (CompGraph, ShotNodes) {
    let placeholder = ImageRgba::filled(width, height, MAX_DIM, [0.0, 0.0, 0.0, 1.0]).unwrap();
    let mut g = CompGraph::new(16);
    let bg = g.add_node(CompOp::Source(placeholder.clone())).unwrap();
    let fg = g.add_node(CompOp::Source(placeholder)).unwrap();
    let key = g
        .add_node(CompOp::ChromaKey {
            input: fg,
            params: ChromaKeyParams::default(),
        })
        .unwrap();
    let warp = g
        .add_node(CompOp::PlanarWarp {
            input: key,
            homography: Homography::identity(),
        })
        .unwrap();
    let merge = g
        .add_node(CompOp::Merge {
            bg,
            fg: warp,
            mode: MergeMode::Over,
            mix: 1.0,
        })
        .unwrap();
    let grade_node = g
        .add_node(CompOp::ColorGrade {
            input: merge,
            grade,
        })
        .unwrap();
    (
        g,
        ShotNodes {
            bg,
            fg,
            warp,
            merge,
            grade: grade_node,
        },
    )
}

fn dir_entry_count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .expect("read directory")
        .collect::<Result<Vec<_>, _>>()
        .expect("dir entries")
        .len()
}

fn max_rgba_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| x.abs_diff(y))
        .max()
        .unwrap_or(0)
}

fn mean_rgb_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let (ca, ra) = a.as_chunks::<4>();
    let (cb, rb) = b.as_chunks::<4>();
    assert!(ra.is_empty() && rb.is_empty());
    let mut sum = 0u64;
    let mut count = 0u64;
    for (pa, pb) in ca.iter().zip(cb.iter()) {
        for c in 0..3 {
            sum += u64::from(pa[c].abs_diff(pb[c]));
            count += 1;
        }
    }
    sum as f64 / count.max(1) as f64
}

#[test]
fn full_clip_and_partial_range_chroma_key_track_warp_merge_grade_roundtrip() {
    let tmp = TempDir::new("e2e-full-partial");
    let bg_path = tmp.path().join("moving_bg.mkv");
    let fg_path = tmp.path().join("greenscreen_insert.mkv");

    let bg_frames: Vec<ImageRgba> = (0..CLIP_FRAMES)
        .map(|i| render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, i))
        .collect();
    let fg_frames: Vec<ImageRgba> = (0..CLIP_FRAMES)
        .map(|i| render_greenscreen_insert_frame(WIDTH as usize, HEIGHT as usize, i))
        .collect();

    write_ffv1_plate(&bg_path, &bg_frames, FPS);
    write_ffv1_plate(&fg_path, &fg_frames, FPS);

    // Pre-decode input plates independently for exact frame-by-frame CompGraph::eval oracle.
    let (bg_read_backend, decoded_bg_yuv) = read_all_frames_royalty_free(&bg_path);
    let (fg_read_backend, decoded_fg_yuv) = read_all_frames_royalty_free(&fg_path);
    assert_eq!(bg_read_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(fg_read_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(decoded_bg_yuv.len(), CLIP_FRAMES);
    assert_eq!(decoded_fg_yuv.len(), CLIP_FRAMES);

    let grade = non_trivial_grade();

    // --- 1. Full clip E2E render ---
    let full_out_dir = tmp.path().join("full_out");
    fs::create_dir_all(&full_out_dir).unwrap();
    let full_out_path = full_out_dir.join("comp_full.mkv");

    let (mut graph, nodes) = build_shot_graph(WIDTH as usize, HEIGHT as usize, grade);
    let orig_bg_op = graph.node(nodes.bg).unwrap().clone();
    let orig_fg_op = graph.node(nodes.fg).unwrap().clone();
    let orig_warp_op = graph.node(nodes.warp).unwrap().clone();

    let plates = vec![
        VideoPlateBinding::new(nodes.bg, &bg_path),
        VideoPlateBinding::new(nodes.fg, &fg_path),
    ];
    let tracks = vec![
        PlanarTrackBinding::new(nodes.bg, nodes.warp, base_quad())
            .with_params(PlanarTrackParams::default())
            .with_reference_frame(0),
    ];
    let full_cfg = VideoCompConfig::new(&full_out_path, DecodeLimits::standard_4k());

    let full_report = render_video_comp(&mut graph, nodes.grade, &plates, &tracks, &full_cfg)
        .expect("full render");

    // Bound Source and PlanarWarp ops must be restored immediately after render returns.
    assert_eq!(graph.node(nodes.bg), Some(&orig_bg_op));
    assert_eq!(graph.node(nodes.fg), Some(&orig_fg_op));
    assert_eq!(graph.node(nodes.warp), Some(&orig_warp_op));

    assert_eq!(full_report.frames_written, CLIP_FRAMES);
    assert_eq!((full_report.width, full_report.height), (WIDTH, HEIGHT));
    assert_eq!(full_report.fps, FPS);
    assert_eq!(
        full_report.output_backend,
        CodecBackendId::FfmpegRoyaltyFree
    );
    assert_eq!(
        full_report.input_backends.get(&nodes.bg),
        Some(&CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(
        full_report.input_backends.get(&nodes.fg),
        Some(&CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(full_report.output_sha256, file_sha256(&full_out_path));
    assert_eq!(
        dir_entry_count(&full_out_dir),
        1,
        "no sibling temp files may remain after full render"
    );

    // Verify planar tracking scores & corner accuracy < 1.5 px on every frame.
    assert_eq!(full_report.track_scores.len(), CLIP_FRAMES);
    for (t, score) in full_report.track_scores.iter().enumerate() {
        assert_eq!(score.warp_node, nodes.warp);
        assert_eq!(score.frame_index, t);
        assert!(score.ncc_score.is_finite() && score.ncc_score > 0.95);
        assert!(score.rmse.is_finite() && score.rmse < 0.05);
        if t == 0 {
            assert_eq!(score.iterations, 0);
            assert!((score.ncc_score - 1.0).abs() < 1e-12);
            assert!(score.rmse.abs() < 1e-12);
        }
        let err_px = max_corner_error(&score.corners, &ground_truth_corners(t));
        assert!(
            err_px < 1.5,
            "full-clip frame {t} tracking corner error {err_px:.4} px >= 1.5 px (tracked={:?}, truth={:?})",
            score.corners,
            ground_truth_corners(t)
        );
    }

    // Reopen full-clip MKV via royalty-free registry and verify exact pixel parity + non-triviality.
    let (reopen_backend, full_decoded_yuv) = read_all_frames_royalty_free(&full_out_path);
    assert_eq!(reopen_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(full_decoded_yuv.len(), CLIP_FRAMES);

    let (mut ref_graph, ref_nodes) = build_shot_graph(WIDTH as usize, HEIGHT as usize, grade);
    let (mut ungraded_graph, ungraded_nodes) =
        build_shot_graph(WIDTH as usize, HEIGHT as usize, ColorWheelsGrade::default());

    for t in 0..CLIP_FRAMES {
        let bg_lin = video_frame_to_linear_image(&decoded_bg_yuv[t]);
        let fg_lin = video_frame_to_linear_image(&decoded_fg_yuv[t]);
        let tracked_h = full_report.track_scores[t].homography;

        ref_graph
            .set_op(ref_nodes.bg, CompOp::Source(bg_lin.clone()))
            .unwrap();
        ref_graph
            .set_op(ref_nodes.fg, CompOp::Source(fg_lin.clone()))
            .unwrap();
        let key_input = match ref_graph.node(ref_nodes.warp).unwrap() {
            CompOp::PlanarWarp { input, .. } => *input,
            _ => unreachable!(),
        };
        ref_graph
            .set_op(
                ref_nodes.warp,
                CompOp::PlanarWarp {
                    input: key_input,
                    homography: tracked_h,
                },
            )
            .unwrap();
        let ref_eval = ref_graph.eval(ref_nodes.grade).unwrap();
        let ref_srgb8 = linear_image_to_srgb_rgba8(&ref_eval);
        let ref_yuv = rgba8_to_yuv420_frame(WIDTH, HEIGHT, &ref_srgb8, t as i64);
        let ref_roundtrip_rgba = yuv420_to_rgba8(&ref_yuv, YuvSpec::BT709_LIMITED).unwrap();
        let actual_rgba = yuv420_to_rgba8(&full_decoded_yuv[t], YuvSpec::BT709_LIMITED).unwrap();

        let max_diff = max_rgba_channel_diff(&actual_rgba, &ref_roundtrip_rgba);
        assert!(
            max_diff <= 2,
            "frame {t} output diverged from reference CompGraph::eval YUV420p roundtrip (max channel diff={max_diff})"
        );

        // Check direct sRGB8 vs decoded output mean error stays tight (proving correct sRGB transfer).
        let ref_flat_rgba: Vec<u8> = ref_srgb8.iter().flatten().copied().collect();
        let direct_mean = mean_rgb_diff(&actual_rgba, &ref_flat_rgba);
        assert!(
            direct_mean < 3.0,
            "frame {t} direct sRGB8 mean diff too high: {direct_mean:.3}"
        );

        // Non-triviality check 1: outer border (outside warped insert) must NOT be screen green;
        // it must match the graded background, proving ChromaKey removed the green screen.
        let corner_idx = (10 * WIDTH as usize + 10) * 4;
        let bg_r = actual_rgba[corner_idx];
        let bg_g = actual_rgba[corner_idx + 1];
        let bg_b = actual_rgba[corner_idx + 2];
        assert!(
            bg_b > bg_g || bg_g < 180,
            "frame {t} corner pixel ({bg_r},{bg_g},{bg_b}) looks like unkeyed green screen"
        );

        // Non-triviality check 2: center of the insert (62, 62) warped by H_true(t) must show
        // vivid red/magenta insert color (R >> G), proving ChromaKey + PlanarWarp + Merge ran.
        let [wx, wy] = ground_truth_homography(t)
            .transform_point(62.0, 62.0)
            .unwrap();
        let ix = (wx.round() as usize).clamp(0, WIDTH as usize - 1);
        let iy = (wy.round() as usize).clamp(0, HEIGHT as usize - 1);
        let center_idx = (iy * WIDTH as usize + ix) * 4;
        let ins_r = actual_rgba[center_idx];
        let ins_g = actual_rgba[center_idx + 1];
        assert!(
            ins_r > ins_g.saturating_add(90),
            "frame {t} warped insert center ({ix},{iy}) RGB=({ins_r},{ins_g},{}) missing keyed magenta/red foreground",
            actual_rgba[center_idx + 2]
        );

        // Non-triviality check 3: ColorGrade measurably changed the pixels relative to ungraded merge.
        ungraded_graph
            .set_op(ungraded_nodes.bg, CompOp::Source(bg_lin))
            .unwrap();
        ungraded_graph
            .set_op(ungraded_nodes.fg, CompOp::Source(fg_lin))
            .unwrap();
        let ug_key_input = match ungraded_graph.node(ungraded_nodes.warp).unwrap() {
            CompOp::PlanarWarp { input, .. } => *input,
            _ => unreachable!(),
        };
        ungraded_graph
            .set_op(
                ungraded_nodes.warp,
                CompOp::PlanarWarp {
                    input: ug_key_input,
                    homography: tracked_h,
                },
            )
            .unwrap();
        let ungraded_eval = ungraded_graph.eval(ungraded_nodes.merge).unwrap();
        let ungraded_srgb: Vec<u8> = linear_image_to_srgb_rgba8(&ungraded_eval)
            .into_iter()
            .flatten()
            .collect();
        let grade_delta = mean_rgb_diff(&actual_rgba, &ungraded_srgb);
        assert!(
            grade_delta > 8.0,
            "frame {t} ColorGrade delta too small ({grade_delta:.2}); grading may not have run"
        );
    }

    // Temporal motion check: frame 0 and frame 5 must differ substantially.
    let f0_rgba = yuv420_to_rgba8(&full_decoded_yuv[0], YuvSpec::BT709_LIMITED).unwrap();
    let f5_rgba =
        yuv420_to_rgba8(&full_decoded_yuv[CLIP_FRAMES - 1], YuvSpec::BT709_LIMITED).unwrap();
    assert!(
        mean_rgb_diff(&f0_rgba, &f5_rgba) > 10.0,
        "first and last rendered frames must reflect temporal motion"
    );

    // --- 2. Partial-range `1..5` E2E render on the SAME CompGraph (proving no double-warp) ---
    let part_out_dir = tmp.path().join("partial_out");
    fs::create_dir_all(&part_out_dir).unwrap();
    let part_out_path = part_out_dir.join("comp_partial_1_5.mkv");

    let mut part_cfg = VideoCompConfig::new(&part_out_path, DecodeLimits::standard_4k());
    part_cfg.frame_range = Some(1..5);

    let part_report = render_video_comp(&mut graph, nodes.grade, &plates, &tracks, &part_cfg)
        .expect("partial range 1..5 render on reused graph");

    assert_eq!(graph.node(nodes.bg), Some(&orig_bg_op));
    assert_eq!(graph.node(nodes.fg), Some(&orig_fg_op));
    assert_eq!(graph.node(nodes.warp), Some(&orig_warp_op));

    assert_eq!(part_report.frames_written, 4);
    assert_eq!((part_report.width, part_report.height), (WIDTH, HEIGHT));
    assert_eq!(part_report.fps, FPS);
    assert_eq!(
        part_report.output_backend,
        CodecBackendId::FfmpegRoyaltyFree
    );
    assert_eq!(
        part_report.input_backends.get(&nodes.bg),
        Some(&CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(
        part_report.input_backends.get(&nodes.fg),
        Some(&CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(part_report.output_sha256, file_sha256(&part_out_path));
    assert_eq!(dir_entry_count(&part_out_dir), 1);

    assert_eq!(part_report.track_scores.len(), 4);
    for (k, score) in part_report.track_scores.iter().enumerate() {
        let src_frame = k + 1;
        assert_eq!(score.warp_node, nodes.warp);
        assert_eq!(score.frame_index, src_frame);
        assert!(score.ncc_score.is_finite() && score.ncc_score > 0.95);
        assert!(score.rmse.is_finite() && score.rmse < 0.05);
        let err_px = max_corner_error(&score.corners, &ground_truth_corners(src_frame));
        assert!(
            err_px < 1.5,
            "partial-range frame {src_frame} tracking corner error {err_px:.4} px >= 1.5 px"
        );
    }

    let (part_reopen_backend, part_decoded_yuv) = read_all_frames_royalty_free(&part_out_path);
    assert_eq!(part_reopen_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(part_decoded_yuv.len(), 4);

    // Every partial-range frame `k` (source frame `k+1`) must match full-clip frame `k+1` bit-for-bit in YUV420p.
    for k in 0..4 {
        let full_frame = &full_decoded_yuv[k + 1];
        let part_frame = &part_decoded_yuv[k];
        assert_eq!(
            part_frame.y, full_frame.y,
            "partial frame {k} Y plane mismatch"
        );
        assert_eq!(
            part_frame.u, full_frame.u,
            "partial frame {k} U plane mismatch"
        );
        assert_eq!(
            part_frame.v, full_frame.v,
            "partial frame {k} V plane mismatch"
        );
    }
}

#[test]
fn exr_insert_with_color_pipeline_spec_and_planar_track() {
    let tmp = TempDir::new("exr-color-pipeline");
    let bg_path = tmp.path().join("moving_bg.mkv");
    let exr_path = tmp.path().join("insert_logo.exr");
    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let out_path = out_dir.join("exr_comp.mkv");

    let bg_frames: Vec<ImageRgba> = (0..CLIP_FRAMES)
        .map(|i| render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, i))
        .collect();
    write_ffv1_plate(&bg_path, &bg_frames, FPS);

    // Real float OpenEXR insert saved to disk and decoded back.
    let exr_src = render_exr_insert_image(WIDTH as usize, HEIGHT as usize);
    let exr_bytes = encode_exr(&exr_src).expect("encode float EXR insert");
    fs::write(&exr_path, &exr_bytes).expect("write EXR to disk");
    let exr_disk_bytes = fs::read(&exr_path).expect("read EXR from disk");
    let exr_img = decode_exr(&exr_disk_bytes).expect("decode EXR insert");
    assert_eq!(
        (exr_img.width, exr_img.height),
        (WIDTH as usize, HEIGHT as usize)
    );

    let placeholder = ImageRgba::filled(
        WIDTH as usize,
        HEIGHT as usize,
        MAX_DIM,
        [0.0, 0.0, 0.0, 1.0],
    )
    .unwrap();
    let mut graph = CompGraph::new(16);
    let bg = graph.add_node(CompOp::Source(placeholder)).unwrap();
    let fg_exr = graph.add_node(CompOp::Source(exr_img.clone())).unwrap();
    let warp = graph
        .add_node(CompOp::PlanarWarp {
            input: fg_exr,
            homography: Homography::identity(),
        })
        .unwrap();
    let merge = graph
        .add_node(CompOp::Merge {
            bg,
            fg: warp,
            mode: MergeMode::Over,
            mix: 1.0,
        })
        .unwrap();
    let grade = graph
        .add_node(CompOp::ColorGrade {
            input: merge,
            grade: ColorWheelsGrade {
                exposure_stops: 0.1,
                ..Default::default()
            },
        })
        .unwrap();

    let view_spec = ColorPipelineSpec::rust_view(OcioViewConfig {
        config_id: "gap9-pbr-neutral".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::KhronosPbrNeutral,
        exposure_stops: 0.35,
        look_lut: None,
    });
    let pipeline = ColorPipeline::from_spec(&view_spec).expect("compile ColorPipeline");

    let plates = vec![VideoPlateBinding::new(bg, &bg_path)];
    let tracks = vec![PlanarTrackBinding::new(bg, warp, base_quad())];
    let mut cfg = VideoCompConfig::new(&out_path, DecodeLimits::standard_4k());
    cfg.color_pipeline = Some(view_spec);

    let report = render_video_comp(&mut graph, grade, &plates, &tracks, &cfg)
        .expect("render EXR insert + ColorPipelineSpec");

    assert_eq!(report.frames_written, CLIP_FRAMES);
    assert_eq!(report.output_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(
        report.input_backends.get(&bg),
        Some(&CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(report.output_sha256, file_sha256(&out_path));
    assert_eq!(dir_entry_count(&out_dir), 1);

    let (_, decoded_bg_yuv) = read_all_frames_royalty_free(&bg_path);
    let (reopen_backend, decoded_out_yuv) = read_all_frames_royalty_free(&out_path);
    assert_eq!(reopen_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(decoded_out_yuv.len(), CLIP_FRAMES);

    let mut ref_graph = CompGraph::new(16);
    let r_bg = ref_graph
        .add_node(CompOp::Source(
            ImageRgba::filled(
                WIDTH as usize,
                HEIGHT as usize,
                MAX_DIM,
                [0.0, 0.0, 0.0, 1.0],
            )
            .unwrap(),
        ))
        .unwrap();
    let r_fg = ref_graph.add_node(CompOp::Source(exr_img)).unwrap();
    let r_warp = ref_graph
        .add_node(CompOp::PlanarWarp {
            input: r_fg,
            homography: Homography::identity(),
        })
        .unwrap();
    let r_merge = ref_graph
        .add_node(CompOp::Merge {
            bg: r_bg,
            fg: r_warp,
            mode: MergeMode::Over,
            mix: 1.0,
        })
        .unwrap();
    let r_grade = ref_graph
        .add_node(CompOp::ColorGrade {
            input: r_merge,
            grade: ColorWheelsGrade {
                exposure_stops: 0.1,
                ..Default::default()
            },
        })
        .unwrap();

    for t in 0..CLIP_FRAMES {
        let score = &report.track_scores[t];
        let err_px = max_corner_error(&score.corners, &ground_truth_corners(t));
        assert!(
            err_px < 1.5,
            "EXR pipeline frame {t} tracking error {err_px:.4} px >= 1.5 px"
        );

        let bg_lin = video_frame_to_linear_image(&decoded_bg_yuv[t]);
        ref_graph.set_op(r_bg, CompOp::Source(bg_lin)).unwrap();
        ref_graph
            .set_op(
                r_warp,
                CompOp::PlanarWarp {
                    input: r_fg,
                    homography: score.homography,
                },
            )
            .unwrap();
        let (_, _, ref_display_rgba8) = ref_graph
            .eval_to_display_rgba8(r_grade, &pipeline)
            .expect("reference eval_to_display_rgba8");
        let ref_yuv = rgba8_to_yuv420_frame(WIDTH, HEIGHT, &ref_display_rgba8, t as i64);
        let ref_rgba = yuv420_to_rgba8(&ref_yuv, YuvSpec::BT709_LIMITED).unwrap();
        let actual_rgba = yuv420_to_rgba8(&decoded_out_yuv[t], YuvSpec::BT709_LIMITED).unwrap();

        let max_diff = max_rgba_channel_diff(&actual_rgba, &ref_rgba);
        assert!(
            max_diff <= 2,
            "EXR + ColorPipeline frame {t} mismatch vs eval_to_display_rgba8 (max diff={max_diff})"
        );

        // Confirm ColorPipelineSpec actually ran and differs from plain default sRGB clamp on HDR EXR insert.
        let linear_eval = ref_graph.eval(r_grade).unwrap();
        let default_srgb_flat: Vec<u8> = linear_image_to_srgb_rgba8(&linear_eval)
            .into_iter()
            .flatten()
            .collect();
        assert!(
            mean_rgb_diff(&actual_rgba, &default_srgb_flat) > 5.0,
            "ColorPipelineSpec output must differ measurably from default sRGB transfer"
        );
    }
}

#[test]
fn rejects_invalid_node_bindings_and_track_bindings() {
    let tmp = TempDir::new("neg-bindings");
    let bg_path = tmp.path().join("bg.mkv");
    let frames = vec![
        render_moving_bg_frame(64, 64, 0),
        render_moving_bg_frame(64, 64, 1),
    ];
    write_ffv1_plate(&bg_path, &frames, FPS);

    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let dst = out_dir.join("should_not_exist.mkv");
    let cfg = VideoCompConfig::new(&dst, DecodeLimits::standard_4k());

    // 1. Non-source NodeId in VideoPlateBinding rejected.
    let (mut g, nodes) = build_shot_graph(64, 64, ColorWheelsGrade::default());
    let err = render_video_comp(
        &mut g,
        nodes.grade,
        &[VideoPlateBinding::new(nodes.grade, &bg_path)],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::InvalidNodeKind { node, .. } if node == nodes.grade),
        "expected InvalidNodeKind for non-source plate binding, got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 2. Missing NodeId in VideoPlateBinding rejected.
    let err = render_video_comp(
        &mut g,
        nodes.grade,
        &[VideoPlateBinding::new(9999, &bg_path)],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::MissingNode(9999)),
        "expected MissingNode(9999), got {err:?}"
    );
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 3. Duplicate VideoPlateBinding for the same NodeId rejected.
    let err = render_video_comp(
        &mut g,
        nodes.grade,
        &[
            VideoPlateBinding::new(nodes.bg, &bg_path),
            VideoPlateBinding::new(nodes.bg, &bg_path),
        ],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::DuplicateBinding(n) if n == nodes.bg),
        "expected DuplicateBinding, got {err:?}"
    );
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 4. PlanarTrackBinding with missing warp_node rejected.
    let err = render_video_comp(
        &mut g,
        nodes.grade,
        &[VideoPlateBinding::new(nodes.bg, &bg_path)],
        &[PlanarTrackBinding::new(nodes.bg, 8888, base_quad())],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::MissingNode(8888)),
        "expected MissingNode(8888) for track warp_node, got {err:?}"
    );
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 5. PlanarTrackBinding with non-PlanarWarp warp_node rejected.
    let err = render_video_comp(
        &mut g,
        nodes.grade,
        &[VideoPlateBinding::new(nodes.bg, &bg_path)],
        &[PlanarTrackBinding::new(nodes.bg, nodes.merge, base_quad())],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::InvalidNodeKind { node, .. } if node == nodes.merge),
        "expected InvalidNodeKind for non-PlanarWarp warp_node, got {err:?}"
    );
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 6. PlanarTrackBinding whose source_node is not bound to any VideoPlateBinding rejected.
    let err = render_video_comp(
        &mut g,
        nodes.grade,
        &[VideoPlateBinding::new(nodes.bg, &bg_path)],
        &[PlanarTrackBinding::new(nodes.fg, nodes.warp, base_quad())],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::UnboundTrackSource {
                warp_node,
                source_node
            } if warp_node == nodes.warp && source_node == nodes.fg
        ),
        "expected UnboundTrackSource, got {err:?}"
    );
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 7. reference_frame > frame_range.start rejected.
    let mut bad_ref_cfg = VideoCompConfig::new(&dst, DecodeLimits::standard_4k());
    bad_ref_cfg.frame_range = Some(0..2);
    let err = render_video_comp(
        &mut g,
        nodes.grade,
        &[VideoPlateBinding::new(nodes.bg, &bg_path)],
        &[PlanarTrackBinding::new(nodes.bg, nodes.warp, base_quad()).with_reference_frame(1)],
        &bad_ref_cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::InvalidConfig(_)),
        "expected InvalidConfig when reference_frame > range.start, got {err:?}"
    );
    assert_eq!(dir_entry_count(&out_dir), 0);
}

#[test]
fn rejects_odd_dimensions_mismatched_plates_and_unsupported_yuv() {
    let tmp = TempDir::new("neg-dims");
    let odd_w_path = tmp.path().join("odd_65x64.mkv");
    let odd_h_path = tmp.path().join("odd_64x65.mkv");
    let even_64_path = tmp.path().join("even_64x64.mkv");
    let even_96_path = tmp.path().join("even_96x96.mkv");

    // MJPEG-in-Matroska supports arbitrary odd dimensions on disk so VideoStreamReader opens
    // a real odd-dimension video plate and render_video_comp must reject it fail-closed.
    write_mjpeg_plate_any_dims(&odd_w_path, 65, 64, 2, FPS);
    write_mjpeg_plate_any_dims(&odd_h_path, 64, 65, 2, FPS);
    write_ffv1_plate(
        &even_64_path,
        &[
            render_moving_bg_frame(64, 64, 0),
            render_moving_bg_frame(64, 64, 1),
        ],
        FPS,
    );
    write_ffv1_plate(
        &even_96_path,
        &[
            render_moving_bg_frame(96, 96, 0),
            render_moving_bg_frame(96, 96, 1),
        ],
        FPS,
    );

    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let dst = out_dir.join("out.mkv");
    let cfg = VideoCompConfig::new(&dst, DecodeLimits::standard_4k());

    // 1a. Odd width (65x64) rejected.
    let (mut g_odd, nodes_odd) = build_shot_graph(64, 64, ColorWheelsGrade::default());
    let err = render_video_comp(
        &mut g_odd,
        nodes_odd.bg,
        &[VideoPlateBinding::new(nodes_odd.bg, &odd_w_path)],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::InvalidDimensions {
                width: 65,
                height: 64,
                ..
            }
        ),
        "expected InvalidDimensions for 65x64 odd plate, got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 1b. Odd height (64x65) rejected.
    let err = render_video_comp(
        &mut g_odd,
        nodes_odd.bg,
        &[VideoPlateBinding::new(nodes_odd.bg, &odd_h_path)],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::InvalidDimensions {
                width: 64,
                height: 65,
                ..
            }
        ),
        "expected InvalidDimensions for 64x65 odd plate, got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 2. Mismatched plate sizes rejected.
    let (mut g_mis, nodes_mis) = build_shot_graph(64, 64, ColorWheelsGrade::default());
    let err = render_video_comp(
        &mut g_mis,
        nodes_mis.merge,
        &[
            VideoPlateBinding::new(nodes_mis.bg, &even_64_path),
            VideoPlateBinding::new(nodes_mis.fg, &even_96_path),
        ],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::MismatchedPlateDimensions {
                node,
                expected: (64, 64),
                actual: (96, 96),
            } if node == nodes_mis.fg
        ),
        "expected MismatchedPlateDimensions, got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 3. Unsupported YUV colorimetry rejected.
    let mut bad_yuv_cfg = VideoCompConfig::new(&dst, DecodeLimits::standard_4k());
    bad_yuv_cfg.yuv_spec = YuvSpec {
        matrix: YuvMatrix::Bt601,
        range: YuvRange::Limited,
    };
    let err = render_video_comp(
        &mut g_mis,
        nodes_mis.bg,
        &[VideoPlateBinding::new(nodes_mis.bg, &even_64_path)],
        &[],
        &bad_yuv_cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::UnsupportedYuv(_)),
        "expected UnsupportedYuv, got {err:?}"
    );
    assert_eq!(dir_entry_count(&out_dir), 0);
}

#[test]
fn rejects_unsafe_paths_symlinks_existing_destination_and_empty_ranges() {
    let tmp = TempDir::new("neg-paths-ranges");
    let bg_path = tmp.path().join("bg.mkv");
    write_ffv1_plate(
        &bg_path,
        &[
            render_moving_bg_frame(64, 64, 0),
            render_moving_bg_frame(64, 64, 1),
            render_moving_bg_frame(64, 64, 2),
        ],
        FPS,
    );

    let out_dir = tmp.path().join("out");
    let sub_dir = out_dir.join("nested");
    fs::create_dir_all(&sub_dir).unwrap();

    let (mut g, nodes) = build_shot_graph(64, 64, ColorWheelsGrade::default());
    let plates = vec![VideoPlateBinding::new(nodes.bg, &bg_path)];

    // 1. Parent-dir traversal (`..`) in destination rejected.
    let traversal_dst = sub_dir.join("../escape.mkv");
    let traversal_cfg = VideoCompConfig::new(&traversal_dst, DecodeLimits::standard_4k());
    let err = render_video_comp(&mut g, nodes.bg, &plates, &[], &traversal_cfg).unwrap_err();
    assert!(
        matches!(err, VideoCompError::UnsafePath { .. }),
        "expected UnsafePath for `..` destination, got {err:?}"
    );
    assert!(!out_dir.join("escape.mkv").exists());

    // 2. Parent-dir traversal (`..`) in input plate path rejected.
    let clean_dst = out_dir.join("clean.mkv");
    let clean_cfg = VideoCompConfig::new(&clean_dst, DecodeLimits::standard_4k());
    let traversal_src = sub_dir.join("../../bg.mkv");
    let err = render_video_comp(
        &mut g,
        nodes.bg,
        &[VideoPlateBinding::new(nodes.bg, &traversal_src)],
        &[],
        &clean_cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::UnsafePath { .. }),
        "expected UnsafePath for `..` input plate, got {err:?}"
    );
    assert!(!clean_dst.exists());

    // 3. Symlinked destination rejected (both dangling and pointing to an existing target).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let target = tmp.path().join("protected_target.bin");
        let sentinel = b"protected-symlink-target-bytes";
        fs::write(&target, sentinel).unwrap();

        let live_link = out_dir.join("live_link.mkv");
        symlink(&target, &live_link).unwrap();
        let link_cfg = VideoCompConfig::new(&live_link, DecodeLimits::standard_4k());
        let err = render_video_comp(&mut g, nodes.bg, &plates, &[], &link_cfg).unwrap_err();
        assert!(
            matches!(err, VideoCompError::UnsafePath { .. }),
            "expected UnsafePath for live symlink destination, got {err:?}"
        );
        assert_eq!(
            fs::read(&target).unwrap(),
            sentinel,
            "symlink target must remain untouched"
        );

        let dangling_link = out_dir.join("dangling_link.mkv");
        symlink(tmp.path().join("nonexistent_target.mkv"), &dangling_link).unwrap();
        let mut dangling_cfg = VideoCompConfig::new(&dangling_link, DecodeLimits::standard_4k());
        dangling_cfg.overwrite = true;
        let err = render_video_comp(&mut g, nodes.bg, &plates, &[], &dangling_cfg).unwrap_err();
        assert!(
            matches!(err, VideoCompError::UnsafePath { .. }),
            "expected UnsafePath for dangling symlink destination even with overwrite=true, got {err:?}"
        );
    }

    // 4. Existing destination when overwrite=false rejected without clobbering original bytes.
    let exist_dir = tmp.path().join("existing");
    fs::create_dir_all(&exist_dir).unwrap();
    let existing_dst = exist_dir.join("already_there.mkv");
    let sentinel = b"original-existing-destination-contents";
    fs::write(&existing_dst, sentinel).unwrap();

    let exist_cfg = VideoCompConfig::new(&existing_dst, DecodeLimits::standard_4k());
    assert!(!exist_cfg.overwrite);
    let err = render_video_comp(&mut g, nodes.bg, &plates, &[], &exist_cfg).unwrap_err();
    assert!(
        matches!(err, VideoCompError::DestinationExists(_)),
        "expected DestinationExists, got {err:?}"
    );
    assert_eq!(
        fs::read(&existing_dst).unwrap(),
        sentinel,
        "existing file must remain intact when overwrite=false"
    );
    assert_eq!(
        dir_entry_count(&exist_dir),
        1,
        "no temp files may remain when existing destination is rejected"
    );

    // Confirm overwrite=true succeeds and replaces the destination cleanly.
    let mut overwrite_cfg = VideoCompConfig::new(&existing_dst, DecodeLimits::standard_4k());
    overwrite_cfg.overwrite = true;
    let report = render_video_comp(&mut g, nodes.bg, &plates, &[], &overwrite_cfg)
        .expect("overwrite=true must succeed");
    assert_eq!(report.frames_written, 3);
    assert_eq!(report.output_sha256, file_sha256(&existing_dst));
    assert_eq!(dir_entry_count(&exist_dir), 1);

    // 5. Empty and inverted frame ranges rejected.
    let range_dir = tmp.path().join("ranges");
    fs::create_dir_all(&range_dir).unwrap();
    let range_dst = range_dir.join("empty_range.mkv");

    for (start, end) in [(3usize, 3usize), (5, 2)] {
        let mut rcfg = VideoCompConfig::new(&range_dst, DecodeLimits::standard_4k());
        rcfg.frame_range = Some(start..end);
        let err = render_video_comp(&mut g, nodes.bg, &plates, &[], &rcfg).unwrap_err();
        assert!(
            matches!(err, VideoCompError::EmptyFrameRange { start: s, end: e } if s == start && e == end),
            "expected EmptyFrameRange({start}..{end}), got {err:?}"
        );
        assert!(!range_dst.exists());
        assert_eq!(dir_entry_count(&range_dir), 0);
    }

    // 6. Start past EOF rejected with no destination or temp files left behind.
    let mut past_eof_cfg = VideoCompConfig::new(&range_dst, DecodeLimits::standard_4k());
    past_eof_cfg.frame_range = Some(10..12);
    let err = render_video_comp(&mut g, nodes.bg, &plates, &[], &past_eof_cfg).unwrap_err();
    assert!(
        matches!(err, VideoCompError::EmptyFrameRange { start: 10, end: 12 }),
        "expected EmptyFrameRange {{ start: 10, end: 12 }} when range starts past EOF, got {err:?}"
    );
    assert!(!range_dst.exists());
    assert_eq!(dir_entry_count(&range_dir), 0);
}

#[test]
fn mid_stream_aborts_leave_no_destination_and_no_temp_files() {
    let tmp = TempDir::new("neg-midstream");

    let long_bg_path = tmp.path().join("bg_6frames.mkv");
    let short_fg_path = tmp.path().join("fg_3frames.mkv");
    let flat_break_path = tmp.path().join("bg_flat_frame2.mkv");

    let bg6: Vec<ImageRgba> = (0..6)
        .map(|i| render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, i))
        .collect();
    let fg3: Vec<ImageRgba> = (0..3)
        .map(|i| render_greenscreen_insert_frame(WIDTH as usize, HEIGHT as usize, i))
        .collect();
    let flat_seq = vec![
        render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, 0),
        render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, 1),
        ImageRgba::filled(
            WIDTH as usize,
            HEIGHT as usize,
            MAX_DIM,
            [0.4, 0.4, 0.4, 1.0],
        )
        .unwrap(),
        render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, 3),
    ];

    write_ffv1_plate(&long_bg_path, &bg6, FPS);
    write_ffv1_plate(&short_fg_path, &fg3, FPS);
    write_ffv1_plate(&flat_break_path, &flat_seq, FPS);

    // Case A: Second plate ends mid-stream (3 frames vs 6 frames) after 3 frames were written to staging temp file.
    let dir_a = tmp.path().join("abort_eof");
    fs::create_dir_all(&dir_a).unwrap();
    let dst_a = dir_a.join("aborted_eof.mkv");
    let (mut g_a, n_a) = build_shot_graph(WIDTH as usize, HEIGHT as usize, non_trivial_grade());
    let orig_a_bg = g_a.node(n_a.bg).unwrap().clone();
    let orig_a_fg = g_a.node(n_a.fg).unwrap().clone();
    let cfg_a = VideoCompConfig::new(&dst_a, DecodeLimits::standard_4k());
    let err = render_video_comp(
        &mut g_a,
        n_a.grade,
        &[
            VideoPlateBinding::new(n_a.bg, &long_bg_path),
            VideoPlateBinding::new(n_a.fg, &short_fg_path),
        ],
        &[],
        &cfg_a,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::MidStreamEof {
                node,
                frame_index: 3
            } if node == n_a.fg
        ),
        "expected MidStreamEof at frame 3 on shorter fg plate, got {err:?}"
    );
    assert_eq!(
        g_a.node(n_a.bg),
        Some(&orig_a_bg),
        "bg Source op must be restored after mid-stream EOF"
    );
    assert_eq!(
        g_a.node(n_a.fg),
        Some(&orig_a_fg),
        "fg Source op must be restored after mid-stream EOF"
    );
    assert!(
        !dst_a.exists(),
        "destination must not exist after mid-stream EOF"
    );
    assert_eq!(
        dir_entry_count(&dir_a),
        0,
        "sibling temp file must be removed after mid-stream EOF"
    );

    // Case B: Exceeding DecodeLimits::max_frames mid-stream.
    let dir_b = tmp.path().join("abort_limit");
    fs::create_dir_all(&dir_b).unwrap();
    let dst_b = dir_b.join("aborted_limit.mkv");
    let (mut g_b, n_b) = build_shot_graph(WIDTH as usize, HEIGHT as usize, non_trivial_grade());
    let tight_limits = DecodeLimits {
        max_frames: 3,
        ..DecodeLimits::standard_4k()
    };
    let cfg_b = VideoCompConfig::new(&dst_b, tight_limits);
    let err = render_video_comp(
        &mut g_b,
        n_b.bg,
        &[VideoPlateBinding::new(n_b.bg, &long_bg_path)],
        &[],
        &cfg_b,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::FrameLimitExceeded { max_frames: 3, .. }
        ),
        "expected FrameLimitExceeded(max_frames=3), got {err:?}"
    );
    assert!(!dst_b.exists());
    assert_eq!(
        dir_entry_count(&dir_b),
        0,
        "sibling temp file must be removed after FrameLimitExceeded"
    );

    // Case C: Planar tracking fails mid-stream on textureless frame 2 (after frames 0 & 1 were written).
    let dir_c = tmp.path().join("abort_track");
    fs::create_dir_all(&dir_c).unwrap();
    let dst_c = dir_c.join("aborted_track.mkv");
    let (mut g_c, n_c) = build_shot_graph(WIDTH as usize, HEIGHT as usize, non_trivial_grade());
    let orig_c_bg = g_c.node(n_c.bg).unwrap().clone();
    let orig_c_warp = g_c.node(n_c.warp).unwrap().clone();
    let cfg_c = VideoCompConfig::new(&dst_c, DecodeLimits::standard_4k());
    let err = render_video_comp(
        &mut g_c,
        n_c.grade,
        &[VideoPlateBinding::new(n_c.bg, &flat_break_path)],
        &[PlanarTrackBinding::new(n_c.bg, n_c.warp, base_quad())],
        &cfg_c,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::TrackingFailed {
                warp_node,
                source_node,
                frame_index: 2,
                ..
            } if warp_node == n_c.warp && source_node == n_c.bg
        ),
        "expected TrackingFailed at frame 2 on textureless frame, got {err:?}"
    );
    assert_eq!(
        g_c.node(n_c.bg),
        Some(&orig_c_bg),
        "bg Source op must be restored after mid-stream TrackingFailed"
    );
    assert_eq!(
        g_c.node(n_c.warp),
        Some(&orig_c_warp),
        "PlanarWarp op must be restored after mid-stream TrackingFailed"
    );
    assert!(!dst_c.exists());
    assert_eq!(
        dir_entry_count(&dir_c),
        0,
        "sibling temp file must be removed after mid-stream TrackingFailed"
    );

    // Case D: Explicit partial frame range extending past clip EOF (`4..8` on a 6-frame clip).
    let dir_d = tmp.path().join("abort_range_eof");
    fs::create_dir_all(&dir_d).unwrap();
    let dst_d = dir_d.join("aborted_range_eof.mkv");
    let (mut g_d, n_d) = build_shot_graph(WIDTH as usize, HEIGHT as usize, non_trivial_grade());
    let mut cfg_d = VideoCompConfig::new(&dst_d, DecodeLimits::standard_4k());
    cfg_d.frame_range = Some(4..8);
    let err = render_video_comp(
        &mut g_d,
        n_d.bg,
        &[VideoPlateBinding::new(n_d.bg, &long_bg_path)],
        &[],
        &cfg_d,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::MidStreamEof {
                node,
                frame_index: 6
            } if node == n_d.bg
        ),
        "expected MidStreamEof at frame 6 for range 4..8 on 6-frame clip, got {err:?}"
    );
    assert!(!dst_d.exists());
    assert_eq!(
        dir_entry_count(&dir_d),
        0,
        "sibling temp file must be removed when range extends past EOF"
    );
}

#[test]
fn reuses_same_graph_with_base_homography_and_restores_on_error() {
    let tmp = TempDir::new("graph-restore-reuse");
    let bg_path = tmp.path().join("moving_bg.mkv");
    let fg_path = tmp.path().join("greenscreen_insert.mkv");
    let flat_break_path = tmp.path().join("bg_flat_break.mkv");

    let bg_frames: Vec<ImageRgba> = (0..CLIP_FRAMES)
        .map(|i| render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, i))
        .collect();
    let fg_frames: Vec<ImageRgba> = (0..CLIP_FRAMES)
        .map(|i| render_greenscreen_insert_frame(WIDTH as usize, HEIGHT as usize, i))
        .collect();
    let flat_seq = vec![
        render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, 0),
        render_moving_bg_frame(WIDTH as usize, HEIGHT as usize, 1),
        ImageRgba::filled(
            WIDTH as usize,
            HEIGHT as usize,
            MAX_DIM,
            [0.35, 0.35, 0.35, 1.0],
        )
        .unwrap(),
    ];

    write_ffv1_plate(&bg_path, &bg_frames, FPS);
    write_ffv1_plate(&fg_path, &fg_frames, FPS);
    write_ffv1_plate(&flat_break_path, &flat_seq, FPS);

    let (mut graph, nodes) = build_shot_graph(WIDTH as usize, HEIGHT as usize, non_trivial_grade());
    let warp_input = match graph.node(nodes.warp).unwrap() {
        CompOp::PlanarWarp { input, .. } => *input,
        _ => unreachable!(),
    };
    let base_h = Homography {
        m: [[1.0, 0.0, 2.0], [0.0, 1.0, -1.5], [0.0, 0.0, 1.0]],
    };
    graph
        .set_op(
            nodes.warp,
            CompOp::PlanarWarp {
                input: warp_input,
                homography: base_h,
            },
        )
        .unwrap();

    let orig_bg = graph.node(nodes.bg).unwrap().clone();
    let orig_fg = graph.node(nodes.fg).unwrap().clone();
    let orig_warp = graph.node(nodes.warp).unwrap().clone();

    let plates = vec![
        VideoPlateBinding::new(nodes.bg, &bg_path),
        VideoPlateBinding::new(nodes.fg, &fg_path),
    ];
    let tracks = vec![PlanarTrackBinding::new(nodes.bg, nodes.warp, base_quad())];

    let full_path = tmp.path().join("full.mkv");
    let full_cfg = VideoCompConfig::new(&full_path, DecodeLimits::standard_4k());
    let full_report = render_video_comp(&mut graph, nodes.grade, &plates, &tracks, &full_cfg)
        .expect("full render with non-identity base homography");
    assert_eq!(graph.node(nodes.bg), Some(&orig_bg));
    assert_eq!(graph.node(nodes.fg), Some(&orig_fg));
    assert_eq!(graph.node(nodes.warp), Some(&orig_warp));

    let part_path = tmp.path().join("partial.mkv");
    let mut part_cfg = VideoCompConfig::new(&part_path, DecodeLimits::standard_4k());
    part_cfg.frame_range = Some(1..5);
    let part_report = render_video_comp(&mut graph, nodes.grade, &plates, &tracks, &part_cfg)
        .expect("partial render on same graph");
    assert_eq!(graph.node(nodes.bg), Some(&orig_bg));
    assert_eq!(graph.node(nodes.fg), Some(&orig_fg));
    assert_eq!(graph.node(nodes.warp), Some(&orig_warp));

    let (_, full_frames) = read_all_frames_royalty_free(&full_path);
    let (_, part_frames) = read_all_frames_royalty_free(&part_path);
    assert_eq!(part_frames.len(), 4);
    for k in 0..4 {
        assert_eq!(part_report.track_scores[k], full_report.track_scores[k + 1]);
        assert_eq!(part_frames[k].y, full_frames[k + 1].y);
        assert_eq!(part_frames[k].u, full_frames[k + 1].u);
        assert_eq!(part_frames[k].v, full_frames[k + 1].v);
    }

    // Trigger a mid-stream tracking failure on the same graph after frames 0 & 1 were written
    // and verify every bound node op is still restored to its original value.
    let fail_path = tmp.path().join("fail_track.mkv");
    let fail_cfg = VideoCompConfig::new(&fail_path, DecodeLimits::standard_4k());
    let err = render_video_comp(
        &mut graph,
        nodes.grade,
        &[
            VideoPlateBinding::new(nodes.bg, &flat_break_path),
            VideoPlateBinding::new(nodes.fg, &fg_path),
        ],
        &tracks,
        &fail_cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, VideoCompError::TrackingFailed { frame_index: 2, .. }),
        "expected TrackingFailed at frame 2, got {err:?}"
    );
    assert!(!fail_path.exists());
    assert_eq!(graph.node(nodes.bg), Some(&orig_bg));
    assert_eq!(graph.node(nodes.fg), Some(&orig_fg));
    assert_eq!(graph.node(nodes.warp), Some(&orig_warp));
}

#[test]
fn rejects_unsupported_input_plate_colorimetry() {
    let tmp = TempDir::new("neg-colorimetry");
    let frames = vec![
        render_moving_bg_frame(64, 64, 0),
        render_moving_bg_frame(64, 64, 1),
    ];

    let full_range_path = tmp.path().join("full_range.mkv");
    write_ffv1_plate_with_color(
        &full_range_path,
        &frames,
        FPS,
        Some(ColorMetadata {
            primaries: Some(1),
            transfer: Some(1),
            matrix: Some(1),
            full_range: Some(true),
        }),
    );

    let bt601_matrix_path = tmp.path().join("bt601_matrix.mkv");
    write_ffv1_plate_with_color(
        &bt601_matrix_path,
        &frames,
        FPS,
        Some(ColorMetadata {
            primaries: Some(1),
            transfer: Some(1),
            matrix: Some(6),
            full_range: Some(false),
        }),
    );

    let bt2020_primaries_path = tmp.path().join("bt2020_primaries.mkv");
    write_ffv1_plate_with_color(
        &bt2020_primaries_path,
        &frames,
        FPS,
        Some(ColorMetadata {
            primaries: Some(9),
            transfer: Some(1),
            matrix: Some(1),
            full_range: Some(false),
        }),
    );

    let bt709_ok_path = tmp.path().join("bt709_limited.mkv");
    write_ffv1_plate_with_color(
        &bt709_ok_path,
        &frames,
        FPS,
        Some(ColorMetadata {
            primaries: Some(1),
            transfer: Some(1),
            matrix: Some(1),
            full_range: Some(false),
        }),
    );

    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let dst = out_dir.join("rejected.mkv");
    let cfg = VideoCompConfig::new(&dst, DecodeLimits::standard_4k());
    let (mut g, nodes) = build_shot_graph(64, 64, ColorWheelsGrade::default());

    // 1. Full-range input plate rejected.
    let err = render_video_comp(
        &mut g,
        nodes.bg,
        &[VideoPlateBinding::new(nodes.bg, &full_range_path)],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::UnsupportedPlateColorimetry { node, ref detail }
            if node == nodes.bg && detail.contains("full-range")
        ),
        "expected UnsupportedPlateColorimetry for full-range plate, got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 2. BT.601 matrix input plate rejected.
    let err = render_video_comp(
        &mut g,
        nodes.bg,
        &[VideoPlateBinding::new(nodes.bg, &bt601_matrix_path)],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::UnsupportedPlateColorimetry { node, ref detail }
            if node == nodes.bg && detail.contains("matrix")
        ),
        "expected UnsupportedPlateColorimetry for BT.601 matrix plate, got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 3. BT.2020 primaries input plate rejected.
    let err = render_video_comp(
        &mut g,
        nodes.bg,
        &[VideoPlateBinding::new(nodes.bg, &bt2020_primaries_path)],
        &[],
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::UnsupportedPlateColorimetry { node, ref detail }
            if node == nodes.bg && detail.contains("primaries")
        ),
        "expected UnsupportedPlateColorimetry for BT.2020 primaries plate, got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 4. Positive control: explicitly tagged BT.709 limited plate succeeds.
    let ok_dst = out_dir.join("bt709_ok.mkv");
    let ok_cfg = VideoCompConfig::new(&ok_dst, DecodeLimits::standard_4k());
    let report = render_video_comp(
        &mut g,
        nodes.bg,
        &[VideoPlateBinding::new(nodes.bg, &bt709_ok_path)],
        &[],
        &ok_cfg,
    )
    .expect("explicit BT.709 limited plate must succeed");
    assert_eq!(report.frames_written, 2);

    // 5. Positive control: render_video_comp's own output (BT.709 limited + transfer 13 sRGB)
    // is accepted as an input plate on a subsequent pass.
    let pass2_dst = out_dir.join("bt709_pass2.mkv");
    let pass2_cfg = VideoCompConfig::new(&pass2_dst, DecodeLimits::standard_4k());
    let report2 = render_video_comp(
        &mut g,
        nodes.bg,
        &[VideoPlateBinding::new(nodes.bg, &ok_dst)],
        &[],
        &pass2_cfg,
    )
    .expect("render_video_comp output must be accepted as a valid BT.709 limited plate");
    assert_eq!(report2.frames_written, 2);
}

#[test]
fn rejects_mismatched_plate_framerates() {
    let tmp = TempDir::new("neg-framerate");
    let frames = vec![
        render_moving_bg_frame(64, 64, 0),
        render_moving_bg_frame(64, 64, 1),
    ];
    let plate_24_path = tmp.path().join("plate_24fps.mkv");
    let plate_30_path = tmp.path().join("plate_30fps.mkv");
    write_ffv1_plate(&plate_24_path, &frames, 24);
    write_ffv1_plate(&plate_30_path, &frames, 30);

    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let dst = out_dir.join("mismatched_fps.mkv");

    let (mut g, nodes) = build_shot_graph(64, 64, ColorWheelsGrade::default());
    let mismatched_plates = [
        VideoPlateBinding::new(nodes.bg, &plate_24_path),
        VideoPlateBinding::new(nodes.fg, &plate_30_path),
    ];

    // 1. Inferred fps rejects 24 fps vs 30 fps plates.
    let cfg = VideoCompConfig::new(&dst, DecodeLimits::standard_4k());
    let err = render_video_comp(&mut g, nodes.merge, &mismatched_plates, &[], &cfg).unwrap_err();
    assert!(
        matches!(
            err,
            VideoCompError::MismatchedPlateFramerate {
                node,
                expected,
                actual,
            } if node == nodes.fg
                && i64::from(expected.num) == 24 * i64::from(expected.den)
                && i64::from(actual.num) == 30 * i64::from(actual.den)
        ),
        "expected MismatchedPlateFramerate(24 vs 30), got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 2. Even with explicit config.fps override, mismatched input plate rates are still rejected.
    let mut override_cfg = VideoCompConfig::new(&dst, DecodeLimits::standard_4k());
    override_cfg.fps = Some(24);
    let err =
        render_video_comp(&mut g, nodes.merge, &mismatched_plates, &[], &override_cfg).unwrap_err();
    assert!(
        matches!(err, VideoCompError::MismatchedPlateFramerate { node, .. } if node == nodes.fg),
        "expected MismatchedPlateFramerate even with explicit config.fps, got {err:?}"
    );
    assert!(!dst.exists());
    assert_eq!(dir_entry_count(&out_dir), 0);

    // 3. Matching plate framerates succeed cleanly.
    let ok_dst = out_dir.join("matched_24fps.mkv");
    let ok_cfg = VideoCompConfig::new(&ok_dst, DecodeLimits::standard_4k());
    let report = render_video_comp(
        &mut g,
        nodes.merge,
        &[
            VideoPlateBinding::new(nodes.bg, &plate_24_path),
            VideoPlateBinding::new(nodes.fg, &plate_24_path),
        ],
        &[],
        &ok_cfg,
    )
    .expect("matching 24 fps plates must succeed");
    assert_eq!(report.frames_written, 2);
    assert_eq!(report.fps, 24);
    assert_eq!(dir_entry_count(&out_dir), 1);
}
