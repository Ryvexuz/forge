//! Broadsword's renderer (Stage 4). Drawing is software, into a `Framebuffer`. The Lambert path
//! (`Renderer::render`) uses only the standard library. The PBR path (`Renderer::render_pbr`) and the
//! glTF loader use the `gltf` crate. HDR, bloom and TAA are opt-in and are not used by `render`.
//! See README.md and `docs/API.md`.

pub mod brdf;
pub mod camera;
pub mod color;
pub mod dir_play;
pub mod framebuffer;
pub mod frustum;
pub mod gltf_load;
pub mod gpu_pbr;
pub mod halton_sequence;
pub mod ibl;
pub mod math;
pub mod mesh;
pub mod morton_tile;
pub mod pbr;
pub mod post;
pub mod raster;
pub mod ray_aabb;
pub mod replay;
pub mod scene;
pub mod taa;
#[cfg(any(windows, target_os = "linux"))]
pub mod window;

pub use camera::{draw_line_3d, draw_point_3d, Camera, FlyInput};
pub use color::{
    encode_exposed, encode_srgb, tonemap_aces_fitted, tonemap_khronos, tonemap_reinhard, ToneMap,
};
pub use dir_play::{
    frame_name, frame_path, parse_gltf_manifest, play_gltf_directory, DirPlayError, GltfManifest,
    GltfPlay, PlayedGltf, GLTF_REPLAY_HEADER, GLTF_REPLAY_MAX_FILE_BYTES, GLTF_REPLAY_MAX_FRAMES,
    GLTF_REPLAY_MAX_NODES, GLTF_REPLAY_MAX_PIXELS,
};
pub use framebuffer::{Framebuffer, FramebufferError};
pub use gltf_load::{load_gltf, load_gltf_with_blending, GltfError, GltfPrimitive};
pub use gpu_pbr::GpuPbrRenderer;
pub use math::{Mat4, Vec3};
pub use mesh::{
    car_body_mesh, car_mesh, car_wheel_centres, ground_plane_mesh, uv_sphere_mesh, wheel_mesh,
    Mesh, ObjError,
};
pub use pbr::{
    AntiAlias, Coverage, Hemisphere, ImageLight, PbrLight, PbrMaterial, PbrObject, PbrScene,
    RgbaTexture,
};
pub use post::{
    bloom, bloom_extract, diff_srgb, gaussian_kernel, gaussian_radius, rec709_luminance,
    resolve_display, Bloom, HdrImage, ImageDiff, PostError,
};
pub use raster::{
    caster_sphere, fill_triangle, FrameStats, Light, Object, RenderError, Renderer, Scene,
    ShadowSettings, Sides,
};
pub use replay::{draw_frame, Trajectory};
pub use scene::wire_cube;
pub use taa::{halton, jitter_halton, previous_sample, unproject_world, TaaResolver};
