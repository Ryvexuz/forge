//! Procedural biome scenery mesh builders (`Alpine`, `Forest`, `Volcanic`).
//!
//! These builders are separate from `SourceMesh::biome_prop` and
//! `SourceMesh::canopy_forest` so Studio and render goldens remain unchanged
//! while campaign stages gain seeded, faceted, grounded scenery geometry.

use std::f32::consts::{PI, TAU};

use crate::cluster::{BiomePropKind, SourceMesh};
use crate::quant::{add3, cross3, dot3, len_sq3, normalize3_or, scale3, sub3};

/// Seeded scenery mesh archetypes used by campaign biomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneryPropKind {
    /// Layered snow-dusted conifer with root flare, subtle trunk curve, and fluted drooping boughs.
    AlpineConifer,
    /// Angular faceted alpine granite boulder cluster with snow-capped top facets.
    AlpineBoulder,
    /// Tall redwood with fluted root flare, tapered slightly bent trunk, woody limbs, and irregular branch tiers.
    RedwoodTall,
    /// Younger slender redwood/conifer with fuller low-to-mid branching.
    RedwoodYoung,
    /// Multi-frond arching forest fern cluster (non-colliding ground cover).
    ForestFern,
    /// Weathered, moss-topped fallen redwood log with broken ends (non-colliding ground cover).
    FallenLog,
    /// Interlocking hexagonal basalt column cluster with fractured, angled tops.
    BasaltCluster,
    /// Craggy vesicular volcanic scoria rock cluster (non-colliding ground cover).
    VolcanicScoria,
    /// Fractured multi-plate cracked basalt/lava slab (non-colliding ground cover).
    VolcanicSlab,
}

impl SceneryPropKind {
    /// All supported scenery prop archetypes.
    pub const ALL: [Self; 9] = [
        Self::AlpineConifer,
        Self::AlpineBoulder,
        Self::RedwoodTall,
        Self::RedwoodYoung,
        Self::ForestFern,
        Self::FallenLog,
        Self::BasaltCluster,
        Self::VolcanicScoria,
        Self::VolcanicSlab,
    ];
}

impl SourceMesh {
    /// Generates a deterministic, seeded biome scenery mesh with finite unit outward normals,
    /// positive outward winding, and vertex colors tailored to the archetype.
    pub fn scenery_prop(kind: SceneryPropKind, seed: u64) -> Self {
        let salt = match kind {
            SceneryPropKind::AlpineConifer => 0xA11E_C041_F301_0001,
            SceneryPropKind::AlpineBoulder => 0xA11E_B001_D302_0002,
            SceneryPropKind::RedwoodTall => 0xF0E5_7A11_7303_0003,
            SceneryPropKind::RedwoodYoung => 0xF0E5_7009_7304_0004,
            SceneryPropKind::ForestFern => 0xF0E5_FE44_7305_0005,
            SceneryPropKind::FallenLog => 0xF0E5_1065_7306_0006,
            SceneryPropKind::BasaltCluster => 0xB45A_17C1_5707_0007,
            SceneryPropKind::VolcanicScoria => 0xB45A_5C04_1A08_0008,
            SceneryPropKind::VolcanicSlab => 0xB45A_51AB_5709_0009,
        };
        let mut rng = SplitMix64::new(seed ^ salt);
        let mut b = MeshBuilder::new();

        match kind {
            SceneryPropKind::AlpineConifer => build_alpine_conifer(&mut b, &mut rng),
            SceneryPropKind::AlpineBoulder => build_alpine_boulder(&mut b, &mut rng),
            SceneryPropKind::RedwoodTall => build_redwood_tall(&mut b, &mut rng),
            SceneryPropKind::RedwoodYoung => build_redwood_young(&mut b, &mut rng),
            SceneryPropKind::ForestFern => build_forest_fern(&mut b, &mut rng),
            SceneryPropKind::FallenLog => build_fallen_log(&mut b, &mut rng),
            SceneryPropKind::BasaltCluster => build_basalt_cluster(&mut b, &mut rng),
            SceneryPropKind::VolcanicScoria => build_volcanic_scoria(&mut b, &mut rng),
            SceneryPropKind::VolcanicSlab => build_volcanic_slab(&mut b, &mut rng),
        }

        b.finish(false)
    }

    /// Generates the primary colliding campaign prop mesh corresponding to a `BiomePropKind`.
    pub fn scenery_prop_for_biome(kind: BiomePropKind, seed: u64) -> Self {
        let scenery_kind = match kind {
            BiomePropKind::AlpinePine => SceneryPropKind::AlpineConifer,
            BiomePropKind::RedwoodTrunkCanopy => SceneryPropKind::RedwoodTall,
            BiomePropKind::BasaltPillar => SceneryPropKind::BasaltCluster,
        };
        Self::scenery_prop(scenery_kind, seed)
    }
}

/// Local deterministic SplitMix64 PRNG (avoids adding crate dependencies).
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 * (1.0 / ((1u64 << 24) as f32))
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        (a[0] + (b[0] - a[0]) * t).clamp(0.0, 1.0),
        (a[1] + (b[1] - a[1]) * t).clamp(0.0, 1.0),
        (a[2] + (b[2] - a[2]) * t).clamp(0.0, 1.0),
    ]
}

#[inline]
fn tint_rgb(c: [f32; 3], factor: [f32; 3]) -> [f32; 3] {
    [
        (c[0] * factor[0]).clamp(0.0, 1.0),
        (c[1] * factor[1]).clamp(0.0, 1.0),
        (c[2] * factor[2]).clamp(0.0, 1.0),
    ]
}

#[inline]
fn scale_rgb(c: [f32; 3], s: f32) -> [f32; 3] {
    [
        (c[0] * s).clamp(0.0, 1.0),
        (c[1] * s).clamp(0.0, 1.0),
        (c[2] * s).clamp(0.0, 1.0),
    ]
}

struct MeshBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    colors: Vec<[f32; 3]>,
    indices: Vec<[u32; 3]>,
}

