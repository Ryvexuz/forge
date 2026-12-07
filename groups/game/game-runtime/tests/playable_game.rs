use std::path::Path;

use game_runtime::play::run_game_smoke_session;

#[test]
fn playable_game_offscreen_smoke_session_passes() {
    let report = run_game_smoke_session(30, false).expect("off-screen Win32 smoke session");
    assert_eq!(report.frames, 30);
    assert!(
        report.dist_moved > 3.0,
        "expected dist_moved > 3.0, got {}",
        report.dist_moved
    );
    assert!(
        report.score >= 1,
        "expected score >= 1, got {}",
        report.score
    );
    assert!(
        report.distinct_hashes >= 10,
        "expected distinct_hashes >= 10, got {}",
        report.distinct_hashes
    );
    assert!(
        report.adaptive_tris > 0,
        "expected adaptive_tris > 0, got {}",
        report.adaptive_tris
    );
    assert!(
        report.drone_steps > 0,
        "expected drone_steps > 0, got {}",
        report.drone_steps
    );
    assert!(
        report.drones_moved > 0,
        "expected drones_moved > 0, got {}",
        report.drones_moved
    );
    assert_eq!(report.core_copies, 0);
}

#[test]
fn playable_game_corrupt_sim_fails_closed() {
    let res = run_game_smoke_session(30, true);
    assert!(
        res.is_err(),
        "corrupt simulation must fail closed, got {res:?}"
    );
}

#[test]
fn game_runtime_respects_adr0004_and_zero_external_deps() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let manifest = std::fs::read_to_string(&manifest_path).expect("read Cargo.toml");

    let mut in_deps = false;
    let mut deps = Vec::new();
    for raw_line in manifest.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_deps = line == "[dependencies]"
                || line == "[dev-dependencies]"
                || line == "[build-dependencies]";
            continue;
        }
        if in_deps && let Some((name, rhs)) = line.split_once('=') {
            deps.push((name.trim().to_string(), rhs.trim().to_string()));
        }
    }

    assert!(!deps.is_empty(), "expected core/* dependencies in Cargo.toml");
    for (name, rhs) in &deps {
        assert!(
            rhs.contains("path = \"../../../core/"),
            "ADR 0004 & zero-registry violation for dependency `{name}` = `{rhs}`"
        );
        assert!(
            !rhs.contains("groups/"),
            "ADR 0004 violation: dependency `{name}` references another group: `{rhs}`"
        );
    }
}
