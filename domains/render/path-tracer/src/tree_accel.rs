//! Our own [`Tree`] as what a film picture is traced with.

use std::time::Instant;

use gpu::compute_rt::{GpuRtTriangle, RtScene};
use threads::Pool;

use crate::embree_rt::{CpuRtAccel, CpuRtBackend, CpuRtHit, EmbreeError, valid_ray};
use crate::tree::{Tree, Use};

pub struct TreeAccel {
    tree: Tree,
    build_ms: f64,
    meshes: u32,
    copies: u32,
    triangle_count: usize,
}

impl TreeAccel {
    /// For a picture with many rays for each triangle.
    pub fn from_rt_scene(scene: &RtScene) -> Result<Self, EmbreeError> {
        Self::for_use(scene, Use::MANY_RAYS)
    }

    pub fn for_use(scene: &RtScene, to: Use) -> Result<Self, EmbreeError> {
        let count = scene
            .checked_triangle_count()
            .map_err(|e| EmbreeError::InvalidInput(e.to_string()))?;
        if count == 0 {
            return Err(EmbreeError::InvalidInput(
                "scene contains zero triangles".into(),
            ));
        }
        let begun = Instant::now();
        let world = scene.direct_triangles();
        let mut meshes = Vec::with_capacity(scene.prototypes.len());
        for mesh in &scene.prototypes {
            let from = mesh.tri_offset as usize;
            let part = scene
                .proto_triangles
                .get(from..from + mesh.tri_count as usize);
            meshes.push(part.ok_or_else(|| {
                EmbreeError::InvalidInput("prototype triangle range out of bounds".into())
            })?);
        }
        if scene
            .instances
            .iter()
            .any(|copy| copy.prototype_id as usize >= meshes.len())
        {
            return Err(EmbreeError::InvalidInput(
                "instance prototype_id out of bounds".into(),
            ));
        }
        let pool = Pool::shared();
        let finite = |t: &GpuRtTriangle| {
            (0..3).all(|i| {
                (t.p0[i] + t.e1[i]).is_finite()
                    && (t.p0[i] + t.e2[i]).is_finite()
                    && t.p0[i].is_finite()
            })
        };
        for part in std::iter::once(&world).chain(&meshes) {
            let pieces: Vec<&[GpuRtTriangle]> = part.chunks(16384).collect();
            if pool
                .each(pieces.len(), |i| pieces[i].iter().all(finite))
                .contains(&false)
            {
                return Err(EmbreeError::NonFiniteData(
                    "a corner of a triangle is not a number".into(),
                ));
            }
        }
        if scene
            .instances
            .iter()
            .any(|copy| copy.transform.iter().any(|v| !v.is_finite()))
        {
            return Err(EmbreeError::NonFiniteData(
                "instance transform contains NaN or Inf".into(),
            ));
        }
        let copies: Vec<(u32, [f32; 12])> = scene
            .instances
            .iter()
            .map(|copy| (copy.prototype_id, copy.transform))
            .collect();
        let tree = Tree::of_scene(world, &meshes, &copies, to, &pool);
        Ok(Self {
            tree,
            build_ms: begun.elapsed().as_secs_f64() * 1e3,
            meshes: scene.prototypes.len().max(1) as u32,
            copies: scene.instances.len().max(1) as u32,
            triangle_count: count as usize,
        })
    }

    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.tree.memory_bytes()
    }
}

impl CpuRtAccel for TreeAccel {
    fn backend(&self) -> CpuRtBackend {
        CpuRtBackend::BuiltinBvh
    }
    fn backend_label(&self) -> &'static str {
        "Forge tree CPU"
    }
    fn build_ms(&self) -> f64 {
        self.build_ms
    }
    fn blas_build_ms(&self) -> f64 {
        self.build_ms
    }
    fn tlas_build_ms(&self) -> f64 {
        0.0
    }
    fn blas_count(&self) -> u32 {
        self.meshes
    }
    fn instance_count(&self) -> u32 {
        self.copies
    }
    fn triangle_count(&self) -> usize {
        self.triangle_count
    }

    fn intersect_closest(
        &self,
        origin: [f32; 3],
        dir: [f32; 3],
        t_min: f32,
        t_max: f32,
    ) -> Option<CpuRtHit> {
        if !valid_ray(origin, dir, t_min, t_max) {
            return None;
        }
        let hit = self.tree.closest(origin, dir, t_min, t_max)?;
        Some(CpuRtHit {
            t: hit.t,
            u: hit.u,
            v: hit.v,
            tri_idx: hit.id,
            inst_idx: hit.copy,
        })
    }

    fn occluded(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> bool {
        valid_ray(origin, dir, t_min, t_max) && self.tree.blocked(origin, dir, t_min, t_max)
    }
}
