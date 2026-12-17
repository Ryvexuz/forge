//! Release verification runner for `mediaio` (Node 1.9 m18, m19a, m19).
//!
//! Subcommands:
//! - `play` / `frame`: generate -> H.264 encode -> decode benchmarks (unchanged).
//! - `codec-info`: in-process FFmpeg versions and the codec registry's selected backends,
//!   including active hardware decode backends (NVDEC / VA-API).
//! - `decode-input --input <path>`: decodes a real media file through
//!   `mediaio::pipeline::VideoStreamReader` (hardware-first) and evaluates playback pacing.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use mediaio::codec::{BackendStatus, CodecBackendId, CodecDirection, CodecId, CodecRegistry};
use mediaio::ffmpeg_native::FfmpegNative;
use mediaio::h264::{H264Decoder, decode_h264_stream, encode_h264_annexb, library_info};
use mediaio::limits::DecodeLimits;
use mediaio::pattern::{generate_yuv420_frame, read_index};
use mediaio::pipeline::{StreamReaderOptions, VideoStreamReader};
use mediaio::play::evaluate_playback;
use mediaio::video::VideoFrame;
use mediaio::yuv::{YuvConverter, YuvSpec, yuv420_to_rgba8_into};

struct CommonArgs {
    cmd: String,
    width: u32,
    height: u32,
    frames: u32,
    fps: u32,
    bitrate_kbps: u32,
    buffer_frames: u64,
    p99_max_ms: f64,
    index: u32,
    out: Option<PathBuf>,
    source_out: Option<PathBuf>,
}

