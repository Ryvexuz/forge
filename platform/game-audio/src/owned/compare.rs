//! Differential checks of the in-house FLAC and Vorbis readers against Symphonia.

#![cfg(test)]

use std::path::PathBuf;
use std::time::Instant;

use super::flac::FlacReader;
use super::vorbis::VorbisReader;
use crate::compressed::CompressedReader;
use crate::limits::AudioLimits;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn decode_provider(name: &str) -> Vec<f32> {
    let mut reader =
        CompressedReader::open_provider(&fixture(name), &AudioLimits::for_memory()).unwrap();
    let mut all = Vec::new();
    while reader.read(&mut all).unwrap() > 0 {}
    all
}

fn decode_owned_flac(name: &str) -> Vec<f32> {
    let file = std::fs::File::open(fixture(name)).unwrap();
    let mut reader = FlacReader::open(file, &AudioLimits::for_memory()).unwrap();
    let mut all = Vec::new();
    while reader.read(&mut all).unwrap() > 0 {}
    all
}

fn decode_owned_vorbis(name: &str) -> Vec<f32> {
    let file = std::fs::File::open(fixture(name)).unwrap();
    let mut reader = VorbisReader::open(file, &AudioLimits::for_memory()).unwrap();
    let mut all = Vec::new();
    while reader.read(&mut all).unwrap() > 0 {}
    all
}

fn snr_db(ours: &[f32], theirs: &[f32]) -> f64 {
    let n = ours.len().min(theirs.len());
    let mut err = 0.0f64;
    let mut sig = 0.0f64;
    for i in 0..n {
        let d = f64::from(ours[i] - theirs[i]);
        err += d * d;
        sig += f64::from(theirs[i]) * f64::from(theirs[i]);
    }
    10.0 * (sig / err.max(1e-30)).log10()
}

#[test]
fn flac_matches_symphonia_exactly() {
    for name in ["tune.flac", "sine_440_stereo.flac", "noise.flac"] {
        let ours = decode_owned_flac(name);
        let theirs = decode_provider(name);
        assert_eq!(ours.len(), theirs.len(), "{name} length");
        let worst = ours
            .iter()
            .zip(&theirs)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert_eq!(worst, 0.0, "{name} worst {worst}");
    }
}

#[test]
fn vorbis_is_close_to_symphonia() {
    for name in [
        "sine_440_stereo_vorbis.ogg",
        "tune_vorbis.ogg",
        "six_vorbis.ogg",
    ] {
        let ours = decode_owned_vorbis(name);
        let theirs = decode_provider(name);
        assert_eq!(ours.len(), theirs.len(), "{name} length");
        let snr = snr_db(&ours, &theirs);
        assert!(snr > 80.0, "{name}: snr {snr:.1} dB");
    }
}

#[test]
fn owned_flac_seek_matches_a_full_decode() {
    let all = decode_owned_flac("tune.flac");
    let file = std::fs::File::open(fixture("tune.flac")).unwrap();
    let mut reader = FlacReader::open(file, &AudioLimits::for_memory()).unwrap();
    for frame in [0_u64, 1, 700, 12_345, 50_001, 95_999, 96_123] {
        reader.seek(frame).unwrap();
        assert_eq!(reader.at(), frame);
        let mut heard = Vec::new();
        while reader.read(&mut heard).unwrap() > 0 {}
        let from = &all[frame as usize * 2..];
        assert_eq!(heard, from, "flac from {frame}");
    }
}

#[test]
fn owned_vorbis_seek_matches_a_full_decode() {
    let all = decode_owned_vorbis("tune_vorbis.ogg");
    let file = std::fs::File::open(fixture("tune_vorbis.ogg")).unwrap();
    let mut reader = VorbisReader::open(file, &AudioLimits::for_memory()).unwrap();
    for frame in [0_u64, 1, 700, 12_345, 50_001, 95_999, 96_123] {
        reader.seek(frame).unwrap();
        assert_eq!(reader.at(), frame);
        let mut heard = Vec::new();
        while reader.read(&mut heard).unwrap() > 0 {}
        let from = &all[frame as usize * 2..];
        assert_eq!(heard.len(), from.len(), "vorbis from {frame}");
        let worst = heard
            .iter()
            .zip(from)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(worst < 1e-5, "vorbis from {frame}: {worst}");
    }
}

#[test]
fn decode_speed_against_symphonia() {
    let limits = AudioLimits::for_memory();
    for name in ["tune.flac", "tune_vorbis.ogg"] {
        let path = fixture(name);
        let time_owned = || {
            let t0 = Instant::now();
            let mut reader = CompressedReader::open(&path, &limits).unwrap();
            let mut all = Vec::new();
            while reader.read(&mut all).unwrap() > 0 {}
            (t0.elapsed(), all.len())
        };
        let time_provider = || {
            let t0 = Instant::now();
            let mut reader = CompressedReader::open_provider(&path, &limits).unwrap();
            let mut all = Vec::new();
            while reader.read(&mut all).unwrap() > 0 {}
            (t0.elapsed(), all.len())
        };
        let _ = time_owned();
        let _ = time_provider();
        let mut owned_us = Vec::new();
        let mut provider_us = Vec::new();
        let mut samples = 0usize;
        for _ in 0..7 {
            let (d, n) = time_owned();
            owned_us.push(d.as_secs_f64() * 1e6);
            samples = n;
            let (d, _) = time_provider();
            provider_us.push(d.as_secs_f64() * 1e6);
        }
        owned_us.sort_by(|a, b| a.total_cmp(b));
        provider_us.sort_by(|a, b| a.total_cmp(b));
        let frames = samples / 2;
        eprintln!(
            "{name}: owned median {:.0} us ({:.2} Mframes/s), Symphonia median {:.0} us ({:.2} Mframes/s)",
            owned_us[3],
            frames as f64 / owned_us[3],
            provider_us[3],
            frames as f64 / provider_us[3]
        );
    }
}
