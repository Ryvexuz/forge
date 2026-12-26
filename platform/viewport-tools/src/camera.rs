//! Moving around a 3D view: orbit, pan, zoom, fly and frame.

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use foundation::vec::DVec3;

use crate::view::{Lens, View};

/// The axis that points at the sky.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Up {
    Y,
    Z,
}

/// The side of the world the camera stands on, looking at the other one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
}

impl Up {
    /// The way ahead of a camera that is not turned, and the way to the sky.
    fn ground(self) -> (DVec3, DVec3) {
        match self {
            Self::Y => (-DVec3::Z, DVec3::Y),
            Self::Z => (DVec3::Y, DVec3::Z),
        }
    }
}

/// A camera that looks at a point from a distance and never rolls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// What the camera looks at and turns around.
    pub pivot: DVec3,
    pub up: Up,
    /// Draw without perspective. The pivot keeps its size on screen.
    pub orthographic: bool,
    /// Vertical field of view in radians.
    pub fov_y: f64,
    /// Turn to the right, in radians.
    yaw: f64,
    /// Tilt upwards, in radians.
    pitch: f64,
    distance: f64,
}

/// Radians for one pixel of mouse travel.
const TURN: f64 = 0.005;
/// How much closer one wheel step gets.
const STEP: f64 = 0.85;
const NEAREST: f64 = 1e-3;
const FARTHEST: f64 = 1e7;
/// Without perspective the camera stands this many times further back, so
/// that objects between it and the pivot stay in front of it.
const STAND_BACK: f64 = 100.0;
/// Room around a framed object.
const MARGIN: f64 = 1.15;

impl Camera {
    /// Above and in front of the origin, looking down at it.
    pub fn new(up: Up) -> Self {
        Self {
            pivot: DVec3::ZERO,
            up,
            orthographic: false,
            fov_y: 60f64.to_radians(),
            yaw: -PI / 5.0,
            pitch: -PI / 7.0,
            distance: 12.0,
        }
    }

    /// Stands at `eye` and looks along `forward`, at a pivot that is `distance` away. It does not
    /// lean to a side.
    pub fn standing(up: Up, eye: DVec3, forward: DVec3, distance: f64) -> Self {
        let mut camera = Self::new(up);
        let (ahead, sky) = up.ground();
        let forward = forward.try_normalize(1e-12).unwrap_or(ahead);
        camera.distance = distance.clamp(NEAREST, FARTHEST);
        let (aside, on) = (forward.dot(DVec3::X), forward.dot(ahead));
        // More exact than the arc sine where it looks straight up or down.
        camera.pitch = forward.dot(sky).atan2(aside.hypot(on));
        camera.yaw = aside.atan2(on).rem_euclid(TAU);
        camera.pivot = eye + camera.forward() * camera.distance;
        camera
    }

    pub fn distance(&self) -> f64 {
        self.distance
    }

    /// Right, up and forward, each of length one. Defined even when looking
    /// straight down.
    fn axes(&self) -> [DVec3; 3] {
        let (ahead, sky) = self.up.ground();
        let (turn, tilt) = (self.yaw.sin_cos(), self.pitch.sin_cos());
        let level = DVec3::X * turn.0 + ahead * turn.1;
        [
            DVec3::X * turn.1 - ahead * turn.0,
            sky * tilt.1 - level * tilt.0,
            level * tilt.1 + sky * tilt.0,
        ]
    }

    pub fn forward(&self) -> DVec3 {
        self.axes()[2]
    }

    pub fn eye(&self) -> DVec3 {
        self.pivot - self.forward() * self.distance
    }

    /// This camera in a view of `size` pixels. `None` if the size is
    /// unusable.
    pub fn view(&self, size: [f64; 2]) -> Option<View> {
        let [_, up, forward] = self.axes();
        let (lens, back) = if self.orthographic {
            let height = self.height();
            (
                Lens::Orthographic { height },
                self.distance.max(height) * STAND_BACK,
            )
        } else {
            (Lens::Perspective { fov_y: self.fov_y }, self.distance)
        };
        View::look_at(self.pivot - forward * back, self.pivot, up, lens, size)
    }

    /// World units from the bottom to the top of the view, at the pivot.
    fn height(&self) -> f64 {
        2.0 * self.distance * (self.fov_y * 0.5).tan()
    }

    /// Turn around the pivot, so that the scene follows a mouse that moved by
    /// `by` pixels.
    pub fn orbit(&mut self, by: [f64; 2]) {
        self.yaw = (self.yaw + by[0] * TURN).rem_euclid(TAU);
        self.pitch = (self.pitch - by[1] * TURN).clamp(-FRAC_PI_2, FRAC_PI_2);
    }

    /// Turn the camera where it stands.
    pub fn look(&mut self, by: [f64; 2]) {
        let eye = self.eye();
        self.orbit(by);
        self.pivot = eye + self.forward() * self.distance;
    }

    /// Slide the scene along with a mouse that moved by `by` pixels in a view
    /// of `size`. The point at the pivot stays under the cursor.
    pub fn pan(&mut self, by: [f64; 2], size: [f64; 2]) {
        let [right, up, _] = self.axes();
        let pixel = self.height() / size[1];
        self.pivot += up * (by[1] * pixel) - right * (by[0] * pixel);
    }

    /// Move closer by wheel `steps`, or away if negative. What lies under the
    /// cursor at the pivot's depth stays there.
    pub fn zoom(&mut self, steps: f64, cursor: [f64; 2], size: [f64; 2]) {
        let [right, up, _] = self.axes();
        let before = self.distance;
        self.distance = (before * STEP.powf(steps)).clamp(NEAREST, FARTHEST);
        let pixel = 2.0 * (before - self.distance) * (self.fov_y * 0.5).tan() / size[1];
        self.pivot += right * ((cursor[0] - size[0] * 0.5) * pixel)
            + up * ((size[1] * 0.5 - cursor[1]) * pixel);
    }

    /// Move by world units to the right, up towards the sky, and forward.
    pub fn fly(&mut self, by: [f64; 3]) {
        let [right, _, forward] = self.axes();
        let (_, sky) = self.up.ground();
        self.pivot += right * by[0] + sky * by[1] + forward * by[2];
    }

    /// Fit a ball around `centre` into a view of `size`, keeping the
    /// direction.
    pub fn frame(&mut self, centre: DVec3, radius: f64, size: [f64; 2]) {
        let half = (self.fov_y * 0.5).tan() * (size[0] / size[1]).min(1.0);
        let radius = radius.max(NEAREST) * MARGIN;
        self.pivot = centre;
        self.distance = if self.orthographic {
            radius / half
        } else {
            radius / half.atan().sin()
        }
        .clamp(NEAREST, FARTHEST);
    }

    /// Look at the pivot from `side`.
    pub fn stand(&mut self, side: Side) {
        (self.yaw, self.pitch) = match side {
            Side::Front => (0.0, 0.0),
            Side::Back => (PI, 0.0),
            Side::Left => (FRAC_PI_2, 0.0),
            Side::Right => (3.0 * FRAC_PI_2, 0.0),
            Side::Top => (0.0, -FRAC_PI_2),
            Side::Bottom => (0.0, FRAC_PI_2),
        };
    }
}
