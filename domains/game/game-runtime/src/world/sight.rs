//! What the player here has in front of them: the picture, the pointer and the devices.

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{ControlName, Daylight, Device, SightHost};
use live_link::level_document::{Finish, FinishZone, WorldSettings};

use super::state::{Moment, World, no_action};

/// What scripts change about the picture here.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Sight {
    pub finish: Way<Finish>,
    pub daylight: Way<Daylight>,
}

/// What there is a way between.
pub trait Mixed: Copy + PartialEq {
    fn mixed(self, to: Self, part: f32) -> Self;
}

impl Mixed for Finish {
    fn mixed(self, to: Self, part: f32) -> Self {
        self.mixed(to, part)
    }
}

impl Mixed for Daylight {
    fn mixed(self, to: Self, part: f32) -> Self {
        self.mixed(to, part)
    }
}

/// On the way from one look to another. `None` is as the level has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Way<T> {
    from: Option<T>,
    to: Option<T>,
    /// Seconds since `from`, and until `to`.
    passed: f32,
    seconds: f32,
}

impl<T> Default for Way<T> {
    fn default() -> Self {
        Self {
            from: None,
            to: None,
            passed: 0.0,
            seconds: 0.0,
        }
    }
}

impl Sight {
    pub fn go_on(&mut self, seconds: f32) {
        self.finish.go_on(seconds);
        self.daylight.go_on(seconds);
    }
}

/// The numbers of a daylight. The last three are the way to the moon, zeros where that follows from its day.
const LIGHT: usize = 17;
/// Those of a saved game from before there was a moon.
const MOONLESS: usize = 11;

fn of_light(mut light: Daylight) -> Vec<f32> {
    let mut all = [light.from.to_array(), light.color.to_array()].concat();
    all.extend(light.numbers().map(|(_, number, _)| *number));
    all.extend(light.moon_from.unwrap_or(Vec3::ZERO).to_array());
    all
}

fn to_light(all: &[f32]) -> Option<Daylight> {
    if ![LIGHT, MOONLESS].contains(&all.len()) || all.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let mut light = Daylight {
        from: Vec3::new(all[0], all[1], all[2]),
        color: Vec3::new(all[3], all[4], all[5]),
        ..Daylight::default()
    };
    for ((_, number, _), value) in light.numbers().into_iter().zip(&all[6..]) {
        *number = *value;
    }
    if let Some(&[x, y, z]) = all.get(LIGHT - 3..) {
        let from = Vec3::new(x, y, z);
        light.moon_from = (from.length() > 0.0).then_some(from);
    }
    (light.from.length() > 0.0).then_some(light)
}

impl Way<Daylight> {
    /// For the saved game: the seconds that passed and all of them, where it comes from, and where it goes.
    pub fn kept(&self) -> Option<[Vec<f32>; 3]> {
        let light = |light: Option<Daylight>| light.map(of_light).unwrap_or_default();
        let times = vec![self.passed, self.seconds];
        (*self != Self::default()).then(|| [times, light(self.from), light(self.to)])
    }

    pub fn of_kept([times, from, to]: &[Vec<f32>; 3]) -> Option<Self> {
        let light = |all: &Vec<f32>| match all.is_empty() {
            true => Some(None),
            false => to_light(all).map(Some),
        };
        match times[..] {
            [passed, seconds] if passed.is_finite() && seconds.is_finite() => Some(Self {
                from: light(from)?,
                to: light(to)?,
                passed,
                seconds,
            }),
            _ => None,
        }
    }
}

impl<T: Mixed> Way<T> {
    fn go_on(&mut self, seconds: f32) {
        self.passed = (self.passed + seconds).min(self.seconds);
    }

    /// `usual` is that of the level where the picture is taken.
    pub fn now(&self, usual: T) -> T {
        let to = self.to.unwrap_or(usual);
        if self.passed >= self.seconds {
            return to;
        }
        (self.from.unwrap_or(usual)).mixed(to, self.passed / self.seconds)
    }

