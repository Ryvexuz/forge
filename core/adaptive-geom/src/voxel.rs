//! 4x4x4 anisotropic voxel brick LODs and world-space 3D voxel GI propagation grid.

use crate::cluster::Cluster;
use crate::quant::{add3, dot3, len3, normalize3_or, scale3, sub3};

/// 4x4x4 = 64-cell anisotropic voxel brick LOD replacing far-field / sub-pixel clusters.
#[derive(Clone, Debug)]
pub struct VoxelBrickLod {
    /// 64-bit occupancy mask indexed by `x + y * 4 + z * 16`.
    pub occupancy: u64,
    /// Directional face projection opacity `[+X, -X, +Y, -Y, +Z, -Z]` in `0..=255`.
    pub aniso_opacity: [u8; 6],
    pub mean_albedo: [f32; 3],
    pub mean_normal: [f32; 3],
    pub roughness: f32,
    pub center: [f32; 3],
    pub half_extent: f32,
    pub is_foliage: bool,
}

impl VoxelBrickLod {
    /// Returns the number of occupied cells in the 4x4x4 brick (`0..=64`).
    #[inline]
    pub fn occupied_count(&self) -> u32 {
        self.occupancy.count_ones()
    }

    /// Returns `true` if cell `(x, y, z)` in `0..4` is occupied.
    #[inline]
    pub fn is_occupied(&self, x: usize, y: usize, z: usize) -> bool {
        if x >= 4 || y >= 4 || z >= 4 {
            return false;
        }
        let bit = x + y * 4 + z * 16;
        (self.occupancy & (1u64 << bit)) != 0
    }

