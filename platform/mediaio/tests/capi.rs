use mediaio::capi::{
    MEDIAIO_ERR_BUFFER_TOO_SMALL, MEDIAIO_ERR_INVALID_FORMAT, MEDIAIO_ERR_NULL_PTR,
    MEDIAIO_ERR_ZERO_LEN, MEDIAIO_OK, mediaio_h264_version, mediaio_png_decode_rgba8,
    mediaio_png_encode_rgba8, mediaio_wav_decode_i16, mediaio_wav_encode_i16,
};
use std::path::Path;

#[test]
fn capi_round_trip_through_extern_c() {
    // 1. Decode independent PNG fixture via extern "C", then re-encode and decode again.
    let png_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/png/filter_0.png");
    let png_bytes = std::fs::read(png_path).unwrap();

    let mut rgba_buf = vec![0_u8; 4096];
    let mut w = 0_u32;
    let mut h = 0_u32;
    let mut req = 0_usize;

    // SAFETY: `png_bytes`, `rgba_buf`, and output pointers are valid initialized buffers for this C-ABI call.
    let rc = unsafe {
        mediaio_png_decode_rgba8(
            png_bytes.as_ptr(),
            png_bytes.len(),
            256,
            256,
            rgba_buf.as_mut_ptr(),
            rgba_buf.len(),
            &mut w,
            &mut h,
            &mut req,
        )
    };
    assert_eq!(rc, MEDIAIO_OK);
    assert_eq!((w, h, req), (13, 9, 13 * 9 * 4));

    let mut re_png = vec![0_u8; 8192];
    let mut re_len = 0_usize;
    // SAFETY: `rgba_buf`, `re_png`, and `&mut re_len` are valid initialized buffers for this C-ABI call.
    let rc_enc = unsafe {
        mediaio_png_encode_rgba8(
            rgba_buf.as_ptr(),
            req,
            w,
            h,
            re_png.as_mut_ptr(),
            re_png.len(),
            &mut re_len,
        )
    };
    assert_eq!(rc_enc, MEDIAIO_OK);
    assert!(re_len > 0);

    let mut rgba_round = vec![0_u8; req];
    // SAFETY: `re_png`, `rgba_round`, and output pointers are valid initialized buffers for this C-ABI call.
    let rc_dec2 = unsafe {
        mediaio_png_decode_rgba8(
            re_png.as_ptr(),
            re_len,
            256,
            256,
            rgba_round.as_mut_ptr(),
            rgba_round.len(),
            &mut w,
            &mut h,
            &mut req,
        )
    };
    assert_eq!(rc_dec2, MEDIAIO_OK);
    assert_eq!(rgba_round, &rgba_buf[..req]);

    // 2. WAV i16 encode/decode via extern "C"
    let samples_in: Vec<i16> = (0..120).map(|i| (i * 211) - 10_000).collect();
    let mut wav_buf = vec![0_u8; 1024];
    let mut wav_len = 0_usize;
    // SAFETY: `samples_in`, `wav_buf`, and `&mut wav_len` are valid initialized buffers for this C-ABI call.
    let rc_wenc = unsafe {
        mediaio_wav_encode_i16(
            samples_in.as_ptr(),
            samples_in.len(),
            48_000,
            2,
            wav_buf.as_mut_ptr(),
            wav_buf.len(),
            &mut wav_len,
        )
    };
    assert_eq!(rc_wenc, MEDIAIO_OK);
    assert_eq!(wav_len, 44 + samples_in.len() * 2);

    let mut samples_out = vec![0_i16; 256];
    let mut out_rate = 0_u32;
    let mut out_ch = 0_u16;
    let mut out_cnt = 0_usize;
    // SAFETY: `wav_buf`, `samples_out`, and output pointers are valid initialized buffers for this C-ABI call.
    let rc_wdec = unsafe {
        mediaio_wav_decode_i16(
            wav_buf.as_ptr(),
            wav_len,
            8,
            96_000,
            10_000,
            samples_out.as_mut_ptr(),
            samples_out.len(),
            &mut out_rate,
            &mut out_ch,
            &mut out_cnt,
        )
    };
    assert_eq!(rc_wdec, MEDIAIO_OK);
    assert_eq!((out_rate, out_ch, out_cnt), (48_000, 2, samples_in.len()));
    assert_eq!(&samples_out[..out_cnt], &samples_in[..]);

    // 3. H.264 codec version string
    let mut ver_buf = [0_u8; 128];
    let mut ver_len = 0_usize;
    // SAFETY: `ver_buf` and `&mut ver_len` are valid mutable buffers for `mediaio_h264_version`.
    let rc_ver = unsafe { mediaio_h264_version(ver_buf.as_mut_ptr(), ver_buf.len(), &mut ver_len) };
    assert_eq!(rc_ver, MEDIAIO_OK);
    let ver_str = std::str::from_utf8(&ver_buf[..ver_len]).unwrap();
    assert!(
        ver_str.starts_with("ffmpeg 9.1"),
        "unexpected C API version {ver_str}"
    );

    // 4. Error handling: NULL pointers, buffer too small, zero length, bad format
    // SAFETY: Testing explicit null input pointer handling in `mediaio_png_decode_rgba8`.
    let rc_null = unsafe {
        mediaio_png_decode_rgba8(
            std::ptr::null(),
            10,
            256,
            256,
            rgba_buf.as_mut_ptr(),
            rgba_buf.len(),
            &mut w,
            &mut h,
            &mut req,
        )
    };
    assert_eq!(rc_null, MEDIAIO_ERR_NULL_PTR);

    // SAFETY: Testing explicit zero-length input handling in `mediaio_png_decode_rgba8`.
    let rc_zero = unsafe {
        mediaio_png_decode_rgba8(
            png_bytes.as_ptr(),
            0,
            256,
            256,
            rgba_buf.as_mut_ptr(),
            rgba_buf.len(),
            &mut w,
            &mut h,
            &mut req,
        )
    };
    assert_eq!(rc_zero, MEDIAIO_ERR_ZERO_LEN);

    let mut tiny = [0_u8; 4];
    // SAFETY: Testing `MEDIAIO_ERR_BUFFER_TOO_SMALL` with intentionally 4-byte `tiny` buffer.
    let rc_small = unsafe {
        mediaio_png_decode_rgba8(
            png_bytes.as_ptr(),
            png_bytes.len(),
            256,
            256,
            tiny.as_mut_ptr(),
            tiny.len(),
            &mut w,
            &mut h,
            &mut req,
        )
    };
    assert_eq!(rc_small, MEDIAIO_ERR_BUFFER_TOO_SMALL);
    assert_eq!(req, 13 * 9 * 4);

    let bad = b"not a valid png payload";
    // SAFETY: Testing `MEDIAIO_ERR_INVALID_FORMAT` with invalid PNG header bytes.
    let rc_bad = unsafe {
        mediaio_png_decode_rgba8(
            bad.as_ptr(),
            bad.len(),
            256,
            256,
            rgba_buf.as_mut_ptr(),
            rgba_buf.len(),
            &mut w,
            &mut h,
            &mut req,
        )
    };
    assert_eq!(rc_bad, MEDIAIO_ERR_INVALID_FORMAT);
}