impl MeshBuilder {
    fn new() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            colors: Vec::new(),
            indices: Vec::new(),
        }
    }

    /// Emits a flat-shaded triangle with its exact outward geometric normal.
    /// Degenerate triangles (near-zero area) are skipped.
    fn add_faceted_tri(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        c0: [f32; 3],
        c1: [f32; 3],
        c2: [f32; 3],
    ) {
        let raw_n = cross3(sub3(p1, p0), sub3(p2, p0));
        let area2_sq = len_sq3(raw_n);
        if area2_sq <= 1e-12 || !area2_sq.is_finite() {
            return;
        }
        let n = scale3(raw_n, 1.0 / area2_sq.sqrt());
        let base = self.positions.len() as u32;
        self.positions.extend_from_slice(&[p0, p1, p2]);
        self.normals.extend_from_slice(&[n, n, n]);
        self.colors.extend_from_slice(&[c0, c1, c2]);
        self.indices.push([base, base + 1, base + 2]);
    }

    /// Emits a flat-shaded quad split into two triangles (`[p0, p1, p2]` and `[p0, p2, p3]`).
    #[allow(clippy::too_many_arguments)]
    fn add_faceted_quad(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        p3: [f32; 3],
        c0: [f32; 3],
        c1: [f32; 3],
        c2: [f32; 3],
        c3: [f32; 3],
    ) {
        self.add_faceted_tri(p0, p1, p2, c0, c1, c2);
        self.add_faceted_tri(p0, p2, p3, c0, c2, c3);
    }

    /// Emits a closed multi-ring tube with smooth side normals and crisp hard-edged end caps.
    ///
    /// Each ring is a slice of `(position, color)` vertices ordered CCW around the spine tangent
    /// (such that `[r0[i], r0[i+1], r1[i+1]]` faces outward).
    fn add_smooth_tube(
        &mut self,
        rings: &[Vec<([f32; 3], [f32; 3])>],
        bot_center: ([f32; 3], [f32; 3]),
        top_center: ([f32; 3], [f32; 3]),
    ) {
        if rings.len() < 2 {
            return;
        }
        let sides = rings[0].len();
        if sides < 3 {
            return;
        }
        let ring_count = rings.len();
        let base = self.positions.len();
        let total_side_verts = ring_count * sides;

        self.positions.reserve(total_side_verts);
        self.normals.reserve(total_side_verts);
        self.colors.reserve(total_side_verts);

        for ring in rings {
            for &(pos, col) in ring {
                self.positions.push(pos);
                self.normals.push([0.0; 3]);
                self.colors.push(col);
            }
        }

        for r in 0..(ring_count - 1) {
            let r0 = base + r * sides;
            let r1 = base + (r + 1) * sides;
            for i in 0..sides {
                let next = (i + 1) % sides;
                let a = (r0 + i) as u32;
                let b = (r0 + next) as u32;
                let c = (r1 + next) as u32;
                let d = (r1 + i) as u32;
                self.push_smooth_tri(a, b, c);
                self.push_smooth_tri(a, c, d);
            }
        }

        // Normalize accumulated side normals; fall back to radial direction from ring center.
        for (r, ring) in rings.iter().enumerate() {
            let mut center = [0.0_f32; 3];
            for &(p, _) in ring {
                center = add3(center, p);
            }
            center = scale3(center, 1.0 / sides as f32);
            for i in 0..sides {
                let vi = base + r * sides + i;
                let fallback = normalize3_or(sub3(self.positions[vi], center), [0.0, 1.0, 0.0]);
                self.normals[vi] = normalize3_or(self.normals[vi], fallback);
            }
        }

        // Crisp flat-shaded bottom cap (-T) and top cap (+T).
        let first = &rings[0];
        let last = &rings[ring_count - 1];
        for i in 0..sides {
            let next = (i + 1) % sides;
            self.add_faceted_tri(
                bot_center.0,
                first[next].0,
                first[i].0,
                bot_center.1,
                first[next].1,
                first[i].1,
            );
            self.add_faceted_tri(
                top_center.0,
                last[i].0,
                last[next].0,
                top_center.1,
                last[i].1,
                last[next].1,
            );
        }
    }

    fn push_smooth_tri(&mut self, a: u32, b: u32, c: u32) {
        let pa = self.positions[a as usize];
        let pb = self.positions[b as usize];
        let pc = self.positions[c as usize];
        let raw_n = cross3(sub3(pb, pa), sub3(pc, pa));
        let area2_sq = len_sq3(raw_n);
        if area2_sq <= 1e-12 || !area2_sq.is_finite() {
            return;
        }
        self.indices.push([a, b, c]);
        for vi in [a as usize, b as usize, c as usize] {
            self.normals[vi] = add3(self.normals[vi], raw_n);
        }
    }

    /// Emits a closed star-lobed bough tier with crisp faceted upper surface and dark underside.
    #[allow(clippy::too_many_arguments)]
    fn add_bough_tier(
        &mut self,
        center: [f32; 3],
        tilt: [f32; 2],
        lobes: usize,
        r_outer: f32,
        notch_ratio: f32,
        tier_h: f32,
        droop: f32,
        phase: f32,
        snow_amount: f32,
        snow_dir: [f32; 2],
        needle_dark: [f32; 3],
        needle_mid: [f32; 3],
        needle_light: [f32; 3],
        snow_col: [f32; 3],
        rng: &mut SplitMix64,
    ) {
        let sides = (lobes.max(4)) * 2;
        let tilt_y = |dx: f32, dz: f32| dx * tilt[0] + dz * tilt[1];

        let apex = [center[0], center[1] + tier_h, center[2]];
        let bot_hub = [center[0], center[1] - droop * 0.25, center[2]];

        let mut mid_pts = Vec::with_capacity(sides);
        let mut rim_pts = Vec::with_capacity(sides);
        let mut mid_cols = Vec::with_capacity(sides);
        let mut rim_cols = Vec::with_capacity(sides);
        let mut under_cols = Vec::with_capacity(sides);

        for i in 0..sides {
            let is_tip = i % 2 == 0;
            let theta = phase + (i as f32 / sides as f32) * TAU;
            let (st, ct) = theta.sin_cos();
            let dir_x = ct;
            let dir_z = -st;

            let jitter = rng.range(0.88, 1.13);
            let r_rim = r_outer
                * if is_tip {
                    jitter
                } else {
                    notch_ratio * rng.range(0.90, 1.08)
                };
            let r_mid = r_rim * if is_tip { 0.56 } else { 0.52 };

            let dx_rim = r_rim * dir_x;
            let dz_rim = r_rim * dir_z;
            let dx_mid = r_mid * dir_x;
            let dz_mid = r_mid * dir_z;

            let local_droop = if is_tip {
                droop * rng.range(0.85, 1.18)
            } else {
                droop * 0.22
            };
            let rim_p = [
                center[0] + dx_rim,
                center[1] - local_droop + tilt_y(dx_rim, dz_rim),
                center[2] + dz_rim,
            ];
            let mid_p = [
                center[0] + dx_mid,
                center[1] + tier_h * if is_tip { 0.44 } else { 0.50 } + tilt_y(dx_mid, dz_mid),
                center[2] + dz_mid,
            ];
            mid_pts.push(mid_p);
            rim_pts.push(rim_p);

            // Directional snow weighting + lighter outer tips vs deeper sheltered notches.
            let wind_bias = 0.5 + 0.5 * (dir_x * snow_dir[0] + dir_z * snow_dir[1]);
            let base_green = if is_tip {
                lerp_rgb(needle_mid, needle_light, rng.range(0.25, 0.85))
            } else {
                lerp_rgb(needle_dark, needle_mid, rng.range(0.15, 0.55))
            };
            let tip_snow =
                (snow_amount * (0.55 + 0.45 * wind_bias) * if is_tip { 1.0 } else { 0.45 })
                    .clamp(0.0, 0.92);
            let mid_snow =
                (snow_amount * (0.68 + 0.32 * wind_bias) * if is_tip { 0.95 } else { 0.60 })
                    .clamp(0.0, 0.95);

            mid_cols.push(lerp_rgb(base_green, snow_col, mid_snow));
            rim_cols.push(lerp_rgb(base_green, snow_col, tip_snow));
            under_cols.push(lerp_rgb(
                needle_dark,
                needle_mid,
                if is_tip { 0.22 } else { 0.06 },
            ));
        }

        let apex_col = lerp_rgb(
            needle_light,
            snow_col,
            (snow_amount * 1.05).clamp(0.0, 0.96),
        );
        let under_hub_col = scale_rgb(needle_dark, 0.72);

        for i in 0..sides {
            let next = (i + 1) % sides;
            // Upper crown cone (apex -> mid ring)
            self.add_faceted_tri(
                apex,
                mid_pts[i],
                mid_pts[next],
                apex_col,
                mid_cols[i],
                mid_cols[next],
            );
            // Upper bough skirt (mid ring -> outer lobed rim)
            self.add_faceted_quad(
                mid_pts[i],
                rim_pts[i],
                rim_pts[next],
                mid_pts[next],
                mid_cols[i],
                rim_cols[i],
                rim_cols[next],
                mid_cols[next],
            );
            // Dark shadowed underside (bot_hub -> rim_next -> rim_i)
            self.add_faceted_tri(
                bot_hub,
                rim_pts[next],
                rim_pts[i],
                under_hub_col,
                under_cols[next],
                under_cols[i],
            );
        }
    }

    /// Emits an angular faceted rock derived from a perturbed icosahedron (20 crisp flat faces).
    #[allow(clippy::too_many_arguments)]
    fn add_faceted_rock(
        &mut self,
        center: [f32; 3],
        scale: [f32; 3],
        yaw: f32,
        base_col: [f32; 3],
        ridge_col: [f32; 3],
        cap_col: Option<[f32; 3]>,
        cap_threshold: f32,
        flatten_bottom: f32,
        rng: &mut SplitMix64,
    ) {
        const PHI: f32 = 1.618_034;
        let raw_verts: [[f32; 3]; 12] = [
            [-1.0, PHI, 0.0],
            [1.0, PHI, 0.0],
            [-1.0, -PHI, 0.0],
            [1.0, -PHI, 0.0],
            [0.0, -1.0, PHI],
            [0.0, 1.0, PHI],
            [0.0, -1.0, -PHI],
            [0.0, 1.0, -PHI],
            [PHI, 0.0, -1.0],
            [PHI, 0.0, 1.0],
            [-PHI, 0.0, -1.0],
            [-PHI, 0.0, 1.0],
        ];
        const FACES: [[usize; 3]; 20] = [
            [0, 11, 5],
            [0, 5, 1],
            [0, 1, 7],
            [0, 7, 10],
            [0, 10, 11],
            [1, 5, 9],
            [5, 11, 4],
            [11, 10, 2],
            [10, 7, 6],
            [7, 1, 8],
            [3, 9, 4],
            [3, 4, 2],
            [3, 2, 6],
            [3, 6, 8],
            [3, 8, 9],
            [4, 9, 5],
            [2, 4, 11],
            [6, 2, 10],
            [8, 6, 7],
            [9, 8, 1],
        ];

        let (sy, cy) = yaw.sin_cos();
        let shear_x = rng.range(-0.18, 0.18);
        let shear_z = rng.range(-0.18, 0.18);

        let mut verts = [[0.0_f32; 3]; 12];
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for (i, &rv) in raw_verts.iter().enumerate() {
            let u = normalize3_or(rv, [0.0, 1.0, 0.0]);
            let r_jit = rng.range(0.76, 1.18);
            let mut lx = u[0] * scale[0] * r_jit;
            let mut ly = u[1] * scale[1] * r_jit;
            let mut lz = u[2] * scale[2] * r_jit;
            if ly < 0.0 {
                ly *= flatten_bottom;
            }
            lx += ly * shear_x;
            lz += ly * shear_z;
            let wx = center[0] + lx * cy - lz * sy;
            let wy = center[1] + ly;
            let wz = center[2] + lx * sy + lz * cy;
            verts[i] = [wx, wy, wz];
            min_y = min_y.min(wy);
            max_y = max_y.max(wy);
        }
        let span_y = (max_y - min_y).max(1e-3);

        for &[ia, ib, ic] in &FACES {
            let pa = verts[ia];
            let mut pb = verts[ib];
            let mut pc = verts[ic];
            let tri_center = scale3(add3(add3(pa, pb), pc), 1.0 / 3.0);
            let mut n = cross3(sub3(pb, pa), sub3(pc, pa));
            // Guarantee outward orientation relative to rock center.
            if dot3(n, sub3(tri_center, center)) < 0.0 {
                std::mem::swap(&mut pb, &mut pc);
                n = scale3(n, -1.0);
            }
            let unit_n = normalize3_or(n, [0.0, 1.0, 0.0]);
            let face_var = rng.range(0.88, 1.12);
            let face_mix = ((unit_n[1] * 0.5 + 0.5) * rng.range(0.65, 1.0)).clamp(0.0, 1.0);
            let rock_c = scale_rgb(lerp_rgb(base_col, ridge_col, face_mix), face_var);

            let vert_col = |p: [f32; 3]| -> [f32; 3] {
                let h_frac = ((p[1] - min_y) / span_y).clamp(0.0, 1.0);
                // Contact darkening toward the grounded underside.
                let ao = 0.64 + 0.36 * (h_frac * 2.4).clamp(0.0, 1.0);
                let mut c = scale_rgb(rock_c, ao);
                if let Some(cap) = cap_col
                    && unit_n[1] > cap_threshold
                    && h_frac > 0.42
                {
                    let cap_w = ((unit_n[1] - cap_threshold) / (1.0 - cap_threshold).max(0.1))
                        * ((h_frac - 0.38) / 0.45).clamp(0.0, 1.0);
                    c = lerp_rgb(c, cap, (cap_w * 1.15).clamp(0.0, 0.96));
                }
                c
            };
            self.add_faceted_tri(pa, pb, pc, vert_col(pa), vert_col(pb), vert_col(pc));
        }
    }

    fn finish(self, is_foliage: bool) -> SourceMesh {
        SourceMesh {
            positions: self.positions,
            normals: self.normals,
            colors: self.colors,
            indices: self.indices,
            is_foliage,
        }
    }
}

