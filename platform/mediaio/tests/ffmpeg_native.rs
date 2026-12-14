use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use foundation::native::{NativeError, NativeLib, NativeLocator};
use mediaio::ffmpeg_native::{
    EncodeConfig, FfmpegError, FfmpegNative, MIN_AVCODEC_MAJOR, MIN_AVFORMAT_MAJOR,
    MIN_AVUTIL_MAJOR, MIN_SWRESAMPLE_MAJOR, MIN_SWSCALE_MAJOR, demux_decode_yuv420_from_file,
    encode_mux_yuv420_to_file, library_info,
};
use mediaio::limits::DecodeLimits;
use mediaio::pattern::{generate_yuv420_frame, read_index};
use mediaio::yuv::{YuvSpec, yuv420_to_rgba8};

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "broadsword_mediaio_ffmpeg_{tag}_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn ffmpeg_native_versions_and_lgpl_guard() {
    let info = library_info().expect("staged LGPL FFmpeg must resolve and load cleanly");

    println!(
        "FFmpeg LGPL root={} avutil={} avcodec={} avformat={} swscale={} swresample={} license={}",
        info.root_dir.display(),
        info.versions.avutil,
        info.versions.avcodec,
        info.versions.avformat,
        info.versions.swscale,
        info.versions.swresample,
        info.license
    );
    println!("FFmpeg configuration: {}", info.configuration);

    assert!(info.versions.avutil.major >= MIN_AVUTIL_MAJOR);
    assert!(info.versions.avcodec.major >= MIN_AVCODEC_MAJOR);
    assert!(info.versions.avformat.major >= MIN_AVFORMAT_MAJOR);
    assert!(info.versions.swscale.major >= MIN_SWSCALE_MAJOR);
    assert!(info.versions.swresample.major >= MIN_SWRESAMPLE_MAJOR);

    assert!(
        !info.configuration.contains("--enable-gpl"),
        "hard GPL guard violated: {}",
        info.configuration
    );
    assert!(
        !info.configuration.contains("--enable-nonfree"),
        "nonfree guard violated: {}",
        info.configuration
    );
    assert!(
        info.license.to_ascii_uppercase().contains("LGPL"),
        "expected LGPL license, got {}",
        info.license
    );

    let ff = FfmpegNative::global().unwrap();
    assert!(
        ff.has_encoder("ffv1").unwrap(),
        "expected LGPL lossless encoder `ffv1` in avcodec-63"
    );
    assert!(!ff.has_encoder("libx264").unwrap());
    assert!(!ff.has_encoder("libx265").unwrap());
}

#[test]
fn ffmpeg_native_encode_mux_demux_decode_ffv1_roundtrip() {
    let tmp = TempTestDir::new("ffv1_roundtrip");
    let mkv_path = tmp.path.join("clip_ffv1.mkv");

    let frames_in: Vec<_> = (0..6_u32)
        .map(|i| generate_yuv420_frame(320, 180, i))
        .collect();

    let cfg = EncodeConfig::default();
    assert_eq!(cfg.codec_name, "ffv1");
    encode_mux_yuv420_to_file(&frames_in, &mkv_path, &cfg)
        .expect("in-process LGPL ffv1 encode+mux to .mkv must succeed");

    let raw_bytes = std::fs::read(&mkv_path).expect("read muxed .mkv output");
    assert!(
        raw_bytes.len() > 64,
        "muxed .mkv unexpectedly small: {} bytes",
        raw_bytes.len()
    );
    assert_eq!(
        &raw_bytes[..4],
        &[0x1A, 0x45, 0xDF, 0xA3],
        "muxed container must start with EBML/Matroska header"
    );

    let frames_out = demux_decode_yuv420_from_file(&mkv_path, &DecodeLimits::standard_4k())
        .expect("in-process LGPL ffv1 demux+decode from .mkv must succeed");

    assert_eq!(frames_out.len(), frames_in.len());
    let mut prev_pts = i64::MIN;
    for (idx, (src, dst)) in frames_in.iter().zip(frames_out.iter()).enumerate() {
        assert_eq!((dst.width, dst.height), (320, 180));
        assert!(dst.is_valid_layout(), "decoded frame {idx} layout invalid");
        assert!(
            dst.pts > prev_pts,
            "expected strictly increasing pts at frame {idx}: prev={prev_pts}, cur={}",
            dst.pts
        );
        prev_pts = dst.pts;

        assert_eq!(dst.y, src.y, "FFV1 lossless Y plane mismatch at frame {idx}");
        assert_eq!(dst.u, src.u, "FFV1 lossless U plane mismatch at frame {idx}");
        assert_eq!(dst.v, src.v, "FFV1 lossless V plane mismatch at frame {idx}");

        let rgba = yuv420_to_rgba8(dst, YuvSpec::BT709_LIMITED).unwrap();
        assert_eq!(read_index(&rgba, 320, 180).unwrap(), idx as u32);
    }
}

