use audio_dsp::block::{Block, XorShift64};
use audio_dsp::plugin::{ClapPluginInstance, resolve_plugin_by_name};
use audio_dsp::processor::DspError;

#[test]
fn plugin_loads_and_reports_identity() {
    let path = resolve_plugin_by_name("test_gain")
        .expect("CARGO_TARGET_DIR must be set and test_gain.dll must exist");
    let plugin = ClapPluginInstance::load(&path).expect("load test_gain plugin");

    let id = plugin.identity();
    assert_eq!(id.id, "audio-dsp-test-gain");
    assert_eq!(id.name, "Test Gain");
    assert_eq!(id.version, "0.1.0");
    assert!(id.clap_version.major >= 1);

    assert_eq!(plugin.input_ports().len(), 1);
    assert_eq!(plugin.input_ports()[0].channel_count, 2);
    assert_eq!(plugin.output_ports().len(), 1);
    assert_eq!(plugin.output_ports()[0].channel_count, 2);

    let missing = resolve_plugin_by_name("no_such_plugin_a27")
        .expect_err("missing plugin name must fail");
    assert!(matches!(missing, DspError::PluginError(_)));
}

#[test]
fn plugin_gain_halves_signal() {
    const FRAMES: usize = 512;
    const CHANNELS: usize = 2;
    const SAMPLE_RATE: u32 = 48_000;

    let path = resolve_plugin_by_name("test_gain")
        .expect("CARGO_TARGET_DIR must be set and test_gain.dll must exist");
    let mut plugin = ClapPluginInstance::load(&path).expect("load test_gain plugin");

    plugin
        .activate(f64::from(SAMPLE_RATE), FRAMES as u32, FRAMES as u32)
        .expect("activate plugin");
    plugin.start_processing().expect("start processing");

    let mut rng = XorShift64::new(0x0A11_0A21_2026_0001);
    let mut input = Vec::with_capacity(FRAMES * CHANNELS);
    for _ in 0..(FRAMES * CHANNELS) {
        input.push(rng.next_f32_nonzero());
    }

    let mut block =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, input.clone()).expect("block");
    plugin.process_block(&mut block).expect("process block");

    for (i, (&src, &dst)) in input.iter().zip(block.samples().iter()).enumerate() {
        let expected = src * 0.5;
        assert_eq!(
            dst.to_bits(),
            expected.to_bits(),
            "sample {i}: dst={dst} != expected={expected}"
        );
    }
}
