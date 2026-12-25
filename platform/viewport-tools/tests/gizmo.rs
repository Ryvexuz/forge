//! Drags are scripted from where a known world position appears on screen, so
//! the expected result never comes from the gizmo itself.

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use foundation::aabb::DAabb3;
use foundation::quat::DQuat;
use foundation::rng::SplitMix64;
use foundation::transform::DTransform;
use foundation::vec::DVec3;
use viewport_tools::{Axis, Change, Gizmo, Handle, Lens, Mode, Snap, Space, View, pick};

const SIZE: [f64; 2] = [1280.0, 720.0];
const UNITS: [DVec3; 3] = [DVec3::X, DVec3::Y, DVec3::Z];

fn v(x: f64, y: f64, z: f64) -> DVec3 {
    DVec3::new(x, y, z)
}

fn views() -> [View; 2] {
    [
        Lens::Perspective { fov_y: 0.9 },
        Lens::Orthographic { height: 9.0 },
    ]
    .map(|lens| View::look_at(v(6.0, 5.0, 8.0), v(1.0, 0.5, 0.0), DVec3::Y, lens, SIZE).unwrap())
}

fn target() -> DTransform {
    DTransform::new(
        v(1.0, 0.5, -0.5),
        // Turned so that no axis is hidden from the test cameras.
        DQuat::from_axis_angle(v(1.0, 2.0, -0.5), -0.4),
        v(1.5, 2.0, 0.5),
    )
}

/// The handles' axes for `gizmo`, worked out separately.
fn axes(gizmo: &Gizmo, at: &DTransform) -> [DVec3; 3] {
    if gizmo.mode == Mode::Scale || gizmo.space == Space::Local {
        UNITS.map(|unit| at.rotation.rotate_vec(unit))
    } else {
        UNITS
    }
}

fn close(a: DVec3, b: DVec3) -> bool {
    (a - b).length() < 1e-6
}

#[test]
fn a_ray_passes_through_the_point_it_was_aimed_at() {
    let mut rng = SplitMix64::new(5);
    for view in views() {
        for _ in 0..200 {
            let p = v(
                rng.next_f64_unit(),
                rng.next_f64_unit(),
                rng.next_f64_unit(),
            ) * 4.0
                - v(1.0, 1.0, 1.0);
            let ray = view.ray(view.project(p).unwrap());
            let off = (p - ray.origin).cross(ray.dir).length();
            assert!(off < 1e-9, "{off}");
        }
    }
    let [view, _] = views();
    assert!(view.project(v(12.0, 10.0, 16.0)).is_none(), "behind");
    // Up is up on screen and right is right.
    let centre = view.project(v(1.0, 0.5, 0.0)).unwrap();
    assert!((centre[0] - 640.0).abs() < 1e-9 && (centre[1] - 360.0).abs() < 1e-9);
    assert!(view.project(v(1.0, 0.6, 0.0)).unwrap()[1] < 360.0);
    assert!(view.project(v(1.1, 0.5, 0.0)).unwrap()[0] > 640.0);
}

#[test]
fn a_view_without_a_direction_or_size_is_refused() {
    let lens = Lens::Perspective { fov_y: 0.9 };
    let at = |eye, up, lens, size| View::look_at(eye, DVec3::ZERO, up, lens, size);
    assert!(at(DVec3::ZERO, DVec3::Y, lens, SIZE).is_none());
    assert!(at(DVec3::Y, DVec3::Y, lens, SIZE).is_none());
    assert!(at(DVec3::Z, DVec3::Y, lens, [0.0, 720.0]).is_none());
    assert!(at(DVec3::Z, DVec3::Y, Lens::Orthographic { height: 0.0 }, SIZE).is_none());
    assert!(at(DVec3::Z, DVec3::Y, lens, SIZE).is_some());
}

