//! Bidirectional bridge between [`CompGraph`] and [`nodegraph::document::GraphDocument`].
//!
//! Preserves exact [`NodeId`]s, typed sockets (`Image`, `F64`), all compositor parameters,
//! lazy dirty-node recomputation inside `nodegraph::eval::Evaluator`, and canonical schema-1
//! `.bsg` serialization round-trips while rejecting cycles, unknown kinds, missing inputs,
//! invalid parameters, and socket type mismatches.

use std::collections::BTreeMap;
use std::fmt;
use std::mem::ManuallyDrop;
use std::sync::Arc;

use color::ColorPipelineSpec;
use color::ocio::{Lut3D as ColorLut3D, OcioViewConfig, ViewTransform, WorkingSpace};
use color::ocio_lut::{BakedLut3D, LutDomain};
use color::ocio_native::TransformDirection;
use nodegraph::document::GraphDocument;
use nodegraph::eval::EvalError;
use nodegraph::format::{self, FormatError};
use nodegraph::graph::{
    Graph as NgGraph, GraphError as NgGraphError, Node as NgNode, NodeId as NgNodeId, Position,
};
use nodegraph::kind::{KindRegistry, NodeError, NodeKind, ParamDesc, PortDesc};
use nodegraph::subgraph::{AssetSource, SubgraphError};
use nodegraph::value::{ImageBuf, Value, ValueType};

use crate::grade::{
    ColorWheelsGrade, Lut3DInterpolation, Lut3DSource, apply_color_grade_slice, apply_lut3d_slice,
    apply_ocio_transform_slice,
};
use crate::graph::{CompGraph, CompOp, GraphError, NodeId};
use crate::image::{
    ImageError, ImageRgba, MergeMode, apply_gaussian_blur_slice, composite_over_slices,
    merge_slices, validate_pixels,
};
use crate::keyer::{ChromaKeyParams, apply_chroma_key_slice};
use crate::mask::{
    BezierVertex, MAX_CONTOUR_VERTICES, MAX_MASK_DIM, MaskMode, RotoContour, RotoMask,
    apply_mask_slices, validate_mask_dims,
};
use crate::tracker::{Homography, apply_planar_warp_slice};

pub const COMP_SOURCE: &str = "comp.source";
pub const COMP_CHROMA_KEY: &str = "comp.chroma_key";
pub const COMP_COLOR_GRADE: &str = "comp.color_grade";
pub const COMP_TRANSFORM_OVER: &str = "comp.transform_over";
pub const COMP_OCIO_TRANSFORM: &str = "comp.ocio_transform";
pub const COMP_LUT3D: &str = "comp.lut3d";
pub const COMP_MERGE: &str = "comp.merge";
pub const COMP_GAUSSIAN_BLUR: &str = "comp.gaussian_blur";
pub const COMP_PLANAR_WARP: &str = "comp.planar_warp";
pub const COMP_ROTO_MASK: &str = "comp.roto_mask";
pub const COMP_APPLY_MASK: &str = "comp.apply_mask";

const MAX_CODEC_STR_LEN: usize = 65_536;
const MAX_CUBE_LUT_SIZE: usize = 65;
const MAX_BAKED_LUT_SIZE: usize = 129;
/// Maximum number of nodes allowed when opening or evaluating an untrusted `.bsg` compositor
/// document (aligned with `CompositorConfig`'s `max_nodes <= 4096`). Not applied on the encode
/// path (`comp_graph_to_nodegraph` / `comp_graph_to_text`), so pre-existing in-memory
/// `CompGraph`s with arbitrary caller-chosen `max_nodes` still serialize unchanged.
pub const MAX_BRIDGE_NODES: usize = 4_096;
/// Maximum width or height accepted per side when decoding a `comp.source` node from `.bsg` or
/// converting an `ImageBuf` back to `ImageRgba` (matching pre-existing source image limits;
/// total memory across the graph is bounded by [`MAX_BRIDGE_GRAPH_PIXELS`]).
pub const MAX_SOURCE_DIM: usize = 16_384;
/// Maximum cumulative cached pixels across **all** image-producing nodes when opening or
/// evaluating an untrusted `.bsg` compositor document (`536_870_912` = `8 * 8192^2` =
/// `16 * 7680x4320` 8K-UHD = `32 * 4096^2` = `64 * 3840x2160` 4K-UHD = `22 * 12000x2000`,
/// bounding total cached RGBA32F memory during `GraphDocument::evaluate` to `<= 8 GiB`).
///
/// Every image-producing node is counted: `comp.source` (including `"solid"`, `"rgba32f_b64u"`,
/// and external `"ref"` sources, because `GraphDocument::evaluate` caches each resolved `"ref"`
/// frame as an `ImageBuf`), `comp.roto_mask`, and every downstream compositing operator whose
/// output frame dimensions propagate from its inputs. Not applied on the encode path
/// (`comp_graph_to_nodegraph` / `comp_graph_to_text`).
pub const MAX_BRIDGE_GRAPH_PIXELS: usize = 536_870_912;

/// Optional external frame library for `"ref"`-encoded `comp.source` nodes.
pub type SourceLibrary = Arc<BTreeMap<String, ImageRgba>>;

/// Errors raised during bidirectional [`CompGraph`] <-> [`GraphDocument`] conversion,
/// serialization, or evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeError {
    CompGraph(GraphError),
    NodeGraph(NgGraphError),
    Subgraph(SubgraphError),
    Format(FormatError),
    Eval(EvalError),
    UnknownNodeKind(String),
    MissingInput {
        node: NodeId,
        port: String,
    },
    BadSocket {
        node: NodeId,
        port: String,
        detail: String,
    },
    BadParam {
        node: NodeId,
        param: String,
        detail: String,
    },
    CycleDetected,
    NodeLimitExceeded,
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CompGraph(e) => write!(f, "compositor graph error: {e}"),
            Self::NodeGraph(e) => write!(f, "nodegraph error: {e}"),
            Self::Subgraph(e) => write!(f, "nodegraph document error: {e}"),
            Self::Format(e) => write!(f, "nodegraph format error: {e}"),
            Self::Eval(e) => write!(f, "nodegraph evaluation error: {e}"),
            Self::UnknownNodeKind(k) => write!(f, "unknown compositor node kind: {k}"),
            Self::MissingInput { node, port } => {
                write!(f, "node {node} missing required input socket `{port}`")
            }
            Self::BadSocket { node, port, detail } => {
                write!(f, "node {node} invalid socket `{port}`: {detail}")
            }
            Self::BadParam {
                node,
                param,
                detail,
            } => write!(f, "node {node} invalid parameter `{param}`: {detail}"),
            Self::CycleDetected => write!(f, "cycle detected in compositor graph"),
            Self::NodeLimitExceeded => write!(f, "compositor node limit exceeded"),
        }
    }
}

impl std::error::Error for BridgeError {}

impl From<GraphError> for BridgeError {
    fn from(e: GraphError) -> Self {
        Self::CompGraph(e)
    }
}

impl From<ImageError> for BridgeError {
    fn from(e: ImageError) -> Self {
        Self::CompGraph(GraphError::Image(e))
    }
}

impl From<NgGraphError> for BridgeError {
    fn from(e: NgGraphError) -> Self {
        Self::NodeGraph(e)
    }
}

impl From<SubgraphError> for BridgeError {
    fn from(e: SubgraphError) -> Self {
        Self::Subgraph(e)
    }
}

impl From<FormatError> for BridgeError {
    fn from(e: FormatError) -> Self {
        Self::Format(e)
    }
}

impl From<EvalError> for BridgeError {
    fn from(e: EvalError) -> Self {
        Self::Eval(e)
    }
}

/// Converts a linear straight [`ImageRgba`] into a flat RGBA32F [`nodegraph::value::ImageBuf`].
pub fn image_rgba_to_buf(img: &ImageRgba) -> Result<ImageBuf, ImageError> {
    img.validate()?;
    let width = u32::try_from(img.width).map_err(|_| ImageError::InvalidDimensions)?;
    let height = u32::try_from(img.height).map_err(|_| ImageError::InvalidDimensions)?;
    let mut pixels = Vec::with_capacity(img.pixels.len().saturating_mul(4));
    for p in &img.pixels {
        pixels.extend_from_slice(p);
    }
    Ok(ImageBuf {
        width,
        height,
        pixels,
    })
}

/// Zero-copy conversion from an owned [`ImageRgba`] into a flat [`ImageBuf`], reusing the
/// underlying `Vec` allocation without allocating a second multi-gigabyte buffer.
fn image_rgba_into_buf(img: ImageRgba) -> Result<ImageBuf, ImageError> {
    img.validate()?;
    let width = u32::try_from(img.width).map_err(|_| ImageError::InvalidDimensions)?;
    let height = u32::try_from(img.height).map_err(|_| ImageError::InvalidDimensions)?;
    let len = img
        .pixels
        .len()
        .checked_mul(4)
        .ok_or(ImageError::InvalidDimensions)?;
    let cap = img
        .pixels
        .capacity()
        .checked_mul(4)
        .ok_or(ImageError::InvalidDimensions)?;
    let mut raw = ManuallyDrop::new(img.pixels);
    let ptr = raw.as_mut_ptr().cast::<f32>();
    // SAFETY: `[f32; 4]` and `f32` have identical alignment (4) and `size_of::<[f32; 4]>() == 4 * size_of::<f32>()`,
    // so `Layout::array::<[f32; 4]>(raw.capacity())` equals `Layout::array::<f32>(cap)`.
    // `raw` is wrapped in `ManuallyDrop`, transferring sole ownership of the allocation to `pixels`.
    let pixels = unsafe { Vec::from_raw_parts(ptr, len, cap) };
    Ok(ImageBuf {
        width,
        height,
        pixels,
    })
}

/// Validates and borrows an [`ImageBuf`]'s pixels as `&[[f32; 4]]` without copying.
fn buf_as_rgba_slice(buf: &ImageBuf) -> Result<(usize, usize, &[[f32; 4]]), ImageError> {
    let width = buf.width as usize;
    let height = buf.height as usize;
    validate_source_dims(width, height)?;
    let expected = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or(ImageError::InvalidDimensions)?;
    if buf.pixels.len() != expected {
        return Err(ImageError::BufferMismatch);
    }
    let pixels = buf.pixels.as_chunks::<4>().0;
    validate_pixels(width, height, pixels)?;
    Ok((width, height, pixels))
}

