//! Alone in its program, because it looks at all of the memory.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

/// Megabytes that the program has in memory.
fn resident() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmRSS:"));
    let number = line.unwrap().split_whitespace().nth(1).unwrap();
    number.parse::<usize>().unwrap() / 1024
}

#[test]
fn gaps_between_blocks_go_back_to_the_system() {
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
    foundation::heap::give_back();
    let after = resident();
    assert!(after < before + 10, "{before} MB and then {after} MB");
    let whole = |(n, small): (usize, &Vec<u8>)| small.iter().all(|v| usize::from(*v) == n % 40);
    assert!(small.iter().enumerate().all(whole));
}
