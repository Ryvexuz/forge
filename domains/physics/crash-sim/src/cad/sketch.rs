//! A 2D sketch solved by [ezpz](https://docs.rs/ezpz) 0.2 (MIT), the constraint solver
//! Zoo Design Studio uses. Points start at a guess. Constraints move them. A distance is
//! a positive length. `horizontal_distance` and `vertical_distance` name which way, and
//! `parallel_distance` puts the second segment to the left of the first.

use ezpz::datatypes::inputs::{DatumCircularArc, DatumLineSegment, DatumPoint};
use ezpz::datatypes::Angle;
use ezpz::{solve, Config, Constraint, ConstraintRequest, IdGenerator};

/// A point in the sketch plane, metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point2 {
    pub x: f64,
    pub y: f64,
}

impl Point2 {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Points and constraints. `solve` returns one point per `point` call, in that order.
pub struct Sketch {
    ids: IdGenerator,
    points: Vec<DatumPoint>,
    guesses: Vec<(ezpz::Id, f64)>,
    requests: Vec<ConstraintRequest>,
}

impl Sketch {
    pub fn new() -> Self {
        Self {
            ids: IdGenerator::default(),
            points: Vec::new(),
            guesses: Vec::new(),
            requests: Vec::new(),
        }
    }

    /// A point at `guess`. The guess is not a constraint.
    pub fn point(&mut self, guess: Point2) -> usize {
        let p = DatumPoint::new(&mut self.ids);
        let i = self.points.len();
        self.guesses.push((p.id_x(), guess.x));
        self.guesses.push((p.id_y(), guess.y));
        self.points.push(p);
        i
    }

    pub fn fix(&mut self, i: usize, p: Point2) -> Result<(), String> {
        let d = self.datum(i)?;
        self.req(Constraint::Fixed(d.id_x(), p.x));
        self.req(Constraint::Fixed(d.id_y(), p.y));
        Ok(())
    }

    pub fn fix_x(&mut self, i: usize, x: f64) -> Result<(), String> {
        self.req(Constraint::Fixed(self.datum(i)?.id_x(), finite_coord(x)?));
        Ok(())
    }

    pub fn fix_y(&mut self, i: usize, y: f64) -> Result<(), String> {
        self.req(Constraint::Fixed(self.datum(i)?.id_y(), finite_coord(y)?));
        Ok(())
    }

    pub fn coincident(&mut self, a: usize, b: usize) -> Result<(), String> {
        self.req(Constraint::PointsCoincident(self.datum(a)?, self.datum(b)?));
        Ok(())
    }

    pub fn horizontal(&mut self, a: usize, b: usize) -> Result<(), String> {
        self.req(Constraint::Horizontal(self.line(a, b)?));
        Ok(())
    }

    pub fn vertical(&mut self, a: usize, b: usize) -> Result<(), String> {
        self.req(Constraint::Vertical(self.line(a, b)?));
        Ok(())
    }

    /// The straight-line distance between two points.
    pub fn distance(&mut self, a: usize, b: usize, distance: f64) -> Result<(), String> {
        self.req(Constraint::Distance(
            self.datum(a)?,
            self.datum(b)?,
            positive_distance(distance)?,
        ));
        Ok(())
    }

    /// `b` is `distance` to the right of `a`.
    pub fn horizontal_distance(&mut self, a: usize, b: usize, distance: f64) -> Result<(), String> {
        // ezpz's residual is (first.x - second.x) - distance.
        self.req(Constraint::HorizontalDistance(
            self.datum(b)?,
            self.datum(a)?,
            positive_distance(distance)?,
        ));
        Ok(())
    }

    /// `b` is `distance` above `a`.
    pub fn vertical_distance(&mut self, a: usize, b: usize, distance: f64) -> Result<(), String> {
        self.req(Constraint::VerticalDistance(
            self.datum(b)?,
            self.datum(a)?,
            positive_distance(distance)?,
        ));
        Ok(())
    }

    /// Segment `b0 -> b1` is parallel to `a0 -> a1` and `distance` to its left.
    pub fn parallel_distance(
        &mut self,
        a0: usize,
        a1: usize,
        b0: usize,
        b1: usize,
        distance: f64,
    ) -> Result<(), String> {
        let gap = positive_distance(distance)?;
        let reference = self.line(a0, a1)?;
        let offset = self.line(b0, b1)?;
        // The measured point is the first segment's start. That is the offset segment,
        // and the reference is the line it is measured against.
        for c in Constraint::parallel_lines_distance([offset, reference], gap) {
            self.req(c);
        }
        Ok(())
    }

    /// `start` and `end` lie on the circle about `center` with this radius.
    /// The arc runs counter-clockwise from `start` to `end`.
    pub fn arc_radius(
        &mut self,
        center: usize,
        start: usize,
        end: usize,
        radius: f64,
    ) -> Result<(), String> {
        let radius = positive_distance(radius)?;
        self.req(Constraint::ArcRadius(
            self.arc_datum(center, start, end)?,
            radius,
        ));
        Ok(())
    }

    /// The radii from `center` to `start` and to `end` meet at this angle, in radians.
    /// Zero, or an angle at or past a half turn, is refused: the fillet solver uses a
    /// quarter turn, and a straight or reflex angle is not that arc.
    pub fn arc_angle(
        &mut self,
        center: usize,
        start: usize,
        end: usize,
        radians: f64,
    ) -> Result<(), String> {
        if !radians.is_finite() || radians == 0.0 || radians.abs() >= std::f64::consts::PI {
            return Err("an arc angle must be finite, not zero, and inside (-pi, pi)".into());
        }
        self.req(Constraint::ArcAngle(
            self.arc_datum(center, start, end)?,
            Angle::from_radians(radians),
        ));
        Ok(())
    }

    pub fn solve(&self) -> Result<Vec<Point2>, String> {
        let cfg = Config::default()
            .with_max_iterations(200)
            .with_convergence_tolerance(1.0e-12);
        let outcome = solve(&self.requests, self.guesses.clone(), cfg)
            .map_err(|e| format!("sketch solver failed: {}", e.error))?;
        if !outcome.is_satisfied() {
            return Err(format!(
                "sketch constraints were not met (constraint indices {:?})",
                outcome.unsatisfied()
            ));
        }
        Ok(self
            .points
            .iter()
            .map(|p| {
                let v = outcome.final_value_point(p);
                Point2 { x: v.x, y: v.y }
            })
            .collect())
    }

    fn datum(&self, i: usize) -> Result<DatumPoint, String> {
        self.points
            .get(i)
            .copied()
            .ok_or_else(|| format!("sketch point {i} is not in this sketch"))
    }

    fn line(&self, a: usize, b: usize) -> Result<DatumLineSegment, String> {
        Ok(DatumLineSegment::new(self.datum(a)?, self.datum(b)?))
    }

    fn arc_datum(
        &self,
        center: usize,
        start: usize,
        end: usize,
    ) -> Result<DatumCircularArc, String> {
        Ok(DatumCircularArc {
            center: self.datum(center)?,
            start: self.datum(start)?,
            end: self.datum(end)?,
        })
    }

    fn req(&mut self, c: Constraint) {
        self.requests.push(ConstraintRequest::highest_priority(c));
    }
}

impl Default for Sketch {
    fn default() -> Self {
        Self::new()
    }
}

fn finite_coord(v: f64) -> Result<f64, String> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("coordinate {v} is not finite"))
    }
}

fn positive_distance(d: f64) -> Result<f64, String> {
    if d.is_finite() && d > 0.0 {
        Ok(d)
    } else {
        Err(format!("distance {d} must be finite and > 0"))
    }
}