/// Computes a right-handed orthonormal frame `(u, v, t)` where `u x v == t`.
fn orthonormal_frame(
    tangent: [f32; 3],
    prev_u: Option<[f32; 3]>,
) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let t = normalize3_or(tangent, [0.0, 1.0, 0.0]);
    let u = if let Some(pu) = prev_u {
        let proj = sub3(pu, scale3(t, dot3(pu, t)));
        if len_sq3(proj) > 1e-8 {
            normalize3_or(proj, [1.0, 0.0, 0.0])
        } else {
            default_perp(t)
        }
    } else {
        default_perp(t)
    };
    // Because u is unit and perpendicular to t, v = t x u gives u x v = t.
    let v = normalize3_or(cross3(t, u), [0.0, 0.0, -1.0]);
    (u, v, t)
}

fn default_perp(t: [f32; 3]) -> [f32; 3] {
    let ref_axis = if t[0].abs() < 0.85 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    normalize3_or(
        sub3(ref_axis, scale3(t, dot3(ref_axis, t))),
        [0.0, 0.0, 1.0],
    )
}

/// Builds a curved, fluted woody trunk/limb tube along a list of spine samples.
#[allow(clippy::too_many_arguments)]
fn build_fluted_tube(
    b: &mut MeshBuilder,
    spine: &[[f32; 3]],
    radii: &[f32],
    flute_amps: &[f32],
    flute_count: f32,
    flute_phase: f32,
    sides: usize,
    bark_dark: [f32; 3],
    bark_light: [f32; 3],
    base_tint: [f32; 3],
    end_heartwood: Option<[f32; 3]>,
) {
    let n = spine.len();
    if n < 2 || radii.len() != n || flute_amps.len() != n {
        return;
    }
    let mut rings = Vec::with_capacity(n);
    let mut prev_u: Option<[f32; 3]> = None;

    for k in 0..n {
        let tangent = if k == 0 {
            sub3(spine[1], spine[0])
        } else if k + 1 == n {
            sub3(spine[n - 1], spine[n - 2])
        } else {
            sub3(spine[k + 1], spine[k - 1])
        };
        let (u, v, _) = orthonormal_frame(tangent, prev_u);
        prev_u = Some(u);

        let h_frac = k as f32 / (n - 1) as f32;
        let r_base = radii[k].max(0.015);
        let amp = flute_amps[k];
        let mut ring = Vec::with_capacity(sides);
        for i in 0..sides {
            let theta = (i as f32 / sides as f32) * TAU;
            let (st, ct) = theta.sin_cos();
            let flute = (theta * flute_count + flute_phase).cos();
            let r = (r_base * (1.0 + amp * flute)).max(0.012);
            let radial = add3(scale3(u, ct), scale3(v, st));
            let pos = add3(spine[k], scale3(radial, r));
            let ridge_t = 0.5 + 0.5 * flute;
            let bark = lerp_rgb(bark_dark, bark_light, ridge_t * 0.8 + 0.1);
            let base_blend = (1.0 - h_frac * 3.8).clamp(0.0, 1.0);
            let col = lerp_rgb(bark, base_tint, base_blend * 0.58);
            ring.push((pos, col));
        }
        rings.push(ring);
    }

    let cap_col = end_heartwood.unwrap_or(bark_dark);
    b.add_smooth_tube(&rings, (spine[0], cap_col), (spine[n - 1], cap_col));
}

