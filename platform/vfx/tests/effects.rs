//! What effects do over time.

use std::sync::Arc;

use foundation::quat::Quat;
use foundation::vec::Vec3;
use vfx::{
    After, Air, Blend, Burst, Curve, Drawn, Effect, EffectDef, EmitterDef, Facing, Frames,
    Gradient, Hits, Lamp, Look, Place, READY_MADE, ReadyMade, Running, Shape, Solid, Span, Swirl,
    Trail, Tuning, Turbulence, When,
};

const STEP: f32 = 1.0 / 60.0;

fn alone(emitter: EmitterDef) -> EffectDef {
    EffectDef {
        warm_up: 0.0,
        emitters: vec![emitter],
    }
}

fn started(def: EffectDef, seed: u32) -> Running {
    let effect = Arc::new(Effect::new(def).unwrap());
    let (place, tuning) = (Place::default(), Tuning::default());
    Running::new(effect, seed, place, tuning, &Air::default())
}

fn go(effect: &mut Running, steps: u32) {
    for _ in 0..steps {
        effect.step(STEP, Place::default(), &Air::default(), None);
    }
}

fn drawn(effect: &Running, part: f32) -> Vec<Drawn> {
    let mut all = Vec::new();
    for batch in effect.batches() {
        batch.draw(part, &mut all, |p| p);
    }
    all
}

/// One particle at the start that goes straight up.
fn single() -> EmitterDef {
    EmitterDef {
        rate: 0.0,
        looping: false,
        bursts: vec![Burst {
            at: 0.0,
            count: Span::just(1.0),
        }],
        shape: Shape::Cone {
            angle: 0.0,
            radius: 0.0,
        },
        life: Span::just(2.0),
        ..EmitterDef::new("one")
    }
}

/// Uses everything there is.
fn everything() -> EffectDef {
    let fire = EmitterDef {
        delay: 0.1,
        seconds: 2.5,
        rate_over: Curve(vec![(0.0, 0.5), (0.5, 1.0)]),
        per_metre: 3.0,
        bursts: vec![Burst {
            at: 0.2,
            count: Span(3.0, 5.0),
        }],
        most: 300,
        shape: Shape::Ring {
            radius: 0.4,
            width: 0.1,
        },
        life: Span(0.5, 1.5),
        speed: Span(1.0, 2.0),
        velocity: [Span::default(), Span(1.0, 2.0), Span::default()],
        inherit: 0.3,
        gravity: 0.6,
        drag: 1.5,
        wind: 0.5,
        turbulence: Some(Turbulence {
            speed: 0.7,
            size: 0.4,
            drift: 1.0,
        }),
        swirl: Some(Swirl {
            around: 3.0,
            inwards: 1.0,
        }),
        hits: Some(Hits {
            bounce: 0.6,
            friction: 0.1,
            wear: 0.25,
            radius: 0.3,
        }),
        size: Span(0.05, 0.2),
        size_over: Curve(vec![(0.0, 0.2), (0.3, 1.0), (1.0, 0.0)]),
        aspect: 1.5,
        angle: Span(-180.0, 180.0),
        spin: Span(-90.0, 90.0),
        color: [[1.0, 0.5, 0.1, 1.0], [1.0, 0.2, 0.0, 0.8]],
        color_over: Gradient(vec![(0.0, [1.0; 4]), (1.0, [0.2, 0.1, 0.1, 0.0])]),
        glow: 12.0,
        look: Look {
            picture: Some("fire.png".into()),
            grid: [8, 4],
            frames: Frames::Rate(24.0),
            blend: Blend::Premultiplied,
            facing: Facing::Velocity { stretch: 0.1 },
            lit: 0.25,
            soft: 0.5,
            shadows: true,
        },
        trail: Some(Trail {
            seconds: 0.4,
            points: 8,
            width_over: Curve::constant(0.5),
            color_over: Gradient::constant([1.0, 1.0, 1.0, 0.5]),
            look: Look {
                blend: Blend::Add,
                facing: Facing::Upright { foot: 0.25 },
                ..Look::default()
            },
            alone: true,
        }),
        lamp: Some(Lamp {
            intensity: 20.0,
            range: 6.0,
            most: 2,
        }),
        ..EmitterDef::new("fire")
    };
    let sparks = EmitterDef {
        after: Some(After {
            emitter: "fire".into(),
            when: When::Hit,
            count: Span(1.0, 3.0),
            inherit: 0.5,
        }),
        looping: false,
        local: true,
        shape: Shape::Box {
            size: [0.1, 0.2, 0.3],
        },
        look: Look {
            facing: Facing::Flat,
            frames: Frames::Any,
            ..Look::default()
        },
        ..EmitterDef::new("sparks")
    };
    EffectDef {
        warm_up: 1.0,
        emitters: vec![fire, sparks],
    }
}