    /// Builds a `VoxelBrickLod` by rasterizing triangles into a 4x4x4 brick volume.
    pub fn from_triangles(
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        colors: &[[f32; 3]],
        tris: &[[u32; 3]],
        is_foliage: bool,
    ) -> Self {
        if tris.is_empty() || positions.is_empty() {
            return Self {
                occupancy: 0,
                aniso_opacity: [0; 6],
                mean_albedo: [0.5, 0.5, 0.5],
                mean_normal: [0.0, 1.0, 0.0],
                roughness: 0.5,
                center: [0.0; 3],
                half_extent: 0.0,
                is_foliage,
            };
        }

        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for &[ia, ib, ic] in tris {
            for &vi in &[ia as usize, ib as usize, ic as usize] {
                let p = positions[vi];
                for k in 0..3 {
                    if p[k] < min[k] {
                        min[k] = p[k];
                    }
                    if p[k] > max[k] {
                        max[k] = p[k];
                    }
                }
            }
        }

        let center = [
            0.5 * (min[0] + max[0]),
            0.5 * (min[1] + max[1]),
            0.5 * (min[2] + max[2]),
        ];
        let span_x = max[0] - min[0];
        let span_y = max[1] - min[1];
        let span_z = max[2] - min[2];
        let half_extent = (0.5 * span_x.max(span_y).max(span_z)).max(1e-4);
        let brick_min = [
            center[0] - half_extent,
            center[1] - half_extent,
            center[2] - half_extent,
        ];
        let cell_size = (2.0 * half_extent) / 4.0;
        let inv_cell = 1.0 / cell_size;

        let mut occupancy = 0u64;
        let mut cell_normals = [[0.0_f32; 3]; 64];
        let mut albedo_sum = [0.0_f32; 3];
        let mut normal_sum = [0.0_f32; 3];
        let mut sample_weight = 0.0_f32;

        for &[ia, ib, ic] in tris {
            let (a, b, c) = (ia as usize, ib as usize, ic as usize);
            let pa = positions[a];
            let pb = positions[b];
            let pc = positions[c];
            let na = normals.get(a).copied().unwrap_or([0.0, 1.0, 0.0]);
            let nb = normals.get(b).copied().unwrap_or([0.0, 1.0, 0.0]);
            let nc = normals.get(c).copied().unwrap_or([0.0, 1.0, 0.0]);
            let ca = colors.get(a).copied().unwrap_or([0.6, 0.6, 0.6]);
            let cb = colors.get(b).copied().unwrap_or([0.6, 0.6, 0.6]);
            let cc = colors.get(c).copied().unwrap_or([0.6, 0.6, 0.6]);

            let e0 = len3(sub3(pb, pa));
            let e1 = len3(sub3(pc, pb));
            let e2 = len3(sub3(pa, pc));
            let max_edge = e0.max(e1).max(e2);
            let steps = ((max_edge * inv_cell * 2.5).ceil() as usize).clamp(2, 16);
            let inv_steps = 1.0 / steps as f32;

            let tri_n = normalize3_or(
                add3(add3(na, nb), nc),
                [0.0, 1.0, 0.0],
            );
            let tri_col = scale3(add3(add3(ca, cb), cc), 1.0 / 3.0);
            albedo_sum = add3(albedo_sum, tri_col);
            normal_sum = add3(normal_sum, tri_n);
            sample_weight += 1.0;

            for i in 0..=steps {
                let u = i as f32 * inv_steps;
                let pa_u = [pa[0] * u, pa[1] * u, pa[2] * u];
                let na_u = [na[0] * u, na[1] * u, na[2] * u];
                for j in 0..=(steps - i) {
                    let v = j as f32 * inv_steps;
                    let w = (1.0 - u - v).max(0.0);
                    let px = pa_u[0] + pb[0] * v + pc[0] * w;
                    let py = pa_u[1] + pb[1] * v + pc[1] * w;
                    let pz = pa_u[2] + pb[2] * v + pc[2] * w;

                    let vx = (((px - brick_min[0]) * inv_cell).floor() as isize).clamp(0, 3) as usize;
                    let vy = (((py - brick_min[1]) * inv_cell).floor() as isize).clamp(0, 3) as usize;
                    let vz = (((pz - brick_min[2]) * inv_cell).floor() as isize).clamp(0, 3) as usize;

                    let bit = vx + vy * 4 + vz * 16;
                    occupancy |= 1u64 << bit;

                    let sn = [
                        na_u[0] + nb[0] * v + nc[0] * w,
                        na_u[1] + nb[1] * v + nc[1] * w,
                        na_u[2] + nb[2] * v + nc[2] * w,
                    ];
                    cell_normals[bit] = add3(cell_normals[bit], sn);
                }
            }
        }

        let inv_w = if sample_weight > 0.0 { 1.0 / sample_weight } else { 1.0 };
        let mean_albedo = scale3(albedo_sum, inv_w);
        let avg_n_raw = scale3(normal_sum, inv_w);
        let avg_n_len = len3(avg_n_raw).clamp(0.0, 1.0);
        let mean_normal = normalize3_or(avg_n_raw, [0.0, 1.0, 0.0]);
        let roughness = if is_foliage {
            0.65
        } else {
            (1.0 - avg_n_len).sqrt().clamp(0.15, 0.95)
        };

        // Directional face projection coverage for [+X, -X, +Y, -Y, +Z, -Z].
        let dir_vecs: [[f32; 3]; 6] = [
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
        ];
        let mut aniso_opacity = [0u8; 6];
        for (d, &dir_vec) in dir_vecs.iter().enumerate() {
            let mut total_alpha = 0.0_f32;
            for u in 0..4usize {
                for v in 0..4usize {
                    let mut ray_alpha = 0.0_f32;
                    for step in 0..4usize {
                        let t = if d % 2 == 0 { 3 - step } else { step };
                        let (x, y, z) = match d / 2 {
                            0 => (t, u, v),
                            1 => (u, t, v),
                            _ => (u, v, t),
                        };
                        let bit = x + y * 4 + z * 16;
                        if (occupancy & (1u64 << bit)) != 0 {
                            let cell_op = if is_foliage {
                                0.80
                            } else {
                                let cn = normalize3_or(cell_normals[bit], mean_normal);
                                if dot3(cn, dir_vec) >= -0.1 {
                                    1.0
                                } else {
                                    0.45
                                }
                            };
                            ray_alpha = 1.0 - (1.0 - ray_alpha) * (1.0 - cell_op);
                        }
                    }
                    total_alpha += ray_alpha;
                }
            }
            aniso_opacity[d] = ((total_alpha / 16.0).clamp(0.0, 1.0) * 255.0).round() as u8;
        }

        Self {
            occupancy,
            aniso_opacity,
            mean_albedo,
            mean_normal,
            roughness,
            center,
            half_extent,
            is_foliage,
        }
    }

