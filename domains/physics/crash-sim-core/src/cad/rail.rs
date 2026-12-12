//! Analytical rectangular-tube front crash rail section (`60 x 50 x 1.8 mm`, DP590/600).
//!
//! Computes exact section properties, solved/analytical corner profiles, longeron spring
//! parameters, and `.bsn` input decks without external CAD dependencies.

use super::{Point2, STEEL_DENSITY};

/// DP590/600 typical yield, galvanized/galvanneal, ASTM longitudinal, Pa.
pub const DP590_YIELD_PA: f64 = 365.0e6;

/// DP590/600 typical tensile strength, ASTM longitudinal, Pa.
pub const DP590_TENSILE_PA: f64 = 620.0e6;

/// Young's modulus of the rail steel, Pa.
pub const STEEL_YOUNG_PA: f64 = 210.0e9;

/// Damping ratio of the rail's axial mode.
pub const AXIAL_DAMPING_RATIO: f64 = 0.02;

/// Outer corner radius of the IRJET front-rail section, metres.
pub const FRONT_RAIL_FILLET_M: f64 = 0.005;

const LONGERONS: f64 = 4.0;

/// One corner of a solved loop. `start` to `end` is counter-clockwise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SectionArc {
    pub center: Point2,
    pub start: Point2,
    pub end: Point2,
    pub radius: f64,
}

/// Solved outer and inner loops. Corners run counter-clockwise from the bottom-left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TubeProfile {
    pub outer: [Point2; 4],
    pub inner: [Point2; 4],
    pub outer_arcs: [SectionArc; 4],
    pub inner_arcs: [SectionArc; 4],
}

/// Rectangular-tube rail. `outer_width` is z, `outer_height` is y, `length` is x.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CrashRail {
    pub outer_width: f64,
    pub outer_height: f64,
    pub wall: f64,
    pub length: f64,
    pub ground_clearance: f64,
    pub fillet: f64,
}

impl CrashRail {
    /// The published 60 × 50 × 1.8 mm section, 300 mm long, 5 mm fillets, held 50 mm off the ground.
    pub fn front_rail() -> Self {
        Self {
            outer_width: 0.060,
            outer_height: 0.050,
            wall: 0.0018,
            length: 0.300,
            ground_clearance: 0.050,
            fillet: FRONT_RAIL_FILLET_M,
        }
    }

    pub fn area(&self) -> f64 {
        let (bi, hi) = self.inner_size();
        if self.fillet == 0.0 {
            self.outer_width * self.outer_height - bi * hi
        } else {
            let ri = self.fillet - self.wall;
            rounded_rect_area(self.outer_width, self.outer_height, self.fillet)
                - rounded_rect_area(bi, hi, ri)
        }
    }

    pub fn second_moment_about_width(&self) -> f64 {
        let (bi, hi) = self.inner_size();
        if self.fillet == 0.0 {
            (self.outer_width * self.outer_height.powi(3) - bi * hi.powi(3)) / 12.0
        } else {
            let ri = self.fillet - self.wall;
            rounded_rect_ixx(self.outer_width, self.outer_height, self.fillet)
                - rounded_rect_ixx(bi, hi, ri)
        }
    }

    pub fn second_moment_about_height(&self) -> f64 {
        let (bi, hi) = self.inner_size();
        if self.fillet == 0.0 {
            (self.outer_height * self.outer_width.powi(3) - hi * bi.powi(3)) / 12.0
        } else {
            let ri = self.fillet - self.wall;
            rounded_rect_ixx(self.outer_height, self.outer_width, self.fillet)
                - rounded_rect_ixx(hi, bi, ri)
        }
    }

    pub fn axial_stiffness(&self) -> f64 {
        STEEL_YOUNG_PA * self.area() / self.length
    }

    pub fn yield_strain(&self) -> f64 {
        DP590_YIELD_PA / STEEL_YOUNG_PA
    }

    pub fn squash_force(&self) -> f64 {
        DP590_YIELD_PA * self.area()
    }

