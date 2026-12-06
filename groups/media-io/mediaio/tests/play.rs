use std::time::{Duration, Instant};

use mediaio::play::evaluate_playback;

#[test]
fn play_budget_check_can_fail() {
    const MS: u64 = 1_000_000;
    let budget_ns = 33_300_000_u64;

    // Case A: all 10 ms -> 0 dropped, p99 = 10 ms -> PASS
    let case_a = vec![10 * MS; 600];
    let rep_a = evaluate_playback(&case_a, 30, 8, budget_ns).unwrap();
    assert_eq!(rep_a.dropped, 0);
    assert_eq!(rep_a.p99_ns, 10 * MS);
    assert!(rep_a.passed);

    // Case B: all 10 ms, frame 300 at 40 ms -> 0 dropped, p99 = 10 ms -> PASS
    let mut case_b = vec![10 * MS; 600];
    case_b[300] = 40 * MS;
    let rep_b = evaluate_playback(&case_b, 30, 8, budget_ns).unwrap();
    assert_eq!(rep_b.dropped, 0);
    assert_eq!(rep_b.p99_ns, 10 * MS);
    assert!(rep_b.passed);

    // Case C: every 50th frame (49, 99, ..., 599 -> 12 frames) at 50 ms -> 0 dropped, p99 = 50 ms -> FAIL
    let mut case_c = vec![10 * MS; 600];
    for idx in (49..600).step_by(50) {
        case_c[idx] = 50 * MS;
    }
    let rep_c = evaluate_playback(&case_c, 30, 8, budget_ns).unwrap();
    assert_eq!(rep_c.dropped, 0);
    assert_eq!(rep_c.p99_ns, 50 * MS);
    assert!(!rep_c.passed);

    // Case D: all 40 ms -> frame 34 hits exact equality 1,400,000,000 ns (not dropped), frames 35..599 dropped (565)
    let case_d = vec![40 * MS; 600];
    let rep_d = evaluate_playback(&case_d, 30, 8, budget_ns).unwrap();
    assert_eq!(rep_d.dropped, 565);
    assert_eq!(rep_d.p99_ns, 40 * MS);
    assert!(!rep_d.passed);

    // Monotonic clock check: busy wait 5 ms must measure >= 5 ms.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(5) {
        std::hint::spin_loop();
    }
    assert!(start.elapsed() >= Duration::from_millis(5));
}
