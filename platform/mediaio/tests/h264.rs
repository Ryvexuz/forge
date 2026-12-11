use mediaio::h264::{
    EXPECTED_LIBRARY_NAME, EXPECTED_MAJOR_MINOR, H264Error, decode_h264_annexb, encode_h264_annexb,
    library_info, resolve_ffmpeg_in_root, validate_ffmpeg_version_output,
};
use mediaio::image::mse_and_psnr_u8;
use mediaio::limits::DecodeLimits;
use mediaio::pattern::{generate_yuv420_frame, read_index};
use mediaio::yuv::{YuvSpec, yuv420_to_rgba8};

#[test]
fn h264_library_present_and_pinned() {
    let (name, ver) = library_info().expect("H.264 codec (ffmpeg) must be present");
    assert_eq!(name, EXPECTED_LIBRARY_NAME);
    assert!(
        ver.starts_with(EXPECTED_MAJOR_MINOR),
        "expected version starting with {EXPECTED_MAJOR_MINOR}, got {ver}"
    );
}

#[test]
fn h264_round_trip_within_psnr_floor() {
    let frames_in: Vec<_> = (0..30_u32)
        .map(|i| generate_yuv420_frame(640, 360, i))
        .collect();
    let annexb = encode_h264_annexb(&frames_in, 2500, 30).unwrap();
    let limits = DecodeLimits::standard_4k();
    let frames_out = decode_h264_annexb(&annexb, &limits).unwrap();
    assert_eq!(frames_out.len(), 30);

    let mut min_y_psnr = f64::INFINITY;
    for (idx, (src, dst)) in frames_in.iter().zip(frames_out.iter()).enumerate() {
        assert_eq!((dst.width, dst.height), (640, 360));
        let (_mse, psnrs) = mse_and_psnr_u8(640, 360, 1, &src.y, &dst.y).unwrap();
        let y_psnr = psnrs[0];
        min_y_psnr = min_y_psnr.min(y_psnr);
        assert!(
            y_psnr >= 32.0,
            "frame {idx} Y PSNR {y_psnr:.2} dB below 32.0 dB floor"
        );
        let rgba = yuv420_to_rgba8(dst, YuvSpec::BT709_LIMITED).unwrap();
        let read_back = read_index(&rgba, 640, 360).unwrap();
        assert_eq!(read_back, idx as u32, "frame index mismatch at {idx}");
    }
    assert!(min_y_psnr >= 32.0);
}

#[test]
fn h264_round_trip_4k_three_frames() {
    let frames_in: Vec<_> = (0..3_u32)
        .map(|i| generate_yuv420_frame(3840, 2160, i))
        .collect();
    let annexb = encode_h264_annexb(&frames_in, 40_000, 30).unwrap();
    let limits = DecodeLimits::standard_4k();
    let frames_out = decode_h264_annexb(&annexb, &limits).unwrap();
    assert_eq!(frames_out.len(), 3);
    for (idx, (src, dst)) in frames_in.iter().zip(frames_out.iter()).enumerate() {
        assert_eq!((dst.width, dst.height), (3840, 2160));
        let (_mse, psnrs) = mse_and_psnr_u8(3840, 2160, 1, &src.y, &dst.y).unwrap();
        assert!(psnrs[0] >= 32.0, "4K frame {idx} Y PSNR {:.2} < 32.0", psnrs[0]);
        let rgba = yuv420_to_rgba8(dst, YuvSpec::BT709_LIMITED).unwrap();
        assert_eq!(read_index(&rgba, 3840, 2160).unwrap(), idx as u32);
    }
}

#[test]
fn h264_rejects_bad_input_without_crash() {
    let limits = DecodeLimits::standard_4k();
    let valid_frames: Vec<_> = (0..5_u32)
        .map(|i| generate_yuv420_frame(160, 120, i))
        .collect();
    let base = encode_h264_annexb(&valid_frames, 800, 30).unwrap();

    // Seeds 1..=5, 40 variants per seed (= 200 variants total across seeds 1..=5)
    for seed in 1_u64..=5 {
        let mut rng = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next = || -> u64 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for variant in 0..40 {
            let mut mutated = base.clone();
            match variant % 4 {
                0 => {
                    // Truncate to random length
                    let keep = (next() as usize) % mutated.len().max(1);
                    mutated.truncate(keep);
                }
                1 => {
                    // Flip several bytes inside stream payload
                    let idx = 8 + ((next() as usize) % mutated.len().saturating_sub(8).max(1));
                    if idx < mutated.len() {
                        mutated[idx] ^= 0x55;
                    }
                }
                2 => {
                    // Strip SPS/PPS prefix bytes
                    let drop_n = 24.min(mutated.len());
                    mutated = mutated[drop_n..].to_vec();
                }
                _ => {
                    // Random garbage
                    let len = 16 + ((next() as usize) % 64);
                    mutated = (0..len).map(|_| (next() & 0xFF) as u8).collect();
                }
            }
            match decode_h264_annexb(&mutated, &limits) {
                Ok(frames) => {
                    for f in frames {
                        assert_eq!((f.width, f.height), (160, 120));
                    }
                }
                Err(H264Error::InvalidBitstream(_) | H264Error::ProcessFailed(_) | H264Error::LimitsExceeded(_)) => {}
                Err(other) => panic!("unexpected H264 error variant: {other:?}"),
            }
        }
    }
}

#[test]
fn h264_rejects_missing_gpl_and_unpinned_ffmpeg_binaries() {
    let missing_root = std::env::temp_dir().join("broadsword_nonexistent_ffmpeg_root_m1b");
    assert!(matches!(
        resolve_ffmpeg_in_root(&missing_root),
        Err(H264Error::MissingLibrary(_))
    ));

    let gpl_out = "ffmpeg version n9.1-15 Copyright\nconfiguration: --enable-shared --enable-gpl\n";
    assert!(matches!(
        validate_ffmpeg_version_output(gpl_out),
        Err(H264Error::MissingLibrary(_))
    ));

    let nonfree_out =
        "ffmpeg version 9.1 Copyright\nconfiguration: --enable-shared --enable-nonfree\n";
    assert!(matches!(
        validate_ffmpeg_version_output(nonfree_out),
        Err(H264Error::MissingLibrary(_))
    ));

    let wrong_ver =
        "ffmpeg version 7.1.6-0ubuntu0.24.04.1 Copyright\nconfiguration: --enable-shared\n";
    assert!(matches!(
        validate_ffmpeg_version_output(wrong_ver),
        Err(H264Error::MissingLibrary(_))
    ));

    let ok_lgpl =
        "ffmpeg version n9.1-15-gf808c539ae Copyright\nconfiguration: --enable-version3 --enable-libopenh264 --disable-libx264\n";
    assert_eq!(
        validate_ffmpeg_version_output(ok_lgpl).unwrap(),
        "9.1-15-gf808c539ae"
    );
}
