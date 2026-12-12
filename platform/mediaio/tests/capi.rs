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
    assert!(ver_str.starts_with("ffmpeg 9.1"), "unexpected C API version {ver_str}");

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
