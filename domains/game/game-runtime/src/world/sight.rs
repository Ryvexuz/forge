//! What the player here has in front of them: the picture, the pointer and the devices.

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{ControlName, Device, SightHost};
use live_link::level_document::{Finish, FinishZone};

use super::state::{Moment, World, no_action};

/// How the picture is finished, on the way from one look to another. `None` is as the level has it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Sight {
    from: Option<Finish>,
    to: Option<Finish>,
    /// Seconds since `from`, and until `to`.
    passed: f32,
    seconds: f32,
}

impl Sight {
    pub fn go_on(&mut self, seconds: f32) {
        self.passed = (self.passed + seconds).min(self.seconds);
    }

    /// `usual` is that of the level where the picture is taken.
    pub fn now(&self, usual: Finish) -> Finish {
        let to = self.to.unwrap_or(usual);
        if self.passed >= self.seconds {
            return to;
        }
        (self.from.unwrap_or(usual)).mixed(to, self.passed / self.seconds)
    }

    /// Where another change starts.
    fn goal(&self, usual: Finish) -> Option<Finish> {
        if self.passed >= self.seconds {
            return self.to;
        }
        Some(self.now(usual))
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
        self.sight = Sight {
            from: self.sight.goal(usual),
            // Then the level has its say again, also where it has something else for a place.
            to: (finish != usual).then_some(finish),
            passed: 0.0,
            seconds,
        };
    }
}