/// Zero-copy conversion from an owned [`ImageBuf`] into a validated [`ImageRgba`] whenever the
/// vector's capacity is a multiple of 4 (which all RGBA32F allocations satisfy).
fn image_buf_into_rgba(buf: ImageBuf) -> Result<ImageRgba, ImageError> {
    let (width, height, _) = buf_as_rgba_slice(&buf)?;
    let len = buf.pixels.len();
    let cap = buf.pixels.capacity();
    if cap.is_multiple_of(4) {
        let mut raw = ManuallyDrop::new(buf.pixels);
        let ptr = raw.as_mut_ptr().cast::<[f32; 4]>();
        // SAFETY: `f32` and `[f32; 4]` have identical alignment (4), `len % 4 == 0` (checked by
        // `buf_as_rgba_slice`), and `cap % 4 == 0`, so `Layout::array::<f32>(cap)` equals
        // `Layout::array::<[f32; 4]>(cap / 4)`. `raw` is `ManuallyDrop`, transferring sole ownership.
        let pixels = unsafe { Vec::from_raw_parts(ptr, len / 4, cap / 4) };
        Ok(ImageRgba {
            width,
            height,
            pixels,
        })
    } else {
        let pixels = buf.pixels.as_chunks::<4>().0.to_vec();
        Ok(ImageRgba {
            width,
            height,
            pixels,
        })
    }
}

/// Converts a flat RGBA32F [`nodegraph::value::ImageBuf`] back into a validated [`ImageRgba`].
pub fn image_buf_to_rgba(buf: &ImageBuf) -> Result<ImageRgba, ImageError> {
    let (width, height, pixels) = buf_as_rgba_slice(buf)?;
    Ok(ImageRgba {
        width,
        height,
        pixels: pixels.to_vec(),
    })
}

/// Registers all `comp.*` [`NodeKind`]s with inline pixel sources only.
///
/// **Security note:** Calling raw `GraphDocument::open` / `GraphDocument::evaluate` directly with
/// this registry enforces per-node image/mask bounds only and skips whole-graph pixel and
/// node-count budgets ([`MAX_BRIDGE_GRAPH_PIXELS`], [`MAX_BRIDGE_NODES`]). Raw `evaluate` is not
/// a safe entry point for untrusted `.bsg` files; always open and evaluate untrusted documents
/// through [`open_compositor_document`] / [`eval_document_image`].
pub fn register_compositor_kinds(registry: &mut KindRegistry) -> Result<(), NodeError> {
    register_compositor_kinds_with_sources(registry, Arc::new(BTreeMap::new()))
}

/// Registers all `comp.*` [`NodeKind`]s with an external [`SourceLibrary`] for `"ref"` sources.
///
/// **Security note:** Calling raw `GraphDocument::open` / `GraphDocument::evaluate` directly with
/// this registry enforces per-node image/mask bounds only and skips whole-graph pixel and
/// node-count budgets ([`MAX_BRIDGE_GRAPH_PIXELS`], [`MAX_BRIDGE_NODES`]). Raw `evaluate` is not
/// a safe entry point for untrusted `.bsg` files; always open and evaluate untrusted documents
/// through [`open_compositor_document_with_sources`] / [`eval_document_image`].
pub fn register_compositor_kinds_with_sources(
    registry: &mut KindRegistry,
    sources: SourceLibrary,
) -> Result<(), NodeError> {
    let img_port = |name: &str| PortDesc {
        name: name.into(),
        value_type: ValueType::Image,
    };
    let f64_port = |name: &str| PortDesc {
        name: name.into(),
        value_type: ValueType::F64,
    };
    let param = |name: &str, value_type: ValueType| ParamDesc {
        name: name.into(),
        value_type,
    };

    let kinds: Vec<CompNodeKind> = vec![
        CompNodeKind {
            op: CompKindTag::Source,
            name: COMP_SOURCE,
            inputs: vec![],
            outputs: vec![img_port("out")],
            params: vec![
                param("width", ValueType::Int),
                param("height", ValueType::Int),
                param("encoding", ValueType::Text),
                param("data", ValueType::Text),
            ],
            sources: Some(sources),
        },
        CompNodeKind {
            op: CompKindTag::ChromaKey,
            name: COMP_CHROMA_KEY,
            inputs: vec![img_port("in")],
            outputs: vec![img_port("out")],
            params: vec![
                param("screen_r", ValueType::F64),
                param("screen_g", ValueType::F64),
                param("screen_b", ValueType::F64),
                param("tolerance_low", ValueType::F64),
                param("tolerance_high", ValueType::F64),
                param("spill_suppress", ValueType::F64),
            ],
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::ColorGrade,
            name: COMP_COLOR_GRADE,
            inputs: vec![img_port("in")],
            outputs: vec![img_port("out")],
            params: vec![
                param("lift_r", ValueType::F64),
                param("lift_g", ValueType::F64),
                param("lift_b", ValueType::F64),
                param("gamma_r", ValueType::F64),
                param("gamma_g", ValueType::F64),
                param("gamma_b", ValueType::F64),
                param("gain_r", ValueType::F64),
                param("gain_g", ValueType::F64),
                param("gain_b", ValueType::F64),
                param("saturation", ValueType::F64),
                param("exposure_stops", ValueType::F64),
            ],
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::TransformOver,
            name: COMP_TRANSFORM_OVER,
            inputs: vec![img_port("bg"), img_port("fg")],
            outputs: vec![img_port("out")],
            params: vec![param("dx", ValueType::F64), param("dy", ValueType::F64)],
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::OcioTransform,
            name: COMP_OCIO_TRANSFORM,
            inputs: vec![img_port("in")],
            outputs: vec![img_port("out")],
            params: vec![param("spec", ValueType::Text)],
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::Lut3D,
            name: COMP_LUT3D,
            inputs: vec![img_port("in")],
            outputs: vec![img_port("out")],
            params: vec![
                param("interpolation", ValueType::Text),
                param("lut", ValueType::Text),
            ],
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::Merge,
            name: COMP_MERGE,
            inputs: vec![img_port("bg"), img_port("fg")],
            outputs: vec![img_port("out")],
            params: vec![param("mode", ValueType::Text), param("mix", ValueType::F64)],
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::GaussianBlur,
            name: COMP_GAUSSIAN_BLUR,
            inputs: vec![img_port("in")],
            outputs: vec![img_port("out")],
            params: vec![
                param("sigma_x", ValueType::F64),
                param("sigma_y", ValueType::F64),
            ],
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::PlanarWarp,
            name: COMP_PLANAR_WARP,
            inputs: vec![img_port("in")],
            outputs: vec![img_port("out")],
            params: homography_param_descs(),
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::RotoMask,
            name: COMP_ROTO_MASK,
            inputs: vec![],
            outputs: vec![img_port("out"), f64_port("area")],
            params: {
                let mut ps = vec![
                    param("width", ValueType::Int),
                    param("height", ValueType::Int),
                    param("contour", ValueType::Text),
                    param("feather", ValueType::F64),
                    param("invert", ValueType::Bool),
                    param("opacity", ValueType::F64),
                ];
                ps.extend(homography_param_descs());
                ps
            },
            sources: None,
        },
        CompNodeKind {
            op: CompKindTag::ApplyMask,
            name: COMP_APPLY_MASK,
            inputs: vec![img_port("in"), img_port("mask")],
            outputs: vec![img_port("out")],
            params: vec![
                param("mode", ValueType::Text),
                param("invert", ValueType::Bool),
                param("mix", ValueType::F64),
            ],
            sources: None,
        },
    ];

    for kind in kinds {
        registry.add(Box::new(kind))?;
    }
    Ok(())
}

fn homography_param_descs() -> Vec<ParamDesc> {
    [
        "h00", "h01", "h02", "h10", "h11", "h12", "h20", "h21", "h22",
    ]
    .into_iter()
    .map(|name| ParamDesc {
        name: name.into(),
        value_type: ValueType::F64,
    })
    .collect()
}

#[derive(Clone, Copy)]
enum CompKindTag {
    Source,
    ChromaKey,
    ColorGrade,
    TransformOver,
    OcioTransform,
    Lut3D,
    Merge,
    GaussianBlur,
    PlanarWarp,
    RotoMask,
    ApplyMask,
}

struct CompNodeKind {
    op: CompKindTag,
    name: &'static str,
    inputs: Vec<PortDesc>,
    outputs: Vec<PortDesc>,
    params: Vec<ParamDesc>,
    sources: Option<SourceLibrary>,
}

impl NodeKind for CompNodeKind {
    fn type_name(&self) -> &str {
        self.name
    }

    fn inputs(&self) -> &[PortDesc] {
        &self.inputs
    }

    fn outputs(&self) -> &[PortDesc] {
        &self.outputs
    }

    fn params(&self) -> &[ParamDesc] {
        &self.params
    }

