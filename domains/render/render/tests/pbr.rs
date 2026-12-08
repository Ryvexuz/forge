//! Numeric checks for the metallic-roughness BRDF, sRGB, tone mapping, image lighting and shadows.
//! The f64 copies below are written from the formulas, not by calling the f32 functions and widening
//! the result. Pictures of the same shading are produced by `examples/pbr_preview.rs`.

use render::brdf::{self, MIN_ALPHA};
use render::color::{self, srgb_u8_to_linear};
use render::{
    ground_plane_mesh, uv_sphere_mesh, AntiAlias, Camera, Framebuffer, Hemisphere, ImageLight, Mat4, Mesh, PbrLight,
    PbrMaterial, PbrObject, PbrScene, Renderer, ShadowSettings, Vec3,
};

fn n_axis() -> Vec3 {
    Vec3::new(0.0, 0.0, 1.0)
}

/// Independent f64 transcription of `brdf::eval` for white-box comparison.
fn eval_f64(n_dot_l: f64, n_dot_v: f64, n_dot_h: f64, v_dot_h: f64, base: [f64; 3], metallic: f64, roughness: f64) -> [f64; 3] {
    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return [0.0; 3];
    }
    let roughness = roughness.clamp(0.0, 1.0);
    let alpha = (roughness * roughness).max(MIN_ALPHA as f64);
    let a2 = alpha * alpha;
    let d = {
        let denom = n_dot_h.clamp(0.0, 1.0).powi(2) * (a2 - 1.0) + 1.0;
        a2 / (std::f64::consts::PI * denom * denom)
    };
    let lambda = |n_dot: f64| (n_dot * n_dot * (1.0 - a2) + a2).max(0.0).sqrt();
    let denom = n_dot_l * lambda(n_dot_v) + n_dot_v * lambda(n_dot_l);
    let vis = if denom > 0.0 { 0.5 / denom } else { 0.0 };
    let m = metallic.clamp(0.0, 1.0);
    let mut out = [0.0; 3];
    let x = (1.0 - v_dot_h).clamp(0.0, 1.0).powi(5);
    for k in 0..3 {
        let b = base[k].max(0.0);
        let f0 = 0.04 + (b - 0.04) * m;
        let f = f0 + (1.0 - f0) * x;
        let c_diff = b * (1.0 - m);
        out[k] = (1.0 - f) * c_diff / std::f64::consts::PI + f * d * vis;
    }
    out
}

#[test]
fn brdf_matches_a_hand_worked_normal_incidence() {
    let n = n_axis();
    let dielectric = brdf::eval(n, n, n, [1.0, 1.0, 1.0], 0.0, 1.0);
    let expect = 0.97 / std::f32::consts::PI;
    for c in dielectric {
        assert!((c - expect).abs() < 1.0e-5, "dielectric {c} vs {expect}");
    }
    let metal = brdf::eval(n, n, n, [1.0, 0.0, 0.0], 1.0, 1.0);
    let red = 0.25 / std::f32::consts::PI;
    assert!((metal[0] - red).abs() < 1.0e-5, "metal red {}", metal[0]);
    assert!(metal[1].abs() < 1.0e-6 && metal[2].abs() < 1.0e-6, "metal green/blue {:?}", metal);
    // Roughness 0.5, still head-on: α = 0.25, D = 16/π, V = 0.25, so specular = 4/π * F.
    let half = brdf::eval(n, n, n, [1.0, 1.0, 1.0], 1.0, 0.5);
    let spec = 4.0 / std::f32::consts::PI;
    assert!((half[0] - spec).abs() < 1.0e-4, "roughness 0.5 metal {}", half[0]);
}

