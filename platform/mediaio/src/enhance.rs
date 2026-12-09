//! Unified image & texture enhancement interface (Section 16).
//!
//! Provides [`EnhancementEngine`] orchestrating optional HDR denoising (`ImageDenoiser`),
//! faithful reconstruction upscaling (`Lanczos3`, `MitchellNetravali`, `EdgeDirected`),
//! pluggable neural super-resolution (`NeuralUpscalerBackend`), and out-of-core tiled
//! streaming (`tiled.rs`) under strict [`FidelityMode`] hallucination guards and
//! [`ResourceBudget`] limits.

use std::fmt;
use std::path::{Path, PathBuf};

use foundation::dynlib::DynLib;

use crate::denoise::{DenoiseError, DenoiseInput, ImageDenoiser};
use crate::tiled::{
    MemoryRgba32fSource, StreamPixelFormat, TiledError, TiledRunReport, TiledSource,
    TiledUpscaleConfig, run_tiled_upscale_to_png,
};
use crate::upscale::{UpscaleAlgorithm, UpscaleError, upscale_rgba32f};

/// Controls whether generative synthesis is permitted or strictly forbidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FidelityMode {
    /// Strictly prohibits generative hallucination; allows only analytical/faithful
    /// reconstruction kernels (or strictly non-generative deterministic backends).
    FaithfulReconstruction,
    /// Permits neural/generative super-resolution backends (e.g. ONNX Runtime + Real-ESRGAN).
    GenerativeEnhancement,
}

/// Semantic hint describing the input imagery to tune filtering & ringing behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentHint {
    RenderedImage,
    Photograph,
    TextureMap,
    VideoFrame,
}

/// Execution resource constraints respected by [`EnhancementEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceBudget {
    /// Maximum target working-set RAM in bytes (default `192 MiB`, strictly `< 256 MiB`).
    pub max_ram_bytes: usize,
    /// Maximum worker threads (`0` = auto-detect available CPU parallelism).
    pub max_threads: usize,
    /// Feather-blend overlap halo in destination pixels.
    pub tile_overlap: u32,
    /// Optional checkpoint directory for crash-recovery resume in tiled streaming mode.
    pub checkpoint_dir: Option<PathBuf>,
}

impl Default for ResourceBudget {
    fn default() -> Self {
        Self {
            max_ram_bytes: 192 * 1024 * 1024,
            max_threads: 0,
            tile_overlap: 16,
            checkpoint_dir: None,
        }
    }
}

/// Errors produced by [`EnhancementEngine`] and [`NeuralUpscalerBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnhanceError {
    HallucinationProhibited { backend: String, mode: FidelityMode },
    InvalidConfiguration(String),
    Denoise(DenoiseError),
    Upscale(UpscaleError),
    Tiled(TiledError),
    Backend(String),
}

impl fmt::Display for EnhanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HallucinationProhibited { backend, mode } => write!(
                f,
                "enhancement refused: backend `{backend}` is generative and cannot run under {mode:?} (silent hallucination prohibited)"
            ),
            Self::InvalidConfiguration(msg) => write!(f, "enhancement invalid configuration: {msg}"),
            Self::Denoise(e) => write!(f, "{e}"),
            Self::Upscale(e) => write!(f, "{e}"),
            Self::Tiled(e) => write!(f, "{e}"),
            Self::Backend(msg) => write!(f, "neural upscaler backend error: {msg}"),
        }
    }
}

impl std::error::Error for EnhanceError {}

impl From<DenoiseError> for EnhanceError {
    fn from(e: DenoiseError) -> Self {
        Self::Denoise(e)
    }
}

impl From<UpscaleError> for EnhanceError {
    fn from(e: UpscaleError) -> Self {
        Self::Upscale(e)
    }
}

impl From<TiledError> for EnhanceError {
    fn from(e: TiledError) -> Self {
        Self::Tiled(e)
    }
}