    fn eval(&self, params: &[Value], inputs: &[Value]) -> Result<Vec<Value>, NodeError> {
        if params.len() != self.params.len() || inputs.len() != self.inputs.len() {
            return Err(NodeError::Evaluation(format!(
                "{}: argument count mismatch",
                self.name
            )));
        }
        let img_in = |idx: usize| -> Result<(usize, usize, &[[f32; 4]]), NodeError> {
            match &inputs[idx] {
                Value::Image(buf) => buf_as_rgba_slice(buf)
                    .map_err(|e| NodeError::Evaluation(format!("{}: {e}", self.name))),
                other => Err(NodeError::Evaluation(format!(
                    "{}: expected Image input, got {:?}",
                    self.name,
                    other.type_of()
                ))),
            }
        };
        let to_out = |img: ImageRgba| -> Result<Vec<Value>, NodeError> {
            let buf = image_rgba_into_buf(img)
                .map_err(|e| NodeError::Evaluation(format!("{}: {e}", self.name)))?;
            Ok(vec![Value::Image(buf)])
        };

        match self.op {
            CompKindTag::Source => {
                let w = param_usize(params, 0, "width")?;
                let h = param_usize(params, 1, "height")?;
                let enc = param_str(params, 2, "encoding")?;
                let data = param_str(params, 3, "data")?;
                let buf = decode_source_to_buf(w, h, enc, data, self.sources.as_deref())
                    .map_err(NodeError::Evaluation)?;
                Ok(vec![Value::Image(buf)])
            }
            CompKindTag::ChromaKey => {
                let (w, h, px) = img_in(0)?;
                let p = parse_chroma_key_params(params).map_err(NodeError::Evaluation)?;
                validate_op_eval(&CompOp::ChromaKey {
                    input: 0,
                    params: p,
                })?;
                to_out(apply_chroma_key_slice(w, h, px, &p))
            }
            CompKindTag::ColorGrade => {
                let (w, h, px) = img_in(0)?;
                let grade = parse_color_grade_params(params).map_err(NodeError::Evaluation)?;
                validate_op_eval(&CompOp::ColorGrade { input: 0, grade })?;
                to_out(apply_color_grade_slice(w, h, px, &grade))
            }
            CompKindTag::TransformOver => {
                let (bw, bh, bg) = img_in(0)?;
                let (fw, fh, fg) = img_in(1)?;
                let dx = param_f64(params, 0, "dx")?;
                let dy = param_f64(params, 1, "dy")?;
                let out = composite_over_slices(bw, bh, bg, fw, fh, fg, dx, dy)
                    .map_err(|e| NodeError::Evaluation(e.to_string()))?;
                to_out(out)
            }
            CompKindTag::OcioTransform => {
                let (w, h, px) = img_in(0)?;
                let spec = decode_color_pipeline_spec(param_str(params, 0, "spec")?)
                    .map_err(NodeError::Evaluation)?;
                let out = apply_ocio_transform_slice(w, h, px, &spec)
                    .map_err(|e| NodeError::Evaluation(e.to_string()))?;
                to_out(out)
            }
            CompKindTag::Lut3D => {
                let (w, h, px) = img_in(0)?;
                let interp = parse_lut_interp(param_str(params, 0, "interpolation")?)
                    .map_err(NodeError::Evaluation)?;
                let lut = decode_lut3d_source(param_str(params, 1, "lut")?)
                    .map_err(NodeError::Evaluation)?;
                let out = apply_lut3d_slice(w, h, px, &lut, interp)
                    .map_err(|e| NodeError::Evaluation(e.to_string()))?;
                to_out(out)
            }
            CompKindTag::Merge => {
                let (bw, bh, bg) = img_in(0)?;
                let (fw, fh, fg) = img_in(1)?;
                let mode = parse_merge_mode(param_str(params, 0, "mode")?)
                    .map_err(NodeError::Evaluation)?;
                let mix = param_f64(params, 1, "mix")? as f32;
                let out = merge_slices(bw, bh, bg, fw, fh, fg, mode, mix)
                    .map_err(|e| NodeError::Evaluation(e.to_string()))?;
                to_out(out)
            }
            CompKindTag::GaussianBlur => {
                let (w, h, px) = img_in(0)?;
                let sigma_x = param_f64(params, 0, "sigma_x")? as f32;
                let sigma_y = param_f64(params, 1, "sigma_y")? as f32;
                let out = apply_gaussian_blur_slice(w, h, px, sigma_x, sigma_y)
                    .map_err(|e| NodeError::Evaluation(e.to_string()))?;
                to_out(out)
            }
            CompKindTag::PlanarWarp => {
                let (w, h, px) = img_in(0)?;
                let h_mat = parse_homography_params(params, 0).map_err(NodeError::Evaluation)?;
                let out = apply_planar_warp_slice(w, h, px, &h_mat)
                    .map_err(|e| NodeError::Evaluation(e.to_string()))?;
                to_out(out)
            }
            CompKindTag::RotoMask => {
                let w = param_usize(params, 0, "width")?;
                let h = param_usize(params, 1, "height")?;
                validate_mask_dims(w, h).map_err(|e| NodeError::Evaluation(e.to_string()))?;
                let contour = decode_roto_contour(param_str(params, 2, "contour")?)
                    .map_err(NodeError::Evaluation)?;
                let feather = param_f64(params, 3, "feather")? as f32;
                let invert = param_bool(params, 4, "invert")?;
                let opacity = param_f64(params, 5, "opacity")? as f32;
                let homography =
                    parse_homography_params(params, 6).map_err(NodeError::Evaluation)?;
                let mask = RotoMask {
                    contour,
                    feather,
                    invert,
                    opacity,
                    homography,
                };
                let matte = mask
                    .rasterize_matte(w, h)
                    .map_err(|e| NodeError::Evaluation(e.to_string()))?;
                let width_u32 = u32::try_from(w).map_err(|_| {
                    NodeError::Evaluation(ImageError::InvalidDimensions.to_string())
                })?;
                let height_u32 = u32::try_from(h).map_err(|_| {
                    NodeError::Evaluation(ImageError::InvalidDimensions.to_string())
                })?;
                let mut area = 0.0_f64;
                let mut pixels = Vec::with_capacity(matte.len().saturating_mul(4));
                for m in matte {
                    area += f64::from(m);
                    pixels.extend_from_slice(&[m, m, m, m]);
                }
                let buf = ImageBuf {
                    width: width_u32,
                    height: height_u32,
                    pixels,
                };
                Ok(vec![Value::Image(buf), Value::F64(area)])
            }
            CompKindTag::ApplyMask => {
                let (w, h, src) = img_in(0)?;
                let (mw, mh, mask) = img_in(1)?;
                let mode = parse_mask_mode(param_str(params, 0, "mode")?)
                    .map_err(NodeError::Evaluation)?;
                let invert = param_bool(params, 1, "invert")?;
                let mix = param_f64(params, 2, "mix")? as f32;
                let out = apply_mask_slices(w, h, src, mw, mh, mask, mode, invert, mix)
                    .map_err(|e| NodeError::Evaluation(e.to_string()))?;
                to_out(out)
            }
        }
    }
}

fn validate_op_eval(op: &CompOp) -> Result<(), NodeError> {
    op.validate()
        .map_err(|e| NodeError::Evaluation(e.to_string()))
}

struct NoAssets;
impl AssetSource for NoAssets {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        Err(SubgraphError::MissingAsset { path: path.into() })
    }
}

