//! A front crash rail: a rectangular tube extruded from a constrained sketch.
//!
//! The section is the 60 mm × 50 mm × 1.8 mm rectangle, 300 mm long, used as the front-rail
//! column in IRJET V5I6 (June 2018, `IRJET-V5I6561`) and IRJET V9I8 (August 2022,
//! `IRJET-V9I872`), "rectangular front load beam". Those models put a 5 mm fillet on the
//! corners. [`CrashRail::front_rail`] uses that fillet. A zero fillet is the sharp rectangle.
//!
//! The steel is ArcelorMittal DP590/600, galvanized or galvanneal, ASTM longitudinal typical
//! properties from the September 2016 datasheet: yield 365 MPa, tensile 620 MPa. 1.8 mm is in
//! that product's thickness range. The datasheet does not list a modulus. Young's modulus is
//! 210 GPa, the value EN 1993-1-1 gives for steel. Density is [`super::STEEL_DENSITY`].
//!
//! The crash body is four axial longerons, one on each outer corner of the metal, splitting
//! the section area equally. Each has stiffness `E A / (4 L)`. `crash_bsn` yields at
//! `sigma_y / E`, so after yield the four springs sum to the squash load `sigma_y A`. The
//! fold module's plateau is the lower folding load. The 60 mm side is across the car (z)
//! and the 50 mm side is up (y). The paper writes `60*50*1.8` without saying which side is up.

use super::sketch::{Point2, Sketch};
use super::STEEL_DENSITY;
use truck_modeling::builder;
use truck_modeling::{Point3, Solid, Vector3, Wire};

/// DP590/600 typical yield, galvanized/galvanneal, ASTM longitudinal, Pa.
/// This is the flow stress of the folding load. The tensile strength is not averaged in.
pub const DP590_YIELD_PA: f64 = 365.0e6;

/// DP590/600 typical tensile strength, ASTM longitudinal, Pa. Not the default flow stress.
pub const DP590_TENSILE_PA: f64 = 620.0e6;

/// Young's modulus of the rail steel, Pa.
pub const STEEL_YOUNG_PA: f64 = 210.0e9;

/// Damping ratio of the rail's axial mode. A few percent of critical, so the step limit
/// stays the stiffness limit.
pub const AXIAL_DAMPING_RATIO: f64 = 0.02;

/// Outer corner radius of the IRJET front-rail section, metres.
pub const FRONT_RAIL_FILLET_M: f64 = 0.005;

const LONGERONS: f64 = 4.0;

/// One corner of a solved loop. `start` to `end` is counter-clockwise. A sharp corner has
/// radius 0 and `start == end`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SectionArc {
    pub center: Point2,
    pub start: Point2,
    pub end: Point2,
    pub radius: f64,
}

/// Solved outer and inner loops. Corners run counter-clockwise from the bottom-left.
/// `outer` and `inner` are the metal corners: the sharp corner, or the midpoint of the fillet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TubeProfile {
    pub outer: [Point2; 4],
    pub inner: [Point2; 4],
    pub outer_arcs: [SectionArc; 4],
    pub inner_arcs: [SectionArc; 4],
}