#[test]
fn an_axis_drag_follows_the_cursor_along_that_axis_only() {
    for view in views() {
        for space in [Space::World, Space::Local] {
            let gizmo = Gizmo {
                space,
                ..Gizmo::default()
            };
            let at = target();
            for axis in Axis::ALL {
                let along = axes(&gizmo, &at)[axis as usize];
                // Grab it part way out. The object must not jump to the cursor.
                let grabbed = at.translation + along * 0.3;
                let cursor = view.project(grabbed).unwrap();
                let mut drag = gizmo.begin(&view, &at, Handle::Axis(axis), cursor).unwrap();
                assert!(
                    matches!(drag.update(&view, cursor, Snap::default()), Some(Change::Move(by)) if by.length() < 1e-9)
                );
                for amount in [-1.5, 0.25, 2.0] {
                    let cursor = view.project(grabbed + along * amount).unwrap();
                    let moved = drag
                        .update(&view, cursor, Snap::default())
                        .unwrap()
                        .apply(at);
                    assert!(
                        close(moved.translation, at.translation + along * amount),
                        "{space:?} {axis:?}"
                    );
                    assert_eq!((moved.rotation, moved.scale), (at.rotation, at.scale));
                }
            }
        }
    }
}

#[test]
fn plane_and_screen_drags_keep_the_grabbed_point_under_the_cursor() {
    for view in views() {
        for space in [Space::World, Space::Local] {
            let gizmo = Gizmo {
                space,
                ..Gizmo::default()
            };
            let at = target();
            let [x, y, z] = axes(&gizmo, &at);
            for (handle, u, w) in [
                (Handle::Plane(Axis::X), y, z),
                (Handle::Plane(Axis::Y), x, z),
                (Handle::Plane(Axis::Z), x, y),
            ] {
                let grabbed = at.translation + u * 0.2 + w * 0.2;
                let mut drag = gizmo
                    .begin(&view, &at, handle, view.project(grabbed).unwrap())
                    .unwrap();
                let by = u * 0.8 - w * 0.6;
                let change =
                    drag.update(&view, view.project(grabbed + by).unwrap(), Snap::default());
                assert!(
                    close(change.unwrap().apply(at).translation, at.translation + by),
                    "{handle:?}"
                );
            }
            let from = view.project(at.translation).unwrap();
            let mut drag = gizmo.begin(&view, &at, Handle::View, from).unwrap();
            let to = [from[0] + 90.0, from[1] - 40.0];
            let moved = drag.update(&view, to, Snap::default()).unwrap().apply(at);
            let seen = view.project(moved.translation).unwrap();
            assert!((seen[0] - to[0]).hypot(seen[1] - to[1]) < 1e-6);
        }
    }
}

#[test]
fn turning_counts_every_full_circle() {
    for view in views() {
        for space in [Space::World, Space::Local] {
            let gizmo = Gizmo {
                mode: Mode::Rotate,
                space,
                ..Gizmo::default()
            };
            let at = target();
            for axis in Axis::ALL {
                let all = axes(&gizmo, &at);
                let (normal, u) = (all[axis as usize], all[(axis as usize + 1) % 3]);
                let w = normal.cross(u);
                let on_ring = |angle: f64| {
                    view.project(at.translation + (u * angle.cos() + w * angle.sin()) * 0.8)
                        .unwrap()
                };
                let mut drag = gizmo
                    .begin(&view, &at, Handle::Axis(axis), on_ring(0.4))
                    .unwrap();
                for (end, steps) in [(2.0 * TAU + 1.0, 90), (-TAU, 120)] {
                    let mut last = None;
                    let from = if end > 0.0 { 0.0 } else { 2.0 * TAU + 1.0 };
                    for i in 0..=steps {
                        let turned = from + (end - from) * f64::from(i) / f64::from(steps);
                        last = drag.update(&view, on_ring(0.4 + turned), Snap::default());
                    }
                    let Some(Change::Rotate { pivot, axis, angle }) = last else {
                        panic!("{last:?}")
                    };
                    assert!((angle - end).abs() < 1e-6, "{angle} {end}");
                    assert!(close(pivot, at.translation) && close(axis, normal));
                }
            }
        }
    }
}

#[test]
fn a_ring_seen_from_its_edge_still_turns_the_right_way() {
    let lens = Lens::Perspective { fov_y: 0.9 };
    let view = View::look_at(v(0.0, 0.0, 6.0), DVec3::ZERO, DVec3::Y, lens, SIZE).unwrap();
    let gizmo = Gizmo {
        mode: Mode::Rotate,
        ..Gizmo::default()
    };
    let at = DTransform::IDENTITY;
    let from = view.project(DVec3::ZERO).unwrap();
    assert_eq!(
        gizmo.hit(&view, &at, [from[0] + 40.0, from[1]]),
        Some(Handle::Axis(Axis::Y))
    );
    let mut drag = gizmo
        .begin(&view, &at, Handle::Axis(Axis::Y), from)
        .unwrap();
    // One handle length to the right is one radian, and the near side goes
    // right.
    let to = [from[0] + gizmo.size, from[1] + 25.0];
    let change = drag.update(&view, to, Snap::default()).unwrap();
    let Change::Rotate { angle, .. } = change else {
        panic!()
    };
    assert!((angle - 1.0).abs() < 1e-3, "{angle}");
    assert!(change.apply(at).transform_vec(DVec3::Z).x > 0.8);
}

