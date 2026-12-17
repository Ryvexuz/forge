//! Streaming PCM16 stereo resampling through one persistent `libswresample` context (GAP6-06).
//!
//! One second of stereo audio with distinct left and right impulses on the chunk boundaries is
//! fed in irregular 1, 17, 257 and 1,024-frame chunks plus a short tail. The chunked output must
//! appear before `finish`, have the exact final length and match one uninterrupted conversion
//! (and the offline `resample_audio_buffer` path) sample for sample, in both directions between
//! 44.1 and 48 kHz. The 48 kHz chunks go straight into the real `MediaStreamWriter` as FLAC in
//! Matroska through [`CodecRegistry::royalty_free_only`] and are read back losslessly.
//!
//! On Linux, `strace_resample_run_never_opens_gpu_drivers` re-runs the `traced_` tests of this
//! binary under `strace -f -e trace=%file` and requires successful opens of the staged
//! `libswresample` and `libavcodec` with no `libcuda`, `libnvcuvid`, `libva`, `/dev/nvidia*` or
//! `/dev/dri/*` access.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mediaio::audio::{
    AudioBuffer, AudioSampleFormat, PCM16_STEREO_MAX_CHUNK_FRAMES, Pcm16StereoResampler,
};
use mediaio::codec::{
    AudioCodec, AudioStreamConfig, CodecBackendId, CodecDirection, CodecId, CodecRegistry,
};
use mediaio::ffmpeg_native::{EXPECTED_SWRESAMPLE_MAJOR, FfmpegError, FfmpegNative};
use mediaio::limits::DecodeLimits;
use mediaio::pipeline::{AudioStreamReader, MediaStreamWriter, StreamReaderOptions};

/// Irregular chunk sizes, cycled until the remainder is shorter than the next size.
const CHUNKS: [usize; 4] = [1, 17, 257, 1_024];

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
            "broadsword_mediaio_resample_{tag}_{}_{seq}_{nanos}",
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

fn native() -> &'static FfmpegNative {
    FfmpegNative::global().expect("staged LGPL FFmpeg must load")
}

/// Chunk lengths for `total` frames: cycles [`CHUNKS`], then one shorter tail.
fn partition(total: usize) -> Vec<usize> {
    let mut sizes = Vec::new();
    let mut left = total;
    for &n in CHUNKS.iter().cycle() {
        if left < n {
            break;
        }
        sizes.push(n);
        left -= n;
    }
    assert!(left > 0, "the partition must end in a short tail");
    assert!(left < CHUNKS[sizes.len() % CHUNKS.len()]);
    sizes.push(left);
    sizes
}

/// One second at `rate`: quiet tones plus a left impulse on every chunk start and a right
/// impulse of opposite sign one frame earlier, so both channels change at every boundary.
fn source(rate: u32) -> AudioBuffer {
    let frames = rate as usize;
    let mut left = vec![0_i32; frames];
    let mut right = vec![0_i32; frames];
    for (i, (l, r)) in left.iter_mut().zip(&mut right).enumerate() {
        let t = i as f64 / f64::from(rate);
        *l = (2_000.0 * (std::f64::consts::TAU * 441.0 * t).sin()).round() as i32;
        *r = (1_500.0 * (std::f64::consts::TAU * 1_000.0 * t).cos()).round() as i32;
    }
    let mut start = 0;
    for n in partition(frames) {
        if start > 0 {
            left[start] += 12_000;
            right[start - 1] -= 10_000;
        }
        start += n;
    }
    let mut data = Vec::with_capacity(frames * 4);
    for (l, r) in left.iter().zip(&right) {
        data.extend_from_slice(&(*l as i16).to_le_bytes());
        data.extend_from_slice(&(*r as i16).to_le_bytes());
    }
    AudioBuffer {
        sample_rate: rate,
        channels: 2,
        format: AudioSampleFormat::I16,
        data,
    }
}

fn slice(src: &AudioBuffer, start: usize, frames: usize) -> AudioBuffer {
    AudioBuffer {
        sample_rate: src.sample_rate,
        channels: src.channels,
        format: src.format,
        data: src.data[start * 4..(start + frames) * 4].to_vec(),
    }
}

fn empty(rate: u32) -> AudioBuffer {
    AudioBuffer {
        sample_rate: rate,
        channels: 2,
        format: AudioSampleFormat::I16,
        data: Vec::new(),
    }
}

