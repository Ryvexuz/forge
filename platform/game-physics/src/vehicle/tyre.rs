//! What a tyre does where it touches the ground.
//!
//! A tyre holds because it slips a little: the force grows with the slip, is greatest at a tenth or so,
//! and is less once it slides. Along and across share what the load allows. A tyre that stands or
//! crawls holds like one that is glued on, or a parked car would creep down every slope.

use bodies::math::exp;

/// Slip along at which it holds best, as part of the speed.
const BEST_ALONG: f32 = 0.1;
/// The same across: the tangent of eight degrees.
const BEST_ACROSS: f32 = 0.14;
/// What is left of its grip while it slides.
const SLIDES: f32 = 0.75;
/// How much more slip that takes, in parts of the best.
const FADES: f32 = 3.0;
/// Metres per second below which it is glued on, and above which it is not at all.
const GLUED: f32 = 0.5;
const FREE: f32 = 2.5;
/// Halvings until slip and force fit.
const SEARCHES: usize = 10;

/// Velocities and impulses along where the wheel points and across it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Ways {
    pub along: f32,
    pub across: f32,
}

impl Ways {
    fn length(self) -> f32 {
        (self.along * self.along + self.across * self.across).sqrt()
    }

    fn within(self, most: f32) -> Self {
        let length = self.length();
        if length <= most {
            return self;
        }
        let part = most / length;
        Self {
            along: self.along * part,
            across: self.across * part,
        }
    }
}

/// Part of the greatest grip at a slip in parts of the best one.
fn grips(slip: f32) -> f32 {
    if slip < 1.0 {
        slip * (2.0 - slip)
    } else {
        SLIDES + (1.0 - SLIDES) * exp((1.0 - slip) / FADES)
    }
}

/// How a tyre meets the ground.
#[derive(Clone, Copy, Debug)]
pub(super) struct Touch {
    /// How the tyre moves over the ground where they touch.
    pub slides: Ways,
    /// How fast the wheel goes along, and how fast its rim does.
    pub runs: f32,
    pub rolls: f32,
    /// The impulses that would end all of the slip.
    pub stops: Ways,
    /// The greatest that grip and load allow.
    pub most: f32,
}

impl Touch {
    /// Its slip in parts of the best.
    fn slip(&self) -> Ways {
        let fastest = self.runs.abs().max(self.rolls.abs()).max(FREE);
        Ways {
            along: self.slides.along / (fastest * BEST_ALONG),
            across: self.slides.across / (self.runs.abs().max(FREE) * BEST_ACROSS),
        }
    }

    /// What rubber does when the impulse along has taken `part` of that slip away. A wheel is so
    /// light that this happens within the smallest of steps.
    fn rubber(&self, slip: Ways, part: f32) -> Ways {
        let along = slip.along * (1.0 - part);
        let across = slip.across;
        let slip = Ways { along, across }.length();
        if slip <= 0.0 {
            return Ways::default();
        }
        let force = self.most * grips(slip) / slip;
        // Never more than what ends the slip, or it would swing to and fro.
        let stops = self.stops;
        Ways {
            along: -(along * force).clamp(-stops.along.abs(), stops.along.abs()),
            across: -(across * force).clamp(-stops.across.abs(), stops.across.abs()),
        }
    }

    /// The impulse of the ground on the tyre.
    pub fn holds(&self) -> Ways {
        let glued = self.stops.within(self.most);
        let speed = self.runs.abs().max(self.rolls.abs());
        let speed = speed.max(self.slides.across.abs());
        let free = ((speed - GLUED) / (FREE - GLUED)).clamp(0.0, 1.0);
        if free == 0.0 {
            return glued;
        }
        // The slip that is left has to fit the force that left it.
        let slip = self.slip();
        let (mut less, mut more) = (0.0, 1.0);
        for _ in 0..SEARCHES {
            let part = 0.5 * (less + more);
            if self.rubber(slip, part).along.abs() > part * self.stops.along.abs() {
                less = part;
            } else {
                more = part;
            }
        }
        let rubber = self.rubber(slip, 0.5 * (less + more));
        Ways {
            along: glued.along + (rubber.along - glued.along) * free,
            across: glued.across + (rubber.across - glued.across) * free,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_holds_best_at_a_little_slip() {
        let best = grips(1.0);
        assert!((best - 1.0).abs() < 1e-6 && grips(0.0) == 0.0);
        assert!(grips(0.5) < best && grips(2.0) < best);
        assert!((grips(100.0) - SLIDES).abs() < 1e-3);
    }

    #[test]
    fn along_and_across_share_the_grip() {
        // Enough of an impulse to end any slip, at 20 m/s.
        let force = |along: f32, across: f32| {
            let slides = Ways { along, across };
            let stops = Ways {
                along: -along * 1e3,
                across: -across * 1e3,
            };
            let touch = Touch {
                slides,
                runs: 20.0,
                rolls: 20.0 - along,
                stops,
                most: 100.0,
            };
            touch.holds()
        };
        let straight = force(0.0, 2.8);
        assert!((straight.across + 100.0).abs() < 0.5, "{straight:?}");
        // Whoever brakes in a bend has less left for the bend.
        let both = force(-2.0, 2.8);
        assert!(both.along > 50.0 && both.across > -80.0, "{both:?}");
        assert!(both.length() <= 100.01);
        // With wheels that do not turn there is nearly nothing left of it.
        let slides = Ways {
            along: -20.0,
            across: 1.0,
        };
        let stops = Ways {
            along: 2e4,
            across: -1e3,
        };
        let touch = Touch {
            slides,
            runs: -20.0,
            rolls: 0.0,
            stops,
            most: 100.0,
        };
        let locked = touch.holds();
        assert!(
            locked.along > 70.0 && locked.across.abs() < 5.0,
            "{locked:?}"
        );
    }

    #[test]
    fn what_stands_is_glued_on() {
        let slides = Ways {
            along: 0.01,
            across: 0.02,
        };
        let stops = Ways {
            along: -1.0,
            across: -2.0,
        };
        let touch = |most: f32| Touch {
            slides,
            runs: 0.01,
            rolls: 0.0,
            stops,
            most,
        };
        assert_eq!(touch(100.0).holds(), stops);
        assert!((touch(1.0).holds().length() - 1.0).abs() < 1e-5);
    }
}