/// Converts a [`CompGraph`] into a validated [`nodegraph::graph::Graph`], preserving exact
/// [`NodeId`]s, typed sockets, and all node parameters.
///
/// By design, this encode path does not enforce [`MAX_BRIDGE_NODES`] or
/// [`MAX_BRIDGE_GRAPH_PIXELS`] on already-constructed in-memory `CompGraph`s so pre-existing
/// graphs of arbitrary size serialize unchanged. Consequently, a graph produced here may be
/// rejected when opened through [`open_compositor_document`] or converted/evaluated via
/// [`nodegraph_to_comp_graph`] / [`eval_document_image`] if it exceeds those untrusted-document
/// budgets.
pub fn comp_graph_to_nodegraph(graph: &CompGraph) -> Result<NgGraph, BridgeError> {
    let mut registry = KindRegistry::new();
    register_compositor_kinds(&mut registry)
        .map_err(|e| BridgeError::NodeGraph(NgGraphError::Kind(e)))?;

    // Compute deterministic topological depths while checking for cycles and missing refs.
    let depths = compute_comp_depths(graph)?;
    let mut row_per_depth: BTreeMap<usize, usize> = BTreeMap::new();

    let mut ng = NgGraph::new();
    let mut edges: Vec<(NodeId, NodeId, &'static str)> = Vec::new();

    for (id, op) in graph.nodes() {
        op.validate()?;
        let depth = depths[&id];
        let row = row_per_depth.entry(depth).or_insert(0);
        let pos = Position {
            x: (depth as f32) * 240.0,
            y: (*row as f32) * 140.0,
        };
        *row += 1;

        let (type_name, params) = match op {
            CompOp::Source(img) => {
                let (enc, data) = encode_source_image(img)?;
                (
                    COMP_SOURCE,
                    vec![
                        Value::Int(img.width as i64),
                        Value::Int(img.height as i64),
                        Value::Text(enc.into()),
                        Value::Text(data),
                    ],
                )
            }
            CompOp::ChromaKey { input, params } => {
                edges.push((*input, id, "in"));
                (
                    COMP_CHROMA_KEY,
                    vec![
                        Value::F64(f64::from(params.screen_rgb[0])),
                        Value::F64(f64::from(params.screen_rgb[1])),
                        Value::F64(f64::from(params.screen_rgb[2])),
                        Value::F64(f64::from(params.tolerance_low)),
                        Value::F64(f64::from(params.tolerance_high)),
                        Value::F64(f64::from(params.spill_suppress)),
                    ],
                )
            }
            CompOp::ColorGrade { input, grade } => {
                edges.push((*input, id, "in"));
                (
                    COMP_COLOR_GRADE,
                    vec![
                        Value::F64(f64::from(grade.lift[0])),
                        Value::F64(f64::from(grade.lift[1])),
                        Value::F64(f64::from(grade.lift[2])),
                        Value::F64(f64::from(grade.gamma[0])),
                        Value::F64(f64::from(grade.gamma[1])),
                        Value::F64(f64::from(grade.gamma[2])),
                        Value::F64(f64::from(grade.gain[0])),
                        Value::F64(f64::from(grade.gain[1])),
                        Value::F64(f64::from(grade.gain[2])),
                        Value::F64(f64::from(grade.saturation)),
                        Value::F64(f64::from(grade.exposure_stops)),
                    ],
                )
            }
            CompOp::TransformOver { bg, fg, dx, dy } => {
                edges.push((*bg, id, "bg"));
                edges.push((*fg, id, "fg"));
                (COMP_TRANSFORM_OVER, vec![Value::F64(*dx), Value::F64(*dy)])
            }
            CompOp::OcioTransform { input, spec } => {
                edges.push((*input, id, "in"));
                let encoded =
                    encode_color_pipeline_spec(spec).map_err(|detail| BridgeError::BadParam {
                        node: id,
                        param: "spec".into(),
                        detail,
                    })?;
                (COMP_OCIO_TRANSFORM, vec![Value::Text(encoded)])
            }
            CompOp::Lut3D {
                input,
                lut,
                interpolation,
            } => {
                edges.push((*input, id, "in"));
                let encoded = encode_lut3d_source(lut).map_err(|detail| BridgeError::BadParam {
                    node: id,
                    param: "lut".into(),
                    detail,
                })?;
                (
                    COMP_LUT3D,
                    vec![
                        Value::Text(lut_interp_to_str(*interpolation).into()),
                        Value::Text(encoded),
                    ],
                )
            }
            CompOp::Merge { bg, fg, mode, mix } => {
                edges.push((*bg, id, "bg"));
                edges.push((*fg, id, "fg"));
                (
                    COMP_MERGE,
                    vec![
                        Value::Text(merge_mode_to_str(*mode).into()),
                        Value::F64(f64::from(*mix)),
                    ],
                )
            }
            CompOp::GaussianBlur {
                input,
                sigma_x,
                sigma_y,
            } => {
                edges.push((*input, id, "in"));
                (
                    COMP_GAUSSIAN_BLUR,
                    vec![
                        Value::F64(f64::from(*sigma_x)),
                        Value::F64(f64::from(*sigma_y)),
                    ],
                )
            }
            CompOp::PlanarWarp { input, homography } => {
                edges.push((*input, id, "in"));
                (COMP_PLANAR_WARP, homography_to_values(homography))
            }
            CompOp::RotoMask {
                width,
                height,
                mask,
            } => {
                let encoded_contour =
                    encode_roto_contour(&mask.contour).map_err(|detail| BridgeError::BadParam {
                        node: id,
                        param: "contour".into(),
                        detail,
                    })?;
                let mut ps = vec![
                    Value::Int(*width as i64),
                    Value::Int(*height as i64),
                    Value::Text(encoded_contour),
                    Value::F64(f64::from(mask.feather)),
                    Value::Bool(mask.invert),
                    Value::F64(f64::from(mask.opacity)),
                ];
                ps.extend(homography_to_values(&mask.homography));
                (COMP_ROTO_MASK, ps)
            }
            CompOp::ApplyMask {
                input,
                mask,
                mode,
                invert,
                mix,
            } => {
                edges.push((*input, id, "in"));
                edges.push((*mask, id, "mask"));
                (
                    COMP_APPLY_MASK,
                    vec![
                        Value::Text(mask_mode_to_str(*mode).into()),
                        Value::Bool(*invert),
                        Value::F64(f64::from(*mix)),
                    ],
                )
            }
        };

        ng.add_node_with_id(&registry, NgNodeId(id), type_name, params, pos)?;
    }

    for (from, to, to_port) in edges {
        ng.connect(NgNodeId(from), "out", NgNodeId(to), to_port)?;
    }

    Ok(ng)
}

/// Serializes a [`CompGraph`] to canonical `nodegraph` schema-1 `.bsg` text.
///
/// By design, this encode path does not enforce [`MAX_BRIDGE_NODES`] or
/// [`MAX_BRIDGE_GRAPH_PIXELS`], so `.bsg` text written here from an oversized in-memory
/// `CompGraph` can be rejected by [`open_compositor_document`] if it exceeds those
/// untrusted-document budgets.
pub fn comp_graph_to_text(graph: &CompGraph) -> Result<String, BridgeError> {
    let ng = comp_graph_to_nodegraph(graph)?;
    Ok(format::write(&ng)?)
}

/// Converts a [`CompGraph`] into an editable, lazily evaluated [`nodegraph::document::GraphDocument`].
pub fn comp_graph_to_document(graph: &CompGraph) -> Result<GraphDocument, BridgeError> {
    let text = comp_graph_to_text(graph)?;
    open_compositor_document(&text)
}

/// Opens canonical schema-1 `.bsg` compositor graph text into a [`GraphDocument`].
pub fn open_compositor_document(text: &str) -> Result<GraphDocument, BridgeError> {
    let doc = GraphDocument::open(text, &NoAssets, &register_compositor_kinds)?;
    validate_graph_pixel_budget(doc.graph(), MAX_BRIDGE_NODES)?;
    Ok(doc)
}

/// Opens canonical schema-1 `.bsg` compositor graph text with an external [`SourceLibrary`].
pub fn open_compositor_document_with_sources(
    text: &str,
    sources: SourceLibrary,
) -> Result<GraphDocument, BridgeError> {
    let base = move |reg: &mut KindRegistry| {
        register_compositor_kinds_with_sources(reg, Arc::clone(&sources))
    };
    let doc = GraphDocument::open(text, &NoAssets, &base)?;
    validate_graph_pixel_budget(doc.graph(), MAX_BRIDGE_NODES)?;
    Ok(doc)
}

/// Reconstructs a [`CompGraph`] from a [`nodegraph::document::GraphDocument`], preserving exact
/// [`NodeId`]s and validating all sockets, parameters, and acyclicity.
pub fn document_to_comp_graph(
    doc: &GraphDocument,
    max_nodes: usize,
) -> Result<CompGraph, BridgeError> {
    nodegraph_to_comp_graph_with_sources(doc.graph(), max_nodes, None)
}

/// Reconstructs a [`CompGraph`] from a [`nodegraph::graph::Graph`], preserving exact [`NodeId`]s.
pub fn nodegraph_to_comp_graph(
    graph: &NgGraph,
    max_nodes: usize,
) -> Result<CompGraph, BridgeError> {
    nodegraph_to_comp_graph_with_sources(graph, max_nodes, None)
}

/// Reconstructs a [`CompGraph`] from a [`nodegraph::graph::Graph`], optionally resolving `"ref"`
/// source images from `sources`.
pub fn nodegraph_to_comp_graph_with_sources(
    graph: &NgGraph,
    max_nodes: usize,
    sources: Option<&BTreeMap<String, ImageRgba>>,
) -> Result<CompGraph, BridgeError> {
    validate_graph_pixel_budget(graph, max_nodes)?;

    let mut comp = CompGraph::new(max_nodes);
    for (ng_id, node) in graph.nodes() {
        let id = ng_id.0;
        let op = node_to_comp_op(graph, ng_id, node, sources)?;
        comp.add_node_with_id(id, op)?;
    }

    // Verify full acyclicity across all reconstructed nodes.
    let _ = compute_comp_depths(&comp)?;
    Ok(comp)
}

/// Evaluates `node`'s `"out"` socket on a [`GraphDocument`] and converts the result to [`ImageRgba`].
pub fn eval_document_image(
    doc: &mut GraphDocument,
    node: NodeId,
) -> Result<ImageRgba, BridgeError> {
    validate_graph_pixel_budget(doc.graph(), MAX_BRIDGE_NODES)?;
    let val = doc.evaluate(NgNodeId(node), "out")?;
    match val {
        Value::Image(buf) => image_buf_into_rgba(buf).map_err(|e| BridgeError::CompGraph(e.into())),
        other => Err(BridgeError::BadSocket {
            node,
            port: "out".into(),
            detail: format!("expected Image output, got {:?}", other.type_of()),
        }),
    }
}

fn validate_source_dims(width: usize, height: usize) -> Result<(), ImageError> {
    if width == 0 || height == 0 || width > MAX_SOURCE_DIM || height > MAX_SOURCE_DIM {
        return Err(ImageError::InvalidDimensions);
    }
    let count = width
        .checked_mul(height)
        .ok_or(ImageError::InvalidDimensions)?;
    if count > isize::MAX as usize / size_of::<[f32; 4]>() {
        return Err(ImageError::InvalidDimensions);
    }
    Ok(())
}

#[inline]
fn larger_dims(a: (usize, usize), b: (usize, usize)) -> (usize, usize) {
    if a.0.saturating_mul(a.1) >= b.0.saturating_mul(b.1) {
        a
    } else {
        b
    }
}

fn upstream_image_nodes(graph: &NgGraph, ng_id: NgNodeId, type_name: &str) -> Vec<NgNodeId> {
    let ports: &[&str] = match type_name {
        COMP_CHROMA_KEY | COMP_COLOR_GRADE | COMP_OCIO_TRANSFORM | COMP_LUT3D
        | COMP_GAUSSIAN_BLUR | COMP_PLANAR_WARP => &["in"],
        COMP_TRANSFORM_OVER | COMP_MERGE => &["bg", "fg"],
        COMP_APPLY_MASK => &["in", "mask"],
        _ => &[],
    };
    let mut deps = Vec::with_capacity(ports.len());
    for &port in ports {
        if let Some(edge) = graph.source_of(ng_id, port)
            && edge.from_port == "out"
        {
            deps.push(edge.from);
        }
    }
    deps
}

/// Enforces `max_nodes`, per-image dimension caps (`MAX_SOURCE_DIM` per side for `comp.source`,
/// `MAX_MASK_DIM`/`MAX_MASK_PIXELS` for `comp.roto_mask`), acyclicity, and
/// [`MAX_BRIDGE_GRAPH_PIXELS`] across **all** image-producing nodes in `graph`
/// (`comp.source` including `"ref"` sources, `comp.roto_mask`, and every downstream compositing
/// operator whose cached output frame inherits upstream dimensions).
fn validate_graph_pixel_budget(graph: &NgGraph, max_nodes: usize) -> Result<(), BridgeError> {
    if graph.node_count() > max_nodes {
        return Err(BridgeError::NodeLimitExceeded);
    }

    let mut state: BTreeMap<NgNodeId, u8> = BTreeMap::new();
    let mut resolved_dims: BTreeMap<NgNodeId, Option<(usize, usize)>> = BTreeMap::new();
    let all_ids: Vec<NgNodeId> = graph.nodes().map(|(id, _)| id).collect();

    for root in all_ids {
        if state.get(&root).copied() == Some(2) {
            continue;
        }
        let mut stack = vec![(root, false)];
        while let Some((ng_id, exiting)) = stack.pop() {
            if exiting {
                let node = graph
                    .node(ng_id)
                    .ok_or(BridgeError::NodeGraph(NgGraphError::UnknownNode(ng_id)))?;
                let dims = match node.type_name.as_str() {
                    COMP_SOURCE => {
                        let params: Vec<Value> =
                            node.params.iter().map(|(_, v)| v.clone()).collect();
                        let w = param_usize(&params, 0, "width").map_err(|e| {
                            BridgeError::BadParam {
                                node: ng_id.0,
                                param: "width".into(),
                                detail: e.to_string(),
                            }
                        })?;
                        let h = param_usize(&params, 1, "height").map_err(|e| {
                            BridgeError::BadParam {
                                node: ng_id.0,
                                param: "height".into(),
                                detail: e.to_string(),
                            }
                        })?;
                        validate_source_dims(w, h).map_err(|e| BridgeError::BadParam {
                            node: ng_id.0,
                            param: "dimensions".into(),
                            detail: format!(
                                "{w}x{h} exceeds per-source limit ({MAX_SOURCE_DIM} max dim per side): {e}"
                            ),
                        })?;
                        Some((w, h))
                    }
                    COMP_ROTO_MASK => {
                        let params: Vec<Value> =
                            node.params.iter().map(|(_, v)| v.clone()).collect();
                        let w = param_usize(&params, 0, "width").map_err(|e| {
                            BridgeError::BadParam {
                                node: ng_id.0,
                                param: "width".into(),
                                detail: e.to_string(),
                            }
                        })?;
                        let h = param_usize(&params, 1, "height").map_err(|e| {
                            BridgeError::BadParam {
                                node: ng_id.0,
                                param: "height".into(),
                                detail: e.to_string(),
                            }
                        })?;
                        validate_mask_dims(w, h).map_err(|e| BridgeError::BadParam {
                            node: ng_id.0,
                            param: "dimensions".into(),
                            detail: format!(
                                "{w}x{h} exceeds per-mask limit ({MAX_MASK_DIM}x{MAX_MASK_DIM}): {e}"
                            ),
                        })?;
                        Some((w, h))
                    }
                    other => {
                        let deps = upstream_image_nodes(graph, ng_id, other);
                        let mut best: Option<(usize, usize)> = None;
                        for dep in deps {
                            if let Some(d) = resolved_dims.get(&dep).copied().flatten() {
                                best = Some(match best {
                                    Some(prev) => larger_dims(prev, d),
                                    None => d,
                                });
                            }
                        }
                        best
                    }
                };
                resolved_dims.insert(ng_id, dims);
                state.insert(ng_id, 2);
                continue;
            }
            match state.get(&ng_id).copied() {
                Some(1) => return Err(BridgeError::CycleDetected),
                Some(2) => continue,
                _ => {}
            }
            let node = graph
                .node(ng_id)
                .ok_or(BridgeError::NodeGraph(NgGraphError::UnknownNode(ng_id)))?;
            state.insert(ng_id, 1);
            stack.push((ng_id, true));
            for dep in upstream_image_nodes(graph, ng_id, node.type_name.as_str()) {
                if state.get(&dep).copied() == Some(1) {
                    return Err(BridgeError::CycleDetected);
                }
                if state.get(&dep).copied() != Some(2) {
                    stack.push((dep, false));
                }
            }
        }
    }

    let mut total_pixels: usize = 0;
    for (ng_id, _) in graph.nodes() {
        let Some((w, h)) = resolved_dims.get(&ng_id).copied().flatten() else {
            continue;
        };
        let count = w.checked_mul(h).ok_or_else(|| BridgeError::BadParam {
            node: ng_id.0,
            param: "dimensions".into(),
            detail: "pixel count overflow".into(),
        })?;
        total_pixels = total_pixels
            .checked_add(count)
            .ok_or_else(|| BridgeError::BadParam {
                node: ng_id.0,
                param: "dimensions".into(),
                detail: format!("total graph pixel budget {MAX_BRIDGE_GRAPH_PIXELS} exceeded"),
            })?;
        if total_pixels > MAX_BRIDGE_GRAPH_PIXELS {
            return Err(BridgeError::BadParam {
                node: ng_id.0,
                param: "dimensions".into(),
                detail: format!(
                    "total cached graph pixels {total_pixels} exceeds budget {MAX_BRIDGE_GRAPH_PIXELS}"
                ),
            });
        }
    }
    Ok(())
}

fn node_to_comp_op(
    graph: &NgGraph,
    ng_id: NgNodeId,
    node: &NgNode,
    sources: Option<&BTreeMap<String, ImageRgba>>,
) -> Result<CompOp, BridgeError> {
    let id = ng_id.0;
    let params: Vec<Value> = node.params.iter().map(|(_, v)| v.clone()).collect();
    let req_img_input = |port: &str| -> Result<NodeId, BridgeError> {
        let edge = graph
            .source_of(ng_id, port)
            .ok_or_else(|| BridgeError::MissingInput {
                node: id,
                port: port.into(),
            })?;
        let src_node = graph
            .node(edge.from)
            .ok_or(BridgeError::NodeGraph(NgGraphError::UnknownNode(edge.from)))?;
        let src_port = src_node
            .outputs
            .iter()
            .find(|p| p.name == edge.from_port)
            .ok_or_else(|| BridgeError::BadSocket {
                node: id,
                port: port.into(),
                detail: format!(
                    "source node {} missing output port `{}`",
                    edge.from.0, edge.from_port
                ),
            })?;
        if src_port.value_type != ValueType::Image || edge.from_port != "out" {
            return Err(BridgeError::BadSocket {
                node: id,
                port: port.into(),
                detail: format!(
                    "expected Image output `out`, got `{}` ({:?})",
                    edge.from_port, src_port.value_type
                ),
            });
        }
        Ok(edge.from.0)
    };

    let bad_p = |param: &str, detail: String| BridgeError::BadParam {
        node: id,
        param: param.into(),
        detail,
    };

    match node.type_name.as_str() {
        COMP_SOURCE => {
            if params.len() != 4 {
                return Err(bad_p("params", "expected 4 parameters".into()));
            }
            let w = param_usize(&params, 0, "width").map_err(|e| bad_p("width", e.to_string()))?;
            let h =
                param_usize(&params, 1, "height").map_err(|e| bad_p("height", e.to_string()))?;
            let enc =
                param_str(&params, 2, "encoding").map_err(|e| bad_p("encoding", e.to_string()))?;
            let data = param_str(&params, 3, "data").map_err(|e| bad_p("data", e.to_string()))?;
            let img =
                decode_source_image(w, h, enc, data, sources).map_err(|e| bad_p("data", e))?;
            Ok(CompOp::Source(img))
        }
        COMP_CHROMA_KEY => {
            if params.len() != 6 {
                return Err(bad_p("params", "expected 6 parameters".into()));
            }
            let input = req_img_input("in")?;
            let p = parse_chroma_key_params(&params).map_err(|e| bad_p("chroma_key", e))?;
            Ok(CompOp::ChromaKey { input, params: p })
        }
        COMP_COLOR_GRADE => {
            if params.len() != 11 {
                return Err(bad_p("params", "expected 11 parameters".into()));
            }
            let input = req_img_input("in")?;
            let grade = parse_color_grade_params(&params).map_err(|e| bad_p("color_grade", e))?;
            Ok(CompOp::ColorGrade { input, grade })
        }
        COMP_TRANSFORM_OVER => {
            if params.len() != 2 {
                return Err(bad_p("params", "expected 2 parameters".into()));
            }
            let bg = req_img_input("bg")?;
            let fg = req_img_input("fg")?;
            let dx = param_f64(&params, 0, "dx").map_err(|e| bad_p("dx", e.to_string()))?;
            let dy = param_f64(&params, 1, "dy").map_err(|e| bad_p("dy", e.to_string()))?;
            Ok(CompOp::TransformOver { bg, fg, dx, dy })
        }
        COMP_OCIO_TRANSFORM => {
            if params.len() != 1 {
                return Err(bad_p("params", "expected 1 parameter".into()));
            }
            let input = req_img_input("in")?;
            let spec_str =
                param_str(&params, 0, "spec").map_err(|e| bad_p("spec", e.to_string()))?;
            let spec = decode_color_pipeline_spec(spec_str).map_err(|e| bad_p("spec", e))?;
            Ok(CompOp::OcioTransform { input, spec })
        }
        COMP_LUT3D => {
            if params.len() != 2 {
                return Err(bad_p("params", "expected 2 parameters".into()));
            }
            let input = req_img_input("in")?;
            let interp_str = param_str(&params, 0, "interpolation")
                .map_err(|e| bad_p("interpolation", e.to_string()))?;
            let interpolation =
                parse_lut_interp(interp_str).map_err(|e| bad_p("interpolation", e))?;
            let lut_str = param_str(&params, 1, "lut").map_err(|e| bad_p("lut", e.to_string()))?;
            let lut = decode_lut3d_source(lut_str).map_err(|e| bad_p("lut", e))?;
            Ok(CompOp::Lut3D {
                input,
                lut,
                interpolation,
            })
        }
        COMP_MERGE => {
            if params.len() != 2 {
                return Err(bad_p("params", "expected 2 parameters".into()));
            }
            let bg = req_img_input("bg")?;
            let fg = req_img_input("fg")?;
            let mode_str =
                param_str(&params, 0, "mode").map_err(|e| bad_p("mode", e.to_string()))?;
            let mode = parse_merge_mode(mode_str).map_err(|e| bad_p("mode", e))?;
            let mix = param_f64(&params, 1, "mix").map_err(|e| bad_p("mix", e.to_string()))? as f32;
            if !mix.is_finite() || !(0.0..=1.0).contains(&mix) {
                return Err(bad_p("mix", format!("mix {mix} out of [0.0, 1.0]")));
            }
            Ok(CompOp::Merge { bg, fg, mode, mix })
        }
        COMP_GAUSSIAN_BLUR => {
            if params.len() != 2 {
                return Err(bad_p("params", "expected 2 parameters".into()));
            }
            let input = req_img_input("in")?;
            let sigma_x = param_f64(&params, 0, "sigma_x")
                .map_err(|e| bad_p("sigma_x", e.to_string()))? as f32;
            let sigma_y = param_f64(&params, 1, "sigma_y")
                .map_err(|e| bad_p("sigma_y", e.to_string()))? as f32;
            Ok(CompOp::GaussianBlur {
                input,
                sigma_x,
                sigma_y,
            })
        }
        COMP_PLANAR_WARP => {
            if params.len() != 9 {
                return Err(bad_p("params", "expected 9 parameters".into()));
            }
            let input = req_img_input("in")?;
            let homography =
                parse_homography_params(&params, 0).map_err(|e| bad_p("homography", e))?;
            Ok(CompOp::PlanarWarp { input, homography })
        }
        COMP_ROTO_MASK => {
            if params.len() != 15 {
                return Err(bad_p("params", "expected 15 parameters".into()));
            }
            let width =
                param_usize(&params, 0, "width").map_err(|e| bad_p("width", e.to_string()))?;
            let height =
                param_usize(&params, 1, "height").map_err(|e| bad_p("height", e.to_string()))?;
            let contour_str =
                param_str(&params, 2, "contour").map_err(|e| bad_p("contour", e.to_string()))?;
            let contour = decode_roto_contour(contour_str).map_err(|e| bad_p("contour", e))?;
            let feather = param_f64(&params, 3, "feather")
                .map_err(|e| bad_p("feather", e.to_string()))? as f32;
            let invert =
                param_bool(&params, 4, "invert").map_err(|e| bad_p("invert", e.to_string()))?;
            let opacity = param_f64(&params, 5, "opacity")
                .map_err(|e| bad_p("opacity", e.to_string()))? as f32;
            let homography =
                parse_homography_params(&params, 6).map_err(|e| bad_p("homography", e))?;
            Ok(CompOp::RotoMask {
                width,
                height,
                mask: RotoMask {
                    contour,
                    feather,
                    invert,
                    opacity,
                    homography,
                },
            })
        }
        COMP_APPLY_MASK => {
            if params.len() != 3 {
                return Err(bad_p("params", "expected 3 parameters".into()));
            }
            let input = req_img_input("in")?;
            let mask = req_img_input("mask")?;
            let mode_str =
                param_str(&params, 0, "mode").map_err(|e| bad_p("mode", e.to_string()))?;
            let mode = parse_mask_mode(mode_str).map_err(|e| bad_p("mode", e))?;
            let invert =
                param_bool(&params, 1, "invert").map_err(|e| bad_p("invert", e.to_string()))?;
            let mix = param_f64(&params, 2, "mix").map_err(|e| bad_p("mix", e.to_string()))? as f32;
            if !mix.is_finite() || !(0.0..=1.0).contains(&mix) {
                return Err(bad_p("mix", format!("mix {mix} out of [0.0, 1.0]")));
            }
            Ok(CompOp::ApplyMask {
                input,
                mask,
                mode,
                invert,
                mix,
            })
        }
        other => Err(BridgeError::UnknownNodeKind(other.into())),
    }
}

fn comp_op_inputs(op: &CompOp) -> Vec<NodeId> {
    match op {
        CompOp::Source(_) | CompOp::RotoMask { .. } => vec![],
        CompOp::ChromaKey { input, .. }
        | CompOp::ColorGrade { input, .. }
        | CompOp::OcioTransform { input, .. }
        | CompOp::Lut3D { input, .. }
        | CompOp::GaussianBlur { input, .. }
        | CompOp::PlanarWarp { input, .. } => vec![*input],
        CompOp::TransformOver { bg, fg, .. } | CompOp::Merge { bg, fg, .. } => vec![*bg, *fg],
        CompOp::ApplyMask { input, mask, .. } => vec![*input, *mask],
    }
}

fn compute_comp_depths(graph: &CompGraph) -> Result<BTreeMap<NodeId, usize>, BridgeError> {
    let mut state: BTreeMap<NodeId, u8> = BTreeMap::new();
    let mut depths: BTreeMap<NodeId, usize> = BTreeMap::new();
    let all_ids: Vec<NodeId> = graph.nodes().map(|(id, _)| id).collect();
    for root in all_ids {
        if state.get(&root).copied() == Some(2) {
            continue;
        }
        let mut stack = vec![(root, false)];
        while let Some((id, exiting)) = stack.pop() {
            if exiting {
                let op = graph.node(id).ok_or(GraphError::MissingNode(id))?;
                let d = comp_op_inputs(op)
                    .into_iter()
                    .map(|dep| depths[&dep] + 1)
                    .max()
                    .unwrap_or(0);
                depths.insert(id, d);
                state.insert(id, 2);
                continue;
            }
            match state.get(&id).copied() {
                Some(1) => return Err(BridgeError::CycleDetected),
                Some(2) => continue,
                _ => {}
            }
            let op = graph.node(id).ok_or(GraphError::MissingNode(id))?;
            state.insert(id, 1);
            stack.push((id, true));
            for dep in comp_op_inputs(op) {
                if graph.node(dep).is_none() {
                    return Err(BridgeError::CompGraph(GraphError::MissingNode(dep)));
                }
                if state.get(&dep).copied() == Some(1) {
                    return Err(BridgeError::CycleDetected);
                }
                if state.get(&dep).copied() != Some(2) {
                    stack.push((dep, false));
                }
            }
        }
    }
    Ok(depths)
}

// --- Parameter parsing helpers ---

fn param_f64(params: &[Value], idx: usize, name: &str) -> Result<f64, NodeError> {
    match params.get(idx) {
        Some(Value::F64(v)) if v.is_finite() => Ok(*v),
        _ => Err(NodeError::Evaluation(format!(
            "parameter `{name}` must be a finite F64"
        ))),
    }
}

fn param_bool(params: &[Value], idx: usize, name: &str) -> Result<bool, NodeError> {
    match params.get(idx) {
        Some(Value::Bool(v)) => Ok(*v),
        _ => Err(NodeError::Evaluation(format!(
            "parameter `{name}` must be Bool"
        ))),
    }
}

fn param_usize(params: &[Value], idx: usize, name: &str) -> Result<usize, NodeError> {
    match params.get(idx) {
        Some(Value::Int(v)) if *v >= 0 => usize::try_from(*v)
            .map_err(|_| NodeError::Evaluation(format!("parameter `{name}` out of usize range"))),
        _ => Err(NodeError::Evaluation(format!(
            "parameter `{name}` must be a non-negative Int"
        ))),
    }
}

fn param_str<'a>(params: &'a [Value], idx: usize, name: &str) -> Result<&'a str, NodeError> {
    match params.get(idx) {
        Some(Value::Text(s)) => Ok(s.as_str()),
        _ => Err(NodeError::Evaluation(format!(
            "parameter `{name}` must be Text"
        ))),
    }
}