    /// Builds a `VoxelBrickLod` from already-decoded positions/normals and `u8` local triangles.
    pub(crate) fn from_triangles_u8(
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        colors: &[[f32; 3]],
        tris: &[[u8; 3]],
        is_foliage: bool,
    ) -> Self {
        let mut tris_u32 = [[0_u32; 3]; crate::cluster::MAX_CLUSTER_TRIS];
        if tris.len() <= tris_u32.len() {
            for (dst, &[a, b, c]) in tris_u32.iter_mut().zip(tris) {
                *dst = [u32::from(a), u32::from(b), u32::from(c)];
            }
            Self::from_triangles(positions, normals, colors, &tris_u32[..tris.len()], is_foliage)
        } else {
            let vec: Vec<[u32; 3]> = tris
                .iter()
                .map(|&[a, b, c]| [u32::from(a), u32::from(b), u32::from(c)])
                .collect();
            Self::from_triangles(positions, normals, colors, &vec, is_foliage)
        }
    }

    /// Builds a `VoxelBrickLod` directly from a quantized `Cluster`.
    pub fn from_cluster(cluster: &Cluster) -> Self {
        let n = cluster.verts_q.len();
        let mut positions = Vec::with_capacity(n);
        let mut normals = Vec::with_capacity(n);
        for i in 0..n {
            positions.push(cluster.decode_vertex_pos(i));
            normals.push(cluster.decode_vertex_normal(i));
        }
        Self::from_triangles_u8(&positions, &normals, &cluster.colors, &cluster.tris, cluster.is_foliage)
    }
}

/// Coarse 3D world-space radiance and opacity clipmap grid for RT-free canopy GI.
#[derive(Clone, Debug)]
pub struct VoxelGiGrid {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub origin: [f32; 3],
    pub cell_size: f32,
    pub opacity: Vec<f32>,
    pub aniso_opacity: Vec<[f32; 6]>,
    pub albedo: Vec<[f32; 3]>,
    pub irradiance: Vec<[f32; 3]>,
}

impl VoxelGiGrid {
    /// Creates an empty `nx * ny * nz` voxel GI grid.
    pub fn new(nx: usize, ny: usize, nz: usize, origin: [f32; 3], cell_size: f32) -> Self {
        let len = nx * ny * nz;
        Self {
            nx,
            ny,
            nz,
            origin,
            cell_size: cell_size.max(1e-3),
            opacity: vec![0.0; len],
            aniso_opacity: vec![[0.0; 6]; len],
            albedo: vec![[0.0; 3]; len],
            irradiance: vec![[0.0; 3]; len],
        }
    }

    #[inline]
    fn idx(&self, x: usize, y: usize, z: usize) -> usize {
        x + y * self.nx + z * self.nx * self.ny
    }

