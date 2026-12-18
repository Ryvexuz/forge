//! Physically based shading on top of the software rasterizer.
//!
//! `Renderer::render` is unchanged (Lambert, hard shadows, no gamma). `Renderer::render_pbr` shades
//! each pixel with `brdf::eval`, a directional light, hemispherical ambient, split-sum image-based
//! specular, optional percentage-closer shadows and optional 2×2 supersampling. The picture is
//! tone-mapped and stored as sRGB. `Renderer::render_pbr_hdr` is a separate opt-in that keeps the
//! linear radiance. See `docs/API.md` for the call crash-sim would make.

use crate::brdf::{self, c_diff_of, f0_of, schlick};
use crate::camera::Camera;
use crate::color::{encode_srgb, srgb_u8_to_linear};
use crate::framebuffer::Framebuffer;
use crate::ibl::{self, specular_ibl, BrdfLut, EnvMap};
use crate::math::{Mat4, Vec3};
use crate::mesh::Mesh;
use crate::post::HdrImage;
use crate::raster::{fill_triangle, FrameStats, LightSpace, RenderError, Renderer, ShadowSettings, Sides};
use std::sync::Arc;

/// How a surface covers the framebuffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Coverage {
    Opaque,
    /// Discard the pixel when the base-color alpha is below `cutoff` (glTF MASK).
    Mask { cutoff: f32 },
    /// Drawn opaque, ignoring alpha. The default glTF BLEND mapping; [`Coverage::Blend`] is the opt-in
    /// that composites.
    BlendAsOpaque,
    /// Alpha-blended (glTF BLEND). Drawn after every `Opaque` and `Mask` surface, triangle by triangle
    /// back to front by view-space depth, and composited in linear radiance with source-over:
    /// `out = src * alpha + dst * (1 - alpha)`. Depth is tested against the opaque surfaces but never
    /// written, and a blended surface casts no shadow.
    Blend,
}

impl Coverage {
    /// True for [`Coverage::Blend`].
    pub fn is_blend(&self) -> bool {
        matches!(self, Coverage::Blend)
    }
}

/// An 8-bit texture, row 0 at the top, four bytes per pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaTexture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Metallic-roughness material. `base_color` is linear. Factors match glTF: a texture, when present,
/// is multiplied by the factor (base color after an sRGB decode, metallic-roughness already linear).
#[derive(Clone, Debug)]
pub struct PbrMaterial {
    pub base_color: [f32; 3],
    pub alpha: f32,
    pub metallic: f32,
    pub roughness: f32,
    /// Linear emissive radiance, added before tone mapping.
    pub emissive: [f32; 3],
    pub base_color_tex: Option<RgbaTexture>,
    /// RGB: the blue channel is metalness and the green channel is roughness, as in glTF.
    pub metallic_roughness_tex: Option<RgbaTexture>,
    pub double_sided: bool,
    pub coverage: Coverage,
}

impl PbrMaterial {
    /// A dielectric. `srgb` is a display color; it is decoded to linear.
    pub fn dielectric(srgb: [u8; 3], roughness: f32) -> PbrMaterial {
        Self::authored(srgb, 0.0, roughness)
    }

    /// A metal. `srgb` is the reflectance at normal incidence.
    pub fn metal(srgb: [u8; 3], roughness: f32) -> PbrMaterial {
        Self::authored(srgb, 1.0, roughness)
    }

    fn authored(srgb: [u8; 3], metallic: f32, roughness: f32) -> PbrMaterial {
        PbrMaterial {
            base_color: [srgb_u8_to_linear(srgb[0]), srgb_u8_to_linear(srgb[1]), srgb_u8_to_linear(srgb[2])],
            alpha: 1.0,
            metallic,
            roughness,
            emissive: [0.0; 3],
            base_color_tex: None,
            metallic_roughness_tex: None,
            double_sided: false,
            coverage: Coverage::Opaque,
        }
    }

    /// glTF defaults: white, metallic 1, roughness 1, opaque.
    pub fn gltf_default() -> PbrMaterial {
        PbrMaterial {
            base_color: [1.0, 1.0, 1.0],
            alpha: 1.0,
            metallic: 1.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            base_color_tex: None,
            metallic_roughness_tex: None,
            double_sided: false,
            coverage: Coverage::Opaque,
        }
    }

    fn sample(&self, uv: [f32; 2]) -> ([f32; 3], f32, f32, f32) {
        let (tex_rgb, tex_a) = match &self.base_color_tex {
            Some(tex) => sample_rgba(tex, uv, true),
            None => ([1.0, 1.0, 1.0], 1.0),
        };
        let base = [self.base_color[0] * tex_rgb[0], self.base_color[1] * tex_rgb[1], self.base_color[2] * tex_rgb[2]];
        let alpha = (self.alpha * tex_a).clamp(0.0, 1.0);
        let (mut metallic, mut roughness) = (self.metallic, self.roughness);
        if let Some(tex) = &self.metallic_roughness_tex {
            let lin = sample_rgba(tex, uv, false).0;
            roughness *= lin[1];
            metallic *= lin[2];
        }
        (base, alpha, metallic, roughness)
    }
}

/// One directional light. `color` is linear radiance (a white sun is a few units, not 1, because the
/// diffuse BRDF divides by π).
#[derive(Clone, Copy, Debug)]
pub struct PbrLight {
    pub to_light: Vec3,
    pub color: [f32; 3],
}

