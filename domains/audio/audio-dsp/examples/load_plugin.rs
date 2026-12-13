use audio_dsp::block::{Block, XorShift64};
use audio_dsp::plugin::{ClapPluginInstance, resolve_plugin_by_name};
use std::env;
use std::path::PathBuf;
use std::process;

enum PluginTarget {
    Name(String),
    Path(PathBuf),
}

fn parse_args() -> Result<PluginTarget, String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() != 2 {
        return Err("expected --plugin-name <name> or --plugin <path>".into());
    }
    match args[0].as_str() {
        "--plugin-name" => Ok(PluginTarget::Name(args[1].clone())),
        "--plugin" => Ok(PluginTarget::Path(PathBuf::from(&args[1]))),
        other => Err(format!("unknown flag: {other}")),
    }
}

fn main() {
    let target = match parse_args() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("load_plugin: FAIL {e}");
            process::exit(1);
        }
    };

    let (used_name, target_label, path) = match target {
        PluginTarget::Name(name) => match resolve_plugin_by_name(&name) {
            Ok(p) => (true, name, p),
            Err(_) => {
                println!("load_plugin: FAIL missing plugin {name}");
                process::exit(1);
            }
        },
        PluginTarget::Path(p) => {
            let label = p.display().to_string();
            if !p.is_file() {
                println!("load_plugin: FAIL missing plugin {label}");
                process::exit(1);
            }
            (false, label, p)
        }
    };

    let mut plugin = match ClapPluginInstance::load(&path) {
        Ok(p) => p,
        Err(e) => {
            println!("load_plugin: FAIL {target_label}: {e}");
            process::exit(1);
        }
    };

    const FRAMES: usize = 512;
    const CHANNELS: usize = 2;
    const SAMPLE_RATE: f64 = 48_000.0;

    if let Err(e) = plugin.activate(SAMPLE_RATE, FRAMES as u32, FRAMES as u32) {
        println!("load_plugin: FAIL activate: {e}");
        process::exit(1);
    }
    if let Err(e) = plugin.start_processing() {
        println!("load_plugin: FAIL start_processing: {e}");
        process::exit(1);
    }

    let mut rng = XorShift64::new(0x1234_5678_9ABC_DEF0);
    let mut input_samples = Vec::with_capacity(FRAMES * CHANNELS);
    for _ in 0..(FRAMES * CHANNELS) {
        input_samples.push(rng.next_f32_nonzero());
    }

    let mut block = match Block::from_interleaved(
        FRAMES,
        CHANNELS,
        SAMPLE_RATE as u32,
        input_samples.clone(),
    ) {
        Ok(b) => b,
        Err(e) => {
            println!("load_plugin: FAIL block: {e}");
            process::exit(1);
        }
    };

    if let Err(e) = plugin.process_block(&mut block) {
        println!("load_plugin: FAIL process: {e}");
        process::exit(1);
    }

    let check_exact_half = used_name || plugin.identity().id == "audio-dsp-test-gain";
    let mut sum_in = 0.0f64;
    let mut sum_out = 0.0f64;
    let mut nonzero_out = 0usize;

    for (i, (&inp, &out)) in input_samples.iter().zip(block.samples().iter()).enumerate() {
        if check_exact_half && out.to_bits() != (inp * 0.5).to_bits() {
            println!("load_plugin: FAIL sample {i} not half");
            process::exit(1);
        }
        if out != 0.0 {
            nonzero_out += 1;
        }
        sum_in += (inp as f64).abs();
        sum_out += (out as f64).abs();
    }

    if nonzero_out == 0 {
        println!("load_plugin: FAIL {} produced silent output", plugin.identity().id);
        process::exit(1);
    }
    let out_ratio = if sum_in > 0.0 { sum_out / sum_in } else { 0.0 };
    println!(
        "load_plugin: ok plugin={} frames={FRAMES} channels={CHANNELS} out_ratio={out_ratio} nonzero_out={nonzero_out}",
        plugin.identity().id
    );
}
