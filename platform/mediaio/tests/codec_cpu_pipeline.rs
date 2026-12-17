//! CPU-only Matroska A/V round trip through [`CodecRegistry::royalty_free_only`] (GAP5-01).
//!
//! The real [`MediaStreamWriter`] muxes FFV1 video and FLAC audio, then both stream readers reopen
//! the file through the same isolated registry and check every plane and sample, backward and
//! forward seeks and rewind. Explicit pins to excluded backends, codecs only GPU/OS backends can
//! decode and undersized [`DecodeLimits`] must all fail without falling back.
//!
//! On Linux, `strace_cpu_run_never_opens_gpu_drivers` re-runs the `traced_` tests of this
//! binary under `strace -f -e trace=%file` and requires a successful load of the staged
//! `libavcodec` with no attempt to open `libcuda`, `libnvcuvid`, `libva`, `/dev/nvidia*` or
//! `/dev/dri/*`. The NVDEC-asserting suites (`codec_nvdec`, `codec_pipeline`) stay separate.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{
    AudioCodec, AudioStreamConfig, BackendStatus, CodecBackendId, CodecDirection, CodecError,
    CodecId, CodecPolicy, CodecRegistry, VideoCodec, VideoStreamConfig,
};
use mediaio::limits::DecodeLimits;
use mediaio::pattern::{generate_yuv420_frame, read_index};
use mediaio::pipeline::{
    AudioStreamReader, MediaStreamWriter, SeekMode, StreamReaderOptions, VideoStreamReader,
};
use mediaio::video::VideoFrame;
use mediaio::yuv::{YuvSpec, yuv420_to_rgba8};

const W: u32 = 256;
const H: u32 = 256;
const FPS: u32 = 30;
const FRAMES: u32 = 6;
const SAMPLE_RATE: u32 = 48_000;
const AUDIO_FRAMES: usize = 9_600;
const AUDIO_PER_VIDEO: usize = AUDIO_FRAMES / FRAMES as usize;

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
            "broadsword_mediaio_cpu_{tag}_{}_{seq}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("codec")
        .join(name)
}

/// Stereo i16 with a sine on the left and a ramp on the right so every position is unique.
fn source_audio() -> AudioBuffer {
    let mut data = Vec::with_capacity(AUDIO_FRAMES * 4);
    for i in 0..AUDIO_FRAMES {
        let t = i as f64 / f64::from(SAMPLE_RATE);
        let l = (12_000.0 * (std::f64::consts::TAU * 440.0 * t).sin()).round() as i16;
        let r = (i as i32 - 4_800) as i16;
        data.extend_from_slice(&l.to_le_bytes());
        data.extend_from_slice(&r.to_le_bytes());
    }
    AudioBuffer {
        sample_rate: SAMPLE_RATE,
        channels: 2,
        format: AudioSampleFormat::I16,
        data,
    }
}

/// Interleaved i16 samples of a decoded buffer (FLAC decodes to s16, or s32 for some builds).
fn to_i16(buf: &AudioBuffer) -> Vec<i16> {
    match buf.format {
        AudioSampleFormat::I16 => buf
            .data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect(),
        AudioSampleFormat::I32 => buf
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| (i32::from_le_bytes(*c) >> 16) as i16)
            .collect(),
        other => panic!("unexpected decoded sample format {other:?}"),
    }
}

fn frame_index(frame: &VideoFrame) -> u32 {
    let rgba = yuv420_to_rgba8(frame, YuvSpec::BT709_LIMITED).expect("yuv -> rgba");
    read_index(&rgba, frame.width, frame.height).expect("read_index")
}

fn assert_frame(frame: &VideoFrame, src: &[VideoFrame], i: usize, what: &str) {
    assert_eq!((frame.width, frame.height), (W, H), "{what}: dimensions");
    assert!(frame.y == src[i].y, "{what}: Y plane of frame {i} differs");
    assert!(frame.u == src[i].u, "{what}: U plane of frame {i} differs");
    assert!(frame.v == src[i].v, "{what}: V plane of frame {i} differs");
    assert_eq!(frame_index(frame), i as u32, "{what}: pattern index");
}