/// Sky and ground radiance for the analytic diffuse ambient term.
#[derive(Clone, Copy, Debug)]
pub struct Hemisphere {
    pub up: Vec3,
    pub sky: [f32; 3],
    pub ground: [f32; 3],
}

impl Hemisphere {
    /// Radiance arriving as diffuse irradiance / π for a surface with normal `n`.
    pub fn radiance(&self, n: Vec3) -> [f32; 3] {
        let up = self.up.normalize_recip();
        let w = (n.dot(up) * 0.5 + 0.5).clamp(0.0, 1.0);
        [
            self.ground[0] + (self.sky[0] - self.ground[0]) * w,
            self.ground[1] + (self.sky[1] - self.ground[1]) * w,
            self.ground[2] + (self.sky[2] - self.ground[2]) * w,
        ]
    }
}

/// Environment lighting: a prefiltered image for specular and a hemisphere for diffuse.
#[derive(Clone)]
pub struct ImageLight {
    pub env: Arc<EnvMap>,
    pub lut: Arc<BrdfLut>,
    pub hemisphere: Hemisphere,
    /// Multiplies both the hemisphere and the specular image.
    pub intensity: f32,
}

impl ImageLight {
    /// The built-in sky. The hemisphere colors are the cosine-weighted average of that image, so a
    /// flat white environment and this sky are lit by the same rule.
    pub fn procedural() -> ImageLight {
        use std::sync::OnceLock;
        static CACHE: OnceLock<ImageLight> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                let env = ibl::shared_sky();
                let (sky, ground) = ibl::hemisphere_from_env(&env);
                ImageLight {
                    env,
                    lut: ibl::shared_lut(),
                    hemisphere: Hemisphere { up: Vec3::new(0.0, 1.0, 0.0), sky, ground },
                    intensity: 1.0,
                }
            })
            .clone()
    }

    /// Uniform radiance, useful for a furnace check. Both hemispheres and the image are `radiance`.
    pub fn constant(radiance: [f32; 3]) -> ImageLight {
        ImageLight {
            env: Arc::new(EnvMap::constant(radiance)),
            lut: ibl::shared_lut(),
            hemisphere: Hemisphere { up: Vec3::new(0.0, 1.0, 0.0), sky: radiance, ground: radiance },
            intensity: 1.0,
        }
    }
}

/// Supersampling. `None` is one sample per pixel. `Ssaa2` shades a 2×2 grid and box-filters in linear
/// light before the tone map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AntiAlias {
    None,
    Ssaa2,
}

/// One mesh in a PBR scene. `model` is a rotation, a translation and at most a uniform scale.
#[derive(Clone)]
pub struct PbrObject<'a> {
    pub mesh: &'a Mesh,
    pub model: Mat4,
    pub material: PbrMaterial,
    pub casts_shadow: bool,
}

/// What `render_pbr` draws. `pcf_radius` 0 is a hard shadow (one map sample). 1 is a 3×3 filter, 2 a
/// 5×5 filter. Values above 4 are refused.
pub struct PbrScene<'a> {
    pub objects: &'a [PbrObject<'a>],
    pub light: PbrLight,
    pub shadow: Option<ShadowSettings>,
    pub pcf_radius: u32,
    pub image: ImageLight,
    /// Display background, `0x00RRGGBB`, written as-is where no surface lands.
    pub background_srgb: u32,
    pub exposure: f32,
    pub aa: AntiAlias,
}

/// Outgoing linear radiance at one point. `visibility` is 0 in shadow and 1 in light.
pub fn shade(n: Vec3, v: Vec3, uv: [f32; 2], material: &PbrMaterial, light: &PbrLight, visibility: f32, image: &ImageLight) -> [f32; 3] {
    let (base, _alpha, metallic, roughness) = material.sample(uv);
    let mut n = n.normalize_recip();
    let v = v.normalize_recip();
    if n.dot(n) == 0.0 || v.dot(v) == 0.0 {
        return material.emissive;
    }
    if n.dot(v) < 0.0 {
        n = -n;
    }
    let n_dot_v = n.dot(v).clamp(0.0, 1.0);
    let f0 = f0_of(base, metallic);
    let c_diff = c_diff_of(base, metallic);
    let mut color = material.emissive;
    let l = light.to_light.normalize_recip();
    let n_dot_l = n.dot(l);
    if n_dot_l > 0.0 && l.dot(l) > 0.0 {
        let f = brdf::eval(n, v, l, base, metallic, roughness);
        let vis = visibility.clamp(0.0, 1.0);
        for k in 0..3 {
            color[k] += f[k] * light.color[k] * n_dot_l * vis;
        }
    }
    let fresnel = schlick(f0, n_dot_v);
    let hemi = image.hemisphere.radiance(n);
    for k in 0..3 {
        color[k] += c_diff[k] * (1.0 - fresnel[k]) * hemi[k] * image.intensity;
    }
    let r = reflect(-v, n);
    let spec = specular_ibl(r, roughness, f0, n_dot_v, &image.env, &image.lut);
    for k in 0..3 {
        color[k] += spec[k] * image.intensity;
    }
    color
}