#[test]
fn ffmpeg_native_rejects_gpl_encoder_request() {
    let tmp = TempTestDir::new("reject_gpl");
    let out_path = tmp.path.join("forbidden.mkv");
    let frame = generate_yuv420_frame(64, 64, 0);
    let cfg = EncodeConfig {
        codec_name: "libx264".to_string(),
        ..EncodeConfig::default()
    };
    let err = encode_mux_yuv420_to_file(&[frame], &out_path, &cfg)
        .expect_err("GPL encoder libx264 must be rejected");
    assert!(
        matches!(err, FfmpegError::GplBuildRejected { .. }),
        "expected GplBuildRejected, got {err:?}"
    );
    assert!(!out_path.exists());
}

#[test]
fn ffmpeg_native_invalid_or_missing_dir_returns_clean_err() {
    let missing = Path::new("definitely_missing_native_ffmpeg_dir");
    let err_missing = FfmpegNative::load_from_dir(missing)
        .err()
        .expect("missing dir must return Err");
    assert!(
        matches!(err_missing, FfmpegError::MissingDirectory { .. }),
        "expected MissingDirectory, got {err_missing:?}"
    );

    let tmp = TempTestDir::new("bad_dirs");

    // Empty root dir (missing bin/)
    let empty_root = tmp.path.join("empty_root");
    std::fs::create_dir_all(&empty_root).unwrap();
    let err_no_bin = FfmpegNative::load_from_dir(&empty_root)
        .err()
        .expect("dir without bin/ must return Err");
    assert!(matches!(err_no_bin, FfmpegError::MissingDirectory { .. }));

    // bin/ exists but DLLs are absent
    let missing_dlls_root = tmp.path.join("missing_dlls");
    std::fs::create_dir_all(missing_dlls_root.join("bin")).unwrap();
    let err_no_dll = FfmpegNative::load_from_dir(&missing_dlls_root)
        .err()
        .expect("dir without DLLs must return Err");
    assert!(matches!(err_no_dll, FfmpegError::MissingDirectory { .. }));

    // bin/ has corrupt non-PE DLL files -> must return LibraryLoad Err cleanly
    let corrupt_root = tmp.path.join("corrupt_dlls");
    let corrupt_bin = corrupt_root.join("bin");
    std::fs::create_dir_all(&corrupt_bin).unwrap();
    let names = if cfg!(windows) {
        [
            "avutil-61.dll",
            "swresample-7.dll",
            "swscale-10.dll",
            "avcodec-63.dll",
            "avformat-63.dll",
        ]
    } else if cfg!(target_os = "macos") {
        [
            "libavutil.61.dylib",
            "libswresample.7.dylib",
            "libswscale.10.dylib",
            "libavcodec.63.dylib",
            "libavformat.63.dylib",
        ]
    } else {
        [
            "libavutil.so.61",
            "libswresample.so.7",
            "libswscale.so.10",
            "libavcodec.so.63",
            "libavformat.so.63",
        ]
    };
    for name in names {
        std::fs::write(corrupt_bin.join(name), b"not a valid shared library").unwrap();
    }
    let err_corrupt = FfmpegNative::load_from_dir(&corrupt_root)
        .err()
        .expect("corrupt shared library must return Err");
    assert!(
        matches!(err_corrupt, FfmpegError::LibraryLoad { .. }),
        "expected LibraryLoad, got {err_corrupt:?}"
    );

    // NativeLocator rejecting traversal override and loading from synthetic config pointing to missing dir
    let cfg_path = tmp.path.join("forge.toml");
    std::fs::write(&cfg_path, "native_ffmpeg_dir = \"shared/native/missing-ffmpeg\"\n").unwrap();
    let locator = NativeLocator::from_config_file(&cfg_path).unwrap();

    let traversal_err = locator
        .resolve_with_env(NativeLib::Ffmpeg, |_| Some("../escape".to_string()))
        .expect_err("traversal env override must fail");
    assert!(matches!(traversal_err, NativeError::InvalidRelativePath { .. }));

    let missing_dir = locator
        .resolve_with_env(NativeLib::Ffmpeg, |_| None)
        .expect("missing-ffmpeg key resolves from synthetic forge.toml");
    let loc_load_err = FfmpegNative::load_from_dir(&missing_dir)
        .err()
        .expect("locator pointing to missing ffmpeg dir must return Err");
    assert!(matches!(loc_load_err, FfmpegError::MissingDirectory { .. }));
}