fn parse_chroma_key_params(params: &[Value]) -> Result<ChromaKeyParams, String> {
    let f = |i: usize, n: &str| param_f64(params, i, n).map_err(|e| e.to_string());
    Ok(ChromaKeyParams {
        screen_rgb: [
            f(0, "screen_r")? as f32,
            f(1, "screen_g")? as f32,
            f(2, "screen_b")? as f32,
        ],
        tolerance_low: f(3, "tolerance_low")? as f32,
        tolerance_high: f(4, "tolerance_high")? as f32,
        spill_suppress: f(5, "spill_suppress")? as f32,
    })
}

fn parse_color_grade_params(params: &[Value]) -> Result<ColorWheelsGrade, String> {
    let f = |i: usize, n: &str| param_f64(params, i, n).map_err(|e| e.to_string());
    Ok(ColorWheelsGrade {
        lift: [
            f(0, "lift_r")? as f32,
            f(1, "lift_g")? as f32,
            f(2, "lift_b")? as f32,
        ],
        gamma: [
            f(3, "gamma_r")? as f32,
            f(4, "gamma_g")? as f32,
            f(5, "gamma_b")? as f32,
        ],
        gain: [
            f(6, "gain_r")? as f32,
            f(7, "gain_g")? as f32,
            f(8, "gain_b")? as f32,
        ],
        saturation: f(9, "saturation")? as f32,
        exposure_stops: f(10, "exposure_stops")? as f32,
    })
}