#[test]
fn brdf_matches_the_f64_transcription() {
    // n_dot_l, n_dot_v, metallic, roughness. L and V are built from those two dots; the half
    // vector is normalize(L+V), so the f64 reference is given the dots that pair actually has.
    let cases: [(f32, f32, f32, f32); 4] = [
        (1.0f32, 1.0, 0.0, 1.0),
        (0.4, 0.7, 0.0, 0.3),
        (0.2, 0.2, 1.0, 0.15),
        (0.05, 0.9, 0.5, 0.8),
    ];
    for (n_dot_l, n_dot_v, metallic, roughness) in cases {
        let n = n_axis();
        let v = Vec3::new((1.0 - n_dot_v * n_dot_v).sqrt(), 0.0, n_dot_v);
        let l = Vec3::new((1.0 - n_dot_l * n_dot_l).sqrt(), 0.0, n_dot_l);
        let h = (l + v).normalize_recip();
        let got = brdf::eval(n, v, l, [0.7, 0.2, 0.1], metallic, roughness);
        let expect = eval_f64(
            n.dot(l) as f64,
            n.dot(v) as f64,
            n.dot(h) as f64,
            v.dot(h).abs() as f64,
            [0.7, 0.2, 0.1],
            metallic as f64,
            roughness as f64,
        );
        for k in 0..3 {
            let scale = expect[k].abs().max(1.0);
            let err = (got[k] as f64 - expect[k]).abs() / scale;
            assert!(err < 1.0e-4, "case metallic {metallic} roughness {roughness} channel {k}: {got:?} vs {expect:?}");
        }
    }
}

#[test]
fn brdf_directional_albedo_does_not_exceed_one() {
    // White base. The integral is ∫ f cosθ dω over the hemisphere, on a 48 by 48 grid in φ and cosθ.
    let n_side = 48i32;
    let dw = std::f64::consts::TAU / (n_side as f64 * n_side as f64);
    let mut max_albedo = 0.0f64;
    let mut max_metal = 0.0f64;
    let mut max_dielectric = 0.0f64;
    let mut worst = String::new();
    let mut white_rough = 0.0f64;
    for step in 0..20 {
        let roughness = 0.05 + step as f32 * 0.05;
        for metallic in [0.0f32, 1.0] {
            for n_dot_v in [1.0f32, 0.6, 0.25] {
                let v = Vec3::new((1.0 - n_dot_v * n_dot_v).sqrt(), 0.0, n_dot_v);
                let n = n_axis();
                let mut sum = 0.0f64;
                for i in 0..n_side {
                    for j in 0..n_side {
                        let phi = std::f64::consts::TAU * (i as f64 + 0.5) / n_side as f64;
                        let cos_theta = (j as f64 + 0.5) / n_side as f64;
                        let sin_theta = (1.0 - cos_theta * cos_theta).sqrt();
                        let l = Vec3::new((sin_theta * phi.cos()) as f32, (sin_theta * phi.sin()) as f32, cos_theta as f32);
                        let f = brdf::eval(n, v, l, [1.0, 1.0, 1.0], metallic, roughness);
                        sum += f[0] as f64 * cos_theta * dw;
                    }
                }
                if sum > max_albedo {
                    max_albedo = sum;
                    worst = format!("roughness {roughness} metallic {metallic} n_dot_v {n_dot_v}");
                }
                if metallic == 1.0 {
                    max_metal = max_metal.max(sum);
                } else {
                    max_dielectric = max_dielectric.max(sum);
                }
                if metallic == 0.0 && (roughness - 1.0).abs() < 1.0e-3 && n_dot_v == 1.0 {
                    white_rough = sum;
                }
                assert!(sum >= 0.0, "negative albedo {sum}");
            }
        }
    }
    println!(
        "directional albedo max={max_albedo:.4} at {worst}; metal={max_metal:.4} dielectric={max_dielectric:.4}; white rough dielectric normal={white_rough:.4}"
    );
    // Metals have no diffuse term. The 0.02 is the 48² grid. Dielectrics use the spec's (1-F) mix,
    // which Appendix B.3.6.3 says is not energy conserving; the measured peak on this grid is about 1.08.
    assert!(max_metal <= 1.02, "metal albedo {max_metal} creates energy");
    assert!(max_dielectric <= 1.12, "dielectric albedo {max_dielectric} is far above the known Fresnel-coupling gap");
    assert!(white_rough > 0.7, "a white rough dielectric reflected only {white_rough}");
}

#[test]
fn srgb_round_trip_all_256() {
    for b in 0..=255u8 {
        let back = color::linear_to_srgb_u8(srgb_u8_to_linear(b));
        assert_eq!(back, b, "sRGB byte {b} came back as {back}");
    }
}

