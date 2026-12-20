//! View frustum extraction and culling.
//!
//! Implements Gribb-Hartmann frustum plane extraction from column-major 4x4 view-projection
//! matrices across OpenGL (`[-1, 1]`), Direct3D/wgpu (`[0, 1]`), and reversed-Z depth conventions,
//! together with conservative AABB (p-vertex/n-vertex), sphere, point, and batch culling tests,
//! and exact frustum corner reconstruction.

use std::error::Error;
use std::f64::consts::PI;
use std::fmt;

/// Minimum allowed Euclidean length for a plane normal before normalization.
pub const DEGENERATE_PLANE_EPS: f64 = 1e-12;

/// Minimum allowed vector length for view direction and cross products.
const DEGENERATE_VEC_EPS: f64 = 1e-12;

/// Minimum allowed pivot magnitude when solving 3x3 plane intersections.
const SINGULAR_PIVOT_EPS: f64 = 1e-15;

/// Index of the left frustum plane in [`Frustum::planes`].
pub const PLANE_LEFT: usize = 0;
/// Index of the right frustum plane in [`Frustum::planes`].
pub const PLANE_RIGHT: usize = 1;
/// Index of the bottom frustum plane in [`Frustum::planes`].
pub const PLANE_BOTTOM: usize = 2;
/// Index of the top frustum plane in [`Frustum::planes`].
pub const PLANE_TOP: usize = 3;
/// Index of the near frustum plane in [`Frustum::planes`].
pub const PLANE_NEAR: usize = 4;
/// Index of the far frustum plane in [`Frustum::planes`].
pub const PLANE_FAR: usize = 5;

/// Clip-space depth convention used by a view-projection matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DepthRange {
    /// OpenGL convention: clip-space `z` in `[-w, w]` (`z_ndc` in `[-1, 1]`, near = -1, far = +1).
    NegativeOneToOne,
    /// Direct3D / wgpu / Vulkan convention: clip-space `z` in `[0, w]` (`z_ndc` in `[0, 1]`,
    /// near = 0, far = 1).
    ZeroToOne,
    /// Reversed-Z Direct3D / wgpu / Vulkan convention: clip-space `z` in `[0, w]` (`z_ndc` in
    /// `[0, 1]`, near = 1, far = 0).
    ReversedZeroToOne,
    /// Reversed-Z OpenGL convention: clip-space `z` in `[-w, w]` (`z_ndc` in `[-1, 1]`,
    /// near = +1, far = -1).
    ReversedNegativeOneToOne,
}

/// Classification of a primitive relative to a [`Frustum`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Containment {
    /// Completely outside at least one frustum plane (culled).
    Outside,
    /// Straddles one or more frustum planes and is not strictly outside any plane (visible).
    Intersecting,
    /// Entirely on or inside all six frustum planes (visible).
    Inside,
}

impl Containment {
    /// Returns `true` when the primitive should be considered visible (`Inside` or `Intersecting`).
    #[inline]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::Outside)
    }
}

/// Errors produced when validating frustum, plane, camera, or bounding-volume inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrustumError {
    /// One or more entries in the 4x4 matrix were NaN or infinite.
    NonFiniteMatrix,
    /// A scalar or vector input contained NaN or infinity.
    NonFiniteValue,
    /// A plane had normal length below `1e-12` or produced non-finite coefficients.
    DegeneratePlane { index: usize },
    /// Two or more frustum planes were parallel/coincident, preventing valid corner reconstruction.
    DegenerateFrustum,
    /// Vertical field of view was not in the open interval `(0, PI)`.
    InvalidFovY,
    /// Aspect ratio was not strictly positive (`aspect <= 0`).
    InvalidAspect,
    /// Near plane distance was not strictly positive (`near <= 0`).
    InvalidNear,
    /// Far plane distance was not strictly greater than near (`far <= near`).
    InvalidFar,
    /// Camera eye and target positions coincided.
    EyeEqualsTarget,
    /// Camera up vector was zero or parallel to the view direction.
    UpParallelToView,
    /// An axis-aligned bounding box had `min[axis] > max[axis]`.
    InvertedAabb,
    /// A bounding sphere had a negative radius.
    NegativeRadius,
}