fn homography_to_values(h: &Homography) -> Vec<Value> {
    vec![
        Value::F64(h.m[0][0]),
        Value::F64(h.m[0][1]),
        Value::F64(h.m[0][2]),
        Value::F64(h.m[1][0]),
        Value::F64(h.m[1][1]),
        Value::F64(h.m[1][2]),
        Value::F64(h.m[2][0]),
        Value::F64(h.m[2][1]),
        Value::F64(h.m[2][2]),
    ]
}

fn parse_homography_params(params: &[Value], offset: usize) -> Result<Homography, String> {
    let f = |i: usize| param_f64(params, offset + i, "homography").map_err(|e| e.to_string());
    Ok(Homography {
        m: [
            [f(0)?, f(1)?, f(2)?],
            [f(3)?, f(4)?, f(5)?],
            [f(6)?, f(7)?, f(8)?],
        ],
    })
}

fn merge_mode_to_str(mode: MergeMode) -> &'static str {
    match mode {
        MergeMode::Over => "over",
        MergeMode::Add => "add",
        MergeMode::Multiply => "multiply",
        MergeMode::Screen => "screen",
        MergeMode::Subtract => "subtract",
        MergeMode::Max => "max",
        MergeMode::Min => "min",
    }
}

fn parse_merge_mode(s: &str) -> Result<MergeMode, String> {
    match s {
        "over" => Ok(MergeMode::Over),
        "add" => Ok(MergeMode::Add),
        "multiply" => Ok(MergeMode::Multiply),
        "screen" => Ok(MergeMode::Screen),
        "subtract" => Ok(MergeMode::Subtract),
        "max" => Ok(MergeMode::Max),
        "min" => Ok(MergeMode::Min),
        other => Err(format!("unknown merge mode `{other}`")),
    }
}

fn mask_mode_to_str(mode: MaskMode) -> &'static str {
    match mode {
        MaskMode::Multiply => "multiply",
        MaskMode::Replace => "replace",
        MaskMode::Holdout => "holdout",
    }
}

fn parse_mask_mode(s: &str) -> Result<MaskMode, String> {
    match s {
        "multiply" => Ok(MaskMode::Multiply),
        "replace" => Ok(MaskMode::Replace),
        "holdout" => Ok(MaskMode::Holdout),
        other => Err(format!("unknown mask mode `{other}`")),
    }
}

