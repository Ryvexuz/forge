//! The game through the general renderer. What the renderer itself does is tested in `gpu`.
use game_runtime::play::gpu::GameCapture;
use game_runtime::play::{FIXED_DT, PlayableGame, builtin_campaign_levels};
use game_runtime::win32_game::InputState;
use gpu::scene::CapturedImage;
use live_link::level::{LevelEntity, LevelEntityKind as Kind, PlayableLevel};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

const SIZE: (u32, u32) = (640, 360);

/// One capture for all tests: they share a device, and its error scopes with it.
fn capture() -> MutexGuard<'static, GameCapture> {
    static SHARED: OnceLock<Mutex<GameCapture>> = OnceLock::new();
    SHARED
        .get_or_init(|| Mutex::new(GameCapture::new().expect("these tests need a GPU")))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Share of pixels where any channel differs by more than `by`.
fn differing(a: &CapturedImage, b: &CapturedImage, by: u8) -> f32 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let (a, b) = (a.rgba.as_chunks::<4>().0, b.rgba.as_chunks::<4>().0);
    let apart = |(p, q): &(&[u8; 4], &[u8; 4])| p.iter().zip(*q).any(|(x, y)| x.abs_diff(*y) > by);
    a.iter().zip(b).filter(apart).count() as f32 / a.len() as f32
}

fn walk(game: &mut PlayableGame, ticks: usize) {
    for tick in 0..ticks {
        let input = InputState {
            forward: true,
            jump: tick == 18,
            ..Default::default()
        };
        game.step(&input, FIXED_DT);
    }
}

#[test]
fn every_campaign_level_renders_and_repeats_exactly() {
    let mut capture = capture();
    let mut stills = Vec::new();
    for level in &builtin_campaign_levels() {
        let mut game = PlayableGame::from_level(Some(level), false);
        walk(&mut game, 30);
        let first = capture.capture(&mut game, SIZE, true).unwrap();
        let again = capture.capture(&mut game, SIZE, true).unwrap();
        assert_eq!(
            first, again,
            "{} flickers without anything moving",
            level.name
        );
        walk(&mut game, 10);
        let later = capture.capture(&mut game, SIZE, true).unwrap();
        assert!(
            differing(&first, &later, 8) > 0.05,
            "{} stands still",
            level.name
        );
        stills.push(first);
    }
    for (a, b) in [(0, 1), (1, 2), (0, 2)] {
        assert!(
            differing(&stills[a], &stills[b], 8) > 0.5,
            "stages {a} and {b} look alike"
        );
    }
}

#[test]
fn rendering_does_not_touch_the_simulation() {
    let level = &builtin_campaign_levels()[0];
    let [mut shown, mut hidden] = [(); 2].map(|()| PlayableGame::from_level(Some(level), false));
    let mut capture = capture();
    for _ in 0..4 {
        walk(&mut shown, 5);
        walk(&mut hidden, 5);
        capture.draw(&mut shown, SIZE, true).unwrap();
    }
    assert_eq!(shown.player_pos, hidden.player_pos);
    assert_eq!(shown.elapsed_secs, hidden.elapsed_secs);
}

#[test]
fn the_hud_covers_its_corners_and_leaves_the_middle_alone() {
    let mut game = PlayableGame::from_level(Some(&builtin_campaign_levels()[0]), false);
    let mut capture = capture();
    let size = (1280, 720);
    let with = capture.capture(&mut game, size, true).unwrap();
    let without = capture.capture(&mut game, size, false).unwrap();
    let apart = |x0: u32, y0: u32, x1: u32, y1: u32| {
        let all = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y)));
        all.filter(|&(x, y)| with.pixel(x, y) != without.pixel(x, y))
            .count()
    };
    assert!(
        apart(0, 0, 400, 120) > 2000,
        "the objective panel is missing"
    );
    assert!(apart(0, 600, 640, 720) > 2000, "the vitals are missing");
    assert_eq!(
        apart(500, 260, 780, 460),
        0,
        "the HUD changed the middle of the picture"
    );
}

#[test]
fn reloading_a_level_uploads_it_once() {
    let levels = builtin_campaign_levels();
    let mut game = PlayableGame::from_level(Some(&levels[0]), false);
    let mut capture = capture();
    let before = capture.capture(&mut game, SIZE, false).unwrap();
    let loads = capture.stats().loads;
    walk(&mut game, 3);
    capture.draw(&mut game, SIZE, false).unwrap();
    assert_eq!(
        capture.stats().loads,
        loads,
        "an unchanged level was uploaded again"
    );

    game.reload_level(&levels[2]);
    let after = capture.capture(&mut game, SIZE, false).unwrap();
    assert_eq!(capture.stats().loads, loads + 1);
    assert!(differing(&before, &after, 8) > 0.5);

    // Another game with the same level has its own geometry.
    let mut other = PlayableGame::from_level(Some(&levels[0]), false);
    let same = capture.capture(&mut other, SIZE, false).unwrap();
    assert_eq!(capture.stats().loads, loads + 2);
    assert!(differing(&before, &same, 1) < 0.001);
}

fn habit() -> PlayableGame {
    let mut level = PlayableLevel::new("Small trail");
    level.player_spawn = [0.0, 0.0, 10.0];
    let placed = [
        (1, Kind::PlayerSpawn, 0.0),
        (2, Kind::Crystal, 0.0),
        (3, Kind::Prop, 5.0),
    ];
    for (id, kind, x) in placed {
        let pos = [x, 0.0, if kind == Kind::Crystal { 0.0 } else { 10.0 }];
        level.entities.push(LevelEntity {
            id,
            name: format!("node{id}"),
            kind,
            pos,
            yaw: 0.0,
            speed: 0.0,
        });
    }
    PlayableGame::from_habit(&level).unwrap()
}

#[test]
fn authored_empty_and_habit_levels_render_at_any_size() {
    let mut capture = capture();
    let mut empty: PlayableLevel = builtin_campaign_levels()[1].clone();
    empty.entities.clear();
    empty.sculpt_stamps.clear();
    let games = [None, Some(&empty)].map(|level| PlayableGame::from_level(level, false));
    for mut game in games.into_iter().chain([habit()]) {
        for size in [(1, 1), (3, 257), (641, 359)] {
            let image = capture.capture(&mut game, size, true).unwrap();
            assert_eq!((image.width, image.height), size);
        }
        let image = capture.capture(&mut game, SIZE, false).unwrap();
        let first = image.pixel(0, 0);
        let varied = |i: u32| image.pixel(i % SIZE.0, i / SIZE.0) != first;
        assert!(
            (0..SIZE.0 * SIZE.1).any(varied),
            "the picture is one flat colour"
        );
    }
}