impl Renderer {
    /// Clears `fb` and draws `scene`. Same camera rules as `render`: the aspect should be the
    /// framebuffer's width over height. Supersampling does not change that aspect.
    pub fn render_pbr(&mut self, fb: &mut Framebuffer, cam: &Camera, scene: &PbrScene) -> Result<FrameStats, RenderError> {
        validate_pbr(scene)?;
        let (w, h) = (fb.width(), fb.height());
        let scale: usize = match scene.aa {
            AntiAlias::None => 1,
            AntiAlias::Ssaa2 => 2,
        };
        let (rw, rh) = (w * scale, h * scale);
        let to_light = scene.light.to_light.normalize_recip();
        self.stats = FrameStats::default();
        self.stats.triangles_submitted = scene.objects.iter().map(|o| o.mesh.triangles.len()).sum();

        let started = std::time::Instant::now();
        let light_space = shadow_pass(self, scene, to_light);
        self.stats.shadow_ms = started.elapsed().as_secs_f64() * 1000.0;

        let started = std::time::Instant::now();
        let (linear, blend_coverage) = color_pass(
            self,
            rw,
            rh,
            cam,
            scene,
            light_space.as_ref(),
            to_light,
            [0.0, 0.0],
        );
        let bg = scene.background_srgb & 0x00FF_FFFF;
        let pixels = fb.pixels_mut();
        if let Some(coverage) = blend_coverage {
            let opaque: Vec<bool> = self.depth.iter().map(|z| z.is_finite()).collect();
            resolve_blended_display(
                &linear,
                &opaque,
                &coverage,
                w,
                h,
                scale,
                bg,
                scene.exposure,
                pixels,
            );
        } else if scale == 1 {
            for i in 0..w * h {
                pixels[i] = if self.depth[i].is_finite() { encode_srgb(linear[i], scene.exposure) } else { bg };
            }
        } else {
            for y in 0..h {
                for x in 0..w {
                    let mut acc = [0.0f32; 3];
                    let mut covered = 0u32;
                    for sy in 0..2 {
                        for sx in 0..2 {
                            let i = (y * 2 + sy) * rw + (x * 2 + sx);
                            if self.depth[i].is_finite() {
                                covered += 1;
                                acc[0] += linear[i][0];
                                acc[1] += linear[i][1];
                                acc[2] += linear[i][2];
                            }
                        }
                    }
                    pixels[y * w + x] = if covered == 0 {
                        bg
                    } else if covered == 4 {
                        encode_srgb([acc[0] * 0.25, acc[1] * 0.25, acc[2] * 0.25], scene.exposure)
                    } else {
                        // The empty framebuffer stores `background_srgb` as given, not tone-mapped.
                        // Blend the already-encoded shaded samples with that byte, so a partly
                        // covered pixel approaches exactly the color the empty pixels show.
                        let bg_ch = [(bg >> 16) & 255, (bg >> 8) & 255, bg & 255];
                        let mut sum = [0u32; 3];
                        for sy in 0..2 {
                            for sx in 0..2 {
                                let i = (y * 2 + sy) * rw + (x * 2 + sx);
                                let sample = if self.depth[i].is_finite() {
                                    let encoded = encode_srgb(linear[i], scene.exposure);
                                    [(encoded >> 16) & 255, (encoded >> 8) & 255, encoded & 255]
                                } else {
                                    bg_ch
                                };
                                sum[0] += sample[0];
                                sum[1] += sample[1];
                                sum[2] += sample[2];
                            }
                        }
                        // Round half up. A pixel of only background samples is exactly `bg`.
                        let ch = |s: u32| (s + 2) / 4;
                        ch(sum[0]) << 16 | ch(sum[1]) << 8 | ch(sum[2])
                    };
                }
            }
        }
        self.stats.main_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(self.stats)
    }

    /// Linear radiance for `scene` at one sample per pixel. `jitter_px` shifts projected vertices in
    /// screen pixels and must be finite and inside (-1, 1). `AntiAlias::Ssaa2` is refused: supersampling
    /// stays on `render_pbr`, whose 8-bit picture this method does not write.
    ///
    /// Covered pixels hold the shaded radiance before exposure and tone mapping, so a value above 1
    /// is kept. Uncovered pixels have `covered == false`, radiance 0 and depth `+∞`. The same scene
    /// with `AntiAlias::None` and zero jitter, resolved with Khronos PBR Neutral, matches `render_pbr`.
    ///
    /// [`Coverage::Blend`] surfaces are composited over the opaque radiance with source-over. Where
    /// only blended surfaces land, the radiance is source-over onto black (premultiplied by the
    /// accumulated alpha), `covered` is true and the depth stays `+∞`, because blending writes no
    /// depth. Such pixels resolve over black, not over `background_srgb`; `render_pbr` composites
    /// them over the background.
    pub fn render_pbr_hdr(
        &mut self,
        width: usize,
        height: usize,
        cam: &Camera,
        scene: &PbrScene,
        jitter_px: [f32; 2],
    ) -> Result<HdrImage, RenderError> {
        validate_pbr(scene)?;
        if scene.aa != AntiAlias::None {
            return Err(RenderError::Unsupported(
                "the HDR path takes one sample per pixel; AntiAlias::Ssaa2 stays on render_pbr".into(),
            ));
        }
        if !jitter_px[0].is_finite() || !jitter_px[1].is_finite() || jitter_px[0].abs() >= 1.0 || jitter_px[1].abs() >= 1.0 {
            return Err(RenderError::BadLight("jitter must be finite and inside (-1, 1) pixels".into()));
        }
        if width == 0 || height == 0 || width.checked_mul(height).is_none() {
            return Err(RenderError::Unsupported(format!("image size {width}x{height} is invalid")));
        }
        let to_light = scene.light.to_light.normalize_recip();
        self.stats = FrameStats::default();
        self.stats.triangles_submitted = scene.objects.iter().map(|o| o.mesh.triangles.len()).sum();
        let started = std::time::Instant::now();
        let light_space = shadow_pass(self, scene, to_light);
        self.stats.shadow_ms = started.elapsed().as_secs_f64() * 1000.0;
        let started = std::time::Instant::now();
        let (radiance, blend_coverage) = color_pass(
            self,
            width,
            height,
            cam,
            scene,
            light_space.as_ref(),
            to_light,
            jitter_px,
        );
        self.stats.main_ms = started.elapsed().as_secs_f64() * 1000.0;
        let mut image = HdrImage::new(width, height).map_err(|_| {
            RenderError::Unsupported(format!("image size {width}x{height} is invalid"))
        })?;
        image.radiance = radiance;
        image.depth = self.depth.clone();
        for (i, z) in image.depth.iter().enumerate() {
            let blended = blend_coverage.as_ref().is_some_and(|c| c[i] > 0.0);
            image.covered[i] = z.is_finite() || blended;
            if !image.covered[i] {
                image.radiance[i] = [0.0, 0.0, 0.0];
            }
        }
        Ok(image)
    }
}

