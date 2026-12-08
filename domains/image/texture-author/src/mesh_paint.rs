//! Core 3D vector/mesh types, UV texel rasterization, mesh-space stroke projection, and undo/redo.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec2 {
    pub x: f64,
    pub y: f64,
}

impl Vec2 {
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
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

    #[must_use]
    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    #[must_use]
    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    #[must_use]
    pub fn normalized(self) -> Option<Self> {
        let len = self.length();
        if !len.is_finite() || len <= 1e-12 {
            None
        } else {
            Some(Self::new(self.x / len, self.y / len, self.z / len))
        }
    }

    #[must_use]
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }

    #[must_use]
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }

    #[must_use]
    pub fn scale(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshVertex {
    pub pos: Vec3,
    pub normal: Vec3,
    pub tangent: Vec3,
    pub bitangent_sign: f64,
    pub uv: Vec2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeshTriangle {
    pub indices: [usize; 3],
    pub island_id: u32,
    pub material_id: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeshSurface {
    pub vertices: Vec<MeshVertex>,
    pub triangles: Vec<MeshTriangle>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TexelSample {
    pub px: usize,
    pub py: usize,
    pub tri_index: usize,
    pub island_id: u32,
    pub material_id: u32,
    pub world_pos: Vec3,
    pub normal: Vec3,
    pub tangent: Vec3,
    pub bitangent: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshBrushStroke {
    pub world_center: Vec3,
    pub radius: f64,
    pub strength: f64,
    pub rgba: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaintError {
    InvalidDimensions,
    InvalidMesh(&'static str),
    InvalidStroke(&'static str),
    NothingToUndo,
    NothingToRedo,
}

impl fmt::Display for PaintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "texture dimensions must be non-zero and in bounds"),
            Self::InvalidMesh(m) => write!(f, "invalid mesh: {m}"),
            Self::InvalidStroke(m) => write!(f, "invalid paint stroke: {m}"),
            Self::NothingToUndo => write!(f, "undo stack empty"),
            Self::NothingToRedo => write!(f, "redo stack empty"),
        }
    }
}

impl std::error::Error for PaintError {}

impl MeshSurface {
    pub fn validate(&self) -> Result<(), PaintError> {
        if self.vertices.is_empty() || self.triangles.is_empty() {
            return Err(PaintError::InvalidMesh("empty vertices or triangles"));
        }
        for v in &self.vertices {
            if !v.pos.is_finite()
                || !v.normal.is_finite()
                || !v.tangent.is_finite()
                || !v.bitangent_sign.is_finite()
                || !v.uv.x.is_finite()
                || !v.uv.y.is_finite()
            {
                return Err(PaintError::InvalidMesh("non-finite vertex attribute"));
            }
            if v.normal.length() <= 1e-9 || v.tangent.length() <= 1e-9 {
                return Err(PaintError::InvalidMesh("degenerate normal or tangent"));
            }
        }
        for t in &self.triangles {
            if t.indices.iter().any(|&i| i >= self.vertices.len()) {
                return Err(PaintError::InvalidMesh("triangle index out of range"));
            }
            if t.island_id == 0 || t.material_id == 0 {
                return Err(PaintError::InvalidMesh("island_id and material_id must be >= 1"));
            }
        }
        Ok(())
    }

    /// Rasterizes UV-mapped triangles onto a `width x height` texel ownership grid.
    pub fn rasterize_uv_samples(&self, width: usize, height: usize, max_dim: usize) -> Result<Vec<Option<TexelSample>>, PaintError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(PaintError::InvalidDimensions);
        }
        self.validate()?;
        let mut grid = vec![None; width * height];
        for (tri_idx, tri) in self.triangles.iter().enumerate() {
            let v0 = self.vertices[tri.indices[0]];
            let v1 = self.vertices[tri.indices[1]];
            let v2 = self.vertices[tri.indices[2]];

            let p0 = Vec2::new(v0.uv.x * width as f64, v0.uv.y * height as f64);
            let p1 = Vec2::new(v1.uv.x * width as f64, v1.uv.y * height as f64);
            let p2 = Vec2::new(v2.uv.x * width as f64, v2.uv.y * height as f64);

            let area = edge_fn(p0, p1, p2);
            if area.abs() <= 1e-9 {
                continue;
            }
            let min_x = p0.x.min(p1.x).min(p2.x).floor().max(0.0) as usize;
            let max_x = (p0.x.max(p1.x).max(p2.x).ceil() as isize)
                .clamp(0, (width - 1) as isize) as usize;
            let min_y = p0.y.min(p1.y).min(p2.y).floor().max(0.0) as usize;
            let max_y = (p0.y.max(p1.y).max(p2.y).ceil() as isize)
                .clamp(0, (height - 1) as isize) as usize;

            for py in min_y..=max_y {
                for px in min_x..=max_x {
                    let pt = Vec2::new(px as f64 + 0.5, py as f64 + 0.5);
                    let w0 = edge_fn(p1, p2, pt) / area;
                    let w1 = edge_fn(p2, p0, pt) / area;
                    let w2 = edge_fn(p0, p1, pt) / area;
                    if w0 >= -1e-5 && w1 >= -1e-5 && w2 >= -1e-5 {
                        let wsum = (w0 + w1 + w2).max(1e-12);
                        let (b0, b1, b2) = (w0 / wsum, w1 / wsum, w2 / wsum);
                        let world_pos = v0
                            .pos
                            .scale(b0)
                            .add(v1.pos.scale(b1))
                            .add(v2.pos.scale(b2));
                        let normal = v0
                            .normal
                            .scale(b0)
                            .add(v1.normal.scale(b1))
                            .add(v2.normal.scale(b2))
                            .normalized()
                            .ok_or(PaintError::InvalidMesh("zero interpolated normal"))?;
                        let t_raw = v0
                            .tangent
                            .scale(b0)
                            .add(v1.tangent.scale(b1))
                            .add(v2.tangent.scale(b2));
                        let t_ortho = t_raw.sub(normal.scale(t_raw.dot(normal)));
                        let tangent = t_ortho
                            .normalized()
                            .ok_or(PaintError::InvalidMesh("tangent collinear with normal"))?;
                        let sign = (v0.bitangent_sign * b0
                            + v1.bitangent_sign * b1
                            + v2.bitangent_sign * b2)
                            .signum();
                        let sign = if sign == 0.0 { 1.0 } else { sign };
                        let bitangent = normal.cross(tangent).scale(sign);
                        grid[py * width + px] = Some(TexelSample {
                            px,
                            py,
                            tri_index: tri_idx,
                            island_id: tri.island_id,
                            material_id: tri.material_id,
                            world_pos,
                            normal,
                            tangent,
                            bitangent,
                        });
                    }
                }
            }
        }
        Ok(grid)
    }
}

#[inline]
fn edge_fn(a: Vec2, b: Vec2, c: Vec2) -> f64 {
    (c.x - a.x) * (b.y - a.y) - (c.y - a.y) * (b.x - a.x)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PaintLayerBuffer {
    pub width: usize,
    pub height: usize,
    pub albedo: Vec<[f32; 4]>,
    pub roughness: Vec<f32>,
    pub metallic: Vec<f32>,
    undo_stack: Vec<LayerSnapshot>,
    redo_stack: Vec<LayerSnapshot>,
}

#[derive(Debug, Clone, PartialEq)]
struct LayerSnapshot {
    albedo: Vec<[f32; 4]>,
    roughness: Vec<f32>,
    metallic: Vec<f32>,
}

impl PaintLayerBuffer {
    pub fn new(width: usize, height: usize, max_dim: usize) -> Result<Self, PaintError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(PaintError::InvalidDimensions);
        }
        let n = width * height;
        Ok(Self {
            width,
            height,
            albedo: vec![[0.0, 0.0, 0.0, 0.0]; n],
            roughness: vec![0.5; n],
            metallic: vec![0.0; n],
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        })
    }

    pub fn apply_mesh_stroke(
        &mut self,
        samples: &[Option<TexelSample>],
        stroke: &MeshBrushStroke,
    ) -> Result<usize, PaintError> {
        if samples.len() != self.width * self.height {
            return Err(PaintError::InvalidDimensions);
        }
        if !stroke.world_center.is_finite()
            || !stroke.radius.is_finite()
            || stroke.radius <= 0.0
            || !stroke.strength.is_finite()
            || stroke.strength <= 0.0
            || stroke.strength > 1.0
            || stroke.rgba.iter().any(|c| !c.is_finite() || *c < 0.0 || *c > 1.0)
            || !stroke.roughness.is_finite()
            || !(0.0..=1.0).contains(&stroke.roughness)
            || !stroke.metallic.is_finite()
            || !(0.0..=1.0).contains(&stroke.metallic)
        {
            return Err(PaintError::InvalidStroke("invalid stroke parameters"));
        }

        let snapshot = LayerSnapshot {
            albedo: self.albedo.clone(),
            roughness: self.roughness.clone(),
            metallic: self.metallic.clone(),
        };

        let mut touched = 0_usize;
        for (idx, maybe_sample) in samples.iter().enumerate() {
            let Some(sample) = maybe_sample else {
                continue;
            };
            let dist = sample.world_pos.sub(stroke.world_center).length();
            if dist <= stroke.radius {
                let t = 1.0 - (dist / stroke.radius);
                let falloff = (t * t * (3.0 - 2.0 * t)) * stroke.strength;
                let w = (falloff as f32) * stroke.rgba[3];
                let dst = self.albedo[idx];
                self.albedo[idx] = [
                    dst[0] * (1.0 - w) + stroke.rgba[0] * w,
                    dst[1] * (1.0 - w) + stroke.rgba[1] * w,
                    dst[2] * (1.0 - w) + stroke.rgba[2] * w,
                    (dst[3] + w * (1.0 - dst[3])).clamp(0.0, 1.0),
                ];
                self.roughness[idx] = self.roughness[idx] * (1.0 - w) + stroke.roughness * w;
                self.metallic[idx] = self.metallic[idx] * (1.0 - w) + stroke.metallic * w;
                touched += 1;
            }
        }

        self.undo_stack.push(snapshot);
        self.redo_stack.clear();
        Ok(touched)
    }

    pub fn undo(&mut self) -> Result<(), PaintError> {
        let snap = self.undo_stack.pop().ok_or(PaintError::NothingToUndo)?;
        self.redo_stack.push(LayerSnapshot {
            albedo: std::mem::replace(&mut self.albedo, snap.albedo),
            roughness: std::mem::replace(&mut self.roughness, snap.roughness),
            metallic: std::mem::replace(&mut self.metallic, snap.metallic),
        });
        Ok(())
    }

    pub fn redo(&mut self) -> Result<(), PaintError> {
        let snap = self.redo_stack.pop().ok_or(PaintError::NothingToRedo)?;
        self.undo_stack.push(LayerSnapshot {
            albedo: std::mem::replace(&mut self.albedo, snap.albedo),
            roughness: std::mem::replace(&mut self.roughness, snap.roughness),
            metallic: std::mem::replace(&mut self.metallic, snap.metallic),
        });
        Ok(())
    }

    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }
}