#[test]
fn scaling_follows_the_cursor_along_the_objects_own_axes() {
    for view in views() {
        // World space makes no difference to scaling.
        for space in [Space::World, Space::Local] {
            let gizmo = Gizmo {
                mode: Mode::Scale,
                space,
                ..Gizmo::default()
            };
            let at = target();
            let own = axes(&gizmo, &at);
            for axis in Axis::ALL {
                let grab = |factor: f64| {
                    view.project(at.translation + own[axis as usize] * (0.5 * factor))
                        .unwrap()
                };
                let mut drag = gizmo
                    .begin(&view, &at, Handle::Axis(axis), grab(1.0))
                    .unwrap();
                let scaled = drag
                    .update(&view, grab(2.5), Snap::default())
                    .unwrap()
                    .apply(at);
                let mut expected = at.scale.to_array();
                expected[axis as usize] *= 2.5;
                assert!(close(scaled.scale, DVec3::from_array(expected)));
                assert!(close(scaled.translation, at.translation));
                // Dragging through the middle shrinks it but never flips it.
                let flat = drag
                    .update(&view, grab(-1.0), Snap::default())
                    .unwrap()
                    .apply(at);
                assert!(flat.scale.to_array().iter().all(|s| *s > 0.0));
            }
            let corner = |factor: f64| {
                view.project(at.translation + (own[0] + own[1]) * (0.2 * factor))
                    .unwrap()
            };
            let mut drag = gizmo
                .begin(&view, &at, Handle::Plane(Axis::Z), corner(1.0))
                .unwrap();
            let scaled = drag
                .update(&view, corner(3.0), Snap::default())
                .unwrap()
                .apply(at);
            assert!(close(scaled.scale, v(4.5, 6.0, 0.5)));

            let from = view.project(at.translation).unwrap();
            let mut drag = gizmo.begin(&view, &at, Handle::View, from).unwrap();
            let change = drag.update(&view, [from[0] + gizmo.size, from[1]], Snap::default());
            assert!(close(change.unwrap().apply(at).scale, at.scale * 2.0));
        }
    }
}

#[test]
fn steps_land_on_the_grid_in_the_world_and_count_from_the_start_in_local_space() {
    let [view, _] = views();
    let at = target();
    let snap = Snap {
        distance: 0.25,
        angle: PI / 12.0,
        scale: 0.1,
    };
    let drag_to = |gizmo: Gizmo, from: DVec3, to: DVec3| {
        let at_pixel = |p| view.project(p).unwrap();
        let mut drag = gizmo
            .begin(&view, &at, Handle::Axis(Axis::X), at_pixel(from))
            .unwrap();
        drag.update(&view, at_pixel(to), snap).unwrap()
    };
    let grab = at.translation + DVec3::X * 0.3;
    let on_grid = DTransform {
        translation: v(1.07, 0.61, -0.5),
        ..at
    };
    let mut drag = Gizmo::default()
        .begin(
            &view,
            &on_grid,
            Handle::Axis(Axis::X),
            view.project(on_grid.translation + DVec3::X * 0.3).unwrap(),
        )
        .unwrap();
    let cursor = view.project(on_grid.translation + DVec3::X * 0.9).unwrap();
    let moved = drag
        .update(&view, cursor, snap)
        .unwrap()
        .apply(on_grid)
        .translation;
    assert!(
        close(moved, v(1.75, 0.61, -0.5)),
        "only the dragged axis snaps: {moved:?}"
    );
    assert!(
        matches!(drag_to(Gizmo::default(), grab, grab + DVec3::X * 0.6), Change::Move(by) if close(by, DVec3::X * 0.5))
    );

    let local = Gizmo {
        space: Space::Local,
        ..Gizmo::default()
    };
    let own = axes(&local, &at)[0];
    let grab = at.translation + own * 0.3;
    assert!(
        matches!(drag_to(local, grab, grab + own * 0.6), Change::Move(by) if close(by, own * 0.5))
    );

    let scale = Gizmo {
        mode: Mode::Scale,
        ..Gizmo::default()
    };
    let grab = at.translation + own * 0.5;
    let Change::Scale { factors, .. } = drag_to(scale, grab, at.translation + own * 0.62) else {
        panic!()
    };
    assert!((factors.x - 1.2).abs() < 1e-9 && factors.y == 1.0);

    let turn = Gizmo {
        mode: Mode::Rotate,
        ..Gizmo::default()
    };
    let ring =
        |angle: f64| at.translation + (DVec3::Y * angle.cos() + DVec3::Z * angle.sin()) * 0.7;
    let Change::Rotate { angle, .. } = drag_to(turn, ring(0.0), ring(0.6)) else {
        panic!()
    };
    assert!((angle - PI / 6.0).abs() < 1e-9);
}