fn shadow_pass(renderer: &mut Renderer, scene: &PbrScene, to_light: Vec3) -> Option<LightSpace> {
    let light_space = scene.shadow.as_ref().map(|s| LightSpace::new(s, to_light));
    if let (Some(s), Some(ls)) = (&scene.shadow, &light_space) {
        let size = s.map_size;
        renderer.shadow_map.clear();
        renderer.shadow_map.resize(size * size, f32::INFINITY);
        // A blended surface writes no shadow-map depth, as it writes no view depth.
        for obj in scene.objects.iter().filter(|o| o.casts_shadow && !o.material.coverage.is_blend()) {
            let world: Vec<Vec3> = obj.mesh.positions.iter().map(|&p| obj.model.transform_point3(p)).collect();
            let mapped: Vec<(f32, f32, f32)> = world.iter().map(|&p| ls.map(p)).collect();
            for t in &obj.mesh.triangles {
                let m = [mapped[t[0] as usize], mapped[t[1] as usize], mapped[t[2] as usize]];
                let drawn = fill_triangle(
                    size,
                    size,
                    [(m[0].0, m[0].1), (m[1].0, m[1].1), (m[2].0, m[2].1)],
                    Sides::Both,
                    |x, y, l| {
                        let d = l[0] * m[0].2 + l[1] * m[1].2 + l[2] * m[2].2;
                        let cell = &mut renderer.shadow_map[y * size + x];
                        if d < *cell {
                            *cell = d;
                        }
                    },
                );
                if drawn {
                    renderer.stats.triangles_shadow += 1;
                }
            }
        }
    }
    light_space
}

/// Draws every opaque and mask surface with depth writes, then every [`Coverage::Blend`] triangle
/// back to front with a read-only depth test. The second value is the accumulated blend alpha per
/// pixel, `None` when the scene has no blended surface (the picture is then exactly the opaque pass).
fn color_pass(
    renderer: &mut Renderer,
    width: usize,
    height: usize,
    cam: &Camera,
    scene: &PbrScene,
    light_space: Option<&LightSpace>,
    to_light: Vec3,
    jitter: [f32; 2],
) -> (Vec<[f32; 3]>, Option<Vec<f32>>) {
    renderer.depth.clear();
    renderer.depth.resize(width * height, f32::INFINITY);
    let mut linear = vec![[0.0f32; 3]; width * height];
    let view_proj = cam.view_proj();
    let eye = cam.position;
    for obj in scene.objects.iter().filter(|o| !o.material.coverage.is_blend()) {
        draw_object(renderer, &mut linear, width, height, &view_proj, eye, obj, scene, light_space, to_light, jitter);
    }
    if !scene.objects.iter().any(|o| o.material.coverage.is_blend()) {
        return (linear, None);
    }
    let mut coverage = vec![0.0f32; width * height];
    let prepared: Vec<Option<PreparedObject>> = scene
        .objects
        .iter()
        .map(|o| {
            if o.material.coverage.is_blend() {
                Some(PreparedObject::new(o))
            } else {
                None
            }
        })
        .collect();
    for (oi, ti) in blend_draw_order(scene.objects, eye, cam.forward()) {
        let (Some(prep), obj) = (&prepared[oi], &scene.objects[oi]) else {
            continue;
        };
        let t = &obj.mesh.triangles[ti];
        let target = Target {
            linear: &mut linear,
            coverage: Some(&mut coverage),
        };
        if draw_triangle(
            renderer,
            target,
            width,
            height,
            &view_proj,
            eye,
            obj,
            prep,
            t,
            scene,
            light_space,
            to_light,
            jitter,
        ) {
            renderer.stats.triangles_main += 1;
        }
    }
    (linear, Some(coverage))
}

