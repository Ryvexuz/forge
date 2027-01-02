//! Mutation checks for the in-house WAV, FLAC, Vorbis and MP3 paths.
//!
//! Each decoder is fed truncated files, flipped bytes, and random prefixes.
//! The process must not panic; a damaged file is an error or a finite decode.

use std::fs;
use std::path::PathBuf;

use game_audio::{AudioLimits, load_file, load_wav_bytes};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn mutate(seed: &mut u64, data: &mut [u8]) {
    if data.is_empty() {
        return;
    }
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let flips = 1 + (*seed as usize % 8);
    for _ in 0..flips {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let i = (*seed as usize) % data.len();
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        data[i] ^= (*seed as u8) | 1;
    }
}

fn exercise(label: &str, bytes: &[u8]) {
    let dir = std::env::temp_dir().join(format!("game_audio_fuzz_{label}_{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(label);
    fs::write(&path, bytes).unwrap();
    let limits = AudioLimits::for_memory();
    if let Ok(clip) = load_file(&path, &limits) {
        assert!(clip.samples().iter().all(|s| s.is_finite()), "{label}");
    }
    let _ = fs::remove_dir_all(&dir);
}

fn campaign(label: &str, original: &[u8], rounds: usize) {
    exercise(&format!("{label}-full"), original);
    for cut in [
        0,
        1,
        4,
        12,
        original.len() / 2,
        original.len().saturating_sub(1),
    ] {
        exercise(
            &format!("{label}-cut{cut}"),
            &original[..cut.min(original.len())],
        );
    }
    let mut seed = 0xC0FFEE_u64 ^ (original.len() as u64);
    for round in 0..rounds {
        let mut data = original.to_vec();
        mutate(&mut seed, &mut data);
        exercise(&format!("{label}-mut{round}"), &data);
    }
}

#[test]
fn wav_fuzz_target_survives_corrupt_input() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&36u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bytes.extend_from_slice(&96_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&8u32.to_le_bytes());
    bytes.extend_from_slice(&[0, 0, 0, 16, 0, 32, 0, 48]);
    let limits = AudioLimits::for_memory();
    let _ = load_wav_bytes(&bytes, &limits);
    campaign("wav", &bytes, 32);
}

#[test]
fn flac_fuzz_target_survives_corrupt_input() {
    let original = fs::read(fixture("tune.flac")).unwrap();
    campaign("flac", &original, 24);
}

#[test]
fn vorbis_fuzz_target_survives_corrupt_input() {
    let original = fs::read(fixture("tune_vorbis.ogg")).unwrap();
    campaign("vorbis", &original, 24);
    let broken = fs::read(fixture("broken_vorbis.ogg")).unwrap();
    exercise("broken-vorbis", &broken);
}

#[test]
fn mp3_fuzz_target_survives_corrupt_input() {
    let original = fs::read(fixture("tune.mp3")).unwrap();
    campaign("mp3", &original, 24);
}
