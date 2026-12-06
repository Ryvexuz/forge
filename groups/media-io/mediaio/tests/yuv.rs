use mediaio::video::VideoFrame;
use mediaio::yuv::{YuvError, YuvMatrix, YuvRange, YuvSpec, yuv_bt709_limited_pixel, yuv420_to_rgba8};

fn ref_bt709_limited_f64(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let c = f64::from(y) - 16.0;
    let d = f64::from(cb) - 128.0;
    let e = f64::from(cr) - 128.0;
    let k_y = 255.0 / 219.0;
    let k_r = (255.0 / 224.0) * 2.0 * (1.0 - 0.2126);
    let k_b = (255.0 / 224.0) * 2.0 * (1.0 - 0.0722);
    let k_g_cb = -(255.0 / 224.0) * 2.0 * (1.0 - 0.0722) * 0.0722 / 0.7152;
    let k_g_cr = -(255.0 / 224.0) * 2.0 * (1.0 - 0.2126) * 0.2126 / 0.7152;
    let r = (k_y * c + k_r * e).round().clamp(0.0, 255.0) as u8;
    let g = (k_y * c + k_g_cb * d + k_g_cr * e).round().clamp(0.0, 255.0) as u8;
    let b = (k_y * c + k_b * d).round().clamp(0.0, 255.0) as u8;
    [r, g, b]
}

#[test]
fn yuv_to_rgb_matches_bt709_reference() {
    // Black (16, 128, 128) -> (0, 0, 0), White (235, 128, 128) -> (255, 255, 255)
    assert_eq!(yuv_bt709_limited_pixel(16, 128, 128), [0, 0, 0, 255]);
    assert_eq!(yuv_bt709_limited_pixel(235, 128, 128), [255, 255, 255, 255]);

    // Exhaustive 17-step grid across limited-range (Y 16..235, Cb/Cr 16..240)
    for y in (16_u16..=235).step_by(13) {
        for cb in (16_u16..=240).step_by(14) {
            for cr in (16_u16..=240).step_by(14) {
                let got = yuv_bt709_limited_pixel(y as u8, cb as u8, cr as u8);
                let exp = ref_bt709_limited_f64(y as u8, cb as u8, cr as u8);
                for ch in 0..3 {
                    let diff = got[ch].abs_diff(exp[ch]);
                    assert!(
                        diff <= 1,
                        "YCbCr({y},{cb},{cr}) ch={ch}: got={} ref={} diff={diff}",
                        got[ch],
                        exp[ch]
                    );
                }
            }
        }
    }

    // Odd-width and odd-height 4:2:0 frame (5x3 -> chroma 3x2)
    let frame = VideoFrame {
        width: 5,
        height: 3,
        y: (0..15).map(|i| 16 + i * 14).collect(),
        u: vec![64, 128, 192, 90, 140, 210],
        v: vec![200, 128, 48, 170, 110, 60],
        pts: 0,
    };
    let rgba = yuv420_to_rgba8(&frame, YuvSpec::BT709_LIMITED).unwrap();
    assert_eq!(rgba.len(), 5 * 3 * 4);
    // Bottom-right pixel (4, 2) uses chroma (2, 1) -> index 5
    let expected_br = yuv_bt709_limited_pixel(frame.y[14], frame.u[5], frame.v[5]);
    assert_eq!(&rgba[14 * 4..15 * 4], &expected_br);

    // BT.601 and Full range are refused explicitly unless requested otherwise
    assert!(matches!(
        yuv420_to_rgba8(
            &frame,
            YuvSpec {
                matrix: YuvMatrix::Bt601,
                range: YuvRange::Limited
            }
        ),
        Err(YuvError::UnsupportedColorimetry(_))
    ));
    assert!(matches!(
        yuv420_to_rgba8(
            &frame,
            YuvSpec {
                matrix: YuvMatrix::Bt709,
                range: YuvRange::Full
            }
        ),
        Err(YuvError::UnsupportedColorimetry(_))
    ));
}
