//! A track surface generated from a [`crash_race::track::Track`].
//!
//! The lap timer keeps using the centreline. This module only builds a mesh, and the
//! infinite barrier planes a caller can pass to the existing plane contact. Nothing in
//! the race, the shell or the default scene calls it. Banking, curb, grass and wall
//! height are arguments here. They are not new `.track` keys: that file stays version 1.
//!
//! Stations use [`Track::tangent`], the same tangent as the lap gate, so a sharp corner's
//! cross-section follows that diagonal rather than a mitered join. The asphalt is a quad
//! ribbon as wide as the driving line. Outside it, on each side, is a curb strip, a grass
//! strip and a barrier. The barrier stands off the outer grass edge along the road's
//! upward normal, not along world up. Positive banking raises the right edge. Right is
//! the gate normal `(-tz, tx)`: when the tangent is +x, right is +z, the car's right.
//!
//! The barrier planes are the existing infinite colliders. A normal points into free
//! space (toward the driving line). They do not stop at the ends of a segment.

use crash_sim::collide::Plane;
use crash_sim::mesh::{FaceMaterial, Mesh, Paint};
use crash_race::track::Track;
use crash_sim::vec3::Vec3;

/// Vertices on one station: left barrier top through to right barrier top.
const LANES: usize = 8;
const LEFT_TOP: usize = 0;
const LEFT_BASE: usize = 1;
const LEFT_CURB: usize = 2;
const LEFT_ASPHALT: usize = 3;
const RIGHT_ASPHALT: usize = 4;
const RIGHT_CURB: usize = 5;
const RIGHT_BASE: usize = 6;
const RIGHT_TOP: usize = 7;

/// Eight vertices per station, and the mesh parser holds at most 100_000 vertices.
pub const MAX_STATIONS: usize = 100_000 / LANES;

pub const MAT_ASPHALT: &str = "asphalt";
pub const MAT_CURB: &str = "curb";
pub const MAT_GRASS: &str = "grass";
pub const MAT_BARRIER: &str = "barrier";

/// Chosen paint, not a measured colour. Channels are linear RGB in 0..=1.
const ASPHALT_RGB: (f64, f64, f64) = (0.15, 0.15, 0.16);
const CURB_RGB: (f64, f64, f64) = (0.9, 0.2, 0.15);
const GRASS_RGB: (f64, f64, f64) = (0.25, 0.5, 0.2);
const BARRIER_RGB: (f64, f64, f64) = (0.8, 0.8, 0.82);

/// A driving line this close to a barrier plane, or on the wall side of it, is refused.
/// One hundredth of a millimetre. It absorbs a rounding graze and still rejects a real crossing.
const THROUGH_WALL_M: f64 = 1e-8;

/// Widths and banking for [`generate`]. Lengths are metres. Banking is radians.
#[derive(Clone, Debug, PartialEq)]
pub struct Ribbon {
    /// One angle per centreline point. Positive raises the right edge.
    /// Each angle must be strictly inside (−π/2, π/2).
    pub banking: Vec<f64>,
    /// Curb strip outside each asphalt edge. Finite and > 0.
    pub curb_m: f64,
    /// Grass strip outside each curb. Finite and > 0.
    pub grass_m: f64,
    /// Barrier height along the road normal, from the outer grass edge. Finite and > 0.
    pub wall_m: f64,
}

/// The mesh, the track it was built from, and one plane per barrier face.
#[derive(Clone, Debug)]
pub struct TrackMesh {
    pub mesh: Mesh,
    /// Equal to the track passed to [`generate`]. The lap timer can keep using it.
    pub track: Track,
    /// Barrier faces, in the order the faces were built: for each segment, left then right.
    pub barrier_faces: Vec<usize>,
    /// Infinite collider for each entry of [`TrackMesh::barrier_faces`].
    pub barrier_planes: Vec<Plane>,
}