/// Pluggable tile-based neural super-resolution backend (gated behind [`FidelityMode::GenerativeEnhancement`]).
pub trait NeuralUpscalerBackend: Send + Sync {
    fn name(&self) -> &str;
    /// Returns `true` if this backend synthesizes or hallucinates high-frequency detail.
    fn is_generative(&self) -> bool;
    /// Fixed integer spatial upscale factor (e.g., `2` or `4`).
    fn scale_factor(&self) -> u32;
    /// Upscales a single `RGBA32F` tile (`width * height * 4` floats) by [`Self::scale_factor`].
    fn upscale_tile(
        &self,
        tile_rgba32f: &[f32],
        width: u32,
        height: u32,
        hint: ContentHint,
    ) -> Result<(u32, u32, Vec<f32>), EnhanceError>;
}

// ============================================================================
// Researched ONNX Runtime (MIT) + Real-ESRGAN (BSD-3-Clause) Design Spec
// ============================================================================

/// Verified integration specification for `microsoft/onnxruntime` (`MIT`) +
/// `xinntao/Real-ESRGAN` (`BSD-3-Clause`) loaded dynamically via `foundation::dynlib::DynLib`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnnxRuntimeDesignSpec {
    pub runtime_version: &'static str,
    pub runtime_license: &'static str,
    pub runtime_url: &'static str,
    pub runtime_zip_bytes: u64,
    pub model_name: &'static str,
    pub model_license: &'static str,
    pub c_api_entrypoint: &'static str,
    pub tensor_layout: &'static str,
    pub tile_overlap_px: u32,
}

/// Verified upstream ONNX Runtime v1.32.0 + Real-ESRGAN integration contract.
///
/// Integration design (zero GPL, zero static C++ toolchain coupling):
/// 1. Stage `onnxruntime.dll` (MIT, 92.45 MB win-x64 CPU/DirectML or CUDA EP) and
///    `realesrgan-x4plus.onnx` (BSD-3-Clause) under `shared/native/onnxruntime-1.32.0/`.
/// 2. Open `onnxruntime.dll` via `DynLib::open_in_dir` and resolve `OrtGetApiBase() -> *const OrtApiBase`,
///    then call `GetApi(ORT_API_VERSION)` to obtain the immutable `OrtApi` function-pointer table
///    (equivalent to `ORT_API_MANUAL_INIT`).
/// 3. Create `OrtEnv` -> `OrtSessionOptions` (with DirectML/CUDA/CPU execution provider) -> `OrtSession`
///    from the `.onnx` model path.
/// 4. For each `256x256` RGB tile (+ `16px` overlap halo), convert `RGBA32F` -> planar `NCHW` `[1, 3, H, W]`
///    `f32`, bind via `CreateTensorWithDataAsOrtValue`, invoke `Run`, extract `[1, 3, 4H, 4W]`,
///    preserve alpha via faithful Mitchell-Netravali, and feather-blend into the output slab.
/// 5. Strictly gated behind `FidelityMode::GenerativeEnhancement`; refused under `FaithfulReconstruction`.
pub const ONNX_REAL_ESRGAN_DESIGN: OnnxRuntimeDesignSpec = OnnxRuntimeDesignSpec {
    runtime_version: "1.32.0",
    runtime_license: "MIT",
    runtime_url: "https://github.com/microsoft/onnxruntime/releases/download/v1.32.0/onnxruntime-win-x64-1.32.0.zip",
    runtime_zip_bytes: 96_945_131,
    model_name: "RealESRGAN_x4plus.onnx",
    model_license: "BSD-3-Clause",
    c_api_entrypoint: "OrtGetApiBase",
    tensor_layout: "NCHW [1, 3, H, W] float32 -> [1, 3, 4*H, 4*W] float32",
    tile_overlap_px: 16,
};

/// Configuration for probing a staged ONNX Runtime dynamic library + model file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnnxUpscalerConfig {
    pub runtime_dir: PathBuf,
    pub model_path: PathBuf,
    pub scale_factor: u32,
}