fn samples(data: &[u8]) -> Vec<i16> {
    data.as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect()
}

fn assert_chunk(buf: &AudioBuffer, rate: u32) {
    assert_eq!(
        (buf.sample_rate, buf.channels, buf.format),
        (rate, 2, AudioSampleFormat::I16)
    );
    assert_eq!(buf.data.len() % 4, 0);
}

/// One uninterrupted conversion and drain through the streaming converter.
fn whole(src: &AudioBuffer, out_rate: u32) -> Vec<u8> {
    let mut rs = Pcm16StereoResampler::new(native(), src.sample_rate, out_rate).expect("open");
    let bound = rs.output_bound(src.frame_count()).expect("bound");
    let mut out = rs.push(src, bound).expect("whole push").data;
    let bound = rs.output_bound(0).expect("drain bound");
    out.extend(rs.finish(bound).expect("whole finish").data);
    out
}

struct Chunked {
    /// Output of each push, in order.
    pushes: Vec<AudioBuffer>,
    tail: AudioBuffer,
}

impl Chunked {
    fn bytes(&self) -> Vec<u8> {
        let mut out: Vec<u8> = self.pushes.iter().flat_map(|b| b.data.clone()).collect();
        out.extend_from_slice(&self.tail.data);
        out
    }
}

/// Feeds the irregular partition with an empty push between chunks. Each push gets exactly the
/// native bound as budget after a rejected attempt one frame short (whenever the bound is
/// positive), so a rejection must leave the stream untouched.
fn chunked(src: &AudioBuffer, out_rate: u32) -> Chunked {
    let mut rs = Pcm16StereoResampler::new(native(), src.sample_rate, out_rate).expect("open");
    assert_eq!(
        (rs.input_rate(), rs.output_rate()),
        (src.sample_rate, out_rate)
    );
    let mut pushes = Vec::new();
    let mut start = 0;
    let mut rejected = 0;
    for n in partition(src.frame_count()) {
        let chunk = slice(src, start, n);
        let bound = rs.output_bound(n).expect("bound");
        if bound > 0 {
            let err = rs
                .push(&chunk, bound - 1)
                .expect_err("budget one frame short");
            assert!(
                matches!(&err, FfmpegError::InvalidInput(m) if m.contains("budget")),
                "{err}"
            );
            rejected += 1;
        }
        let out = rs.push(&chunk, bound).expect("push");
        assert_chunk(&out, out_rate);
        assert!(out.frame_count() <= bound);
        pushes.push(out);
        let none = rs.push(&empty(src.sample_rate), 0).expect("empty push");
        assert_chunk(&none, out_rate);
        assert!(none.data.is_empty(), "an empty push must be a no-op");
        start += n;
    }
    assert_eq!(start, src.frame_count());
    assert!(
        rejected > 100,
        "only {rejected} budget rejections exercised"
    );
    assert!(!rs.is_finished());
    let drain = rs.output_bound(0).expect("drain bound");
    assert!(drain > 0, "the filter must hold delayed samples");
    rs.finish(drain - 1)
        .expect_err("drain budget one frame short");
    assert!(
        !rs.is_finished(),
        "a rejected finish must keep the stream open"
    );
    let tail = rs.finish(drain).expect("finish");
    assert_chunk(&tail, out_rate);
    assert!(rs.is_finished());
    assert!(
        rs.finish(drain).is_err(),
        "a second finish must not drain again"
    );
    assert!(rs.push(&slice(src, 0, 1), 64).is_err(), "push after finish");
    Chunked { pushes, tail }
}

