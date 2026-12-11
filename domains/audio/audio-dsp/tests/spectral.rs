use audio_dsp::block::{Block, XorShift64};
use audio_dsp::processor::{DspError, Processor};
use audio_dsp::spectral::{convolve_time_domain, FftConvolver, SpectralAnalyzer};
use core::f32::consts::PI;

#[test]
fn spectral_analyzer_detects_tone_and_supports_non_power_of_two() {
    // Power-of-two tone detection
    let n = 256;
    let bin = 11usize;
    let signal: Vec<f32> = (0..n)
        .map(|i| (2.0 * PI * (bin as f32) * (i as f32) / (n as f32)).sin())
        .collect();
    let mut analyzer = SpectralAnalyzer::new(n).expect("analyzer");
    let mut mags = vec![0.0_f32; n];
    analyzer
        .magnitude_spectrum(&signal, &mut mags)
        .expect("magnitude spectrum");
    let peak_bin = mags[..n / 2]
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .unwrap()
        .0;
    assert_eq!(peak_bin, bin);

    // Non-power-of-two FFT size (e.g. 300 = 2^2 * 3 * 5^2)
    let np2 = 300;
    let bin_np2 = 17usize;
    let sig_np2: Vec<f32> = (0..np2)
        .map(|i| (2.0 * PI * (bin_np2 as f32) * (i as f32) / (np2 as f32)).cos())
        .collect();
    let mut analyzer_np2 = SpectralAnalyzer::new(np2).expect("non-pow2 analyzer");
    let mut mags_np2 = vec![0.0_f32; np2];
    analyzer_np2
        .magnitude_spectrum(&sig_np2, &mut mags_np2)
        .expect("non-pow2 spectrum");
    let peak_np2 = mags_np2[..np2 / 2]
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .unwrap()
        .0;
    assert_eq!(peak_np2, bin_np2);

    // Adversarial: zero size rejected
    assert!(matches!(
        SpectralAnalyzer::new(0),
        Err(DspError::InvalidConfig(_))
    ));
}

#[test]
fn fft_convolver_matches_time_domain_across_streaming_blocks() {
    let mut rng = XorShift64::new(0xA0D1_0FF7_1234_5678);
    let block_frames = 128usize;
    let total_blocks = 6usize;
    let channels = 2usize;
    let ir_len = 73usize;

    let ir: Vec<f32> = (0..ir_len)
        .map(|i| rng.next_f32_signed() * (-(i as f32) * 0.04).exp())
        .collect();

    let total_frames = block_frames * total_blocks;
    let mut ch0_all = Vec::with_capacity(total_frames);
    let mut ch1_all = Vec::with_capacity(total_frames);
    let mut blocks = Vec::with_capacity(total_blocks);

    for _ in 0..total_blocks {
        let mut samples = Vec::with_capacity(block_frames * channels);
        for _ in 0..block_frames {
            let l = rng.next_f32_signed();
            let r = rng.next_f32_signed();
            ch0_all.push(l);
            ch1_all.push(r);
            samples.push(l);
            samples.push(r);
        }
        blocks.push(Block::from_interleaved(block_frames, channels, 48_000, samples).unwrap());
    }

    let ref_ch0 = convolve_time_domain(&ch0_all, &ir);
    let ref_ch1 = convolve_time_domain(&ch1_all, &ir);

    let mut conv = FftConvolver::new(ir.clone(), block_frames).expect("convolver");
    conv.prepare(48_000, block_frames).expect("prepare");

    let mut max_err = 0.0_f32;
    for (blk_idx, blk) in blocks.iter_mut().enumerate() {
        conv.process(blk).expect("process block");
        let base = blk_idx * block_frames;
        for f in 0..block_frames {
            let got0 = blk.sample(f, 0).unwrap();
            let got1 = blk.sample(f, 1).unwrap();
            max_err = max_err
                .max((got0 - ref_ch0[base + f]).abs())
                .max((got1 - ref_ch1[base + f]).abs());
        }
    }
    assert!(
        max_err < 1e-4,
        "FFT overlap-add convolution max_err {max_err} exceeded 1e-4"
    );

    // Adversarial checks
    assert!(matches!(
        FftConvolver::new(vec![], 64),
        Err(DspError::InvalidConfig(_))
    ));
    assert!(matches!(
        FftConvolver::new(vec![f32::NAN], 64),
        Err(DspError::InvalidConfig(_))
    ));
    let mut unprepared = FftConvolver::new(vec![1.0, 0.5], 64).unwrap();
    let mut blk = Block::new(32, 2, 48_000).unwrap();
    assert!(matches!(
        unprepared.process(&mut blk),
        Err(DspError::InvalidConfig(_))
    ));
}