    /// Injects voxel bricks into the coarse GI grid, accumulating opacity and albedo.
    pub fn inject_bricks(&mut self, bricks: &[VoxelBrickLod]) {
        self.opacity.fill(0.0);
        self.aniso_opacity.fill([0.0; 6]);
        self.albedo.fill([0.0; 3]);
        self.irradiance.fill([0.0; 3]);

        if self.nx == 0 || self.ny == 0 || self.nz == 0 {
            return;
        }

        let len = self.nx * self.ny * self.nz;
        let mut weights = vec![0.0_f32; len];
        let inv_cell = 1.0 / self.cell_size;

        for brick in bricks {
            if brick.occupancy == 0 {
                continue;
            }
            let r = brick.half_extent.max(0.01);
            let min_p = [
                brick.center[0] - r,
                brick.center[1] - r,
                brick.center[2] - r,
            ];
            let max_p = [
                brick.center[0] + r,
                brick.center[1] + r,
                brick.center[2] + r,
            ];

            let ix0 = (((min_p[0] - self.origin[0]) * inv_cell).floor() as isize)
                .clamp(0, self.nx as isize - 1) as usize;
            let iy0 = (((min_p[1] - self.origin[1]) * inv_cell).floor() as isize)
                .clamp(0, self.ny as isize - 1) as usize;
            let iz0 = (((min_p[2] - self.origin[2]) * inv_cell).floor() as isize)
                .clamp(0, self.nz as isize - 1) as usize;

            let ix1 = (((max_p[0] - self.origin[0]) * inv_cell).floor() as isize)
                .clamp(0, self.nx as isize - 1) as usize;
            let iy1 = (((max_p[1] - self.origin[1]) * inv_cell).floor() as isize)
                .clamp(0, self.ny as isize - 1) as usize;
            let iz1 = (((max_p[2] - self.origin[2]) * inv_cell).floor() as isize)
                .clamp(0, self.nz as isize - 1) as usize;

            // Check brick actually overlaps grid bounds.
            if max_p[0] < self.origin[0]
                || max_p[1] < self.origin[1]
                || max_p[2] < self.origin[2]
                || min_p[0] > self.origin[0] + self.nx as f32 * self.cell_size
                || min_p[1] > self.origin[1] + self.ny as f32 * self.cell_size
                || min_p[2] > self.origin[2] + self.nz as f32 * self.cell_size
            {
                continue;
            }

            let fill_frac = (brick.occupied_count() as f32 / 64.0).clamp(0.05, 1.0);
            let mean_dir_op: f32 = brick
                .aniso_opacity
                .iter()
                .map(|&v| v as f32 / 255.0)
                .sum::<f32>()
                / 6.0;
            let brick_op = (0.5 * fill_frac + 0.5 * mean_dir_op).clamp(0.05, 1.0);

            for z in iz0..=iz1 {
                for y in iy0..=iy1 {
                    for x in ix0..=ix1 {
                        let id = self.idx(x, y, z);
                        // Union optical coverage so overlapping canopy bricks build density smoothly.
                        self.opacity[id] = 1.0 - (1.0 - self.opacity[id]) * (1.0 - brick_op);
                        for d in 0..6 {
                            let dop = brick.aniso_opacity[d] as f32 / 255.0;
                            self.aniso_opacity[id][d] =
                                1.0 - (1.0 - self.aniso_opacity[id][d]) * (1.0 - dop);
                        }
                        self.albedo[id][0] += brick.mean_albedo[0] * brick_op;
                        self.albedo[id][1] += brick.mean_albedo[1] * brick_op;
                        self.albedo[id][2] += brick.mean_albedo[2] * brick_op;
                        weights[id] += brick_op;
                    }
                }
            }
        }

        for i in 0..len {
            if weights[i] > 1e-6 {
                let inv_w = 1.0 / weights[i];
                self.albedo[i] = scale3(self.albedo[i], inv_w);
            }
        }
    }