#[test]
fn tonemap_neutral_matches_hand_values() {
    let check = |input: [f32; 3], expect: [f32; 3]| {
        let got = color::tonemap_khronos(input);
        for k in 0..3 {
            assert!((got[k] - expect[k]).abs() < 1.0e-5, "{input:?} -> {got:?}, expected {expect:?}");
        }
    };
    check([0.0, 0.0, 0.0], [0.0, 0.0, 0.0]);
    check([0.5, 0.5, 0.5], [0.46, 0.46, 0.46]);
    // peak 1, newPeak 0.88, desaturation g = 1 - 1/1.018
    let g = 1.0 - 1.0 / 1.018;
    check([1.0, 0.0, 0.0], [0.88, 0.88 * g, 0.88 * g]);
    // Below the compression start the function only subtracts the offset, including a non-grey color.
    check([0.2, 0.5, 0.1], [0.16, 0.46, 0.06]);
}

#[test]
fn split_sum_tracks_the_specular_integral() {
    let lut = render::ibl::BrdfLut::integrate(24, 96);
    let n_side = 36i32;
    let dw = std::f64::consts::TAU / (n_side as f64 * n_side as f64);
    let mut worst = 0.0f64;
    // A 36² grid misses a narrow GGX lobe, so the comparison is only for wide lobes.
    for roughness in [0.7f32, 1.0] {
        for n_dot_v in [1.0f32, 0.5, 0.2] {
            let v = Vec3::new((1.0 - n_dot_v * n_dot_v).sqrt(), 0.0, n_dot_v);
            let n = n_axis();
            let mut sum = 0.0f64;
            for i in 0..n_side {
                for j in 0..n_side {
                    let phi = std::f64::consts::TAU * (i as f64 + 0.5) / n_side as f64;
                    let cos_theta = (j as f64 + 0.5) / n_side as f64;
                    let sin_theta = (1.0 - cos_theta * cos_theta).sqrt();
                    let l = Vec3::new((sin_theta * phi.cos()) as f32, (sin_theta * phi.sin()) as f32, cos_theta as f32);
                    // White metal: diffuse is 0 and F is 1, so eval is the specular BRDF.
                    let f = brdf::eval(n, v, l, [1.0, 1.0, 1.0], 1.0, roughness);
                    sum += f[0] as f64 * cos_theta * dw;
                }
            }
            let (scale, bias) = lut.get(n_dot_v, roughness);
            let approx = (scale + bias) as f64;
            let err = (approx - sum).abs();
            worst = worst.max(err);
            assert!(
                err < 0.06,
                "split-sum {approx:.4} vs integral {sum:.4} (err {err:.4}) at roughness {roughness} n_dot_v {n_dot_v}"
            );
        }
    }
    println!("split-sum max abs error {worst:.4}");
    // A smooth white metal reflects nearly all of a uniform white environment. A zero or swapped
    // table fails this; the wide-lobe comparisons above check the shape.
    let (scale, bias) = lut.get(1.0, 0.15);
    assert!(scale + bias > 0.85, "smooth specular albedo collapsed to {}", scale + bias);
    let (rough_scale, rough_bias) = lut.get(1.0, 1.0);
    assert!(rough_scale + rough_bias < scale + bias, "a rough lobe should reflect less at normal incidence than a smooth one");
}

#[test]
fn constant_environment_hemisphere_matches_the_radiance() {
    let image = ImageLight::constant([0.4, 0.5, 0.6]);
    for c in 0..3 {
        assert!((image.hemisphere.sky[c] - [0.4, 0.5, 0.6][c]).abs() < 1.0e-6);
        assert!((image.hemisphere.ground[c] - image.hemisphere.sky[c]).abs() < 1.0e-6);
    }
    let up = image.env.sample(Vec3::new(0.0, 1.0, 0.0), 0.8);
    assert!((up[0] - 0.4).abs() < 1.0e-5 && (up[2] - 0.6).abs() < 1.0e-5);
}

#[test]
fn procedural_sky_zenith_is_bluer_than_the_ground() {
    let up = render::ibl::sky_color(Vec3::new(0.0, 1.0, 0.0));
    let down = render::ibl::sky_color(Vec3::new(0.0, -1.0, 0.0));
    assert!(up[2] > up[0], "zenith should be blue, got {up:?}");
    assert!(up[2] > down[2], "zenith blue {up:?} vs ground {down:?}");
    let env = render::ibl::EnvMap::from_fn(8, 4, 4, render::ibl::sky_color);
    let sampled = env.sample(Vec3::new(0.0, 1.0, 0.0), 0.0);
    for k in 0..3 {
        assert!((sampled[k] - up[k]).abs() < 0.08, "mip 0 {sampled:?} vs sky {up:?}");
    }
}

