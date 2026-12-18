//! Versioned file-protocol request/response codec, unified [`ColorPipeline`] interface
//! (native OpenColorIO 2.6.0, pure-Rust OCIO views, and 3D LUTs), and PPM review image writer (`bwcol 1`).

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::boundary::{
    BoundaryError, MAX_BUFFER_PIXELS, MAX_IMAGE_HEIGHT, MAX_IMAGE_WIDTH, parse_intent,
    validate_identifier, validate_request,
};
use crate::hash::sha256_hex;
use crate::icc::{parse_icc_profile, transform_rgb_icc};
use crate::linear::linear_to_srgb_u8;
use crate::ocio::{Lut3D, OcioViewConfig, WorkingSpace, apply_ocio_view};
use crate::ocio_lut::{
    BakedLut3D, DEFAULT_ACES_DISPLAY, DEFAULT_ACES_VIEW_SDR_REC709, LutDomain,
    MAX_BAKED_LUT3D_SIZE, MIN_BAKED_LUT3D_SIZE, create_display_view_processor,
    rgba32f_to_rgba8_clamped,
};
use crate::ocio_native::{
    BUILTIN_STUDIO_CONFIG_V5, OcioConfig, OcioNativeError, OcioStaticCpuProcessor,
    TransformDirection, ocio_colorspace_name,
};

pub const PROTOCOL_MAGIC: &[u8; 8] = b"BWCOL_v1";

