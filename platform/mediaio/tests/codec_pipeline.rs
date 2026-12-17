//! `mediaio::pipeline` + `Demuxer` seeking tests (GAP3-01, CODEC-design.md §2.1).
//!
//! Covers FFV1/Matroska and the WP-F1 H.264/HEVC `.mp4` fixtures through
//! [`VideoStreamReader`] (sequential decode, keyframe and frame-exact seeking, buffer reuse),
//! FLAC and PCM through [`AudioStreamReader`] (sample-exact seeking and parity), and
//! [`MediaStreamWriter`] A/V round trips.
//!
//! H.264/HEVC hardware: an NVIDIA device node plus `libnvcuvid.so.1` is detected independently
//! of the backend under test. When present, every H.264/HEVC reader must report
//! `CodecBackendId::Nvdec`; when absent the test prints `HARDWARE_ABSENT` and still checks the
//! decoded content with whichever backend the registry selects.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{
    AudioCodec, AudioStreamConfig, CodecBackendId, CodecError, CodecId, VideoCodec,
    VideoStreamConfig,
};
use mediaio::container::{Demuxer, TrackKind, probe_file};
use mediaio::limits::DecodeLimits;
use mediaio::pattern::{generate_yuv420_frame, read_index};
use mediaio::pipeline::{
    AudioStreamReader, MediaStreamWriter, SeekMode, StreamReaderOptions, VideoStreamReader,
};
use mediaio::video::VideoFrame;
use mediaio::yuv::{YuvSpec, yuv420_to_rgba8};

const W: u32 = 256;
const H: u32 = 256;
const SAMPLE_RATE: u32 = 48_000;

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
            "broadsword_mediaio_pipeline_{tag}_{}_{seq}_{nanos}",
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

/// Independent raw OS check for NVIDIA NVDEC hardware (never consults the backend under test).
#[cfg(target_os = "linux")]
fn nvidia_hardware() -> Result<(), String> {
    let device = ["/dev/nvidia0", "/dev/nvidiactl"]
        .into_iter()
        .any(|p| Path::new(p).exists());
    let lib = [
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib64",
        "/usr/lib",
        "/usr/lib/aarch64-linux-gnu",
    ]
    .iter()
    .any(|d| Path::new(d).join("libnvcuvid.so.1").exists());
    match (device, lib) {
        (true, true) => Ok(()),
        (false, _) => Err("no /dev/nvidia0 or /dev/nvidiactl device node".into()),
        (_, false) => Err("no libnvcuvid.so.1 in the system library directories".into()),
    }
}

#[cfg(not(target_os = "linux"))]
fn nvidia_hardware() -> Result<(), String> {
    Err("NVDEC backend is Linux-only in this build".into())
}

