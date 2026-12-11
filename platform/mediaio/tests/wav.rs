use std::path::Path;

use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::limits::DecodeLimits;
use mediaio::wav::{WavError, decode_wav, encode_wav};

fn synth_samples(frames: usize, channels: u16, fmt: AudioSampleFormat) -> Vec<u8> {
    let total = frames * usize::from(channels);
    let mut data = Vec::with_capacity(total * fmt.bytes_per_sample());
    for i in 0..total {
        match fmt {
            AudioSampleFormat::U8 => data.push(((i * 37 + 13) & 0xFF) as u8),
            AudioSampleFormat::I16 => {
                let v = (((i as i32).wrapping_mul(7919) % 65_000) - 32_500) as i16;
                data.extend_from_slice(&v.to_le_bytes());
            }
            AudioSampleFormat::I24 => {
                let v = ((i as i32).wrapping_mul(131_071) % 8_388_607) - 4_194_300;
                let le = v.to_le_bytes();
                data.extend_from_slice(&le[..3]);
            }
            AudioSampleFormat::I32 => {
                let v = (i as i32).wrapping_mul(2_654_435);
                data.extend_from_slice(&v.to_le_bytes());
            }
            AudioSampleFormat::F32 => {
                let val = if i % 19 == 0 {
                    -0.0_f32
                } else {
                    ((i % 256) as f32 / 128.0) - 1.0
                };
                data.extend_from_slice(&val.to_le_bytes());
            }
        }
    }
    data
}

#[test]
fn wav_round_trip_bit_exact_all_formats() {
    let formats = [
        AudioSampleFormat::U8,
        AudioSampleFormat::I16,
        AudioSampleFormat::I24,
        AudioSampleFormat::I32,
        AudioSampleFormat::F32,
    ];
    let channels_list = [1_u16, 2, 6];
    let rates = [44_100_u32, 48_000, 96_000];
    let lengths = [0_usize, 1, 100_003];
    let limits = DecodeLimits::standard_4k();

    for &fmt in &formats {
        for &ch in &channels_list {
            for &rate in &rates {
                for &len in &lengths {
                    let src = AudioBuffer {
                        sample_rate: rate,
                        channels: ch,
                        format: fmt,
                        data: synth_samples(len, ch, fmt),
                    };
                    let encoded = encode_wav(&src).expect("encode_wav");
                    let decoded = decode_wav(&encoded, &limits).expect("decode_wav");
                    assert_eq!(
                        decoded, src,
                        "bit-exact mismatch for fmt={fmt:?} ch={ch} rate={rate} len={len}"
                    );
                }
            }
        }
    }
}

#[test]
fn wav_writer_matches_python_wave_golden() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wav");
    let limits = DecodeLimits::standard_4k();

    // 1. 48,000 Hz stereo s16, 960 frames matching gen_wav_golden.py formula.
    let mut s16_bytes = Vec::with_capacity(960 * 4);
    for i in 0..960_i32 {
        let ch0 = (16000.0_f64 * (2.0 * std::f64::consts::PI * 440.0 * f64::from(i) / 48_000.0).sin())
            .round() as i16;
        let ch1 = (((i * 313) % 40_001) - 20_000) as i16;
        s16_bytes.extend_from_slice(&ch0.to_le_bytes());
        s16_bytes.extend_from_slice(&ch1.to_le_bytes());
    }
    let s16_buf = AudioBuffer {
        sample_rate: 48_000,
        channels: 2,
        format: AudioSampleFormat::I16,
        data: s16_bytes.clone(),
    };
    let golden_s16 = std::fs::read(fixtures.join("golden_s16_stereo_48k.wav")).unwrap();
    assert_eq!(encode_wav(&s16_buf).unwrap(), golden_s16);
    assert_eq!(decode_wav(&golden_s16, &limits).unwrap(), s16_buf);

    // 2. 44,100 Hz mono u8, 512 frames.
    let u8_bytes: Vec<u8> = (0..512_usize)
        .map(|i| ((i * 7 + (i / 8) * 19) % 256) as u8)
        .collect();
    let u8_buf = AudioBuffer {
        sample_rate: 44_100,
        channels: 1,
        format: AudioSampleFormat::U8,
        data: u8_bytes,
    };
    let golden_u8 = std::fs::read(fixtures.join("golden_u8_mono_44k.wav")).unwrap();
    assert_eq!(encode_wav(&u8_buf).unwrap(), golden_u8);
    assert_eq!(decode_wav(&golden_u8, &limits).unwrap(), u8_buf);
}