#[test]
fn handles_that_point_at_the_viewer_cannot_be_grabbed() {
    let lens = Lens::Perspective { fov_y: 0.9 };
    let view = View::look_at(v(0.0, 0.0, 6.0), DVec3::ZERO, DVec3::Y, lens, SIZE).unwrap();
    let at = DTransform::IDENTITY;
    let centre = view.project(DVec3::ZERO).unwrap();
    for mode in [Mode::Move, Mode::Scale] {
        let gizmo = Gizmo {
            mode,
            ..Gizmo::default()
        };
        let shown: Vec<_> = gizmo.shapes(&view, &at).iter().map(|s| s.handle).collect();
        for hidden in [
            Handle::Axis(Axis::Z),
            Handle::Plane(Axis::X),
            Handle::Plane(Axis::Y),
        ] {
            assert!(!shown.contains(&hidden), "{mode:?} {hidden:?}");
            assert!(gizmo.begin(&view, &at, hidden, centre).is_none());
        }
        for visible in [
            Handle::Axis(Axis::X),
            Handle::Axis(Axis::Y),
            Handle::Plane(Axis::Z),
            Handle::View,
        ] {
            assert!(shown.contains(&visible), "{mode:?} {visible:?}");
        }
        assert_eq!(gizmo.hit(&view, &at, centre), Some(Handle::View));
        assert_eq!(
            gizmo.hit(&view, &at, [centre[0] + 85.0, centre[1] + 3.0]),
            Some(Handle::Axis(Axis::X))
        );
        assert_eq!(
            gizmo.hit(&view, &at, [centre[0] - 2.0, centre[1] - 60.0]),
            Some(Handle::Axis(Axis::Y))
        );
        assert_eq!(
            gizmo.hit(&view, &at, [centre[0] + 33.0, centre[1] - 33.0]),
            Some(Handle::Plane(Axis::Z))
        );
        assert_eq!(gizmo.hit(&view, &at, [centre[0] + 200.0, centre[1]]), None);
    }
    let behind = DTransform {
        translation: v(0.0, 0.0, 20.0),
        ..at
    };
    assert!(Gizmo::default().shapes(&view, &behind).is_empty());
}

#[test]
fn handles_keep_their_size_on_screen_at_any_distance() {
    for z in [0.0, -50.0, -5000.0] {
        let lens = Lens::Perspective { fov_y: 0.9 };
        let view =
            View::look_at(v(0.0, 0.0, 6.0), v(0.0, 0.0, -1.0), DVec3::Y, lens, SIZE).unwrap();
        let at = DTransform {
            translation: v(0.0, 0.0, z),
            ..DTransform::IDENTITY
        };
        let shapes = Gizmo::default().shapes(&view, &at);
        let line = shapes
            .iter()
            .find(|s| s.handle == Handle::Axis(Axis::X))
            .unwrap();
        assert!((line.points[1][0] - 640.0 - 90.0).abs() < 1e-6);
    }
}

