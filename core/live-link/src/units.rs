//! Explicit typed units, up-axis conventions, and spatial frame conversions (`core/live-link`).
//!
//! Prevents silent `10^3x` linear, `10^9x` volumetric/mass, and Z-up vs Y-up / corner-vs-centered
//! frame mismatches across `brep-kernel` (`mm`, Z-up, `[0..L]`), `fem` (`m`, `Pa`), and `rigid-body`
//! (`m`, Y-up, centered half-extents).

use crate::LiveLinkError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LengthUnit {
    Millimeters,
    Meters,
}

impl LengthUnit {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Millimeters => "mm",
            Self::Meters => "m",
        }
    }

    #[inline]
    pub const fn meters_per_unit(self) -> f64 {
        match self {
            Self::Millimeters => 1.0e-3,
            Self::Meters => 1.0,
        }
    }

    #[inline]
    pub fn scale_to(self, target: Self) -> f64 {
        match (self, target) {
            (Self::Millimeters, Self::Millimeters) | (Self::Meters, Self::Meters) => 1.0,
            (Self::Millimeters, Self::Meters) => 1.0e-3,
            (Self::Meters, Self::Millimeters) => 1.0e3,
        }
    }

    #[inline]
    pub fn to_meters(self, value: f64) -> f64 {
        value * self.meters_per_unit()
    }

    #[inline]
    pub fn from_meters(self, meters: f64) -> f64 {
        meters / self.meters_per_unit()
    }

    #[inline]
    pub fn convert_length(self, target: Self, value: f64) -> f64 {
        value * self.scale_to(target)
    }

    #[inline]
    pub fn convert_vec3(self, target: Self, v: [f64; 3]) -> [f64; 3] {
        let s = self.scale_to(target);
        [v[0] * s, v[1] * s, v[2] * s]
    }

    #[inline]
    pub fn convert_volume(self, target: Self, volume: f64) -> f64 {
        let s = self.scale_to(target);
        volume * (s * s * s)
    }

    /// Converts stress/elastic modulus in `N / (unit^2)` to Pascals (`N / m^2`).
    /// (`N / mm^2` == `MPa` == `1e6 Pa`; `N / m^2` == `1 Pa`).
    #[inline]
    pub fn stress_to_pascals(self, stress_per_unit2: f64) -> f64 {
        let inv_scale = 1.0 / self.meters_per_unit();
        stress_per_unit2 * (inv_scale * inv_scale)
    }

    /// Converts Pascals (`N / m^2`) into `N / (unit^2)`.
    #[inline]
    pub fn pascals_to_unit_stress(self, stress_pa: f64) -> f64 {
        let s = self.meters_per_unit();
        stress_pa * (s * s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpAxis {
    YUp,
    ZUp,
}

impl UpAxis {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::YUp => "Y",
            Self::ZUp => "Z",
        }
    }

    /// Converts a right-handed 3D point/vector between `YUp` and `ZUp`:
    /// - `ZUp -> YUp`: `-90 deg` about `+X` maps `(x, y, z) -> (x, z, -y)`
    /// - `YUp -> ZUp`: `+90 deg` about `+X` maps `(x, y, z) -> (x, -z, y)`
    #[inline]
    pub const fn convert_point(self, target: Self, p: [f64; 3]) -> [f64; 3] {
        match (self, target) {
            (Self::YUp, Self::YUp) | (Self::ZUp, Self::ZUp) => p,
            (Self::ZUp, Self::YUp) => [p[0], p[2], -p[1]],
            (Self::YUp, Self::ZUp) => [p[0], -p[2], p[1]],
        }
    }

    /// Converts positive axis-aligned box extents `[dx, dy, dz]` or diagonal inertia `[Ix, Iy, Iz]`
    /// between `YUp` and `ZUp` (swapping Y and Z without negating).
    #[inline]
    pub const fn convert_extents(self, target: Self, ext: [f64; 3]) -> [f64; 3] {
        match (self, target) {
            (Self::YUp, Self::YUp) | (Self::ZUp, Self::ZUp) => ext,
            (Self::ZUp, Self::YUp) | (Self::YUp, Self::ZUp) => [ext[0], ext[2], ext[1]],
        }
    }

    #[inline]
    pub const fn gravity_m_s2(self) -> [f64; 3] {
        match self {
            Self::YUp => [0.0, -9.81, 0.0],
            Self::ZUp => [0.0, 0.0, -9.81],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OriginConvention {
    /// Box spans `[0..lx, 0..ly, 0..lz]` (`brep-kernel::Solid::box_mm`, `fem::TetMesh::structured_box`).
    CornerMin,
    /// Box is centered at origin `[-lx/2..lx/2, -ly/2..ly/2, -lz/2..lz/2]` (`rigid-body`, `desktop-studio`).
    Centered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpatialFrame {
    pub unit: LengthUnit,
    pub up_axis: UpAxis,
    pub origin: OriginConvention,
}

impl SpatialFrame {
    /// `brep-kernel` default frame: millimeters, Z-up, corner-at-origin `[0..L]`.
    #[inline]
    pub const fn cad_brep() -> Self {
        Self {
            unit: LengthUnit::Millimeters,
            up_axis: UpAxis::ZUp,
            origin: OriginConvention::CornerMin,
        }
    }

    /// `eda-pcb` default frame: millimeters, Z-up, corner-at-origin `[0..W, 0..H]`.
    #[inline]
    pub const fn eda_pcb() -> Self {
        Self {
            unit: LengthUnit::Millimeters,
            up_axis: UpAxis::ZUp,
            origin: OriginConvention::CornerMin,
        }
    }

    /// `fem::TetMesh` default frame: meters, Y-up, corner-at-origin `[0..L]`.
    #[inline]
    pub const fn fem_meters_yup() -> Self {
        Self {
            unit: LengthUnit::Meters,
            up_axis: UpAxis::YUp,
            origin: OriginConvention::CornerMin,
        }
    }

    /// `fem::TetMesh` Z-up frame: meters, Z-up, corner-at-origin `[0..L]`.
    #[inline]
    pub const fn fem_meters_zup() -> Self {
        Self {
            unit: LengthUnit::Meters,
            up_axis: UpAxis::ZUp,
            origin: OriginConvention::CornerMin,
        }
    }

    /// `rigid-body` and `desktop-studio` canonical world frame: meters, Y-up, centered CoM.
    #[inline]
    pub const fn rigid_body() -> Self {
        Self {
            unit: LengthUnit::Meters,
            up_axis: UpAxis::YUp,
            origin: OriginConvention::Centered,
        }
    }

    pub fn convert_dimensions(
        self,
        target: Self,
        dims: [f64; 3],
    ) -> Result<[f64; 3], LiveLinkError> {
        for &d in &dims {
            if !d.is_finite() || d <= 0.0 {
                return Err(LiveLinkError::InvalidPhysics(
                    "dimensions must be positive finite values".into(),
                ));
            }
        }
        let scaled = self.unit.convert_vec3(target.unit, dims);
        Ok(self.up_axis.convert_extents(target.up_axis, scaled))
    }

    pub fn convert_point(
        self,
        target: Self,
        point: [f64; 3],
        box_dims_in_self: Option<[f64; 3]>,
    ) -> Result<[f64; 3], LiveLinkError> {
        if !point.iter().all(|v| v.is_finite()) {
            return Err(LiveLinkError::InvalidPhysics(
                "point coordinates must be finite".into(),
            ));
        }
        let shifted = match (self.origin, target.origin) {
            (OriginConvention::CornerMin, OriginConvention::CornerMin)
            | (OriginConvention::Centered, OriginConvention::Centered) => point,
            (OriginConvention::CornerMin, OriginConvention::Centered) => {
                let dims = box_dims_in_self.ok_or_else(|| {
                    LiveLinkError::InvalidPhysics(
                        "CornerMin -> Centered conversion requires box dimensions".into(),
                    )
                })?;
                [
                    point[0] - dims[0] * 0.5,
                    point[1] - dims[1] * 0.5,
                    point[2] - dims[2] * 0.5,
                ]
            }
            (OriginConvention::Centered, OriginConvention::CornerMin) => {
                let dims = box_dims_in_self.ok_or_else(|| {
                    LiveLinkError::InvalidPhysics(
                        "Centered -> CornerMin conversion requires box dimensions".into(),
                    )
                })?;
                [
                    point[0] + dims[0] * 0.5,
                    point[1] + dims[1] * 0.5,
                    point[2] + dims[2] * 0.5,
                ]
            }
        };
        let scaled = self.unit.convert_vec3(target.unit, shifted);
        Ok(self.up_axis.convert_point(target.up_axis, scaled))
    }

    pub fn box_half_extents_m_yup(self, dims: [f64; 3]) -> Result<[f64; 3], LiveLinkError> {
        let full = self.convert_dimensions(Self::rigid_body(), dims)?;
        Ok([full[0] * 0.5, full[1] * 0.5, full[2] * 0.5])
    }
}