/// Build the ribbon. The track's points, widths, start, checkpoints and grid are copied
/// through. A refusal builds nothing.
pub fn generate(track: &Track, ribbon: &Ribbon) -> Result<TrackMesh, String> {
    let n = track.points.len();
    if n < 3 {
        return Err(format!(
            "a ribbon needs at least 3 centreline points, found {n}"
        ));
    }
    if n > MAX_STATIONS {
        return Err(format!(
            "a ribbon has at most {MAX_STATIONS} centreline points, so the mesh stays within 100000 vertices"
        ));
    }
    if track.widths.len() != n {
        return Err(format!(
            "the track has {} widths and {} points",
            track.widths.len(),
            n
        ));
    }
    if ribbon.banking.len() != n {
        return Err(format!(
            "banking has {} values and the centreline has {} points",
            ribbon.banking.len(),
            n
        ));
    }
    check_positive("curb width", ribbon.curb_m)?;
    check_positive("grass width", ribbon.grass_m)?;
    check_positive("wall height", ribbon.wall_m)?;
    let half_pi = std::f64::consts::FRAC_PI_2;
    for (i, &bank) in ribbon.banking.iter().enumerate() {
        if !(bank.is_finite() && bank > -half_pi && bank < half_pi) {
            return Err(format!(
                "banking at point {i} is {bank} rad, which must be strictly inside -pi/2 to pi/2 so the road stays on the free side of the wall"
            ));
        }
    }
    for (i, &w) in track.widths.iter().enumerate() {
        if !(w.is_finite() && w > 0.0) {
            return Err(format!(
                "width at point {i} is {w}, which must be a finite number > 0"
            ));
        }
    }

    let mut pos = Vec::with_capacity(n * LANES);
    for i in 0..n {
        let station = station_points(track, i, ribbon)?;
        pos.extend_from_slice(&station);
    }
    refuse_ribbon_cross(&pos, n)?;

    let asphalt = material(MAT_ASPHALT, ASPHALT_RGB)?;
    let curb = material(MAT_CURB, CURB_RGB)?;
    let grass = material(MAT_GRASS, GRASS_RGB)?;
    let barrier = material(MAT_BARRIER, BARRIER_RGB)?;

    let mut faces = Vec::with_capacity(n * 7);
    let mut materials = Vec::with_capacity(n * 7);
    let mut barrier_faces = Vec::with_capacity(n * 2);
    for i in 0..n {
        let j = (i + 1) % n;
        push_road(
            &mut faces,
            &mut materials,
            i,
            j,
            LEFT_ASPHALT,
            RIGHT_ASPHALT,
            &asphalt,
        );
        push_road(
            &mut faces,
            &mut materials,
            i,
            j,
            LEFT_CURB,
            LEFT_ASPHALT,
            &curb,
        );
        push_road(
            &mut faces,
            &mut materials,
            i,
            j,
            RIGHT_ASPHALT,
            RIGHT_CURB,
            &curb,
        );
        push_road(
            &mut faces,
            &mut materials,
            i,
            j,
            LEFT_BASE,
            LEFT_CURB,
            &grass,
        );
        push_road(
            &mut faces,
            &mut materials,
            i,
            j,
            RIGHT_CURB,
            RIGHT_BASE,
            &grass,
        );
        // Left barrier: base i, base j, top j, top i. Normal points toward the driving line.
        faces.push(vec![
            vid(i, LEFT_BASE),
            vid(j, LEFT_BASE),
            vid(j, LEFT_TOP),
            vid(i, LEFT_TOP),
        ]);
        materials.push(barrier.clone());
        barrier_faces.push(faces.len() - 1);
        // Right barrier: base i, top i, top j, base j.
        faces.push(vec![
            vid(i, RIGHT_BASE),
            vid(i, RIGHT_TOP),
            vid(j, RIGHT_TOP),
            vid(j, RIGHT_BASE),
        ]);
        materials.push(barrier.clone());
        barrier_faces.push(faces.len() - 1);
    }

    let mesh = Mesh {
        pos,
        faces,
        materials,
    };
    let mut barrier_planes = Vec::with_capacity(barrier_faces.len());
    for (k, &fi) in barrier_faces.iter().enumerate() {
        let segment = k / 2;
        let normal = mesh
            .face_normal(fi)
            .ok_or_else(|| format!("barrier face at point {segment} has no area"))?;
        let point = mesh
            .face_centroid(fi)
            .ok_or_else(|| format!("barrier face at point {segment} has no centroid"))?;
        let plane = Plane::new(point, normal)?;
        let j = (segment + 1) % n;
        let samples = [
            centre(track, segment),
            centre(track, j),
            (centre(track, segment) + centre(track, j)) * 0.5,
        ];
        for sample in samples {
            if plane.distance(sample) <= THROUGH_WALL_M {
                return Err(format!(
                    "banking puts the driving line through the wall at point {segment}"
                ));
            }
        }
        barrier_planes.push(plane);
    }

    Ok(TrackMesh {
        mesh,
        track: track.clone(),
        barrier_faces,
        barrier_planes,
    })
}

fn check_positive(what: &str, v: f64) -> Result<(), String> {
    if !(v.is_finite() && v > 0.0) {
        return Err(format!("{what} {v} m must be a finite number > 0"));
    }
    Ok(())
}

fn material(name: &str, rgb: (f64, f64, f64)) -> Result<FaceMaterial, String> {
    FaceMaterial::new(name, Paint::new(rgb.0, rgb.1, rgb.2)?)
}

fn centre(track: &Track, i: usize) -> Vec3 {
    Vec3::new(track.points[i][0], 0.0, track.points[i][1])
}

fn vid(station: usize, lane: usize) -> u32 {
    (station * LANES + lane) as u32
}