#[test]
fn glossy_metal_peaks_higher_than_a_rough_one() {
    let sphere = uv_sphere_mesh(8, 12).unwrap();
    let cam = look_at(Vec3::new(0.0, 0.0, 2.8), 48, 48);
    let mut image = ImageLight::constant([0.0, 0.0, 0.0]);
    image.intensity = 0.0;
    let light = PbrLight { to_light: Vec3::new(0.0, 0.0, 1.0), color: [10.0, 10.0, 10.0] };
    let render_one = |roughness: f32| {
        let material = PbrMaterial::metal([255, 255, 255], roughness);
        let objects = [PbrObject { mesh: &sphere, model: Mat4::IDENTITY, material, casts_shadow: false }];
        let scene = PbrScene {
            objects: &objects,
            light,
            shadow: None,
            pcf_radius: 0,
            image: image.clone(),
            background_srgb: 0,
            exposure: 1.0,
            aa: AntiAlias::None,
        };
        let mut fb = Framebuffer::new(48, 48).unwrap();
        Renderer::new().render_pbr(&mut fb, &cam, &scene).unwrap();
        fb
    };
    let glossy = render_one(0.08);
    let rough = render_one(0.95);
    let center = |fb: &Framebuffer| lum(fb.get(24, 24).unwrap());
    println!("glossy center {} rough center {}", center(&glossy), center(&rough));
    assert!(center(&glossy) > center(&rough) + 40, "the glossy highlight should be the brighter of the two");
    assert!(center(&glossy) > 180, "a mirror facing the light should be near white, got {}", center(&glossy));
}

#[test]
fn pcf_softens_a_shadow_the_hard_map_leaves_sharp() {
    let (hard, soft) = (shadow_picture(0), shadow_picture(2));
    let lit = Vec3::new(0.0, 0.0, 1.6);
    let interior = Vec3::new(0.0, 0.0, -0.7);
    let edge = Vec3::new(0.0, 0.0, -0.92);
    let cam = shadow_camera();
    let sample = |fb: &Framebuffer, p: Vec3| {
        let (x, y) = cam.project(p, fb.width(), fb.height()).expect("point on screen");
        lum(fb.get(x.round() as i32, y.round() as i32).unwrap())
    };
    let hard_lit = sample(&hard, lit);
    let hard_dark = sample(&hard, interior);
    let soft_lit = sample(&soft, lit);
    let soft_dark = sample(&soft, interior);
    println!("hard lit {hard_lit} dark {hard_dark}; soft lit {soft_lit} dark {soft_dark}");
    assert!(hard_dark + 20 < hard_lit, "the hard shadow should darken the ground under the box");
    assert!(soft_dark + 20 < soft_lit, "PCF should still leave the umbra darker than the open ground");
    let mid = |fb: &Framebuffer, lo: u32, hi: u32| fb.pixels().iter().filter(|&&p| {
        let l = lum(p);
        l > lo && l < hi
    }).count();
    let hard_mid = mid(&hard, hard_dark + 8, hard_lit.saturating_sub(8));
    let soft_mid = mid(&soft, soft_dark + 8, soft_lit.saturating_sub(8));
    println!("mid pixels hard {hard_mid} soft {soft_mid}; edge hard {} soft {}", sample(&hard, edge), sample(&soft, edge));
    assert!(soft_mid > hard_mid + 15, "PCF should create more intermediate pixels than the hard map");
}

