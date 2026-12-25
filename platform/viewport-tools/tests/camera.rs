use foundation::aabb::DAabb3;
use foundation::mat::DMat4;
use foundation::quat::DQuat;
use foundation::rng::SplitMix64;
use foundation::transform::DTransform;
use foundation::vec::DVec3;
use viewport_tools::{Camera, Catch, Region, Side, Up};

const SIZE: [f64; 2] = [900.0, 600.0];

fn v(x: f64, y: f64, z: f64) -> DVec3 {
    DVec3::new(x, y, z)
}

fn close(a: DVec3, b: DVec3) -> bool {
    (a - b).length() < 1e-9 * (1.0 + b.length())
}

fn same_pixel(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6
}

/// Cameras of both kinds, in both worlds, looking several ways.
fn cameras() -> Vec<Camera> {
    let mut all = Vec::new();
    for up in [Up::Y, Up::Z] {
        for orthographic in [false, true] {
            for turn in [[0.0, 0.0], [340.0, -120.0], [-90.0, 900.0]] {
                let mut camera = Camera::new(up);
                camera.pivot = v(3.0, -2.0, 7.0);
                camera.orthographic = orthographic;
                camera.orbit(turn);
                all.push(camera);
            }
        }
    }
    all
}

#[test]
fn the_scene_follows_the_mouse() {
    for camera in cameras() {
        let at = |camera: &Camera, point| camera.view(SIZE).unwrap().project(point).unwrap();
        assert!(same_pixel(at(&camera, camera.pivot), [450.0, 300.0]));

        let mut panned = camera;
        panned.pan([70.0, -30.0], SIZE);
        assert!(same_pixel(at(&panned, camera.pivot), [520.0, 270.0]));

        // The point under the cursor beside the pivot holds still.
        let cursor = [610.0, 140.0];
        let mut aside = camera;
        aside.pan([450.0 - cursor[0], 300.0 - cursor[1]], SIZE);
        for steps in [3.0, -2.5] {
            let mut zoomed = camera;
            zoomed.zoom(steps, cursor, SIZE);
            assert!(same_pixel(at(&zoomed, aside.pivot), cursor));
            assert_eq!(zoomed.distance() < camera.distance(), steps > 0.0);
        }
    }
}

#[test]
fn turning_keeps_the_pivot_or_the_eye() {
    for camera in cameras() {
        let mut orbited = camera;
        orbited.orbit([33.0, 21.0]);
        assert_eq!(orbited.pivot, camera.pivot);
        let mut looked = camera;
        looked.look([33.0, 21.0]);
        assert!(close(looked.eye(), camera.eye()));
        assert!(close(looked.forward(), orbited.forward()));
        assert!((looked.pivot - looked.eye()).length() - camera.distance() < 1e-9);
    }
    // Looking right turns right, and pulling the mouse down looks down.
    let mut camera = Camera::new(Up::Y);
    camera.stand(Side::Front);
    camera.look([40.0, 40.0]);
    let forward = camera.forward();
    assert!(forward.x > 0.0 && forward.y < 0.0 && forward.z < 0.0);
    // It stops at straight down instead of going over.
    camera.orbit([0.0, 1e6]);
    assert!(close(camera.forward(), -DVec3::Y));
}

#[test]
fn every_side_shows_the_world_the_right_way_up() {
    let sides = |up| {
        [
            Side::Front,
            Side::Back,
            Side::Left,
            Side::Right,
            Side::Top,
            Side::Bottom,
        ]
        .map(|side| {
            let mut camera = Camera::new(up);
            camera.stand(side);
            let view = camera.view(SIZE).unwrap();
            (camera.forward(), view.right())
        })
    };
    let (x, y, z) = (DVec3::X, DVec3::Y, DVec3::Z);
    let expected = [
        (Up::Y, [(-z, x), (z, -x), (x, z), (-x, -z), (-y, x), (y, x)]),
        (Up::Z, [(y, x), (-y, -x), (x, -y), (-x, y), (-z, x), (z, x)]),
    ];
    for (up, expected) in expected {
        for (got, want) in sides(up).into_iter().zip(expected) {
            assert!(
                close(got.0, want.0) && close(got.1, want.1),
                "{up:?} {got:?} {want:?}"
            );
        }
    }
}

