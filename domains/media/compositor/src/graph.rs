//! Typed compositor node DAG with cycle guard and cached dirty-node evaluation.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use color::{ColorPipeline, ColorPipelineSpec};
use threads::Pool;

use crate::grade::{
    ColorWheelsGrade, Lut3DInterpolation, Lut3DSource, apply_color_grade, apply_color_pipeline,
    apply_lut3d, apply_ocio_transform,
};
use crate::image::{ImageError, ImageRgba, MergeMode, apply_gaussian_blur, bilinear, over};
use crate::keyer::{ChromaKeyParams, apply_chroma_key};
use crate::mask::{MaskMode, RotoMask, apply_mask, rasterize_roto_mask, validate_mask_dims};
use crate::tracker::{Homography, apply_planar_warp};

pub type NodeId = u64;

#[derive(Debug, Clone, PartialEq)]
pub enum CompOp {
    Source(ImageRgba),
    ChromaKey {
        input: NodeId,
        params: ChromaKeyParams,
    },
    ColorGrade {
        input: NodeId,
        grade: ColorWheelsGrade,
    },
    TransformOver {
        bg: NodeId,
        fg: NodeId,
        dx: f64,
        dy: f64,
    },
    OcioTransform {
        input: NodeId,
        spec: ColorPipelineSpec,
    },
    Lut3D {
        input: NodeId,
        lut: Lut3DSource,
        interpolation: Lut3DInterpolation,
    },
    Merge {
        bg: NodeId,
        fg: NodeId,
        mode: MergeMode,
        mix: f32,
    },
    GaussianBlur {
        input: NodeId,
        sigma_x: f32,
        sigma_y: f32,
    },
    PlanarWarp {
        input: NodeId,
        homography: Homography,
    },
    RotoMask {
        width: usize,
        height: usize,
        mask: RotoMask,
    },
    ApplyMask {
        input: NodeId,
        mask: NodeId,
        mode: MaskMode,
        invert: bool,
        mix: f32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    MissingNode(NodeId),
    DuplicateNodeId(NodeId),
    CycleDetected,
    NodeLimitExceeded,
    Image(ImageError),
    Color(String),
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingNode(id) => write!(f, "missing node {id}"),
            Self::DuplicateNodeId(id) => write!(f, "duplicate node id {id}"),
            Self::CycleDetected => write!(f, "cycle detected in compositor graph"),
            Self::NodeLimitExceeded => write!(f, "node limit exceeded"),
            Self::Image(e) => write!(f, "{e}"),
            Self::Color(m) => write!(f, "color pipeline error: {m}"),
        }
    }
}

impl std::error::Error for GraphError {}

impl From<ImageError> for GraphError {
    fn from(v: ImageError) -> Self {
        Self::Image(v)
    }
}

impl CompOp {
    /// Validate before changing node IDs, cached results or connections.
    pub fn validate(&self) -> Result<(), GraphError> {
        let valid = match self {
            Self::Source(img) => return img.validate().map_err(GraphError::Image),
            Self::TransformOver { dx, dy, .. } => dx.is_finite() && dy.is_finite(),
            Self::ChromaKey { params: p, .. } => {
                p.screen_rgb.iter().all(|v| (0.0..=1.0).contains(v))
                    && (0.0..=1.0).contains(&p.spill_suppress)
                    && p.tolerance_low >= 0.0
                    && p.tolerance_high.is_finite()
                    && p.tolerance_high - p.tolerance_low >= 1e-5
            }
            Self::ColorGrade { grade: g, .. } => {
                g.lift.iter().chain(&g.gain).all(|x| x.is_finite())
                    && g.gamma.iter().all(|x| x.is_finite() && *x >= 1e-4)
                    && g.saturation.is_finite()
                    && g.exposure_stops.is_finite()
                    && g.exposure_stops.exp2().is_finite()
            }
            Self::OcioTransform { spec, .. } => {
                return spec
                    .validate()
                    .map_err(|e| GraphError::Color(e.to_string()));
            }
            Self::Lut3D { lut, .. } => {
                return lut.validate().map_err(GraphError::Image);
            }
            Self::Merge { mix, .. } => mix.is_finite() && (0.0..=1.0).contains(mix),
            Self::GaussianBlur {
                sigma_x, sigma_y, ..
            } => {
                sigma_x.is_finite()
                    && sigma_y.is_finite()
                    && (0.0..=256.0).contains(sigma_x)
                    && (0.0..=256.0).contains(sigma_y)
            }
            Self::PlanarWarp { homography, .. } => {
                homography.is_finite() && homography.inverse().is_some()
            }
            Self::RotoMask {
                width,
                height,
                mask,
            } => {
                validate_mask_dims(*width, *height).map_err(GraphError::Image)?;
                return mask.validate().map_err(GraphError::Image);
            }
            Self::ApplyMask { mix, .. } => mix.is_finite() && (0.0..=1.0).contains(mix),
        };
        if !valid {
            return Err(ImageError::InvalidValue.into());
        }
        Ok(())
    }
}

enum CacheEntry {
    /// `CompOp::Source` already owns the image inside `nodes`; avoid duplicating it in `cache`.
    Source,
    Computed(ImageRgba),
}

pub struct CompGraph {
    max_nodes: usize,
    next_id: NodeId,
    nodes: BTreeMap<NodeId, CompOp>,
    cache: BTreeMap<NodeId, CacheEntry>,
    pipeline_cache: BTreeMap<NodeId, ColorPipeline>,
    eval_count: usize,
}

impl CompGraph {
    #[must_use]
    pub fn new(max_nodes: usize) -> Self {
        Self {
            max_nodes,
            next_id: 1,
            nodes: BTreeMap::new(),
            cache: BTreeMap::new(),
            pipeline_cache: BTreeMap::new(),
            eval_count: 0,
        }
    }

    pub fn add_node(&mut self, op: CompOp) -> Result<NodeId, GraphError> {
        if self.nodes.len() >= self.max_nodes {
            return Err(GraphError::NodeLimitExceeded);
        }
        op.validate()?;
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(id, op);
        Ok(id)
    }

    /// Inserts a node with an explicit [`NodeId`] (e.g. when restoring from a serialized graph).
    pub fn add_node_with_id(&mut self, id: NodeId, op: CompOp) -> Result<(), GraphError> {
        if self.nodes.contains_key(&id) {
            return Err(GraphError::DuplicateNodeId(id));
        }
        if self.nodes.len() >= self.max_nodes {
            return Err(GraphError::NodeLimitExceeded);
        }
        op.validate()?;
        self.nodes.insert(id, op);
        self.next_id = self.next_id.max(id.saturating_add(1));
        Ok(())
    }