#[test]
fn ffmpeg_native_enforces_decode_limits_and_bad_inputs() {
    let tmp = TempTestDir::new("limits_and_bad");
    let mkv_path = tmp.path.join("sample.mkv");

    let empty: Vec<mediaio::video::VideoFrame> = Vec::new();
    let err_empty = encode_mux_yuv420_to_file(&empty, &mkv_path, &EncodeConfig::default())
        .expect_err("empty frames must fail");
    assert!(matches!(err_empty, FfmpegError::InvalidInput(_)));

    let odd_frame = generate_yuv420_frame(63, 64, 0);
    let err_odd = encode_mux_yuv420_to_file(&[odd_frame], &mkv_path, &EncodeConfig::default())
        .expect_err("odd dimensions must fail for YUV420p");
    assert!(matches!(err_odd, FfmpegError::InvalidInput(_)));

    let frames: Vec<_> = (0..3_u32)
        .map(|i| generate_yuv420_frame(160, 120, i))
        .collect();
    encode_mux_yuv420_to_file(&frames, &mkv_path, &EncodeConfig::default()).unwrap();

    let too_wide = DecodeLimits {
        max_width: 64,
        ..DecodeLimits::standard_4k()
    };
    let err_dim = demux_decode_yuv420_from_file(&mkv_path, &too_wide)
        .expect_err("max_width limit must be enforced");
    assert!(matches!(err_dim, FfmpegError::LimitsExceeded(_)));

    let too_many_frames = DecodeLimits {
        max_frames: 2,
        ..DecodeLimits::standard_4k()
    };
    let err_frames = demux_decode_yuv420_from_file(&mkv_path, &too_many_frames)
        .expect_err("max_frames limit must be enforced");
    assert!(matches!(err_frames, FfmpegError::LimitsExceeded(_)));

    let bogus_path = tmp.path.join("corrupt.mkv");
    std::fs::write(&bogus_path, b"corrupt matroska bytes").unwrap();
    let err_corrupt = demux_decode_yuv420_from_file(&bogus_path, &DecodeLimits::standard_4k())
        .expect_err("corrupt mkv must return Err");
    assert!(matches!(err_corrupt, FfmpegError::FfmpegCall { .. }));
}

#[test]
fn stereo_rate_conversion_preserves_pitch_channel_order_and_duration() {
    let api = FfmpegNative::global().unwrap();
    let tone = |i: usize, rate: f64, hz: f64| {
        (12000. * (std::f64::consts::TAU * i as f64 * hz / rate).sin()).round() as i16
    };
    let input: Vec<_> = (0..48000)
        .map(|i| [tone(i, 48000., 440.), tone(i, 48000., 1234.)])
        .collect();
    let output = api.stereo_48k_to_44100(&input).unwrap();
    assert_eq!(output.len(), 44100);
    for (i, pair) in output.iter().enumerate().take(44036).skip(64) {
        for (sample, hz) in pair.iter().zip([440., 1234.]) {
            assert!(sample.abs_diff(tone(i, 44100., hz)) <= 6, "{i}: {pair:?}");
        }
    }
    assert!(api.stereo_48k_to_44100(&input[..159]).is_err());
    assert_eq!(api.stereo_48k_to_44100(&input[..160]).unwrap().len(), 147);
    assert_eq!(api.stereo_48k_to_44100(&input[..161]).unwrap().len(), 148);
    let hot: Vec<_> = (0..4800)
        .map(|i| {
            if i < 2400 {
                [0, 0]
            } else {
                [i16::MAX, i16::MIN]
            }
        })
        .collect();
    let converted = api.stereo_48k_to_44100(&hot).unwrap();
    assert!(
        converted[2206..]
            .iter()
            .all(|p| p[0] > 28000 && p[1] < -28000)
    );
}