fn sine_i16_stereo(frames: usize) -> AudioBuffer {
    let mut data = Vec::with_capacity(frames * 4);
    for i in 0..frames {
        let t = i as f64 / f64::from(SAMPLE_RATE);
        let l = (12_000.0 * (std::f64::consts::TAU * 440.0 * t).sin()).round() as i16;
        // Ramp on the right channel makes every sample position distinguishable.
        let r = ((i % 30_000) as i32 - 15_000) as i16;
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

/// Converts a decoded buffer to interleaved i16 samples (FLAC/PCM decode to s16 or s32).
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

fn write_ffv1_mkv(path: &Path, frames: u32) -> Vec<VideoFrame> {
    let cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, W, H, 30);
    let mut writer =
        MediaStreamWriter::create(path, Some("matroska"), Some(&cfg), None).expect("FFV1 writer");
    assert_eq!(
        writer.video_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(writer.audio_backend(), None);
    let mut src = Vec::new();
    for i in 0..frames {
        let mut f = generate_yuv420_frame(W, H, i);
        f.pts = i64::from(i);
        writer.write_video_frame(&f).expect("write FFV1 frame");
        src.push(f);
    }
    assert_eq!(writer.video_frames_written(), u64::from(frames));
    writer.finish().expect("finish FFV1 writer");
    src
}

fn frame_index(frame: &VideoFrame) -> u32 {
    let rgba = yuv420_to_rgba8(frame, YuvSpec::BT709_LIMITED).expect("yuv -> rgba");
    read_index(&rgba, frame.width, frame.height).expect("read_index")
}

fn read_all(reader: &mut VideoStreamReader) -> Vec<VideoFrame> {
    let mut out = Vec::new();
    while let Some(f) = reader.next_frame().expect("decode frame") {
        out.push(f.clone());
    }
    out
}

#[test]
fn ffv1_mkv_reader_decodes_seeks_and_reuses_buffers() {
    let tmp = TempDir::new("ffv1");
    let path = tmp.path.join("pattern.mkv");
    let src = write_ffv1_mkv(&path, 8);
    let limits = DecodeLimits::standard_4k();

    let mut reader = VideoStreamReader::open(&path, &limits).expect("open FFV1 reader");
    assert_eq!(reader.backend(), CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(reader.track().codec, CodecId::Video(VideoCodec::Ffv1));
    assert_eq!((reader.config().width, reader.config().height), (W, H));

    // Sequential decode into one reusable frame: lossless, monotonic PTS, no reallocation.
    let mut frame = VideoFrame {
        width: W,
        height: H,
        y: vec![0; (W * H) as usize],
        u: vec![0; (W * H / 4) as usize],
        v: vec![0; (W * H / 4) as usize],
        pts: 0,
    };
    let y_ptr = frame.y.as_ptr();
    let mut pts = Vec::new();
    while reader.read_frame_into(&mut frame).expect("decode") {
        let i = pts.len();
        assert_eq!(frame.y.as_ptr(), y_ptr, "frame {i}: Y plane reallocated");
        assert_eq!(frame.y, src[i].y, "frame {i}: FFV1 luma not lossless");
        assert_eq!(frame.u, src[i].u, "frame {i}: FFV1 Cb not lossless");
        assert_eq!(frame.v, src[i].v, "frame {i}: FFV1 Cr not lossless");
        assert_eq!(frame_index(&frame), i as u32);
        pts.push(frame.pts);
    }
    assert_eq!(pts.len(), 8);
    assert!(
        pts.windows(2).all(|w| w[0] < w[1]),
        "non-monotonic PTS {pts:?}"
    );
    // End of stream stays at end of stream.
    assert!(!reader.read_frame_into(&mut frame).expect("eof"));

    // Frame-exact seek backwards from EOF.
    reader
        .seek_to_pts(pts[5], SeekMode::Exact)
        .expect("seek exact");
    let f = reader
        .next_frame()
        .expect("decode")
        .expect("frame after seek");
    assert_eq!(f.pts, pts[5]);
    assert_eq!(frame_index(f), 5);
    assert_eq!(f.y, src[5].y);

    // Keyframe seek (FFV1 is intra-only, so the keyframe is the target itself).
    reader
        .seek_to_pts(pts[3], SeekMode::Keyframe)
        .expect("seek keyframe");
    let f = reader
        .next_frame()
        .expect("decode")
        .expect("frame after seek");
    assert!(
        f.pts <= pts[3],
        "keyframe landed after target: {} > {}",
        f.pts,
        pts[3]
    );
    assert_eq!(frame_index(f), 3);

    // Seek to the last frame and drain to the exact end.
    reader
        .seek_to_pts(pts[7], SeekMode::Exact)
        .expect("seek last");
    let tail = read_all(&mut reader);
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].pts, pts[7]);

    // Seek by microseconds, derived from the container's own timestamps (Matroska stores
    // milliseconds, so frame 2 sits at 67 ms rather than 66.667 ms).
    let tb = reader.track().time_base;
    let pts_to_us = |p: i64| p * i64::from(tb.num) * 1_000_000 / i64::from(tb.den);
    reader
        .seek_to_timestamp_us(pts_to_us(pts[2]), SeekMode::Exact)
        .expect("seek us");
    let f = reader
        .next_frame()
        .expect("decode")
        .expect("frame after us seek");
    assert_eq!(frame_index(f), 2, "seek to frame 2's own timestamp");
    reader
        .seek_to_timestamp_us(pts_to_us(pts[2]) + 1_000, SeekMode::Exact)
        .expect("seek us");
    let f = reader
        .next_frame()
        .expect("decode")
        .expect("frame after us seek");
    assert_eq!(frame_index(f), 3, "first frame after frame 2's timestamp");
    assert!(reader.seek_to_timestamp_us(-1, SeekMode::Exact).is_err());

    // Rewind returns the whole stream again; backend never changes across seeks.
    reader.rewind().expect("rewind");
    let all = read_all(&mut reader);
    assert_eq!(all.len(), 8);
    assert_eq!(all.iter().map(|f| f.pts).collect::<Vec<_>>(), pts);
    assert_eq!(reader.backend(), CodecBackendId::FfmpegRoyaltyFree);

    // The demuxer itself resumes sequential packet reading after a seek.
    let mut demux = Demuxer::open(&path, &limits).expect("open demuxer");
    let sidx = demux.info().first_video().unwrap().stream_index;
    while demux.next_packet().expect("packet").is_some() {}
    demux.seek_to_pts(sidx, pts[6]).expect("demuxer seek");
    let p = demux
        .next_packet()
        .expect("packet")
        .expect("packet after seek");
    assert_eq!(p.pts, pts[6]);
    assert!(p.is_keyframe);
    assert_eq!(
        std::iter::from_fn(|| demux.next_packet().unwrap()).count(),
        1
    );
    demux.seek_to_timestamp_us(0).expect("seek start");
    assert_eq!(demux.next_packet().unwrap().unwrap().pts, pts[0]);
    assert!(
        demux.seek_to_pts(99, 0).is_err(),
        "out-of-range stream index"
    );
    assert!(demux.seek_to_timestamp_us(-5).is_err());
}

fn check_hw_mp4_fixture(name: &str, codec: VideoCodec) {
    let path = fixture(name);
    let limits = DecodeLimits::standard_4k();
    let hw = nvidia_hardware();
    let mut reader = VideoStreamReader::open(&path, &limits).expect("open fixture reader");
    assert_eq!(reader.track().codec, CodecId::Video(codec));
    match &hw {
        Ok(()) => assert_eq!(
            reader.backend(),
            CodecBackendId::Nvdec,
            "{name}: NVIDIA hardware present but reader picked {}",
            reader.backend()
        ),
        Err(reason) => eprintln!(
            "HARDWARE_ABSENT: {name}: {reason}; decoding with {}",
            reader.backend()
        ),
    }
    let backend = reader.backend();

    // Automatic mp4 -> Annex B bitstream filtering yields Annex B extradata.
    let ext = &reader.config().extradata;
    assert!(
        ext.starts_with(&[0, 0, 0, 1]) || ext.starts_with(&[0, 0, 1]),
        "{name}: extradata not converted to Annex B"
    );

    let frames = read_all(&mut reader);
    assert_eq!(frames.len(), 4, "{name}: expected 4 frames");
    let idx: Vec<u32> = frames.iter().map(frame_index).collect();
    assert_eq!(idx, [0, 1, 2, 3], "{name}: read_index order");
    let pts: Vec<i64> = frames.iter().map(|f| f.pts).collect();
    assert!(pts.windows(2).all(|w| w[0] < w[1]), "{name}: PTS {pts:?}");

    // Only frame 0 is a keyframe (gopLength=4): a keyframe seek to frame 2 lands on frame 0.
    reader
        .seek_to_pts(pts[2], SeekMode::Keyframe)
        .expect("keyframe seek");
    let f = reader.next_frame().expect("decode").expect("frame");
    assert!(f.pts <= pts[2], "{name}: keyframe landed after target");
    assert_eq!(f.pts, pts[0], "{name}: expected landing on the IDR frame");
    assert_eq!(frame_index(f), 0);

    // Frame-exact seek decodes forward and returns exactly frame 2, then 3, then EOF.
    reader
        .seek_to_pts(pts[2], SeekMode::Exact)
        .expect("exact seek");
    let rest = read_all(&mut reader);
    assert_eq!(rest.iter().map(frame_index).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(rest[0].pts, pts[2]);

    // Exact seek to a target between frames lands on the next frame.
    reader
        .seek_to_pts(pts[0] + 1, SeekMode::Exact)
        .expect("between-frame seek");
    let f = reader.next_frame().expect("decode").expect("frame");
    assert_eq!(frame_index(f), 1);
    assert_eq!(
        reader.backend(),
        backend,
        "{name}: backend changed across seeks"
    );
}

#[test]
fn h264_mp4_fixture_reader_uses_nvdec_and_seeks_exactly() {
    check_hw_mp4_fixture("pattern_256x256_4f.mp4", VideoCodec::H264);
}

#[test]
fn hevc_mp4_fixture_reader_uses_nvdec_and_seeks_exactly() {
    check_hw_mp4_fixture("pattern_256x256_4f_hevc.mp4", VideoCodec::Hevc);
}

fn write_audio_only(path: &Path, format: &str, codec: AudioCodec, src: &AudioBuffer) {
    let cfg = AudioStreamConfig::encode(codec, SAMPLE_RATE, 2, AudioSampleFormat::I16);
    let mut writer =
        MediaStreamWriter::create(path, Some(format), None, Some(&cfg)).expect("audio writer");
    assert_eq!(
        writer.audio_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    // Submit in uneven chunks to exercise the encoder FIFO.
    let bpf = 4;
    let mut off = 0;
    for chunk_frames in [1000_usize, 4096, 333, 20_000].iter().cycle() {
        if off >= src.data.len() {
            break;
        }
        let end = (off + chunk_frames * bpf).min(src.data.len());
        writer
            .write_audio(&AudioBuffer {
                data: src.data[off..end].to_vec(),
                ..src.clone()
            })
            .expect("write audio");
        off = end;
    }
    writer.finish().expect("finish audio writer");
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

fn check_audio_round_trip(tag: &str, format: &str, ext: &str, codec: AudioCodec) {
    let tmp = TempDir::new(tag);
    let path = tmp.path.join(format!("tone.{ext}"));
    let total_frames = 2 * SAMPLE_RATE as usize + 777;
    let src_buf = sine_i16_stereo(total_frames);
    let src = to_i16(&src_buf);
    write_audio_only(&path, format, codec, &src_buf);

    let limits = DecodeLimits::standard_4k();
    let info = probe_file(&path, &limits).expect("probe");
    assert!(info.first_video().is_none());
    assert_eq!(info.first_audio().unwrap().codec, CodecId::Audio(codec));
    assert!(
        matches!(
            VideoStreamReader::open(&path, &limits),
            Err(CodecError::Container(_))
        ),
        "{tag}: audio-only file must not open a video reader"
    );

    let mut reader = AudioStreamReader::open(&path, &limits).expect("open audio reader");
    assert_eq!(reader.backend(), CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(reader.track().kind, TrackKind::Audio);
    let decoded = read_all_audio(&mut reader);
    assert_eq!(decoded.len(), src.len(), "{tag}: sample count");
    assert!(decoded == src, "{tag}: lossless sample parity");
    assert_eq!(reader.sample_position(), Some(total_frames as i64));

    for target in [0_usize, 1, 12_345, 48_000, 70_001, total_frames - 500] {
        reader
            .seek_to_sample(target as i64)
            .unwrap_or_else(|e| panic!("{tag}: seek {target}: {e}"));
        let n = 2_000.min(total_frames - target);
        let got = read_n_audio(&mut reader, n);
        assert!(
            got == src[target * 2..(target + n) * 2],
            "{tag}: samples after seek to {target} differ"
        );
    }

    // Seek by time: 1.5 s -> sample 72_000.
    reader.seek_to_timestamp_us(1_500_000).expect("seek us");
    let got = read_n_audio(&mut reader, 100);
    assert!(got == src[72_000 * 2..72_100 * 2], "{tag}: time seek");
    assert!(reader.seek_to_sample(-1).is_err());

    // Seek to the end then drain exactly the tail.
    reader
        .seek_to_sample(total_frames as i64 - 10)
        .expect("seek tail");
    assert_eq!(read_all_audio(&mut reader), src[(total_frames - 10) * 2..]);

    reader.rewind().expect("rewind");
    assert!(read_all_audio(&mut reader) == src, "{tag}: rewind parity");
}

#[test]
fn flac_mkv_audio_reader_sample_exact_seek_and_parity() {
    check_audio_round_trip("flac", "matroska", "mkv", AudioCodec::Flac);
}

#[test]
fn pcm_wav_audio_reader_sample_exact_seek_and_parity() {
    check_audio_round_trip("pcm", "wav", "wav", AudioCodec::PcmS16Le);
}

#[test]
fn media_stream_writer_av_round_trip() {
    let tmp = TempDir::new("av");
    let path = tmp.path.join("av.mkv");
    let vcfg = VideoStreamConfig::encode(VideoCodec::Ffv1, W, H, 30);
    let acfg = AudioStreamConfig::encode(AudioCodec::Flac, SAMPLE_RATE, 2, AudioSampleFormat::I16);
    let mut writer = MediaStreamWriter::create(&path, Some("matroska"), Some(&vcfg), Some(&acfg))
        .expect("A/V writer");

    // 6 video frames at 30 fps = 0.2 s; 1600 audio frames per video frame.
    let audio_src = sine_i16_stereo(6 * 1600);
    let mut video_src = Vec::new();
    for i in 0..6_u32 {
        let mut f = generate_yuv420_frame(W, H, i);
        f.pts = i64::from(i);
        writer.write_video_frame(&f).expect("write video");
        let a = (i as usize) * 1600 * 4;
        writer
            .write_audio(&AudioBuffer {
                data: audio_src.data[a..a + 1600 * 4].to_vec(),
                ..audio_src.clone()
            })
            .expect("write audio");
        video_src.push(f);
    }

    // Mismatched audio buffers are rejected without corrupting the stream.
    let bad = AudioBuffer {
        sample_rate: 44_100,
        ..audio_src.clone()
    };
    assert!(matches!(
        writer.write_audio(&bad),
        Err(CodecError::Container(_))
    ));
    writer.finish().expect("finish A/V writer");

    let limits = DecodeLimits::standard_4k();
    let info = probe_file(&path, &limits).expect("probe A/V");
    assert_eq!(info.tracks.len(), 2);

    let mut vr = VideoStreamReader::open(&path, &limits).expect("video reader");
    let frames = read_all(&mut vr);
    assert_eq!(frames.len(), 6);
    for (i, (d, s)) in frames.iter().zip(&video_src).enumerate() {
        assert_eq!(d.y, s.y, "video frame {i} not lossless");
        assert_eq!(frame_index(d), i as u32);
    }

    let mut ar = AudioStreamReader::open_with(
        &path,
        &limits,
        StreamReaderOptions {
            stream_index: Some(info.first_audio().unwrap().stream_index),
            ..StreamReaderOptions::default()
        },
    )
    .expect("audio reader");
    let src = to_i16(&audio_src);
    assert!(read_all_audio(&mut ar) == src, "A/V audio parity");
    ar.seek_to_sample(4_000).expect("seek A/V audio");
    assert!(read_n_audio(&mut ar, 1_000) == src[8_000..10_000]);

    // A video stream index is not an audio track.
    let v_idx = info.first_video().unwrap().stream_index;
    assert!(
        AudioStreamReader::open_with(
            &path,
            &limits,
            StreamReaderOptions {
                stream_index: Some(v_idx),
                ..StreamReaderOptions::default()
            },
        )
        .is_err()
    );
}

#[test]
fn media_stream_writer_rejects_missing_streams() {
    let tmp = TempDir::new("neg");
    assert!(matches!(
        MediaStreamWriter::create(&tmp.path.join("none.mkv"), Some("matroska"), None, None),
        Err(CodecError::Container(_))
    ));
    let acfg = AudioStreamConfig::encode(AudioCodec::Flac, SAMPLE_RATE, 2, AudioSampleFormat::I16);
    let mut writer = MediaStreamWriter::create(
        &tmp.path.join("audio.mkv"),
        Some("matroska"),
        None,
        Some(&acfg),
    )
    .expect("audio-only writer");
    let f = generate_yuv420_frame(W, H, 0);
    assert!(matches!(
        writer.write_video_frame(&f),
        Err(CodecError::Container(_))
    ));
    writer
        .write_audio(&sine_i16_stereo(4800))
        .expect("write audio");
    writer.finish().expect("finish");
    assert!(
        VideoStreamReader::open(&tmp.path.join("missing.mkv"), &DecodeLimits::standard_4k())
            .is_err()
    );
}

/// A symlink at the output path (live or dangling) is refused before FFmpeg opens it, and the
/// link target is neither modified nor created.
#[cfg(unix)]
#[test]
fn media_stream_writer_refuses_symlinked_output() {
    let tmp = TempDir::new("symlink");
    let cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, W, H, 30);

    let target = tmp.path.join("victim.bin");
    std::fs::write(&target, b"do not overwrite").expect("write victim");
    let link = tmp.path.join("out.mkv");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    let err = MediaStreamWriter::create(&link, Some("matroska"), Some(&cfg), None)
        .err()
        .expect("symlinked output must be refused");
    assert!(
        matches!(&err, CodecError::Container(m) if m.contains("link")),
        "{err}"
    );
    assert_eq!(
        std::fs::read(&target).expect("read victim"),
        b"do not overwrite"
    );

    let missing = tmp.path.join("created-through-link.bin");
    let dangling = tmp.path.join("dangling.mkv");
    std::os::unix::fs::symlink(&missing, &dangling).expect("dangling symlink");
    assert!(matches!(
        MediaStreamWriter::create(&dangling, Some("matroska"), Some(&cfg), None),
        Err(CodecError::Container(_))
    ));
    assert!(!missing.exists(), "dangling link target was created");

    // A regular output path in the same directory still works.
    write_ffv1_mkv(&tmp.path.join("plain.mkv"), 2);
}

/// Corrupt and truncated containers fail cleanly in both stream readers.
#[test]
fn stream_readers_reject_corrupt_and_truncated_containers() {
    let tmp = TempDir::new("corrupt");
    let limits = DecodeLimits::standard_4k();

    let garbage = tmp.path.join("garbage.mkv");
    let noise: Vec<u8> = (0..4096_u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(&garbage, &noise).expect("write garbage");
    assert!(VideoStreamReader::open(&garbage, &limits).is_err());
    assert!(AudioStreamReader::open(&garbage, &limits).is_err());

    let empty = tmp.path.join("empty.mkv");
    std::fs::write(&empty, b"").expect("write empty");
    assert!(VideoStreamReader::open(&empty, &limits).is_err());
    assert!(AudioStreamReader::open(&empty, &limits).is_err());

    // A valid FFV1 file cut to its header: opening may succeed, but decoding must not yield the
    // full stream or panic.
    let full = tmp.path.join("full.mkv");
    write_ffv1_mkv(&full, 8);
    let bytes = std::fs::read(&full).expect("read full");
    let cut = tmp.path.join("cut.mkv");
    std::fs::write(&cut, &bytes[..bytes.len() / 3]).expect("write truncated");
    match VideoStreamReader::open(&cut, &limits) {
        Err(_) => {}
        Ok(mut reader) => {
            let mut decoded = 0;
            while let Ok(Some(_)) = reader.next_frame() {
                decoded += 1;
            }
            assert!(decoded < 8, "truncated file decoded all {decoded} frames");
        }
    }
}