    #[must_use]
    pub fn max_nodes(&self) -> usize {
        self.max_nodes
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn node(&self, id: NodeId) -> Option<&CompOp> {
        self.nodes.get(&id)
    }

    pub fn nodes(&self) -> impl Iterator<Item = (NodeId, &CompOp)> + '_ {
        self.nodes.iter().map(|(&id, op)| (id, op))
    }

    pub fn set_op(&mut self, id: NodeId, op: CompOp) -> Result<(), GraphError> {
        if !self.nodes.contains_key(&id) {
            return Err(GraphError::MissingNode(id));
        }
        op.validate()?;
        let mut vis = BTreeMap::new();
        check_cycle_with_override(id, &self.nodes, Some((id, &op)), &mut vis)?;
        self.nodes.insert(id, op);
        self.pipeline_cache.remove(&id);
        self.invalidate_dependents(id);
        Ok(())
    }

    fn invalidate_dependents(&mut self, root: NodeId) {
        self.cache.remove(&root);
        loop {
            let mut changed = false;
            for (&nid, op) in &self.nodes {
                if !self.cache.contains_key(&nid) {
                    continue;
                }
                let dirty_dep = match op {
                    CompOp::Source(_) | CompOp::RotoMask { .. } => false,
                    CompOp::ChromaKey { input, .. }
                    | CompOp::ColorGrade { input, .. }
                    | CompOp::OcioTransform { input, .. }
                    | CompOp::Lut3D { input, .. }
                    | CompOp::GaussianBlur { input, .. }
                    | CompOp::PlanarWarp { input, .. } => !self.cache.contains_key(input),
                    CompOp::TransformOver { bg, fg, .. } | CompOp::Merge { bg, fg, .. } => {
                        !self.cache.contains_key(bg) || !self.cache.contains_key(fg)
                    }
                    CompOp::ApplyMask { input, mask, .. } => {
                        !self.cache.contains_key(input) || !self.cache.contains_key(mask)
                    }
                };
                if dirty_dep {
                    self.cache.remove(&nid);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    pub fn eval(&mut self, root: NodeId) -> Result<ImageRgba, GraphError> {
        let mut vis = BTreeMap::new();
        check_cycle(root, &self.nodes, &mut vis)?;
        self.ensure_evaluated(root)?;
        Ok(self.cached_ref(root).clone())
    }

    /// Evaluates `root` and applies `pipeline` to the resulting linear [`ImageRgba`].
    pub fn eval_with_color_pipeline(
        &mut self,
        root: NodeId,
        pipeline: &ColorPipeline,
    ) -> Result<ImageRgba, GraphError> {
        let mut vis = BTreeMap::new();
        check_cycle(root, &self.nodes, &mut vis)?;
        self.ensure_evaluated(root)?;
        apply_color_pipeline(self.cached_ref(root), pipeline).map_err(GraphError::Image)
    }

    /// Evaluates `root` and transforms the resulting linear frame through `pipeline` to display `RGBA8`.
    pub fn eval_to_display_rgba8(
        &mut self,
        root: NodeId,
        pipeline: &ColorPipeline,
    ) -> Result<(usize, usize, Vec<[u8; 4]>), GraphError> {
        let mut vis = BTreeMap::new();
        check_cycle(root, &self.nodes, &mut vis)?;
        self.ensure_evaluated(root)?;
        let linear = self.cached_ref(root);
        let w = u32::try_from(linear.width)
            .map_err(|_| GraphError::Image(ImageError::InvalidDimensions))?;
        let h = u32::try_from(linear.height)
            .map_err(|_| GraphError::Image(ImageError::InvalidDimensions))?;
        let rgba8 = pipeline
            .transform_to_rgba8(w, h, &linear.pixels)
            .map_err(|e| GraphError::Color(e.to_string()))?;
        Ok((linear.width, linear.height, rgba8))
    }

    fn cached_ref(&self, id: NodeId) -> &ImageRgba {
        match self.cache.get(&id).expect("node must be evaluated") {
            CacheEntry::Source => match self.nodes.get(&id) {
                Some(CompOp::Source(img)) => img,
                _ => unreachable!("CacheEntry::Source only stored for CompOp::Source"),
            },
            CacheEntry::Computed(img) => img,
        }
    }

    fn ensure_evaluated(&mut self, id: NodeId) -> Result<(), GraphError> {
        if self.cache.contains_key(&id) {
            return Ok(());
        }
        // Inspect dependencies by reference so CompOp::Source (up to 2+ GiB) is never cloned.
        let deps: [Option<NodeId>; 2] =
            match self.nodes.get(&id).ok_or(GraphError::MissingNode(id))? {
                CompOp::Source(_) => {
                    self.eval_count += 1;
                    self.cache.insert(id, CacheEntry::Source);
                    return Ok(());
                }
                CompOp::RotoMask { .. } => [None, None],
                CompOp::ChromaKey { input, .. }
                | CompOp::ColorGrade { input, .. }
                | CompOp::OcioTransform { input, .. }
                | CompOp::Lut3D { input, .. }
                | CompOp::GaussianBlur { input, .. }
                | CompOp::PlanarWarp { input, .. } => [Some(*input), None],
                CompOp::TransformOver { bg, fg, .. } | CompOp::Merge { bg, fg, .. } => {
                    [Some(*bg), Some(*fg)]
                }
                CompOp::ApplyMask { input, mask, .. } => [Some(*input), Some(*mask)],
            };
        for dep in deps.into_iter().flatten() {
            self.ensure_evaluated(dep)?;
        }

        // Compile and cache OCIO pipeline separately so the evaluation match borrows immutably.
        if let Some(CompOp::OcioTransform { spec, .. }) = self.nodes.get(&id)
            && !self.pipeline_cache.contains_key(&id)
        {
            let compiled = spec
                .build()
                .map_err(|err| GraphError::Color(err.to_string()))?;
            self.pipeline_cache.insert(id, compiled);
        }

        let img = match self.nodes.get(&id).ok_or(GraphError::MissingNode(id))? {
            CompOp::Source(_) => unreachable!("handled above"),
            CompOp::ChromaKey { input, params } => {
                apply_chroma_key(self.cached_ref(*input), params)
            }
            CompOp::ColorGrade { input, grade } => {
                apply_color_grade(self.cached_ref(*input), grade)
            }
            CompOp::TransformOver { bg, fg, dx, dy } => {
                self.cached_ref(*bg)
                    .composite_over(self.cached_ref(*fg), *dx, *dy)?
            }
            CompOp::OcioTransform { input, .. } => {
                let pipeline = self.pipeline_cache.get(&id).expect("cached above");
                apply_color_pipeline(self.cached_ref(*input), pipeline)?
            }
            CompOp::Lut3D {
                input,
                lut,
                interpolation,
            } => apply_lut3d(self.cached_ref(*input), lut, *interpolation)?,
            CompOp::Merge { bg, fg, mode, mix } => {
                self.cached_ref(*bg)
                    .merge_with(self.cached_ref(*fg), *mode, *mix)?
            }
            CompOp::GaussianBlur {
                input,
                sigma_x,
                sigma_y,
            } => apply_gaussian_blur(self.cached_ref(*input), *sigma_x, *sigma_y)?,
            CompOp::PlanarWarp { input, homography } => {
                apply_planar_warp(self.cached_ref(*input), homography)?
            }
            CompOp::RotoMask {
                width,
                height,
                mask,
            } => rasterize_roto_mask(*width, *height, mask)?,
            CompOp::ApplyMask {
                input,
                mask,
                mode,
                invert,
                mix,
            } => apply_mask(
                self.cached_ref(*input),
                self.cached_ref(*mask),
                *mode,
                *invert,
                *mix,
            )?,
        };
        self.eval_count += 1;
        self.cache.insert(id, CacheEntry::Computed(img));
        Ok(())
    }

    /// Zero-intermediate Strymonas-fused 16 KB L1 stack-tile evaluation (`16x16` RGBA32F).
    ///
    /// Eliminates per-node intermediate `ImageRgba` heap allocations and `BTreeMap` clones
    /// while preserving bit-exact `f32` parity with [`CompGraph::eval`].
    pub fn eval_fused(&self, root: NodeId) -> Result<ImageRgba, GraphError> {
        self.eval_fused_inner(root, None)
    }

    /// Parallel variant of [`CompGraph::eval_fused`] executing independent fused tiles on `pool`.
    ///
    /// Output pixels are bit-exact across 1 and N workers because each tile computes identical
    /// floating-point operations into disjoint frame bands or stack tile buffers.
    pub fn eval_fused_with_pool(&self, root: NodeId, pool: &Pool) -> Result<ImageRgba, GraphError> {
        self.eval_fused_inner(root, Some(pool))
    }

    fn eval_fused_inner(&self, root: NodeId, pool: Option<&Pool>) -> Result<ImageRgba, GraphError> {
        let plan = FusedPlan::compile(&self.nodes, root)?;
        if plan.has_unfused_op || plan.path_ops > 256 || plan.max_transform_depth > 8 {
            return self.eval_unfused_readonly(root);
        }
        let w = plan.width;
        let h = plan.height;
        if w == 0 || h == 0 {
            return Ok(ImageRgba {
                width: w,
                height: h,
                pixels: Vec::new(),
            });
        }
        let mut pixels = vec![[0.0_f32; 4]; w * h];
        let tile_dim = if plan.max_transform_depth <= 1 { 16 } else { 8 };
        let tiles_x = w.div_ceil(tile_dim);
        let tiles_y = h.div_ceil(tile_dim);
        let total_tiles = tiles_x * tiles_y;

        match pool {
            Some(p) if p.size() > 1 && total_tiles > 1 => {
                let first_err: Mutex<Option<(usize, GraphError)>> = Mutex::new(None);
                if tiles_y >= p.size() {
                    let bands: Vec<Mutex<&mut [[f32; 4]]>> =
                        pixels.chunks_mut(tile_dim * w).map(Mutex::new).collect();
                    let plan_ref = &plan;
                    let bands_ref = &bands;
                    let err_ref = &first_err;
                    if let Err(idx) = p.parallel_for(tiles_y, |band_idx| {
                        let ty = band_idx * tile_dim;
                        let th = (h - ty).min(tile_dim);
                        let mut out_tile = [[0.0_f32; 4]; 16 * 16]; // 4,096 B in L1
                        let mut band = bands_ref[band_idx]
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        let mut tx = 0;
                        while tx < w {
                            let tw = (w - tx).min(tile_dim);
                            if let Err(err) = plan_ref.eval_tile_into(
                                plan_ref.root_idx,
                                tx,
                                ty,
                                tw,
                                th,
                                &mut out_tile[..tw * th],
                            ) {
                                record_first_err(err_ref, band_idx, err);
                                return;
                            }
                            copy_tile_to_frame(&mut band, w, tx, 0, tw, th, &out_tile[..tw * th]);
                            tx += tile_dim;
                        }
                    }) {
                        panic!("compositor fused tile worker panicked at band index {idx}");
                    }
                } else {
                    let dst_mutex = Mutex::new(pixels.as_mut_slice());
                    let plan_ref = &plan;
                    let dst_ref = &dst_mutex;
                    let err_ref = &first_err;
                    if let Err(idx) = p.parallel_for(total_tiles, |tile_idx| {
                        let tx = (tile_idx % tiles_x) * tile_dim;
                        let ty = (tile_idx / tiles_x) * tile_dim;
                        let tw = (w - tx).min(tile_dim);
                        let th = (h - ty).min(tile_dim);
                        let mut out_tile = [[0.0_f32; 4]; 16 * 16]; // 4,096 B in L1
                        if let Err(err) = plan_ref.eval_tile_into(
                            plan_ref.root_idx,
                            tx,
                            ty,
                            tw,
                            th,
                            &mut out_tile[..tw * th],
                        ) {
                            record_first_err(err_ref, tile_idx, err);
                            return;
                        }
                        let mut dst = dst_ref.lock().unwrap_or_else(PoisonError::into_inner);
                        copy_tile_to_frame(&mut dst, w, tx, ty, tw, th, &out_tile[..tw * th]);
                    }) {
                        panic!("compositor fused tile worker panicked at tile index {idx}");
                    }
                }
                if let Some((_, err)) = first_err
                    .into_inner()
                    .unwrap_or_else(PoisonError::into_inner)
                {
                    return Err(err);
                }
            }
            _ => {
                let mut out_tile = [[0.0_f32; 4]; 16 * 16]; // 4,096 B in L1
                let mut ty = 0;
                while ty < h {
                    let th = (h - ty).min(tile_dim);
                    let mut tx = 0;
                    while tx < w {
                        let tw = (w - tx).min(tile_dim);
                        plan.eval_tile_into(
                            plan.root_idx,
                            tx,
                            ty,
                            tw,
                            th,
                            &mut out_tile[..tw * th],
                        )?;
                        copy_tile_to_frame(&mut pixels, w, tx, ty, tw, th, &out_tile[..tw * th]);
                        tx += tile_dim;
                    }
                    ty += tile_dim;
                }
            }
        }
        Ok(ImageRgba {
            width: w,
            height: h,
            pixels,
        })
    }

    /// Zero-intermediate Strymonas-fused `32x32` RGBA8 stack-tile evaluation.
    ///
    /// Evaluates RGBA32F operations in L1 stack tiles and quantizes straight into a `32x32`
    /// RGBA8 stack tile (`4 KB`) before writing the final `Vec<[u8; 4]>`, avoiding both
    /// intermediate node buffers and a full-frame `f32` output allocation.
    pub fn eval_fused_rgba8(
        &self,
        root: NodeId,
    ) -> Result<(usize, usize, Vec<[u8; 4]>), GraphError> {
        self.eval_fused_rgba8_inner(root, None)
    }

    /// Parallel variant of [`CompGraph::eval_fused_rgba8`] executing independent `32x32` fused
    /// tiles on `pool`.
    ///
    /// Output pixels are bit-exact across 1 and N workers.
    pub fn eval_fused_rgba8_with_pool(
        &self,
        root: NodeId,
        pool: &Pool,
    ) -> Result<(usize, usize, Vec<[u8; 4]>), GraphError> {
        self.eval_fused_rgba8_inner(root, Some(pool))
    }

    fn eval_fused_rgba8_inner(
        &self,
        root: NodeId,
        pool: Option<&Pool>,
    ) -> Result<(usize, usize, Vec<[u8; 4]>), GraphError> {
        let plan = FusedPlan::compile(&self.nodes, root)?;
        if plan.has_unfused_op || plan.path_ops > 256 || plan.max_transform_depth > 8 {
            let img = self.eval_unfused_readonly(root)?;
            return Ok((img.width, img.height, img.to_rgba8()));
        }
        let w = plan.width;
        let h = plan.height;
        if w == 0 || h == 0 {
            return Ok((w, h, Vec::new()));
        }
        let mut out = vec![[0_u8; 4]; w * h];
        let sub_dim = if plan.max_transform_depth <= 1 { 16 } else { 8 };
        let tiles_x = w.div_ceil(32);
        let tiles_y = h.div_ceil(32);
        let total_tiles = tiles_x * tiles_y;

        match pool {
            Some(p) if p.size() > 1 && total_tiles > 1 => {
                let first_err: Mutex<Option<(usize, GraphError)>> = Mutex::new(None);
                if tiles_y >= p.size() {
                    let bands: Vec<Mutex<&mut [[u8; 4]]>> =
                        out.chunks_mut(32 * w).map(Mutex::new).collect();
                    let plan_ref = &plan;
                    let bands_ref = &bands;
                    let err_ref = &first_err;
                    if let Err(idx) = p.parallel_for(tiles_y, |band_idx| {
                        let ty32 = band_idx * 32;
                        let th32 = (h - ty32).min(32);
                        let mut f32_tile = [[0.0_f32; 4]; 16 * 16]; // 4,096 B in L1
                        let mut u8_tile = [[0_u8; 4]; 32 * 32]; // 4,096 B in L1 (32x32 RGBA8)
                        let mut band = bands_ref[band_idx]
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        let mut tx32 = 0;
                        while tx32 < w {
                            let tw32 = (w - tx32).min(32);
                            if let Err(err) = eval_fused_u8_tile(
                                plan_ref,
                                sub_dim,
                                (tx32, ty32, tw32, th32),
                                &mut f32_tile,
                                &mut u8_tile,
                            ) {
                                record_first_err(err_ref, band_idx, err);
                                return;
                            }
                            copy_tile_to_frame(
                                &mut band,
                                w,
                                tx32,
                                0,
                                tw32,
                                th32,
                                &u8_tile[..tw32 * th32],
                            );
                            tx32 += 32;
                        }
                    }) {
                        panic!("compositor fused RGBA8 tile worker panicked at band index {idx}");
                    }
                } else {
                    let dst_mutex = Mutex::new(out.as_mut_slice());
                    let plan_ref = &plan;
                    let dst_ref = &dst_mutex;
                    let err_ref = &first_err;
                    if let Err(idx) = p.parallel_for(total_tiles, |tile_idx| {
                        let tx32 = (tile_idx % tiles_x) * 32;
                        let ty32 = (tile_idx / tiles_x) * 32;
                        let tw32 = (w - tx32).min(32);
                        let th32 = (h - ty32).min(32);
                        let mut f32_tile = [[0.0_f32; 4]; 16 * 16]; // 4,096 B in L1
                        let mut u8_tile = [[0_u8; 4]; 32 * 32]; // 4,096 B in L1 (32x32 RGBA8)
                        if let Err(err) = eval_fused_u8_tile(
                            plan_ref,
                            sub_dim,
                            (tx32, ty32, tw32, th32),
                            &mut f32_tile,
                            &mut u8_tile,
                        ) {
                            record_first_err(err_ref, tile_idx, err);
                            return;
                        }
                        let mut dst = dst_ref.lock().unwrap_or_else(PoisonError::into_inner);
                        copy_tile_to_frame(
                            &mut dst,
                            w,
                            tx32,
                            ty32,
                            tw32,
                            th32,
                            &u8_tile[..tw32 * th32],
                        );
                    }) {
                        panic!("compositor fused RGBA8 tile worker panicked at tile index {idx}");
                    }
                }
                if let Some((_, err)) = first_err
                    .into_inner()
                    .unwrap_or_else(PoisonError::into_inner)
                {
                    return Err(err);
                }
            }
            _ => {
                let mut f32_tile = [[0.0_f32; 4]; 16 * 16]; // 4,096 B in L1
                let mut u8_tile = [[0_u8; 4]; 32 * 32]; // 4,096 B in L1 (32x32 RGBA8)
                let mut ty32 = 0;
                while ty32 < h {
                    let th32 = (h - ty32).min(32);
                    let mut tx32 = 0;
                    while tx32 < w {
                        let tw32 = (w - tx32).min(32);
                        eval_fused_u8_tile(
                            &plan,
                            sub_dim,
                            (tx32, ty32, tw32, th32),
                            &mut f32_tile,
                            &mut u8_tile,
                        )?;
                        copy_tile_to_frame(
                            &mut out,
                            w,
                            tx32,
                            ty32,
                            tw32,
                            th32,
                            &u8_tile[..tw32 * th32],
                        );
                        tx32 += 32;
                    }
                    ty32 += 32;
                }
            }
        }
        Ok((w, h, out))
    }

    fn eval_unfused_readonly(&self, root: NodeId) -> Result<ImageRgba, GraphError> {
        let mut vis = BTreeMap::new();
        check_cycle(root, &self.nodes, &mut vis)?;
        let mut temp: BTreeMap<NodeId, ImageRgba> = BTreeMap::new();
        ensure_readonly_rec(root, &self.nodes, &mut temp)?;
        if let Some(img) = temp.remove(&root) {
            return Ok(img);
        }
        match self.nodes.get(&root) {
            Some(CompOp::Source(img)) => Ok(img.clone()),
            _ => Err(GraphError::MissingNode(root)),
        }
    }

    #[must_use]
    pub fn eval_count(&self) -> usize {
        self.eval_count
    }
}

fn readonly_ref<'a>(
    id: NodeId,
    nodes: &'a BTreeMap<NodeId, CompOp>,
    memo: &'a BTreeMap<NodeId, ImageRgba>,
) -> &'a ImageRgba {
    if let Some(img) = memo.get(&id) {
        return img;
    }
    match nodes.get(&id) {
        Some(CompOp::Source(img)) => img,
        _ => unreachable!("node must be evaluated before readonly_ref"),
    }
}

fn ensure_readonly_rec(
    id: NodeId,
    nodes: &BTreeMap<NodeId, CompOp>,
    memo: &mut BTreeMap<NodeId, ImageRgba>,
) -> Result<(), GraphError> {
    if memo.contains_key(&id) {
        return Ok(());
    }
    let op = nodes.get(&id).ok_or(GraphError::MissingNode(id))?;
    let deps: [Option<NodeId>; 2] = match op {
        CompOp::Source(_) => return Ok(()),
        CompOp::RotoMask { .. } => [None, None],
        CompOp::ChromaKey { input, .. }
        | CompOp::ColorGrade { input, .. }
        | CompOp::OcioTransform { input, .. }
        | CompOp::Lut3D { input, .. }
        | CompOp::GaussianBlur { input, .. }
        | CompOp::PlanarWarp { input, .. } => [Some(*input), None],
        CompOp::TransformOver { bg, fg, .. } | CompOp::Merge { bg, fg, .. } => {
            [Some(*bg), Some(*fg)]
        }
        CompOp::ApplyMask { input, mask, .. } => [Some(*input), Some(*mask)],
    };
    for dep in deps.into_iter().flatten() {
        ensure_readonly_rec(dep, nodes, memo)?;
    }
    let img =
        match op {
            CompOp::Source(_) => unreachable!("handled above"),
            CompOp::ChromaKey { input, params } => {
                apply_chroma_key(readonly_ref(*input, nodes, memo), params)
            }
            CompOp::ColorGrade { input, grade } => {
                apply_color_grade(readonly_ref(*input, nodes, memo), grade)
            }
            CompOp::TransformOver { bg, fg, dx, dy } => readonly_ref(*bg, nodes, memo)
                .composite_over(readonly_ref(*fg, nodes, memo), *dx, *dy)?,
            CompOp::OcioTransform { input, spec } => {
                apply_ocio_transform(readonly_ref(*input, nodes, memo), spec)?
            }
            CompOp::Lut3D {
                input,
                lut,
                interpolation,
            } => apply_lut3d(readonly_ref(*input, nodes, memo), lut, *interpolation)?,
            CompOp::Merge { bg, fg, mode, mix } => readonly_ref(*bg, nodes, memo).merge_with(
                readonly_ref(*fg, nodes, memo),
                *mode,
                *mix,
            )?,
            CompOp::GaussianBlur {
                input,
                sigma_x,
                sigma_y,
            } => apply_gaussian_blur(readonly_ref(*input, nodes, memo), *sigma_x, *sigma_y)?,
            CompOp::PlanarWarp { input, homography } => {
                apply_planar_warp(readonly_ref(*input, nodes, memo), homography)?
            }
            CompOp::RotoMask {
                width,
                height,
                mask,
            } => rasterize_roto_mask(*width, *height, mask)?,
            CompOp::ApplyMask {
                input,
                mask,
                mode,
                invert,
                mix,
            } => apply_mask(
                readonly_ref(*input, nodes, memo),
                readonly_ref(*mask, nodes, memo),
                *mode,
                *invert,
                *mix,
            )?,
        };
    memo.insert(id, img);
    Ok(())
}

enum PointOp {
    ChromaKey {
        screen_rgb: [f32; 3],
        tol_low: f32,
        denom: f32,
        spill: f32,
    },
    ColorGrade {
        lift: [f32; 3],
        gain: [f32; 3],
        saturation: f32,
        exp_mul: f32,
        inv_gamma: [f32; 3],
    },
}

enum FusedInst<'a> {
    Source(&'a ImageRgba),
    PointChain {
        src_base: usize,
        op_start: usize,
        op_len: usize,
    },
    TransformOver {
        bg: usize,
        fg: usize,
        dx: f64,
        dy: f64,
    },
}

struct FusedPlan<'a> {
    insts: Vec<FusedInst<'a>>,
    point_ops: Vec<PointOp>,
    root_idx: usize,
    width: usize,
    height: usize,
    path_ops: usize,
    max_transform_depth: usize,
    has_unfused_op: bool,
}

impl<'a> FusedPlan<'a> {
    fn compile(nodes: &'a BTreeMap<NodeId, CompOp>, root: NodeId) -> Result<Self, GraphError> {
        let mut state: BTreeMap<NodeId, u8> = BTreeMap::new();
        let mut stack = vec![(root, false)];
        let mut order = Vec::new();
        let mut has_unfused_op = false;
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                order.push(id);
            } else {
                match state.get(&id).copied() {
                    Some(1) => return Err(GraphError::CycleDetected),
                    Some(2) => continue,
                    _ => {}
                }
                let op = nodes.get(&id).ok_or(GraphError::MissingNode(id))?;
                state.insert(id, 1);
                stack.push((id, true));
                match op {
                    CompOp::Source(_) => {}
                    CompOp::RotoMask { .. } => {
                        has_unfused_op = true;
                    }
                    CompOp::ChromaKey { input, .. } | CompOp::ColorGrade { input, .. } => {
                        if state.get(input).copied() == Some(1) {
                            return Err(GraphError::CycleDetected);
                        }
                        stack.push((*input, false));
                    }
                    CompOp::OcioTransform { input, .. }
                    | CompOp::Lut3D { input, .. }
                    | CompOp::GaussianBlur { input, .. }
                    | CompOp::PlanarWarp { input, .. } => {
                        has_unfused_op = true;
                        if state.get(input).copied() == Some(1) {
                            return Err(GraphError::CycleDetected);
                        }
                        stack.push((*input, false));
                    }
                    CompOp::TransformOver { bg, fg, .. } => {
                        if state.get(fg).copied() == Some(1) || state.get(bg).copied() == Some(1) {
                            return Err(GraphError::CycleDetected);
                        }
                        stack.push((*fg, false));
                        stack.push((*bg, false));
                    }
                    CompOp::Merge { bg, fg, .. } => {
                        has_unfused_op = true;
                        if state.get(fg).copied() == Some(1) || state.get(bg).copied() == Some(1) {
                            return Err(GraphError::CycleDetected);
                        }
                        stack.push((*fg, false));
                        stack.push((*bg, false));
                    }
                    CompOp::ApplyMask { input, mask, .. } => {
                        has_unfused_op = true;
                        if state.get(mask).copied() == Some(1)
                            || state.get(input).copied() == Some(1)
                        {
                            return Err(GraphError::CycleDetected);
                        }
                        stack.push((*mask, false));
                        stack.push((*input, false));
                    }
                }
            }
            if expanded {
                state.insert(id, 2);
            }
        }