impl fmt::Display for FrustumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteMatrix => write!(f, "view-projection matrix contains non-finite values"),
            Self::NonFiniteValue => write!(f, "input contains non-finite values"),
            Self::DegeneratePlane { index } => {
                write!(f, "frustum plane {index} is degenerate (|n| < 1e-12)")
            }
            Self::DegenerateFrustum => {
                write!(
                    f,
                    "frustum planes are singular and do not form 8 finite corners"
                )
            }
            Self::InvalidFovY => write!(f, "fov_y must be finite and strictly inside (0, pi)"),
            Self::InvalidAspect => write!(f, "aspect ratio must be finite and > 0"),
            Self::InvalidNear => write!(f, "near plane distance must be finite and > 0"),
            Self::InvalidFar => write!(f, "far plane distance must be finite and > near"),
            Self::EyeEqualsTarget => write!(f, "camera eye and target must not coincide"),
            Self::UpParallelToView => {
                write!(
                    f,
                    "camera up vector must be non-zero and not parallel to view direction"
                )
            }
            Self::InvertedAabb => write!(f, "AABB is inverted (min > max on at least one axis)"),
            Self::NegativeRadius => write!(f, "sphere radius must be >= 0"),
        }
    }
}

impl Error for FrustumError {}

/// A normalized 3D plane defined by `dot(n, p) + d = 0`.
///
/// For frustum planes, `n` is a unit inward-pointing normal, so points with
/// `signed_distance(p) >= 0.0` lie on or inside the half-space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plane {
    /// Unit inward-pointing normal `[nx, ny, nz]`.
    pub n: [f64; 3],
    /// Signed offset `d` in `dot(n, p) + d = 0`.
    pub d: f64,
}

impl Plane {
    /// Constructs and normalizes a plane from unnormalized coefficients `(n, d)`.
    ///
    /// Rejects non-finite values and normals with `|n| < 1e-12`.
    pub fn new(n: [f64; 3], d: f64) -> Result<Self, FrustumError> {
        Self::from_raw(n[0], n[1], n[2], d, 0)
    }

    fn from_raw(a: f64, b: f64, c: f64, d: f64, index: usize) -> Result<Self, FrustumError> {
        if !a.is_finite() || !b.is_finite() || !c.is_finite() || !d.is_finite() {
            return Err(FrustumError::NonFiniteValue);
        }
        let len = norm3([a, b, c]);
        if !len.is_finite() || len < DEGENERATE_PLANE_EPS {
            return Err(FrustumError::DegeneratePlane { index });
        }
        let nx = a / len;
        let ny = b / len;
        let nz = c / len;
        let dn = d / len;
        if !nx.is_finite() || !ny.is_finite() || !nz.is_finite() || !dn.is_finite() {
            return Err(FrustumError::DegeneratePlane { index });
        }
        Ok(Self {
            n: [nx, ny, nz],
            d: dn,
        })
    }

    /// Signed distance from point `p` to this plane (`>= 0` is on or inside the half-space).
    #[inline]
    pub fn signed_distance(&self, p: [f64; 3]) -> f64 {
        dot3(self.n, p) + self.d
    }
}

/// Axis-aligned bounding box defined by minimum and maximum corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Aabb {
    /// Creates a validated AABB, rejecting non-finite coordinates and inverted bounds (`min > max`).
    pub fn new(min: [f64; 3], max: [f64; 3]) -> Result<Self, FrustumError> {
        let aabb = Self { min, max };
        aabb.validate()?;
        Ok(aabb)
    }

    /// Validates that all coordinates are finite and `min[i] <= max[i]` on every axis.
    pub fn validate(&self) -> Result<(), FrustumError> {
        for i in 0..3 {
            if !self.min[i].is_finite() || !self.max[i].is_finite() {
                return Err(FrustumError::NonFiniteValue);
            }
            if self.min[i] > self.max[i] {
                return Err(FrustumError::InvertedAabb);
            }
        }
        Ok(())
    }

    /// Returns `true` if all coordinates are finite and `min <= max` on every axis.
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }
}