#[test]
fn flying_follows_the_view_but_rises_to_the_sky() {
    for camera in cameras() {
        let mut flown = camera;
        flown.fly([0.0, 0.0, 2.0]);
        assert!(close(flown.eye(), camera.eye() + camera.forward() * 2.0));
        let mut risen = camera;
        risen.fly([0.0, 3.0, 0.0]);
        let sky = if camera.up == Up::Y {
            DVec3::Y
        } else {
            DVec3::Z
        };
        assert!(close(risen.eye(), camera.eye() + sky * 3.0));
    }
}

#[test]
fn framing_fits_the_whole_ball_and_wastes_little_room() {
    for camera in cameras() {
        for size in [SIZE, [300.0, 900.0]] {
            let (mut camera, centre, radius) = (camera, v(-40.0, 5.0, 8.0), 3.0);
            camera.frame(centre, radius, size);
            let view = camera.view(size).unwrap();
            let mut widest = [0.0f64; 2];
            for i in 0..4000 {
                // Even points on the ball.
                let height = 1.0 - (i as f64 + 0.5) / 2000.0;
                let (sin, cos) = (i as f64 * 2.399_963).sin_cos();
                let ring = (1.0 - height * height).sqrt();
                let at = view
                    .project(centre + v(ring * cos, height, ring * sin) * radius)
                    .unwrap();
                for axis in 0..2 {
                    widest[axis] = widest[axis].max((at[axis] / size[axis] - 0.5).abs() * 2.0);
                }
            }
            let widest = widest[0].max(widest[1]);
            assert!((0.8..1.0).contains(&widest), "{widest} {size:?} {camera:?}");
        }
    }
}

#[test]
fn a_rectangle_catches_what_it_touches_and_nothing_else() {
    const GRID: usize = 16;
    let mut rng = SplitMix64::new(7);
    let mut roll = |low: f64, high: f64| rng.range_f64(low, high);
    let unit = DAabb3::new(DVec3::splat(-0.5), DVec3::splat(0.5));
    let mut caught = [0; 3];
    for camera in cameras() {
        let view = camera.view(SIZE).unwrap();
        for _ in 0..150 {
            let at = DTransform::new(
                camera.pivot + v(roll(-5.0, 5.0), roll(-5.0, 5.0), roll(-5.0, 5.0)),
                DQuat::from_axis_angle(DVec3::Y, roll(0.0, 6.0))
                    * DQuat::from_axis_angle(DVec3::X, roll(0.0, 6.0)),
                v(roll(0.1, 5.0), roll(0.1, 5.0), roll(0.1, 5.0)),
            )
            .to_mat4();
            let corner = [roll(0.0, 900.0), roll(0.0, 600.0)];
            let region = Region::new(
                corner,
                [
                    corner[0] + roll(-800.0, 800.0),
                    corner[1] + roll(-800.0, 800.0),
                ],
            );
            let touching = region.catches(&view, unit, &at, Catch::Touching);
            let inside = region.catches(&view, unit, &at, Catch::Inside);

            let place = |i: usize| i as f64 / GRID as f64 - 0.5;
            let mut points = Vec::new();
            for i in 0..=GRID {
                for j in 0..=GRID {
                    for k in 0..=GRID {
                        let point = at.transform_point(v(place(i), place(j), place(k)));
                        points.push(view.project(point).expect("all in front"));
                    }
                }
            }
            let holds = |p: &[f64; 2], margin: f64| {
                (0..2).all(|a| p[a] >= region.min()[a] - margin && p[a] <= region.max()[a] + margin)
            };
            // Between two neighbouring points the box can hide a gap.
            let gap = (0..2)
                .map(|a| {
                    let of = |p: &[f64; 2]| p[a];
                    points.iter().map(of).fold(f64::MIN, f64::max)
                        - points.iter().map(of).fold(f64::MAX, f64::min)
                })
                .fold(0.0, f64::max)
                / 8.0;
            if touching {
                assert!(points.iter().any(|p| holds(p, gap)), "{region:?} {at:?}");
            } else {
                assert!(!points.iter().any(|p| holds(p, 0.0)), "{region:?} {at:?}");
            }
            assert_eq!(inside, points.iter().all(|p| holds(p, 0.0)));
            caught[usize::from(touching) + usize::from(inside)] += 1;
        }
    }
    assert!(caught.iter().all(|&n| n > 20), "{caught:?}");
}