        if has_unfused_op {
            return Ok(Self {
                insts: Vec::new(),
                point_ops: Vec::new(),
                root_idx: 0,
                width: 0,
                height: 0,
                path_ops: 0,
                max_transform_depth: 0,
                has_unfused_op: true,
            });
        }

        let mut id_to_idx: BTreeMap<NodeId, usize> = BTreeMap::new();
        let mut insts = Vec::with_capacity(order.len());
        let mut point_ops = Vec::new();
        let mut ops_cost: Vec<usize> = Vec::with_capacity(order.len());
        let mut t_depth: Vec<usize> = Vec::with_capacity(order.len());
        let mut dims: Option<(usize, usize)> = None;

        for id in order {
            if id_to_idx.contains_key(&id) {
                continue;
            }
            let op = &nodes[&id];
            let (inst, cost, depth) = match op {
                CompOp::Source(img) => {
                    if let Some((w, h)) = dims {
                        if w != img.width || h != img.height {
                            return Err(GraphError::Image(ImageError::InvalidDimensions));
                        }
                    } else {
                        dims = Some((img.width, img.height));
                    }
                    (FusedInst::Source(img), 1usize, 0usize)
                }
                CompOp::ChromaKey { input, params } => {
                    let src = id_to_idx[input];
                    let pop = PointOp::ChromaKey {
                        screen_rgb: params.screen_rgb,
                        tol_low: params.tolerance_low,
                        denom: (params.tolerance_high - params.tolerance_low).max(1e-5),
                        spill: params.spill_suppress.clamp(0.0, 1.0),
                    };
                    let inst = match &insts[src] {
                        FusedInst::PointChain {
                            src_base,
                            op_start,
                            op_len,
                        } if *op_start + *op_len == point_ops.len() => {
                            let sb = *src_base;
                            let os = *op_start;
                            let ol = *op_len + 1;
                            point_ops.push(pop);
                            FusedInst::PointChain {
                                src_base: sb,
                                op_start: os,
                                op_len: ol,
                            }
                        }
                        _ => {
                            let os = point_ops.len();
                            point_ops.push(pop);
                            FusedInst::PointChain {
                                src_base: src,
                                op_start: os,
                                op_len: 1,
                            }
                        }
                    };
                    (inst, ops_cost[src].saturating_add(1), t_depth[src])
                }
                CompOp::ColorGrade { input, grade } => {
                    let src = id_to_idx[input];
                    let pop = PointOp::ColorGrade {
                        lift: grade.lift,
                        gain: grade.gain,
                        saturation: grade.saturation,
                        exp_mul: 2.0_f32.powf(grade.exposure_stops),
                        inv_gamma: [
                            1.0 / grade.gamma[0].max(1e-4),
                            1.0 / grade.gamma[1].max(1e-4),
                            1.0 / grade.gamma[2].max(1e-4),
                        ],
                    };
                    let inst = match &insts[src] {
                        FusedInst::PointChain {
                            src_base,
                            op_start,
                            op_len,
                        } if *op_start + *op_len == point_ops.len() => {
                            let sb = *src_base;
                            let os = *op_start;
                            let ol = *op_len + 1;
                            point_ops.push(pop);
                            FusedInst::PointChain {
                                src_base: sb,
                                op_start: os,
                                op_len: ol,
                            }
                        }
                        _ => {
                            let os = point_ops.len();
                            point_ops.push(pop);
                            FusedInst::PointChain {
                                src_base: src,
                                op_start: os,
                                op_len: 1,
                            }
                        }
                    };
                    (inst, ops_cost[src].saturating_add(1), t_depth[src])
                }
                CompOp::TransformOver { bg, fg, dx, dy } => {
                    let bi = id_to_idx[bg];
                    let fi = id_to_idx[fg];
                    let d = t_depth[bi].max(t_depth[fi]).saturating_add(1);
                    (
                        FusedInst::TransformOver {
                            bg: bi,
                            fg: fi,
                            dx: *dx,
                            dy: *dy,
                        },
                        ops_cost[bi].saturating_add(ops_cost[fi]).saturating_add(1),
                        d,
                    )
                }
                CompOp::OcioTransform { .. }
                | CompOp::Lut3D { .. }
                | CompOp::Merge { .. }
                | CompOp::GaussianBlur { .. }
                | CompOp::PlanarWarp { .. }
                | CompOp::RotoMask { .. }
                | CompOp::ApplyMask { .. } => {
                    unreachable!("handled by has_unfused_op early return")
                }
            };
            let idx = insts.len();
            id_to_idx.insert(id, idx);
            insts.push(inst);
            ops_cost.push(cost);
            t_depth.push(depth);
        }