/// Bounding sphere defined by center and non-negative radius.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sphere {
    pub center: [f64; 3],
    pub radius: f64,
}

impl Sphere {
    /// Creates a validated bounding sphere, rejecting non-finite values and negative radii.
    pub fn new(center: [f64; 3], radius: f64) -> Result<Self, FrustumError> {
        let sphere = Self { center, radius };
        sphere.validate()?;
        Ok(sphere)
    }

    /// Validates that center and radius are finite and `radius >= 0.0`.
    pub fn validate(&self) -> Result<(), FrustumError> {
        if !is_finite3(self.center) || !self.radius.is_finite() {
            return Err(FrustumError::NonFiniteValue);
        }
        if self.radius < 0.0 {
            return Err(FrustumError::NegativeRadius);
        }
        Ok(())
    }
}

/// Six-plane view frustum with inward-pointing unit normals.
///
/// Plane order is `[Left, Right, Bottom, Top, Near, Far]`
/// (see [`PLANE_LEFT`]..=[`PLANE_FAR`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frustum {
    pub planes: [Plane; 6],
}

impl Frustum {
    /// Extracts the six normalized frustum planes from a column-major 4x4 view-projection matrix
    /// using the Gribb-Hartmann method.
    ///
    /// Column `j` occupies `m[4 * j .. 4 * j + 4]`.
    pub fn from_view_proj(m: [f64; 16], depth_range: DepthRange) -> Result<Self, FrustumError> {
        if !m.iter().all(|v| v.is_finite()) {
            return Err(FrustumError::NonFiniteMatrix);
        }

        // Row i of column-major matrix m is [m[i], m[4+i], m[8+i], m[12+i]].
        let r0 = [m[0], m[4], m[8], m[12]];
        let r1 = [m[1], m[5], m[9], m[13]];
        let r2 = [m[2], m[6], m[10], m[14]];
        let r3 = [m[3], m[7], m[11], m[15]];

        let left = add4(r3, r0);
        let right = sub4(r3, r0);
        let bottom = add4(r3, r1);
        let top = sub4(r3, r1);

        let (near, far) = match depth_range {
            DepthRange::NegativeOneToOne => (add4(r3, r2), sub4(r3, r2)),
            DepthRange::ZeroToOne => (r2, sub4(r3, r2)),
            DepthRange::ReversedZeroToOne => (sub4(r3, r2), r2),
            DepthRange::ReversedNegativeOneToOne => (sub4(r3, r2), add4(r3, r2)),
        };

        let raw = [left, right, bottom, top, near, far];
        let mut planes = [Plane {
            n: [0.0; 3],
            d: 0.0,
        }; 6];
        for (idx, p) in raw.iter().enumerate() {
            planes[idx] = Plane::from_raw(p[0], p[1], p[2], p[3], idx)?;
        }

        let frustum = Self { planes };
        // Ensure all 8 corners exist as finite unique intersections of the bounding planes.
        frustum.try_corners()?;
        Ok(frustum)
    }

    /// Extracts a frustum from a column-major 4x4 matrix represented as 4 column arrays.
    pub fn from_view_proj_cols(
        cols: [[f64; 4]; 4],
        depth_range: DepthRange,
    ) -> Result<Self, FrustumError> {
        let m = [
            cols[0][0], cols[0][1], cols[0][2], cols[0][3], cols[1][0], cols[1][1], cols[1][2],
            cols[1][3], cols[2][0], cols[2][1], cols[2][2], cols[2][3], cols[3][0], cols[3][1],
            cols[3][2], cols[3][3],
        ];
        Self::from_view_proj(m, depth_range)
    }