fn build_alpine_conifer(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let variant = (rng.next_u64() % 3) as usize;
    let (total_h, base_canopy_r, tier_count, lean_max) = match variant {
        // Tall slender alpine spruce
        0 => (rng.range(6.8, 8.6), rng.range(1.48, 1.80), 6usize, 0.30_f32),
        // Broad snow-laden alpine fir
        1 => (rng.range(6.0, 7.6), rng.range(1.68, 1.96), 5usize, 0.28_f32),
        // Wind-sculpted gnarled ridge pine
        _ => (rng.range(5.8, 7.2), rng.range(1.58, 1.88), 5usize, 0.50_f32),
    };

    let lean_ang = rng.range(0.0, TAU);
    let lean_mag = rng.range(0.08, lean_max);
    let (lean_x, lean_z) = (lean_mag * lean_ang.cos(), lean_mag * lean_ang.sin());
    let snow_ang = rng.range(0.0, TAU);
    let snow_dir = [snow_ang.cos(), snow_ang.sin()];
    let snow_heaviness = rng.range(0.62, 0.90);

    // Subtle color tint variation per seed
    let tint = [
        rng.range(0.90, 1.12),
        rng.range(0.92, 1.12),
        rng.range(0.90, 1.12),
    ];
    let bark_dark = tint_rgb([0.19, 0.13, 0.09], tint);
    let bark_light = tint_rgb([0.33, 0.22, 0.15], tint);
    let root_moss = [0.15, 0.14, 0.13];

    let trunk_top_y = total_h * 0.80;
    let r_chest = rng.range(0.30, 0.38);
    let spine_fracs = [-0.06_f32, 0.02, 0.24, 0.56, 1.0];
    let mut spine = Vec::with_capacity(spine_fracs.len());
    for &t in &spine_fracs {
        let u = t.max(0.0);
        let bend = u * u;
        spine.push([lean_x * bend, t * trunk_top_y, lean_z * bend]);
    }
    let radii = [
        r_chest * 1.55,
        r_chest * 1.32,
        r_chest * 0.96,
        r_chest * 0.58,
        0.06,
    ];
    let flute_amps = [0.24, 0.18, 0.07, 0.04, 0.0];
    let flute_phase = rng.range(0.0, TAU);
    build_fluted_tube(
        b,
        &spine,
        &radii,
        &flute_amps,
        5.0,
        flute_phase,
        8,
        bark_dark,
        bark_light,
        root_moss,
        None,
    );

    let needle_dark = tint_rgb([0.04, 0.14, 0.08], tint);
    let needle_mid = tint_rgb([0.09, 0.26, 0.14], tint);
    let needle_light = tint_rgb([0.16, 0.36, 0.20], tint);
    let snow_col = [0.89, 0.94, 0.99];

    let start_y = total_h * rng.range(0.15, 0.20);
    let end_y = total_h * 0.86;
    let base_phase = rng.range(0.0, TAU);
    for t in 0..tier_count {
        let frac = t as f32 / (tier_count.saturating_sub(1).max(1)) as f32;
        let y = start_y + (end_y - start_y) * frac;
        let u = (y / trunk_top_y).clamp(0.0, 1.25);
        let bend = u * u;
        let jitter_x = rng.range(-0.08, 0.08) * (1.0 - frac * 0.5);
        let jitter_z = rng.range(-0.08, 0.08) * (1.0 - frac * 0.5);
        let center = [lean_x * bend + jitter_x, y, lean_z * bend + jitter_z];

        // Concave organic taper with fuller lower boughs and crisp upper crown.
        let r_outer = base_canopy_r * (1.0 - 0.74 * frac.powf(0.88)) * rng.range(0.92, 1.08);
        let tier_h = total_h * (0.24 - 0.08 * frac) * rng.range(0.92, 1.10);
        let droop = (0.30 - 0.16 * frac) * (r_outer / 1.8).clamp(0.5, 1.2);
        let lobes = if t < 2 { 6 } else { 5 };
        let tier_snow = (snow_heaviness * (0.58 + 0.42 * frac)).clamp(0.35, 0.95);
        let tilt = [
            lean_x * 0.06 + rng.range(-0.04, 0.04),
            lean_z * 0.06 + rng.range(-0.04, 0.04),
        ];
        b.add_bough_tier(
            center,
            tilt,
            lobes,
            r_outer,
            rng.range(0.56, 0.66),
            tier_h,
            droop,
            base_phase + t as f32 * 0.91,
            tier_snow,
            snow_dir,
            needle_dark,
            needle_mid,
            needle_light,
            snow_col,
            rng,
        );
    }

    // Crisp snowy crown spire tip at the top.
    let top_u = (end_y / trunk_top_y).clamp(0.0, 1.3);
    let top_center = [
        lean_x * top_u * top_u,
        end_y + total_h * 0.03,
        lean_z * top_u * top_u,
    ];
    b.add_bough_tier(
        top_center,
        [0.0, 0.0],
        4,
        base_canopy_r * 0.24,
        0.65,
        total_h * 0.16,
        0.05,
        base_phase + 2.3,
        (snow_heaviness + 0.12).clamp(0.65, 0.98),
        snow_dir,
        needle_dark,
        needle_mid,
        needle_light,
        snow_col,
        rng,
    );
}

fn build_alpine_boulder(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let tint = [
        rng.range(0.88, 1.10),
        rng.range(0.90, 1.10),
        rng.range(0.92, 1.12),
    ];
    let rock_dark = tint_rgb([0.27, 0.30, 0.36], tint);
    let rock_light = tint_rgb([0.46, 0.50, 0.56], tint);
    let snow_cap = [0.90, 0.95, 1.0];

    let sx = rng.range(0.68, 1.25);
    let sy = rng.range(0.52, 0.95);
    let sz = rng.range(0.62, 1.18);
    let yaw = rng.range(0.0, TAU);
    b.add_faceted_rock(
        [0.0, sy * 0.36, 0.0],
        [sx, sy, sz],
        yaw,
        rock_dark,
        rock_light,
        Some(snow_cap),
        0.48,
        0.52,
        rng,
    );

    // 65% of boulders get an interlocking secondary companion rock for natural talus grouping.
    let sub_count = if rng.next_f32() < 0.65 { 1 } else { 0 };
    for s in 0..sub_count {
        let ang = yaw + rng.range(1.0, 5.2) + s as f32 * 2.1;
        let dist = sx.max(sz) * rng.range(0.58, 0.85);
        let sub_sx = sx * rng.range(0.42, 0.68);
        let sub_sy = sy * rng.range(0.38, 0.65);
        let sub_sz = sz * rng.range(0.42, 0.68);
        b.add_faceted_rock(
            [dist * ang.cos(), sub_sy * 0.28, dist * ang.sin()],
            [sub_sx, sub_sy, sub_sz],
            rng.range(0.0, TAU),
            scale_rgb(rock_dark, 0.92),
            rock_light,
            Some(snow_cap),
            0.52,
            0.50,
            rng,
        );
    }
}

