//! What the player here has in front of them: the picture, the pointer and the devices.

use foundation::vec::Vec3;
use game_script::{ControlName, Device, Finish, SightHost};

use super::picture::Finishing;
use super::state::{Moment, World, no_action};

/// How the picture is finished, on the way from one look to another.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Sight {
    from: Finishing,
    to: Finishing,
    /// Seconds since `from`, and until `to`.
    passed: f32,
    seconds: f32,
}

impl Sight {
    pub fn go_on(&mut self, seconds: f32) {
        self.passed = (self.passed + seconds).min(self.seconds);
    }

    pub fn now(&self) -> Finishing {
        if self.passed >= self.seconds {
            return self.to;
        }
        let part = self.passed / self.seconds;
        let mix =
            |of: fn(&Finishing) -> f32| of(&self.from) + (of(&self.to) - of(&self.from)) * part;
        Finishing {
            exposure: mix(|f| f.exposure),
            saturation: mix(|f| f.saturation),
            contrast: mix(|f| f.contrast),
            bloom: mix(|f| f.bloom),
            vignette: mix(|f| f.vignette),
        }
    }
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

    fn finish(&mut self, finish: Option<Finish>, seconds: f32) {
        let usual = Finishing::default();
        let finish = finish.unwrap_or_default();
        self.sight = Sight {
            from: self.sight.now(),
            to: Finishing {
                exposure: finish.exposure.unwrap_or(usual.exposure),
                saturation: finish.saturation.unwrap_or(usual.saturation),
                contrast: finish.contrast.unwrap_or(usual.contrast),
                bloom: finish.bloom.unwrap_or(usual.bloom),
                vignette: finish.vignette.unwrap_or(usual.vignette),
            },
            passed: 0.0,
            seconds,
        };
    }
}