fn lut_interp_to_str(interp: Lut3DInterpolation) -> &'static str {
    match interp {
        Lut3DInterpolation::Trilinear => "trilinear",
        Lut3DInterpolation::Tetrahedral => "tetrahedral",
    }
}

fn parse_lut_interp(s: &str) -> Result<Lut3DInterpolation, String> {
    match s {
        "trilinear" => Ok(Lut3DInterpolation::Trilinear),
        "tetrahedral" => Ok(Lut3DInterpolation::Tetrahedral),
        other => Err(format!("unknown LUT interpolation `{other}`")),
    }
}

// --- Lossless, format::text_allowed-safe base64url binary codecs ---

const B64U_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64u_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let (chunks, rem) = bytes.as_chunks::<3>();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(B64U_ENC[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64U_ENC[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64U_ENC[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64U_ENC[(n & 0x3f) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(B64U_ENC[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64U_ENC[((n >> 12) & 0x3f) as usize] as char);
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(B64U_ENC[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64U_ENC[((n >> 12) & 0x3f) as usize] as char);
            out.push(B64U_ENC[((n >> 6) & 0x3f) as usize] as char);
        }
        _ => {}
    }
    out
}

fn b64u_val(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some((b - b'A') as u32),
        b'a'..=b'z' => Some((b - b'a' + 26) as u32),
        b'0'..=b'9' => Some((b - b'0' + 52) as u32),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn b64u_decode(text: &str) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err("invalid base64url length".into());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3 + 2);
    let (chunks, rem) = bytes.as_chunks::<4>();
    for c in chunks {
        let a = b64u_val(c[0]).ok_or_else(|| "invalid base64url char".to_string())?;
        let b = b64u_val(c[1]).ok_or_else(|| "invalid base64url char".to_string())?;
        let d = b64u_val(c[2]).ok_or_else(|| "invalid base64url char".to_string())?;
        let e = b64u_val(c[3]).ok_or_else(|| "invalid base64url char".to_string())?;
        let n = (a << 18) | (b << 12) | (d << 6) | e;
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }
    match rem.len() {
        0 => {}
        2 => {
            let a = b64u_val(rem[0]).ok_or_else(|| "invalid base64url char".to_string())?;
            let b = b64u_val(rem[1]).ok_or_else(|| "invalid base64url char".to_string())?;
            if (b & 0x0f) != 0 {
                return Err("non-canonical base64url trailing bits".into());
            }
            out.push((((a << 2) | (b >> 4)) & 0xff) as u8);
        }
        3 => {
            let a = b64u_val(rem[0]).ok_or_else(|| "invalid base64url char".to_string())?;
            let b = b64u_val(rem[1]).ok_or_else(|| "invalid base64url char".to_string())?;
            let d = b64u_val(rem[2]).ok_or_else(|| "invalid base64url char".to_string())?;
            if (d & 0x03) != 0 {
                return Err("non-canonical base64url trailing bits".into());
            }
            let n = (a << 12) | (b << 6) | d;
            out.push(((n >> 10) & 0xff) as u8);
            out.push(((n >> 2) & 0xff) as u8);
        }
        _ => unreachable!(),
    }
    Ok(out)
}

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn string(&mut self, s: &str) -> Result<(), String> {
        if s.len() > MAX_CODEC_STR_LEN {
            return Err("string exceeds codec length limit".into());
        }
        let len = u32::try_from(s.len()).map_err(|_| "string length exceeds u32".to_string())?;
        self.u32(len);
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }
    fn finish_b64u(self) -> String {
        b64u_encode(&self.buf)
    }
}

struct BinReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }
    fn ensure_remaining(&self, count: usize, stride: usize) -> Result<(), String> {
        let needed = count
            .checked_mul(stride)
            .ok_or_else(|| "binary payload size overflow".to_string())?;
        if self.remaining() < needed {
            return Err("truncated binary payload".into());
        }
        Ok(())
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| "binary overflow".to_string())?;
        if end > self.buf.len() {
            return Err("truncated binary payload".into());
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, String> {
        let v = f32::from_le_bytes(self.take(4)?.try_into().unwrap());
        if !v.is_finite() {
            return Err("non-finite f32 in binary payload".into());
        }
        Ok(v)
    }
    fn f64(&mut self) -> Result<f64, String> {
        let v = f64::from_le_bytes(self.take(8)?.try_into().unwrap());
        if !v.is_finite() {
            return Err("non-finite f64 in binary payload".into());
        }
        Ok(v)
    }
    fn string(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        if len > MAX_CODEC_STR_LEN {
            return Err("string exceeds limit".into());
        }
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "invalid UTF-8 string".to_string())
    }
    fn finish(self) -> Result<(), String> {
        if self.pos != self.buf.len() {
            return Err("trailing bytes in binary payload".into());
        }
        Ok(())
    }
}

fn encode_source_image(img: &ImageRgba) -> Result<(&'static str, String), BridgeError> {
    if img.pixels.is_empty() {
        return Err(ImageError::InvalidDimensions.into());
    }
    let first = img.pixels[0];
    let b0 = first[0].to_bits();
    let b1 = first[1].to_bits();
    let b2 = first[2].to_bits();
    let b3 = first[3].to_bits();
    let matches_first = |p: &[f32; 4]| {
        p[0].to_bits() == b0 && p[1].to_bits() == b1 && p[2].to_bits() == b2 && p[3].to_bits() == b3
    };
    let uniform = if img.pixels.len() >= 65_536 {
        threads::Pool::shared().run(|| {
            use threads::prelude::*;
            img.pixels
                .par_chunks(16_384)
                .all(|chunk| chunk.iter().all(matches_first))
        })
    } else {
        img.pixels.iter().all(matches_first)
    };
    if uniform {
        let mut w = BinWriter::new();
        for c in first {
            w.f32(c);
        }
        Ok(("solid", w.finish_b64u()))
    } else {
        let mut w = BinWriter::new();
        w.buf.reserve(img.pixels.len() * 16);
        for p in &img.pixels {
            for c in *p {
                w.f32(c);
            }
        }
        Ok(("rgba32f_b64u", w.finish_b64u()))
    }
}

fn decode_source_to_buf(
    width: usize,
    height: usize,
    encoding: &str,
    data: &str,
    sources: Option<&BTreeMap<String, ImageRgba>>,
) -> Result<ImageBuf, String> {
    if encoding == "solid" {
        validate_source_dims(width, height).map_err(|e| e.to_string())?;
        let count = width
            .checked_mul(height)
            .ok_or_else(|| "dimension overflow".to_string())?;
        let bytes = b64u_decode(data)?;
        let mut r = BinReader::new(&bytes);
        let px = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
        r.finish()?;
        if !px.iter().all(|c| c.is_finite()) || !(0.0..=1.0).contains(&px[3]) {
            return Err(ImageError::InvalidValue.to_string());
        }
        let w_u32 = u32::try_from(width).map_err(|_| "dimension overflow".to_string())?;
        let h_u32 = u32::try_from(height).map_err(|_| "dimension overflow".to_string())?;
        let _ = count
            .checked_mul(4)
            .ok_or_else(|| "pixel count overflow".to_string())?;
        return Ok(ImageBuf {
            width: w_u32,
            height: h_u32,
            pixels: px.repeat(count),
        });
    }
    let img = decode_source_image(width, height, encoding, data, sources)?;
    image_rgba_into_buf(img).map_err(|e| e.to_string())
}

fn decode_source_image(
    width: usize,
    height: usize,
    encoding: &str,
    data: &str,
    sources: Option<&BTreeMap<String, ImageRgba>>,
) -> Result<ImageRgba, String> {
    validate_source_dims(width, height).map_err(|e| e.to_string())?;
    let count = width
        .checked_mul(height)
        .ok_or_else(|| "dimension overflow".to_string())?;
    match encoding {
        "solid" => {
            let bytes = b64u_decode(data)?;
            let mut r = BinReader::new(&bytes);
            let px = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
            r.finish()?;
            if !px.iter().all(|c| c.is_finite()) || !(0.0..=1.0).contains(&px[3]) {
                return Err(ImageError::InvalidValue.to_string());
            }
            ImageRgba::filled(width, height, MAX_SOURCE_DIM, px).map_err(|e| e.to_string())
        }
        "rgba32f_b64u" => {
            let bytes = b64u_decode(data)?;
            let expected = count
                .checked_mul(16)
                .ok_or_else(|| "pixel byte overflow".to_string())?;
            if bytes.len() != expected {
                return Err(format!(
                    "expected {expected} pixel bytes, got {}",
                    bytes.len()
                ));
            }
            let mut r = BinReader::new(&bytes);
            let mut pixels = Vec::with_capacity(count);
            for _ in 0..count {
                pixels.push([r.f32()?, r.f32()?, r.f32()?, r.f32()?]);
            }
            r.finish()?;
            ImageRgba::from_pixels(width, height, MAX_SOURCE_DIM, pixels).map_err(|e| e.to_string())
        }
        "ref" => {
            let lib = sources.ok_or_else(|| format!("missing source library for ref `{data}`"))?;
            let img = lib
                .get(data)
                .ok_or_else(|| format!("unknown source ref `{data}`"))?;
            if img.width != width || img.height != height {
                return Err(format!(
                    "source ref `{data}` dimensions {}x{} != {}x{}",
                    img.width, img.height, width, height
                ));
            }
            img.validate().map_err(|e| e.to_string())?;
            Ok(img.clone())
        }
        other => Err(format!("unsupported source encoding `{other}`")),
    }
}

fn encode_roto_contour(contour: &RotoContour) -> Result<String, String> {
    let mut w = BinWriter::new();
    match contour {
        RotoContour::Polygon(pts) => {
            let n =
                u32::try_from(pts.len()).map_err(|_| "contour length exceeds u32".to_string())?;
            w.u8(0);
            w.u32(n);
            for &[x, y] in pts {
                w.f64(x);
                w.f64(y);
            }
        }
        RotoContour::CubicBezier(verts) => {
            let n =
                u32::try_from(verts.len()).map_err(|_| "contour length exceeds u32".to_string())?;
            w.u8(1);
            w.u32(n);
            for v in verts {
                w.f64(v.point[0]);
                w.f64(v.point[1]);
                w.f64(v.handle_in[0]);
                w.f64(v.handle_in[1]);
                w.f64(v.handle_out[0]);
                w.f64(v.handle_out[1]);
            }
        }
    }
    Ok(w.finish_b64u())
}