#[test]
fn wav_rejects_bad_input() {
    let limits = DecodeLimits::standard_4k();
    let base = encode_wav(&AudioBuffer {
        sample_rate: 48_000,
        channels: 2,
        format: AudioSampleFormat::I16,
        data: vec![0_u8; 16],
    })
    .unwrap();

    // Truncated header
    assert!(matches!(decode_wav(&base[..10], &limits), Err(WavError::TruncatedHeader)));

    // Oversized RIFF header
    let mut big_riff = base.clone();
    big_riff[4..8].copy_from_slice(&9999_u32.to_le_bytes());
    assert!(matches!(decode_wav(&big_riff, &limits), Err(WavError::RiffSizeMismatch { .. })));

    // Missing `fmt ` chunk
    let mut no_fmt = base.clone();
    no_fmt[12..16].copy_from_slice(b"JUNK");
    assert!(matches!(decode_wav(&no_fmt, &limits), Err(WavError::MissingChunk("fmt "))));

    // Missing `data` chunk
    let mut no_data = base.clone();
    no_data[36..40].copy_from_slice(b"JUNK");
    assert!(matches!(decode_wav(&no_data, &limits), Err(WavError::MissingChunk("data"))));

    // Non-whole frame data size
    let mut odd_data = base.clone();
    odd_data.pop();
    let new_riff = (odd_data.len() - 8) as u32;
    odd_data[4..8].copy_from_slice(&new_riff.to_le_bytes());
    odd_data[40..44].copy_from_slice(&15_u32.to_le_bytes());
    assert!(matches!(decode_wav(&odd_data, &limits), Err(WavError::UnalignedData { .. })));

    // Zero channels and zero sample rate
    let mut zero_ch = base.clone();
    zero_ch[22..24].copy_from_slice(&0_u16.to_le_bytes());
    assert!(matches!(decode_wav(&zero_ch, &limits), Err(WavError::InvalidFmtChunk(_))));

    let mut zero_rate = base.clone();
    zero_rate[24..28].copy_from_slice(&0_u32.to_le_bytes());
    assert!(matches!(decode_wav(&zero_rate, &limits), Err(WavError::InvalidFmtChunk(_))));

    // Unknown format tag
    let mut bad_tag = base.clone();
    bad_tag[20..22].copy_from_slice(&99_u16.to_le_bytes());
    assert!(matches!(
        decode_wav(&bad_tag, &limits),
        Err(WavError::UnsupportedFormatTag { tag: 99, .. })
    ));

    // DecodeLimits exceeded
    let tight = DecodeLimits {
        max_frames: 1,
        ..limits
    };
    assert!(matches!(decode_wav(&base, &tight), Err(WavError::LimitsExceeded(_))));
}

#[test]
fn pcm16_mono_and_stereo_wav_helpers_write_valid_riff_headers() {
    let mono_samples: Vec<i16> = vec![0, 1234, -2468, 32767, -32768];
    let mono_wav = mediaio::encode_pcm16_wav_bytes(22_050, &mono_samples);
    assert_eq!(mono_wav.len(), 44 + mono_samples.len() * 2);
    assert_eq!(&mono_wav[0..4], b"RIFF");
    assert_eq!(u16::from_le_bytes(mono_wav[22..24].try_into().unwrap()), 1);
    assert_eq!(u32::from_le_bytes(mono_wav[24..28].try_into().unwrap()), 22_050);

    let stereo_samples = [1000_i16, -2000_i16, 3500_i16, -4500_i16, 12345_i16];
    let stereo_wav = mediaio::encode_pcm16_stereo_wav_bytes(44_100, &stereo_samples);
    assert_eq!(stereo_wav.len(), 44 + 4 * 2);
    assert_eq!(u16::from_le_bytes(stereo_wav[22..24].try_into().unwrap()), 2);
    assert_eq!(u32::from_le_bytes(stereo_wav[24..28].try_into().unwrap()), 44_100);
    assert_eq!(i16::from_le_bytes(stereo_wav[44..46].try_into().unwrap()), 1000);
    assert_eq!(i16::from_le_bytes(stereo_wav[50..52].try_into().unwrap()), -4500);
}