/// Validates and loads the ONNX Runtime C-ABI entry symbol (`OrtGetApiBase`) via `DynLib`.
pub fn probe_onnx_runtime_library(runtime_dir: &Path) -> Result<DynLib, EnhanceError> {
    #[cfg(windows)]
    const ORT_LIB: &str = "onnxruntime.dll";
    #[cfg(target_os = "linux")]
    const ORT_LIB: &str = "libonnxruntime.so";
    #[cfg(target_os = "macos")]
    const ORT_LIB: &str = "libonnxruntime.dylib";

    let lib = DynLib::open_in_dir(runtime_dir, ORT_LIB).map_err(|e| {
        EnhanceError::Backend(format!(
            "failed to load ONNX Runtime from {}: {e}",
            runtime_dir.display()
        ))
    })?;
    // Verify `OrtGetApiBase` symbol is exported.
    type GetApiBaseFn = unsafe extern "C" fn() -> *const core::ffi::c_void;
    // SAFETY: `OrtGetApiBase` is the canonical zero-arg C-ABI entrypoint of `onnxruntime_c_api.h`.
    let _entry: GetApiBaseFn = unsafe { lib.symbol_str("OrtGetApiBase") }.map_err(|e| {
        EnhanceError::Backend(format!("missing OrtGetApiBase symbol: {e}"))
    })?;
    Ok(lib)
}

/// Enhancement request executed by [`EnhancementEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnhancementRequest {
    pub target_width: u32,
    pub target_height: u32,
    pub content_hint: ContentHint,
    /// Optional explicit override; when `None`, selects a default algorithm from [`ContentHint`].
    pub faithful_algorithm: Option<UpscaleAlgorithm>,
    /// Whether to run the configured denoiser prior to upscaling (if a denoiser is attached).
    pub enable_denoise: bool,
}

/// Output of an in-memory [`EnhancementEngine::process_rgba32f`] pass.
#[derive(Debug, Clone, PartialEq)]
pub struct EnhancementOutput {
    pub width: u32,
    pub height: u32,
    pub rgba32f: Vec<f32>,
    pub used_algorithm_label: String,
    pub denoised: bool,
}

/// Unified entry point coordinating denoising, faithful/neural upscaling, and out-of-core tiling.
pub struct EnhancementEngine<'a> {
    pub mode: FidelityMode,
    pub budget: ResourceBudget,
    pub denoiser: Option<&'a dyn ImageDenoiser>,
    pub neural_backend: Option<&'a dyn NeuralUpscalerBackend>,
}

impl<'a> EnhancementEngine<'a> {
    #[must_use]
    pub fn new(mode: FidelityMode, budget: ResourceBudget) -> Self {
        Self {
            mode,
            budget,
            denoiser: None,
            neural_backend: None,
        }
    }

    #[must_use]
    pub fn with_denoiser(mut self, denoiser: &'a dyn ImageDenoiser) -> Self {
        self.denoiser = Some(denoiser);
        self
    }

    #[must_use]
    pub fn with_neural_backend(mut self, backend: &'a dyn NeuralUpscalerBackend) -> Self {
        self.neural_backend = Some(backend);
        self
    }

    /// Chooses the default faithful upscaling kernel for a [`ContentHint`].
    #[must_use]
    pub const fn default_algorithm_for_hint(hint: ContentHint) -> UpscaleAlgorithm {
        match hint {
            ContentHint::RenderedImage | ContentHint::Photograph => UpscaleAlgorithm::EdgeDirected,
            ContentHint::TextureMap => UpscaleAlgorithm::MitchellNetravali,
            ContentHint::VideoFrame => UpscaleAlgorithm::Lanczos3,
        }
    }

    fn effective_threads(&self) -> usize {
        if self.budget.max_threads > 0 {
            self.budget.max_threads
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
        }
    }

    fn validate_backend_policy(&self) -> Result<(), EnhanceError> {
        if let Some(backend) = self.neural_backend
            && self.mode == FidelityMode::FaithfulReconstruction
            && backend.is_generative()
        {
            return Err(EnhanceError::HallucinationProhibited {
                backend: backend.name().to_string(),
                mode: self.mode,
            });
        }
        Ok(())
    }