mod codec_abi {
    use mediaio::capi::{
        MEDIAIO_CODEC_AAC, MEDIAIO_CODEC_AV1, MEDIAIO_CODEC_DECODE, MEDIAIO_CODEC_ENCODE,
        MEDIAIO_CODEC_FFV1, MEDIAIO_CODEC_FLAC, MEDIAIO_CODEC_H264, MEDIAIO_CODEC_HEVC,
        MEDIAIO_CODEC_MJPEG, MEDIAIO_CODEC_OPUS, MEDIAIO_CODEC_PCM_F32LE, MEDIAIO_CODEC_PCM_S16LE,
        MEDIAIO_CODEC_VORBIS, MEDIAIO_CODEC_VP8, MEDIAIO_CODEC_VP9, MEDIAIO_ERR_BUFFER_TOO_SMALL,
        MEDIAIO_ERR_INVALID_FORMAT, MEDIAIO_ERR_NULL_PTR, MEDIAIO_ERR_UNSUPPORTED, MEDIAIO_OK,
        codec_id_from_c, mediaio_codec_backend_info, mediaio_ffmpeg_version,
    };
    use mediaio::codec::{AudioCodec, CodecDirection, CodecId, CodecRegistry, VideoCodec};
    use mediaio::ffmpeg_native::FfmpegNative;
    use std::path::Path;

