//! What a level costs that nobody works on. The window asks these things in every frame, so they
//! must not go through all objects. This counts allocations, which are the same in every run.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, Instant};

use foundation::vec::DVec3;
use game_editor::level_edit::Viewport;
use game_editor::session::Session;
use live_link::level_document::LevelDocument;
use viewport_tools::{Change, Side};

struct Counted;

thread_local! {
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: everything is passed on to the system's allocator as it came.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        // SAFETY: the caller keeps the rules of `alloc`.
        unsafe { System.alloc(layout) }
    }
    unsafe fn realloc(&self, old: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        // SAFETY: the caller keeps the rules of `realloc`.
        unsafe { System.realloc(old, layout, size) }
    }
    unsafe fn dealloc(&self, old: *mut u8, layout: Layout) {
        // SAFETY: the caller keeps the rules of `dealloc`.
        unsafe { System.dealloc(old, layout) }
    }
}

#[global_allocator]
static MEMORY: Counted = Counted;

/// Allocations of this thread, the least of a few times: now and then the files are looked at.
fn least(mut work: impl FnMut()) -> u64 {
    let mut once = || {
        let before = COUNT.get();
        work();
        COUNT.get() - before
    };
    (0..5).map(|_| once()).min().unwrap()
}

#[test]
fn a_large_level_at_rest_costs_nothing() {
    const OBJECTS: usize = 3000;
    let folder = std::env::temp_dir().join(format!("forge-at-rest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join("models")).unwrap();
    std::fs::create_dir_all(folder.join("levels")).unwrap();
    let game = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../platform/game-script/examples/key_and_door");
    std::fs::copy(game.join("models/key.glb"), folder.join("models/key.glb")).unwrap();
    let path = folder.join("levels/many.bslevel");
    let mut session = Session::create(&path, LevelDocument::new("many")).unwrap();
    let first = session.place("models/key.glb", DVec3::ZERO).unwrap();
    let one = session.editor.level().entities[&first].clone();
    (session.editor)
        .edit("many", |tx| {
            for i in 1..OBJECTS {
                let mut next = one.clone();
                next.transform.translation.x = (i % 60) as f32;
                next.transform.translation.z = (i / 60) as f32;
                let id = tx.new_id()?;
                tx.put_entity(id, Some(next));
            }
            Ok(())
        })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    while session.update() || session.loading() > 0 {
        assert!(Instant::now() < end, "waited too long for the model");
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut viewport = Viewport::default();
    viewport.resize([800.0, 600.0]);
    viewport.camera.stand(Side::Top);
    viewport.frame(&session.editor, session.shapes());

    let update = least(|| {
        session.update();
    });
    assert!(update < 20, "an update at rest allocates {update} times");
    let surface = least(|| {
        session.surface(&viewport, [400.0, 300.0]).unwrap();
    });
    assert!(
        surface < 50,
        "the place under the mouse takes {surface} allocations"
    );

    // One that is dragged leaves all the others where they are.
    session.editor.select([first]);
    assert!(session.editor.begin_drag());
    let mut far = 0.0;
    let drag = least(|| {
        far += 0.1;
        session.editor.drag_to(&Change::Move(DVec3::X * far));
        session.update();
        session.surface(&viewport, [400.0, 300.0]).unwrap();
        assert_eq!(session.editor.roll().all().len(), OBJECTS);
    });
    assert!(drag < 100, "a step of a drag allocates {drag} times");
    std::fs::remove_dir_all(&folder).unwrap();
}
