//! What each biome looks like, in the terms of `gpu::scene`.
//!
//! Colours are linear. The sky comes from [`BiomeTheme`], which both renderers share.
use super::super::{BiomeTheme, LevelBiome};
use super::{ALERT, Vec3, linear};
use gpu::scene::{
    Clouds, Cover, Environment, Fog, Material, Post, Projection, Sky, Sun, Surface, SurfaceTexture,
    Texture, Tone,
};
use std::f32::consts::PI;
use std::sync::OnceLock;

/// Texels along one side of a surface texture.
const TEXTURE_SIZE: usize = 512;

/// Order of [`textures`].
const TURF: u32 = 0;
const ROCK: u32 = 1;
const SNOW: u32 = 2;
const CRACKED: u32 = 3;

/// Order of [`Look::materials`].
pub(super) const GROUND: u32 = 0;
pub(super) const STONE: u32 = 1;
pub(super) const TRUNK: u32 = 2;
pub(super) const LEAF: u32 = 3;
pub(super) const CLOTH: u32 = 4;
pub(super) const PLATE: u32 = 5;
pub(super) const GLOW: u32 = 6;
pub(super) const JEWEL: u32 = 7;
pub(super) const BOX: u32 = 8;
pub(super) const MARKER: u32 = 9;

pub(super) fn textures() -> Vec<Texture> {
    static MADE: OnceLock<Vec<Texture>> = OnceLock::new();
    let make = || {
        std::thread::scope(|scope| {
            [
                Texture::turf,
                Texture::rock,
                Texture::snow,
                Texture::cracked,
            ]
            .map(|make| scope.spawn(move || make(TEXTURE_SIZE)))
            .into_iter()
            .map(|job| {
                job.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
        })
    };
    MADE.get_or_init(make).clone()
}

pub(super) struct Look {
    low: Surface,
    rock: Surface,
    cap: Surface,
    /// Settles on props and stones, facing up.
    dust: Option<Surface>,
    pub grass_tip: Vec3,
    /// Blades per square metre on level valley floor.
    pub grass_density: f32,
    /// How far up the slopes grass follows the valley ground, as a share of the height range.
    pub grass_line: f32,
    /// Share of square metres with a loose stone.
    pub scree: f32,
    pub stone: Vec3,
    sun: Vec3,
    ambient: f32,
    /// Light bounced up by sunlit ground.
    pub bounce: Vec3,
    /// Start and range in metres, limit, falloff per metre of height.
    fog: [f32; 4],
    /// Bloom, saturation, contrast.
    grade: [f32; 3],
}

fn surface(colors: [Vec3; 2], roughness: f32, index: u32, tile: f32, relief: f32) -> Surface {
    Surface {
        base_color: colors[0],
        accent: Some(colors[1]),
        roughness,
        texture: Some(SurfaceTexture {
            index,
            projection: Projection::World,
            tile,
            relief,
        }),
        ..Surface::default()
    }
}

impl Look {
    pub(super) fn new(theme: &BiomeTheme) -> Self {
        match theme.biome {
            LevelBiome::Alpine => {
                let snow = surface(
                    [[0.58, 0.65, 0.77], [0.74, 0.77, 0.82]],
                    0.55,
                    SNOW,
                    6.1,
                    0.8,
                );
                Self {
                    low: surface(
                        [[0.075, 0.165, 0.040], [0.190, 0.235, 0.075]],
                        0.95,
                        TURF,
                        5.3,
                        0.9,
                    ),
                    rock: surface(
                        [[0.150, 0.154, 0.172], [0.340, 0.334, 0.330]],
                        0.86,
                        ROCK,
                        6.7,
                        1.0,
                    ),
                    cap: snow,
                    dust: Some(snow),
                    grass_tip: [0.300, 0.430, 0.115],
                    grass_density: 26.0,
                    grass_line: 0.34,
                    scree: 0.10,
                    stone: [0.20, 0.205, 0.22],
                    sun: [1.62, 1.42, 1.14],
                    ambient: 1.45,
                    bounce: [0.10, 0.105, 0.11],
                    fog: [26.0, 105.0, 0.86, 0.035],
                    grade: [0.055, 1.08, 1.04],
                }
            }
            LevelBiome::Forest => Self {
                low: surface(
                    [[0.050, 0.110, 0.028], [0.130, 0.155, 0.048]],
                    0.95,
                    TURF,
                    5.3,
                    0.9,
                ),
                rock: surface(
                    [[0.090, 0.088, 0.066], [0.220, 0.205, 0.150]],
                    0.90,
                    ROCK,
                    6.7,
                    1.0,
                ),
                cap: surface(
                    [[0.095, 0.145, 0.040], [0.255, 0.235, 0.085]],
                    0.95,
                    TURF,
                    4.7,
                    0.9,
                ),
                dust: None,
                grass_tip: [0.300, 0.390, 0.095],
                grass_density: 34.0,
                grass_line: 2.0,
                scree: 0.05,
                stone: [0.115, 0.115, 0.085],
                sun: [1.95, 1.66, 1.15],
                ambient: 1.75,
                bounce: [0.06, 0.07, 0.03],
                fog: [18.0, 80.0, 0.84, 0.045],
                grade: [0.055, 1.10, 1.04],
            },
            LevelBiome::Volcanic => Self {
                low: Surface {
                    emissive: [2.8, 0.42, 0.03],
                    emissive_below: Some(0.19),
                    ..surface(
                        [[0.030, 0.023, 0.023], [0.078, 0.050, 0.043]],
                        0.72,
                        CRACKED,
                        6.2,
                        1.0,
                    )
                },
                rock: surface(
                    [[0.042, 0.033, 0.036], [0.125, 0.092, 0.088]],
                    0.84,
                    ROCK,
                    6.7,
                    1.0,
                ),
                cap: surface(
                    [[0.060, 0.046, 0.049], [0.150, 0.112, 0.108]],
                    0.90,
                    ROCK,
                    4.9,
                    0.8,
                ),
                dust: None,
                grass_tip: [0.0; 3],
                grass_density: 0.0,
                grass_line: 0.0,
                scree: 0.20,
                stone: [0.075, 0.058, 0.058],
                sun: [2.05, 1.32, 0.95],
                ambient: 1.45,
                bounce: [0.16, 0.055, 0.025],
                fog: [22.0, 85.0, 0.82, 0.040],
                grade: [0.075, 1.06, 1.05],
            },
        }
    }

    /// `lo` and `span` give the lowest ground of the level and its height range.
    pub(super) fn materials(&self, lo: f32, span: f32) -> Vec<Material> {
        let height = |from: f32, to: f32| Some([lo + from * span, lo + to * span]);
        // The same bands as `landscape::paint_terrain`, decided per pixel.
        let ragged = 0.46 * span;
        let ground = Material {
            surface: self.low,
            covers: vec![
                Cover {
                    surface: self.rock,
                    height: height(0.26, 0.54),
                    slope: None,
                    ragged,
                },
                Cover {
                    surface: self.rock,
                    slope: Some([0.05, 0.28]),
                    ..Cover::default()
                },
                Cover {
                    surface: self.cap,
                    height: height(0.56, 0.80),
                    slope: Some([0.35, 0.04]),
                    ragged,
                },
            ],
            ..Material::default()
        };
        // Everything below carries its colour in its vertices.
        let tinted = |roughness, metallic| Surface {
            base_color: [1.0; 3],
            roughness,
            metallic,
            ..Surface::default()
        };
        let textured = |roughness, index, tile, relief| Surface {
            texture: Some(SurfaceTexture {
                index,
                projection: Projection::World,
                tile,
                relief,
            }),
            ..tinted(roughness, 0.0)
        };
        let dust = |slope| -> Vec<Cover> {
            let cover = |surface| Cover {
                surface,
                slope: Some(slope),
                ..Cover::default()
            };
            self.dust.map(cover).into_iter().collect()
        };
        let mut materials = vec![Material::default(); 10];
        materials[GROUND as usize] = ground;
        materials[STONE as usize] = Material {
            covers: dust([0.35, 0.12]),
            ..textured(0.85, ROCK, 1.6, 0.7).into()
        };
        materials[TRUNK as usize] = Material {
            covers: dust([0.35, 0.12]),
            ..textured(0.9, ROCK, 2.0, 0.6).into()
        };
        materials[LEAF as usize] = Material {
            covers: dust([0.55, 0.20]),
            translucency: 0.45,
            ..textured(0.85, TURF, 1.05, 0.9).into()
        };
        materials[CLOTH as usize] = tinted(0.62, 0.0).into();
        materials[PLATE as usize] = tinted(0.34, 0.35).into();
        materials[GLOW as usize] = Surface {
            base_color: [0.0; 3],
            emissive: [3.4; 3],
            ..tinted(0.5, 0.0)
        }
        .into();
        materials[JEWEL as usize] = Surface {
            base_color: [0.05, 0.55, 0.78],
            emissive: [0.01, 0.34, 0.50],
            ..tinted(0.12, 0.0)
        }
        .into();
        materials[BOX as usize] = tinted(0.5, 0.0).into();
        materials[MARKER as usize] = Surface {
            base_color: [0.0; 3],
            emissive: linear(ALERT).map(|v| v * 3.0),
            ..Surface::default()
        }
        .into();
        materials
    }

    pub(super) fn environment(&self, theme: &BiomeTheme, floor: f32) -> Environment {
        let shown = |c: Vec3| linear(c.map(|v| v / 255.0));
        let [start, range, limit, falloff] = self.fog;
        let [bloom, saturation, contrast] = self.grade;
        Environment {
            sun: Sun {
                direction: [0.45, 0.85, 0.30],
                // The CPU renderer has no 1/pi in its diffuse term.
                color: self.sun.map(|v| v * PI),
                shadow_distance: 110.0,
                // As wide as it looks.
                size: 0.0227,
            },
            sky: Sky {
                zenith: shown(theme.sky_top),
                horizon: shown(theme.sky_horizon),
                below: shown(theme.sky_deep),
                haze: linear(theme.fog_color),
                glow: shown(theme.sky_glow),
                glow_strength: 1.0,
                disc: 14.0,
                clouds: Some(Clouds {
                    color: shown(theme.cloud_color),
                    cover: 0.5,
                    layer: None,
                }),
                ground: self.bounce.map(|v| v * 1.3),
                ambient: self.ambient,
                tint: 1.0,
                panorama: None,
                air: None,
            },
            fog: Fog {
                start,
                range,
                limit,
                floor,
                falloff,
            },
            post: Post {
                exposure: 1.0,
                adapt: None,
                even: [0.0; 2],
                tone: Tone::Neutral,
                bloom,
                saturation,
                contrast,
                vignette: 0.34,
                occlusion: 1.0,
            },
            wind: [0.75, 0.45],
            bounce: 0.0,
            mirrors: 0.0,
            mist: None,
        }
    }
}