        let (width, height) = dims.ok_or(GraphError::MissingNode(root))?;
        let root_idx = id_to_idx[&root];
        Ok(Self {
            insts,
            point_ops,
            root_idx,
            width,
            height,
            path_ops: ops_cost[root_idx],
            max_transform_depth: t_depth[root_idx],
            has_unfused_op: false,
        })
    }

    fn eval_tile_into(
        &self,
        inst_idx: usize,
        x0: usize,
        y0: usize,
        tw: usize,
        th: usize,
        out: &mut [[f32; 4]],
    ) -> Result<(), GraphError> {
        match &self.insts[inst_idx] {
            FusedInst::Source(img) => {
                let w = img.width;
                for ly in 0..th {
                    let src_row = (y0 + ly) * w + x0;
                    let dst_row = ly * tw;
                    out[dst_row..dst_row + tw].copy_from_slice(&img.pixels[src_row..src_row + tw]);
                }
                Ok(())
            }
            FusedInst::PointChain {
                src_base,
                op_start,
                op_len,
            } => {
                self.eval_tile_into(*src_base, x0, y0, tw, th, out)?;
                let ops = &self.point_ops[*op_start..*op_start + *op_len];
                for op in ops {
                    apply_point_op_tile(op, out);
                }
                Ok(())
            }
            FusedInst::TransformOver { bg, fg, dx, dy } => {
                let bg_is_source = matches!(&self.insts[*bg], FusedInst::Source(_));
                if !bg_is_source {
                    self.eval_tile_into(*bg, x0, y0, tw, th, out)?;
                }
                let w = self.width;
                let h = self.height;
                let max_x = (w - 1) as f64;
                let max_y = (h - 1) as f64;
                let hi_x = w as f64 - 0.5;
                let hi_y = h as f64 - 0.5;

                let mut fx_min = usize::MAX;
                let mut fx_max = 0usize;
                for lx in 0..tw {
                    let sx = (x0 + lx) as f64 - *dx;
                    if (-0.5..=hi_x).contains(&sx) {
                        let px0 = sx.clamp(0.0, max_x).floor() as usize;
                        let px1 = (px0 + 1).min(w - 1);
                        fx_min = fx_min.min(px0);
                        fx_max = fx_max.max(px1);
                    }
                }

                let mut fy_min = usize::MAX;
                let mut fy_max = 0usize;
                for ly in 0..th {
                    let sy = (y0 + ly) as f64 - *dy;
                    if (-0.5..=hi_y).contains(&sy) {
                        let py0 = sy.clamp(0.0, max_y).floor() as usize;
                        let py1 = (py0 + 1).min(h - 1);
                        fy_min = fy_min.min(py0);
                        fy_max = fy_max.max(py1);
                    }
                }

                if fx_min > fx_max || fy_min > fy_max {
                    if let FusedInst::Source(bg_img) = &self.insts[*bg] {
                        for ly in 0..th {
                            let src_row = (y0 + ly) * w + x0;
                            let dst_row = ly * tw;
                            for lx in 0..tw {
                                let bgp = bg_img.pixels[src_row + lx];
                                out[dst_row + lx] = over(bgp, [0.0; 4]);
                            }
                        }
                    } else {
                        for bgp in out.iter_mut() {
                            *bgp = over(*bgp, [0.0; 4]);
                        }
                    }
                    return Ok(());
                }

                let fw = fx_max - fx_min + 1;
                let fh = fy_max - fy_min + 1;
                // 18x18 * 16 B = 5,184 B in L1 stack
                let mut fg_tile = [[0.0_f32; 4]; 18 * 18];
                debug_assert!(fw * fh <= fg_tile.len());
                self.eval_tile_into(*fg, fx_min, fy_min, fw, fh, &mut fg_tile[..fw * fh])?;

                let mut x_taps = [(false, 0usize, 0usize, 0.0_f32); 16];
                for (lx, tap) in x_taps.iter_mut().enumerate().take(tw) {
                    let sx = (x0 + lx) as f64 - *dx;
                    if (-0.5..=hi_x).contains(&sx) {
                        let fx = sx.clamp(0.0, max_x);
                        let px0 = fx.floor() as usize;
                        let px1 = (px0 + 1).min(w - 1);
                        *tap = (true, px0 - fx_min, px1 - fx_min, (fx - px0 as f64) as f32);
                    }
                }

                let bg_pixels = if let FusedInst::Source(bg_img) = &self.insts[*bg] {
                    Some(bg_img.pixels.as_slice())
                } else {
                    None
                };

                for ly in 0..th {
                    let sy = (y0 + ly) as f64 - *dy;
                    let y_in = (-0.5..=hi_y).contains(&sy);
                    let (ry0, ry1, ty) = if y_in {
                        let fy = sy.clamp(0.0, max_y);
                        let py0 = fy.floor() as usize;
                        let py1 = (py0 + 1).min(h - 1);
                        (py0 - fy_min, py1 - fy_min, (fy - py0 as f64) as f32)
                    } else {
                        (0, 0, 0.0_f32)
                    };
                    let row_off = ly * tw;
                    let bg_row = (y0 + ly) * w + x0;
                    for lx in 0..tw {
                        let bgp = match bg_pixels {
                            Some(pxs) => pxs[bg_row + lx],
                            None => out[row_off + lx],
                        };
                        let (x_in, rx0, rx1, tx) = x_taps[lx];
                        let fgp = if y_in && x_in {
                            let p00 = fg_tile[ry0 * fw + rx0];
                            let p10 = fg_tile[ry0 * fw + rx1];
                            let p01 = fg_tile[ry1 * fw + rx0];
                            let p11 = fg_tile[ry1 * fw + rx1];
                            bilinear([p00, p10, p01, p11], tx, ty)
                        } else {
                            [0.0, 0.0, 0.0, 0.0]
                        };
                        out[row_off + lx] = over(bgp, fgp);
                    }
                }
                Ok(())
            }
        }
    }
}