fn check_direction(in_rate: u32, out_rate: u32) -> Vec<u8> {
    let src = source(in_rate);
    let reference = whole(&src, out_rate);
    assert_eq!(
        reference.len(),
        out_rate as usize * 4,
        "one second must resample to exactly one second"
    );
    let offline = native()
        .resample_audio_buffer(&src, out_rate, 2, AudioSampleFormat::I16)
        .expect("offline conversion");
    assert!(
        offline.data == reference,
        "streaming whole-take conversion differs from resample_audio_buffer"
    );

    // A fresh offline context per chunk loses filter history and phase, so this comparison
    // can tell a persistent stream from per-call conversion.
    let mut per_call = Vec::new();
    let mut start = 0;
    for n in partition(src.frame_count()) {
        let out = native()
            .resample_audio_buffer(&slice(&src, start, n), out_rate, 2, AudioSampleFormat::I16)
            .expect("offline chunk");
        per_call.extend(out.data);
        start += n;
    }
    assert!(
        per_call != reference,
        "per-call conversion unexpectedly matches"
    );

    let run = chunked(&src, out_rate);
    let before_finish: usize = run.pushes.iter().map(AudioBuffer::frame_count).sum();
    assert!(
        before_finish > out_rate as usize * 9 / 10,
        "only {before_finish} frames before finish"
    );
    assert!(
        run.pushes[..4].iter().any(|b| b.frame_count() > 0),
        "output must start within the first chunk cycle"
    );
    assert!(run.tail.frame_count() > 0);
    let got = run.bytes();
    assert_eq!(got.len(), reference.len(), "final frame count");
    if got != reference {
        let (g, r) = (samples(&got), samples(&reference));
        let i = g.iter().zip(&r).position(|(a, b)| a != b).unwrap_or(0);
        panic!(
            "chunked output differs at frame {} channel {}: {} != {}",
            i / 2,
            i % 2,
            g[i],
            r[i]
        );
    }

    // The impulses survive: each channel peaks well above its tone, with opposite signs.
    let s = samples(&got);
    let left_max = s.iter().step_by(2).copied().max().unwrap_or(0);
    let right_min = s.iter().skip(1).step_by(2).copied().min().unwrap_or(0);
    assert!(left_max > 8_000, "left impulse peak {left_max}");
    assert!(right_min < -7_000, "right impulse trough {right_min}");
    got
}

#[test]
fn traced_staged_swresample_is_major_7() {
    let info = native().info();
    assert_eq!(info.versions.swresample.major, EXPECTED_SWRESAMPLE_MAJOR);
    assert_eq!(EXPECTED_SWRESAMPLE_MAJOR, 7);
    assert!(
        info.bin_dir.join("libswresample.so.7").exists() || cfg!(not(target_os = "linux")),
        "{} has no libswresample.so.7",
        info.bin_dir.display()
    );
}

#[test]
fn traced_chunked_44100_to_48000_matches_one_conversion() {
    check_direction(44_100, 48_000);
}

#[test]
fn traced_chunked_48000_to_44100_matches_one_conversion() {
    check_direction(48_000, 44_100);
}

