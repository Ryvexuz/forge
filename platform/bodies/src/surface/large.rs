//! One triangle against a large hull, in the space of the latter: what `triangle.rs` does for small ones,
//! with the same rules but without trying all faces and edges. See `collide/large.rs`.

use super::collide::OnTriangle;
use super::triangle::{NOTHING, Part, Spot, Touch, Triangle, Work, level, name, own_corner};
use crate::collide::BESIDE;
use crate::collide::large::{self, Last, OF_SECOND, parts};
use crate::distance::{Cloud, Ends, Place};
use crate::hull::Large;
use crate::manifold::{AxisKind, Cache};
use crate::math::{Pose, Vec3};
use crate::simd::Wide;
use crate::tuning::{SLOP, SPECULATIVE};

/// The part of the hull above the triangle, with the triangle's normal. `corner` is the one that is lowest,
/// `gap` how high.
fn on_front(
    t: &Triangle,
    hull: &Large,
    (corner, gap): (usize, f32),
    work: &mut Work,
    out: &mut Vec<Spot>,
) -> Option<(f32, Touch)> {
    let normal = t.plane.normal;
    let face = hull.opposite_face(normal, corner);
    let polygon = &mut work.large;
    polygon.begin(
        |each| hull.outline(face).iter().for_each(|&i| each(i.into())),
        OF_SECOND,
        |i| (hull.corners[i], t.plane.distance(hull.corners[i])),
    );
    polygon.cut_to(|each| (0..3).for_each(each), |i| t.corners[i], normal, 0);
    let least = points(t, None, work, out)?;
    let touch = Touch {
        flat: level(-hull.planes[face].normal, normal) && is_side(hull, face),
        apart: gap,
        ..Touch::new(normal, Part::Front)
    };
    Some((least, touch))
}

/// Whether a face is one to stand on. What is nearly round has a small one almost any way.
fn is_side(hull: &Large, face: usize) -> bool {
    let corner = |i: &u16| hull.corners[usize::from(*i)];
    let around = hull.outline(face);
    let far = |i: &u16| corner(i).distance(corner(&around[0]));
    around.iter().any(|i| far(i) > hull.inner)
}

/// The part of the triangle below a face of the hull, with the normal of that face.
fn on_hull_face(
    t: &Triangle,
    hull: &Large,
    face: usize,
    work: &mut Work,
    out: &mut Vec<Spot>,
) -> Option<f32> {
    let base = hull.planes[face];
    let polygon = &mut work.large;
    polygon.begin(
        |each| (0..3).for_each(each),
        0,
        |i| (t.corners[i], base.distance(t.corners[i])),
    );
    polygon.cut_to(
        |each| hull.outline(face).iter().for_each(|&i| each(i.into())),
        |i| hull.corners[i],
        base.normal,
        OF_SECOND,
    );
    points(t, Some(base.normal), work, out)
}

/// Adds the corners that are left if one of them is near enough. `base` is the normal of the face of the
/// hull that they have been measured from, unless it was the triangle.
fn points(t: &Triangle, base: Option<Vec3>, work: &Work, out: &mut Vec<Spot>) -> Option<f32> {
    let least = work.large.least();
    if least >= SPECULATIVE {
        return None;
    }
    out.extend(work.large.corners.iter().map(|c| Spot {
        at: base.map_or(c.at, |normal| c.at - normal * c.gap),
        gap: c.gap,
        feature: if c.into & c.away & OF_SECOND != 0 {
            own_corner((c.away & !OF_SECOND) as usize)
        } else {
            name(t.number, 16 + large::name(c.into, c.away))
        },
        triangle: t.number,
    }));
    Some(least)
}

/// The lowest corner above a triangle, and how high it is.
fn lowest(t: &Triangle, hull: &Large) -> (usize, f32) {
    let corner = hull.support(-t.plane.normal);
    (corner, t.plane.distance(hull.corners[corner]))
}

/// How far the hull is from the triangle along a way out of that.
fn along(t: &Triangle, hull: &Large, way: Vec3) -> f32 {
    let highest = t.corners.iter().fold(f32::MIN, |m, p| m.max(p.dot(way)));
    hull.corners[hull.support(-way)].dot(way) - highest
}