#[inline]
fn apply_point_op_tile(op: &PointOp, out: &mut [[f32; 4]]) {
    match op {
        PointOp::ChromaKey {
            screen_rgb,
            tol_low,
            denom,
            spill,
        } => {
            let sr = screen_rgb[0];
            let sg = screen_rgb[1];
            let sb = screen_rgb[2];
            let tl = *tol_low;
            let dn = *denom;
            let sp = *spill;
            for p in out.iter_mut() {
                let dr = p[0] - sr;
                let dg = p[1] - sg;
                let db = p[2] - sb;
                let dist = (dr * dr + dg * dg + db * db).sqrt();
                let raw_alpha = ((dist - tl) / dn).clamp(0.0, 1.0);
                let alpha = raw_alpha * raw_alpha * (3.0 - 2.0 * raw_alpha);
                let rb_limit = 0.5 * (p[0] + p[2]);
                let g = if p[1] > rb_limit {
                    p[1] - (p[1] - rb_limit) * sp
                } else {
                    p[1]
                };
                *p = [
                    p[0].clamp(0.0, 1.0),
                    g.clamp(0.0, 1.0),
                    p[2].clamp(0.0, 1.0),
                    (p[3] * alpha).clamp(0.0, 1.0),
                ];
            }
        }
        PointOp::ColorGrade {
            lift,
            gain,
            saturation,
            exp_mul,
            inv_gamma,
        } => {
            let em = *exp_mul;
            let sat = *saturation;
            let [l0, l1, l2] = *lift;
            let [g0, g1, g2] = *gain;
            let [ig0, ig1, ig2] = *inv_gamma;
            for p in out.iter_mut() {
                let b0 = ((p[0] * em * g0) + l0).clamp(0.0, 100.0);
                let b1 = ((p[1] * em * g1) + l1).clamp(0.0, 100.0);
                let b2 = ((p[2] * em * g2) + l2).clamp(0.0, 100.0);
                let c0 = if ig0 == 1.0 {
                    b0.clamp(0.0, 1.0)
                } else {
                    b0.powf(ig0).clamp(0.0, 1.0)
                };
                let c1 = if ig1 == 1.0 {
                    b1.clamp(0.0, 1.0)
                } else {
                    b1.powf(ig1).clamp(0.0, 1.0)
                };
                let c2 = if ig2 == 1.0 {
                    b2.clamp(0.0, 1.0)
                } else {
                    b2.powf(ig2).clamp(0.0, 1.0)
                };
                let luma = 0.2126 * c0 + 0.7152 * c1 + 0.0722 * c2;
                p[0] = (luma + (c0 - luma) * sat).clamp(0.0, 1.0);
                p[1] = (luma + (c1 - luma) * sat).clamp(0.0, 1.0);
                p[2] = (luma + (c2 - luma) * sat).clamp(0.0, 1.0);
            }
        }
    }
}