#[test]
fn past_the_horizon_a_drag_holds_and_no_cursor_breaks_it() {
    let lens = Lens::Perspective { fov_y: 1.2 };
    let view = View::look_at(v(0.0, 2.0, 6.0), v(0.0, 1.0, 0.0), DVec3::Y, lens, SIZE).unwrap();
    let at = DTransform::IDENTITY;
    let gizmo = Gizmo::default();
    let from = view.project(v(0.2, 0.0, 0.2)).unwrap();
    let mut drag = gizmo
        .begin(&view, &at, Handle::Plane(Axis::Y), from)
        .unwrap();
    assert!(
        drag.update(&view, [640.0, 5.0], Snap::default()).is_none(),
        "the sky is not on the ground"
    );
    let ground = view.project(v(0.2, 0.0, -30.2)).unwrap();
    assert!(drag.update(&view, ground, Snap::default()).is_some());

    let mut rng = SplitMix64::new(11);
    for view in views() {
        for mode in [Mode::Move, Mode::Rotate, Mode::Scale] {
            for space in [Space::World, Space::Local] {
                let gizmo = Gizmo {
                    mode,
                    space,
                    ..Gizmo::default()
                };
                let at = target();
                for shape in gizmo.shapes(&view, &at) {
                    let Some(mut drag) = gizmo.begin(&view, &at, shape.handle, shape.points[0])
                    else {
                        panic!("{mode:?} {:?} is drawn but cannot be dragged", shape.handle);
                    };
                    for _ in 0..40 {
                        let cursor = [
                            rng.next_f64_unit() * 4000.0 - 1500.0,
                            rng.next_f64_unit() * 4000.0 - 1500.0,
                        ];
                        if let Some(change) = drag.update(&view, cursor, Snap::default()) {
                            let to = change.apply(at);
                            assert!(to.translation.is_finite() && to.scale.is_finite());
                            assert!((to.rotation.norm() - 1.0).abs() < 1e-9);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_group_turns_and_grows_around_the_dragged_object() {
    let pivot = v(1.0, 0.0, 0.0);
    let other = DTransform {
        translation: v(3.0, 0.0, 0.0),
        ..DTransform::IDENTITY
    };
    let turned = Change::Rotate {
        pivot,
        axis: DVec3::Y,
        angle: FRAC_PI_2,
    }
    .apply(other);
    assert!(close(turned.translation, v(1.0, 0.0, -2.0)));
    assert!(close(turned.transform_vec(DVec3::X), v(0.0, 0.0, -1.0)));
    let grown = Change::Scale {
        pivot,
        axes: UNITS,
        factors: v(2.0, 3.0, 1.0),
    }
    .apply(other);
    assert!(close(grown.translation, v(5.0, 0.0, 0.0)));
    assert!(close(grown.scale, v(2.0, 3.0, 1.0)));
}

#[test]
fn the_nearest_box_under_the_cursor_is_picked() {
    let unit = DAabb3::new(v(-0.5, -0.5, -0.5), v(0.5, 0.5, 0.5));
    let at = |x: f64, z: f64, scale: DVec3| DTransform {
        translation: v(x, 0.5, z),
        scale,
        ..DTransform::IDENTITY
    };
    for view in views() {
        let sight = view.toward_eye(v(1.0, 0.5, 0.0));
        let nearer = DTransform {
            translation: v(1.0, 0.5, 0.0) + sight * 2.0,
            ..DTransform::IDENTITY
        };
        // The far one is large, so a distance in its own space would lie.
        let far = at(1.0, 0.0, v(1.5, 1.5, 1.5));
        let cursor = view.project(v(1.0, 0.5, 0.0)).unwrap();
        let hit = pick(
            &view,
            cursor,
            [
                ("far", unit, far.to_mat4()),
                ("near", unit, nearer.to_mat4()),
                ("flat", unit, at(1.0, 0.0, DVec3::ZERO).to_mat4()),
            ],
        );
        assert_eq!(hit.unwrap().0, "near");
        assert_eq!(
            pick(&view, cursor, [("far", unit, far.to_mat4())])
                .unwrap()
                .0,
            "far"
        );
        // A thin turned plank is hit on its length and missed beside it.
        let plank = DTransform::new(
            v(1.0, 0.5, 0.0),
            DQuat::from_axis_angle(DVec3::Y, 0.8),
            v(4.0, 0.1, 0.1),
        );
        let end = plank.transform_point(v(0.45, 0.0, 0.0));
        let beside = end + v(0.0, 0.6, 0.0);
        assert!(
            pick(
                &view,
                view.project(end).unwrap(),
                [((), unit, plank.to_mat4())]
            )
            .is_some()
        );
        assert!(
            pick(
                &view,
                view.project(beside).unwrap(),
                [((), unit, plank.to_mat4())]
            )
            .is_none()
        );
        assert!(pick(&view, [3.0, 3.0], [((), unit, far.to_mat4())]).is_none());
    }
}