#[test]
fn a_receiver_that_also_casts_is_not_striped_by_acne() {
    let ground = ground_plane_mesh(6.0);
    let cam = look_down();
    let mut image = ImageLight::constant([0.0, 0.0, 0.0]);
    image.intensity = 0.0;
    let light = PbrLight { to_light: Vec3::new(0.2, 1.0, 0.2), color: [4.0, 4.0, 4.0] };
    let render = |bias_const: f32, bias_slope: f32| {
        let mut shadow = ShadowSettings::new(64, Vec3::new(0.0, 0.0, 0.0), 8.0);
        shadow.bias_const_texels = bias_const;
        shadow.bias_slope = bias_slope;
        let objects = [PbrObject {
            mesh: &ground,
            model: Mat4::IDENTITY,
            material: PbrMaterial::dielectric([200, 200, 200], 0.8),
            casts_shadow: true,
        }];
        let scene = PbrScene {
            objects: &objects,
            light,
            shadow: Some(shadow),
            pcf_radius: 0,
            image: image.clone(),
            background_srgb: 0,
            exposure: 1.0,
            aa: AntiAlias::None,
        };
        let mut fb = Framebuffer::new(48, 48).unwrap();
        Renderer::new().render_pbr(&mut fb, &cam, &scene).unwrap();
        let dark = fb.pixels().iter().filter(|&&p| lum(p) < 200).count();
        let bright = fb.pixels().iter().filter(|&&p| lum(p) > 500).count();
        (dark, bright)
    };
    let (dark_bias, bright_bias) = render(1.0, 1.0);
    println!("acne check with bias: dark {dark_bias} bright {bright_bias}");
    assert!(bright_bias > 2000, "the lit ground should fill the picture");
    assert!(dark_bias < 30, "bias should keep the ground from shadowing itself ({dark_bias} dark pixels)");
    let (dark_off, _) = render(0.0, 0.0);
    println!("acne check bias off: dark {dark_off}");
    assert!(dark_off > 200, "with the bias removed the ground should stripe itself ({dark_off} dark pixels)");
}

#[test]
fn ssaa_blends_an_edge_that_is_otherwise_two_colors() {
    let mut mesh = Mesh::default();
    mesh.positions = vec![Vec3::new(-0.9, -0.9, -2.0), Vec3::new(0.9, -0.9, -2.0), Vec3::new(-0.9, 0.9, -2.0)];
    mesh.normals = vec![Vec3::new(0.0, 0.0, 1.0); 3];
    mesh.triangles = vec![[0, 1, 2]];
    let mut material = PbrMaterial::dielectric([255, 80, 40], 1.0);
    material.emissive = [0.7, 0.15, 0.05];
    let mut image = ImageLight::constant([0.0, 0.0, 0.0]);
    image.intensity = 0.0;
    let light = PbrLight { to_light: Vec3::new(0.0, 0.0, 1.0), color: [0.0, 0.0, 0.0] };
    let objects = [PbrObject { mesh: &mesh, model: Mat4::IDENTITY, material, casts_shadow: false }];
    let render = |aa| {
        let scene = PbrScene {
            objects: &objects,
            light,
            shadow: None,
            pcf_radius: 0,
            image: image.clone(),
            background_srgb: 0,
            exposure: 1.0,
            aa,
        };
        let mut fb = Framebuffer::new(32, 32).unwrap();
        // Yaw 0 looks down -Z. The eye sits on the origin so the triangle at z = -2 is in front of it.
        let cam = Camera {
            position: Vec3::new(0.0, 0.0, 0.0),
            yaw: 0.0,
            pitch: 0.0,
            fov_y: 50f32.to_radians(),
            aspect: 1.0,
            near: 0.05,
            far: 20.0,
            move_speed: 1.0,
            turn_speed: 1.0,
        };
        Renderer::new().render_pbr(&mut fb, &cam, &scene).unwrap();
        fb
    };
    let hard = render(AntiAlias::None);
    let soft = render(AntiAlias::Ssaa2);
    let colors = |fb: &Framebuffer| {
        let mut v: Vec<u32> = fb.pixels().to_vec();
        v.sort_unstable();
        v.dedup();
        v.len()
    };
    println!("edge colors hard {} ssaa {}", colors(&hard), colors(&soft));
    assert!(colors(&hard) <= 3, "without AA the triangle and the background are two flat colors");
    assert!(colors(&soft) >= colors(&hard) + 2, "2x supersampling should leave blended edge pixels");
}