#[test]
fn a_floor_under_the_camera_is_touched_but_never_inside() {
    let mut camera = Camera::new(Up::Y);
    camera.frame(DVec3::ZERO, 2.0, SIZE);
    let view = camera.view(SIZE).unwrap();
    let floor = DAabb3::new(v(-500.0, -0.1, -500.0), v(500.0, 0.0, 500.0));
    let all = Region::new([0.0, 0.0], SIZE);
    let to_world = DMat4::IDENTITY;
    assert!(all.catches(&view, floor, &to_world, Catch::Touching));
    assert!(!all.catches(&view, floor, &to_world, Catch::Inside));
    // Behind the camera there is nothing to touch.
    let behind = DMat4::from_translation(camera.eye() - camera.forward() * 5.0);
    let small = DAabb3::new(DVec3::splat(-0.5), DVec3::splat(0.5));
    assert!(!all.catches(&view, small, &behind, Catch::Touching));
    // Beside the view, partly behind the camera.
    let beside = DAabb3::new(v(-1.0, -1.0, -50.0), v(1.0, 1.0, 50.0));
    let right = DMat4::from_translation(camera.eye() + view.right() * 400.0);
    assert!(!all.catches(&view, beside, &right, Catch::Touching));
}

#[test]
fn lines_are_cut_at_the_camera_and_keep_their_direction() {
    for camera in cameras() {
        let view = camera.view(SIZE).unwrap();
        let forward = camera.forward();
        let ahead = camera.pivot + view.right() * 0.7 + view.up() * 0.2;
        let other = camera.pivot - view.right() * 1.3;
        let line = view.project_line(ahead, other).unwrap();
        assert!(same_pixel(line[0], view.project(ahead).unwrap()));
        assert!(same_pixel(line[1], view.project(other).unwrap()));
        if camera.orthographic {
            continue;
        }
        let behind = view.eye() - forward * 5.0 + view.right() * 2.0;
        assert_eq!(view.project_line(behind, behind + view.up()), None);
        // Whichever end is behind, the visible part is the same.
        let there = view.project_line(ahead, behind).unwrap();
        let back = view.project_line(behind, ahead).unwrap();
        assert!(same_pixel(there[0], view.project(ahead).unwrap()));
        assert!(same_pixel(back[1], there[0]));
        let far = |a: [f64; 2]| a[0].abs().max(a[1].abs());
        assert!((far(there[1]) - far(back[0])).abs() < 1e-3 * far(there[1]));
        // A point halfway to the eye lies on it.
        let t = 0.2;
        let on = view.project(ahead + (behind - ahead) * t).unwrap();
        let along = [there[1][0] - there[0][0], there[1][1] - there[0][1]];
        let to = [on[0] - there[0][0], on[1] - there[0][1]];
        let aside = (along[0] * to[1] - along[1] * to[0]) / along[0].hypot(along[1]);
        assert!(aside.abs() < 1e-3, "{aside}");
        assert!(along[0] * to[0] + along[1] * to[1] >= 0.0);
    }
    let view = cameras()[0].view(SIZE).unwrap();
    assert_eq!(
        view.project_line(v(f64::NAN, 0.0, 0.0), v(1.0, 0.0, 0.0)),
        None
    );
}

#[test]
fn a_camera_stands_where_somebody_looks_from() {
    for camera in cameras() {
        if camera.orthographic {
            continue;
        }
        let view = camera.view(SIZE).unwrap();
        // However long the way is that it is told.
        let same = Camera::standing(
            camera.up,
            view.eye(),
            view.forward() * 7.0,
            camera.distance(),
        );
        let now = same.view(SIZE).unwrap();
        assert!(close(now.eye(), view.eye()), "{camera:?} {same:?}");
        assert!(close(now.forward(), view.forward()));
        // Straight up or down, the way that it looks does not say how it is turned.
        let sky = match camera.up {
            Up::Y => DVec3::Y,
            Up::Z => DVec3::Z,
        };
        let steep = view.forward().cross(sky).length() < 1e-9;
        assert!(steep || close(now.up(), view.up()));
        assert!(close(same.pivot, camera.pivot));
    }
    // Straight down it is still one that can be turned.
    let mut down = Camera::standing(Up::Y, v(1.0, 5.0, 2.0), v(0.0, -1.0, 0.0), 3.0);
    let view = down.view(SIZE).unwrap();
    assert!(close(view.forward(), v(0.0, -1.0, 0.0)) && close(down.pivot, v(1.0, 2.0, 2.0)));
    down.look([10.0, 10.0]);
    assert!(close(down.view(SIZE).unwrap().eye(), v(1.0, 5.0, 2.0)));
    assert!(
        Camera::standing(Up::Z, v(0.0, 0.0, 0.0), v(0.0, 0.0, 0.0), 1.0)
            .view(SIZE)
            .is_some()
    );
}