    /// Builds a right-handed perspective view frustum from camera parameters.
    ///
    /// Validates:
    /// - all inputs finite
    /// - `fov_y` strictly in `(0, pi)`
    /// - `aspect > 0`
    /// - `near > 0`
    /// - `far > near`
    /// - `eye != target`
    /// - `up` non-zero and not parallel to `target - eye`
    pub fn from_perspective(
        fov_y: f64,
        aspect: f64,
        near: f64,
        far: f64,
        eye: [f64; 3],
        target: [f64; 3],
        up: [f64; 3],
    ) -> Result<Self, FrustumError> {
        if !fov_y.is_finite() || fov_y <= 0.0 || fov_y >= PI {
            return Err(FrustumError::InvalidFovY);
        }
        if !aspect.is_finite() || aspect <= 0.0 {
            return Err(FrustumError::InvalidAspect);
        }
        if !near.is_finite() || near <= 0.0 {
            return Err(FrustumError::InvalidNear);
        }
        if !far.is_finite() || far <= near {
            return Err(FrustumError::InvalidFar);
        }

        let half_h = (0.5 * fov_y).tan();
        if !half_h.is_finite() || half_h <= 0.0 {
            return Err(FrustumError::InvalidFovY);
        }
        let half_w = half_h * aspect;
        if !half_w.is_finite() || half_w <= 0.0 {
            return Err(FrustumError::InvalidAspect);
        }

        let (right, true_up, forward) = view_basis_rh(eye, target, up)?;

        // Lateral planes pass through `eye` with inward-pointing normals.
        let left_n = add3(right, scale3(forward, half_w));
        let right_n = add3(neg3(right), scale3(forward, half_w));
        let bottom_n = add3(true_up, scale3(forward, half_h));
        let top_n = add3(neg3(true_up), scale3(forward, half_h));

        let left = Plane::from_raw(
            left_n[0],
            left_n[1],
            left_n[2],
            -dot3(left_n, eye),
            PLANE_LEFT,
        )?;
        let right_p = Plane::from_raw(
            right_n[0],
            right_n[1],
            right_n[2],
            -dot3(right_n, eye),
            PLANE_RIGHT,
        )?;
        let bottom = Plane::from_raw(
            bottom_n[0],
            bottom_n[1],
            bottom_n[2],
            -dot3(bottom_n, eye),
            PLANE_BOTTOM,
        )?;
        let top = Plane::from_raw(top_n[0], top_n[1], top_n[2], -dot3(top_n, eye), PLANE_TOP)?;

        // Near and far planes are perpendicular to `forward`, avoiding far/near cancellation.
        let near_p = Plane::from_raw(
            forward[0],
            forward[1],
            forward[2],
            -(dot3(forward, eye) + near),
            PLANE_NEAR,
        )?;
        let far_p = Plane::from_raw(
            -forward[0],
            -forward[1],
            -forward[2],
            dot3(forward, eye) + far,
            PLANE_FAR,
        )?;

        let frustum = Self {
            planes: [left, right_p, bottom, top, near_p, far_p],
        };
        frustum.try_corners()?;
        Ok(frustum)
    }

    /// Left plane (`planes[0]`).
    #[inline]
    pub const fn left(&self) -> Plane {
        self.planes[PLANE_LEFT]
    }

    /// Right plane (`planes[1]`).
    #[inline]
    pub const fn right(&self) -> Plane {
        self.planes[PLANE_RIGHT]
    }

    /// Bottom plane (`planes[2]`).
    #[inline]
    pub const fn bottom(&self) -> Plane {
        self.planes[PLANE_BOTTOM]
    }

    /// Top plane (`planes[3]`).
    #[inline]
    pub const fn top(&self) -> Plane {
        self.planes[PLANE_TOP]
    }

    /// Near plane (`planes[4]`).
    #[inline]
    pub const fn near(&self) -> Plane {
        self.planes[PLANE_NEAR]
    }

    /// Far plane (`planes[5]`).
    #[inline]
    pub const fn far(&self) -> Plane {
        self.planes[PLANE_FAR]
    }

    /// Tests a single world-space point against all six frustum planes.
    ///
    /// Returns `true` if the point is finite and lies on or inside every plane
    /// (`signed_distance(point) >= 0.0`), and `false` otherwise.
    #[inline]
    pub fn test_point(&self, point: [f64; 3]) -> bool {
        if !is_finite3(point) {
            return false;
        }
        for plane in &self.planes {
            let d = plane.signed_distance(point);
            if !(d >= 0.0) {
                return false;
            }
        }
        true
    }