fn parse_args() -> Result<CommonArgs, String> {
    let mut it = std::env::args().skip(1);
    let cmd = it
        .next()
        .ok_or_else(|| {
            "usage: mediacheck <play|frame|codec-info|decode-input> [flags]".to_string()
        })?;
    let mut cfg = CommonArgs {
        cmd,
        width: 3840,
        height: 2160,
        frames: 600,
        fps: 30,
        bitrate_kbps: 40_000,
        buffer_frames: 8,
        p99_max_ms: 33.3,
        index: 30,
        out: None,
        source_out: None,
    };

    while let Some(flag) = it.next() {
        let next = |name: &str, iter: &mut dyn Iterator<Item = String>| {
            iter.next().ok_or_else(|| format!("{name} requires a value"))
        };
        match flag.as_str() {
            "--gen-width" => cfg.width = next("--gen-width", &mut it)?.parse().map_err(|_| "bad width")?,
            "--gen-height" => cfg.height = next("--gen-height", &mut it)?.parse().map_err(|_| "bad height")?,
            "--frames" => cfg.frames = next("--frames", &mut it)?.parse().map_err(|_| "bad frames")?,
            "--fps" => cfg.fps = next("--fps", &mut it)?.parse().map_err(|_| "bad fps")?,
            "--bitrate-kbps" => cfg.bitrate_kbps = next("--bitrate-kbps", &mut it)?.parse().map_err(|_| "bad bitrate")?,
            "--buffer-frames" => cfg.buffer_frames = next("--buffer-frames", &mut it)?.parse().map_err(|_| "bad buffer-frames")?,
            "--p99-max-ms" => cfg.p99_max_ms = next("--p99-max-ms", &mut it)?.parse().map_err(|_| "bad p99-max-ms")?,
            "--index" => cfg.index = next("--index", &mut it)?.parse().map_err(|_| "bad index")?,
            "--out" => cfg.out = Some(PathBuf::from(next("--out", &mut it)?)),
            "--source-out" => cfg.source_out = Some(PathBuf::from(next("--source-out", &mut it)?)),
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(cfg)
}

fn write_ppm_rgba(path: &PathBuf, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("ppm.tmp");
    {
        let file = File::create(&tmp).map_err(|e| e.to_string())?;
        let mut w = BufWriter::new(file);
        writeln!(w, "P6\n{width} {height}\n255").map_err(|e| e.to_string())?;
        for px in rgba.as_chunks::<4>().0 {
            w.write_all(&px[0..3]).map_err(|e| e.to_string())?;
        }
        w.flush().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

fn backend_is_hw(reg: &CodecRegistry, codec: CodecId, backend: CodecBackendId) -> bool {
    reg.capability(codec, CodecDirection::Decode)
        .and_then(|cap| cap.attempts.iter().find(|a| a.backend == backend))
        .is_some_and(|a| matches!(a.status, BackendStatus::Available { hw: true }))
}

fn parse_backend(name: &str) -> Result<CodecBackendId, String> {
    [
        CodecBackendId::Nvdec,
        CodecBackendId::VaApi,
        CodecBackendId::MediaFoundation,
        CodecBackendId::OpenH264Cisco,
        CodecBackendId::FfmpegRoyaltyFree,
        CodecBackendId::FfmpegBundledLegacy,
    ]
    .into_iter()
    .find(|b| b.as_str() == name)
    .ok_or_else(|| format!("unknown backend `{name}`"))
}

/// `mediacheck codec-info`: prints in-process FFmpeg versions and every codec capability.
fn codec_info() -> ExitCode {
    let ff = match FfmpegNative::global() {
        Ok(ff) => ff,
        Err(e) => {
            eprintln!("codec-info: FAIL staged LGPL FFmpeg did not load: {e}");
            return ExitCode::from(1);
        }
    };
    let v = &ff.info().versions;
    println!(
        "ffmpeg: {} avutil={} avcodec={} avformat={} swscale={} swresample={}",
        ff.release_version(),
        v.avutil,
        v.avcodec,
        v.avformat,
        v.swscale,
        v.swresample
    );
    let reg = CodecRegistry::global();
    let mut hw_decode = Vec::new();
    for cap in reg.capabilities() {
        let selected = match cap.selected {
            Some(b) => {
                let ver = reg
                    .backend_version(cap.codec, cap.direction)
                    .map_or_else(|| "unknown".to_string(), |(_, v)| v);
                let hw =
                    cap.direction == CodecDirection::Decode && backend_is_hw(reg, cap.codec, b);
                if hw {
                    hw_decode.push(format!("{}={b}", cap.codec));
                }
                format!("{b} {ver} hw={hw}")
            }
            None => "none".to_string(),
        };
        let attempts: Vec<String> = cap
            .attempts
            .iter()
            .map(|a| format!("{}:{:?}", a.backend, a.status))
            .collect();
        println!(
            "codec: {} {} selected={selected} attempts=[{}]",
            cap.codec,
            cap.direction,
            attempts.join(", ")
        );
    }
    println!(
        "codec-info: ok hw_decode=[{}]",
        if hw_decode.is_empty() {
            "none".to_string()
        } else {
            hw_decode.join(",")
        }
    );
    ExitCode::SUCCESS
}

/// `mediacheck decode-input --input <path> [--fps N] [--buffer-frames N] [--p99-max-ms X]
/// [--backend <id>] [--require-hw]`: decodes a real file through `VideoStreamReader`.
fn decode_input(args: &[String]) -> ExitCode {
    let mut input: Option<PathBuf> = None;
    let mut fps: Option<u64> = None;
    let mut buffer_frames = 8_u64;
    let mut p99_max_ms = 33.3_f64;
    let mut backend: Option<CodecBackendId> = None;
    let mut require_hw = false;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} requires a value"))
        };
        let res: Result<(), String> = match flag.as_str() {
            "--input" => value("--input").map(|v| input = Some(PathBuf::from(v))),
            "--fps" => value("--fps").and_then(|v| {
                v.parse()
                    .map(|n| fps = Some(n))
                    .map_err(|_| "bad fps".to_string())
            }),
            "--buffer-frames" => value("--buffer-frames").and_then(|v| {
                v.parse()
                    .map(|n| buffer_frames = n)
                    .map_err(|_| "bad buffer-frames".to_string())
            }),
            "--p99-max-ms" => value("--p99-max-ms").and_then(|v| {
                v.parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .map(|n| p99_max_ms = n)
                    .ok_or_else(|| "bad p99-max-ms (finite, >= 0)".to_string())
            }),
            "--backend" => value("--backend")
                .and_then(|v| parse_backend(&v))
                .map(|b| backend = Some(b)),
            "--require-hw" => {
                require_hw = true;
                Ok(())
            }
            other => Err(format!("unknown flag: {other}")),
        };
        if let Err(msg) = res {
            eprintln!("decode-input: {msg}");
            return ExitCode::from(2);
        }
    }
    let Some(input) = input else {
        eprintln!("decode-input: --input <path> is required");
        return ExitCode::from(2);
    };

    let limits = DecodeLimits::standard_4k();
    let options = StreamReaderOptions {
        backend,
        ..StreamReaderOptions::default()
    };
    let mut reader = match VideoStreamReader::open_with(&input, &limits, options) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("decode-input: FAIL open {}: {e}", input.display());
            return ExitCode::from(1);
        }
    };
    let reg = CodecRegistry::global();
    let codec = reader.track().codec;
    let active = reader.backend();
    let hw = backend_is_hw(reg, codec, active);
    if require_hw && !hw {
        eprintln!("decode-input: FAIL --require-hw but {codec} decodes on {active} (software)");
        return ExitCode::from(1);
    }
    let fps = fps
        .or_else(|| {
            reader
                .track()
                .framerate
                .filter(|r| r.num > 0 && r.den > 0)
                .map(|r| {
                    (u64::try_from(r.num).unwrap_or(30)).div_ceil(u64::try_from(r.den).unwrap_or(1))
                })
        })
        .unwrap_or(30)
        .max(1);

    let converter = YuvConverter::new();
    let mut frame = VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    };
    let mut rgba = Vec::new();
    let mut per_frame_ns = Vec::new();
    let mut prev = Instant::now();
    loop {
        match reader.read_frame_into(&mut frame) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                eprintln!("decode-input: FAIL decode: {e}");
                return ExitCode::from(1);
            }
        }
        let need = (frame.width as usize) * (frame.height as usize) * 4;
        if rgba.len() != need {
            rgba.resize(need, 0);
        }
        if let Err(e) = converter.convert_into(&frame, YuvSpec::BT709_LIMITED, &mut rgba) {
            eprintln!("decode-input: FAIL convert: {e}");
            return ExitCode::from(1);
        }
        let now = Instant::now();
        per_frame_ns.push(now.duration_since(prev).as_nanos() as u64);
        prev = now;
    }
    let report = match evaluate_playback(
        &per_frame_ns,
        fps,
        buffer_frames,
        (p99_max_ms * 1_000_000.0).round() as u64,
    ) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("decode-input: FAIL {e}");
            return ExitCode::from(1);
        }
    };
    let tag = if report.passed { "ok" } else { "FAIL" };
    println!(
        "decode-input: {tag} input={} codec={codec} backend={active} hw={hw} width={} height={} frames={} dropped={} fps={fps} p50_ms={:.2} p99_ms={:.2} max_ms={:.2}",
        input.display(),
        frame.width,
        frame.height,
        report.frames,
        report.dropped,
        (report.p50_ns as f64) / 1e6,
        (report.p99_ns as f64) / 1e6,
        (report.max_ns as f64) / 1e6,
    );
    if report.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("codec-info") => {
            if let Some(extra) = args.get(1) {
                eprintln!("codec-info: unexpected argument: {extra}");
                return ExitCode::from(2);
            }
            return codec_info();
        }
        Some("decode-input") => return decode_input(&args[1..]),
        _ => {}
    }

    let cfg = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("mediacheck: {msg}");
            return ExitCode::from(2);
        }
    };

    let (lib_name, lib_ver) = match library_info() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mediacheck: {e}");
            return ExitCode::from(1);
        }
    };

    // Generate frames into H.264 Annex B stream once before timed playback/dump.
    let mut source_frames = Vec::with_capacity(cfg.frames as usize);
    for i in 0..cfg.frames {
        source_frames.push(generate_yuv420_frame(cfg.width, cfg.height, i));
    }
    let annexb = match encode_h264_annexb(&source_frames, cfg.bitrate_kbps, cfg.fps) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("mediacheck: encode failed: {e}");
            return ExitCode::from(1);
        }
    };

    let limits = DecodeLimits {
        max_width: cfg.width.max(3840),
        max_height: cfg.height.max(2160),
        max_pixels: u64::from(cfg.width) * u64::from(cfg.height),
        max_bytes: annexb.len().max(256 * 1024 * 1024),
        max_frames: u64::from(cfg.frames) + 16,
        ..DecodeLimits::standard_4k()
    };

    let w = cfg.width as usize;
    let h = cfg.height as usize;
    let cw = cfg.width.div_ceil(2) as usize;
    let mut rgba_scratch = vec![0_u8; w * h * 4];

    match cfg.cmd.as_str() {
        "play" => {
            let mut per_frame_ns = Vec::with_capacity(cfg.frames as usize);
            let arc: Arc<[u8]> = Arc::from(annexb);
            let converter = YuvConverter::new();
            let (cw_u, ch_u) = VideoFrame::chroma_dimensions(cfg.width, cfg.height);
            let y_len = w * h;
            let c_len = (cw_u as usize) * (ch_u as usize);

            // Double-buffer VideoFrame allocations so ffmpeg pipe readback runs concurrently with YUV->RGBA conversion.
            let mut frame_a = VideoFrame {
                width: cfg.width,
                height: cfg.height,
                y: vec![0_u8; y_len],
                u: vec![0_u8; c_len],
                v: vec![0_u8; c_len],
                pts: 0,
            };
            let mut frame_b = frame_a.clone();
            frame_a.y.fill(0);
            frame_b.y.fill(0);
            rgba_scratch.fill(0);

            let dec = match H264Decoder::open(arc, &limits) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("play: FAIL {e}");
                    return ExitCode::from(1);
                }
            };

            let (tx_full, rx_full) = std::sync::mpsc::sync_channel::<Result<VideoFrame, String>>(2);
            let (tx_free, rx_free) = std::sync::mpsc::sync_channel::<VideoFrame>(2);
            let _ = tx_free.send(frame_a);
            let _ = tx_free.send(frame_b);

            let reader_handle = std::thread::spawn(move || {
                let mut dec = dec;
                while let Ok(mut buf) = rx_free.recv() {
                    match dec.next_frame_into(&mut buf) {
                        Ok(true) => {
                            if tx_full.send(Ok(buf)).is_err() {
                                break;
                            }
                        }
                        Ok(false) => break,
                        Err(e) => {
                            let _ = tx_full.send(Err(e.to_string()));
                            return Err(e.to_string());
                        }
                    }
                }
                dec.finish().map_err(|e| e.to_string())
            });

            let mut prev = Instant::now();
            while let Ok(item) = rx_full.recv() {
                let fr = match item {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("play: FAIL {e}");
                        return ExitCode::from(1);
                    }
                };
                if let Err(e) = converter.convert_into(
                    &fr,
                    YuvSpec::BT709_LIMITED,
                    &mut rgba_scratch,
                ) {
                    eprintln!("play: FAIL {e}");
                    return ExitCode::from(1);
                }
                let now = Instant::now();
                per_frame_ns.push(now.duration_since(prev).as_nanos() as u64);
                prev = now;
                let _ = tx_free.send(fr);
            }
            drop(tx_free);
            match reader_handle.join() {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    eprintln!("play: FAIL {e}");
                    return ExitCode::from(1);
                }
                Err(_) => {
                    eprintln!("play: FAIL reader panicked");
                    return ExitCode::from(1);
                }
            }

            let p99_limit_ns = (cfg.p99_max_ms * 1_000_000.0).round() as u64;
            let report = match evaluate_playback(
                &per_frame_ns,
                u64::from(cfg.fps),
                cfg.buffer_frames,
                p99_limit_ns,
            ) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("play: FAIL {e}");
                    return ExitCode::from(1);
                }
            };
            let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
            let tag = if report.passed && report.frames == (cfg.frames as usize) {
                "ok"
            } else {
                "FAIL"
            };
            println!(
                "play: {tag} width={} height={} frames={} dropped={} fps={} p50_ms={:.2} p99_ms={:.2} max_ms={:.2} library={} {} threads={}",
                cfg.width,
                cfg.height,
                report.frames,
                report.dropped,
                cfg.fps,
                (report.p50_ns as f64) / 1e6,
                (report.p99_ns as f64) / 1e6,
                (report.max_ns as f64) / 1e6,
                lib_name,
                lib_ver,
                threads
            );
            if tag == "ok" {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        "frame" => {
            if cfg.index >= cfg.frames {
                eprintln!("frame: FAIL index {} >= frames {}", cfg.index, cfg.frames);
                return ExitCode::from(1);
            }
            let mut source_rgba = vec![0_u8; w * h * 4];
            if let Err(e) = yuv420_to_rgba8_into(
                &source_frames[cfg.index as usize],
                YuvSpec::BT709_LIMITED,
                &mut source_rgba,
                w,
                h,
                cw,
            ) {
                eprintln!("frame: FAIL source convert {e}");
                return ExitCode::from(1);
            }

            let mut captured = false;
            if let Err(e) = decode_h264_stream(&annexb, &limits, |frame| {
                if (frame.pts as u32) == cfg.index {
                    yuv420_to_rgba8_into(
                        &frame,
                        YuvSpec::BT709_LIMITED,
                        &mut rgba_scratch,
                        w,
                        h,
                        cw,
                    )
                    .map_err(|err| mediaio::h264::H264Error::ProcessFailed(err.to_string()))?;
                    captured = true;
                }
                Ok(())
            }) {
                eprintln!("frame: FAIL decode {e}");
                return ExitCode::from(1);
            }
            if !captured {
                eprintln!("frame: FAIL index {} missing from decoded stream", cfg.index);
                return ExitCode::from(1);
            }

            if let Some(out) = &cfg.out
                && let Err(e) = write_ppm_rgba(out, cfg.width, cfg.height, &rgba_scratch)
            {
                eprintln!("frame: FAIL write out: {e}");
                return ExitCode::from(1);
            }
            if let Some(src_out) = &cfg.source_out
                && let Err(e) = write_ppm_rgba(src_out, cfg.width, cfg.height, &source_rgba)
            {
                eprintln!("frame: FAIL write source-out: {e}");
                return ExitCode::from(1);
            }

            let read_idx = match read_index(&rgba_scratch, cfg.width, cfg.height) {
                Ok(v) => v,
                Err(e) => {
                    println!(
                        "frame: FAIL index={} read_index=err({e}) width={} height={}",
                        cfg.index, cfg.width, cfg.height
                    );
                    return ExitCode::from(1);
                }
            };
            let ok = read_idx == cfg.index;
            let tag = if ok { "ok" } else { "FAIL" };
            println!(
                "frame: {tag} index={} read_index={read_idx} width={} height={}",
                cfg.index, cfg.width, cfg.height
            );
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        other => {
            eprintln!("mediacheck: unknown subcommand '{other}'");
            ExitCode::from(2)
        }
    }
}