fn decode_roto_contour(text: &str) -> Result<RotoContour, String> {
    let bytes = b64u_decode(text)?;
    let mut r = BinReader::new(&bytes);
    let tag = r.u8()?;
    let n = r.u32()? as usize;
    if n > MAX_CONTOUR_VERTICES {
        return Err("contour vertex count exceeds limit".into());
    }
    let contour = match tag {
        0 => {
            if n < 3 {
                return Err("polygon requires at least 3 vertices".into());
            }
            r.ensure_remaining(n, 16)?;
            let mut pts = Vec::with_capacity(n);
            for _ in 0..n {
                pts.push([r.f64()?, r.f64()?]);
            }
            RotoContour::Polygon(pts)
        }
        1 => {
            if n < 2 {
                return Err("cubic Bezier contour requires at least 2 vertices".into());
            }
            r.ensure_remaining(n, 48)?;
            let mut verts = Vec::with_capacity(n);
            for _ in 0..n {
                verts.push(BezierVertex {
                    point: [r.f64()?, r.f64()?],
                    handle_in: [r.f64()?, r.f64()?],
                    handle_out: [r.f64()?, r.f64()?],
                });
            }
            RotoContour::CubicBezier(verts)
        }
        _ => return Err(format!("unknown contour tag {tag}")),
    };
    r.finish()?;
    contour.validate().map_err(|e| e.to_string())?;
    Ok(contour)
}

fn write_cube_lut(w: &mut BinWriter, lut: &ColorLut3D) -> Result<(), String> {
    let size = u32::try_from(lut.size).map_err(|_| "cube LUT size exceeds u32".to_string())?;
    w.u32(size);
    for c in lut.domain_min {
        w.f64(c);
    }
    for c in lut.domain_max {
        w.f64(c);
    }
    for p in &lut.data {
        for c in *p {
            w.f64(c);
        }
    }
    Ok(())
}

fn read_cube_lut(r: &mut BinReader<'_>) -> Result<ColorLut3D, String> {
    let size = r.u32()? as usize;
    if !(2..=MAX_CUBE_LUT_SIZE).contains(&size) {
        return Err(format!("invalid cube LUT size {size}"));
    }
    let domain_min = [r.f64()?, r.f64()?, r.f64()?];
    let domain_max = [r.f64()?, r.f64()?, r.f64()?];
    let count = size * size * size;
    r.ensure_remaining(count, 24)?;
    let mut data = Vec::with_capacity(count);
    for _ in 0..count {
        data.push([r.f64()?, r.f64()?, r.f64()?]);
    }
    let lut = ColorLut3D {
        size,
        domain_min,
        domain_max,
        data,
    };
    Lut3DSource::Cube(lut.clone())
        .validate()
        .map_err(|e| e.to_string())?;
    Ok(lut)
}

fn write_baked_lut(w: &mut BinWriter, lut: &BakedLut3D) {
    w.u32(lut.size);
    match lut.domain {
        LutDomain::Linear { min, max } => {
            w.u8(0);
            for c in min {
                w.f32(c);
            }
            for c in max {
                w.f32(c);
            }
        }
        LutDomain::Log2Shaper {
            epsilon,
            max_linear,
        } => {
            w.u8(1);
            w.f32(epsilon);
            w.f32(max_linear);
        }
    }
    for p in &lut.data {
        for c in *p {
            w.f32(c);
        }
    }
}

fn read_baked_lut(r: &mut BinReader<'_>) -> Result<BakedLut3D, String> {
    let size = r.u32()?;
    let s = size as usize;
    if !(2..=MAX_BAKED_LUT_SIZE).contains(&s) {
        return Err(format!("invalid baked LUT size {size}"));
    }
    let domain = match r.u8()? {
        0 => LutDomain::Linear {
            min: [r.f32()?, r.f32()?, r.f32()?],
            max: [r.f32()?, r.f32()?, r.f32()?],
        },
        1 => LutDomain::Log2Shaper {
            epsilon: r.f32()?,
            max_linear: r.f32()?,
        },
        other => return Err(format!("unknown LUT domain tag {other}")),
    };
    let count = s * s * s;
    r.ensure_remaining(count, 16)?;
    let mut data = Vec::with_capacity(count);
    for _ in 0..count {
        data.push([r.f32()?, r.f32()?, r.f32()?, r.f32()?]);
    }
    let lut = BakedLut3D { size, domain, data };
    Lut3DSource::Baked(lut.clone())
        .validate()
        .map_err(|e| e.to_string())?;
    Ok(lut)
}

fn encode_lut3d_source(lut: &Lut3DSource) -> Result<String, String> {
    let mut w = BinWriter::new();
    match lut {
        Lut3DSource::Cube(c) => {
            w.u8(0);
            write_cube_lut(&mut w, c)?;
        }
        Lut3DSource::Baked(b) => {
            w.u8(1);
            write_baked_lut(&mut w, b);
        }
    }
    Ok(w.finish_b64u())
}

fn decode_lut3d_source(text: &str) -> Result<Lut3DSource, String> {
    let bytes = b64u_decode(text)?;
    let mut r = BinReader::new(&bytes);
    let src = match r.u8()? {
        0 => Lut3DSource::Cube(read_cube_lut(&mut r)?),
        1 => Lut3DSource::Baked(read_baked_lut(&mut r)?),
        other => return Err(format!("unknown Lut3DSource tag {other}")),
    };
    r.finish()?;
    Ok(src)
}

fn encode_color_pipeline_spec(spec: &ColorPipelineSpec) -> Result<String, String> {
    let mut w = BinWriter::new();
    match spec {
        ColorPipelineSpec::RustView(cfg) => {
            w.u8(0);
            w.string(&cfg.config_id)?;
            w.u8(match cfg.working_space {
                WorkingSpace::LinearSrgb => 0,
                WorkingSpace::AcesCg => 1,
            });
            w.u8(match cfg.view {
                ViewTransform::IdentityDisplaySrgb => 0,
                ViewTransform::KhronosPbrNeutral => 1,
                ViewTransform::AgxPunchy => 2,
            });
            w.f64(cfg.exposure_stops);
            if let Some(lut) = &cfg.look_lut {
                w.u8(1);
                write_cube_lut(&mut w, lut)?;
            } else {
                w.u8(0);
            }
        }
        ColorPipelineSpec::OcioNativeDisplayView {
            config_uri,
            src_colorspace,
            display,
            view,
            direction,
        } => {
            w.u8(1);
            w.string(config_uri)?;
            w.string(src_colorspace)?;
            w.string(display)?;
            w.string(view)?;
            w.u8(match direction {
                TransformDirection::Forward => 0,
                TransformDirection::Inverse => 1,
            });
        }
        ColorPipelineSpec::OcioNativeColorSpace {
            config_uri,
            src_colorspace,
            dst_colorspace,
        } => {
            w.u8(2);
            w.string(config_uri)?;
            w.string(src_colorspace)?;
            w.string(dst_colorspace)?;
        }
        ColorPipelineSpec::BakedLut3D { lut, tetrahedral } => {
            w.u8(3);
            w.u8(u8::from(*tetrahedral));
            write_baked_lut(&mut w, lut);
        }
        ColorPipelineSpec::CubeLut3D(lut) => {
            w.u8(4);
            write_cube_lut(&mut w, lut)?;
        }
    }
    Ok(w.finish_b64u())
}

fn decode_color_pipeline_spec(text: &str) -> Result<ColorPipelineSpec, String> {
    let bytes = b64u_decode(text)?;
    let mut r = BinReader::new(&bytes);
    let spec = match r.u8()? {
        0 => {
            let config_id = r.string()?;
            let working_space = match r.u8()? {
                0 => WorkingSpace::LinearSrgb,
                1 => WorkingSpace::AcesCg,
                other => return Err(format!("unknown working space tag {other}")),
            };
            let view = match r.u8()? {
                0 => ViewTransform::IdentityDisplaySrgb,
                1 => ViewTransform::KhronosPbrNeutral,
                2 => ViewTransform::AgxPunchy,
                other => return Err(format!("unknown view transform tag {other}")),
            };
            let exposure_stops = r.f64()?;
            let look_lut = match r.u8()? {
                0 => None,
                1 => Some(read_cube_lut(&mut r)?),
                other => return Err(format!("invalid look_lut flag {other}")),
            };
            ColorPipelineSpec::RustView(OcioViewConfig {
                config_id,
                working_space,
                view,
                exposure_stops,
                look_lut,
            })
        }
        1 => {
            let config_uri = r.string()?;
            let src_colorspace = r.string()?;
            let display = r.string()?;
            let view = r.string()?;
            let direction = match r.u8()? {
                0 => TransformDirection::Forward,
                1 => TransformDirection::Inverse,
                other => return Err(format!("unknown transform direction tag {other}")),
            };
            ColorPipelineSpec::OcioNativeDisplayView {
                config_uri,
                src_colorspace,
                display,
                view,
                direction,
            }
        }
        2 => {
            let config_uri = r.string()?;
            let src_colorspace = r.string()?;
            let dst_colorspace = r.string()?;
            ColorPipelineSpec::OcioNativeColorSpace {
                config_uri,
                src_colorspace,
                dst_colorspace,
            }
        }
        3 => {
            let tetrahedral = match r.u8()? {
                0 => false,
                1 => true,
                other => return Err(format!("invalid tetrahedral flag {other}")),
            };
            let lut = read_baked_lut(&mut r)?;
            ColorPipelineSpec::BakedLut3D { lut, tetrahedral }
        }
        4 => ColorPipelineSpec::CubeLut3D(read_cube_lut(&mut r)?),
        other => return Err(format!("unknown ColorPipelineSpec tag {other}")),
    };
    r.finish()?;
    spec.validate().map_err(|e| e.to_string())?;
    Ok(spec)
}
