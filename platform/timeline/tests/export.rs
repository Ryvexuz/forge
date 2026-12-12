use std::fs;
use std::path::PathBuf;

use timeline::audio::{tone, AudioDriver};
use timeline::export::{
    decode_ppm, decode_wav_f32, encode_frame_ppm, encode_image_ppm, encode_wav_f32,
    encode_wav_s16, export_audio_wav_f32, export_audio_wav_s16, f64_to_s16, ExportError, Image,
};
use timeline::time::{Rate, Time, TICKS_PER_SECOND};
use timeline::video::VideoDriver;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn wav_f32_round_trip_bit_exact() {
    let samples = [0.0f32, -0.0, 1.0, -1.0, 0.25, f32::from_bits(0x7fc0_0001)];
    assert!(samples[1].is_sign_negative());
    let mono: Vec<f32> = samples.to_vec();
    let bytes = encode_wav_f32(&mono, 44_100, 1).unwrap();
    let (rate, channels, back) = decode_wav_f32(&bytes).unwrap();
    assert_eq!(rate, 44_100);
    assert_eq!(channels, 1);
    for (a, b) in mono.iter().zip(back) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
    assert_eq!(
        decode_wav_f32(&[0, 1, 2]).unwrap_err(),
        ExportError::Truncated
    );
    assert_eq!(
        decode_wav_f32(&[0u8; 44]).unwrap_err(),
        ExportError::BadMagic
    );
    let mut big = bytes.clone();
    big[4] = 0xff;
    big[5] = 0xff;
    big[6] = 0xff;
    big[7] = 0x7f;
    assert_eq!(decode_wav_f32(&big).unwrap_err(), ExportError::BadSize);
    assert!(encode_wav_f32(&mono, 0, 1).is_err());
    assert!(encode_wav_f32(&mono, 48_000, 0).is_err());
}

#[test]
fn wav_s16_matches_python_wave_golden() {
    let mut samples = Vec::new();
    for k in 0..8 {
        let x = (std::f64::consts::TAU * 440.0 * k as f64 / 48_000.0).sin();
        samples.push(f64_to_s16(x));
    }
    let bytes = encode_wav_s16(&samples, 48_000, 1).unwrap();
    assert_eq!(bytes, fs::read(fixture("golden_s16_mono_8.wav")).unwrap());
}

#[test]
fn ppm_frame_and_image_round_trip_keeps_index() {
    let rate = Rate::new(24, 1).unwrap();
    let driver = VideoDriver::new(rate, Time(0), Time(TICKS_PER_SECOND * 10), Time(0)).unwrap();
    let per = TICKS_PER_SECOND / 24;
    for n in [0u32, 1, 17, 120] {
        let frame = driver.frame_at(Time(i64::from(n) * per)).unwrap();
        let ppm = encode_frame_ppm(&frame);
        let image = decode_ppm(&ppm).unwrap();
        assert_eq!(image.width, 8);
        assert_eq!(image.height, 1);
        let mut pixels = [0u8; 8];
        for (idx, chunk) in image.rgb.as_chunks::<3>().0.iter().enumerate() {
            assert_eq!(chunk[0], chunk[1]);
            assert_eq!(chunk[1], chunk[2]);
            pixels[idx] = chunk[0];
        }
        assert_eq!(u64::from_le_bytes(pixels), u64::from(n));
    }

    let img = Image {
        width: 2,
        height: 1,
        rgb: vec![10, 20, 30, 40, 50, 60],
    };
    let encoded = encode_image_ppm(&img).unwrap();
    assert_eq!(decode_ppm(&encoded).unwrap(), img);

    assert_eq!(
        encode_image_ppm(&Image {
            width: 2,
            height: 2,
            rgb: vec![0; 3],
        })
        .unwrap_err(),
        ExportError::BadSize
    );
    assert_eq!(
        decode_ppm(b"P5\n1 1\n255\n").unwrap_err(),
        ExportError::BadMagic
    );
    assert_eq!(
        decode_ppm(b"P6\n0 1\n255\n").unwrap_err(),
        ExportError::BadSize
    );
    assert_eq!(
        decode_ppm(b"P6\n2 1\n255\n").unwrap_err(),
        ExportError::Truncated
    );
}

#[test]
fn timeline_audio_exports_wav_matching_render() {
    let per = 5_292_000; // 1 sample at 48_000 Hz
    let mut driver = AudioDriver::new(48_000).unwrap();
    let src = tone(1000.0, 0.5).unwrap();
    let range = Time(0)..Time(per * 64);
    driver.add_clip(range.clone(), src, 0, 0).unwrap();

    let rendered = driver.render_range(range.clone()).unwrap();
    assert_eq!(rendered.len(), 64);
    assert_ne!(rendered[1], 0.0);

    let wav_f32 = export_audio_wav_f32(&driver, range.clone()).unwrap();
    let (rate, ch, back) = decode_wav_f32(&wav_f32).unwrap();
    assert_eq!(rate, 48_000);
    assert_eq!(ch, 1);
    for (a, b) in rendered.iter().zip(back) {
        assert_eq!((*a as f32).to_bits(), b.to_bits());
    }

    let wav_s16 = export_audio_wav_s16(&driver, range).unwrap();
    let expected_s16: Vec<i16> = rendered.iter().map(|&x| f64_to_s16(x)).collect();
    assert_eq!(wav_s16, encode_wav_s16(&expected_s16, 48_000, 1).unwrap());
}