#[test]
fn a_file_keeps_everything_and_leaves_out_what_is_usual() {
    let effect = everything();
    let text = effect.to_json().unwrap();
    assert_eq!(EffectDef::from_json(&text).unwrap(), effect, "{text}");
    assert_eq!(
        effect.pictures().into_iter().collect::<Vec<_>>(),
        ["fire.png"]
    );

    let text = alone(EmitterDef::new("puffs")).to_json().unwrap();
    let words: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(
        words.join(" "),
        r#"{ "emitters": [ { "name": "puffs" } ], "format": "particle-effect", "version": 1 }"#
    );
}

#[test]
fn mistakes_in_a_file_are_named() {
    let with = |field: &str| {
        let text = format!(
            r#"{{"format": "particle-effect", "version": 1, "emitters": [{{"name": "a", {field}}}]}}"#
        );
        EffectDef::from_json(&text).unwrap_err()
    };
    for (field, words) in [
        (r#""sise": 1"#, "no field called `sise`"),
        (
            r#""size": "big""#,
            "`emitters`: number 1: `size`: needs a number",
        ),
        (r#""look": {"blend": "glue"}"#, "alpha add premultiplied"),
        (r#""shape": {"kind": "cone", "size": 1}"#, "`size`"),
        (r#""shape": {}"#, "kind` is missing"),
        (r#""life": 0"#, "emitter `a`: life is 0"),
        (r#""turbulence": {"speed": 1}"#, "without drag"),
        (r#""size_over": [[0.5, 1], [0.2, 0]]"#, "in order"),
        (
            r#""after": {"emitter": "b", "when": "ended"}"#,
            "there is no `b`",
        ),
        (
            r#""after": {"emitter": "a", "when": "ended"}"#,
            "after itself",
        ),
        (r#""local": true, "hits": {}"#, "cannot hit"),
        (r#""look": {"grid": [4, 4]}"#, "a grid needs a picture"),
        (r#""color": [1, 1, 1]"#, "needs 4 values, but has 3"),
        (r#""size": 1e300"#, "too large"),
    ] {
        let error = with(field);
        assert!(error.contains(words), "{field}: {error}");
    }
    let newer = r#"{"format": "particle-effect", "version": 2, "emitters": [], "more": 1}"#;
    assert!(
        EffectDef::from_json(newer)
            .unwrap_err()
            .contains("version 2")
    );
    let other = r#"{"format": "animation-graph", "version": 1}"#;
    assert!(
        EffectDef::from_json(other)
            .unwrap_err()
            .contains("animation-graph")
    );
}

#[test]
fn a_thrown_particle_follows_the_same_curve_at_any_step() {
    for step in [1.0f32 / 30.0, 1.0 / 60.0, 1.0 / 240.0] {
        let mut effect = started(
            alone(EmitterDef {
                speed: Span::just(5.0),
                gravity: 1.0,
                ..single()
            }),
            1,
        );
        let steps = (1.0 / step).round() as u32;
        for _ in 0..steps {
            effect.step(step, Place::default(), &Air::default(), None);
        }
        let [particle] = drawn(&effect, 1.0)[..] else {
            panic!("one particle");
        };
        let height = 5.0 - 9.81 / 2.0;
        assert!(
            (particle.position.y - height).abs() < 1e-3,
            "{} at {step}",
            particle.position.y
        );
    }
}

#[test]
fn drag_brings_a_particle_to_the_speed_of_the_wind() {
    let mut effect = started(
        alone(EmitterDef {
            speed: Span::just(3.0),
            drag: 4.0,
            wind: 0.5,
            life: Span::just(5.0),
            ..single()
        }),
        1,
    );
    let air = Air {
        wind: Vec3::new(6.0, 0.0, 0.0),
        ..Air::default()
    };
    for _ in 0..180 {
        effect.step(STEP, Place::default(), &air, None);
    }
    let velocity = drawn(&effect, 1.0)[0].velocity;
    assert!(
        (velocity - Vec3::new(3.0, 0.0, 0.0)).length() < 0.01,
        "{velocity:?}"
    );
}

#[test]
fn as_many_appear_as_the_rate_says_at_any_step() {
    for step in [1.0 / 25.0, 1.0 / 60.0, 1.0 / 144.0] {
        let mut effect = started(
            alone(EmitterDef {
                rate: 100.0,
                life: Span::just(100.0),
                ..EmitterDef::new("a")
            }),
            1,
        );
        for _ in 0..(3.0 / step) as u32 {
            effect.step(step, Place::default(), &Air::default(), None);
        }
        assert!(
            (298..=301).contains(&effect.count()),
            "{} at {step}",
            effect.count()
        );
    }
}

#[test]
fn bursts_come_once_in_each_round_and_effects_end() {
    let def = |looping| {
        alone(EmitterDef {
            delay: 0.5,
            seconds: 1.0,
            looping,
            bursts: vec![
                Burst {
                    at: 0.0,
                    count: Span::just(10.0),
                },
                Burst {
                    at: 0.5,
                    count: Span::just(5.0),
                },
            ],
            life: Span::just(0.25),
            ..single()
        })
    };
    let mut again = started(def(true), 1);
    let mut once = started(def(false), 1);
    let mut counts = Vec::new();
    for tenth in 0..30 {
        go(&mut again, 6);
        go(&mut once, 6);
        counts.push((again.count(), once.count()));
        // Its last particles appear after 1 second and live for a quarter of one.
        assert_eq!(once.finished(), tenth >= 12, "after {tenth} tenths");
        assert!(!again.finished());
    }
    assert_eq!(counts[3], (0, 0), "before the delay is over");
    assert_eq!(counts[5], (10, 10));
    assert_eq!(counts[10], (5, 5));
    assert_eq!(counts[15], (10, 0));
    assert_eq!(counts[20], (5, 0));
    again.stop();
    go(&mut again, 30);
    assert!(again.finished());
}

#[test]
fn the_same_seed_gives_the_same_particles_and_another_one_others() {
    let run = |seed| {
        let mut effect = started(everything(), seed);
        for n in 0..120 {
            let place = Place {
                position: Vec3::new((n as f32 * 0.05).sin(), 1.0, 0.0),
                rotation: Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), 0.3),
                scale: 1.5,
            };
            effect.step(STEP, place, &Air::default(), Some(&Floor));
        }
        let mut points = Vec::new();
        for batch in effect.batches() {
            batch.trails(0.4, &mut points, &mut Vec::new(), |p| (p.position, p.width));
        }
        (drawn(&effect, 0.4), points)
    };
    let first = run(5);
    assert!(
        first.0.len() > 5 && first.1.len() > 100,
        "{} {}",
        first.0.len(),
        first.1.len()
    );
    assert_eq!(first, run(5));
    assert_ne!(first, run(6));
}

#[test]
fn a_fast_emitter_leaves_an_even_line() {
    let mut effect = started(
        alone(EmitterDef {
            rate: 0.0,
            per_metre: 10.0,
            speed: Span::default(),
            life: Span::just(10.0),
            ..EmitterDef::new("a")
        }),
        1,
    );
    for n in 1..=30 {
        // Half a metre in each step.
        let place = Place {
            position: Vec3::new(n as f32 * 0.5, 0.0, 0.0),
            ..Place::default()
        };
        effect.step(STEP, place, &Air::default(), None);
    }
    let mut places: Vec<f32> = drawn(&effect, 1.0).iter().map(|p| p.position.x).collect();
    places.sort_by(f32::total_cmp);
    assert!((149..=150).contains(&places.len()));
    for pair in places.windows(2) {
        assert!((pair[1] - pair[0] - 0.1).abs() < 1e-3, "{pair:?}");
    }
}

#[test]
fn particles_that_move_along_stay_with_their_emitter() {
    let still = EmitterDef {
        speed: Span::default(),
        velocity: [Span::just(1.0), Span::default(), Span::default()],
        local: true,
        ..single()
    };
    let mut effect = started(alone(still), 1);
    let place = |x: f32| Place {
        position: Vec3::new(x, 0.0, 0.0),
        rotation: Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), std::f32::consts::FRAC_PI_2),
        scale: 1.0,
    };
    for n in 1..=60 {
        effect.step(STEP, place(n as f32), &Air::default(), None);
    }
    // One metre along the emitter's x, which points along -z.
    let at = drawn(&effect, 1.0)[0].position;
    assert!((at - Vec3::new(60.0, 0.0, -1.0)).length() < 1e-3, "{at:?}");
    let at = drawn(&effect, 0.5)[0].position;
    assert!((at.x - 59.5).abs() < 1e-3, "{at:?}");
}

/// Ground at height 0.
struct Floor;

impl Solid for Floor {
    fn ray(&self, from: Vec3, way: Vec3, reach: f32) -> Option<(f32, Vec3)> {
        let distance = -from.y / way.y;
        (way.y < 0.0 && (0.0..=reach).contains(&distance))
            .then_some((distance, Vec3::new(0.0, 1.0, 0.0)))
    }
}

#[test]
fn particles_bounce_come_to_rest_and_never_fall_through() {
    let mut effect = started(
        alone(EmitterDef {
            rate: 200.0,
            speed: Span(1.0, 5.0),
            gravity: 1.0,
            life: Span::just(4.0),
            size: Span::just(0.1),
            hits: Some(Hits {
                bounce: 0.5,
                friction: 0.2,
                wear: 0.0,
                radius: 0.5,
            }),
            ..EmitterDef::new("a")
        }),
        3,
    );
    let place = Place {
        position: Vec3::new(0.0, 1.0, 0.0),
        ..Place::default()
    };
    for _ in 0..240 {
        effect.step(STEP, place, &Air::default(), Some(&Floor));
        for p in drawn(&effect, 1.0) {
            assert!(p.position.y > 0.049, "{:?}", p.position);
        }
    }
    effect.stop();
    for _ in 0..200 {
        effect.step(STEP, place, &Air::default(), Some(&Floor));
    }
    let left = drawn(&effect, 1.0);
    assert!(left.len() > 50);
    let resting = left
        .iter()
        .filter(|p| p.velocity.length() < 0.3 && p.position.y < 0.06);
    assert!(resting.count() * 10 > left.len() * 9);
}

#[test]
fn others_start_where_particles_hit_or_end() {
    let child = |name: &str, when, count| EmitterDef {
        after: Some(After {
            emitter: "one".into(),
            when,
            count: Span::just(count),
            inherit: 0.0,
        }),
        speed: Span::default(),
        life: Span::just(10.0),
        ..EmitterDef::new(name)
    };
    let drop = EmitterDef {
        gravity: 1.0,
        speed: Span::default(),
        hits: Some(Hits {
            bounce: 0.0,
            friction: 1.0,
            wear: 1.0,
            radius: 0.0,
        }),
        ..single()
    };
    let mut effect = started(
        EffectDef {
            warm_up: 0.0,
            emitters: vec![
                drop,
                child("splash", When::Hit, 7.0),
                child("mist", When::Ended, 3.0),
            ],
        },
        1,
    );
    let place = Place {
        position: Vec3::new(2.0, 1.0, 0.0),
        ..Place::default()
    };
    effect.jump(place);
    for _ in 0..60 {
        effect.step(STEP, place, &Air::default(), Some(&Floor));
    }
    let counts: Vec<(&str, usize)> = (effect.batches())
        .map(|b| (b.emitter().name.as_str(), b.len()))
        .collect();
    assert_eq!(counts, [("splash", 7), ("mist", 3)]);
    for p in drawn(&effect, 1.0) {
        assert!(
            (p.position - Vec3::new(2.0, 0.0, 0.0)).length() < 1e-3,
            "{:?}",
            p.position
        );
    }
}

#[test]
fn everything_drawn_is_inside_the_bounds() {
    let mut local = everything();
    for emitter in &mut local.emitters {
        emitter.local = true;
        emitter.hits = None;
        emitter.after = None;
    }
    for def in [everything(), local] {
        let mut effect = started(def, 9);
        for n in 0..90 {
            let place = Place {
                position: Vec3::new(n as f32 * 0.2, 1.0, 0.0),
                rotation: Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), n as f32 * 0.1),
                scale: 1.0,
            };
            effect.step(STEP, place, &Air::default(), Some(&Floor));
            for batch in effect.batches() {
                let (middle, radius) = batch.bounds();
                let mut places = Vec::new();
                for part in [0.0, 0.5, 1.0] {
                    let stretch = match batch.emitter().look.facing {
                        Facing::Velocity { stretch } => stretch,
                        _ => 0.0,
                    };
                    batch.draw(part, &mut places, |p| {
                        let long = p.velocity.length() * stretch;
                        (p.position, (p.size + long) * 0.5)
                    });
                    batch.trails(part, &mut places, &mut Vec::new(), |p| (p.position, 0.0));
                }
                for (at, size) in places {
                    let far = (at - middle).length() + size;
                    assert!(far <= radius + 1e-3, "{far} of {radius} in step {n}");
                }
            }
        }
    }
}

#[test]
fn a_trail_reaches_back_as_far_as_it_says() {
    let mut effect = started(
        alone(EmitterDef {
            speed: Span::just(2.0),
            trail: Some(Trail {
                seconds: 0.5,
                points: 10,
                width_over: Curve(vec![(0.0, 1.0), (1.0, 0.0)]),
                color_over: Gradient::constant([1.0; 4]),
                look: Look::default(),
                alone: true,
            }),
            ..single()
        }),
        1,
    );
    go(&mut effect, 60);
    for (steps, part) in [(0, 1.0), (1, 0.0), (0, 0.3), (0, 0.7), (1, 0.5), (3, 0.9)] {
        go(&mut effect, steps);
        let (mut points, mut strips) = (Vec::new(), Vec::new());
        let batch = effect.batches().next().unwrap();
        batch.trails(part, &mut points, &mut strips, |p| p);
        assert_eq!(strips.len(), 1);
        assert_eq!(strips[0], 0..points.len() as u32);
        let length = points[0].position.y - points[points.len() - 1].position.y;
        assert!((length - 1.0).abs() < 0.04, "{length}");
        assert!(
            points
                .windows(2)
                .all(|p| p[0].position.y >= p[1].position.y - 1e-5)
        );
        assert!(points.windows(2).all(|p| p[0].along < p[1].along));
        assert_eq!(points[points.len() - 1].width, 0.0);
        let mut dots = Vec::new();
        batch.draw(part, &mut dots, |p| p);
        assert!(dots.is_empty(), "only the ribbon is shown");
    }
}

#[test]
fn the_brightest_particles_light_their_surroundings() {
    let effect = {
        let mut effect = started(
            alone(EmitterDef {
                rate: 50.0,
                color_over: Gradient(vec![(0.0, [1.0; 4]), (1.0, [0.0, 0.0, 0.0, 1.0])]),
                lamp: Some(Lamp {
                    intensity: 2.0,
                    range: 5.0,
                    most: 3,
                }),
                ..EmitterDef::new("a")
            }),
            1,
        );
        go(&mut effect, 60);
        effect
    };
    let mut lamps = Vec::new();
    effect.batches().next().unwrap().lamps(1.0, &mut lamps);
    assert_eq!(lamps.len(), 3);
    assert!(lamps.windows(2).all(|l| l[0].color[0] >= l[1].color[0]));
    assert!(
        lamps[0].color[0] > 1.9 && lamps[2].color[0] > 1.7,
        "{lamps:?}"
    );
}

#[test]
fn warm_effects_are_already_going_and_tuning_changes_them() {
    let warm = started(
        EffectDef {
            warm_up: 2.0,
            emitters: vec![EmitterDef {
                rate: 100.0,
                ..EmitterDef::new("a")
            }],
        },
        1,
    );
    assert!((95..=101).contains(&warm.count()), "{}", warm.count());

    let effect = Arc::new(
        Effect::new(alone(EmitterDef {
            rate: 100.0,
            ..EmitterDef::new("a")
        }))
        .unwrap(),
    );
    let tuning = Tuning {
        amount: 0.5,
        size: 2.0,
        speed: 1.0,
        tint: [1.0, 0.0, 0.0, 0.5],
    };
    let mut half = Running::new(effect, 1, Place::default(), tuning, &Air::default());
    go(&mut half, 60);
    assert!((48..=51).contains(&half.count()), "{}", half.count());
    for p in drawn(&half, 1.0) {
        assert!((p.size - 0.2).abs() < 1e-6);
        assert!(p.color[1] == 0.0 && p.color[3] <= 0.5);
    }
}

#[test]
fn the_ready_made_effects_work() {
    for ready in READY_MADE {
        let name = ready.name;
        let def = EffectDef::from_json(ready.text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let has = ready.pictures.iter().map(|(file, _)| *file).collect();
        assert_eq!(def.pictures(), has, "{name}");
        let goes_on = def.emitters.iter().any(|e| e.after.is_none() && e.looping);
        let mut effect = started(def, 1);
        let place = Place {
            position: Vec3::new(0.0, 4.0, 0.0),
            ..Place::default()
        };
        effect.jump(place);
        let mut most = 0;
        for _ in 0..600 {
            effect.step(STEP, place, &Air::default(), Some(&Floor));
            most = most.max(effect.count());
        }
        assert!(most > 5, "{name}");
        assert_eq!(effect.finished(), !goes_on, "{name}");
    }
    let names: Vec<&str> = READY_MADE.iter().map(|ready| ready.name).collect();
    assert!(names.is_sorted());
    assert_eq!(names.len(), 6);
}

#[test]
fn a_ready_made_effect_brings_its_pictures_and_replaces_none() {
    let folder = std::env::temp_dir().join(format!("vfx-ready-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("smoke.png"), b"my own").unwrap();
    let fire = ReadyMade::named("Campfire").unwrap();
    let first = fire.bring(&folder).unwrap();
    assert_eq!(first.pictures(), ["flame.png", "smoke_2.png"].into());
    // What is there already is used again.
    assert_eq!(fire.bring(&folder).unwrap(), first);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
    assert_eq!(std::fs::read(folder.join("smoke.png")).unwrap(), b"my own");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn an_upright_particle_stands_on_its_foot() {
    let def = EmitterDef {
        rate: 0.0,
        bursts: vec![Burst {
            at: 0.0,
            count: Span::just(1.0),
        }],
        speed: Span::just(0.0),
        size: Span::just(2.0),
        aspect: 1.5,
        look: Look {
            facing: Facing::Upright { foot: 0.0 },
            ..Look::default()
        },
        ..EmitterDef::new("flame")
    };
    let mut effect = started(
        EffectDef {
            warm_up: 0.0,
            emitters: vec![def],
        },
        1,
    );
    go(&mut effect, 2);
    assert_eq!(drawn(&effect, 1.0)[0].position, Vec3::new(0.0, 1.5, 0.0));
    let (middle, radius) = effect.batches().next().unwrap().bounds();
    assert!((middle - Vec3::new(0.0, 3.0, 0.0)).length() <= radius);
}

#[test]
fn a_running_effect_takes_on_changes_and_keeps_its_particles() {
    let steady = |name: &str| EmitterDef {
        rate: 60.0,
        life: Span::just(5.0),
        ..EmitterDef::new(name)
    };
    let first = EffectDef {
        warm_up: 0.0,
        emitters: vec![steady("smoke"), steady("fire")],
    };
    let mut effect = started(first.clone(), 7);
    go(&mut effect, 60);
    let counts = |effect: &Running| effect.batches().map(|b| b.len()).collect::<Vec<_>>();
    let places = |effect: &Running| {
        let all = drawn(effect, 1.0).into_iter();
        all.map(|p| p.position).collect::<Vec<_>>()
    };
    let before = places(&effect);
    assert_eq!(counts(&effect), [60, 60]);

    // The same emitters in another order, one more, and everything that particles keep on the side.
    let mut next = first.clone();
    next.emitters.swap(0, 1);
    next.emitters.insert(1, steady("sparks"));
    next.emitters[0].hits = Some(Hits {
        bounce: 0.5,
        friction: 0.0,
        wear: 0.0,
        radius: 0.0,
    });
    next.emitters[0].trail = Some(Trail {
        seconds: 0.5,
        points: 8,
        width_over: Curve::constant(1.0),
        color_over: Gradient::constant([1.0; 4]),
        look: Look::default(),
        alone: false,
    });
    next.emitters[2].color = [[0.0, 1.0, 0.0, 1.0]; 2];
    effect.change(Arc::new(Effect::new(next.clone()).unwrap()));
    // The new one has none yet, so it does not count.
    assert_eq!(counts(&effect), [60, 60]);
    assert_eq!(places(&effect)[..60], before[60..], "nothing jumps");
    assert_eq!(places(&effect)[60..], before[..60]);
    assert!(drawn(&effect, 1.0)[60..].iter().all(|p| p.color[0] == 0.0));
    go(&mut effect, 60);
    assert_eq!(counts(&effect), [120, 60, 120]);

    // A new name alone is still the same emitter.
    next.emitters[2].name = "steam".to_owned();
    next.emitters[0].trail = None;
    next.emitters[0].hits = None;
    effect.change(Arc::new(Effect::new(next.clone()).unwrap()));
    assert_eq!(counts(&effect), [120, 60, 120]);
    // What moves with its emitter starts over, since its places mean something else.
    next.emitters[2].local = true;
    next.emitters.remove(1);
    effect.change(Arc::new(Effect::new(next).unwrap()));
    assert_eq!(counts(&effect), [120]);
    go(&mut effect, 60);
    assert_eq!(counts(&effect), [180, 60]);
}