fn build_redwood_tall(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let total_h = rng.range(13.8, 17.6);
    let trunk_h = total_h * 0.90;
    // Matches `prop_dimensions(RedwoodTrunkCanopy) = (1.20, 12.5)` at player chest height.
    let chest_r = rng.range(1.00, 1.14);

    let lean_ang = rng.range(0.0, TAU);
    let lean_mag = rng.range(0.42, 1.05);
    let (lean_x, lean_z) = (lean_mag * lean_ang.cos(), lean_mag * lean_ang.sin());
    let sway_x = rng.range(-0.28, 0.28);
    let sway_z = rng.range(-0.28, 0.28);

    let trunk_at = |t: f32| -> [f32; 3] {
        let u = t.max(0.0);
        // Keep base centered near (0, 0) for collider alignment; introduce graceful curve higher up.
        let bend = u * u;
        let s_curve = (u * PI).sin() * u;
        [
            lean_x * bend + sway_x * s_curve,
            t * trunk_h,
            lean_z * bend + sway_z * s_curve,
        ]
    };

    let bark_tint = [
        rng.range(0.88, 1.14),
        rng.range(0.86, 1.10),
        rng.range(0.84, 1.08),
    ];
    let bark_dark = tint_rgb([0.23, 0.10, 0.06], bark_tint);
    let bark_light = tint_rgb([0.46, 0.21, 0.11], bark_tint);
    let root_moss = [0.15, 0.20, 0.08];

    let spine_ts = [-0.045_f32, 0.0, 0.075, 0.16, 0.34, 0.56, 0.78, 1.0];
    let spine: Vec<[f32; 3]> = spine_ts.iter().map(|&t| trunk_at(t)).collect();
    let radii = [
        chest_r * 1.38,
        chest_r * 1.24,
        chest_r * 1.06,
        chest_r * 0.96,
        chest_r * 0.78,
        chest_r * 0.58,
        chest_r * 0.38,
        chest_r * 0.16,
    ];
    // Strong organic root buttress flare at ground level, fading into textured vertical bark ridges.
    let flute_amps = [0.24, 0.22, 0.14, 0.07, 0.05, 0.04, 0.03, 0.0];
    let flutes = if rng.next_f32() < 0.5 { 6.0 } else { 7.0 };
    let flute_phase = rng.range(0.0, TAU);

    build_fluted_tube(
        b,
        &spine,
        &radii,
        &flute_amps,
        flutes,
        flute_phase,
        12,
        bark_dark,
        bark_light,
        root_moss,
        None,
    );

    let leaf_tint = [
        rng.range(0.86, 1.15),
        rng.range(0.90, 1.12),
        rng.range(0.84, 1.12),
    ];
    let needle_dark = tint_rgb([0.045, 0.14, 0.06], leaf_tint);
    let needle_mid = tint_rgb([0.11, 0.30, 0.10], leaf_tint);
    let needle_light = tint_rgb([0.22, 0.46, 0.14], leaf_tint);
    let sunlit_tip = tint_rgb([0.28, 0.52, 0.16], leaf_tint);

    // Lower-to-upper woody branch limbs + irregular overlapping bough pads.
    let limb_count = 4usize;
    let base_az = rng.range(0.0, TAU);
    for l in 0..limb_count {
        let lf = l as f32 / (limb_count - 1) as f32;
        let t_trunk = 0.33 + lf * 0.36 + rng.range(-0.03, 0.03);
        let attach = trunk_at(t_trunk);
        let az = base_az + l as f32 * 2.35 + rng.range(-0.35, 0.35);
        let (sa, ca) = az.sin_cos();
        let len = rng.range(2.0, 2.9) * (1.05 - 0.28 * lf);
        let limb_r0 = chest_r * (0.20 - 0.05 * lf);

        let mid = [
            attach[0] + ca * len * 0.55,
            attach[1] - 0.18 + rng.range(-0.12, 0.16),
            attach[2] + sa * len * 0.55,
        ];
        let tip = [
            attach[0] + ca * len,
            attach[1] + 0.12 + rng.range(-0.18, 0.25),
            attach[2] + sa * len,
        ];
        build_fluted_tube(
            b,
            &[attach, mid, tip],
            &[limb_r0, limb_r0 * 0.62, limb_r0 * 0.24],
            &[0.0, 0.0, 0.0],
            3.0,
            0.0,
            5,
            bark_dark,
            bark_light,
            bark_dark,
            None,
        );

        // Asymmetric foliage spray perched on the branch limb.
        let pad_center = [
            attach[0] + ca * len * 0.72,
            tip[1] - 0.15,
            attach[2] + sa * len * 0.72,
        ];
        let pad_r = rng.range(1.65, 2.35) * (1.05 - 0.22 * lf);
        b.add_bough_tier(
            pad_center,
            [ca * 0.08, sa * 0.08],
            5,
            pad_r,
            rng.range(0.54, 0.68),
            rng.range(1.25, 1.85),
            rng.range(0.18, 0.34),
            az + 0.4,
            0.0,
            [0.0, 1.0],
            needle_dark,
            needle_mid,
            needle_light,
            sunlit_tip,
            rng,
        );
    }

    // Irregular main upper crown tiers wrapped around the curving upper trunk.
    let crown_tiers = 4usize;
    for t in 0..crown_tiers {
        let frac = t as f32 / (crown_tiers - 1) as f32;
        let t_trunk = 0.52 + frac * 0.44;
        let base_c = trunk_at(t_trunk);
        let ox = rng.range(-0.45, 0.45) * (1.0 - 0.5 * frac);
        let oz = rng.range(-0.45, 0.45) * (1.0 - 0.5 * frac);
        let r_outer = rng.range(2.6, 3.35) * (1.0 - 0.56 * frac);
        let tier_h = total_h * (0.19 - 0.05 * frac);
        let droop = rng.range(0.22, 0.40) * (1.0 - 0.4 * frac);
        b.add_bough_tier(
            [base_c[0] + ox, base_c[1], base_c[2] + oz],
            [rng.range(-0.08, 0.08), rng.range(-0.08, 0.08)],
            if t < 2 { 6 } else { 5 },
            r_outer,
            rng.range(0.55, 0.68),
            tier_h,
            droop,
            base_az + t as f32 * 1.37,
            0.0,
            [0.0, 1.0],
            needle_dark,
            needle_mid,
            needle_light,
            sunlit_tip,
            rng,
        );
    }
}