/// The order `Coverage::Blend` triangles are drawn in, as `(object index, triangle index)`: farthest
/// first by the view-space depth of the triangle's world-space centroid along `forward`. Equal depths
/// keep scene order (object, then triangle), so the order does not depend on the sort algorithm. The
/// software and `wgpu` renderers both draw in exactly this order.
pub(crate) fn blend_draw_order(
    objects: &[PbrObject],
    eye: Vec3,
    forward: Vec3,
) -> Vec<(usize, usize)> {
    let mut keyed: Vec<(f32, usize, usize)> = Vec::new();
    for (oi, obj) in objects.iter().enumerate() {
        if !obj.material.coverage.is_blend() {
            continue;
        }
        let world: Vec<Vec3> = obj
            .mesh
            .positions
            .iter()
            .map(|&p| obj.model.transform_point3(p))
            .collect();
        for (ti, t) in obj.mesh.triangles.iter().enumerate() {
            let c =
                (world[t[0] as usize] + world[t[1] as usize] + world[t[2] as usize]) * (1.0 / 3.0);
            keyed.push(((c - eye).dot(forward), oi, ti));
        }
    }
    // Stable: ties keep the scene order the vector was built in.
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    keyed.into_iter().map(|(_, oi, ti)| (oi, ti)).collect()
}

/// Writes the 8-bit picture of a scene that has blended surfaces. `opaque[i]` is true where an
/// `Opaque` or `Mask` surface landed (its radiance in `linear` already has the blended layers over
/// it); `coverage[i]` is the accumulated blend alpha and, where no opaque surface landed, `linear[i]`
/// is the blended radiance premultiplied by that alpha.
///
/// The background is a display color that is never tone-mapped, so a blended-only sample is the
/// tone-mapped un-premultiplied color mixed with the background bytes by its coverage. A pixel whose
/// samples are all fully covered resolves exactly as `render_pbr` resolves a fully covered pixel (the
/// mean linear radiance, then the tone map); any other pixel averages the per-sample display colors
/// and rounds half up, which is the partly covered rule of `render_pbr`. With every alpha 1 the result
/// is the opaque picture, and with every alpha 0 it is the picture without the blended surfaces.
pub(crate) fn resolve_blended_display(
    linear: &[[f32; 3]],
    opaque: &[bool],
    coverage: &[f32],
    w: usize,
    h: usize,
    scale: usize,
    bg: u32,
    exposure: f32,
    pixels: &mut [u32],
) {
    let rw = w * scale;
    let bg_ch = [
        ((bg >> 16) & 255) as f32,
        ((bg >> 8) & 255) as f32,
        (bg & 255) as f32,
    ];
    let full = |i: usize| opaque[i] || coverage[i] >= 1.0;
    let unpremultiplied = |i: usize| -> [f32; 3] {
        if opaque[i] {
            linear[i]
        } else {
            let inv = 1.0 / coverage[i].min(1.0);
            [linear[i][0] * inv, linear[i][1] * inv, linear[i][2] * inv]
        }
    };
    let display = |i: usize| -> [f32; 3] {
        let c = if opaque[i] {
            1.0
        } else {
            coverage[i].clamp(0.0, 1.0)
        };
        if !(c > 0.0) {
            return bg_ch;
        }
        let e = encode_srgb(unpremultiplied(i), exposure);
        let e = [
            ((e >> 16) & 255) as f32,
            ((e >> 8) & 255) as f32,
            (e & 255) as f32,
        ];
        let keep = 1.0 - c;
        [
            e[0] * c + bg_ch[0] * keep,
            e[1] * c + bg_ch[1] * keep,
            e[2] * c + bg_ch[2] * keep,
        ]
    };
    let pack = |c: [f32; 3]| {
        let ch = |v: f32| ((v + 0.5).floor()).clamp(0.0, 255.0) as u32;
        ch(c[0]) << 16 | ch(c[1]) << 8 | ch(c[2])
    };
    let samples = (scale * scale) as f32;
    for y in 0..h {
        for x in 0..w {
            let ids = (0..scale)
                .flat_map(|sy| (0..scale).map(move |sx| (y * scale + sy) * rw + (x * scale + sx)));
            if ids.clone().all(full) {
                let mut acc = [0.0f32; 3];
                for i in ids {
                    let l = unpremultiplied(i);
                    acc[0] += l[0];
                    acc[1] += l[1];
                    acc[2] += l[2];
                }
                pixels[y * w + x] = if scale == 1 {
                    encode_srgb(acc, exposure)
                } else {
                    let k = 1.0 / samples;
                    encode_srgb([acc[0] * k, acc[1] * k, acc[2] * k], exposure)
                };
            } else if ids.clone().all(|i| !opaque[i] && !(coverage[i] > 0.0)) {
                pixels[y * w + x] = bg;
            } else {
                let mut sum = [0.0f32; 3];
                for i in ids {
                    let d = display(i);
                    sum[0] += d[0];
                    sum[1] += d[1];
                    sum[2] += d[2];
                }
                pixels[y * w + x] = pack([sum[0] / samples, sum[1] / samples, sum[2] / samples]);
            }
        }
    }
}

/// Where a triangle's fragments go. `coverage` is `None` for the opaque pass (overwrite and write
/// depth) and `Some` for the blend pass (source-over, depth read-only).
struct Target<'a> {
    linear: &'a mut [[f32; 3]],
    coverage: Option<&'a mut [f32]>,
}

/// An object's world-space vertices and normals, computed once per pass.
struct PreparedObject {
    world: Vec<Vec3>,
    normals: Vec<Vec3>,
    smooth: bool,
    has_uv: bool,
    sides: Sides,
}

impl PreparedObject {
    fn new(obj: &PbrObject) -> PreparedObject {
        let world: Vec<Vec3> = obj
            .mesh
            .positions
            .iter()
            .map(|&p| obj.model.transform_point3(p))
            .collect();
        let normals: Vec<Vec3> = obj
            .mesh
            .normals
            .iter()
            .map(|&n| obj.model.transform_dir(n).normalize_recip())
            .collect();
        let smooth = !normals.is_empty();
        let has_uv = obj.mesh.uvs.len() == world.len();
        let sides = if obj.material.double_sided {
            Sides::Both
        } else {
            Sides::FrontOnly
        };
        PreparedObject {
            world,
            normals,
            smooth,
            has_uv,
            sides,
        }
    }
}

