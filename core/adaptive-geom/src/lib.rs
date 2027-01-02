//! Broadsword adaptive geometry foundation (`AG-1`–`AG-4`):
//! 16-bit cluster quantization, octahedral normals, Morton meshlet clustering,
//! bottom-up continuous LOD Cluster DAG, 4x4x4 anisotropic voxel bricks & GI clipmap,
//! and O(dirty chunks) mutable terrain/mesh refitting.

pub mod cluster;
pub mod coarser;
pub mod dag;
pub mod mutable;
pub mod optimize;
pub mod pieces;
pub mod quant;
pub mod scene;
pub mod scenery;
pub mod simplify;
mod trig;
pub mod voxel;

pub use cluster::{
    BiomePropKind, Cluster, ClusterGroup, MAX_CLUSTER_TRIS, MAX_CLUSTER_VERTS, ParametricSolidKind,
    SourceMesh, clusterize_mesh, clusterize_mesh_chunked, morton_code_3d,
};
pub use coarser::{Surface, welded};
pub use dag::{CameraView, ClusterDag, CutConfig, CutSelection, DagLevel};
pub use mutable::{DEFAULT_CHUNKS_X, DEFAULT_CHUNKS_Z, MutableClusterGrid, RefitStats};
pub use pieces::{Bound, PIECE_TRIANGLES, Piece, Pieces};
pub use quant::{
    compute_aabb, compute_bounding_sphere, compute_normal_cone, compute_scale_inv,
    decode_oct_normal, dequantize_pos, encode_oct_normal, is_cone_backfacing,
    merge_bounding_spheres, quantize_pos,
};
pub use scene::{DagInstance, DagMeshSlot, DagScene, InstancedCutSelection};
pub use scenery::SceneryPropKind;
pub use simplify::{
    OwnedAttributes, OwnedSimplifyOptions, OwnedSimplifyOutput, sampled_hausdorff, simplify_owned,
    simplify_owned_with_attributes,
};
pub use voxel::{VoxelBrickLod, VoxelGiGrid};
