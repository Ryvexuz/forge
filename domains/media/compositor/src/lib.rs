//! Node 3.15: Node compositor, chroma keyer, color wheels grading, OCIO/LUT3D color pipeline,
//! float EXR I/O, merge/blur/planar warp ops, 4-point homography planar tracker, Bezier/polygon
//! roto masks, and `platform/nodegraph` integration.

pub mod config;
pub mod grade;
pub mod graph;
pub mod image;
pub mod keyer;
pub mod lens;
pub mod lut3d;
pub mod mask;
pub mod matte;
pub mod nodegraph_bridge;
pub mod scopes;
pub mod secondary;
pub mod tracker;
pub mod video_pipeline;
pub mod white_balance;

pub use color::{ColorPipeline, ColorPipelineBackend, ColorPipelineSpec};
pub use config::{CompositorConfig, ConfigError};
pub use grade::{
    ColorWheelsGrade, Lut3DInterpolation, Lut3DSource, apply_color_grade, apply_color_pipeline,
    apply_lut3d, apply_ocio_transform, grade_pixel_scalar,
};
pub use graph::{CompGraph, CompOp, GraphError, NodeId};
pub use image::{
    ImageError, ImageRgba, MergeMode, apply_gaussian_blur, decode_exr, decode_exr_with_limits,
    decode_png, encode_exr, encode_exr_with_compression, encode_png, fnv1a64, merge_pixel,
    place_straight_exr_layer,
};
pub use keyer::{ChromaKeyParams, apply_chroma_key, chroma_key_pixel};
pub use lens::{LensError, LensModel, apply_distortion, apply_vignette, remove_distortion};
pub use mask::{
    BezierVertex, MAX_CONTOUR_VERTICES, MAX_FLATTENED_POINTS, MAX_MASK_DIM, MAX_MASK_PIXELS,
    MAX_RASTER_WORK_OPS, MaskMode, RotoContour, RotoMask, apply_mask, rasterize_roto_mask,
};
pub use matte::{
    ColorDiffKeyParams, LumaKeyParams, MAX_MATTE_RADIUS, MatteCombineMode, MatteLevels,
    MatteRefineParams, ScreenKind, apply_alpha_levels, apply_color_diff_key, apply_luma_key,
    apply_matte_levels, choke_matte, combine_matte_images, dilate_matte, erode_matte,
    premultiply_rgba, refine_alpha, unpremultiply_rgba,
};
pub use nodegraph_bridge::{
    BridgeError, COMP_APPLY_MASK, COMP_CHROMA_KEY, COMP_COLOR_GRADE, COMP_GAUSSIAN_BLUR,
    COMP_LUT3D, COMP_MERGE, COMP_OCIO_TRANSFORM, COMP_PLANAR_WARP, COMP_ROTO_MASK, COMP_SOURCE,
    COMP_TRANSFORM_OVER, MAX_BRIDGE_GRAPH_PIXELS, MAX_BRIDGE_NODES, MAX_SOURCE_DIM, SourceLibrary,
    comp_graph_to_document, comp_graph_to_nodegraph, comp_graph_to_text, document_to_comp_graph,
    eval_document_image, image_buf_to_rgba, image_rgba_to_buf, nodegraph_to_comp_graph,
    nodegraph_to_comp_graph_with_sources, open_compositor_document,
    open_compositor_document_with_sources, register_compositor_kinds,
    register_compositor_kinds_with_sources,
};
pub use scopes::{
    HistogramBins, Vectorscope, WaveformScope, compute_histogram, compute_vectorscope,
    compute_waveform_and_parade, smpte75_targets,
};
pub use secondary::{
    AscCdlParams, HslQualifierParams, MAX_TONE_CURVE_POINTS, MIN_TONE_CURVE_POINTS, RgbToneCurves,
    ToneCurve, apply_asc_cdl, apply_secondary_grade, apply_tone_curves, asc_cdl_pixel,
    extract_hsl_qualifier_matte,
};
pub use tracker::{
    Homography, PlanarQuad, PlanarTrackParams, PlanarTrackResult, TrackBox, TrackMatch,
    apply_planar_warp, track_patch_ncc, track_planar_homography,
};
pub use video_pipeline::{
    PlanarTrackBinding, TrackFrameScore, VideoCompConfig, VideoCompError, VideoCompReport,
    VideoPlateBinding, render_video_comp,
};