fn draw_object(
    renderer: &mut Renderer,
    linear: &mut [[f32; 3]],
    width: usize,
    height: usize,
    view_proj: &Mat4,
    eye: Vec3,
    obj: &PbrObject,
    scene: &PbrScene,
    light_space: Option<&LightSpace>,
    to_light: Vec3,
    jitter: [f32; 2],
) {
    let prep = PreparedObject::new(obj);
    for t in &obj.mesh.triangles {
        let target = Target {
            linear: &mut *linear,
            coverage: None,
        };
        if draw_triangle(
            renderer,
            target,
            width,
            height,
            view_proj,
            eye,
            obj,
            &prep,
            t,
            scene,
            light_space,
            to_light,
            jitter,
        ) {
            renderer.stats.triangles_main += 1;
        }
    }
}

/// Rasterizes one triangle. True when any part of it reached the raster.
fn draw_triangle(
    renderer: &mut Renderer,
    target: Target<'_>,
    width: usize,
    height: usize,
    view_proj: &Mat4,
    eye: Vec3,
    obj: &PbrObject,
    prep: &PreparedObject,
    t: &[u32; 3],
    scene: &PbrScene,
    light_space: Option<&LightSpace>,
    to_light: Vec3,
    jitter: [f32; 2],
) -> bool {
    let Target {
        linear,
        mut coverage,
    } = target;
    let (world, normals, smooth, has_uv, sides) = (
        &prep.world,
        &prep.normals,
        prep.smooth,
        prep.has_uv,
        prep.sides,
    );
    let ids = [t[0] as usize, t[1] as usize, t[2] as usize];
    let geometric = (world[ids[1]] - world[ids[0]]).cross(world[ids[2]] - world[ids[0]]);
    let glen = geometric.length();
    if !(glen > 0.0) {
        return false;
    }
    let geometric = geometric * (1.0 / glen);
    let bias = match &scene.shadow {
        Some(s) => {
            let cos = geometric.dot(to_light).abs();
            let sin = (1.0 - cos * cos).max(0.0).sqrt();
            let slope = if cos > 0.0 {
                (sin / cos).min(s.max_slope)
            } else {
                s.max_slope
            };
            // The extra texels cover the PCF kernel: a tap `pcf_radius` away must still clear the surface.
            let reach = s.bias_const_texels + scene.pcf_radius as f32;
            2.0 * s.focus_radius / s.map_size as f32 * (reach + s.bias_slope * slope)
        }
        None => 0.0,
    };
    let mut poly = [Vert::new(); 4];
    let corners = [
        vert_of(
            world[ids[0]],
            if smooth { normals[ids[0]] } else { geometric },
            uv_at(obj, has_uv, ids[0]),
            view_proj,
        ),
        vert_of(
            world[ids[1]],
            if smooth { normals[ids[1]] } else { geometric },
            uv_at(obj, has_uv, ids[1]),
            view_proj,
        ),
        vert_of(
            world[ids[2]],
            if smooth { normals[ids[2]] } else { geometric },
            uv_at(obj, has_uv, ids[2]),
            view_proj,
        ),
    ];
    let n = clip_near(&corners, &mut poly);
    if n < 3 {
        return false;
    }
    let mut screen = [Screen::default(); 4];
    for i in 0..n {
        let c = poly[i].clip;
        if !(c[3] > 0.0) {
            return false;
        }
        let inv_w = 1.0 / c[3];
        if !inv_w.is_finite() {
            return false;
        }
        let mut x = (c[0] * inv_w * 0.5 + 0.5) * width as f32;
        let mut y = (0.5 - c[1] * inv_w * 0.5) * height as f32;
        // Zero jitter keeps the expression `render_pbr` has always used. Adding 0.0 is not
        // done on that path, so a signed zero stays a signed zero.
        if jitter[0] != 0.0 {
            x += jitter[0];
        }
        if jitter[1] != 0.0 {
            y += jitter[1];
        }
        screen[i] = Screen {
            x,
            y,
            z: c[2] * inv_w,
            inv_w,
        };
    }
    let mut drew = false;
    for i in 1..n - 1 {
        let (sa, sb, sc) = (screen[0], screen[i], screen[i + 1]);
        let (va, vb, vc) = (poly[0], poly[i], poly[i + 1]);
        let depth = &mut renderer.depth;
        let map = renderer.shadow_map.as_slice();
        let linear = &mut *linear;
        let coverage = &mut coverage;
        let drawn = fill_triangle(
            width,
            height,
            [(sa.x, sa.y), (sb.x, sb.y), (sc.x, sc.y)],
            sides,
            |x, y, bary| {
                let idx = y * width + x;
                let z = bary[0] * sa.z + bary[1] * sb.z + bary[2] * sc.z;
                if !(z < depth[idx]) || z > 1.0 {
                    return;
                }
                let q = [bary[0] * sa.inv_w, bary[1] * sb.inv_w, bary[2] * sc.inv_w];
                let sum = q[0] + q[1] + q[2];
                if !(sum > 0.0) || !sum.is_finite() {
                    return;
                }
                let inv = 1.0 / sum;
                let world_p = (va.world * q[0] + vb.world * q[1] + vc.world * q[2]) * inv;
                let normal = (va.normal * q[0] + vb.normal * q[1] + vc.normal * q[2]) * inv;
                let uv = [
                    (va.uv[0] * q[0] + vb.uv[0] * q[1] + vc.uv[0] * q[2]) * inv,
                    (va.uv[1] * q[0] + vb.uv[1] * q[1] + vc.uv[1] * q[2]) * inv,
                ];
                let (_base, alpha, _metallic, _roughness) = obj.material.sample(uv);
                if let Coverage::Mask { cutoff } = obj.material.coverage
                    && alpha < cutoff
                {
                    return;
                }
                // A blended fragment with no alpha leaves the pixel exactly as it was.
                if coverage.is_some() && !(alpha > 0.0) {
                    return;
                }
                let visibility = match (&scene.shadow, light_space) {
                    (Some(settings), Some(ls)) => {
                        let (u, v, dist) = ls.map(world_p);
                        shadow_visibility(
                            map,
                            settings.map_size as i32,
                            u,
                            v,
                            dist,
                            bias,
                            scene.pcf_radius as i32,
                        )
                    }
                    _ => 1.0,
                };
                let view = eye - world_p;
                let src = shade(
                    normal,
                    view,
                    uv,
                    &obj.material,
                    &scene.light,
                    visibility,
                    &scene.image,
                );
                match coverage.as_deref_mut() {
                    None => {
                        linear[idx] = src;
                        depth[idx] = z;
                    }
                    Some(cov) => {
                        // Source-over in linear radiance. Depth is read, never written.
                        let keep = 1.0 - alpha;
                        let dst = linear[idx];
                        linear[idx] = [
                            src[0] * alpha + dst[0] * keep,
                            src[1] * alpha + dst[1] * keep,
                            src[2] * alpha + dst[2] * keep,
                        ];
                        cov[idx] = alpha + cov[idx] * keep;
                    }
                }
            },
        );
        if drawn {
            drew = true;
        }
    }
    drew
}