#[test]
fn ssaa_edge_blends_toward_the_exact_background_byte() {
    // 0x00202430 is the background in docs/API.md. 128 is mid grey. Neither is black, so a blend
    // that tone-maps the background (the 0.04 offset) cannot hide by landing on zero.
    for background in [0x0020_2430u32, 0x0080_8080] {
        let (hard, soft) = ssaa_triangle(background);
        let mut shaded = None;
        for &p in hard.pixels() {
            if p == background {
                continue;
            }
            match shaded {
                None => shaded = Some(p),
                Some(s) => assert_eq!(p, s, "without AA the triangle is one flat color, background {background:#08x}"),
            }
        }
        let shaded = shaded.expect("the triangle covers some pixels");
        let bg_ch = channels(background);
        let sh_ch = channels(shaded);
        let mut edge = 0usize;
        for &p in soft.pixels() {
            let c = channels(p);
            for k in 0..3 {
                let lo = bg_ch[k].min(sh_ch[k]);
                let hi = bg_ch[k].max(sh_ch[k]);
                assert!(
                    c[k] >= lo && c[k] <= hi,
                    "background {background:#08x}: pixel {p:#08x} channel {k} is {c:?}, outside {lo}..={hi} (shaded {shaded:#08x})"
                );
            }
            if p != background && p != shaded {
                edge += 1;
            }
        }
        println!("background {background:#08x}: shaded {shaded:#08x}, edge pixels {edge}");
        assert!(edge > 0, "background {background:#08x} produced no blended edge");
        assert!(soft.pixels().contains(&background), "empty pixels must keep the exact background byte");
    }
}

fn ssaa_triangle(background: u32) -> (Framebuffer, Framebuffer) {
    let mut mesh = Mesh::default();
    mesh.positions = vec![Vec3::new(-0.9, -0.9, -2.0), Vec3::new(0.9, -0.9, -2.0), Vec3::new(-0.9, 0.9, -2.0)];
    mesh.normals = vec![Vec3::new(0.0, 0.0, 1.0); 3];
    mesh.triangles = vec![[0, 1, 2]];
    let mut material = PbrMaterial::dielectric([255, 80, 40], 1.0);
    material.emissive = [0.7, 0.15, 0.05];
    let mut image = ImageLight::constant([0.0, 0.0, 0.0]);
    image.intensity = 0.0;
    let light = PbrLight { to_light: Vec3::new(0.0, 0.0, 1.0), color: [0.0, 0.0, 0.0] };
    let objects = [PbrObject { mesh: &mesh, model: Mat4::IDENTITY, material, casts_shadow: false }];
    let cam = Camera {
        position: Vec3::new(0.0, 0.0, 0.0),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 50f32.to_radians(),
        aspect: 1.0,
        near: 0.05,
        far: 20.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };
    let draw = |aa| {
        let scene = PbrScene {
            objects: &objects,
            light,
            shadow: None,
            pcf_radius: 0,
            image: image.clone(),
            background_srgb: background,
            exposure: 1.0,
            aa,
        };
        let mut fb = Framebuffer::new(32, 32).unwrap();
        Renderer::new().render_pbr(&mut fb, &cam, &scene).unwrap();
        fb
    };
    (draw(AntiAlias::None), draw(AntiAlias::Ssaa2))
}

fn channels(p: u32) -> [u32; 3] {
    [(p >> 16) & 255, (p >> 8) & 255, p & 255]
}

