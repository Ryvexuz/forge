use audio_dsp::automation::{AutomationCurve, AutomationPoint, GainAutomation, Interpolation};
use audio_dsp::block::Block;
use audio_dsp::processor::Processor;

#[test]
fn automation_applies_at_exact_sample() {
    const FRAMES: usize = 512;
    const CHANNELS: usize = 2;
    const SAMPLE_RATE: u32 = 48_000;

    let curve = AutomationCurve::new(vec![
        AutomationPoint {
            sample: 0,
            value: 1.0,
            mode: Interpolation::Step,
        },
        AutomationPoint {
            sample: 137,
            value: 0.25,
            mode: Interpolation::Step,
        },
    ])
    .expect("valid curve");

    let mut proc = GainAutomation::new(curve);
    proc.prepare(SAMPLE_RATE, FRAMES).expect("prepare");

    let mut block =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, vec![1.0; FRAMES * CHANNELS])
            .expect("block");
    proc.process(&mut block).expect("process");

    for f in 0..FRAMES {
        let expected = if f < 137 { 1.0f32 } else { 0.25f32 };
        for ch in 0..CHANNELS {
            let got = block.sample(f, ch).expect("in bounds");
            assert_eq!(
                got.to_bits(),
                expected.to_bits(),
                "frame={f} ch={ch} got={got} expected={expected}"
            );
        }
    }

    // Same-sample points apply the last point instantaneously at that sample.
    let instant_curve = AutomationCurve::new(vec![
        AutomationPoint {
            sample: 137,
            value: 0.5,
            mode: Interpolation::Step,
        },
        AutomationPoint {
            sample: 137,
            value: 0.125,
            mode: Interpolation::Step,
        },
    ])
    .expect("valid curve");
    assert_eq!(instant_curve.value_at(136), 1.0);
    assert_eq!(instant_curve.value_at(137), 0.125);
}

#[test]
fn automation_ramp_is_linear_per_sample() {
    const FRAMES: usize = 512;
    const CHANNELS: usize = 1;
    const SAMPLE_RATE: u32 = 48_000;

    let curve = AutomationCurve::new(vec![
        AutomationPoint {
            sample: 0,
            value: 0.0,
            mode: Interpolation::Linear,
        },
        AutomationPoint {
            sample: 511,
            value: 1.0,
            mode: Interpolation::Linear,
        },
    ])
    .expect("valid ramp curve");

    let mut proc = GainAutomation::new(curve);
    proc.prepare(SAMPLE_RATE, FRAMES).expect("prepare");

    let mut block =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, vec![1.0; FRAMES]).expect("block");
    proc.process(&mut block).expect("process");

    for i in 0..FRAMES {
        let expected = (i as f64) / 511.0;
        let got = block.sample(i, 0).expect("in bounds") as f64;
        assert!(
            (got - expected).abs() <= 1e-6,
            "sample {i}: got={got}, expected={expected}"
        );
    }
}