#[test]
fn traced_chunked_48k_output_round_trips_as_flac_in_matroska() {
    let registry = CodecRegistry::royalty_free_only();
    for direction in [CodecDirection::Encode, CodecDirection::Decode] {
        assert_eq!(
            registry.selected_backend(CodecId::Audio(AudioCodec::Flac), direction),
            Some(CodecBackendId::FfmpegRoyaltyFree),
            "{direction:?}"
        );
    }
    let src = source(44_100);
    let run = chunked(&src, 48_000);
    let expected = samples(&run.bytes());
    assert_eq!(expected.len(), 96_000);

    let tmp = TempDir::new("flac");
    let path = tmp.path.join("take.mkv");
    let cfg = AudioStreamConfig::encode(AudioCodec::Flac, 48_000, 2, AudioSampleFormat::I16);
    let mut writer = MediaStreamWriter::create_with_registry(
        &registry,
        &path,
        Some("matroska"),
        None,
        Some(&cfg),
    )
    .expect("audio-only writer through the royalty-free-only registry");
    assert_eq!(
        writer.audio_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    let mut fed = 0;
    for chunk in run.pushes.iter().chain(std::iter::once(&run.tail)) {
        if chunk.data.is_empty() {
            continue;
        }
        writer.write_audio(chunk).expect("write resampled chunk");
        fed += 1;
    }
    assert!(fed > 100, "only {fed} chunks written");
    writer.finish().expect("finish writer");

    let mut reader = AudioStreamReader::open_with_registry(
        &registry,
        &path,
        &DecodeLimits::standard_4k(),
        StreamReaderOptions::default(),
    )
    .expect("reopen take");
    assert_eq!(reader.backend(), CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(reader.track().codec, CodecId::Audio(AudioCodec::Flac));
    let mut decoded = Vec::new();
    while let Some(buf) = reader.next_audio().expect("decode") {
        assert_eq!((buf.sample_rate, buf.channels), (48_000, 2));
        match buf.format {
            AudioSampleFormat::I16 => decoded.extend(samples(&buf.data)),
            AudioSampleFormat::I32 => decoded.extend(
                buf.data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| (i32::from_le_bytes(*c) >> 16) as i16),
            ),
            other => panic!("unexpected decoded format {other:?}"),
        }
    }
    assert_eq!(decoded.len(), expected.len(), "decoded sample count");
    assert!(decoded == expected, "FLAC round trip is not lossless");
}

#[test]
fn traced_rejects_bad_configuration_and_chunks() {
    for (i, o) in [
        (0, 48_000),
        (44_100, 0),
        (u32::MAX, 48_000),
        (44_100, 1 << 31),
    ] {
        let err = Pcm16StereoResampler::new(native(), i, o).expect_err("invalid rate");
        assert!(
            matches!(err, FfmpegError::InvalidInput(_)),
            "{i}->{o}: {err}"
        );
    }

    let src = source(44_100);
    let mut rs = Pcm16StereoResampler::new(native(), 44_100, 48_000).expect("open");
    let reference = whole(&slice(&src, 0, 2_000), 48_000);

    let rejects = [
        (
            "misaligned",
            AudioBuffer {
                data: vec![0; 6],
                ..empty(44_100)
            },
        ),
        (
            "changed rate",
            slice(
                &AudioBuffer {
                    sample_rate: 48_000,
                    ..src.clone()
                },
                0,
                64,
            ),
        ),
        (
            "mono",
            AudioBuffer {
                channels: 1,
                ..slice(&src, 0, 64)
            },
        ),
        (
            "float",
            AudioBuffer {
                format: AudioSampleFormat::F32,
                ..slice(&src, 0, 64)
            },
        ),
        ("empty at changed rate", empty(48_000)),
    ];
    let mut out = Vec::new();
    for (k, (what, bad)) in rejects.iter().enumerate() {
        let err = rs.push(bad, 1 << 20).expect_err(what);
        assert!(matches!(err, FfmpegError::InvalidInput(_)), "{what}: {err}");
        out.extend(
            rs.push(&slice(&src, k * 400, 400), 1 << 20)
                .expect("push")
                .data,
        );
    }
    let err = rs
        .push(&slice(&src, 2_000, 400), 0)
        .expect_err("zero budget");
    assert!(
        matches!(&err, FfmpegError::InvalidInput(m) if m.contains("budget")),
        "{err}"
    );
    let err = rs.finish(0).expect_err("zero drain budget");
    assert!(
        matches!(&err, FfmpegError::InvalidInput(m) if m.contains("budget")),
        "{err}"
    );
    out.extend(rs.finish(1 << 20).expect("finish").data);
    // Every rejection left the stream exactly where it was.
    assert_eq!(out, reference, "rejections changed the converted audio");
    assert!(rs.finish(1 << 20).is_err(), "no second tail");
    assert!(
        rs.push(&empty(44_100), 0).is_err(),
        "empty push after finish"
    );
    assert!(rs.output_bound(0).is_err(), "bound after finish");
}

fn byte_limit_error(err: &FfmpegError) -> bool {
    matches!(err, FfmpegError::InvalidInput(m) if m.contains("packed byte limit"))
}

/// AR-G606: `libswresample` sizes packed copies in signed `int` bytes, so at 48 -> 48 kHz a
/// 2 GiB chunk (536,870,912 frames) used to "succeed" with zeroed samples. Chunks and bounds
/// above `i32::MAX` bytes are now refused before any allocation or conversion. The large
/// buffers are zero-initialized (`calloc`) and never touched, so the test stays fast.
#[test]
fn rejects_chunks_past_the_signed_packed_byte_limit() {
    assert_eq!(PCM16_STEREO_MAX_CHUNK_FRAMES, 536_870_911);
    assert!(PCM16_STEREO_MAX_CHUNK_FRAMES * 4 <= i32::MAX as usize);
    assert!((PCM16_STEREO_MAX_CHUNK_FRAMES + 1) * 4 > i32::MAX as usize);

    let mut rs = Pcm16StereoResampler::new(native(), 48_000, 48_000).expect("open");
    let limit = PCM16_STEREO_MAX_CHUNK_FRAMES;
    let bound = rs.output_bound(limit).expect("bound at the limit");
    assert!(bound <= limit, "equal-rate bound {bound} past the limit");
    for frames in [limit + 1, 1 << 29, i32::MAX as usize] {
        let err = rs.output_bound(frames).expect_err("bound past the limit");
        assert!(byte_limit_error(&err), "{frames}: {err}");
    }

    // The reviewer's 2 GiB chunk is refused, with any budget, before conversion.
    let mut over = empty(48_000);
    over.data = vec![0; (limit + 1) * 4];
    let err = rs.push(&over, usize::MAX).expect_err("2 GiB chunk");
    assert!(byte_limit_error(&err), "{err}");
    // One frame less passes the byte limit and reaches the budget check instead.
    over.data.truncate(limit * 4);
    let err = rs.push(&over, 0).expect_err("zero budget");
    assert!(
        matches!(&err, FfmpegError::InvalidInput(m) if m.contains("budget")),
        "{err}"
    );
    drop(over);

    // Upsampling: an input under the limit whose output bound is past it is refused too.
    let mut up = Pcm16StereoResampler::new(native(), 48_000, 96_000).expect("open up");
    let err = up
        .output_bound(limit / 2 + 1_024)
        .expect_err("doubled bound");
    assert!(byte_limit_error(&err), "{err}");
    let ok = up
        .output_bound(limit / 4)
        .expect("bound well under the limit");
    assert!(ok <= limit);

    // Refusals leave both streams usable and exact.
    let src = source(48_000);
    let reference = whole(&slice(&src, 0, 4_800), 48_000);
    let mut out = rs.push(&slice(&src, 0, 4_800), 1 << 20).expect("push").data;
    out.extend(rs.finish(1 << 20).expect("finish").data);
    assert_eq!(out, reference);
    let reference = whole(&slice(&src, 0, 4_800), 96_000);
    let mut out = up.push(&slice(&src, 0, 4_800), 1 << 20).expect("push").data;
    out.extend(up.finish(1 << 20).expect("finish").data);
    assert_eq!(out, reference);
}

/// Number of `traced_` tests the strace run must execute.
#[cfg(target_os = "linux")]
const TRACED_TESTS: usize = 5;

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
        "/dev/dri/renderD128",
    ] {
        assert!(forbidden_gpu_path(p), "{p} must be flagged");
    }
    for p in [
        "/opt/sdk/lib/libswresample.so.7",
        "/usr/lib/libvalgrind.so",
        "/dev/null",
    ] {
        assert!(!forbidden_gpu_path(p), "{p} must not be flagged");
    }
    assert!(successful_open(
        r#"42 openat(AT_FDCWD, "/x/libswresample.so.7", O_RDONLY|O_CLOEXEC) = 3"#
    ));
    assert!(!successful_open(
        r#"42 openat(AT_FDCWD, "/x/libswresample.so.7", O_RDONLY) = -1 ENOENT (No such file or directory)"#
    ));
    assert!(!successful_open(
        r#"42 statx(AT_FDCWD, "/x/libswresample.so.7", AT_STATX_SYNC_AS_STAT, STATX_ALL, {}) = 0"#
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn strace_resample_run_never_opens_gpu_drivers() {
    use std::process::Command;

    let staged = native()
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
    let (mut swresample, mut avcodec) = (false, false);
    let mut forbidden = Vec::new();
    for line in text.lines() {
        for p in quoted_paths(line) {
            if forbidden_gpu_path(p) {
                forbidden.push(line.to_string());
            }
            let staged_open = || {
                successful_open(line)
                    && std::path::Path::new(p)
                        .canonicalize()
                        .is_ok_and(|c| c.starts_with(&staged))
            };
            let base = p.rsplit('/').next().unwrap_or(p);
            if base.starts_with("libswresample.so") && staged_open() {
                swresample = true;
            }
            if base.starts_with("libavcodec.so") && staged_open() {
                avcodec = true;
            }
        }
    }
    assert!(
        swresample && avcodec,
        "trace lacks a successful open of the staged libswresample ({swresample}) or \
         libavcodec ({avcodec}) under {}",
        staged.display()
    );
    assert!(
        forbidden.is_empty(),
        "GPU driver access during the resampling run:\n{}",
        forbidden.join("\n")
    );
}
