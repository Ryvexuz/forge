use game_runtime::{GameRuntime, NavGrid};
use live_link::{LiveDocument, MaterialSpec};

fn main() {
    let mut doc = LiveDocument::new();
    doc.publish_cad_part("rover_frame", [0.8, 0.4, 0.5], MaterialSpec::aluminum_6061(), 48, 84)
        .expect("cad part");
    let mut pc_a = GameRuntime::new(NavGrid::new(12, 12, 1.0));
    pc_a.spawn_from_live_link(&doc, "rover_frame", "rover", [0.0, 4.0, 0.0])
        .expect("spawn body");

    let bundle = pc_a.pack_portable_bundle();
    let mut pc_b = GameRuntime::unpack_portable_bundle(&bundle).expect("unpack bundle");
    for _ in 0..60 {
        pc_b.step_fixed(1.0 / 60.0);
    }
    println!(
        "game_runtime_check: ok bundle_bytes={} tick={} checksum={:016x}",
        bundle.len(),
        pc_b.tick,
        pc_b.state_checksum()
    );
}
