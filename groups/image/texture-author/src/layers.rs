//! Linear PBR layer stack, blend modes, procedural smart wear authoring, and serialization.

use std::fmt;

use crate::mesh_paint::PaintError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlendMode {
    Normal,
    Multiply,
    Add,
    Overlay,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PbrLayer {
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub albedo: Vec<[f32; 4]>,
    pub roughness: Vec<f32>,
    pub metallic: Vec<f32>,
    pub mask: Vec<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmartWearParams {
    pub edge_curvature_gain: f32,
    pub cavity_ao_gain: f32,
    pub wear_albedo: [f32; 3],
    pub wear_roughness: f32,
    pub wear_metallic: f32,
    pub cavity_albedo: [f32; 3],
    pub cavity_roughness: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlattenedPbrMap {
    pub width: usize,
    pub height: usize,
    pub albedo: Vec<[f32; 4]>,
    pub roughness: Vec<f32>,
    pub metallic: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackError {
    DimensionMismatch,
    LayerLimitExceeded,
    InvalidParameter(&'static str),
}

impl fmt::Display for StackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionMismatch => write!(f, "layer dimensions do not match stack"),
            Self::LayerLimitExceeded => write!(f, "layer count exceeds max_layers"),
            Self::InvalidParameter(m) => write!(f, "invalid stack parameter: {m}"),
        }
    }
}

impl std::error::Error for StackError {}

impl PbrLayer {
    pub fn solid(
        name: &str,
        width: usize,
        height: usize,
        albedo: [f32; 4],
        roughness: f32,
        metallic: f32,
    ) -> Result<Self, PaintError> {
        if width == 0 || height == 0 {
            return Err(PaintError::InvalidDimensions);
        }
        let n = width * height;
        Ok(Self {
            name: name.to_string(),
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            albedo: vec![albedo; n],
            roughness: vec![roughness; n],
            metallic: vec![metallic; n],
            mask: vec![1.0; n],
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaterialStack {
    pub width: usize,
    pub height: usize,
    pub max_layers: usize,
    pub layers: Vec<PbrLayer>,
}

impl MaterialStack {
    pub fn new(width: usize, height: usize, max_layers: usize, max_dim: usize) -> Result<Self, PaintError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(PaintError::InvalidDimensions);
        }
        Ok(Self {
            width,
            height,
            max_layers,
            layers: Vec::new(),
        })
    }

    pub fn push_layer(&mut self, layer: PbrLayer) -> Result<(), StackError> {
        if self.layers.len() >= self.max_layers {
            return Err(StackError::LayerLimitExceeded);
        }
        let n = self.width * self.height;
        if layer.albedo.len() != n
            || layer.roughness.len() != n
            || layer.metallic.len() != n
            || layer.mask.len() != n
        {
            return Err(StackError::DimensionMismatch);
        }
        if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
            return Err(StackError::InvalidParameter("opacity"));
        }
        self.layers.push(layer);
        Ok(())
    }

    pub fn add_smart_wear_layer(
        &mut self,
        name: &str,
        curvature: &[f32],
        ao: &[f32],
        island_mask: &[u32],
        params: &SmartWearParams,
    ) -> Result<(), StackError> {
        let n = self.width * self.height;
        if curvature.len() != n || ao.len() != n || island_mask.len() != n {
            return Err(StackError::DimensionMismatch);
        }
        let mut albedo = vec![[0.0, 0.0, 0.0, 1.0]; n];
        let mut roughness = vec![0.5; n];
        let mut metallic = vec![0.0; n];
        let mut mask = vec![0.0; n];

        for i in 0..n {
            if island_mask[i] == 0 {
                continue;
            }
            let edge_w = (curvature[i].max(0.0) * params.edge_curvature_gain).clamp(0.0, 1.0);
            let cavity_w = ((1.0 - ao[i]).max(0.0) * params.cavity_ao_gain).clamp(0.0, 1.0);
            let combined = (edge_w + cavity_w * (1.0 - edge_w)).clamp(0.0, 1.0);
            if combined <= 0.0 {
                continue;
            }
            let e_share = edge_w / combined;
            let c_share = 1.0 - e_share;
            albedo[i] = [
                params.wear_albedo[0] * e_share + params.cavity_albedo[0] * c_share,
                params.wear_albedo[1] * e_share + params.cavity_albedo[1] * c_share,
                params.wear_albedo[2] * e_share + params.cavity_albedo[2] * c_share,
                1.0,
            ];
            roughness[i] = params.wear_roughness * e_share + params.cavity_roughness * c_share;
            metallic[i] = params.wear_metallic * e_share;
            mask[i] = combined;
        }

        self.push_layer(PbrLayer {
            name: name.to_string(),
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            albedo,
            roughness,
            metallic,
            mask,
        })
    }

    pub fn flatten(&self) -> FlattenedPbrMap {
        let n = self.width * self.height;
        let mut albedo = vec![[0.0_f32, 0.0, 0.0, 1.0]; n];
        let mut roughness = vec![0.5_f32; n];
        let mut metallic = vec![0.0_f32; n];

        for layer in &self.layers {
            if !layer.visible || layer.opacity <= 0.0 {
                continue;
            }
            for i in 0..n {
                let w = (layer.opacity * layer.mask[i] * layer.albedo[i][3]).clamp(0.0, 1.0);
                if w <= 0.0 {
                    continue;
                }
                let base = albedo[i];
                let src = layer.albedo[i];
                for ch in 0..3 {
                    let blended = blend_scalar(layer.blend_mode, base[ch], src[ch]);
                    albedo[i][ch] = (base[ch] * (1.0 - w) + blended * w).clamp(0.0, 1.0);
                }
                albedo[i][3] = (base[3] * (1.0 - w) + src[3] * w).clamp(0.0, 1.0);
                roughness[i] = (roughness[i] * (1.0 - w) + layer.roughness[i] * w).clamp(0.0, 1.0);
                metallic[i] = (metallic[i] * (1.0 - w) + layer.metallic[i] * w).clamp(0.0, 1.0);
            }
        }

        FlattenedPbrMap {
            width: self.width,
            height: self.height,
            albedo,
            roughness,
            metallic,
        }
    }
}

#[inline]
#[must_use]
pub fn blend_scalar(mode: BlendMode, dst: f32, src: f32) -> f32 {
    match mode {
        BlendMode::Normal => src,
        BlendMode::Multiply => dst * src,
        BlendMode::Add => (dst + src).clamp(0.0, 1.0),
        BlendMode::Overlay => {
            if dst < 0.5 {
                (2.0 * dst * src).clamp(0.0, 1.0)
            } else {
                (1.0 - 2.0 * (1.0 - dst) * (1.0 - src)).clamp(0.0, 1.0)
            }
        }
    }
}

#[must_use]
pub fn linear_to_srgb_u8(v: f32) -> u8 {
    let c = v.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}