    /// Computes direct sun/sky occlusion followed by `bounces` 6-neighbor directional GI floods.
    pub fn propagate_sun_sky_bounce(
        &mut self,
        sun_dir: [f32; 3],
        sun_radiance: [f32; 3],
        sky_radiance: [f32; 3],
        bounces: u32,
    ) {
        let len = self.nx * self.ny * self.nz;
        if len == 0 {
            return;
        }
        let sdir = normalize3_or(sun_dir, [0.0, 1.0, 0.0]);
        let mut direct = vec![[0.0_f32; 3]; len];

        let max_steps = (self.nx + self.ny + self.nz).max(8);
        let inv_cell = 1.0 / self.cell_size;

        for z in 0..self.nz {
            for y in 0..self.ny {
                for x in 0..self.nx {
                    let id = self.idx(x, y, z);

                    // Sky visibility via vertical column above (x, y, z).
                    let mut sky_vis = 1.0_f32;
                    for yy in (y + 1)..self.ny {
                        let up_id = self.idx(x, yy, z);
                        let op = self.aniso_opacity[up_id][2].max(self.opacity[up_id]);
                        sky_vis *= 1.0 - op * 0.78;
                        if sky_vis < 0.02 {
                            break;
                        }
                    }

                    // Sun visibility via voxel raymarch along sun_dir.
                    let mut sun_vis = 1.0_f32;
                    let start = [
                        self.origin[0] + (x as f32 + 0.5) * self.cell_size,
                        self.origin[1] + (y as f32 + 0.5) * self.cell_size,
                        self.origin[2] + (z as f32 + 0.5) * self.cell_size,
                    ];
                    let step_len = 0.85 * self.cell_size;
                    for s in 1..max_steps {
                        let px = start[0] + sdir[0] * (s as f32 * step_len);
                        let py = start[1] + sdir[1] * (s as f32 * step_len);
                        let pz = start[2] + sdir[2] * (s as f32 * step_len);

                        let gx = ((px - self.origin[0]) * inv_cell).floor() as isize;
                        let gy = ((py - self.origin[1]) * inv_cell).floor() as isize;
                        let gz = ((pz - self.origin[2]) * inv_cell).floor() as isize;
                        if gx < 0
                            || gy < 0
                            || gz < 0
                            || gx >= self.nx as isize
                            || gy >= self.ny as isize
                            || gz >= self.nz as isize
                        {
                            break;
                        }
                        let g_id = self.idx(gx as usize, gy as usize, gz as usize);
                        if g_id != id {
                            sun_vis *= 1.0 - self.opacity[g_id] * 0.82;
                            if sun_vis < 0.01 {
                                break;
                            }
                        }
                    }

                    direct[id] = [
                        sun_radiance[0] * sun_vis + sky_radiance[0] * sky_vis,
                        sun_radiance[1] * sun_vis + sky_radiance[1] * sky_vis,
                        sun_radiance[2] * sun_vis + sky_radiance[2] * sky_vis,
                    ];
                }
            }
        }

        // Initialize irradiance with direct lighting, and track transported indirect radiance.
        self.irradiance.copy_from_slice(&direct);
        let mut transport: Vec<[f32; 3]> = (0..len)
            .map(|i| {
                let op = self.opacity[i];
                if op > 1e-4 {
                    [
                        direct[i][0] * self.albedo[i][0] * op,
                        direct[i][1] * self.albedo[i][1] * op,
                        direct[i][2] * self.albedo[i][2] * op,
                    ]
                } else {
                    [0.0; 3]
                }
            })
            .collect();
        let mut next_transport = vec![[0.0_f32; 3]; len];

        let dirs: [(isize, isize, isize); 6] = [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ];

        for _ in 0..bounces {
            for z in 0..self.nz {
                for y in 0..self.ny {
                    for x in 0..self.nx {
                        let id = self.idx(x, y, z);
                        let mut incoming = [0.0_f32; 3];
                        for &(dx, dy, dz) in &dirs {
                            let nx_i = x as isize + dx;
                            let ny_i = y as isize + dy;
                            let nz_i = z as isize + dz;
                            if nx_i >= 0
                                && ny_i >= 0
                                && nz_i >= 0
                                && nx_i < self.nx as isize
                                && ny_i < self.ny as isize
                                && nz_i < self.nz as isize
                            {
                                let nid = self.idx(nx_i as usize, ny_i as usize, nz_i as usize);
                                incoming[0] += transport[nid][0];
                                incoming[1] += transport[nid][1];
                                incoming[2] += transport[nid][2];
                            }
                        }

                        let avg_in = scale3(incoming, 1.0 / 6.0);
                        let op = self.opacity[id];
                        let pass_through = (1.0 - op * 0.65) * 0.92;
                        let scattered = [
                            avg_in[0] * self.albedo[id][0] * op,
                            avg_in[1] * self.albedo[id][1] * op,
                            avg_in[2] * self.albedo[id][2] * op,
                        ];

                        // Deposit indirect bounce into cell irradiance.
                        self.irradiance[id][0] += avg_in[0] * 0.85;
                        self.irradiance[id][1] += avg_in[1] * 0.85;
                        self.irradiance[id][2] += avg_in[2] * 0.85;

                        // Continue propagating both transmitted air radiance and surface bounce.
                        next_transport[id] = [
                            avg_in[0] * pass_through
                                + scattered[0]
                                + direct[id][0] * self.albedo[id][0] * op,
                            avg_in[1] * pass_through
                                + scattered[1]
                                + direct[id][1] * self.albedo[id][1] * op,
                            avg_in[2] * pass_through
                                + scattered[2]
                                + direct[id][2] * self.albedo[id][2] * op,
                        ];
                    }
                }
            }
            std::mem::swap(&mut transport, &mut next_transport);
        }
    }