    pub fn yield_moment_about_width(&self) -> f64 {
        DP590_YIELD_PA * self.second_moment_about_width() / (self.outer_height / 2.0)
    }

    pub fn yield_moment_about_height(&self) -> f64 {
        DP590_YIELD_PA * self.second_moment_about_height() / (self.outer_width / 2.0)
    }

    pub fn mass_kg(&self) -> f64 {
        self.area() * self.length * STEEL_DENSITY
    }

    pub fn longeron_stiffness(&self) -> f64 {
        self.axial_stiffness() / LONGERONS
    }

    pub fn longeron_damping(&self) -> f64 {
        let k = self.axial_stiffness();
        let m = self.mass_kg();
        AXIAL_DAMPING_RATIO * (k * m).sqrt() / LONGERONS
    }

    /// Exact analytical corner and fillet tangency profile.
    pub fn profile(&self) -> Result<TubeProfile, String> {
        self.check()?;
        if self.fillet == 0.0 {
            Ok(self.sharp_profile())
        } else {
            Ok(self.filleted_profile())
        }
    }

    pub fn crash_bsn(&self, speed: f64, gap: f64) -> Result<String, String> {
        self.check()?;
        if !speed.is_finite() || !gap.is_finite() || gap <= 0.0 {
            return Err("speed must be finite and the wall gap must be finite and > 0".into());
        }
        let profile = self.profile()?;
        let m = self.mass_kg() / 8.0;
        let k = self.longeron_stiffness();
        let c = self.longeron_damping();
        let yield_strain = self.yield_strain();
        let mut s =
            format!("bsn 1\nmaterial rail stiffness {k} damping {c} yield_strain {yield_strain}\n");
        let mut id = 0u32;
        for end in 0..2 {
            let x = end as f64 * self.length;
            for p in profile.outer {
                let y = p.y + self.ground_clearance;
                let z = p.x;
                s.push_str(&format!("node {id} {x} {y} {z} mass {m}\n"));
                id += 1;
            }
        }
        for i in 0..4 {
            s.push_str(&format!("beam {i} {} rail\n", i + 4));
        }
        s.push_str("group body 0 1 2 3 4 5 6 7\n");
        s.push_str(&format!("velocity body {speed} 0 0\n"));
        let wall = self.length + gap;
        s.push_str(&format!("plane {wall} 0 0 -1 0 0\n"));
        Ok(s)
    }

    fn inner_size(&self) -> (f64, f64) {
        (
            self.outer_width - 2.0 * self.wall,
            self.outer_height - 2.0 * self.wall,
        )
    }

    fn check(&self) -> Result<(), String> {
        let dims = [
            self.outer_width,
            self.outer_height,
            self.wall,
            self.length,
            self.ground_clearance,
            self.fillet,
        ];
        if dims.iter().any(|v| !v.is_finite()) || self.ground_clearance < 0.0 || self.fillet < 0.0 {
            return Err(
                "rail dimensions must be finite, ground clearance >= 0, and the fillet >= 0".into(),
            );
        }
        if self.outer_width <= 0.0
            || self.outer_height <= 0.0
            || self.wall <= 0.0
            || self.length <= 0.0
        {
            return Err("rail width, height, wall and length must be > 0".into());
        }
        if self.wall * 2.0 >= self.outer_width || self.wall * 2.0 >= self.outer_height {
            return Err("the wall is too thick for this section: the hole would close".into());
        }
        if self.fillet > 0.0 {
            if self.fillet <= self.wall {
                return Err(
                    "the fillet radius must be greater than the wall, or the inner corner crosses"
                        .into(),
                );
            }
            if self.fillet * 2.0 >= self.outer_width || self.fillet * 2.0 >= self.outer_height {
                return Err("the fillet closes a side of the section".into());
            }
        }
        Ok(())
    }