#[test]
fn render_pbr_rejects_a_bad_light_and_a_huge_filter() {
    let sphere = uv_sphere_mesh(2, 3).unwrap();
    let objects = [PbrObject {
        mesh: &sphere,
        model: Mat4::IDENTITY,
        material: PbrMaterial::dielectric([200, 200, 200], 0.5),
        casts_shadow: false,
    }];
    let mut scene = PbrScene {
        objects: &objects,
        light: PbrLight { to_light: Vec3::new(0.0, 0.0, 0.0), color: [1.0, 1.0, 1.0] },
        shadow: None,
        pcf_radius: 0,
        image: ImageLight::constant([0.2, 0.2, 0.2]),
        background_srgb: 0,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let cam = look_at(Vec3::new(0.0, 0.0, 3.0), 8, 8);
    let mut fb = Framebuffer::new(8, 8).unwrap();
    assert!(Renderer::new().render_pbr(&mut fb, &cam, &scene).is_err());
    scene.light.to_light = Vec3::new(0.0, 1.0, 0.0);
    scene.pcf_radius = 9;
    scene.shadow = Some(ShadowSettings::new(8, Vec3::new(0.0, 0.0, 0.0), 2.0));
    let err = Renderer::new().render_pbr(&mut fb, &cam, &scene).unwrap_err();
    assert!(err.to_string().contains("pcf"), "{err}");
}

fn lum(p: u32) -> u32 {
    ((p >> 16) & 255) + ((p >> 8) & 255) + (p & 255)
}

fn look_at(eye: Vec3, w: usize, h: usize) -> Camera {
    let f = (Vec3::new(0.0, 0.0, 0.0) - eye).normalize_recip();
    Camera {
        position: eye,
        yaw: f.x.atan2(-f.z),
        pitch: f.y.asin(),
        fov_y: 50f32.to_radians(),
        aspect: w as f32 / h as f32,
        near: 0.05,
        far: 50.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    }
}

fn look_down() -> Camera {
    Camera {
        position: Vec3::new(0.0, 5.0, 0.01),
        yaw: 0.0,
        pitch: -1.5,
        fov_y: 40f32.to_radians(),
        aspect: 1.0,
        near: 0.05,
        far: 40.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    }
}

fn shadow_camera() -> Camera {
    look_at(Vec3::new(2.4, 2.2, 3.2), 80, 60)
}

fn shadow_picture(pcf_radius: u32) -> Framebuffer {
    let ground = ground_plane_mesh(4.0);
    let mut box_mesh = Mesh::default();
    // A unit box standing on y = 0, centred on the origin in x and z. Flat normals.
    push_box(&mut box_mesh);
    let objects = [
        PbrObject {
            mesh: &ground,
            model: Mat4::IDENTITY,
            material: PbrMaterial::dielectric([220, 220, 220], 0.9),
            casts_shadow: false,
        },
        PbrObject {
            mesh: &box_mesh,
            model: Mat4::IDENTITY,
            material: PbrMaterial::dielectric([40, 40, 50], 0.6),
            casts_shadow: true,
        },
    ];
    let mut image = ImageLight::constant([0.02, 0.02, 0.025]);
    image.hemisphere = Hemisphere { up: Vec3::new(0.0, 1.0, 0.0), sky: [0.05, 0.05, 0.06], ground: [0.02, 0.02, 0.02] };
    let scene = PbrScene {
        objects: &objects,
        light: PbrLight { to_light: Vec3::new(0.0, 1.0, 0.45), color: [5.0, 5.0, 4.8] },
        shadow: Some(ShadowSettings::new(96, Vec3::new(0.0, 0.5, 0.0), 3.0)),
        pcf_radius,
        image,
        background_srgb: 0x0020_2030,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let mut fb = Framebuffer::new(80, 60).unwrap();
    Renderer::new().render_pbr(&mut fb, &shadow_camera(), &scene).unwrap();
    fb
}

fn push_box(mesh: &mut Mesh) {
    let faces: [([f32; 3], [f32; 3]); 6] = [
        ([0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.0, -1.0, 0.0], [0.0, -1.0, 0.0]),
        ([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
        ([-1.0, 0.0, 0.0], [-1.0, 0.0, 0.0]),
        ([0.0, 0.0, 1.0], [0.0, 0.0, 1.0]),
        ([0.0, 0.0, -1.0], [0.0, 0.0, -1.0]),
    ];
    for (n, c) in faces {
        let normal = Vec3::new(n[0], n[1], n[2]);
        let centre = Vec3::new(c[0] * 0.5, c[1] * 0.5 + 0.5, c[2] * 0.5);
        let (u, v) = if n[1].abs() > 0.5 {
            (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0))
        } else if n[0].abs() > 0.5 {
            (Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0))
        } else {
            (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0))
        };
        let base = mesh.positions.len() as u32;
        for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            mesh.positions.push(centre + u * (su * 0.5) + v * (sv * 0.5));
            mesh.normals.push(normal);
        }
        // Keep the winding that faces along the normal (u × v may oppose it; flip if so).
        if u.cross(v).dot(normal) > 0.0 {
            mesh.triangles.push([base, base + 1, base + 2]);
            mesh.triangles.push([base, base + 2, base + 3]);
        } else {
            mesh.triangles.push([base, base + 2, base + 1]);
            mesh.triangles.push([base, base + 3, base + 2]);
        }
    }
}