    /// Samples trilinearly interpolated irradiance at `world_pos` biased gently along `normal`.
    pub fn sample_irradiance(&self, world_pos: [f32; 3], normal: [f32; 3]) -> [f32; 3] {
        if self.nx == 0 || self.ny == 0 || self.nz == 0 {
            return [0.0; 3];
        }
        let n = normalize3_or(normal, [0.0, 1.0, 0.0]);
        let p = [
            world_pos[0] + n[0] * (0.25 * self.cell_size),
            world_pos[1] + n[1] * (0.25 * self.cell_size),
            world_pos[2] + n[2] * (0.25 * self.cell_size),
        ];

        let gx = ((p[0] - self.origin[0]) / self.cell_size - 0.5).clamp(0.0, (self.nx - 1) as f32);
        let gy = ((p[1] - self.origin[1]) / self.cell_size - 0.5).clamp(0.0, (self.ny - 1) as f32);
        let gz = ((p[2] - self.origin[2]) / self.cell_size - 0.5).clamp(0.0, (self.nz - 1) as f32);

        let x0 = gx.floor() as usize;
        let y0 = gy.floor() as usize;
        let z0 = gz.floor() as usize;
        let x1 = (x0 + 1).min(self.nx - 1);
        let y1 = (y0 + 1).min(self.ny - 1);
        let z1 = (z0 + 1).min(self.nz - 1);

        let tx = gx - x0 as f32;
        let ty = gy - y0 as f32;
        let tz = gz - z0 as f32;

        let mut out = [0.0_f32; 3];
        for dz in 0..2 {
            let wz = if dz == 0 { 1.0 - tz } else { tz };
            let z = if dz == 0 { z0 } else { z1 };
            for dy in 0..2 {
                let wy = if dy == 0 { 1.0 - ty } else { ty };
                let y = if dy == 0 { y0 } else { y1 };
                for dx in 0..2 {
                    let wx = if dx == 0 { 1.0 - tx } else { tx };
                    let x = if dx == 0 { x0 } else { x1 };
                    let w = wx * wy * wz;
                    let c = self.irradiance[self.idx(x, y, z)];
                    out[0] += c[0] * w;
                    out[1] += c[1] * w;
                    out[2] += c[2] * w;
                }
            }
        }
        out
    }
}
