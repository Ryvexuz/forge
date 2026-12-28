//! Alone in its program, because it changes the allocator and looks at all of the memory.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

/// Megabytes that the program has in memory.
fn resident() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmRSS:"));
    let number = line.unwrap().split_whitespace().nth(1).unwrap();
    number.parse::<usize>().unwrap() / 1024
}

#[test]
fn large_blocks_leave_no_gaps_behind() {
    foundation::heap::give_back_large_blocks();
    let before = resident();
    let mut small = Vec::new();
    for _ in 0..3 {
        // Something small stays after each of them, as when files are read and taken apart.
        let large: Vec<Vec<u8>> = (0..40)
            .map(|n| {
                let large = vec![n; 3 << 20];
                small.push(vec![n; 5_000]);
                large
            })
            .collect();
        assert!(resident() >= before + 100, "all of it is in use");
        drop(large);
    }
    let after = resident();
    assert!(after < before + 10, "{before} MB and then {after} MB");
    assert_eq!(small.len(), 120);
}