    /// Tests an axis-aligned bounding box against the frustum using the conservative
    /// p-vertex / n-vertex method.
    ///
    /// Never culls a visible box. Rejects inverted (`min > max`) or non-finite AABBs.
    pub fn test_aabb(&self, aabb: &Aabb) -> Result<Containment, FrustumError> {
        aabb.validate()?;

        let mut intersecting = false;
        for plane in &self.planes {
            let px = if plane.n[0] >= 0.0 {
                aabb.max[0]
            } else {
                aabb.min[0]
            };
            let py = if plane.n[1] >= 0.0 {
                aabb.max[1]
            } else {
                aabb.min[1]
            };
            let pz = if plane.n[2] >= 0.0 {
                aabb.max[2]
            } else {
                aabb.min[2]
            };

            if plane.signed_distance([px, py, pz]) < 0.0 {
                return Ok(Containment::Outside);
            }

            let nx = if plane.n[0] >= 0.0 {
                aabb.min[0]
            } else {
                aabb.max[0]
            };
            let ny = if plane.n[1] >= 0.0 {
                aabb.min[1]
            } else {
                aabb.max[1]
            };
            let nz = if plane.n[2] >= 0.0 {
                aabb.min[2]
            } else {
                aabb.max[2]
            };

            if plane.signed_distance([nx, ny, nz]) < 0.0 {
                intersecting = true;
            }
        }

        if intersecting {
            Ok(Containment::Intersecting)
        } else {
            Ok(Containment::Inside)
        }
    }

    /// Tests a bounding sphere against the frustum using signed plane distances.
    ///
    /// Rejects non-finite spheres and negative radii.
    pub fn test_sphere(&self, sphere: &Sphere) -> Result<Containment, FrustumError> {
        sphere.validate()?;

        let mut intersecting = false;
        for plane in &self.planes {
            let dist = plane.signed_distance(sphere.center);
            if dist < -sphere.radius {
                return Ok(Containment::Outside);
            }
            if dist < sphere.radius {
                intersecting = true;
            }
        }

        if intersecting {
            Ok(Containment::Intersecting)
        } else {
            Ok(Containment::Inside)
        }
    }

    /// Batch-culls a slice of AABBs, returning the indices of all visible boxes
    /// (`Inside` or `Intersecting`) in deterministic ascending order.
    ///
    /// Invalid (inverted or non-finite) AABBs are skipped (fail-closed).
    pub fn cull_aabbs(&self, aabbs: &[Aabb]) -> Vec<usize> {
        let mut visible = Vec::new();
        for (idx, aabb) in aabbs.iter().enumerate() {
            if let Ok(containment) = self.test_aabb(aabb)
                && containment.is_visible()
            {
                visible.push(idx);
            }
        }
        visible
    }

    /// Batch-culls a slice of spheres, returning the indices of all visible spheres
    /// (`Inside` or `Intersecting`) in deterministic ascending order.
    ///
    /// Invalid (negative radius or non-finite) spheres are skipped (fail-closed).
    pub fn cull_spheres(&self, spheres: &[Sphere]) -> Vec<usize> {
        let mut visible = Vec::new();
        for (idx, sphere) in spheres.iter().enumerate() {
            if let Ok(containment) = self.test_sphere(sphere)
                && containment.is_visible()
            {
                visible.push(idx);
            }
        }
        visible
    }

    /// Reconstructs the 8 frustum corners by intersecting the appropriate triples of planes.
    ///
    /// Corner order:
    /// - `0`: Near-Bottom-Left
    /// - `1`: Near-Bottom-Right
    /// - `2`: Near-Top-Right
    /// - `3`: Near-Top-Left
    /// - `4`: Far-Bottom-Left
    /// - `5`: Far-Bottom-Right
    /// - `6`: Far-Top-Right
    /// - `7`: Far-Top-Left
    ///
    /// Every valid frustum constructed via [`Frustum::from_view_proj`] or
    /// [`Frustum::from_perspective`] has 8 unique finite corners satisfying
    /// `plane.signed_distance(corner) >= -1e-9` for all planes.
    pub fn corners(&self) -> [[f64; 3]; 8] {
        self.try_corners().unwrap_or([[0.0; 3]; 8])
    }