/// Rectangular-tube rail. `outer_width` is z, `outer_height` is y, `length` is x.
/// `fillet` is the outer corner radius. Zero is sharp. The inner radius is `fillet - wall`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CrashRail {
    pub outer_width: f64,
    pub outer_height: f64,
    pub wall: f64,
    pub length: f64,
    /// Metres between the ground and the bottom of the section.
    pub ground_clearance: f64,
    /// Outer corner radius, metres. Zero keeps the sharp rectangle.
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

    /// Second moment about the centroidal axis parallel to the width, m⁴.
    /// Bending about that axis brings the height's extreme fibres to yield.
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

    /// Second moment about the centroidal axis parallel to the height, m⁴.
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

    /// `E A / L`, the elastic axial stiffness of the whole section, N/m.
    pub fn axial_stiffness(&self) -> f64 {
        STEEL_YOUNG_PA * self.area() / self.length
    }

    /// `sigma_y / E`. Axial stress is `E` times strain, so the strain at yield does not
    /// depend on the area. The area enters [`Self::squash_force`].
    pub fn yield_strain(&self) -> f64 {
        DP590_YIELD_PA / STEEL_YOUNG_PA
    }

    /// `sigma_y A`, the axial force at which the whole section reaches yield, N.
    pub fn squash_force(&self) -> f64 {
        DP590_YIELD_PA * self.area()
    }

    /// Moment at first yield for bending about the width axis, N·m: `sigma_y I / (H/2)`.
    pub fn yield_moment_about_width(&self) -> f64 {
        DP590_YIELD_PA * self.second_moment_about_width() / (self.outer_height / 2.0)
    }

    /// Moment at first yield for bending about the height axis, N·m.
    pub fn yield_moment_about_height(&self) -> f64 {
        DP590_YIELD_PA * self.second_moment_about_height() / (self.outer_width / 2.0)
    }

    pub fn mass_kg(&self) -> f64 {
        self.area() * self.length * STEEL_DENSITY
    }

    /// Stiffness of one corner longeron, N/m. Four of them sum to [`Self::axial_stiffness`].
    pub fn longeron_stiffness(&self) -> f64 {
        self.axial_stiffness() / LONGERONS
    }

    /// Damping of one longeron, N·s/m. Four of them are `AXIAL_DAMPING_RATIO` of critical
    /// for the axial mode of the whole rail (reduced mass `M/4`, so `c_crit = sqrt(K M)`).
    pub fn longeron_damping(&self) -> f64 {
        let k = self.axial_stiffness();
        let m = self.mass_kg();
        AXIAL_DAMPING_RATIO * (k * m).sqrt() / LONGERONS
    }

    /// The section, solved from fix, horizontal, vertical, distance, wall-offset and,
    /// when `fillet` is not zero, arc-radius constraints. The guesses are off the dimensions.
    pub fn profile(&self) -> Result<TubeProfile, String> {
        self.check()?;
        if self.fillet == 0.0 {
            self.sharp_profile()
        } else {
            self.filleted_profile()
        }
    }

    /// The tube, extruded along +x by `length`. The section's origin corner is at
    /// `(0, ground_clearance, 0)`.
    pub fn solid(&self) -> Result<Solid, String> {
        let profile = self.profile()?;
        let to3 = |p: Point2| Point3::new(0.0, p.y + self.ground_clearance, p.x);
        let mut face = builder::try_attach_plane(&[loop_wire(&profile.outer_arcs, &to3)?])
            .map_err(|e| format!("the rail's outer loop did not make a face: {e}"))?;
        let mut hole = loop_wire(&profile.inner_arcs, &to3)?;
        hole.invert();
        face.add_boundary(hole);
        // The sketch loop's plane normal points along -x. Turn the face over so the
        // sweep along +x encloses a positive volume.
        face.invert();
        Ok(builder::tsweep(&face, Vector3::new(self.length, 0.0, 0.0)))
    }

    /// A `.bsn` of the four longerons, moving at `speed` m/s toward a wall `gap` metres
    /// ahead of the front face. Node mass is the steel mass of the tube, split over the
    /// 8 corners. The plateau is the squash load. The folding load is [`super::fold::FoldedRail`].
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

    fn sharp_profile(&self) -> Result<TubeProfile, String> {
        let w = self.outer_width;
        let h = self.outer_height;
        let t = self.wall;
        let mut s = Sketch::new();
        let o0 = s.point(Point2::new(0.001, -0.001));
        let o1 = s.point(Point2::new(w - 0.002, 0.001));
        let o2 = s.point(Point2::new(w + 0.001, h - 0.002));
        let o3 = s.point(Point2::new(-0.001, h + 0.001));
        s.fix(o0, Point2::new(0.0, 0.0))?;
        s.horizontal(o0, o1)?;
        s.vertical(o1, o2)?;
        s.horizontal(o2, o3)?;
        s.vertical(o3, o0)?;
        s.horizontal_distance(o0, o1, w)?;
        s.vertical_distance(o0, o3, h)?;

        let i0 = s.point(Point2::new(t + 0.001, t - 0.0005));
        let i1 = s.point(Point2::new(w - t - 0.001, t + 0.0005));
        let i2 = s.point(Point2::new(w - t + 0.0005, h - t - 0.001));
        let i3 = s.point(Point2::new(t - 0.0005, h - t + 0.001));
        s.horizontal(i0, i1)?;
        s.vertical(i1, i2)?;
        s.horizontal(i2, i3)?;
        s.vertical(i3, i0)?;
        s.parallel_distance(o0, o1, i0, i1, t)?;
        s.parallel_distance(o1, o2, i1, i2, t)?;
        s.parallel_distance(o2, o3, i2, i3, t)?;
        s.parallel_distance(o3, o0, i3, i0, t)?;

        let pts = s.solve()?;
        let outer = [pts[o0], pts[o1], pts[o2], pts[o3]];
        let inner = [pts[i0], pts[i1], pts[i2], pts[i3]];
        Ok(TubeProfile {
            outer,
            inner,
            outer_arcs: sharp_arcs(&outer),
            inner_arcs: sharp_arcs(&inner),
        })
    }

    fn filleted_profile(&self) -> Result<TubeProfile, String> {
        let w = self.outer_width;
        let h = self.outer_height;
        let t = self.wall;
        let r = self.fillet;
        let ri = r - t;
        // Guesses sit 0.4 mm off the fillet so a point cannot cross its centre.
        let g = 0.0004;
        let mut s = Sketch::new();
        // Outer tangents, counter-clockwise from the left end of the bottom edge.
        // T0 bottom-left of the bottom, T1 bottom-right of the bottom,
        // T2 bottom of the right, T3 top of the right, T4 right of the top,
        // T5 left of the top, T6 top of the left, T7 bottom of the left.
        let t0 = s.point(Point2::new(r + g, -g));
        let t1 = s.point(Point2::new(w - r - g, g));
        let t2 = s.point(Point2::new(w + g, r - g));
        let t3 = s.point(Point2::new(w - g, h - r + g));
        let t4 = s.point(Point2::new(w - r + g, h + g));
        let t5 = s.point(Point2::new(r - g, h - g));
        let t6 = s.point(Point2::new(-g, h - r - g));
        let t7 = s.point(Point2::new(g, r + g));
        let c0 = s.point(Point2::new(r - g, r + g));
        let c1 = s.point(Point2::new(w - r + g, r - g));
        let c2 = s.point(Point2::new(w - r - g, h - r + g));
        let c3 = s.point(Point2::new(r + g, h - r - g));

        s.fix_x(t7, 0.0)?;
        s.fix_y(t0, 0.0)?;
        s.horizontal(t0, t1)?;
        s.horizontal_distance(t0, t1, w - 2.0 * r)?;
        s.vertical(t2, t3)?;
        s.vertical_distance(t2, t3, h - 2.0 * r)?;
        s.horizontal(t5, t4)?;
        s.horizontal_distance(t5, t4, w - 2.0 * r)?;
        s.vertical(t6, t7)?;
        s.vertical_distance(t7, t6, h - 2.0 * r)?;

        // The radius meets each wall at a right angle, which is the tangent condition
        // for a horizontal or vertical wall.
        s.vertical(c0, t0)?;
        s.horizontal(c0, t7)?;
        s.arc_radius(c0, t7, t0, r)?;
        s.vertical(c1, t1)?;
        s.horizontal(c1, t2)?;
        s.arc_radius(c1, t1, t2, r)?;
        s.horizontal(c2, t3)?;
        s.vertical(c2, t4)?;
        s.arc_radius(c2, t3, t4, r)?;
        s.vertical(c3, t5)?;
        s.horizontal(c3, t6)?;
        s.arc_radius(c3, t5, t6, r)?;

        let i0 = s.point(Point2::new(r + g, t - g));
        let i1 = s.point(Point2::new(w - r - g, t + g));
        let i2 = s.point(Point2::new(w - t + g, r - g));
        let i3 = s.point(Point2::new(w - t - g, h - r + g));
        let i4 = s.point(Point2::new(w - r + g, h - t + g));
        let i5 = s.point(Point2::new(r - g, h - t - g));
        let i6 = s.point(Point2::new(t - g, h - r - g));
        let i7 = s.point(Point2::new(t + g, r + g));
        s.horizontal(i0, i1)?;
        s.vertical(i2, i3)?;
        s.horizontal(i5, i4)?;
        s.vertical(i6, i7)?;
        s.parallel_distance(t0, t1, i0, i1, t)?;
        s.parallel_distance(t2, t3, i2, i3, t)?;
        // The top edge runs right to left, so its left side is downward, into the wall.
        s.parallel_distance(t4, t5, i4, i5, t)?;
        // The left edge runs top to bottom, so its left side is to the right.
        s.parallel_distance(t6, t7, i6, i7, t)?;
        s.vertical(c0, i0)?;
        s.horizontal(c0, i7)?;
        s.arc_radius(c0, i7, i0, ri)?;
        s.vertical(c1, i1)?;
        s.horizontal(c1, i2)?;
        s.arc_radius(c1, i1, i2, ri)?;
        s.horizontal(c2, i3)?;
        s.vertical(c2, i4)?;
        s.arc_radius(c2, i3, i4, ri)?;
        s.vertical(c3, i5)?;
        s.horizontal(c3, i6)?;
        s.arc_radius(c3, i5, i6, ri)?;

        let p = s.solve()?;
        let outer_arcs = [
            arc_of(&p, c0, t7, t0, r),
            arc_of(&p, c1, t1, t2, r),
            arc_of(&p, c2, t3, t4, r),
            arc_of(&p, c3, t5, t6, r),
        ];
        let inner_arcs = [
            arc_of(&p, c0, i7, i0, ri),
            arc_of(&p, c1, i1, i2, ri),
            arc_of(&p, c2, i3, i4, ri),
            arc_of(&p, c3, i5, i6, ri),
        ];
        Ok(TubeProfile {
            outer: std::array::from_fn(|i| arc_midpoint(&outer_arcs[i])),
            inner: std::array::from_fn(|i| arc_midpoint(&inner_arcs[i])),
            outer_arcs,
            inner_arcs,
        })
    }
}