    const ALL_CODECS: [(u32, &str); 13] = [
        (MEDIAIO_CODEC_AV1, "MEDIAIO_CODEC_AV1"),
        (MEDIAIO_CODEC_VP9, "MEDIAIO_CODEC_VP9"),
        (MEDIAIO_CODEC_VP8, "MEDIAIO_CODEC_VP8"),
        (MEDIAIO_CODEC_FFV1, "MEDIAIO_CODEC_FFV1"),
        (MEDIAIO_CODEC_MJPEG, "MEDIAIO_CODEC_MJPEG"),
        (MEDIAIO_CODEC_H264, "MEDIAIO_CODEC_H264"),
        (MEDIAIO_CODEC_HEVC, "MEDIAIO_CODEC_HEVC"),
        (MEDIAIO_CODEC_OPUS, "MEDIAIO_CODEC_OPUS"),
        (MEDIAIO_CODEC_FLAC, "MEDIAIO_CODEC_FLAC"),
        (MEDIAIO_CODEC_VORBIS, "MEDIAIO_CODEC_VORBIS"),
        (MEDIAIO_CODEC_PCM_S16LE, "MEDIAIO_CODEC_PCM_S16LE"),
        (MEDIAIO_CODEC_PCM_F32LE, "MEDIAIO_CODEC_PCM_F32LE"),
        (MEDIAIO_CODEC_AAC, "MEDIAIO_CODEC_AAC"),
    ];

    /// Calls `mediaio_codec_backend_info` with a 256-byte buffer.
    fn backend_info(codec: u32, dir: u32) -> (i32, Vec<u8>, usize) {
        let mut buf = vec![0xAA_u8; 256];
        let mut len = usize::MAX;
        // SAFETY: `buf` has `buf.len()` writable bytes and `len` is a valid `usize`.
        let rc = unsafe {
            mediaio_codec_backend_info(codec, dir, buf.as_mut_ptr(), buf.len(), &mut len)
        };
        (rc, buf, len)
    }