    /// Fallible version of [`Frustum::corners`], returning [`FrustumError::DegenerateFrustum`]
    /// if any corner plane triple is singular.
    pub fn try_corners(&self) -> Result<[[f64; 3]; 8], FrustumError> {
        let l = self.planes[PLANE_LEFT];
        let r = self.planes[PLANE_RIGHT];
        let b = self.planes[PLANE_BOTTOM];
        let t = self.planes[PLANE_TOP];
        let n = self.planes[PLANE_NEAR];
        let f = self.planes[PLANE_FAR];

        let triples = [
            (n, b, l),
            (n, b, r),
            (n, t, r),
            (n, t, l),
            (f, b, l),
            (f, b, r),
            (f, t, r),
            (f, t, l),
        ];

        let mut out = [[0.0; 3]; 8];
        for (idx, (p0, p1, p2)) in triples.iter().enumerate() {
            out[idx] =
                intersect_three_planes(*p0, *p1, *p2).ok_or(FrustumError::DegenerateFrustum)?;
        }
        Ok(out)
    }
}

/// Builds a right-handed look-at view matrix (column-major `[f64; 16]`).
///
/// The camera is placed at `eye`, looks toward `target` (mapped to `-Z` in view space),
/// with `+Y` oriented along the orthogonalized `up` vector.
pub fn look_at_rh(
    eye: [f64; 3],
    target: [f64; 3],
    up: [f64; 3],
) -> Result<[f64; 16], FrustumError> {
    let (right, true_up, forward) = view_basis_rh(eye, target, up)?;

    let tx = -dot3(right, eye);
    let ty = -dot3(true_up, eye);
    let tz = dot3(forward, eye);

    let m = [
        right[0],
        true_up[0],
        -forward[0],
        0.0,
        right[1],
        true_up[1],
        -forward[1],
        0.0,
        right[2],
        true_up[2],
        -forward[2],
        0.0,
        tx,
        ty,
        tz,
        1.0,
    ];
    if !m.iter().all(|v| v.is_finite()) {
        return Err(FrustumError::NonFiniteMatrix);
    }
    Ok(m)
}

fn view_basis_rh(
    eye: [f64; 3],
    target: [f64; 3],
    up: [f64; 3],
) -> Result<([f64; 3], [f64; 3], [f64; 3]), FrustumError> {
    if !is_finite3(eye) || !is_finite3(target) || !is_finite3(up) {
        return Err(FrustumError::NonFiniteValue);
    }

    let forward_raw = sub3(target, eye);
    let forward_len = norm3(forward_raw);
    if !forward_len.is_finite() || forward_len <= DEGENERATE_VEC_EPS {
        return Err(FrustumError::EyeEqualsTarget);
    }
    let forward = scale3(forward_raw, 1.0 / forward_len);

    let up_len = norm3(up);
    if !up_len.is_finite() || up_len <= DEGENERATE_VEC_EPS {
        return Err(FrustumError::UpParallelToView);
    }
    let up_unit = scale3(up, 1.0 / up_len);

    let right_raw = cross3(forward, up_unit);
    let right_len = norm3(right_raw);
    if !right_len.is_finite() || right_len < DEGENERATE_VEC_EPS {
        return Err(FrustumError::UpParallelToView);
    }
    let right = scale3(right_raw, 1.0 / right_len);
    let true_up = cross3(right, forward);
    Ok((right, true_up, forward))
}