fn station_points(track: &Track, i: usize, ribbon: &Ribbon) -> Result<[Vec3; LANES], String> {
    let t = track.tangent(i);
    if !(t[0].is_finite() && t[1].is_finite()) {
        return Err(format!("point {i} has no tangent"));
    }
    let right = Vec3::new(-t[1], 0.0, t[0]);
    let up = Vec3::new(0.0, 1.0, 0.0);
    let (s, c) = ribbon.banking[i].sin_cos();
    let right_b = right * c + up * s;
    let up_b = up * c - right * s;
    let half = track.widths[i] * 0.5;
    let curb = ribbon.curb_m;
    let grass = ribbon.grass_m;
    let outer = half + curb + grass;
    let origin = centre(track, i);
    let at = |offset: f64| origin + right_b * offset;
    let left = -outer;
    let mut station = [
        at(left),
        at(left),
        at(-(half + curb)),
        at(-half),
        at(half),
        at(half + curb),
        at(outer),
        at(outer),
    ];
    station[LEFT_TOP] = station[LEFT_BASE] + up_b * ribbon.wall_m;
    station[RIGHT_TOP] = station[RIGHT_BASE] + up_b * ribbon.wall_m;
    for (lane, p) in station.iter().enumerate() {
        if !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()) {
            return Err(format!("point {i} lane {lane} is not finite"));
        }
    }
    Ok(station)
}

fn push_road(
    faces: &mut Vec<Vec<u32>>,
    materials: &mut Vec<FaceMaterial>,
    i: usize,
    j: usize,
    left: usize,
    right: usize,
    mat: &FaceMaterial,
) {
    // Left to right, then forward: the Newell normal points along the road's up side.
    faces.push(vec![
        vid(i, left),
        vid(i, right),
        vid(j, right),
        vid(j, left),
    ]);
    materials.push(mat.clone());
}

/// Left and right outer edges, and both asphalt edges, must not meet themselves.
/// The two outer edges must not meet each other.
fn refuse_ribbon_cross(pos: &[Vec3], n: usize) -> Result<(), String> {
    let poly = |lane: usize| -> Vec<[f64; 2]> {
        (0..n)
            .map(|i| {
                let p = pos[i * LANES + lane];
                [p.x, p.z]
            })
            .collect()
    };
    let left = poly(LEFT_BASE);
    let right = poly(RIGHT_BASE);
    let left_asphalt = poly(LEFT_ASPHALT);
    let right_asphalt = poly(RIGHT_ASPHALT);
    for (name, line) in [
        ("left barrier", &left),
        ("right barrier", &right),
        ("left asphalt", &left_asphalt),
        ("right asphalt", &right_asphalt),
    ] {
        closed_polyline(name, line)?;
    }
    for i in 0..n {
        let (a, b) = (left[i], left[(i + 1) % n]);
        for j in 0..n {
            let (c, d) = (right[j], right[(j + 1) % n]);
            if segments_meet(a, b, c, d) {
                return Err(format!(
                    "the ribbon meets itself: the left edge from point {i} meets the right edge from point {j}"
                ));
            }
        }
    }
    Ok(())
}

fn closed_polyline(name: &str, points: &[[f64; 2]]) -> Result<(), String> {
    let n = points.len();
    for i in 0..n {
        let j = (i + 1) % n;
        if points[i] == points[j] {
            return Err(format!(
                "the ribbon has a zero-length {name} edge at point {i}"
            ));
        }
    }
    for i in 0..n {
        let (a, b) = (points[i], points[(i + 1) % n]);
        for j in (i + 1)..n {
            let (c, d) = (points[j], points[(j + 1) % n]);
            let adjacent = j == i + 1 || (i == 0 && j == n - 1);
            let bad = if adjacent {
                let (shared, p, q) = if j == i + 1 { (b, a, d) } else { (a, b, c) };
                orient(p, shared, q) == 0 && dot(sub(p, shared), sub(q, shared)) > 0.0
            } else {
                segments_meet(a, b, c, d)
            };
            if bad {
                return Err(format!(
                    "the ribbon meets itself: the {name} segment from point {j} meets the segment from point {i}"
                ));
            }
        }
    }
    Ok(())
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn cross(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn orient(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> i32 {
    let v = cross(sub(b, a), sub(c, a));
    if v > 0.0 {
        1
    } else if v < 0.0 {
        -1
    } else {
        0
    }
}

fn on_box(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    c[0] >= a[0].min(b[0])
        && c[0] <= a[0].max(b[0])
        && c[1] >= a[1].min(b[1])
        && c[1] <= a[1].max(b[1])
}

fn segments_meet(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let (o1, o2, o3, o4) = (
        orient(a, b, c),
        orient(a, b, d),
        orient(c, d, a),
        orient(c, d, b),
    );
    if o1 != o2 && o3 != o4 {
        return true;
    }
    (o1 == 0 && on_box(a, b, c))
        || (o2 == 0 && on_box(a, b, d))
        || (o3 == 0 && on_box(c, d, a))
        || (o4 == 0 && on_box(c, d, b))
}
