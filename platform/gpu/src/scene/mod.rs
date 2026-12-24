//! Real-time renderer for a level, a viewport or any other three-dimensional scene.
//!
//! A scene comes in two parts. A [`World`] holds what stays on the GPU: meshes, materials,
//! textures and everything that never moves. It is uploaded once by [`SceneRenderer::load`]. A
//! [`Frame`] holds what may differ on every image: the camera, the [`Environment`], lights,
//! moving instances, sprites and an overlay.
//!
//! Units are metres, the world is right-handed with +Y up, and every colour is linear.
//! Materials follow glTF metallic-roughness with the same GGX terms, split-sum table and Khronos
//! PBR Neutral tone curve as the reference renderer in `domains/render/render`, so light colours
//! are irradiance: a white matte surface facing a light of π reflects a radiance of one.
//!
//! The picture is made in this order: three stabilised shadow cascades, a multisampled depth
//! pass, ambient occlusion from that depth, the lit scene in half floats, a weighted resolve,
//! bloom, then tone mapping with the overlay on top. [`SceneRenderer::set_budget`] trades scene
//! resolution for speed on slow adapters, and the overlay stays at full size.
//!
//! [`SceneCapture`] renders to memory and [`SceneWindow`] to a native window.
mod capture;
mod describe;
mod governor;
mod grass;
mod light;
mod pipelines;
mod renderer;
mod texture;
mod timing;
mod window;

pub use capture::{CapturedImage, SceneCapture};
pub use describe::{
    Blade, Camera, Clouds, Cone, Cover, Environment, Fog, Frame, Instance, LightVolume, Material,
    Mesh, PointLight, Post, Projection, Sky, Soup, Sprite, Sun, Surface, SurfaceTexture, Vertex,
    World,
};
pub use renderer::{Detail, SceneRenderer, SceneStats};
pub use texture::{Texture, noise};
pub use timing::GpuTimes;
pub use window::SceneWindow;

pub(crate) type Vec3 = [f32; 3];

/// Lights beyond this many are dropped, farthest from the camera first.
pub const MAX_LIGHTS: usize = 16;
/// Covers one [`Material`] can carry over its base surface.
pub const MAX_COVERS: usize = 3;

pub(crate) fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(crate) fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(crate) fn sub(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|k| a[k] - b[k])
}

pub(crate) fn unit(v: Vec3, fallback: Vec3) -> Vec3 {
    let len = dot(v, v).sqrt();
    if len > 1e-12 && len.is_finite() {
        v.map(|c| c / len)
    } else {
        fallback
    }
}
