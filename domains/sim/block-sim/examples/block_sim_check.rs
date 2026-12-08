use std::fs;
use std::path::PathBuf;

use block_sim::{BlockDiagram, BlockKind, BlockSimConfig};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = BlockSimConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let target = 100.0_f64;
    let mut g = BlockDiagram::new(cfg.max_blocks);
    let sp = g.add_block(BlockKind::Step { t_step: 0.0, low: 0.0, high: target }).unwrap();
    let err = g.add_block(BlockKind::SumDiff { pos: sp, neg: 3 }).unwrap();
    let pid = g.add_block(BlockKind::Pid { err_in: err, kp: 1.2, ki: 1.8, kd: 0.02, max_out: 48.0 }).unwrap();
    let motor = g.add_block(BlockKind::DcMotor {
        voltage_in: pid, r: 1.0, l: 0.01, kt: 0.1, ke: 0.1, j: 0.002, b: 0.004,
    }).unwrap();
    let _sc = g.add_block(BlockKind::Scope { input: motor }).unwrap();

    let trace = g.simulate_rk4(0.001, 2000).expect("sim");
    let final_w = trace.scope_samples[0].last().unwrap().1;

    let out_dir = crate_dir.join("..").join("..").join("..").join("..").join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir");
    let csv: String = trace.times.iter().zip(trace.scope_samples[0].iter()).step_by(20)
        .map(|(t, (_, w))| format!("{t:.3},{w:.4}\n"))
        .collect();
    fs::write(out_dir.join("scope.csv"), csv).expect("write scope");

    println!("block_sim_check: ok samples={} target={target:.2} final_w={final_w:.4}", trace.times.len());
}