/// 1 when the point is lit. `radius` 0 matches the Lambert nearest-texel test.
pub fn shadow_visibility(map: &[f32], size: i32, u: f32, v: f32, dist: f32, bias: f32, radius: i32) -> f32 {
    let cu = (u + 0.5).floor() as i32;
    let cv = (v + 0.5).floor() as i32;
    if radius <= 0 {
        return if in_map(cu, cv, size) && dist - bias > map[(cv * size + cu) as usize] { 0.0 } else { 1.0 };
    }
    let mut lit = 0.0f32;
    let mut n = 0.0f32;
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let (iu, iv) = (cu + dx, cv + dy);
            if !in_map(iu, iv, size) {
                continue;
            }
            n += 1.0;
            if !(dist - bias > map[(iv * size + iu) as usize]) {
                lit += 1.0;
            }
        }
    }
    if n == 0.0 {
        1.0
    } else {
        lit / n
    }
}

fn in_map(x: i32, y: i32, size: i32) -> bool {
    x >= 0 && y >= 0 && x < size && y < size
}

pub(crate) fn validate_pbr(scene: &PbrScene) -> Result<(), RenderError> {
    let l = &scene.light;
    let finite3 = |v: Vec3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
    if !finite3(l.to_light) || l.to_light.length() == 0.0 || !l.to_light.length().is_finite() {
        return Err(RenderError::BadLight("the light direction must be a finite, non-zero vector".into()));
    }
    if l.color.iter().any(|c| !c.is_finite() || *c < 0.0) {
        return Err(RenderError::BadLight("the light color must be finite and not negative".into()));
    }
    if !(scene.exposure.is_finite() && scene.exposure >= 0.0) {
        return Err(RenderError::BadLight("exposure must be finite and not negative".into()));
    }
    if !(scene.image.intensity.is_finite() && scene.image.intensity >= 0.0) {
        return Err(RenderError::BadLight("image-light intensity must be finite and not negative".into()));
    }
    if !finite3(scene.image.hemisphere.up) || scene.image.hemisphere.up.length() == 0.0 {
        return Err(RenderError::BadLight("the hemisphere up axis must be a finite, non-zero vector".into()));
    }
    if scene.pcf_radius > 4 {
        return Err(RenderError::BadShadow(format!("pcf radius {} is above 4", scene.pcf_radius)));
    }
    if let Some(s) = &scene.shadow {
        if s.map_size == 0 || s.map_size.checked_mul(s.map_size).map_or(true, |n| n > isize::MAX as usize / 4) {
            return Err(RenderError::BadShadow(format!("map size {} is invalid", s.map_size)));
        }
        if !(s.focus_radius > 0.0 && s.focus_radius.is_finite()) || !finite3(s.focus_center) {
            return Err(RenderError::BadShadow("the focus needs a finite centre and a positive radius".into()));
        }
        if !(s.bias_const_texels.is_finite() && s.bias_slope.is_finite() && s.max_slope >= 0.0 && s.max_slope.is_finite()) {
            return Err(RenderError::BadShadow("bias values must be finite and max_slope not negative".into()));
        }
    }
    for (i, o) in scene.objects.iter().enumerate() {
        o.mesh.validate().map_err(|reason| RenderError::BadMesh { object: i, reason })?;
        check_material(i, &o.material)?;
    }
    Ok(())
}