    fn header_defines() -> Vec<(String, String)> {
        let header = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("include/mediaio.h"),
        )
        .expect("read include/mediaio.h");
        header
            .lines()
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                (parts.next()? == "#define").then_some(())?;
                Some((parts.next()?.to_string(), parts.next()?.to_string()))
            })
            .collect()
    }

    #[test]
    fn header_codec_constants_match_rust() {
        let defines = header_defines();
        let lookup = |name: &str| -> u32 {
            let raw = &defines
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("{name} missing from include/mediaio.h"))
                .1;
            raw.trim_end_matches('u').parse().expect("numeric define")
        };
        let mut seen = std::collections::HashSet::new();
        for (value, name) in ALL_CODECS {
            assert_eq!(
                lookup(name),
                value,
                "{name} differs between header and Rust"
            );
            assert!(seen.insert(value), "{name} reuses codec id {value}");
            assert!(
                codec_id_from_c(value).is_some(),
                "{name} does not map to a CodecId"
            );
        }
        assert_eq!(lookup("MEDIAIO_CODEC_DECODE"), MEDIAIO_CODEC_DECODE);
        assert_eq!(lookup("MEDIAIO_CODEC_ENCODE"), MEDIAIO_CODEC_ENCODE);
        // Every codec the Rust layer knows is reachable from C exactly once.
        let mapped: std::collections::HashSet<CodecId> = ALL_CODECS
            .iter()
            .filter_map(|(v, _)| codec_id_from_c(*v))
            .collect();
        for v in VideoCodec::ALL {
            assert!(
                mapped.contains(&CodecId::Video(v)),
                "{v} unreachable from C"
            );
        }
        for a in AudioCodec::ALL {
            assert!(
                mapped.contains(&CodecId::Audio(a)),
                "{a} unreachable from C"
            );
        }
        assert_eq!(codec_id_from_c(0), None);
        assert_eq!(codec_id_from_c(8), None);
    }

    #[test]
    fn codec_backend_info_matches_registry_for_every_codec_and_direction() {
        let reg = CodecRegistry::global();
        let mut ok_count = 0;
        for (value, name) in ALL_CODECS {
            let codec = codec_id_from_c(value).unwrap();
            for (dir_c, dir) in [
                (MEDIAIO_CODEC_DECODE, CodecDirection::Decode),
                (MEDIAIO_CODEC_ENCODE, CodecDirection::Encode),
            ] {
                let (rc, buf, len) = backend_info(value, dir_c);
                match reg.backend_version(codec, dir) {
                    Some((backend, version)) => {
                        assert_eq!(rc, MEDIAIO_OK, "{name} {dir}");
                        let s = std::str::from_utf8(&buf[..len]).expect("UTF-8 backend info");
                        assert_eq!(s, format!("{backend} {version}"), "{name} {dir}");
                        assert_eq!(buf[len], 0, "{name} {dir}: missing NUL terminator");
                        ok_count += 1;
                    }
                    None => {
                        assert_eq!(rc, MEDIAIO_ERR_UNSUPPORTED, "{name} {dir}");
                        assert_eq!(len, usize::MAX, "{name} {dir}: out_len written on failure");
                    }
                }
            }
        }
        // FFV1 + FLAC + PCM are always available through the staged royalty-free FFmpeg.
        assert!(
            ok_count >= 6,
            "only {ok_count} codec/direction pairs available"
        );
        let (rc, buf, len) = backend_info(MEDIAIO_CODEC_FFV1, MEDIAIO_CODEC_DECODE);
        assert_eq!(rc, MEDIAIO_OK);
        assert!(
            std::str::from_utf8(&buf[..len])
                .unwrap()
                .starts_with("ffmpeg-royalty-free "),
            "FFV1 decode must use FfmpegRoyaltyFree"
        );
    }

    #[test]
    fn codec_backend_info_rejects_null_unknown_and_small_buffers() {
        let mut buf = [0_u8; 64];
        let mut len = 0_usize;
        // SAFETY: Null `out_buf` with valid `out_len` exercises the null-pointer contract.
        let rc = unsafe {
            mediaio_codec_backend_info(
                MEDIAIO_CODEC_FFV1,
                MEDIAIO_CODEC_DECODE,
                std::ptr::null_mut(),
                64,
                &mut len,
            )
        };
        assert_eq!(rc, MEDIAIO_ERR_NULL_PTR);
        // SAFETY: Null `out_len` with a valid buffer exercises the null-pointer contract.
        let rc = unsafe {
            mediaio_codec_backend_info(
                MEDIAIO_CODEC_FFV1,
                MEDIAIO_CODEC_DECODE,
                buf.as_mut_ptr(),
                buf.len(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, MEDIAIO_ERR_NULL_PTR);

        assert_eq!(
            backend_info(0, MEDIAIO_CODEC_DECODE).0,
            MEDIAIO_ERR_INVALID_FORMAT
        );
        assert_eq!(
            backend_info(999, MEDIAIO_CODEC_ENCODE).0,
            MEDIAIO_ERR_INVALID_FORMAT
        );
        assert_eq!(
            backend_info(MEDIAIO_CODEC_FFV1, 2).0,
            MEDIAIO_ERR_INVALID_FORMAT
        );

        let (rc, full, full_len) = backend_info(MEDIAIO_CODEC_FFV1, MEDIAIO_CODEC_DECODE);
        assert_eq!(rc, MEDIAIO_OK);
        // Too small for the terminator: reports the needed length, writes nothing.
        for cap in [0, 1, full_len] {
            let mut small = vec![0xEE_u8; full_len + 1];
            let mut got = 0_usize;
            // SAFETY: `small` has `full_len + 1 >= cap` writable bytes.
            let rc = unsafe {
                mediaio_codec_backend_info(
                    MEDIAIO_CODEC_FFV1,
                    MEDIAIO_CODEC_DECODE,
                    small.as_mut_ptr(),
                    cap,
                    &mut got,
                )
            };
            assert_eq!(rc, MEDIAIO_ERR_BUFFER_TOO_SMALL, "cap={cap}");
            assert_eq!(got, full_len, "cap={cap}");
            assert!(
                small.iter().all(|&b| b == 0xEE),
                "cap={cap}: buffer modified"
            );
        }
        // Exactly `len + 1` succeeds.
        let mut exact = vec![0_u8; full_len + 1];
        let mut got = 0_usize;
        // SAFETY: `exact` has `full_len + 1` writable bytes.
        let rc = unsafe {
            mediaio_codec_backend_info(
                MEDIAIO_CODEC_FFV1,
                MEDIAIO_CODEC_DECODE,
                exact.as_mut_ptr(),
                exact.len(),
                &mut got,
            )
        };
        assert_eq!(rc, MEDIAIO_OK);
        assert_eq!(&exact[..got], &full[..full_len]);
        assert_eq!(exact[got], 0);
    }

    #[test]
    fn ffmpeg_version_reports_loaded_lgpl_libraries() {
        let ff = FfmpegNative::global().expect("staged LGPL FFmpeg must load");
        let mut buf = vec![0_u8; 256];
        let mut len = 0_usize;
        // SAFETY: `buf` has `buf.len()` writable bytes and `len` is a valid `usize`.
        let rc = unsafe { mediaio_ffmpeg_version(buf.as_mut_ptr(), buf.len(), &mut len) };
        assert_eq!(rc, MEDIAIO_OK);
        assert_eq!(buf[len], 0);
        let s = std::str::from_utf8(&buf[..len]).expect("UTF-8 FFmpeg version");
        let v = &ff.info().versions;
        assert_eq!(
            s,
            format!(
                "ffmpeg {} avutil={} avcodec={} avformat={} swscale={} swresample={}",
                ff.release_version(),
                v.avutil,
                v.avcodec,
                v.avformat,
                v.swscale,
                v.swresample
            )
        );
        // Builds of FFmpeg's release branch report `n9.1-...`, which the
        // pinned Windows package is and the command line check accepts too.
        let release = s.strip_prefix("ffmpeg ").expect("ffmpeg prefix");
        assert!(
            release
                .strip_prefix('n')
                .unwrap_or(release)
                .starts_with("9.1"),
            "unexpected FFmpeg release: {s}"
        );
        assert!(s.contains(" avcodec=63."), "unexpected avcodec major: {s}");

        // SAFETY: Null-pointer contract checks.
        unsafe {
            assert_eq!(
                mediaio_ffmpeg_version(std::ptr::null_mut(), 16, &mut len),
                MEDIAIO_ERR_NULL_PTR
            );
            assert_eq!(
                mediaio_ffmpeg_version(buf.as_mut_ptr(), buf.len(), std::ptr::null_mut()),
                MEDIAIO_ERR_NULL_PTR
            );
        }
        let mut tiny = [0x55_u8; 4];
        let mut got = 0_usize;
        // SAFETY: `tiny` has 4 writable bytes.
        let rc = unsafe { mediaio_ffmpeg_version(tiny.as_mut_ptr(), tiny.len(), &mut got) };
        assert_eq!(rc, MEDIAIO_ERR_BUFFER_TOO_SMALL);
        assert_eq!(got, len);
        assert_eq!(tiny, [0x55; 4]);
    }

    /// `out_cap` larger than `isize::MAX` (a C caller passing `SIZE_MAX` for "big enough") must
    /// not form an oversized slice: only `len + 1` bytes are touched and the call succeeds.
    #[test]
    fn oversized_out_cap_writes_only_the_needed_bytes() {
        let (rc, full, full_len) = backend_info(MEDIAIO_CODEC_FFV1, MEDIAIO_CODEC_DECODE);
        assert_eq!(rc, MEDIAIO_OK);
        let mut buf = vec![0xCC_u8; full_len + 8];
        let mut got = 0_usize;
        // SAFETY: `buf` has `full_len + 8` writable bytes; the documented contract guarantees only
        // the first `*out_len + 1 = full_len + 1` are written regardless of `out_cap`.
        let rc = unsafe {
            mediaio_codec_backend_info(
                MEDIAIO_CODEC_FFV1,
                MEDIAIO_CODEC_DECODE,
                buf.as_mut_ptr(),
                usize::MAX,
                &mut got,
            )
        };
        assert_eq!(rc, MEDIAIO_OK);
        assert_eq!(got, full_len);
        assert_eq!(&buf[..got], &full[..full_len]);
        assert_eq!(buf[got], 0);
        assert!(buf[got + 1..].iter().all(|&b| b == 0xCC), "wrote past NUL");

        let mut vbuf = vec![0xCC_u8; 512];
        let mut vlen = 0_usize;
        // SAFETY: as above; the FFmpeg version string is well under 511 bytes.
        let rc = unsafe { mediaio_ffmpeg_version(vbuf.as_mut_ptr(), usize::MAX, &mut vlen) };
        assert_eq!(rc, MEDIAIO_OK);
        assert!(vlen < 511);
        assert_eq!(vbuf[vlen], 0);
        assert!(
            vbuf[vlen + 1..].iter().all(|&b| b == 0xCC),
            "wrote past NUL"
        );
    }
}
