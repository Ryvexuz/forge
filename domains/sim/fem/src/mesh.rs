//! 1D beam and 3D 5-tet conformal hexahedral-split tetrahedral mesh generator.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[must_use]
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }

    #[must_use]
    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[must_use]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TetMesh {
    pub nodes: Vec<Vec3>,
    pub tets: Vec<[usize; 4]>,
}

impl TetMesh {
    /// Generates a conformal 5-tet-per-hex box mesh `[0..lx] x [0..ly] x [0..lz]`.
    #[must_use]
    pub fn structured_box(lx: f64, ly: f64, lz: f64, nx: usize, ny: usize, nz: usize) -> Self {
        let mut nodes = Vec::with_capacity((nx + 1) * (ny + 1) * (nz + 1));
        for k in 0..=nz {
            let z = lz * (k as f64 / nz as f64);
            for j in 0..=ny {
                let y = ly * (j as f64 / ny as f64);
                for i in 0..=nx {
                    let x = lx * (i as f64 / nx as f64);
                    nodes.push(Vec3::new(x, y, z));
                }
            }
        }
        let idx = |i: usize, j: usize, k: usize| (k * (ny + 1) + j) * (nx + 1) + i;
        let mut tets = Vec::with_capacity(nx * ny * nz * 5);
        for k in 0..nz {
            for j in 0..ny {
                for i in 0..nx {
                    let c000 = idx(i, j, k);
                    let c100 = idx(i + 1, j, k);
                    let c110 = idx(i + 1, j + 1, k);
                    let c010 = idx(i, j + 1, k);
                    let c001 = idx(i, j, k + 1);
                    let c101 = idx(i + 1, j, k + 1);
                    let c111 = idx(i + 1, j + 1, k + 1);
                    let c011 = idx(i, j + 1, k + 1);

                    let raw_5 = if (i + j + k).is_multiple_of(2) {
                        [
                            [c000, c100, c110, c101],
                            [c000, c110, c010, c011],
                            [c000, c001, c101, c011],
                            [c111, c110, c101, c011],
                            [c000, c110, c101, c011],
                        ]
                    } else {
                        [
                            [c100, c110, c010, c111],
                            [c000, c100, c010, c001],
                            [c100, c101, c111, c001],
                            [c010, c111, c011, c001],
                            [c100, c010, c111, c001],
                        ]
                    };
                    for mut t in raw_5 {
                        if tet_det6(&nodes, t) < 0.0 {
                            t.swap(2, 3);
                        }
                        tets.push(t);
                    }
                }
            }
        }
        Self { nodes, tets }
    }
}

#[inline]
#[must_use]
pub fn tet_det6(nodes: &[Vec3], t: [usize; 4]) -> f64 {
    let p0 = nodes[t[0]];
    let e1 = nodes[t[1]].sub(p0);
    let e2 = nodes[t[2]].sub(p0);
    let e3 = nodes[t[3]].sub(p0);
    e1.dot(e2.cross(e3))
}
