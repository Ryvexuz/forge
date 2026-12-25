//! A warmed-up character must not allocate. Alone in its own test binary
//! because it replaces the allocator.

#[allow(dead_code)]
#[path = "runtime/support.rs"]
mod support;

use animation_core::graph_def::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use support::*;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    // The slot is gone while a thread is being torn down.
    let _ = ALLOCATIONS.try_with(|a| a.set(a.get() + 1));
}

// SAFETY: every call is forwarded unchanged to the system allocator, which
// upholds the contract; counting touches only a thread-local integer.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller's guarantees for `alloc` are passed on as is.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from this allocator, so from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: `ptr` came from `System` with this layout.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn updates_do_not_allocate() {
    let (mut def, clips) = locomotion((0.6, 0.0), (0.35, 0.2), true);
    def.parameters.push(float("x", 0.0));
    def.parameters.push(trigger("swap"));
    let mut there = on(TransitionDef::new(Some("move"), "walk"), "swap");
    there.blend = TransitionBlend::Inertial;
    let next = on(TransitionDef::new(Some("walk"), "finds"), "swap");
    let back = on(TransitionDef::new(Some("finds"), "move"), "swap");
    let mut search = SearchDef::new("moves", ["x", "speed"]);
    search.clips = vec!["walk".into(), "run".into()];
    search.joints = vec!["foot_l".into(), "foot_r".into()];
    def.searches.push(search);
    def.machines = vec![
        machine(
            "main",
            vec![state("loco", MotionDef::Machine("inner".into()))],
            Vec::new(),
        ),
        machine(
            "inner",
            vec![
                state("move", MotionDef::BlendSpace("gait".into())),
                clip_state("walk"),
                state("finds", MotionDef::Search("moves".into())),
            ],
            vec![there, next, back],
        ),
        machine("top", vec![clip_state("run")], Vec::new()),
    ];
    let mut upper = layer("upper", "top");
    upper.mode = LayerMode::Additive(AdditiveReference::ClipStart);
    upper.weight = 0.5;
    def.layers = vec![layer("base", "main"), upper];
    let mut c = Character::new(&def, &clips);
    let speed = c.animator.graph().param("speed").unwrap();
    let swap = c.animator.graph().param("swap").unwrap();
    let mut events = 0;
    let mut run = |steps: std::ops::Range<u32>, events: &mut usize| {
        for step in steps {
            let v = WALK_AT + f64::from(step % 100) * 0.025;
            c.animator.set_float(speed, v).unwrap();
            if step % 9 == 0 {
                c.animator.set_trigger(swap).unwrap();
            }
            c.animator.update(1.0 / 60.0).unwrap();
            *events += c.animator.events().len();
        }
    };
    run(0..300, &mut events);
    let before = ALLOCATIONS.with(Cell::get);
    run(300..2300, &mut events);
    let after = ALLOCATIONS.with(Cell::get);
    assert_eq!(after - before, 0, "updates allocated");
    assert!(events > 100);
    // The counter does count.
    let kept = std::hint::black_box(vec![0u8; 64]);
    assert!(ALLOCATIONS.with(Cell::get) > after, "{}", kept.len());
}
