use audio_dsp::block::{Block, XorShift64};
use audio_dsp::processor::DspError;
use audio_dsp::track::{Track, TrackMixer};

#[test]
fn mix_64_tracks_matches_f64_sum() {
    const TRACKS: usize = 64;
    const FRAMES: usize = 4096;
    const CHANNELS: usize = 1;
    const SAMPLE_RATE: u32 = 48_000;
    const SEED: u64 = 0xA270_0001_2026_1121;

    let mut rng = XorShift64::new(SEED);
    let mut tracks = Vec::with_capacity(TRACKS);
    let mut blocks = Vec::with_capacity(TRACKS);

    for i in 0..TRACKS {
        let gain = 0.25 + ((i % 7) as f32) * 0.125;
        let track = Track::new(i as u32, format!("trk_{i}"), gain, 0.0).expect("valid track");
        let mut samples = Vec::with_capacity(FRAMES * CHANNELS);
        for _ in 0..(FRAMES * CHANNELS) {
            samples.push(rng.next_f32_signed());
        }
        let block =
            Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, samples).expect("valid block");
        tracks.push(track);
        blocks.push(block);
    }

    let mut out = Block::new(FRAMES, CHANNELS, SAMPLE_RATE).expect("valid out block");
    let mixer = TrackMixer::new();
    mixer
        .mix_tracks(&tracks, &blocks, &mut out)
        .expect("mix 64 tracks");

    let unit_roundoff = 2.0f64.powi(-24);
    for sample_idx in 0..(FRAMES * CHANNELS) {
        let mut f64_sum = 0.0f64;
        let mut abs_sum = 0.0f64;
        for (track, blk) in tracks.iter().zip(blocks.iter()) {
            let x = blk.samples()[sample_idx] as f64;
            let g = track.gain as f64;
            f64_sum += x * g;
            abs_sum += x.abs() * g.abs();
        }
        let bound = 64.0 * unit_roundoff * abs_sum;
        let diff = (out.samples()[sample_idx] as f64 - f64_sum).abs();
        assert!(
            diff <= bound,
            "seed={SEED} sample={sample_idx} diff={diff} > bound={bound}"
        );
    }

    // Mismatched frame count must return DspError::BlockMismatch.
    let bad = Block::new(FRAMES / 2, CHANNELS, SAMPLE_RATE).expect("valid smaller block");
    let err = mixer
        .mix_blocks(&[&blocks[0], &bad], &mut out)
        .expect_err("mismatched block must fail");
    assert!(matches!(err, DspError::BlockMismatch(_)));
}