#[derive(Debug, Clone, PartialEq)]
pub struct ServiceResponse {
    pub width: u32,
    pub height: u32,
    pub float_rgb: Vec<[f32; 3]>,
    pub code_rgb: Vec<[u8; 3]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceError {
    Boundary(BoundaryError),
    Codec(String),
    OcioNative(OcioNativeError),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Boundary(e) => write!(f, "{e}"),
            Self::Codec(m) => write!(f, "color service codec error: {m}"),
            Self::OcioNative(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<BoundaryError> for ServiceError {
    fn from(err: BoundaryError) -> Self {
        Self::Boundary(err)
    }
}

impl From<OcioNativeError> for ServiceError {
    fn from(err: OcioNativeError) -> Self {
        Self::OcioNative(err)
    }
}

/// Identifies which execution backend backs a compiled [`ColorPipeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorPipelineBackend {
    RustView,
    OcioNative,
    BakedLut3D,
    CubeLut3D,
}

/// Pure value specification for constructing a [`ColorPipeline`].
///
/// Derives `Debug + Clone + PartialEq` so graph nodes (e.g. `compositor::CompOp`)
/// can store color transforms by value without embedding FFI handles.
#[derive(Debug, Clone, PartialEq)]
pub enum ColorPipelineSpec {
    /// Pure-Rust OCIO view transform (`OcioViewConfig`).
    RustView(OcioViewConfig),
    /// Native OpenColorIO 2.6.0 built-in Display/View transform.
    OcioNativeDisplayView {
        config_uri: String,
        src_colorspace: String,
        display: String,
        view: String,
        direction: TransformDirection,
    },
    /// Native OpenColorIO 2.6.0 built-in ColorSpace-to-ColorSpace transform.
    OcioNativeColorSpace {
        config_uri: String,
        src_colorspace: String,
        dst_colorspace: String,
    },
    /// Deterministic baked 3D LUT (`BakedLut3D`) with trilinear or tetrahedral interpolation.
    BakedLut3D { lut: BakedLut3D, tetrahedral: bool },
    /// Pure-Rust `.cube` 3D LUT (`Lut3D`) with trilinear interpolation.
    CubeLut3D(Lut3D),
}

impl ColorPipelineSpec {
    /// Canonical native OpenColorIO 2.6.0 ACES 2.0 SDR Rec.709 display transform
    /// (`ocio://studio-config-v5.0.0_aces-v2.1_ocio-v2.6`, `sRGB - Display`,
    /// `ACES 2.0 - SDR 100 nits (Rec.709)`).
    #[must_use]
    pub fn ocio_aces_srgb_display(working_space: WorkingSpace) -> Self {
        Self::OcioNativeDisplayView {
            config_uri: BUILTIN_STUDIO_CONFIG_V5.to_string(),
            src_colorspace: ocio_colorspace_name(working_space).to_string(),
            display: DEFAULT_ACES_DISPLAY.to_string(),
            view: DEFAULT_ACES_VIEW_SDR_REC709.to_string(),
            direction: TransformDirection::Forward,
        }
    }

    /// Native OpenColorIO 2.6.0 Display/View transform from any built-in OCIO config URI.
    #[must_use]
    pub fn ocio_display_view(
        config_uri: impl Into<String>,
        src_colorspace: impl Into<String>,
        display: impl Into<String>,
        view: impl Into<String>,
        direction: TransformDirection,
    ) -> Self {
        Self::OcioNativeDisplayView {
            config_uri: config_uri.into(),
            src_colorspace: src_colorspace.into(),
            display: display.into(),
            view: view.into(),
            direction,
        }
    }

    /// Native OpenColorIO 2.6.0 ColorSpace-to-ColorSpace transform in the built-in Studio v5 config.
    #[must_use]
    pub fn ocio_colorspace(
        src_colorspace: impl Into<String>,
        dst_colorspace: impl Into<String>,
    ) -> Self {
        Self::OcioNativeColorSpace {
            config_uri: BUILTIN_STUDIO_CONFIG_V5.to_string(),
            src_colorspace: src_colorspace.into(),
            dst_colorspace: dst_colorspace.into(),
        }
    }

    /// Pure-Rust view transform specification (`OcioViewConfig`).
    #[must_use]
    pub fn rust_view(cfg: OcioViewConfig) -> Self {
        Self::RustView(cfg)
    }

    /// Deterministic `BakedLut3D` specification.
    #[must_use]
    pub fn baked_lut3d(lut: BakedLut3D, tetrahedral: bool) -> Self {
        Self::BakedLut3D { lut, tetrahedral }
    }

    /// Pure-Rust `.cube` `Lut3D` specification.
    #[must_use]
    pub fn cube_lut3d(lut: Lut3D) -> Self {
        Self::CubeLut3D(lut)
    }

    /// Validates identifiers, dimensions, and numeric bounds without invoking native FFI.
    pub fn validate(&self) -> Result<(), ServiceError> {
        match self {
            Self::RustView(cfg) => {
                validate_identifier("config_id", &cfg.config_id)?;
                if !cfg.exposure_stops.is_finite() {
                    return Err(BoundaryError::MalformedRequest(
                        "non-finite exposure_stops".into(),
                    )
                    .into());
                }
                if let Some(lut) = &cfg.look_lut {
                    validate_cube_lut(lut)?;
                }
                Ok(())
            }
            Self::OcioNativeDisplayView {
                config_uri,
                src_colorspace,
                display,
                view,
                ..
            } => {
                validate_identifier("config_uri", config_uri)?;
                validate_identifier("src_colorspace", src_colorspace)?;
                validate_identifier("display", display)?;
                validate_identifier("view", view)?;
                Ok(())
            }
            Self::OcioNativeColorSpace {
                config_uri,
                src_colorspace,
                dst_colorspace,
            } => {
                validate_identifier("config_uri", config_uri)?;
                validate_identifier("src_colorspace", src_colorspace)?;
                validate_identifier("dst_colorspace", dst_colorspace)?;
                Ok(())
            }
            Self::BakedLut3D { lut, .. } => validate_baked_lut(lut),
            Self::CubeLut3D(lut) => validate_cube_lut(lut),
        }
    }

    /// Deterministic SHA-256 hex digest identifying this pipeline specification.
    #[must_use]
    pub fn config_hash(&self) -> String {
        match self {
            Self::RustView(cfg) => cfg.config_hash(),
            Self::OcioNativeDisplayView {
                config_uri,
                src_colorspace,
                display,
                view,
                direction,
            } => {
                let desc = format!(
                    "ocio_native:display_view|cfg={config_uri}|src={src_colorspace}|disp={display}|view={view}|dir={direction:?}"
                );
                sha256_hex(desc.as_bytes())
            }
            Self::OcioNativeColorSpace {
                config_uri,
                src_colorspace,
                dst_colorspace,
            } => {
                let desc = format!(
                    "ocio_native:colorspace|cfg={config_uri}|src={src_colorspace}|dst={dst_colorspace}"
                );
                sha256_hex(desc.as_bytes())
            }
            Self::BakedLut3D { lut, tetrahedral } => {
                let mut bytes = Vec::with_capacity(64 + lut.data.len() * 16);
                bytes.extend_from_slice(b"baked_lut3d|");
                bytes.extend_from_slice(&lut.size.to_le_bytes());
                bytes.push(u8::from(*tetrahedral));
                match lut.domain {
                    LutDomain::Linear { min, max } => {
                        bytes.push(0);
                        for v in min.iter().chain(max.iter()) {
                            bytes.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                    LutDomain::Log2Shaper {
                        epsilon,
                        max_linear,
                    } => {
                        bytes.push(1);
                        bytes.extend_from_slice(&epsilon.to_le_bytes());
                        bytes.extend_from_slice(&max_linear.to_le_bytes());
                    }
                }
                for px in &lut.data {
                    for v in px {
                        bytes.extend_from_slice(&v.to_le_bytes());
                    }
                }
                sha256_hex(&bytes)
            }
            Self::CubeLut3D(lut) => {
                let mut bytes = Vec::with_capacity(64 + lut.data.len() * 24);
                bytes.extend_from_slice(b"cube_lut3d|");
                bytes.extend_from_slice(&(lut.size as u64).to_le_bytes());
                for v in lut.domain_min.iter().chain(lut.domain_max.iter()) {
                    bytes.extend_from_slice(&v.to_le_bytes());
                }
                for px in &lut.data {
                    for v in px {
                        bytes.extend_from_slice(&v.to_le_bytes());
                    }
                }
                sha256_hex(&bytes)
            }
        }
    }

    /// Human-readable view/transform identifier for acceptance & provenance records.
    #[must_use]
    pub fn view_id(&self) -> String {
        match self {
            Self::RustView(cfg) => format!("{:?}", cfg.view),
            Self::OcioNativeDisplayView { view, .. } => view.clone(),
            Self::OcioNativeColorSpace {
                src_colorspace,
                dst_colorspace,
                ..
            } => format!("{src_colorspace}->{dst_colorspace}"),
            Self::BakedLut3D { lut, tetrahedral } => {
                let interp = if *tetrahedral {
                    "tetrahedral"
                } else {
                    "trilinear"
                };
                format!("BakedLut3D({},{interp})", lut.size)
            }
            Self::CubeLut3D(lut) => format!("CubeLut3D({})", lut.size),
        }
    }

    /// Compiles this specification into a thread-safe [`ColorPipeline`].
    pub fn build(&self) -> Result<ColorPipeline, ServiceError> {
        ColorPipeline::from_spec(self)
    }
}

fn validate_baked_lut(lut: &BakedLut3D) -> Result<(), ServiceError> {
    if !(MIN_BAKED_LUT3D_SIZE..=MAX_BAKED_LUT3D_SIZE).contains(&lut.size) {
        return Err(OcioNativeError::InvalidArgument(format!(
            "BakedLut3D size {} outside {MIN_BAKED_LUT3D_SIZE}..={MAX_BAKED_LUT3D_SIZE}",
            lut.size
        ))
        .into());
    }
    lut.domain.validate()?;
    let n = lut.size as usize;
    let expected = n
        .checked_mul(n)
        .and_then(|v| v.checked_mul(n))
        .ok_or_else(|| BoundaryError::InvalidDimensions("BakedLut3D size overflow".into()))?;
    if lut.data.len() != expected {
        return Err(BoundaryError::InvalidDimensions(format!(
            "BakedLut3D entry count {} != {expected}",
            lut.data.len()
        ))
        .into());
    }
    for (p_idx, px) in lut.data.iter().enumerate() {
        for (c_idx, &v) in px.iter().enumerate() {
            if !v.is_finite() {
                return Err(BoundaryError::NonFiniteSample {
                    pixel: p_idx,
                    channel: c_idx,
                }
                .into());
            }
        }
    }
    Ok(())
}

fn validate_cube_lut(lut: &Lut3D) -> Result<(), ServiceError> {
    if !(2..=65).contains(&lut.size) {
        return Err(BoundaryError::InvalidDimensions(format!(
            "Lut3D size {} outside 2..=65",
            lut.size
        ))
        .into());
    }
    let expected = lut.size * lut.size * lut.size;
    if lut.data.len() != expected {
        return Err(BoundaryError::InvalidDimensions(format!(
            "Lut3D entry count {} != {expected}",
            lut.data.len()
        ))
        .into());
    }
    for c in 0..3 {
        if !lut.domain_min[c].is_finite()
            || !lut.domain_max[c].is_finite()
            || lut.domain_max[c] <= lut.domain_min[c]
        {
            return Err(BoundaryError::MalformedRequest(
                "Lut3D DOMAIN_MAX must exceed DOMAIN_MIN and be finite".into(),
            )
            .into());
        }
    }
    for (p_idx, px) in lut.data.iter().enumerate() {
        for (c_idx, &v) in px.iter().enumerate() {
            if !v.is_finite() {
                return Err(BoundaryError::NonFiniteSample {
                    pixel: p_idx,
                    channel: c_idx,
                }
                .into());
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum NativeProcCacheKey {
    DisplayView {
        config_uri: String,
        src_colorspace: String,
        display: String,
        view: String,
        direction: i32,
    },
    ColorSpace {
        config_uri: String,
        src_colorspace: String,
        dst_colorspace: String,
    },
}

const MAX_CACHED_NATIVE_PROCS: usize = 64;
static NATIVE_PROC_CACHE: OnceLock<
    Mutex<BTreeMap<NativeProcCacheKey, Arc<OcioStaticCpuProcessor>>>,
> = OnceLock::new();

fn cached_display_view_processor(
    config_uri: &str,
    src_colorspace: &str,
    display: &str,
    view: &str,
    direction: TransformDirection,
) -> Result<Arc<OcioStaticCpuProcessor>, OcioNativeError> {
    let key = NativeProcCacheKey::DisplayView {
        config_uri: config_uri.to_string(),
        src_colorspace: src_colorspace.to_string(),
        display: display.to_string(),
        view: view.to_string(),
        direction: direction as i32,
    };
    let cache = NATIVE_PROC_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&key)
    {
        return Ok(Arc::clone(hit));
    }
    let proc = Arc::new(create_display_view_processor(
        config_uri,
        src_colorspace,
        display,
        view,
        direction,
    )?);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_CACHED_NATIVE_PROCS {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&proc));
    }
    Ok(proc)
}

fn cached_colorspace_processor(
    config_uri: &str,
    src_colorspace: &str,
    dst_colorspace: &str,
) -> Result<Arc<OcioStaticCpuProcessor>, OcioNativeError> {
    let key = NativeProcCacheKey::ColorSpace {
        config_uri: config_uri.to_string(),
        src_colorspace: src_colorspace.to_string(),
        dst_colorspace: dst_colorspace.to_string(),
    };
    let cache = NATIVE_PROC_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&key)
    {
        return Ok(Arc::clone(hit));
    }
    let cfg = OcioConfig::from_builtin(config_uri)?;
    let proc = Arc::new(
        cfg.processor_colorspace(src_colorspace, dst_colorspace)?
            .default_cpu_processor()?
            .into_static()?,
    );
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_CACHED_NATIVE_PROCS {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&proc));
    }
    Ok(proc)
}

#[derive(Debug, Clone)]
enum CompiledPipeline {
    RustView(OcioViewConfig),
    OcioNative(Arc<OcioStaticCpuProcessor>),
    BakedLut3D {
        lut: Arc<BakedLut3D>,
        tetrahedral: bool,
    },
    CubeLut3D(Arc<Lut3D>),
}

/// A rectangle in pixels with a zero-based, top-left origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Unified, thread-safe (`Clone + Send + Sync`) color transform pipeline bridging
/// native OpenColorIO 2.6.0 (`ocio_native`), pure-Rust view transforms (`ocio`),
/// and 3D LUTs (`ocio_lut::BakedLut3D` / `ocio::Lut3D`).
#[derive(Debug, Clone)]
pub struct ColorPipeline {
    spec: Option<ColorPipelineSpec>,
    config_hash: String,
    view_id: String,
    compiled: CompiledPipeline,
}

impl ColorPipeline {
    /// Builds a compiled [`ColorPipeline`] from a [`ColorPipelineSpec`].
    pub fn from_spec(spec: &ColorPipelineSpec) -> Result<Self, ServiceError> {
        spec.validate()?;
        let config_hash = spec.config_hash();
        let view_id = spec.view_id();
        let compiled = match spec {
            ColorPipelineSpec::RustView(cfg) => CompiledPipeline::RustView(cfg.clone()),
            ColorPipelineSpec::OcioNativeDisplayView {
                config_uri,
                src_colorspace,
                display,
                view,
                direction,
            } => {
                let proc = cached_display_view_processor(
                    config_uri,
                    src_colorspace,
                    display,
                    view,
                    *direction,
                )?;
                CompiledPipeline::OcioNative(proc)
            }
            ColorPipelineSpec::OcioNativeColorSpace {
                config_uri,
                src_colorspace,
                dst_colorspace,
            } => {
                let proc = cached_colorspace_processor(config_uri, src_colorspace, dst_colorspace)?;
                CompiledPipeline::OcioNative(proc)
            }
            ColorPipelineSpec::BakedLut3D { lut, tetrahedral } => CompiledPipeline::BakedLut3D {
                lut: Arc::new(lut.clone()),
                tetrahedral: *tetrahedral,
            },
            ColorPipelineSpec::CubeLut3D(lut) => CompiledPipeline::CubeLut3D(Arc::new(lut.clone())),
        };
        Ok(Self {
            spec: Some(spec.clone()),
            config_hash,
            view_id,
            compiled,
        })
    }

    /// Builds the canonical native OpenColorIO 2.6.0 ACES 2.0 SDR Rec.709 display pipeline.
    pub fn ocio_aces_srgb_display(working_space: WorkingSpace) -> Result<Self, ServiceError> {
        Self::from_spec(&ColorPipelineSpec::ocio_aces_srgb_display(working_space))
    }

    /// Builds a native OpenColorIO 2.6.0 built-in Display/View pipeline.
    pub fn ocio_display_view(
        config_uri: &str,
        src_colorspace: &str,
        display: &str,
        view: &str,
        direction: TransformDirection,
    ) -> Result<Self, ServiceError> {
        Self::from_spec(&ColorPipelineSpec::ocio_display_view(
            config_uri,
            src_colorspace,
            display,
            view,
            direction,
        ))
    }

    /// Builds a native OpenColorIO 2.6.0 ColorSpace-to-ColorSpace pipeline in the built-in Studio v5 config.
    pub fn ocio_colorspace(
        src_colorspace: &str,
        dst_colorspace: &str,
    ) -> Result<Self, ServiceError> {
        Self::from_spec(&ColorPipelineSpec::ocio_colorspace(
            src_colorspace,
            dst_colorspace,
        ))
    }

    /// Builds a pure-Rust [`OcioViewConfig`] pipeline.
    pub fn rust_view(cfg: OcioViewConfig) -> Result<Self, ServiceError> {
        Self::from_spec(&ColorPipelineSpec::rust_view(cfg))
    }

    /// Wraps an already-constructed static native OCIO CPU processor (e.g. from a file config or LUT).
    pub fn from_ocio_processor(
        processor: Arc<OcioStaticCpuProcessor>,
        view_id: impl Into<String>,
    ) -> Result<Self, ServiceError> {
        let view_id = view_id.into();
        validate_identifier("view_id", &view_id)?;
        let config_hash = sha256_hex(format!("ocio_native:custom|view={view_id}").as_bytes());
        Ok(Self {
            spec: None,
            config_hash,
            view_id,
            compiled: CompiledPipeline::OcioNative(processor),
        })
    }

    /// Builds a pipeline backed by a [`BakedLut3D`].
    pub fn from_baked_lut(lut: BakedLut3D, tetrahedral: bool) -> Result<Self, ServiceError> {
        Self::from_spec(&ColorPipelineSpec::baked_lut3d(lut, tetrahedral))
    }

    /// Builds a pipeline backed by a pure-Rust `.cube` [`Lut3D`].
    pub fn from_cube_lut(lut: Lut3D) -> Result<Self, ServiceError> {
        Self::from_spec(&ColorPipelineSpec::cube_lut3d(lut))
    }

    #[must_use]
    pub fn backend(&self) -> ColorPipelineBackend {
        match &self.compiled {
            CompiledPipeline::RustView(_) => ColorPipelineBackend::RustView,
            CompiledPipeline::OcioNative(_) => ColorPipelineBackend::OcioNative,
            CompiledPipeline::BakedLut3D { .. } => ColorPipelineBackend::BakedLut3D,
            CompiledPipeline::CubeLut3D(_) => ColorPipelineBackend::CubeLut3D,
        }
    }

    #[must_use]
    pub fn is_ocio_native(&self) -> bool {
        matches!(self.compiled, CompiledPipeline::OcioNative(_))
    }

    #[must_use]
    pub fn config_hash(&self) -> &str {
        &self.config_hash
    }

    #[must_use]
    pub fn view_id(&self) -> &str {
        &self.view_id
    }

    #[must_use]
    pub fn spec(&self) -> Option<&ColorPipelineSpec> {
        self.spec.as_ref()
    }

    /// Applies this pipeline in-place to a 2D `RGBA32F` buffer (`width * height == pixels.len()`),
    /// validating bounds and finite samples upfront and preserving linear alpha untouched.
    pub fn apply_rgba_f32(
        &self,
        width: u32,
        height: u32,
        pixels: &mut [[f32; 4]],
    ) -> Result<(), ServiceError> {
        validate_rgba_buffer_2d(width, height, pixels)?;
        match &self.compiled {
            CompiledPipeline::OcioNative(proc) => {
                proc.apply_rgba_f32_parallel(width, height, pixels)?;
            }
            CompiledPipeline::RustView(cfg) => {
                for px in pixels.iter_mut() {
                    let out = apply_ocio_view(
                        [f64::from(px[0]), f64::from(px[1]), f64::from(px[2])],
                        cfg,
                    );
                    px[0] = out[0] as f32;
                    px[1] = out[1] as f32;
                    px[2] = out[2] as f32;
                }
            }
            CompiledPipeline::BakedLut3D { lut, tetrahedral } => {
                if *tetrahedral {
                    for px in pixels.iter_mut() {
                        let out = lut.sample_tetrahedral([px[0], px[1], px[2]]);
                        px[0] = out[0];
                        px[1] = out[1];
                        px[2] = out[2];
                    }
                } else {
                    lut.apply_rgba_f32(pixels);
                }
            }
            CompiledPipeline::CubeLut3D(lut) => {
                for px in pixels.iter_mut() {
                    let out = lut.sample_trilinear([
                        f64::from(px[0]),
                        f64::from(px[1]),
                        f64::from(px[2]),
                    ]);
                    px[0] = out[0] as f32;
                    px[1] = out[1] as f32;
                    px[2] = out[2] as f32;
                }
            }
        }
        Ok(())
    }

    /// Transforms only the RGB channels of a nonempty rectangle in an RGBA32F image.
    /// `stride_pixels` is the distance between row starts. Storage must cover the
    /// whole logical image through its last pixel, excluding any final row padding.
    /// All selected samples (including alpha) are checked before any writes.
    /// Non-finite sample indices are offsets into `pixels`, including row padding.
    pub fn apply_rgba_f32_region(
        &self,
        width: u32,
        height: u32,
        stride_pixels: usize,
        rect: PixelRect,
        pixels: &mut [[f32; 4]],
    ) -> Result<(), ServiceError> {
        if width == 0 || height == 0 || width > MAX_IMAGE_WIDTH || height > MAX_IMAGE_HEIGHT {
            return Err(BoundaryError::InvalidDimensions(format!(
                "{width}x{height} out of bounds"
            ))
            .into());
        }
        if rect.width == 0
            || rect.height == 0
            || rect.width > width.saturating_sub(rect.x)
            || rect.height > height.saturating_sub(rect.y)
        {
            return Err(BoundaryError::InvalidDimensions(format!(
                "empty or out-of-bounds rectangle {rect:?} for {width}x{height}"
            ))
            .into());
        }
        let required = (height as usize - 1)
            .checked_mul(stride_pixels)
            .and_then(|start| start.checked_add(width as usize))
            .ok_or_else(|| BoundaryError::InvalidDimensions("image stride overflow".into()))?;
        if stride_pixels < width as usize || required > MAX_BUFFER_PIXELS || required > pixels.len()
        {
            return Err(BoundaryError::InvalidDimensions(format!(
                "{width}x{height} with stride {stride_pixels} exceeds row or buffer bounds ({} pixels)",
                pixels.len()
            ))
            .into());
        }

        // The checked image span bounds every row. Preflight the entire selection
        // before the first slice call so a bad later row cannot leave a partial edit.
        let spans = (rect.y..rect.y + rect.height).map(|y| {
            let start = y as usize * stride_pixels + rect.x as usize;
            start..start + rect.width as usize
        });
        for span in spans.clone() {
            let start = span.start;
            validate_finite_rgba(&pixels[span]).map_err(|mut err| {
                if let BoundaryError::NonFiniteSample { pixel, .. } = &mut err {
                    *pixel += start;
                }
                err
            })?;
        }

        // Native OCIO can turn -0.0 alpha into +0.0. Save just one row of
        // alpha and restore it even if the processor reports an error.
        let mut alpha = Vec::new();
        for span in spans {
            let row = &mut pixels[span];
            if !self.is_ocio_native() {
                self.apply_rgba_f32_slice(row)?;
                continue;
            }
            alpha.clear();
            alpha.extend(row.iter().map(|px| px[3]));
            let result = self.apply_rgba_f32_slice(row);
            for (px, &a) in row.iter_mut().zip(&alpha) {
                px[3] = a;
            }
            result?;
        }
        Ok(())
    }

    /// Applies this pipeline in-place to a 1D `RGBA32F` slice (`1..=MAX_BUFFER_PIXELS`),
    /// preserving linear alpha untouched. Useful for tile-based graph evaluators.
    pub fn apply_rgba_f32_slice(&self, pixels: &mut [[f32; 4]]) -> Result<(), ServiceError> {
        validate_rgba_slice(pixels)?;
        match &self.compiled {
            CompiledPipeline::OcioNative(proc) => {
                proc.apply_rgba_f32_slice(pixels)?;
            }
            CompiledPipeline::RustView(cfg) => {
                for px in pixels.iter_mut() {
                    let out = apply_ocio_view(
                        [f64::from(px[0]), f64::from(px[1]), f64::from(px[2])],
                        cfg,
                    );
                    px[0] = out[0] as f32;
                    px[1] = out[1] as f32;
                    px[2] = out[2] as f32;
                }
            }
            CompiledPipeline::BakedLut3D { lut, tetrahedral } => {
                if *tetrahedral {
                    for px in pixels.iter_mut() {
                        let out = lut.sample_tetrahedral([px[0], px[1], px[2]]);
                        px[0] = out[0];
                        px[1] = out[1];
                        px[2] = out[2];
                    }
                } else {
                    lut.apply_rgba_f32(pixels);
                }
            }
            CompiledPipeline::CubeLut3D(lut) => {
                for px in pixels.iter_mut() {
                    let out = lut.sample_trilinear([
                        f64::from(px[0]),
                        f64::from(px[1]),
                        f64::from(px[2]),
                    ]);
                    px[0] = out[0] as f32;
                    px[1] = out[1] as f32;
                    px[2] = out[2] as f32;
                }
            }
        }
        Ok(())
    }

    /// Non-mutating helper returning a transformed copy of `src` (`RGBA32F`).
    pub fn transform_rgba_f32(
        &self,
        width: u32,
        height: u32,
        src: &[[f32; 4]],
    ) -> Result<Vec<[f32; 4]>, ServiceError> {
        validate_rgba_buffer_2d(width, height, src)?;
        let mut out = src.to_vec();
        self.apply_rgba_f32(width, height, &mut out)?;
        Ok(out)
    }

    /// Transforms linear `RGBA32F` pixels through this pipeline and quantizes to clamped `RGBA8`.
    pub fn transform_to_rgba8(
        &self,
        width: u32,
        height: u32,
        linear_rgba: &[[f32; 4]],
    ) -> Result<Vec<[u8; 4]>, ServiceError> {
        let transformed = self.transform_rgba_f32(width, height, linear_rgba)?;
        Ok(rgba32f_to_rgba8_clamped(&transformed))
    }

    /// Transforms linear `RGBA32F` pixels through this pipeline directly (preserving HDR inputs
    /// without ICC `[0, 1]` clipping) and returns a [`ServiceResponse`] with float RGB and 8-bit codes.
    pub fn process_linear_rgba(
        &self,
        width: u32,
        height: u32,
        linear_rgba: &[[f32; 4]],
    ) -> Result<ServiceResponse, ServiceError> {
        let transformed = self.transform_rgba_f32(width, height, linear_rgba)?;
        Ok(rgba32f_to_service_response(width, height, &transformed))
    }
}

fn validate_rgba_buffer_2d(
    width: u32,
    height: u32,
    pixels: &[[f32; 4]],
) -> Result<(), BoundaryError> {
    if width == 0 || height == 0 || width > MAX_IMAGE_WIDTH || height > MAX_IMAGE_HEIGHT {
        return Err(BoundaryError::InvalidDimensions(format!(
            "{width}x{height} out of bounds"
        )));
    }
    let px = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| BoundaryError::InvalidDimensions("width * height overflow".into()))?;
    if px > MAX_BUFFER_PIXELS || px != pixels.len() {
        return Err(BoundaryError::InvalidDimensions(format!(
            "pixel count {px} != supplied {} (or exceeds {MAX_BUFFER_PIXELS})",
            pixels.len()
        )));
    }
    validate_finite_rgba(pixels)
}

fn validate_rgba_slice(pixels: &[[f32; 4]]) -> Result<(), BoundaryError> {
    if pixels.is_empty() || pixels.len() > MAX_BUFFER_PIXELS {
        return Err(BoundaryError::InvalidDimensions(format!(
            "pixel slice length {} out of bounds (1..={MAX_BUFFER_PIXELS})",
            pixels.len()
        )));
    }
    validate_finite_rgba(pixels)
}

fn validate_finite_rgba(pixels: &[[f32; 4]]) -> Result<(), BoundaryError> {
    for (p_idx, px_val) in pixels.iter().enumerate() {
        for (c_idx, &v) in px_val.iter().enumerate() {
            if !v.is_finite() {
                return Err(BoundaryError::NonFiniteSample {
                    pixel: p_idx,
                    channel: c_idx,
                });
            }
        }
    }
    Ok(())
}

fn rgba32f_to_service_response(
    width: u32,
    height: u32,
    transformed: &[[f32; 4]],
) -> ServiceResponse {
    let mut float_rgb = Vec::with_capacity(transformed.len());
    let mut code_rgb = Vec::with_capacity(transformed.len());
    for px in transformed {
        let f_out = [px[0], px[1], px[2]];
        let c_out = [
            (f64::from(px[0]).clamp(0.0, 1.0) * 255.0).round() as u8,
            (f64::from(px[1]).clamp(0.0, 1.0) * 255.0).round() as u8,
            (f64::from(px[2]).clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
        float_rgb.push(f_out);
        code_rgb.push(c_out);
    }
    ServiceResponse {
        width,
        height,
        float_rgb,
        code_rgb,
    }
}

/// Runs one validated end-to-end color service transform through a unified [`ColorPipeline`]:
/// ICC input profile -> linear/PCS -> dst working space linear -> `pipeline` -> display quantization.
pub fn process_color_request_with_pipeline(
    width: u32,
    height: u32,
    rgba_f32: &[[f32; 4]],
    src_icc_bytes: &[u8],
    dst_icc_bytes: &[u8],
    intent_str: &str,
    pipeline: &ColorPipeline,
) -> Result<ServiceResponse, ServiceError> {
    validate_rgba_buffer_2d(width, height, rgba_f32)?;
    let intent = parse_intent(intent_str)?;
    let src_profile = parse_icc_profile(src_icc_bytes).map_err(BoundaryError::Icc)?;
    let dst_profile = parse_icc_profile(dst_icc_bytes).map_err(BoundaryError::Icc)?;

    let mut linear_buf = Vec::with_capacity(rgba_f32.len());
    for &px in rgba_f32 {
        let converted = transform_rgb_icc(
            [f64::from(px[0]), f64::from(px[1]), f64::from(px[2])],
            &src_profile,
            &dst_profile,
            intent,
        )
        .map_err(|e| ServiceError::Boundary(BoundaryError::Icc(e)))?;

        linear_buf.push([
            dst_profile.r_trc.eval_to_linear(converted[0]) as f32,
            dst_profile.g_trc.eval_to_linear(converted[1]) as f32,
            dst_profile.b_trc.eval_to_linear(converted[2]) as f32,
            px[3],
        ]);
    }

    pipeline.apply_rgba_f32(width, height, &mut linear_buf)?;
    Ok(rgba32f_to_service_response(width, height, &linear_buf))
}

/// Runs one validated end-to-end color service transform:
/// ICC input profile -> linear/PCS -> dst working space -> OCIO view transform + display quantization.
pub fn process_color_request(
    width: u32,
    height: u32,
    rgba_f32: &[[f32; 4]],
    src_icc_bytes: &[u8],
    dst_icc_bytes: &[u8],
    intent_str: &str,
    view_cfg: OcioViewConfig,
) -> Result<ServiceResponse, ServiceError> {
    let req = validate_request(
        (width, height),
        rgba_f32,
        src_icc_bytes,
        dst_icc_bytes,
        intent_str,
        view_cfg,
        None,
    )
    .map_err(ServiceError::Boundary)?;

    let n = req.rgba_f32.len();
    let mut float_rgb = Vec::with_capacity(n);
    let mut code_rgb = Vec::with_capacity(n);

    for &px in req.rgba_f32 {
        let converted = transform_rgb_icc(
            [f64::from(px[0]), f64::from(px[1]), f64::from(px[2])],
            &req.src_profile,
            &req.dst_profile,
            req.intent,
        )
        .map_err(|e| ServiceError::Boundary(BoundaryError::Icc(e)))?;

        // Convert dst profile result to linear scene values via dst TRC, then run OCIO view.
        let lin = [
            req.dst_profile.r_trc.eval_to_linear(converted[0]),
            req.dst_profile.g_trc.eval_to_linear(converted[1]),
            req.dst_profile.b_trc.eval_to_linear(converted[2]),
        ];
        let view_srgb = apply_ocio_view(lin, &req.view_cfg);
        let f_out = [
            view_srgb[0] as f32,
            view_srgb[1] as f32,
            view_srgb[2] as f32,
        ];
        let c_out = [
            (view_srgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (view_srgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (view_srgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
        float_rgb.push(f_out);
        code_rgb.push(c_out);
    }

    Ok(ServiceResponse {
        width: req.width,
        height: req.height,
        float_rgb,
        code_rgb,
    })
}

/// Encodes a `ServiceResponse` cleanly into `BWCOL_v1` canonical binary bytes.
#[must_use]
pub fn encode_response_v1(resp: &ServiceResponse) -> Vec<u8> {
    let n = resp.float_rgb.len();
    let mut out = Vec::with_capacity(16 + n * 15);
    out.extend_from_slice(PROTOCOL_MAGIC);
    out.extend_from_slice(&resp.width.to_le_bytes());
    out.extend_from_slice(&resp.height.to_le_bytes());
    for i in 0..n {
        for v in resp.float_rgb[i] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&resp.code_rgb[i]);
    }
    out
}

/// Decodes `BWCOL_v1` binary bytes back into a `ServiceResponse` checking bounds first.
pub fn decode_response_v1(bytes: &[u8]) -> Result<ServiceResponse, ServiceError> {
    if bytes.len() < 16 || &bytes[0..8] != PROTOCOL_MAGIC {
        return Err(ServiceError::Codec(
            "bad magic or truncated response header".into(),
        ));
    }
    let width = u32::from_le_bytes(
        bytes[8..12]
            .try_into()
            .map_err(|_| ServiceError::Codec("width".into()))?,
    );
    let height = u32::from_le_bytes(
        bytes[12..16]
            .try_into()
            .map_err(|_| ServiceError::Codec("height".into()))?,
    );
    let px = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| ServiceError::Codec("dimension overflow".into()))?;
    let expected = 16_usize
        .checked_add(
            px.checked_mul(15)
                .ok_or_else(|| ServiceError::Codec("payload overflow".into()))?,
        )
        .ok_or_else(|| ServiceError::Codec("payload overflow".into()))?;
    if bytes.len() != expected {
        return Err(ServiceError::Codec(format!(
            "byte length {} != expected {}",
            bytes.len(),
            expected
        )));
    }
    let mut float_rgb = Vec::with_capacity(px);
    let mut code_rgb = Vec::with_capacity(px);
    for chunk in bytes[16..].as_chunks::<15>().0 {
        let r = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let g = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let b = f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        if !(r.is_finite() && g.is_finite() && b.is_finite()) {
            return Err(ServiceError::Codec("non-finite float in response".into()));
        }
        float_rgb.push([r, g, b]);
        code_rgb.push([chunk[12], chunk[13], chunk[14]]);
    }
    Ok(ServiceResponse {
        width,
        height,
        float_rgb,
        code_rgb,
    })
}

/// Writes an 8-bit PPM review image from linear RGB triples using sRGB encoding once.
pub fn write_linear_ppm(
    path: &Path,
    width: u32,
    height: u32,
    linear_rgb: &[[f32; 3]],
) -> std::io::Result<()> {
    let f = File::create(path)?;
    let mut w = BufWriter::new(f);
    writeln!(w, "P6\n{width} {height}\n255")?;
    for px in linear_rgb {
        let bytes = [
            linear_to_srgb_u8(px[0]),
            linear_to_srgb_u8(px[1]),
            linear_to_srgb_u8(px[2]),
        ];
        w.write_all(&bytes)?;
    }
    w.flush()
}