fn read_all_video(reader: &mut VideoStreamReader) -> Vec<VideoFrame> {
    let mut out = Vec::new();
    while let Some(f) = reader.next_frame().expect("decode frame") {
        out.push(f.clone());
    }
    out
}

fn read_all_audio(reader: &mut AudioStreamReader) -> Vec<i16> {
    let mut out = Vec::new();
    while let Some(buf) = reader.next_audio().expect("decode audio") {
        assert_eq!((buf.sample_rate, buf.channels), (SAMPLE_RATE, 2));
        out.extend(to_i16(buf));
    }
    out
}

fn read_n_audio(reader: &mut AudioStreamReader, n_frames: usize) -> Vec<i16> {
    let mut out = Vec::new();
    let mut buf = AudioBuffer {
        sample_rate: 0,
        channels: 0,
        format: AudioSampleFormat::I16,
        data: Vec::new(),
    };
    while out.len() < n_frames * 2 {
        assert!(
            reader.read_audio_into(&mut buf).expect("decode"),
            "early EOF"
        );
        out.extend(to_i16(&buf));
    }
    out.truncate(n_frames * 2);
    out
}

/// Muxes six FFV1 frames and 9,600 FLAC sample frames with the real writer and the given registry.
fn write_av(registry: &CodecRegistry, path: &Path) -> (Vec<VideoFrame>, Vec<i16>) {
    let vcfg = VideoStreamConfig::encode(VideoCodec::Ffv1, W, H, FPS);
    let acfg = AudioStreamConfig::encode(AudioCodec::Flac, SAMPLE_RATE, 2, AudioSampleFormat::I16);
    let mut writer = MediaStreamWriter::create_with_registry(
        registry,
        path,
        Some("matroska"),
        Some(&vcfg),
        Some(&acfg),
    )
    .expect("A/V writer through the royalty-free-only registry");
    assert_eq!(
        writer.video_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(
        writer.audio_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    let audio = source_audio();
    let mut video = Vec::new();
    for i in 0..FRAMES {
        let mut f = generate_yuv420_frame(W, H, i);
        f.pts = i64::from(i);
        writer.write_video_frame(&f).expect("write video frame");
        let a = i as usize * AUDIO_PER_VIDEO * 4;
        writer
            .write_audio(&AudioBuffer {
                data: audio.data[a..a + AUDIO_PER_VIDEO * 4].to_vec(),
                ..audio.clone()
            })
            .expect("write audio");
        video.push(f);
    }
    assert_eq!(writer.video_frames_written(), u64::from(FRAMES));
    writer.finish().expect("finish A/V writer");
    (video, to_i16(&audio))
}

fn assert_policy_rejection(err: &CodecError, backend: CodecBackendId, what: &str) {
    match err {
        CodecError::Unavailable { attempts, .. } => {
            assert_eq!(attempts.len(), 1, "{what}: {attempts:?}");
            assert_eq!(attempts[0].backend, backend, "{what}");
            assert_eq!(
                attempts[0].status,
                BackendStatus::DisabledByPolicy,
                "{what}"
            );
            assert_eq!(
                attempts[0].version, None,
                "{what}: excluded backend was probed"
            );
        }
        other => panic!("{what}: expected Unavailable, got {other:?}"),
    }
}

fn assert_all_excluded(err: &CodecError, codec: CodecId, what: &str) {
    match err {
        CodecError::Unavailable {
            codec: c,
            direction,
            attempts,
            ..
        } => {
            assert_eq!(*c, codec, "{what}");
            assert_eq!(*direction, CodecDirection::Decode, "{what}");
            assert!(!attempts.is_empty(), "{what}: no attempts recorded");
            for a in attempts {
                assert_ne!(a.backend, CodecBackendId::FfmpegRoyaltyFree, "{what}");
                assert_eq!(a.status, BackendStatus::DisabledByPolicy, "{what}: {a:?}");
                assert_eq!(a.version, None, "{what}: {a:?} was probed");
            }
        }
        other => panic!("{what}: expected Unavailable, got {other:?}"),
    }
}

#[test]
fn traced_royalty_free_registry_matroska_round_trip_and_seek() {
    let registry = CodecRegistry::royalty_free_only();
    assert_eq!(
        registry.restricted_to(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    for cap in registry.capabilities() {
        for a in &cap.attempts {
            if a.backend != CodecBackendId::FfmpegRoyaltyFree {
                assert_eq!(a.status, BackendStatus::DisabledByPolicy, "{cap:?}");
                assert_eq!(a.version, None, "{cap:?}: excluded backend was probed");
            }
        }
    }
    for (codec, direction) in [
        (CodecId::Video(VideoCodec::Ffv1), CodecDirection::Decode),
        (CodecId::Video(VideoCodec::Ffv1), CodecDirection::Encode),
        (CodecId::Audio(AudioCodec::Flac), CodecDirection::Decode),
        (CodecId::Audio(AudioCodec::Flac), CodecDirection::Encode),
    ] {
        assert_eq!(
            registry.selected_backend(codec, direction),
            Some(CodecBackendId::FfmpegRoyaltyFree),
            "{codec:?} {direction:?}: staged LGPL FFmpeg must be selected"
        );
    }

    let tmp = TempDir::new("av");
    let path = tmp.path.join("av.mkv");
    let (video_src, audio_src) = write_av(&registry, &path);
    let limits = DecodeLimits::standard_4k();
    let opts = StreamReaderOptions::default();

    // Video: every plane of every frame, then backward and forward seeks and rewind.
    let mut vr = VideoStreamReader::open_with_registry(&registry, &path, &limits, opts)
        .expect("open video reader");
    assert_eq!(vr.backend(), CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(vr.track().codec, CodecId::Video(VideoCodec::Ffv1));
    let all = read_all_video(&mut vr);
    assert_eq!(all.len(), FRAMES as usize);
    for (i, f) in all.iter().enumerate() {
        assert_frame(f, &video_src, i, "sequential");
    }
    let pts: Vec<i64> = all.iter().map(|f| f.pts).collect();
    assert!(pts.windows(2).all(|w| w[0] < w[1]), "PTS {pts:?}");

    vr.seek_to_pts(pts[4], SeekMode::Exact)
        .expect("seek back 4");
    let f = vr.next_frame().expect("decode").expect("frame 4");
    assert_eq!(f.pts, pts[4]);
    assert_frame(f, &video_src, 4, "backward seek to 4");
    vr.seek_to_pts(pts[1], SeekMode::Exact)
        .expect("seek back 1");
    let f = vr.next_frame().expect("decode").expect("frame 1");
    assert_frame(f, &video_src, 1, "backward seek to 1");
    vr.seek_to_pts(pts[5], SeekMode::Exact)
        .expect("seek forward 5");
    let tail = read_all_video(&mut vr);
    assert_eq!(tail.len(), 1, "forward seek to the last frame");
    assert_frame(&tail[0], &video_src, 5, "forward seek to 5");
    vr.seek_to_pts(pts[2] + 1, SeekMode::Exact)
        .expect("seek between frames");
    let f = vr.next_frame().expect("decode").expect("frame 3");
    assert_frame(f, &video_src, 3, "between-frame seek");
    vr.seek_to_pts(pts[3], SeekMode::Keyframe)
        .expect("keyframe seek");
    let f = vr.next_frame().expect("decode").expect("keyframe");
    assert_frame(f, &video_src, 3, "keyframe seek on intra-only FFV1");
    vr.rewind().expect("rewind video");
    let again = read_all_video(&mut vr);
    assert_eq!(again.len(), FRAMES as usize);
    for (i, f) in again.iter().enumerate() {
        assert_frame(f, &video_src, i, "after rewind");
    }
    assert_eq!(vr.backend(), CodecBackendId::FfmpegRoyaltyFree);

    // Audio: every decoded sample, then backward and forward seeks and rewind.
    let mut ar = AudioStreamReader::open_with_registry(&registry, &path, &limits, opts)
        .expect("open audio reader");
    assert_eq!(ar.backend(), CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(ar.track().codec, CodecId::Audio(AudioCodec::Flac));
    let decoded = read_all_audio(&mut ar);
    assert_eq!(decoded.len(), audio_src.len(), "sample count");
    assert!(decoded == audio_src, "FLAC samples not lossless");
    assert_eq!(ar.sample_position(), Some(AUDIO_FRAMES as i64));

    for (target, n) in [
        (6_000_usize, 1_000_usize),
        (1, 500),
        (9_000, 600),
        (4_321, 2_000),
    ] {
        ar.seek_to_sample(target as i64)
            .unwrap_or_else(|e| panic!("seek to sample {target}: {e}"));
        let got = read_n_audio(&mut ar, n);
        assert!(
            got == audio_src[target * 2..(target + n) * 2],
            "samples after seek to {target} differ"
        );
    }
    ar.seek_to_sample(AUDIO_FRAMES as i64 - 7)
        .expect("seek tail");
    assert_eq!(
        read_all_audio(&mut ar),
        audio_src[(AUDIO_FRAMES - 7) * 2..],
        "tail after forward seek"
    );
    ar.seek_to_timestamp_us(100_000).expect("seek 0.1 s");
    let got = read_n_audio(&mut ar, 100);
    assert!(got == audio_src[4_800 * 2..4_900 * 2], "time seek");
    ar.rewind().expect("rewind audio");
    assert!(read_all_audio(&mut ar) == audio_src, "rewind parity");
    assert_eq!(ar.backend(), CodecBackendId::FfmpegRoyaltyFree);
}

#[test]
fn traced_royalty_free_registry_rejects_excluded_backends_codecs_and_limits() {
    let registry = CodecRegistry::royalty_free_only();
    let tmp = TempDir::new("reject");
    let path = tmp.path.join("av.mkv");
    write_av(&registry, &path);
    let limits = DecodeLimits::standard_4k();

    // Explicit pins to excluded backends are refused before any probe.
    for backend in [
        CodecBackendId::VaApi,
        CodecBackendId::FfmpegBundledLegacy,
        CodecBackendId::Nvdec,
    ] {
        let opts = StreamReaderOptions {
            backend: Some(backend),
            ..StreamReaderOptions::default()
        };
        let err = VideoStreamReader::open_with_registry(&registry, &path, &limits, opts)
            .err()
            .unwrap_or_else(|| panic!("video reader pinned to {backend} must fail"));
        assert_policy_rejection(&err, backend, &format!("video pin {backend}"));
        let err = AudioStreamReader::open_with_registry(&registry, &path, &limits, opts)
            .err()
            .unwrap_or_else(|| panic!("audio reader pinned to {backend} must fail"));
        assert_policy_rejection(&err, backend, &format!("audio pin {backend}"));
    }
    let ffv1 = VideoStreamConfig::decode(VideoCodec::Ffv1, W, H, limits);
    let err = registry
        .open_video_decoder_with_backend(CodecBackendId::VaApi, &ffv1)
        .err()
        .expect("VA-API pin must fail");
    assert_policy_rejection(&err, CodecBackendId::VaApi, "registry VA-API pin");

    // An explicit pin to the admitted backend still works.
    let opts = StreamReaderOptions {
        backend: Some(CodecBackendId::FfmpegRoyaltyFree),
        ..StreamReaderOptions::default()
    };
    let vr = VideoStreamReader::open_with_registry(&registry, &path, &limits, opts)
        .expect("pinned FfmpegRoyaltyFree");
    assert_eq!(vr.backend(), CodecBackendId::FfmpegRoyaltyFree);

    // A policy that disagrees with the explicit registry is refused.
    let opts = StreamReaderOptions {
        policy: Some(CodecPolicy::default()),
        ..StreamReaderOptions::default()
    };
    assert!(matches!(
        VideoStreamReader::open_with_registry(&registry, &path, &limits, opts),
        Err(CodecError::Container(_))
    ));
    assert!(matches!(
        AudioStreamReader::open_with_registry(&registry, &path, &limits, opts),
        Err(CodecError::Container(_))
    ));

    // H.264, HEVC and AAC have no royalty-free decoder: unavailable, nothing probed.
    for codec in [VideoCodec::H264, VideoCodec::Hevc] {
        let id = CodecId::Video(codec);
        assert_eq!(registry.selected_backend(id, CodecDirection::Decode), None);
        let cfg = VideoStreamConfig::decode(codec, W, H, limits);
        let err = registry
            .open_video_decoder(&cfg)
            .err()
            .unwrap_or_else(|| panic!("{codec} decode must be unavailable"));
        assert_all_excluded(&err, id, &format!("{codec} decode"));
    }
    for (name, codec) in [
        ("pattern_256x256_4f.mp4", VideoCodec::H264),
        ("pattern_256x256_4f_hevc.mp4", VideoCodec::Hevc),
    ] {
        let err = VideoStreamReader::open_with_registry(
            &registry,
            &fixture(name),
            &limits,
            StreamReaderOptions::default(),
        )
        .err()
        .unwrap_or_else(|| panic!("{name} must not open through the royalty-free registry"));
        assert_all_excluded(&err, CodecId::Video(codec), name);
    }
    let aac = CodecId::Audio(AudioCodec::Aac);
    assert_eq!(registry.selected_backend(aac, CodecDirection::Decode), None);
    let err = registry
        .open_audio_decoder(&AudioStreamConfig::decode(
            AudioCodec::Aac,
            SAMPLE_RATE,
            2,
            limits,
        ))
        .err()
        .expect("AAC decode must be unavailable");
    assert_all_excluded(&err, aac, "AAC decode");

    // Undersized DecodeLimits fail with LimitsExceeded instead of decoding.
    let small_video = DecodeLimits {
        max_width: W / 2,
        max_height: H / 2,
        ..limits
    };
    assert!(matches!(
        VideoStreamReader::open_with_registry(
            &registry,
            &path,
            &small_video,
            StreamReaderOptions::default()
        ),
        Err(CodecError::LimitsExceeded(_))
    ));
    assert!(matches!(
        registry.open_video_decoder(&VideoStreamConfig::decode(
            VideoCodec::Ffv1,
            W,
            H,
            small_video
        )),
        Err(CodecError::LimitsExceeded(_))
    ));
    let small_audio = DecodeLimits {
        max_channels: 1,
        ..limits
    };
    assert!(matches!(
        AudioStreamReader::open_with_registry(
            &registry,
            &path,
            &small_audio,
            StreamReaderOptions::default()
        ),
        Err(CodecError::LimitsExceeded(_))
    ));
    assert!(matches!(
        registry.open_audio_decoder(&AudioStreamConfig::decode(
            AudioCodec::Flac,
            SAMPLE_RATE,
            2,
            small_audio
        )),
        Err(CodecError::LimitsExceeded(_))
    ));
}

/// Number of `traced_` tests the strace run must execute.
#[cfg(target_os = "linux")]
const TRACED_TESTS: usize = 2;

#[cfg(target_os = "linux")]
fn quoted_paths(line: &str) -> Vec<&str> {
    line.split('"').skip(1).step_by(2).collect()
}

#[cfg(target_os = "linux")]
fn forbidden_gpu_path(path: &str) -> bool {
    if path.starts_with("/dev/nvidia") || path.starts_with("/dev/dri") {
        return true;
    }
    let base = path.rsplit('/').next().unwrap_or(path);
    base.starts_with("libcuda")
        || base.starts_with("libnvcuvid")
        || base == "libva"
        || base.starts_with("libva.")
        || base.starts_with("libva-")
}

/// Whether an `strace -f` line is an `open`/`openat`/`openat2` call that returned a descriptor.
#[cfg(target_os = "linux")]
fn successful_open(line: &str) -> bool {
    let call = line.split_once(' ').map_or(line, |(pid, rest)| {
        if pid.bytes().all(|b| b.is_ascii_digit()) {
            rest.trim_start()
        } else {
            line
        }
    });
    (call.starts_with("open(") || call.starts_with("openat(") || call.starts_with("openat2("))
        && line
            .rsplit_once(" = ")
            .is_some_and(|(_, rc)| rc.trim().parse::<i64>().is_ok_and(|fd| fd >= 0))
}

#[cfg(target_os = "linux")]
#[test]
fn strace_matchers_recognise_driver_paths_and_opens() {
    for p in [
        "/usr/lib/x86_64-linux-gnu/libcuda.so.1",
        "libnvcuvid.so.1",
        "/usr/lib/x86_64-linux-gnu/libva.so.2",
        "/usr/lib/x86_64-linux-gnu/libva-drm.so.2",
        "/dev/nvidiactl",
        "/dev/nvidia0",
        "/dev/dri/renderD128",
    ] {
        assert!(forbidden_gpu_path(p), "{p} must be flagged");
    }
    for p in [
        "/opt/sdk/lib/libavcodec.so.63",
        "/usr/lib/libvalgrind.so",
        "/dev/null",
    ] {
        assert!(!forbidden_gpu_path(p), "{p} must not be flagged");
    }
    assert!(successful_open(
        r#"42 openat(AT_FDCWD, "/x/libavcodec.so.63.24.100", O_RDONLY|O_CLOEXEC) = 3"#
    ));
    assert!(!successful_open(
        r#"42 openat(AT_FDCWD, "/x/libavcodec.so.63", O_RDONLY) = -1 ENOENT (No such file or directory)"#
    ));
    assert!(!successful_open(
        r#"42 statx(AT_FDCWD, "/x/libavcodec.so.63", AT_STATX_SYNC_AS_STAT, STATX_ALL, {}) = 0"#
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn strace_cpu_run_never_opens_gpu_drivers() {
    use mediaio::ffmpeg_native::FfmpegNative;
    use std::process::Command;

    let staged = FfmpegNative::global()
        .expect("staged LGPL FFmpeg must load")
        .info()
        .bin_dir
        .canonicalize()
        .expect("canonical staged FFmpeg library directory");
    let tmp = TempDir::new("strace");
    let trace = tmp.path.join("trace.txt");
    let exe = std::env::current_exe().expect("test binary path");
    let out = Command::new("strace")
        .arg("-f")
        .arg("-e")
        .arg("trace=%file")
        .arg("-o")
        .arg(&trace)
        .arg(&exe)
        .args(["traced_", "--test-threads=1"])
        .output()
        .expect("run strace (install strace to run this test)");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "traced run failed ({}):\n{stdout}\n{stderr}",
        out.status
    );
    assert!(
        stdout.contains(&format!("running {TRACED_TESTS} tests"))
            && stdout.contains(&format!("test result: ok. {TRACED_TESTS} passed; 0 failed")),
        "traced run did not execute all {TRACED_TESTS} traced tests:\n{stdout}"
    );

    let text = std::fs::read_to_string(&trace).expect("read strace output");
    let mut avcodec_loaded = false;
    let mut forbidden = Vec::new();
    for line in text.lines() {
        for p in quoted_paths(line) {
            if forbidden_gpu_path(p) {
                forbidden.push(line.to_string());
            }
            let base = p.rsplit('/').next().unwrap_or(p);
            if base.starts_with("libavcodec.so")
                && successful_open(line)
                && Path::new(p)
                    .canonicalize()
                    .is_ok_and(|c| c.starts_with(&staged))
            {
                avcodec_loaded = true;
            }
        }
    }
    assert!(
        avcodec_loaded,
        "trace shows no successful open of libavcodec under {}",
        staged.display()
    );
    assert!(
        forbidden.is_empty(),
        "GPU driver access during the CPU-only run:\n{}",
        forbidden.join("\n")
    );
}