    fn sharp_profile(&self) -> TubeProfile {
        let w = self.outer_width;
        let h = self.outer_height;
        let t = self.wall;
        let outer = [
            Point2::new(0.0, 0.0),
            Point2::new(w, 0.0),
            Point2::new(w, h),
            Point2::new(0.0, h),
        ];
        let inner = [
            Point2::new(t, t),
            Point2::new(w - t, t),
            Point2::new(w - t, h - t),
            Point2::new(t, h - t),
        ];
        TubeProfile {
            outer,
            inner,
            outer_arcs: sharp_arcs(&outer),
            inner_arcs: sharp_arcs(&inner),
        }
    }

    fn filleted_profile(&self) -> TubeProfile {
        let w = self.outer_width;
        let h = self.outer_height;
        let t = self.wall;
        let r = self.fillet;
        let ri = r - t;
        let c = [
            Point2::new(r, r),
            Point2::new(w - r, r),
            Point2::new(w - r, h - r),
            Point2::new(r, h - r),
        ];
        let outer_arcs = [
            SectionArc {
                center: c[0],
                start: Point2::new(0.0, r),
                end: Point2::new(r, 0.0),
                radius: r,
            },
            SectionArc {
                center: c[1],
                start: Point2::new(w - r, 0.0),
                end: Point2::new(w, r),
                radius: r,
            },
            SectionArc {
                center: c[2],
                start: Point2::new(w, h - r),
                end: Point2::new(w - r, h),
                radius: r,
            },
            SectionArc {
                center: c[3],
                start: Point2::new(r, h),
                end: Point2::new(0.0, h - r),
                radius: r,
            },
        ];
        let inner_arcs = [
            SectionArc {
                center: c[0],
                start: Point2::new(t, r),
                end: Point2::new(r, t),
                radius: ri,
            },
            SectionArc {
                center: c[1],
                start: Point2::new(w - r, t),
                end: Point2::new(w - t, r),
                radius: ri,
            },
            SectionArc {
                center: c[2],
                start: Point2::new(w - t, h - r),
                end: Point2::new(w - r, h - t),
                radius: ri,
            },
            SectionArc {
                center: c[3],
                start: Point2::new(r, h - t),
                end: Point2::new(t, h - r),
                radius: ri,
            },
        ];
        TubeProfile {
            outer: std::array::from_fn(|i| arc_midpoint(&outer_arcs[i])),
            inner: std::array::from_fn(|i| arc_midpoint(&inner_arcs[i])),
            outer_arcs,
            inner_arcs,
        }
    }
}

fn sharp_arcs(corners: &[Point2; 4]) -> [SectionArc; 4] {
    std::array::from_fn(|i| SectionArc {
        center: corners[i],
        start: corners[i],
        end: corners[i],
        radius: 0.0,
    })
}

fn rounded_rect_area(w: f64, h: f64, r: f64) -> f64 {
    w * h - (4.0 - std::f64::consts::PI) * r * r
}

fn rounded_rect_ixx(w: f64, h: f64, r: f64) -> f64 {
    let i_rect = w * h.powi(3) / 12.0;
    if r == 0.0 {
        return i_rect;
    }
    let y_s = h / 2.0 - r / 2.0;
    let i_square = r.powi(4) / 12.0 + r * r * y_s * y_s;
    let a_quarter = std::f64::consts::PI * r * r / 4.0;
    let i_about_center = std::f64::consts::PI * r.powi(4) / 16.0;
    let along = 4.0 * r / (3.0 * std::f64::consts::PI);
    let y_q = h / 2.0 - r + along;
    let i_quarter = i_about_center - a_quarter * along * along + a_quarter * y_q * y_q;
    i_rect - 4.0 * i_square + 4.0 * i_quarter
}

pub(crate) fn arc_midpoint(a: &SectionArc) -> Point2 {
    let ux = a.start.x - a.center.x;
    let uy = a.start.y - a.center.y;
    let vx = a.end.x - a.center.x;
    let vy = a.end.y - a.center.y;
    let sx = ux + vx;
    let sy = uy + vy;
    let len = libm::hypot(sx, sy);
    Point2::new(
        a.center.x + sx / len * a.radius,
        a.center.y + sy / len * a.radius,
    )
}