    /// Where another change starts.
    fn goal(&self, usual: T) -> Option<T> {
        if self.passed >= self.seconds {
            return self.to;
        }
        Some(self.now(usual))
    }

    fn turn_to(&mut self, to: T, usual: T, seconds: f32) {
        *self = Self {
            from: self.goal(usual),
            // Then the level has its say again, also where it has something else for a place.
            to: (to != usual).then_some(to),
            passed: 0.0,
            seconds,
        };
    }
}

/// The sun and the sky of a level.
pub(super) fn daylight_of(world: &WorldSettings) -> Daylight {
    let usual = Daylight::default();
    let sun = world.sun.as_ref();
    let air = world.sky.air.as_ref();
    Daylight {
        from: sun.map_or(usual.from, |sun| Vec3::from_array(sun.direction) * -1.0),
        color: sun.map_or(usual.color, |sun| Vec3::from_array(sun.color)),
        strength: sun.map_or(0.0, |sun| sun.intensity),
        sky: world.sky.ambient,
        clouds: air.map_or(0.0, |air| air.clouds),
        stars: air.map_or(0.0, |air| air.stars),
        mist: world.mist.as_ref().map_or(0.0, |mist| mist.density),
        moonlight: air.map_or(usual.moonlight, |air| air.moon.light),
        moon: air.map_or(usual.moon, |air| air.moon.day),
        moon_from: air.and_then(|air| air.moon.from.map(Vec3::from_array)),
        ice: air.map_or(0.0, |air| air.ice),
    }
}

/// The finish of the level where `eye` is, from the zones there.
pub fn finish_at<'a>(
    level: Finish,
    zones: impl IntoIterator<Item = (u64, &'a FinishZone, Transform)>,
    eye: Vec3,
) -> Finish {
    let mut near = Vec::new();
    for (id, zone, at) in zones {
        let away = at.rotation.inverse().rotate_vec(eye - at.translation);
        let share = zone.share(away.to_array(), at.scale.to_array());
        if share > 0.0 {
            near.push((zone.priority, id, share, zone.finish));
        }
    }
    near.sort_by_key(|(priority, id, ..)| (*priority, *id));
    near.iter().fold(level, |finish, (.., share, zone)| {
        finish.mixed(*zone, *share)
    })
}

impl World {
    /// How far the picture is that the player sees now, or saw last.
    fn seen(&self) -> f32 {
        match self.moment {
            Moment::Step => 1.0,
            Moment::Frame(part) => part,
        }
    }

    fn aspect(&self) -> f32 {
        let [width, height] = self.screen.size();
        width / height
    }
}

impl SightHost for World {
    fn mouse(&self) -> Option<[f32; 2]> {
        self.screen.pointer()
    }

    fn screen_ray(&self, at: [f32; 2]) -> (Vec3, Vec3) {
        let view = self.view(self.seen());
        (view.eye, view.toward(at, self.aspect()))
    }

    fn on_screen(&self, point: Vec3) -> Option<[f32; 2]> {
        self.view(self.seen()).project(point, self.aspect())
    }

    fn device(&self) -> Device {
        self.input.device()
    }

    fn controls(&self, action: &str, device: Device) -> Result<Vec<ControlName>, String> {
        let controls = self.input.controls(action, device);
        let mut controls = controls.ok_or_else(|| no_action(action))?;
        for control in &mut controls {
            control.label = self.control_word(std::mem::take(&mut control.label), device);
        }
        Ok(controls)
    }

    fn gamepad(&self) -> Option<&'static str> {
        self.input.gamepad().map(|kind| kind.brand().as_str())
    }

    fn usual_finish(&self) -> Finish {
        self.level.document.world.finish
    }

    fn finish(&mut self, finish: Finish, seconds: f32) {
        let usual = self.usual_finish();
        self.sight.finish.turn_to(finish, usual, seconds);
    }

    fn usual_daylight(&self) -> Daylight {
        daylight_of(&self.level.document.world)
    }

    fn daylight(&mut self, light: Daylight, seconds: f32) {
        let usual = self.usual_daylight();
        self.sight.daylight.turn_to(light, usual, seconds);
    }
}