fn build_redwood_young(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let total_h = rng.range(5.4, 8.8);
    let trunk_h = total_h * 0.84;
    let base_r = rng.range(0.24, 0.36);

    let lean_ang = rng.range(0.0, TAU);
    let lean_mag = rng.range(0.12, 0.42);
    let (lean_x, lean_z) = (lean_mag * lean_ang.cos(), lean_mag * lean_ang.sin());

    let bark_tint = [
        rng.range(0.90, 1.12),
        rng.range(0.88, 1.10),
        rng.range(0.85, 1.08),
    ];
    let bark_dark = tint_rgb([0.25, 0.13, 0.07], bark_tint);
    let bark_light = tint_rgb([0.44, 0.22, 0.12], bark_tint);
    let root_moss = [0.14, 0.22, 0.08];

    let spine_ts = [-0.06_f32, 0.04, 0.30, 0.64, 1.0];
    let spine: Vec<[f32; 3]> = spine_ts
        .iter()
        .map(|&t| {
            let u = t.max(0.0);
            [lean_x * u * u, t * trunk_h, lean_z * u * u]
        })
        .collect();
    let radii = [
        base_r * 1.42,
        base_r * 1.15,
        base_r * 0.85,
        base_r * 0.50,
        0.05,
    ];
    build_fluted_tube(
        b,
        &spine,
        &radii,
        &[0.18, 0.12, 0.05, 0.02, 0.0],
        5.0,
        rng.range(0.0, TAU),
        7,
        bark_dark,
        bark_light,
        root_moss,
        None,
    );

    let leaf_tint = [
        rng.range(0.90, 1.14),
        rng.range(0.94, 1.16),
        rng.range(0.86, 1.10),
    ];
    let needle_dark = tint_rgb([0.06, 0.19, 0.07], leaf_tint);
    let needle_mid = tint_rgb([0.14, 0.38, 0.12], leaf_tint);
    let needle_light = tint_rgb([0.25, 0.54, 0.16], leaf_tint);

    let tiers = 5usize;
    let start_y = total_h * 0.18;
    let end_y = total_h * 0.86;
    let max_r = rng.range(1.45, 2.05);
    let base_phase = rng.range(0.0, TAU);
    for t in 0..tiers {
        let frac = t as f32 / (tiers - 1) as f32;
        let y = start_y + (end_y - start_y) * frac;
        let u = (y / trunk_h).clamp(0.0, 1.2);
        let center = [
            lean_x * u * u + rng.range(-0.08, 0.08),
            y,
            lean_z * u * u + rng.range(-0.08, 0.08),
        ];
        let r_outer = max_r * (1.0 - 0.72 * frac.powf(0.9)) * rng.range(0.90, 1.10);
        let tier_h = total_h * (0.24 - 0.07 * frac);
        b.add_bough_tier(
            center,
            [rng.range(-0.05, 0.05), rng.range(-0.05, 0.05)],
            5,
            r_outer,
            rng.range(0.52, 0.64),
            tier_h,
            0.22 * (1.0 - 0.5 * frac),
            base_phase + t as f32 * 1.15,
            0.0,
            [0.0, 1.0],
            needle_dark,
            needle_mid,
            needle_light,
            needle_light,
            rng,
        );
    }
}

fn build_forest_fern(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let tint = [
        rng.range(0.84, 1.16),
        rng.range(0.88, 1.12),
        rng.range(0.80, 1.12),
    ];
    let stem_col = tint_rgb([0.07, 0.19, 0.06], tint);
    let mid_col = tint_rgb([0.16, 0.44, 0.11], tint);
    let tip_col = tint_rgb([0.30, 0.58, 0.15], tint);
    let under_col = tint_rgb([0.05, 0.15, 0.05], tint);

    let frond_count = 5 + (rng.next_u64() % 3) as usize; // 5..=7 fronds
    let base_az = rng.range(0.0, TAU);

    for f in 0..frond_count {
        let az = base_az + (f as f32 / frond_count as f32) * TAU + rng.range(-0.22, 0.22);
        let (sa, ca) = az.sin_cos();
        let len = rng.range(0.62, 1.12);
        let peak_h = rng.range(0.32, 0.62);
        let half_w = len * rng.range(0.16, 0.22);
        let keel = 0.032;

        // Right-handed horizontal lateral vector: forward = (ca, 0, sa), right = (-sa, 0, ca).
        let fwd = [ca, 0.0, sa];
        let right = [-sa, 0.0, ca];

        // 4 arching stations along the frond from buried stem to drooping tip.
        let s0 = [ca * 0.04, -0.04, sa * 0.04];
        let s1 = add3(scale3(fwd, len * 0.34), [0.0, peak_h * 0.78, 0.0]);
        let s2 = add3(scale3(fwd, len * 0.70), [0.0, peak_h, 0.0]);
        let s3 = add3(scale3(fwd, len), [0.0, peak_h * 0.56, 0.0]);

        // Cross-section at stations 1 and 2: left edge, right edge, bottom keel.
        let w1 = half_w * 0.92;
        let w2 = half_w * 0.76;
        let l1 = add3(s1, add3(scale3(right, -w1), [0.0, 0.025, 0.0]));
        let r1 = add3(s1, add3(scale3(right, w1), [0.0, 0.025, 0.0]));
        let k1 = [s1[0], s1[1] - keel, s1[2]];

        let l2 = add3(s2, add3(scale3(right, -w2), [0.0, 0.02, 0.0]));
        let r2 = add3(s2, add3(scale3(right, w2), [0.0, 0.02, 0.0]));
        let k2 = [s2[0], s2[1] - keel * 0.85, s2[2]];

        // Verify outward CCW winding (looking down from +Y: s0 -> r1 -> l1 is CCW -> normal +Y!):
        // (r1 - s0) = +fwd + right, (l1 - s0) = +fwd - right;
        // (+fwd + right) x (+fwd - right) = -2 * (fwd x right).
        // With fwd=(1,0,0), right=(0,0,1): fwd x right = (0,-1,0), so -2*(fwd x right) = (0,+2,0) = +Y!
        // Segment 0 -> 1 (base pyramid, closed & outward)
        b.add_faceted_tri(s0, r1, l1, stem_col, mid_col, mid_col);
        b.add_faceted_tri(s0, l1, k1, stem_col, under_col, under_col);
        b.add_faceted_tri(s0, k1, r1, stem_col, under_col, under_col);

        // Segment 1 -> 2 (broad arching blade)
        b.add_faceted_quad(l1, r1, r2, l2, mid_col, mid_col, tip_col, tip_col);
        b.add_faceted_quad(k1, l1, l2, k2, under_col, under_col, under_col, under_col);
        b.add_faceted_quad(r1, k1, k2, r2, under_col, under_col, under_col, under_col);

        // Segment 2 -> 3 (tapered drooping tip)
        b.add_faceted_tri(l2, r2, s3, tip_col, tip_col, tip_col);
        b.add_faceted_tri(k2, l2, s3, under_col, under_col, tip_col);
        b.add_faceted_tri(r2, k2, s3, under_col, under_col, tip_col);
    }
}