    /// Runs optional denoising + upscaling on an in-memory HDR `RGBA32F` input.
    pub fn process_rgba32f(
        &self,
        input: &DenoiseInput<'_>,
        request: EnhancementRequest,
    ) -> Result<EnhancementOutput, EnhanceError> {
        self.validate_backend_policy()?;
        let _pixels = input.validate()?;
        if request.target_width == 0 || request.target_height == 0 {
            return Err(EnhanceError::InvalidConfiguration(
                "target dimensions must be > 0".into(),
            ));
        }

        let (working_buf, denoised) = if request.enable_denoise {
            if let Some(d) = self.denoiser {
                (d.denoise(input)?.rgba32f, true)
            } else {
                (input.beauty_rgba32f.to_vec(), false)
            }
        } else {
            (input.beauty_rgba32f.to_vec(), false)
        };

        if let Some(backend) = self.neural_backend
            && self.mode == FidelityMode::GenerativeEnhancement
        {
            let sf = backend.scale_factor().max(1);
            let expected_w = input.width.saturating_mul(sf);
            let expected_h = input.height.saturating_mul(sf);
            let (nw, nh, neural_out) =
                backend.upscale_tile(&working_buf, input.width, input.height, request.content_hint)?;
            if nw != expected_w || nh != expected_h {
                return Err(EnhanceError::Backend(format!(
                    "neural backend returned {nw}x{nh}, expected {expected_w}x{expected_h}"
                )));
            }
            let final_buf = if nw == request.target_width && nh == request.target_height {
                neural_out
            } else {
                let algo = request
                    .faithful_algorithm
                    .unwrap_or_else(|| Self::default_algorithm_for_hint(request.content_hint));
                upscale_rgba32f(
                    &neural_out,
                    nw,
                    nh,
                    request.target_width,
                    request.target_height,
                    algo,
                    self.effective_threads(),
                )?
            };
            return Ok(EnhancementOutput {
                width: request.target_width,
                height: request.target_height,
                rgba32f: final_buf,
                used_algorithm_label: format!("Neural({})", backend.name()),
                denoised,
            });
        }

        let algo = request
            .faithful_algorithm
            .unwrap_or_else(|| Self::default_algorithm_for_hint(request.content_hint));
        let out = if input.width == request.target_width && input.height == request.target_height {
            working_buf
        } else {
            upscale_rgba32f(
                &working_buf,
                input.width,
                input.height,
                request.target_width,
                request.target_height,
                algo,
                self.effective_threads(),
            )?
        };
        Ok(EnhancementOutput {
            width: request.target_width,
            height: request.target_height,
            rgba32f: out,
            used_algorithm_label: format!("{algo:?}"),
            denoised,
        })
    }

    /// Streams a large image out-of-core from `source` to `out_png_path` using [`ResourceBudget`].
    pub fn stream_upscale_to_png(
        &self,
        source: &mut dyn TiledSource,
        out_png_path: &Path,
        out_slab_path: Option<&Path>,
        request: EnhancementRequest,
        format: StreamPixelFormat,
        fast_png: bool,
    ) -> Result<TiledRunReport, EnhanceError> {
        self.validate_backend_policy()?;
        if self.neural_backend.is_some() && self.mode == FidelityMode::GenerativeEnhancement {
            return Err(EnhanceError::InvalidConfiguration(
                "streaming out-of-core neural path requires explicit tile backend adapter; use faithful algorithm for streaming".into(),
            ));
        }
        let algo = request
            .faithful_algorithm
            .unwrap_or_else(|| Self::default_algorithm_for_hint(request.content_hint));
        let cfg = TiledUpscaleConfig {
            dst_width: request.target_width,
            dst_height: request.target_height,
            algorithm: algo,
            format,
            max_ram_bytes: self.budget.max_ram_bytes,
            threads: self.effective_threads(),
            halo: self.budget.tile_overlap,
            checkpoint_dir: self.budget.checkpoint_dir.clone(),
            fast_png,
            stop_after_bands: None,
        };
        Ok(run_tiled_upscale_to_png(source, out_png_path, out_slab_path, &cfg)?)
    }

    /// Convenience helper wrapping an in-memory `RGBA32F` source for out-of-core streaming PNG output.
    #[allow(clippy::too_many_arguments)]
    pub fn stream_memory_rgba32f_to_png(
        &self,
        src_rgba32f: &[f32],
        src_width: u32,
        src_height: u32,
        out_png_path: &Path,
        request: EnhancementRequest,
        format: StreamPixelFormat,
        fast_png: bool,
    ) -> Result<TiledRunReport, EnhanceError> {
        let mut src = MemoryRgba32fSource {
            width: src_width,
            height: src_height,
            rgba32f: src_rgba32f,
        };
        self.stream_upscale_to_png(&mut src, out_png_path, None, request, format, fast_png)
    }
}
