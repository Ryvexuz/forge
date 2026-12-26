//! Where a mark is, and how much of it is left.

use foundation::quat::Quat;
use foundation::vec::Vec3;

use crate::DecalDef;

/// Where something hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub at: Vec3,
    /// Out of the surface.
    pub normal: Vec3,
    /// Radians, against the clock for someone who looks at it.
    pub turn: f32,
    /// Times the size of its kind.
    pub size: f32,
}

/// One mark of its kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub at: Vec3,
    /// Turns X to the right in the picture, Z down in it, and Y out of the surface.
    pub rotation: Quat,
    /// Times the size of its kind.
    pub size: f32,
    /// Which picture of its file, from 0 in the direction of reading.
    pub picture: u32,
}

impl DecalDef {
    /// The mark for a spot. The same `seed` always gives the same one.
    ///
    /// On a wall the picture stands upright, on the ground its top points to -Z.
    pub fn mark(&self, spot: Spot, seed: u32) -> Mark {
        let [turn, spread, picture] = three(seed);
        let turn = match self.turned {
            true => spot.turn + turn * std::f32::consts::TAU,
            false => spot.turn,
        };
        let normal = spot.normal.try_normalize(1e-6).unwrap_or(Vec3::Y);
        Mark {
            at: spot.at,
            rotation: facing(normal) * Quat::from_axis_angle(Vec3::Y, turn),
            size: spot.size * (1.0 + (spread * 2.0 - 1.0) * self.size_spread),
            picture: (picture * self.pictures_in_file() as f32) as u32,
        }
    }

    /// Width, depth and height in metres of the box that a mark fills.
    pub fn sides(&self, size: f32) -> Vec3 {
        let [width, height] = self.size;
        Vec3::new(width * size, self.depth, height * size)
    }

    pub fn pictures_in_file(&self) -> u32 {
        self.grid[0] * self.grid[1]
    }

    /// Left, top, width and height of a picture in the file, from 0 to 1.
    pub fn part(&self, picture: u32) -> [f32; 4] {
        let [columns, rows] = self.grid;
        let picture = picture % self.pictures_in_file();
        let [width, height] = [1.0 / columns as f32, 1.0 / rows as f32];
        [
            (picture % columns) as f32 * width,
            (picture / columns) as f32 * height,
            width,
            height,
        ]
    }
}

/// How much is left of something that began to fade `over` seconds ago, from 1 to 0. None once it
/// is gone.
pub fn left(over: f64, fade: f32) -> Option<f32> {
    if over <= 0.0 {
        return Some(1.0);
    }
    (over < f64::from(fade)).then(|| 1.0 - (over / f64::from(fade)) as f32)
}

/// Turns Y to `normal` and keeps the bottom of a picture down.
fn facing(normal: Vec3) -> Quat {
    let down = match normal.y.abs() > 0.99 {
        true => Vec3::Z,
        false => -Vec3::Y,
    };
    let down = (down - normal * down.dot(normal)).normalize();
    let right = normal.cross(down);
    Quat::from_mat3(foundation::mat::Mat3::from_cols(right, normal, down))
}

/// Three numbers from 0 up to but not including 1 that have nothing to do with each other.
fn three(seed: u32) -> [f32; 3] {
    // SplitMix64 by Steele, Lea and Flood (2014).
    let mut state = u64::from(seed);
    [(); 3].map(|()| {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((mixed ^ (mixed >> 31)) >> 40) as f32 / 16_777_216.0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(normal: Vec3) -> Spot {
        Spot {
            at: Vec3::new(1.0, 2.0, 3.0),
            normal,
            turn: 0.0,
            size: 1.0,
        }
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    #[test]
    fn a_picture_stands_upright_on_a_wall_and_lies_flat_on_the_ground() {
        let def = DecalDef {
            size: [2.0, 1.0],
            ..DecalDef::default()
        };
        // Right and down in the picture, for someone who looks at it.
        for (normal, right, down) in [
            (Vec3::Y, Vec3::X, Vec3::Z),
            (Vec3::Z, Vec3::X, -Vec3::Y),
            (-Vec3::Z, -Vec3::X, -Vec3::Y),
            (Vec3::X, -Vec3::Z, -Vec3::Y),
            (-Vec3::Y, -Vec3::X, Vec3::Z),
        ] {
            let mark = def.mark(spot(normal * 3.0), 1);
            let turned = |v| mark.rotation.rotate_vec(v);
            assert!(close(turned(Vec3::Y), normal), "{normal:?}");
            assert!(close(turned(Vec3::X), right), "{normal:?}");
            assert!(close(turned(Vec3::Z), down), "{normal:?}");
            assert_eq!((mark.at, mark.size), (Vec3::new(1.0, 2.0, 3.0), 1.0));
        }
        assert_eq!(def.sides(3.0), Vec3::new(6.0, 0.5, 3.0));
        // A quarter turn against the clock lets the right side of the picture point up.
        let turned = Spot {
            turn: std::f32::consts::FRAC_PI_2,
            ..spot(Vec3::Z)
        };
        let mark = def.mark(turned, 1);
        assert!(close(mark.rotation.rotate_vec(Vec3::X), Vec3::Y));
    }

    #[test]
    fn marks_differ_as_far_as_they_may() {
        let def = DecalDef {
            grid: [2, 2],
            size_spread: 0.2,
            turned: true,
            ..DecalDef::default()
        };
        let marks: Vec<Mark> = (0..400).map(|n| def.mark(spot(Vec3::Y), n)).collect();
        assert_eq!(def.mark(spot(Vec3::Y), 7), marks[7]);
        let sizes = marks.iter().map(|m| m.size);
        let (low, high) = sizes.fold((f32::MAX, 0.0f32), |(l, h), s| (l.min(s), h.max(s)));
        assert!((0.8..0.82).contains(&low) && high > 1.18 && high < 1.2001);
        for part in [[0.0, 0.0], [0.5, 0.0], [0.0, 0.5], [0.5, 0.5]] {
            let count = marks.iter().filter(|m| def.part(m.picture)[..2] == part);
            let count = count.count();
            assert!((70..130).contains(&count), "{part:?}: {count}");
        }
        let east = |m: &&Mark| m.rotation.rotate_vec(Vec3::X).x > 0.0;
        assert!((160..240).contains(&marks.iter().filter(east).count()));
    }

    #[test]
    fn marks_fade_out_evenly() {
        assert_eq!(left(-1.0, 2.0), Some(1.0));
        assert_eq!(left(0.0, 0.0), Some(1.0));
        assert_eq!(left(1.0, 2.0), Some(0.5));
        assert_eq!(left(2.0, 2.0), None);
        assert_eq!(left(0.1, 0.0), None);
    }
}