fn build_fallen_log(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let length = rng.range(2.3, 3.9);
    let half_l = length * 0.5;
    let r0 = rng.range(0.24, 0.36);
    let r1 = r0 * rng.range(0.72, 0.92);
    let bow_z = rng.range(-0.22, 0.22);

    let tint = [
        rng.range(0.88, 1.12),
        rng.range(0.86, 1.10),
        rng.range(0.84, 1.08),
    ];
    let bark_dark = tint_rgb([0.21, 0.11, 0.07], tint);
    let bark_light = tint_rgb([0.39, 0.19, 0.11], tint);
    let moss_col = tint_rgb([0.13, 0.35, 0.10], tint);
    let heartwood = tint_rgb([0.55, 0.37, 0.21], tint);

    let sides = 8usize;
    let segs = 5usize;
    let flute_phase = rng.range(0.0, TAU);

    let mut spine = Vec::with_capacity(segs);
    for k in 0..segs {
        let u = k as f32 / (segs - 1) as f32;
        let x = -half_l + u * length;
        let z = (u * PI).sin() * bow_z;
        let y = r0 * 0.62 * (1.0 - 0.15 * u);
        spine.push([x, y, z]);
    }

    let mut rings = Vec::with_capacity(segs);
    let mut prev_u: Option<[f32; 3]> = None;
    for k in 0..segs {
        let u_frac = k as f32 / (segs - 1) as f32;
        let tangent = if k == 0 {
            sub3(spine[1], spine[0])
        } else if k + 1 == segs {
            sub3(spine[segs - 1], spine[segs - 2])
        } else {
            sub3(spine[k + 1], spine[k - 1])
        };
        let (u_ax, v_ax, t_ax) = orthonormal_frame(tangent, prev_u);
        prev_u = Some(u_ax);

        let r_base = r0 + (r1 - r0) * u_frac;
        let mut ring = Vec::with_capacity(sides);
        for i in 0..sides {
            let theta = (i as f32 / sides as f32) * TAU;
            let (st, ct) = theta.sin_cos();
            let flute = (theta * 5.0 + flute_phase).cos();
            let r = r_base * (1.0 + 0.08 * flute);
            let radial = add3(scale3(u_ax, ct), scale3(v_ax, st));
            // Splintered uneven broken ends on first and last rings.
            let end_jag = if k == 0 || k + 1 == segs {
                rng.range(-0.12, 0.14)
            } else {
                0.0
            };
            let pos = add3(add3(spine[k], scale3(radial, r)), scale3(t_ax, end_jag));
            let bark = lerp_rgb(bark_dark, bark_light, 0.5 + 0.4 * flute);
            // Lush forest moss collects along the upper surface of the fallen log.
            let moss_w = ((radial[1] - 0.35) / 0.55).clamp(0.0, 1.0) * rng.range(0.55, 1.0);
            let col = lerp_rgb(bark, moss_col, moss_w * 0.85);
            ring.push((pos, col));
        }
        rings.push(ring);
    }

    let bot_c = add3(spine[0], [-0.08, 0.0, 0.0]);
    let top_c = add3(spine[segs - 1], [0.08, 0.0, 0.0]);
    b.add_smooth_tube(&rings, (bot_c, heartwood), (top_c, heartwood));

    // Optional broken stub branch protruding upward/sideways for natural silhouette.
    if rng.next_f32() < 0.72 {
        let stub_u = rng.range(0.28, 0.72);
        let sx = -half_l + stub_u * length;
        let sz = (stub_u * PI).sin() * bow_z;
        let side = if rng.next_f32() < 0.5 { 1.0 } else { -1.0 };
        let base = [sx, r0 * 0.72, sz];
        let tip = [
            sx + rng.range(-0.20, 0.25),
            r0 * 0.72 + rng.range(0.32, 0.58),
            sz + side * rng.range(0.25, 0.48),
        ];
        build_fluted_tube(
            b,
            &[base, tip],
            &[r0 * 0.40, r0 * 0.22],
            &[0.0, 0.0],
            3.0,
            0.0,
            5,
            bark_dark,
            bark_light,
            bark_dark,
            Some(heartwood),
        );
    }
}

fn build_basalt_cluster(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let center_h = rng.range(4.0, 5.6);
    let tint = [
        rng.range(0.88, 1.12),
        rng.range(0.88, 1.10),
        rng.range(0.90, 1.14),
    ];
    let hex_phase = rng.range(0.0, PI / 3.0);

    // Interlocking hexagonal lattice layout matching `prop_dimensions(BasaltPillar) = (1.35, 4.2)`.
    let col_r = rng.range(0.38, 0.43);
    let pitch = col_r * 1.64;
    let mut specs: Vec<(f32, f32, f32, f32, f32)> = Vec::with_capacity(11);

    // Central tall hexagonal spire
    specs.push((0.0, 0.0, col_r * 1.12, center_h, 0.02));

    // Inner hexagonal ring (6 tightly packed columns)
    for i in 0..6 {
        let a = hex_phase + (i as f32) * (TAU / 6.0);
        let dist = pitch * rng.range(0.94, 1.04);
        let h_frac = if i % 2 == 0 {
            rng.range(0.54, 0.84)
        } else {
            rng.range(0.36, 0.68)
        };
        specs.push((
            dist * a.cos(),
            dist * a.sin(),
            col_r * rng.range(0.88, 1.02),
            center_h * h_frac,
            rng.range(0.02, 0.06),
        ));
    }

    // 2..=4 shorter stepped outer columns for natural organ-pipe silhouette
    let outer_n = 2 + (rng.next_u64() % 3) as usize;
    let outer_offset = (rng.next_u64() % 6) as usize;
    for j in 0..outer_n {
        let slot = (outer_offset + j * 2) % 6;
        let a = hex_phase + (slot as f32 + 0.5) * (TAU / 6.0);
        let dist = pitch * rng.range(1.24, 1.38);
        specs.push((
            dist * a.cos(),
            dist * a.sin(),
            col_r * rng.range(0.72, 0.86),
            center_h * rng.range(0.18, 0.42),
            rng.range(0.03, 0.07),
        ));
    }

    let base_ash = tint_rgb([0.26, 0.13, 0.10], tint);
    for (idx, &(ox, oz, rad, h, splay)) in specs.iter().enumerate() {
        let out_dir = normalize3_or([ox, 0.0, oz], [1.0, 0.0, 0.0]);
        let lean_x = out_dir[0] * splay * h;
        let lean_z = out_dir[2] * splay * h;
        let shade = 0.16 + 0.012 * (idx as f32) + rng.range(-0.02, 0.025);
        let shaft_col = tint_rgb([shade, shade * 0.98, shade * 1.12], tint);
        let top_col = tint_rgb([shade + 0.09, shade + 0.08, shade + 0.11], tint);
        let cleave_tilt_x = rng.range(-0.34, 0.34);
        let cleave_tilt_z = rng.range(-0.34, 0.34);

        add_broken_hex_column(
            b,
            [ox, -0.60, oz],
            [lean_x, h, lean_z],
            rad,
            hex_phase + (idx % 2) as f32 * 0.04,
            [cleave_tilt_x, cleave_tilt_z],
            base_ash,
            shaft_col,
            top_col,
            rng,
        );
    }
}

/// Emits a crisp hard-edged hexagonal basalt column with a cleaved, stepped broken top.
#[allow(clippy::too_many_arguments)]
fn add_broken_hex_column(
    b: &mut MeshBuilder,
    base_center: [f32; 3],
    top_offset: [f32; 3],
    radius: f32,
    phase: f32,
    cleave_tilt: [f32; 2],
    base_col: [f32; 3],
    shaft_col: [f32; 3],
    fracture_col: [f32; 3],
    rng: &mut SplitMix64,
) {
    let top_center_raw = add3(base_center, top_offset);
    let mut bot_ring = [[0.0_f32; 3]; 6];
    let mut top_ring = [[0.0_f32; 3]; 6];
    let mut inner_ring = [[0.0_f32; 3]; 6];

    // Pick 2 adjacent vertices to chip slightly lower for an asymmetric broken fracture ledge.
    let chip_idx = (rng.next_u64() % 6) as usize;
    let chip_depth = radius * rng.range(0.18, 0.36);

    for i in 0..6 {
        let theta = phase + (i as f32 / 6.0) * TAU;
        let (st, ct) = theta.sin_cos();
        let dx = radius * ct;
        let dz = -radius * st;
        let taper = 0.96;

        bot_ring[i] = [base_center[0] + dx, base_center[1], base_center[2] + dz];

        let is_chipped = i == chip_idx || i == (chip_idx + 1) % 6;
        let dy_cleave =
            dx * cleave_tilt[0] + dz * cleave_tilt[1] - if is_chipped { chip_depth } else { 0.0 };
        top_ring[i] = [
            top_center_raw[0] + dx * taper,
            top_center_raw[1] + dy_cleave,
            top_center_raw[2] + dz * taper,
        ];
        // Slight inward chamfered crown rim for crisp fractured basalt edge highlights.
        inner_ring[i] = [
            top_center_raw[0] + dx * 0.72,
            top_center_raw[1] + dy_cleave + radius * 0.09,
            top_center_raw[2] + dz * 0.72,
        ];
    }

    let crown_peak = [
        top_center_raw[0] + rng.range(-radius * 0.15, radius * 0.15),
        top_center_raw[1] + radius * rng.range(0.10, 0.24),
        top_center_raw[2] + rng.range(-radius * 0.15, radius * 0.15),
    ];

    for i in 0..6 {
        let next = (i + 1) % 6;
        let face_shade = rng.range(0.86, 1.14);
        let side_top_c = scale_rgb(shaft_col, face_shade);
        let side_bot_c = lerp_rgb(side_top_c, base_col, 0.58);

        // Hard-edged flat hexagonal shaft face
        b.add_faceted_quad(
            bot_ring[i],
            bot_ring[next],
            top_ring[next],
            top_ring[i],
            side_bot_c,
            side_bot_c,
            side_top_c,
            side_top_c,
        );

        // Bevelled fracture rim
        let bevel_c = scale_rgb(fracture_col, rng.range(0.88, 1.08));
        b.add_faceted_quad(
            top_ring[i],
            top_ring[next],
            inner_ring[next],
            inner_ring[i],
            side_top_c,
            side_top_c,
            bevel_c,
            bevel_c,
        );

        // Cleaved top cap facet
        let cap_c = scale_rgb(fracture_col, rng.range(0.94, 1.15));
        b.add_faceted_tri(
            crown_peak,
            inner_ring[i],
            inner_ring[next],
            cap_c,
            cap_c,
            cap_c,
        );

        // Bottom cap (-Y)
        b.add_faceted_tri(
            base_center,
            bot_ring[next],
            bot_ring[i],
            base_col,
            base_col,
            base_col,
        );
    }
}