fn check_material(object: usize, m: &PbrMaterial) -> Result<(), RenderError> {
    let bad = |why: String| RenderError::BadMaterial(format!("object {object}: {why}"));
    let finite = |c: &[f32]| c.iter().all(|x| x.is_finite());
    if !finite(&m.base_color) || !m.alpha.is_finite() || !m.metallic.is_finite() || !m.roughness.is_finite() || !finite(&m.emissive) {
        return Err(bad("a factor is not finite".into()));
    }
    if let Coverage::Mask { cutoff } = m.coverage
        && !(cutoff.is_finite() && (0.0..=1.0).contains(&cutoff)) {
            return Err(bad(format!("alpha cutoff {cutoff} is not in 0..=1")));
        }
    for (name, tex) in [("base color", &m.base_color_tex), ("metallic-roughness", &m.metallic_roughness_tex)] {
        if let Some(tex) = tex {
            let pixels = (tex.width as usize).checked_mul(tex.height as usize).and_then(|n| n.checked_mul(4));
            if tex.width == 0 || tex.height == 0 || pixels != Some(tex.rgba.len()) {
                return Err(bad(format!("the {name} texture is {}x{} with {} bytes", tex.width, tex.height, tex.rgba.len())));
            }
        }
    }
    Ok(())
}

fn sample_rgba(tex: &RgbaTexture, uv: [f32; 2], srgb: bool) -> ([f32; 3], f32) {
    let w = tex.width as f32;
    let h = tex.height as f32;
    let x = wrap01(uv[0]) * w - 0.5;
    let y = wrap01(uv[1]) * h - 0.5;
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let tx = x - x0 as f32;
    let ty = y - y0 as f32;
    let at = |xx: i32, yy: i32| -> [f32; 4] {
        let xx = xx.rem_euclid(tex.width as i32) as usize;
        let yy = yy.rem_euclid(tex.height as i32) as usize;
        let i = (yy * tex.width as usize + xx) * 4;
        let b = &tex.rgba[i..i + 4];
        let ch = |c: u8| {
            if srgb {
                srgb_u8_to_linear(c)
            } else {
                c as f32 / 255.0
            }
        };
        [ch(b[0]), ch(b[1]), ch(b[2]), b[3] as f32 / 255.0]
    };
    let c00 = at(x0, y0);
    let c10 = at(x0 + 1, y0);
    let c01 = at(x0, y0 + 1);
    let c11 = at(x0 + 1, y0 + 1);
    let mut o = [0.0; 4];
    for k in 0..4 {
        let a = c00[k] + (c10[k] - c00[k]) * tx;
        let b = c01[k] + (c11[k] - c01[k]) * tx;
        o[k] = a + (b - a) * ty;
    }
    ([o[0], o[1], o[2]], o[3])
}

fn wrap01(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let f = x.fract();
    if f < 0.0 {
        f + 1.0
    } else {
        f
    }
}

fn reflect(i: Vec3, n: Vec3) -> Vec3 {
    i - n * (2.0 * n.dot(i))
}

fn uv_at(obj: &PbrObject, has_uv: bool, index: usize) -> [f32; 2] {
    if has_uv {
        obj.mesh.uvs[index]
    } else {
        [0.0, 0.0]
    }
}

#[derive(Clone, Copy)]
struct Vert {
    clip: [f32; 4],
    world: Vec3,
    normal: Vec3,
    uv: [f32; 2],
}

impl Vert {
    fn new() -> Vert {
        Vert { clip: [0.0; 4], world: Vec3::new(0.0, 0.0, 0.0), normal: Vec3::new(0.0, 1.0, 0.0), uv: [0.0, 0.0] }
    }
}

fn vert_of(world: Vec3, normal: Vec3, uv: [f32; 2], view_proj: &Mat4) -> Vert {
    Vert { clip: view_proj.transform_point(world), world, normal, uv }
}

#[derive(Clone, Copy, Default)]
struct Screen {
    x: f32,
    y: f32,
    z: f32,
    inv_w: f32,
}

fn clip_key_less(a: &Vert, b: &Vert) -> bool {
    for k in 0..4 {
        if a.clip[k] != b.clip[k] {
            return a.clip[k] < b.clip[k];
        }
    }
    false
}

fn clip_near(tri: &[Vert; 3], out: &mut [Vert; 4]) -> usize {
    let dist = |v: &Vert| v.clip[2] + v.clip[3];
    let mix = |p: &Vert, q: &Vert, t: f32| {
        let mut v = *p;
        for k in 0..4 {
            v.clip[k] = p.clip[k] + (q.clip[k] - p.clip[k]) * t;
        }
        v.world = p.world + (q.world - p.world) * t;
        v.normal = p.normal + (q.normal - p.normal) * t;
        v.uv = [p.uv[0] + (q.uv[0] - p.uv[0]) * t, p.uv[1] + (q.uv[1] - p.uv[1]) * t];
        v
    };
    let mut n = 0;
    for i in 0..3 {
        let (a, b) = (&tri[i], &tri[(i + 1) % 3]);
        let (da, db) = (dist(a), dist(b));
        if da >= 0.0 {
            out[n] = *a;
            n += 1;
        }
        if (da >= 0.0) != (db >= 0.0) && da.is_finite() && db.is_finite() {
            let (p, q, dp, dq) = if clip_key_less(b, a) { (b, a, db, da) } else { (a, b, da, db) };
            let denom = dp - dq;
            if denom != 0.0 {
                out[n] = mix(p, q, dp / denom);
                n += 1;
            }
        }
    }
    n
}