fn arc_of(pts: &[Point2], center: usize, start: usize, end: usize, radius: f64) -> SectionArc {
    SectionArc {
        center: pts[center],
        start: pts[start],
        end: pts[end],
        radius,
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

/// Area of a rounded rectangle, m². The corner radius replaces each square corner
/// with a quarter disk.
fn rounded_rect_area(w: f64, h: f64, r: f64) -> f64 {
    w * h - (4.0 - std::f64::consts::PI) * r * r
}

/// Second moment of a rounded rectangle about the centroidal axis parallel to the width.
/// A corner square is removed and the quarter disk that stays is put back.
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
    let len = sx.hypot(sy);
    Point2::new(
        a.center.x + sx / len * a.radius,
        a.center.y + sy / len * a.radius,
    )
}

fn arc_transit(a: &SectionArc) -> Point2 {
    arc_midpoint(a)
}

fn loop_wire(arcs: &[SectionArc; 4], to3: &impl Fn(Point2) -> Point3) -> Result<Wire, String> {
    if arcs.iter().all(|a| a.radius == 0.0) {
        let pts: Vec<Point3> = arcs.iter().map(|a| to3(a.start)).collect();
        return polygon_wire(&pts);
    }
    let mut starts = Vec::with_capacity(4);
    let mut ends = Vec::with_capacity(4);
    for a in arcs {
        starts.push(builder::vertex(to3(a.start)));
        ends.push(builder::vertex(to3(a.end)));
    }
    let mut wire = Wire::new();
    for i in 0..4 {
        let transit = to3(arc_transit(&arcs[i]));
        wire.push_back(builder::circle_arc(&starts[i], &ends[i], transit));
        wire.push_back(builder::line(&ends[i], &starts[(i + 1) % 4]));
    }
    Ok(wire)
}

fn polygon_wire(pts: &[Point3]) -> Result<Wire, String> {
    if pts.len() < 3 {
        return Err("a profile loop needs at least 3 points".into());
    }
    let verts: Vec<_> = pts.iter().copied().map(builder::vertex).collect();
    let n = verts.len();
    let edges: Vec<_> = (0..n)
        .map(|i| builder::line(&verts[i], &verts[(i + 1) % n]))
        .collect();
    Ok(edges.into())
}
