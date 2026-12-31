//! Alone in its program, for it changes how the whole program keeps its memory.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

/// How often this thread had to get a page from the system.
fn faults() -> u64 {
    let said = std::fs::read_to_string("/proc/thread-self/stat").expect("Linux");
    // The name in brackets may hold spaces. After it, this is the eighth.
    let (_, rest) = said.rsplit_once(')').expect("a name");
    let field = rest.split_whitespace().nth(7).expect("the faults");
    field.parse().expect("a number")
}

/// Lists that grow like those of a full screen, and are gone at the end.
fn frame() {
    let mut lists: Vec<Vec<u64>> = vec![Vec::new(); 3];
    for at in 0..250_000 {
        for list in &mut lists {
            list.push(at);
        }
    }
    std::hint::black_box(&lists);
}

#[test]
fn a_frame_gets_the_memory_of_the_last_one() {
    studio_ui::memory::keep_for_frames();
    for _ in 0..5 {
        frame();
    }
    let before = faults();
    for _ in 0..10 {
        frame();
    }
    let more = faults() - before;
    // One frame alone writes to more than 1,400 pages.
    assert!(more < 1_000, "{more} pages in 10 frames");
}