/// Builds a right-handed perspective projection matrix (column-major `[f64; 16]`)
/// for the requested [`DepthRange`].
pub fn perspective_rh(
    fov_y: f64,
    aspect: f64,
    near: f64,
    far: f64,
    depth_range: DepthRange,
) -> Result<[f64; 16], FrustumError> {
    if !fov_y.is_finite() || fov_y <= 0.0 || fov_y >= PI {
        return Err(FrustumError::InvalidFovY);
    }
    if !aspect.is_finite() || aspect <= 0.0 {
        return Err(FrustumError::InvalidAspect);
    }
    if !near.is_finite() || near <= 0.0 {
        return Err(FrustumError::InvalidNear);
    }
    if !far.is_finite() || far <= near {
        return Err(FrustumError::InvalidFar);
    }

    let tan_half = (0.5 * fov_y).tan();
    if !tan_half.is_finite() || tan_half <= 0.0 {
        return Err(FrustumError::InvalidFovY);
    }
    let f_cot = 1.0 / tan_half;
    let inv_range = 1.0 / (far - near);

    let (m10, m14) = match depth_range {
        DepthRange::NegativeOneToOne => (-(far + near) * inv_range, -2.0 * far * near * inv_range),
        DepthRange::ZeroToOne => (-far * inv_range, -far * near * inv_range),
        DepthRange::ReversedZeroToOne => (near * inv_range, far * near * inv_range),
        DepthRange::ReversedNegativeOneToOne => {
            ((far + near) * inv_range, 2.0 * far * near * inv_range)
        }
    };

    let m = [
        f_cot / aspect,
        0.0,
        0.0,
        0.0,
        0.0,
        f_cot,
        0.0,
        0.0,
        0.0,
        0.0,
        m10,
        -1.0,
        0.0,
        0.0,
        m14,
        0.0,
    ];
    if !m.iter().all(|v| v.is_finite()) {
        return Err(FrustumError::NonFiniteMatrix);
    }
    Ok(m)
}

/// Multiplies two column-major 4x4 matrices `a * b`.
pub fn mul_mat4(a: [f64; 16], b: [f64; 16]) -> [f64; 16] {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

#[inline]
fn is_finite3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn neg3(v: [f64; 3]) -> [f64; 3] {
    [-v[0], -v[1], -v[2]]
}

#[inline]
fn scale3(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn norm3(v: [f64; 3]) -> f64 {
    let max_abs = v[0].abs().max(v[1].abs()).max(v[2].abs());
    if max_abs == 0.0 {
        return 0.0;
    }
    if !max_abs.is_finite() {
        return f64::INFINITY;
    }
    let sx = v[0] / max_abs;
    let sy = v[1] / max_abs;
    let sz = v[2] / max_abs;
    max_abs * (sx * sx + sy * sy + sz * sz).sqrt()
}

#[inline]
fn add4(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]]
}

#[inline]
fn sub4(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]]
}

fn solve_3x3(a: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let mut m = [
        [a[0][0], a[0][1], a[0][2], b[0]],
        [a[1][0], a[1][1], a[1][2], b[1]],
        [a[2][0], a[2][1], a[2][2], b[2]],
    ];

    for col in 0..3 {
        let mut pivot_row = col;
        let mut max_abs = m[col][col].abs();
        for (row, r_vals) in m.iter().enumerate().skip(col + 1) {
            let v = r_vals[col].abs();
            if v > max_abs {
                max_abs = v;
                pivot_row = row;
            }
        }
        if !max_abs.is_finite() || max_abs < SINGULAR_PIVOT_EPS {
            return None;
        }
        if pivot_row != col {
            m.swap(col, pivot_row);
        }
        let pivot = m[col][col];
        for row in (col + 1)..3 {
            let factor = m[row][col] / pivot;
            m[row][col] = 0.0;
            for k in (col + 1)..4 {
                m[row][k] -= factor * m[col][k];
            }
        }
    }

    let mut x = [0.0; 3];
    for i in (0..3).rev() {
        let mut sum = m[i][3];
        for j in (i + 1)..3 {
            sum -= m[i][j] * x[j];
        }
        x[i] = sum / m[i][i];
        if !x[i].is_finite() {
            return None;
        }
    }
    Some(x)
}

fn intersect_three_planes(p0: Plane, p1: Plane, p2: Plane) -> Option<[f64; 3]> {
    let a = [p0.n, p1.n, p2.n];
    let b = [-p0.d, -p1.d, -p2.d];
    let mut x = solve_3x3(a, b)?;

    // One iterative-refinement step improves accuracy near grazing frustum angles.
    let residual = [
        b[0] - dot3(a[0], x),
        b[1] - dot3(a[1], x),
        b[2] - dot3(a[2], x),
    ];
    if let Some(dx) = solve_3x3(a, residual) {
        let refined = [x[0] + dx[0], x[1] + dx[1], x[2] + dx[2]];
        if is_finite3(refined) {
            x = refined;
        }
    }
    Some(x)
}
