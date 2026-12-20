//! Node 3.8: Texture painting, layered smart-material wear authoring, and high-to-low baking.

pub mod atlas_pack;
pub mod bake;
pub mod bc1_block;
pub mod character_maps;
pub mod config;
pub mod export;
pub mod gltf_import;
pub mod hash;
pub mod layers;
pub mod mesh_paint;
pub mod mipmap;
pub mod seamless;

pub use bake::{bake_high_to_low, tangent_normal_error_deg, BakeError, BakeOptions, BakeResult};
pub use config::{ConfigError, TextureAuthorConfig};
pub use export::{decode_rgba8_png, encode_rgba8_png, export_wear_bundle, ExportError, ExportManifest};
pub use gltf_import::{
    GltfImportError, GltfImportOptions, GltfPrimitiveInfo, GltfSurfaceImport,
    load_glb_surface_from_bytes, load_glb_surface_from_path,
};
pub use layers::{
    blend_scalar, linear_to_srgb_u8, BlendMode, FlattenedPbrMap, MaterialStack, PbrLayer,
    SmartWearParams, StackError,
};
pub use mesh_paint::{
    MeshBrushStroke, MeshSurface, MeshTriangle, MeshVertex, PaintError, PaintLayerBuffer,
    TexelSample, Vec2, Vec3,
};
pub use seamless::{SeamlessError, TexBuf, make_tileable, offset_half, seam_error};