fn build_volcanic_scoria(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let tint = [
        rng.range(0.88, 1.16),
        rng.range(0.84, 1.10),
        rng.range(0.84, 1.12),
    ];
    let cinder_dark = tint_rgb([0.14, 0.08, 0.09], tint);
    let cinder_rust = tint_rgb([0.36, 0.16, 0.11], tint);
    let ash_ridge = tint_rgb([0.44, 0.25, 0.18], tint);

    let sx = rng.range(0.52, 1.05);
    let sy = rng.range(0.40, 0.82);
    let sz = rng.range(0.48, 0.98);
    let yaw = rng.range(0.0, TAU);
    b.add_faceted_rock(
        [0.0, sy * 0.34, 0.0],
        [sx, sy, sz],
        yaw,
        cinder_dark,
        cinder_rust,
        Some(ash_ridge),
        0.62,
        0.48,
        rng,
    );

    // 1..=2 craggy satellite cinder chunks
    let extra = 1 + (rng.next_u64() % 2) as usize;
    for e in 0..extra {
        let ang = yaw + 1.4 + e as f32 * 2.5 + rng.range(-0.4, 0.4);
        let dist = sx.max(sz) * rng.range(0.55, 0.90);
        let esx = sx * rng.range(0.36, 0.62);
        let esy = sy * rng.range(0.32, 0.60);
        let esz = sz * rng.range(0.36, 0.62);
        b.add_faceted_rock(
            [dist * ang.cos(), esy * 0.26, dist * ang.sin()],
            [esx, esy, esz],
            rng.range(0.0, TAU),
            cinder_dark,
            cinder_rust,
            Some(ash_ridge),
            0.66,
            0.46,
            rng,
        );
    }
}

fn build_volcanic_slab(b: &mut MeshBuilder, rng: &mut SplitMix64) {
    let tint = [
        rng.range(0.88, 1.12),
        rng.range(0.86, 1.10),
        rng.range(0.88, 1.14),
    ];
    let top_dark = tint_rgb([0.20, 0.17, 0.20], tint);
    let top_light = tint_rgb([0.30, 0.26, 0.29], tint);
    let crack_wall = tint_rgb([0.46, 0.16, 0.08], tint);
    let under_col = [0.10, 0.07, 0.08];

    let plate_count = 3usize;
    let overall_r = rng.range(0.95, 1.55);
    let base_az = rng.range(0.0, TAU);
    let crack_gap = rng.range(0.055, 0.10);

    for p in 0..plate_count {
        let a0 = base_az + (p as f32 / plate_count as f32) * TAU;
        let a1 = base_az + ((p + 1) as f32 / plate_count as f32) * TAU;
        let a_mid = 0.5 * (a0 + a1);
        let offset_dir = [a_mid.cos(), -a_mid.sin()];

        // Build a 5-vertex convex angular wedge plate shifted outward slightly to leave a fissure crack.
        let r_inner = crack_gap * rng.range(1.0, 1.6);
        let r_outer = overall_r * rng.range(0.82, 1.12);
        let thickness = rng.range(0.16, 0.28);
        let y_step = rng.range(-0.02, 0.04);
        let tilt_x = rng.range(-0.07, 0.07);
        let tilt_z = rng.range(-0.07, 0.07);

        let angles = [
            a0 + 0.08,
            a0 + (a1 - a0) * 0.36,
            a0 + (a1 - a0) * 0.68,
            a1 - 0.08,
        ];
        let mut poly_xz: Vec<[f32; 2]> = Vec::with_capacity(5);
        poly_xz.push([offset_dir[0] * r_inner, offset_dir[1] * r_inner]);
        for (idx, &ang) in angles.iter().enumerate() {
            let r = r_outer
                * if idx == 1 || idx == 2 {
                    rng.range(0.92, 1.08)
                } else {
                    rng.range(0.76, 0.94)
                };
            poly_xz.push([
                ang.cos() * r + offset_dir[0] * crack_gap,
                -ang.sin() * r + offset_dir[1] * crack_gap,
            ]);
        }

        // Compute plate centroid in XZ for crisp cap fan and bevel.
        let mut cx = 0.0_f32;
        let mut cz = 0.0_f32;
        for &[x, z] in &poly_xz {
            cx += x;
            cz += z;
        }
        cx /= poly_xz.len() as f32;
        cz /= poly_xz.len() as f32;

        let n = poly_xz.len();
        let mut bot_ring = Vec::with_capacity(n);
        let mut top_ring = Vec::with_capacity(n);
        for &[x, z] in &poly_xz {
            let tilt_y = (x - cx) * tilt_x + (z - cz) * tilt_z;
            bot_ring.push([x, -0.10 + y_step + tilt_y, z]);
            // Slight inward top bevel makes slab cracks catch specular/diffuse edge light.
            let bx = cx + (x - cx) * 0.93;
            let bz = cz + (z - cz) * 0.93;
            top_ring.push([bx, thickness + y_step + tilt_y, bz]);
        }
        let top_c = [cx, thickness + y_step + 0.02, cz];
        let bot_c = [cx, -0.10 + y_step, cz];

        let plate_top_col = lerp_rgb(top_dark, top_light, rng.range(0.15, 0.95));
        for i in 0..n {
            let next = (i + 1) % n;
            // Inner fracture edges touching the central crack get warm volcanic ember/rust tint.
            let is_crack_edge = i == 0 || next == 0;
            let wall_bot_c = if is_crack_edge { crack_wall } else { under_col };
            let wall_top_c = if is_crack_edge {
                lerp_rgb(plate_top_col, crack_wall, 0.55)
            } else {
                scale_rgb(plate_top_col, 0.72)
            };

            b.add_faceted_quad(
                bot_ring[i],
                bot_ring[next],
                top_ring[next],
                top_ring[i],
                wall_bot_c,
                wall_bot_c,
                wall_top_c,
                wall_top_c,
            );
            let tri_top_c = scale_rgb(plate_top_col, rng.range(0.92, 1.08));
            b.add_faceted_tri(
                top_c,
                top_ring[i],
                top_ring[next],
                tri_top_c,
                tri_top_c,
                tri_top_c,
            );
            b.add_faceted_tri(
                bot_c,
                bot_ring[next],
                bot_ring[i],
                under_col,
                under_col,
                under_col,
            );
        }
    }
}