#[inline]
fn copy_tile_to_frame<T: Copy>(
    dst: &mut [T],
    frame_w: usize,
    tx: usize,
    ty: usize,
    tw: usize,
    th: usize,
    tile: &[T],
) {
    for ly in 0..th {
        let dst_row = (ty + ly) * frame_w + tx;
        let src_row = ly * tw;
        dst[dst_row..dst_row + tw].copy_from_slice(&tile[src_row..src_row + tw]);
    }
}

fn record_first_err(slot: &Mutex<Option<(usize, GraphError)>>, idx: usize, err: GraphError) {
    let mut g = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if g.as_ref().is_none_or(|(prev, _)| idx < *prev) {
        *g = Some((idx, err));
    }
}

fn eval_fused_u8_tile(
    plan: &FusedPlan<'_>,
    sub_dim: usize,
    (tx32, ty32, tw32, th32): (usize, usize, usize, usize),
    f32_tile: &mut [[f32; 4]; 16 * 16],
    u8_tile: &mut [[u8; 4]; 32 * 32],
) -> Result<(), GraphError> {
    let mut sy = 0;
    while sy < th32 {
        let sh = (th32 - sy).min(sub_dim);
        let mut sx = 0;
        while sx < tw32 {
            let sw = (tw32 - sx).min(sub_dim);
            plan.eval_tile_into(
                plan.root_idx,
                tx32 + sx,
                ty32 + sy,
                sw,
                sh,
                &mut f32_tile[..sw * sh],
            )?;
            for ly in 0..sh {
                let src_row = ly * sw;
                let dst_row = (sy + ly) * tw32 + sx;
                for lx in 0..sw {
                    let p = f32_tile[src_row + lx];
                    u8_tile[dst_row + lx] = [
                        (p[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                        (p[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                        (p[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                        (p[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                    ];
                }
            }
            sx += sub_dim;
        }
        sy += sub_dim;
    }
    Ok(())
}

fn check_cycle(
    id: NodeId,
    nodes: &BTreeMap<NodeId, CompOp>,
    state: &mut BTreeMap<NodeId, u8>,
) -> Result<(), GraphError> {
    check_cycle_with_override(id, nodes, None, state)
}

fn check_cycle_with_override(
    id: NodeId,
    nodes: &BTreeMap<NodeId, CompOp>,
    override_op: Option<(NodeId, &CompOp)>,
    state: &mut BTreeMap<NodeId, u8>,
) -> Result<(), GraphError> {
    match state.get(&id).copied() {
        Some(1) => return Err(GraphError::CycleDetected),
        Some(2) => return Ok(()),
        _ => {}
    }
    let op = match override_op {
        Some((oid, oop)) if oid == id => oop,
        _ => nodes.get(&id).ok_or(GraphError::MissingNode(id))?,
    };
    state.insert(id, 1);
    match op {
        CompOp::Source(_) | CompOp::RotoMask { .. } => {}
        CompOp::ChromaKey { input, .. }
        | CompOp::ColorGrade { input, .. }
        | CompOp::OcioTransform { input, .. }
        | CompOp::Lut3D { input, .. }
        | CompOp::GaussianBlur { input, .. }
        | CompOp::PlanarWarp { input, .. } => {
            check_cycle_with_override(*input, nodes, override_op, state)?;
        }
        CompOp::TransformOver { bg, fg, .. } | CompOp::Merge { bg, fg, .. } => {
            check_cycle_with_override(*bg, nodes, override_op, state)?;
            check_cycle_with_override(*fg, nodes, override_op, state)?;
        }
        CompOp::ApplyMask { input, mask, .. } => {
            check_cycle_with_override(*input, nodes, override_op, state)?;
            check_cycle_with_override(*mask, nodes, override_op, state)?;
        }
    }
    state.insert(id, 2);
    Ok(())
}