fn kept(kind: AxisKind, way: Vec3, gap: f32, cache: &mut Cache) {
    let faces = [0; 2];
    Last {
        kind,
        way,
        faces,
        gap,
    }
    .keep(cache);
}

impl OnTriangle for Large {
    fn touch<W: Wide>(
        &self,
        t: &Triangle,
        cache: &mut Cache,
        work: &mut Work,
        out: &mut Vec<Spot>,
    ) -> Option<Touch> {
        let above = t.plane.distance(self.centre);
        // On waves it must not go back and forth.
        if let Cache::Behind { gap } = *cache
            && (gap - above).abs() < SLOP
        {
            return None;
        }
        if above < -SLOP {
            *cache = Cache::Behind { gap: above };
            return None;
        }
        let begin = out.len();
        let normal = t.plane.normal;
        let low = lowest(t, self);
        if low.1 > SPECULATIVE {
            kept(AxisKind::FaceA, normal, low.1, cache);
            return None;
        }
        match Last::of(cache) {
            // As in `triangle::again`.
            Some(last) if last.kind == AxisKind::FaceA => {
                if let Some((least, touch)) = on_front(t, self, low, work, out)
                    && (least - last.gap).abs() < SLOP
                    && low.1 >= least - 3.0 * BESIDE
                {
                    return Some(touch);
                }
                out.truncate(begin);
            }
            Some(last) if along(t, self, last.way) > SPECULATIVE => return None,
            _ => {}
        }
        *cache = Cache::Nothing;

        let (own, cloud) = (Cloud::triangle(t.corners), Cloud::large(self));
        let mut ends = Ends {
            count: 1,
            a: [0; 4],
            b: [low.0 as u16; 4],
        };
        let place = Place::from(&Pose::IDENTITY);
        let found = parts(&own, &cloud, &place, &mut ends, SPECULATIVE, cache)?;
        let (way, gap) = (Vec3::from(found.normal), found.gap as f32);
        let part = Part::between(&ends);

        // The triangle itself parts them as well as anything if it leads out as fast, or if a face lies flat
        // on it. What would push the hull down into the ground is none.
        let front = low.1 >= gap - 0.1 * SLOP
            || level(way, normal)
            || (gap < NOTHING && way.dot(normal) < -0.25);
        if front && let Some((least, touch)) = on_front(t, self, low, work, out) {
            // A corner past an edge of the triangle may be nearer than all that is above it.
            if gap < 0.0 || least < gap + 0.1 * SLOP {
                kept(AxisKind::FaceA, normal, least, cache);
                return Some(touch);
            }
            out.truncate(begin);
        }
        // On a flat face of the hull lies more of the triangle than one point.
        let face = self.opposite_face(way, self.support(-way));
        let up = -self.planes[face].normal;
        if up.dot(way) > 0.998
            && !level(up, normal)
            && let Some(least) = on_hull_face(t, self, face, work, out)
        {
            if (least - gap).abs() < SLOP && out.len() > begin + 1 {
                return Some(Touch {
                    apart: gap,
                    ..Touch::new(up, Part::HullFace)
                });
            }
            out.truncate(begin);
        }
        if gap < NOTHING && part == Part::Front {
            // They overlap, but neither is above the other. Next to nothing apart they have no direction.
            return None;
        }
        out.push(Spot {
            at: found.b.into(),
            gap,
            feature: name(t.number, 0),
            triangle: t.number,
        });
        Some(Touch {
            apart: gap,
            ..Touch::new(way, part)
        })
    }

    fn on_front<W: Wide>(
        &self,
        t: &Triangle,
        cache: &mut Cache,
        work: &mut Work,
        out: &mut Vec<Spot>,
    ) -> Option<Touch> {
        let (least, touch) = on_front(t, self, lowest(t, self), work, out)?;
        kept(AxisKind::FaceA, t.plane.normal, least, cache);
        Some(touch)
    }

    fn cloud(&self) -> Cloud<'_> {
        Cloud::large(self)
    }

    fn lowest_along(&self, up: Vec3) -> f32 {
        self.corners[self.support(-up)].dot(up)
    }
}
