//! Real-time renderer for a level, a viewport or any other three-dimensional scene.
//!
//! What stays on the GPU comes in pieces that can be changed one by one:
//!
//! - A [`Model`] is a glTF file with its own materials and textures. [`SceneRenderer::add_model`]
//!   returns a [`ModelId`] that stays valid until the model is removed. A [`ModelLoader`] does the
//!   same on another thread, for games that must not pause.
//! - A [`Ground`] is a grid of heights covered with up to eight layers. A brush can change any
//!   rectangle of it on every frame, with [`SceneRenderer::set_heights`] and
//!   [`SceneRenderer::set_ground_mix`].
//! - A [`WideGround`] is ground of many kilometres. The graphics card only has the tiles near the
//!   eye, which a [`TileLoader`] prepares on another thread.
//! - A [`StandPatch`] has the places of hundreds of trees, stones or tufts, all copies of one model,
//!   and a [`Meadow`] is a patch of blades of grass. Both sway in the wind, and get simpler and then
//!   vanish with distance.
//! - A [`Panorama`] is a picture of the surroundings that lights the scene, set with
//!   [`SceneRenderer::set_panorama`].
//! - A [`DecalPicture`] is what a [`Decal`] or a [`Track`] lays onto the surfaces in its reach, such as
//!   dirt, cracks or the marks of tyres. It changes the material before light falls on it, so it is in
//!   shadow where the surface is. What light shines through takes none of them.
//! - A material made of nodes, from the crate `materials`, is what a thing wears in place of the
//!   materials of its model, as its [`Dress`]. [`SceneRenderer::add_graph`] takes it.
//! - A [`World`] is one batch of generated meshes and materials, replaced as a whole by
//!   [`SceneRenderer::load`].
//!
//! A [`Frame`] holds what may differ on every image: the camera, the [`Environment`], where each
//! model stands and in which pose, lights, moving instances, sprites and an overlay, and for editors
//! [`Line`]s, [`Outline`]s and a [`Grid`] that know what is in front of them.
//!
//! Units are metres, the world is right-handed with +Y up, and every colour is linear.
//! Materials follow glTF metallic-roughness with the same GGX terms, split-sum table and Khronos
//! PBR Neutral tone curve as the reference renderer in `domains/render/render`, so light colours
//! are irradiance: a white matte surface facing a light of π reflects a radiance of one.
//!
//! The picture is made in this order: poses, three stabilised shadow cascades, a multisampled depth
//! pass, ambient occlusion from that depth, the lit scene in half floats, then once more what
//! lets light through, in front of a copy of the rest, a weighted resolve, bloom, then tone mapping
//! with the overlay on top. [`SceneRenderer::set_budget`] trades scene resolution for speed on slow
//! adapters, and the overlay stays at full size.
//!
//! With [`Smoothing::Temporal`] there is one sample for each pixel instead, in another place for each
//! picture. In the place of the resolve comes how far everything has moved since the last picture,
//! what of that picture still holds, and then a picture at full size that the new samples add to.
//! That takes a sequence of pictures: give what moves a [`Placed::key`], and say with [`Frame::cut`]
//! when the camera jumps. The same sequence always gives the same pictures.
//!
//! [`SceneCapture`] renders to memory and [`SceneWindow`] to a native window.
mod bounce;
mod capture;
mod clouds;
mod cover;
mod cuts;
mod decals;
mod decoded;
mod describe;
mod edges;
mod eyes;
mod figures;
mod focus;
mod glows;
mod governor;
mod grade;
mod graphs;
mod grass;
mod ground;
mod hiding;
mod impostor;
mod keep;
mod lamps;
mod levels;
mod light;
mod lighter;
mod loading;
mod marks;
mod mirrors;
mod mist;
mod model;
mod models;
mod particles;
mod pieces;
mod pipelines;
mod plants;
mod quick;
mod renderer;
mod shutter;
mod sizes;
mod sky;
mod surroundings;
mod temporal;
mod texture;
mod timing;
mod trodden;
mod water;
mod wide;
mod window;

pub use capture::{CapturedImage, SceneCapture};
pub use decals::{
    Decal, DecalPicture, DecalPictureId, DecalSource, MAX_DECALS, MAX_TRACK_POINTS, MAX_TRACKS,
    Track, TrackPoint,
};
pub use decoded::PictureFile;
pub use describe::{
    Adapt, Air, Backdrop, Blade, Blend, Camera, CloudLayer, Clouds, Cone, Cover, Display,
    Environment, Facing, Focus, Fog, Frame, Grade, Grid, Instance, LightVolume, Line, Material,
    Mesh, Mist, Moon, Outline, Paint, Panel, Particle, ParticleBatch, ParticleLook, Placed,
    PointLight, Post, Press, Projection, Quality, RibbonBatch, RibbonPoint, Sky, Smoothing, Soup,
    Sprite, Sun, Surface, SurfaceTexture, Surrounded, Tone, Vertex, World,
};
pub use grade::Lookup;
pub use graphs::{Dress, GraphId, GraphPicture, GraphState, GraphValue, check_graph};
pub use grass::Meadow;
pub use ground::{
    Ground, GroundId, GroundLayer, GroundLaying, GroundMix, MAX_GROUND_LAYERS, Region,
};
pub use lamps::MAX_LIGHTS;
pub use loading::{LoadedModel, ModelLoader};
pub use model::{Model, Picture};
pub use models::ModelId;
pub use particles::PictureId;
pub(crate) use pipelines::sum_of_shaders;
pub use plants::{Stand, StandCopy, StandLevel, StandPatch};
pub use renderer::{Detail, SceneRenderer, SceneStats};
pub use surroundings::Panorama;
pub use texture::{Texture, noise};
pub use timing::GpuTimes;
pub use water::{River, RiverBank, WAVES, Water, WaterShape};
pub use wide::{
    LoadedTile, MAX_WIDE_TILES, TileLoader, WIDE_TILE, WIDE_TILE_POINTS, WideGround, WideTile,
    WideTileData,
};
pub use window::SceneWindow;

pub(crate) type Vec3 = [f32; 3];
/// Rows of an affine matrix. The last column moves.
pub type Rows = [[f32; 4]; 3];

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
