//! HDR, bloom, tone mapping and TAA. These are opt-in. `Renderer::render` is not called.
//! Expected curves are written out in f64 from the formulas, not by widening the f32 result.

use render::color::{self, ToneMap};
use render::{
    bloom, bloom_extract, diff_srgb, gaussian_kernel, gaussian_radius, halton, jitter_halton,
    previous_sample, resolve_display, tonemap_aces_fitted, tonemap_reinhard, unproject_world,
    AntiAlias, Bloom, Camera, Framebuffer, HdrImage, ImageLight, Mat4, Mesh, PbrLight, PbrMaterial,
    PbrObject, PbrScene, PostError, Renderer, ShadowSettings, TaaResolver, Vec3,
};

fn cam(aspect: f32) -> Camera {
    Camera {
        position: Vec3::new(0.0, 0.0, 0.0),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 50f32.to_radians(),
        aspect,
        near: 0.05,
        far: 40.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    }
}

fn triangle_mesh() -> Mesh {
    let mut mesh = Mesh::default();
    mesh.positions = vec![
        Vec3::new(-0.8, -0.8, -2.0),
        Vec3::new(0.8, -0.8, -2.0),
        Vec3::new(-0.8, 0.8, -2.0),
    ];
    mesh.normals = vec![Vec3::new(0.0, 0.0, 1.0); 3];
    mesh.triangles = vec![[0, 1, 2]];
    mesh
}

fn emissive_material(color: [f32; 3]) -> PbrMaterial {
    let mut material = PbrMaterial::dielectric([0, 0, 0], 1.0);
    material.emissive = color;
    material
}

fn dark_image() -> ImageLight {
    let mut image = ImageLight::constant([0.0, 0.0, 0.0]);
    image.intensity = 0.0;
    image
}

fn reinhard_f64(c: [f64; 3]) -> [f64; 3] {
    let mut o = [0.0; 3];
    for k in 0..3 {
        let x = if c[k].is_finite() && c[k] > 0.0 {
            c[k]
        } else {
            0.0
        };
        o[k] = x / (1.0 + x);
    }
    o
}

fn aces_f64(c: [f64; 3]) -> [f64; 3] {
    const A: f64 = 2.51;
    const B: f64 = 0.03;
    const C: f64 = 2.43;
    const D: f64 = 0.59;
    const E: f64 = 0.14;
    let mut o = [0.0; 3];
    for k in 0..3 {
        let x = if c[k].is_finite() && c[k] > 0.0 {
            c[k]
        } else {
            0.0
        };
        let y = (x * (A * x + B)) / (x * (C * x + D) + E);
        o[k] = y.clamp(0.0, 1.0);
    }
    o
}

fn extract_f64(color: [f64; 3], threshold: f64, knee: f64) -> [f64; 3] {
    let color = [
        if color[0].is_finite() {
            color[0].max(0.0)
        } else {
            0.0
        },
        if color[1].is_finite() {
            color[1].max(0.0)
        } else {
            0.0
        },
        if color[2].is_finite() {
            color[2].max(0.0)
        } else {
            0.0
        },
    ];
    let brightness = 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2];
    if !(brightness > 0.0) {
        return [0.0; 3];
    }
    let contribution = if knee == 0.0 {
        (brightness - threshold).max(0.0) / brightness
    } else {
        let soft = (brightness - threshold + knee).clamp(0.0, 2.0 * knee);
        let rq = (soft * soft) / (4.0 * knee + 1.0e-5);
        rq.max(brightness - threshold).max(0.0) / brightness.max(1.0e-5)
    };
    [
        color[0] * contribution,
        color[1] * contribution,
        color[2] * contribution,
    ]
}

fn close(got: f32, expect: f64) {
    let scale = expect.abs().max(1.0);
    let err = (got as f64 - expect).abs() / scale;
    assert!(err < 1.0e-5, "{got} vs {expect} (rel {err})");
}

#[test]
fn reinhard_and_aces_match_the_f64_formulas() {
    let samples = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.2, 0.5, 1.4],
        [8.0, 0.25, 0.01],
        [1.0e6, 1.0e-4, -3.0],
    ];
    for s in samples {
        let r = tonemap_reinhard(s);
        let expect = reinhard_f64([s[0] as f64, s[1] as f64, s[2] as f64]);
        for k in 0..3 {
            close(r[k], expect[k]);
        }
        let a = tonemap_aces_fitted(s);
        let expect = aces_f64([s[0] as f64, s[1] as f64, s[2] as f64]);
        for k in 0..3 {
            close(a[k], expect[k]);
            assert!((0.0..=1.0).contains(&a[k]), "ACES left 0..=1: {a:?}");
        }
    }
    assert_eq!(tonemap_reinhard([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
    let half = tonemap_reinhard([1.0, 1.0, 1.0]);
    assert!((half[0] - 0.5).abs() < 1.0e-6, "{half:?}");
    let bright = tonemap_reinhard([1.0e6, 0.0, 0.0]);
    assert!(
        bright[0] > 0.999 && bright[0] < 1.0,
        "a huge channel approaches 1, got {}",
        bright[0]
    );
    let lo = tonemap_reinhard([0.5, 0.2, 0.1]);
    let hi = tonemap_reinhard([0.8, 0.4, 0.3]);
    for k in 0..3 {
        assert!(hi[k] > lo[k], "Reinhard should rise with the channel");
    }
    let a0 = tonemap_aces_fitted([0.0, f32::NAN, -1.0]);
    assert_eq!(a0, [0.0, 0.0, 0.0]);
}

#[test]
fn khronos_resolve_matches_encode_srgb_and_keeps_the_background_byte() {
    let mut hdr = HdrImage::new(2, 1).unwrap();
    hdr.radiance[0] = [2.5, 0.2, 0.0];
    hdr.covered[0] = true;
    hdr.depth[0] = 0.2;
    let bg = 0x0011_2233;
    let fb = resolve_display(&hdr, 0.7, ToneMap::KhronosNeutral, bg).unwrap();
    assert_eq!(fb.pixels()[0], color::encode_srgb([2.5, 0.2, 0.0], 0.7));
    assert_eq!(
        fb.pixels()[1],
        0x0011_2233,
        "an uncovered pixel is the background byte, not tone-mapped black"
    );
    let err = resolve_display(&hdr, -1.0, ToneMap::Reinhard, bg).unwrap_err();
    assert!(matches!(err, PostError::BadParameter(_)), "{err}");
}

#[test]
fn reinhard_exposure_brightens_a_mid_value_and_zero_exposure_is_black() {
    let mut hdr = HdrImage::new(1, 1).unwrap();
    hdr.radiance[0] = [0.25, 0.25, 0.25];
    hdr.covered[0] = true;
    hdr.depth[0] = 0.3;
    let dim = resolve_display(&hdr, 1.0, ToneMap::Reinhard, 0x00FF_00FF).unwrap();
    let bright = resolve_display(&hdr, 2.0, ToneMap::Reinhard, 0x00FF_00FF).unwrap();
    let off = resolve_display(&hdr, 0.0, ToneMap::Reinhard, 0x00FF_00FF).unwrap();
    let ch = |p: u32| (p >> 16) & 255;
    assert!(
        ch(bright.pixels()[0]) > ch(dim.pixels()[0]),
        "exposure 2 should be brighter than exposure 1"
    );
    assert_eq!(
        off.pixels()[0],
        0,
        "exposure 0 tone-maps covered radiance to black"
    );
    // Doubling exposure is the same picture as doubling the radiance.
    hdr.radiance[0] = [0.5, 0.5, 0.5];
    let doubled = resolve_display(&hdr, 1.0, ToneMap::Reinhard, 0).unwrap();
    assert_eq!(doubled.pixels()[0], bright.pixels()[0]);
}

#[test]
fn bloom_extract_matches_the_f64_knee() {
    let cases = [
        ([1.2_f32, 0.4, 0.1], 0.3_f32, 0.0_f32),
        ([1.2, 0.4, 0.1], 0.3, 0.15),
        ([0.2, 0.2, 0.2], 1.0, 0.0),
        ([0.9, 0.9, 0.9], 1.0, 0.25),
    ];
    for (color, threshold, knee) in cases {
        let got = bloom_extract(color, threshold, knee);
        let expect = extract_f64(
            [color[0] as f64, color[1] as f64, color[2] as f64],
            threshold as f64,
            knee as f64,
        );
        for k in 0..3 {
            close(got[k], expect[k]);
        }
    }
    let hard = bloom_extract([0.9, 0.9, 0.9], 1.0, 0.0);
    assert_eq!(
        hard,
        [0.0, 0.0, 0.0],
        "below the threshold with no knee, nothing is extracted"
    );
    let soft = bloom_extract([0.9, 0.9, 0.9], 1.0, 0.25);
    assert!(
        soft[0] > 0.0,
        "the knee lets a shoulder through, got {soft:?}"
    );
}

#[test]
fn bloom_of_an_impulse_matches_a_hand_worked_gaussian() {
    let n = 9;
    let mut src = HdrImage::new(n, n).unwrap();
    let center = 4;
    src.radiance[center * n + center] = [4.0, 0.0, 0.0];
    src.covered[center * n + center] = true;
    let sigma = 1.0_f32;
    let settings = Bloom {
        threshold: 0.0,
        knee: 0.0,
        sigma,
        intensity: 1.0,
    };
    let out = bloom(&src, settings).unwrap();
    let radius = gaussian_radius(sigma);
    assert_eq!(radius, 3);
    let library_kernel = gaussian_kernel(sigma, radius);
    assert_eq!(library_kernel.len(), (radius * 2 + 1) as usize);
    // Independent f64 kernel, then the separable product.
    let mut w = Vec::new();
    let mut sum = 0.0_f64;
    for i in -radius..=radius {
        let x = i as f64 / sigma as f64;
        let g = (-0.5 * x * x).exp();
        w.push(g);
        sum += g;
    }
    for g in &mut w {
        *g /= sum;
    }
    for y in 0..n {
        for x in 0..n {
            let dx = x as i32 - center as i32;
            let dy = y as i32 - center as i32;
            let expect = if dx.abs() <= radius && dy.abs() <= radius {
                4.0 * w[(dx + radius) as usize] * w[(dy + radius) as usize]
            } else {
                0.0
            };
            let got = out.radiance[y * n + x][0] as f64;
            // The center also holds the original 4, because bloom is added back.
            let expect_pix = expect + if x == center && y == center { 4.0 } else { 0.0 };
            let err = (got - expect_pix).abs();
            assert!(err < 2.0e-4, "pixel {x},{y}: got {got} expect {expect_pix}");
            assert_eq!(out.radiance[y * n + x][1], 0.0);
            assert_eq!(out.radiance[y * n + x][2], 0.0);
        }
    }
    // Symmetry of a centered impulse.
    assert_eq!(
        out.radiance[center * n + center - 1][0],
        out.radiance[center * n + center + 1][0]
    );
    assert_eq!(
        out.radiance[(center - 1) * n + center][0],
        out.radiance[(center + 1) * n + center][0]
    );
    // A pixel the kernel cannot reach stays 0 and uncovered.
    assert_eq!(out.radiance[0], [0.0, 0.0, 0.0]);
    assert!(!out.covered[0]);
    // The neighbor is newly covered because the glow landed on empty space.
    assert!(out.covered[center * n + center - 1]);
    assert!(out.radiance[center * n + center - 1][0] > 0.1);
}

#[test]
fn bloom_leaves_a_dark_image_and_a_zero_intensity_unchanged() {
    let mut src = HdrImage::new(3, 2).unwrap();
    src.radiance[0] = [0.2, 0.05, 0.0];
    src.covered[0] = true;
    src.radiance[4] = [f32::NAN, 1.0, 0.0];
    let dark = Bloom {
        threshold: 1.0,
        knee: 0.0,
        sigma: 1.0,
        intensity: 1.0,
    };
    let out = bloom(&src, dark).unwrap();
    let bits = |img: &HdrImage| {
        img.radiance
            .iter()
            .map(|p| p.map(f32::to_bits))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        bits(&out),
        bits(&src),
        "nothing reaches the threshold, so the buffer is copied, NaN included"
    );
    assert_eq!(out.covered, src.covered);
    let off = Bloom {
        threshold: 0.0,
        knee: 0.0,
        sigma: 1.0,
        intensity: 0.0,
    };
    let same = bloom(&src, off).unwrap();
    assert_eq!(
        bits(&same),
        bits(&src),
        "intensity 0 is a bitwise clone, NaN included"
    );
    let on = Bloom {
        threshold: 0.0,
        knee: 0.0,
        sigma: 0.5,
        intensity: 1.0,
    };
    let cleaned = bloom(&src, on).unwrap();
    assert!(
        cleaned
            .radiance
            .iter()
            .all(|p| p.iter().all(|c| c.is_finite())),
        "a real bloom replaces non-finite radiance with 0"
    );
    let mut zeroed = src.clone();
    zeroed.radiance[4] = [0.0, 0.0, 0.0];
    let from_zero = bloom(&zeroed, on).unwrap();
    for (i, (a, b)) in cleaned
        .radiance
        .iter()
        .zip(from_zero.radiance.iter())
        .enumerate()
    {
        for k in 0..3 {
            assert!(
                (a[k] - b[k]).abs() < 1.0e-6,
                "pixel {i} channel {k}: NaN input {a:?} vs zero input {b:?}"
            );
        }
    }
    let bad = bloom(
        &src,
        Bloom {
            threshold: 0.0,
            knee: 0.0,
            sigma: 8.0,
            intensity: 1.0,
        },
    )
    .unwrap_err();
    assert!(matches!(bad, PostError::BadParameter(_)), "{bad}");
}

#[test]
fn a_soft_knee_adds_light_a_hard_cut_does_not() {
    let mut src = HdrImage::new(1, 1).unwrap();
    src.radiance[0] = [0.9, 0.9, 0.9];
    src.covered[0] = true;
    let hard = bloom(
        &src,
        Bloom {
            threshold: 1.0,
            knee: 0.0,
            sigma: 0.5,
            intensity: 1.0,
        },
    )
    .unwrap();
    let soft = bloom(
        &src,
        Bloom {
            threshold: 1.0,
            knee: 0.25,
            sigma: 0.5,
            intensity: 1.0,
        },
    )
    .unwrap();
    assert_eq!(hard.radiance[0], src.radiance[0]);
    let hard_sum: f32 = hard.radiance[0].iter().sum();
    let soft_sum: f32 = soft.radiance[0].iter().sum();
    assert!(
        soft_sum > hard_sum + 0.01,
        "soft {soft_sum} hard {hard_sum}"
    );
}

#[test]
fn hdr_keeps_radiance_above_one_and_matches_render_pbr() {
    let mesh = triangle_mesh();
    let material = emissive_material([8.0, 1.0, 0.25]);
    let image = dark_image();
    let light = PbrLight {
        to_light: Vec3::new(0.0, 0.0, 1.0),
        color: [0.0, 0.0, 0.0],
    };
    let objects = [PbrObject {
        mesh: &mesh,
        model: Mat4::IDENTITY,
        material,
        casts_shadow: false,
    }];
    let scene = PbrScene {
        objects: &objects,
        light,
        shadow: None,
        pcf_radius: 0,
        image,
        background_srgb: 0x0020_2430,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let camera = cam(1.0);
    let mut renderer = Renderer::new();
    let hdr = renderer
        .render_pbr_hdr(32, 32, &camera, &scene, [0.0, 0.0])
        .unwrap();
    let mut covered = 0;
    let mut uncovered = 0;
    for i in 0..hdr.pixel_count() {
        if hdr.covered[i] {
            covered += 1;
            for k in 0..3 {
                assert!(
                    (hdr.radiance[i][k] - [8.0, 1.0, 0.25][k]).abs() < 1.0e-5,
                    "covered radiance {:?}",
                    hdr.radiance[i]
                );
            }
            assert!(hdr.depth[i].is_finite());
        } else {
            uncovered += 1;
            assert_eq!(hdr.radiance[i], [0.0, 0.0, 0.0]);
            assert!(hdr.depth[i].is_infinite());
        }
    }
    println!("emissive triangle covered {covered} uncovered {uncovered}");
    assert!(
        covered > 50,
        "the triangle should cover part of the 32x32 frame"
    );
    assert!(uncovered > 50, "the background should still be visible");
    let display = resolve_display(
        &hdr,
        scene.exposure,
        ToneMap::KhronosNeutral,
        scene.background_srgb,
    )
    .unwrap();
    let mut fb = Framebuffer::new(32, 32).unwrap();
    renderer.render_pbr(&mut fb, &camera, &scene).unwrap();
    assert_eq!(
        display.pixels(),
        fb.pixels(),
        "Khronos resolve of the HDR buffer must match render_pbr"
    );
    // A second render_pbr after the HDR call still matches a fresh renderer.
    let mut fresh = Framebuffer::new(32, 32).unwrap();
    Renderer::new()
        .render_pbr(&mut fresh, &camera, &scene)
        .unwrap();
    assert_eq!(fb.pixels(), fresh.pixels());
}

#[test]
fn hdr_with_a_shadow_matches_render_pbr_byte_for_byte() {
    let sphere = render::uv_sphere_mesh(4, 6).unwrap();
    let ground = render::ground_plane_mesh(3.0);
    let image = dark_image();
    let light = PbrLight {
        to_light: Vec3::new(0.4, 1.0, 0.2),
        color: [5.0, 4.5, 4.0],
    };
    let objects = [
        PbrObject {
            mesh: &sphere,
            model: Mat4::translation(Vec3::new(0.0, 0.6, 0.0)),
            material: PbrMaterial::dielectric([180, 40, 40], 0.6),
            casts_shadow: true,
        },
        PbrObject {
            mesh: &ground,
            model: Mat4::IDENTITY,
            material: PbrMaterial::dielectric([200, 200, 200], 0.9),
            casts_shadow: true,
        },
    ];
    let scene = PbrScene {
        objects: &objects,
        light,
        shadow: Some(ShadowSettings::new(48, Vec3::new(0.0, 0.3, 0.0), 4.0)),
        pcf_radius: 1,
        image,
        background_srgb: 0x0000_0000,
        exposure: 1.1,
        aa: AntiAlias::None,
    };
    let camera = Camera {
        position: Vec3::new(0.0, 1.4, 3.2),
        yaw: 0.0,
        pitch: -0.25,
        fov_y: 45f32.to_radians(),
        aspect: 1.0,
        near: 0.05,
        far: 30.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };
    let mut renderer = Renderer::new();
    let hdr = renderer
        .render_pbr_hdr(24, 24, &camera, &scene, [0.0, 0.0])
        .unwrap();
    let display = resolve_display(
        &hdr,
        scene.exposure,
        ToneMap::KhronosNeutral,
        scene.background_srgb,
    )
    .unwrap();
    let mut fb = Framebuffer::new(24, 24).unwrap();
    renderer.render_pbr(&mut fb, &camera, &scene).unwrap();
    assert_eq!(display.pixels(), fb.pixels());
    let covered = hdr.covered.iter().filter(|c| **c).count();
    assert!(
        covered > 20,
        "the sphere and ground should land somewhere, covered {covered}"
    );
    let err = renderer
        .render_pbr_hdr(
            24,
            24,
            &camera,
            &PbrScene {
                aa: AntiAlias::Ssaa2,
                image: scene.image.clone(),
                ..scene
            },
            [0.0, 0.0],
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("one sample"), "{msg}");
    let err = Renderer::new()
        .render_pbr_hdr(24, 24, &camera, &scene, [1.0, 0.0])
        .unwrap_err();
    assert!(err.to_string().contains("jitter"), "{err}");
}

#[test]
fn halton_jitter_matches_the_radical_inverse() {
    assert!((halton(1, 2) - 0.5).abs() < 1.0e-6);
    assert!((halton(2, 2) - 0.25).abs() < 1.0e-6);
    assert!((halton(3, 2) - 0.75).abs() < 1.0e-6);
    assert!((halton(1, 3) - 1.0 / 3.0).abs() < 1.0e-6);
    assert!((halton(2, 3) - 2.0 / 3.0).abs() < 1.0e-6);
    assert!((halton(3, 3) - 1.0 / 9.0).abs() < 1.0e-6);
    let j0 = jitter_halton(0);
    assert!(
        j0[0].abs() < 1.0e-6,
        "frame 0 x is halton(1, 2) - 0.5 = 0, got {}",
        j0[0]
    );
    assert!(
        (j0[1] - (1.0 / 3.0 - 0.5)).abs() < 1.0e-6,
        "frame 0 y got {}",
        j0[1]
    );
    let mut seen = Vec::new();
    for frame in 0..16 {
        let j = jitter_halton(frame);
        assert!(
            j[0] > -0.5 && j[0] < 0.5 && j[1] > -0.5 && j[1] < 0.5,
            "frame {frame} jitter {j:?}"
        );
        assert!(
            seen.iter()
                .all(|p: &[f32; 2]| (p[0] - j[0]).abs() > 1.0e-5 || (p[1] - j[1]).abs() > 1.0e-5),
            "duplicate {j:?}"
        );
        seen.push(j);
    }
}

fn screen_of(cam: &Camera, world: Vec3, width: usize, height: usize) -> (f32, f32, f32) {
    let clip = cam.view_proj().transform_point(world);
    let inv_w = 1.0 / clip[3];
    let sx = (clip[0] * inv_w * 0.5 + 0.5) * width as f32;
    let sy = (0.5 - clip[1] * inv_w * 0.5) * height as f32;
    (sx, sy, clip[2] * inv_w)
}

#[test]
fn unproject_inverts_the_camera_matrix_and_reprojects_a_moved_camera() {
    let width = 64;
    let height = 48;
    let camera = cam(width as f32 / height as f32);
    let world = Vec3::new(0.3, -0.2, -4.0);
    let (sx, sy, ndc_z) = screen_of(&camera, world, width, height);
    let pixel = [sx - 0.5, sy - 0.5];
    let back = unproject_world(pixel, ndc_z, width, height, &camera, [0.0, 0.0]).unwrap();
    for (got, expect) in [(back.x, world.x), (back.y, world.y), (back.z, world.z)] {
        assert!(
            (got - expect).abs() < 1.0e-3,
            "unproject {back:?} vs {world:?}"
        );
    }
    let jitter = [0.25, -0.1];
    let shifted = unproject_world(pixel, ndc_z, width, height, &camera, jitter).unwrap();
    let (jx, jy, _) = screen_of(&camera, shifted, width, height);
    assert!(
        (jx - (sx - jitter[0])).abs() < 1.0e-3,
        "jittered unproject screen x {jx} vs {}",
        sx - jitter[0]
    );
    assert!(
        (jy - (sy - jitter[1])).abs() < 1.0e-3,
        "jittered unproject screen y {jy} vs {}",
        sy - jitter[1]
    );

    let mut moved = camera;
    moved.position.x += 0.2;
    let (sx0, sy0, _) = screen_of(&camera, world, width, height);
    let (sx1, sy1, z1) = screen_of(&moved, world, width, height);
    assert!(
        (sx0 - sx1).abs() > 0.5,
        "the point should move by more than half a pixel, {sx0} vs {sx1}"
    );
    let prev = previous_sample(
        [sx1 - 0.5, sy1 - 0.5],
        z1,
        width,
        height,
        &moved,
        [0.0, 0.0],
        &camera,
        [0.0, 0.0],
    )
    .unwrap();
    assert!(
        (prev[0] - sx0).abs() < 1.0e-2 && (prev[1] - sy0).abs() < 1.0e-2,
        "reproject {prev:?} vs ({sx0}, {sy0})"
    );
}

fn plane(width: usize, height: usize, color: [f32; 3], depth: f32) -> HdrImage {
    let mut img = HdrImage::new(width, height).unwrap();
    for i in 0..img.pixel_count() {
        img.radiance[i] = color;
        img.covered[i] = true;
        img.depth[i] = depth;
    }
    img
}

#[test]
fn taa_blends_inside_the_neighborhood_and_rejects_a_ghost() {
    let width = 5;
    let height = 5;
    let camera = cam(1.0);
    let world = Vec3::new(0.0, 0.0, -4.0);
    let (_, _, depth) = screen_of(&camera, world, width, height);
    let flat = plane(width, height, [0.4, 0.0, 0.0], depth);
    let mut resolver = TaaResolver::new();
    let first = resolver.resolve(&flat, &camera, [0.0, 0.0], 0.9).unwrap();
    assert_eq!(
        first.radiance, flat.radiance,
        "the first frame has no history"
    );
    let again = resolver.resolve(&flat, &camera, [0.0, 0.0], 0.9).unwrap();
    assert_eq!(
        again.radiance, flat.radiance,
        "a repeated frame stays bit-identical"
    );

    let mut varied = flat.clone();
    let center = 2 * width + 2;
    varied.radiance[center] = [0.0, 0.0, 0.0];
    varied.radiance[center - width] = [1.0, 0.0, 0.0];
    let mixed = resolver.resolve(&varied, &camera, [0.0, 0.0], 0.5).unwrap();
    let got = mixed.radiance[center][0];
    println!("TAA blend at center {got}");
    assert!(
        (got - 0.2).abs() < 1.0e-3,
        "history 0.4 blended at weight 0.5 with current 0 should be 0.2, got {got}"
    );

    // A red history against a flat blue neighborhood is clamped to blue, not mixed into purple.
    resolver.reset();
    let red = plane(width, height, [4.0, 0.0, 0.0], depth);
    resolver.resolve(&red, &camera, [0.0, 0.0], 0.0).unwrap();
    let blue = plane(width, height, [0.0, 0.0, 1.0], depth);
    let clamped = resolver.resolve(&blue, &camera, [0.0, 0.0], 0.9).unwrap();
    for px in &clamped.radiance {
        assert!(px[0] < 1.0e-4, "ghost red survived the clamp: {px:?}");
        assert!(
            (px[2] - 1.0).abs() < 1.0e-4,
            "blue was pulled off the neighborhood: {px:?}"
        );
    }

    // Weight 0 keeps the current frame even when history disagrees.
    let kept = resolver.resolve(&red, &camera, [0.0, 0.0], 0.0).unwrap();
    assert_eq!(kept.radiance, red.radiance);

    // An uncovered pixel is not filled from a bright history.
    resolver.reset();
    resolver.resolve(&red, &camera, [0.0, 0.0], 0.0).unwrap();
    let mut hole = blue.clone();
    hole.covered[center] = false;
    hole.radiance[center] = [0.0, 0.0, 0.0];
    hole.depth[center] = f32::INFINITY;
    let cleared = resolver.resolve(&hole, &camera, [0.0, 0.0], 1.0).unwrap();
    assert!(!cleared.covered[center]);
    assert_eq!(cleared.radiance[center], [0.0, 0.0, 0.0]);

    let err = TaaResolver::new()
        .resolve(&flat, &camera, [0.0, 0.0], 1.5)
        .unwrap_err();
    assert!(matches!(err, PostError::BadParameter(_)), "{err}");
}

#[test]
fn jitter_moves_the_raster_and_taa_is_closer_to_the_jitter_average() {
    let mesh = triangle_mesh();
    let material = emissive_material([1.0, 0.0, 0.0]);
    let image = dark_image();
    let light = PbrLight {
        to_light: Vec3::new(0.0, 0.0, 1.0),
        color: [0.0, 0.0, 0.0],
    };
    let objects = [PbrObject {
        mesh: &mesh,
        model: Mat4::IDENTITY,
        material,
        casts_shadow: false,
    }];
    let scene = PbrScene {
        objects: &objects,
        light,
        shadow: None,
        pcf_radius: 0,
        image,
        background_srgb: 0,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let camera = cam(1.0);
    let mut renderer = Renderer::new();
    let still = renderer
        .render_pbr_hdr(32, 32, &camera, &scene, [0.0, 0.0])
        .unwrap();
    let shifted = renderer
        .render_pbr_hdr(32, 32, &camera, &scene, [0.45, -0.4])
        .unwrap();
    let moved = still
        .covered
        .iter()
        .zip(shifted.covered.iter())
        .filter(|(a, b)| a != b)
        .count();
    println!("pixels whose coverage changed under a 0.45 px jitter: {moved}");
    assert!(
        moved > 0,
        "sub-pixel jitter should change which pixels the edge covers"
    );

    let frames = 12u32;
    let mut sum = vec![0.0_f64; still.pixel_count()];
    let mut raws: Vec<HdrImage> = Vec::new();
    for frame in 0..frames {
        let jitter = jitter_halton(frame);
        let hdr = renderer
            .render_pbr_hdr(32, 32, &camera, &scene, jitter)
            .unwrap();
        for (i, px) in hdr.radiance.iter().enumerate() {
            sum[i] += px[0] as f64;
        }
        raws.push(hdr);
    }
    for s in &mut sum {
        *s /= frames as f64;
    }
    let mut resolver = TaaResolver::new();
    let mut last_taa = None;
    for frame in 0..frames {
        let resolved = resolver
            .resolve(&raws[frame as usize], &camera, jitter_halton(frame), 0.85)
            .unwrap();
        last_taa = Some(resolved);
    }
    let taa = last_taa.unwrap();
    let mut raw_err = 0.0_f64;
    let mut taa_err = 0.0_f64;
    let mut n = 0.0_f64;
    for i in 0..sum.len() {
        let mut lo = f32::MAX;
        let mut hi = f32::MIN;
        for frame in &raws {
            lo = lo.min(frame.radiance[i][0]);
            hi = hi.max(frame.radiance[i][0]);
        }
        if hi - lo < 0.5 {
            continue;
        }
        n += 1.0;
        raw_err += (raws.last().unwrap().radiance[i][0] as f64 - sum[i]).abs();
        taa_err += (taa.radiance[i][0] as f64 - sum[i]).abs();
    }
    println!("edge pixels {n}: raw mean abs error {raw_err} TAA {taa_err}");
    assert!(n > 5.0, "the diagonal should flicker across several pixels");
    assert!(
        taa_err < raw_err * 0.75,
        "TAA error {taa_err} should be under 0.75 of the raw frame's error {raw_err}"
    );
}

#[test]
fn image_diff_sees_a_flat_shift_and_a_single_pixel() {
    let n = 64;
    let a = vec![0x0010_2030u32; n * n];
    let same = diff_srgb(&a, &a, n, n).unwrap();
    assert_eq!(same.mean, 0.0);
    assert_eq!(same.p99, 0.0);
    assert_eq!(same.max, 0);
    let mut b = a.clone();
    for p in &mut b {
        *p = 0x0013_2030; // red +3
    }
    let shift = diff_srgb(&a, &b, n, n).unwrap();
    assert!((shift.channel_mean[0] - 3.0).abs() < 1.0e-9, "{shift:?}");
    assert_eq!(shift.channel_mean[1], 0.0);
    assert_eq!(shift.channel_mean[2], 0.0);
    assert!((shift.mean - 3.0).abs() < 1.0e-9);
    assert_eq!(shift.p99, 3.0);
    assert_eq!(shift.max, 3);
    let zeros = vec![0u32; n * n];
    let mut spike = zeros.clone();
    spike[0] = 0x00FF_0000;
    let spiked = diff_srgb(&zeros, &spike, n, n).unwrap();
    assert_eq!(spiked.max, 255);
    assert!(
        spiked.mean < 0.1,
        "one channel of one pixel in 64x64 must not move the mean to {}",
        spiked.mean
    );
    assert!(spiked.mean > 0.0);
    assert_eq!(
        spiked.p99, 0.0,
        "a single outlier is above the 99th percentile"
    );
}

#[test]
fn taa_resolve_returns_too_large_when_the_pixel_count_overflows() {
    let hdr = HdrImage {
        width: usize::MAX,
        height: 2,
        radiance: Vec::new(),
        covered: Vec::new(),
        depth: Vec::new(),
    };
    assert!(
        matches!(hdr.checked_pixel_count(), Err(PostError::TooLarge { .. })),
        "checked count must refuse the overflow"
    );
    assert_eq!(
        hdr.pixel_count(),
        0,
        "the unchecked-looking count must not panic"
    );
    let err = TaaResolver::new()
        .resolve(&hdr, &cam(1.0), [0.0, 0.0], 0.0)
        .unwrap_err();
    assert!(
        matches!(
            err,
            PostError::TooLarge {
                width: usize::MAX,
                height: 2
            }
        ),
        "{err}"
    );
    // A size that fits still reports the product. This is what the other tests loop over.
    let small = HdrImage::new(3, 5).unwrap();
    assert_eq!(small.pixel_count(), 15);
}

#[test]
fn gaussian_helpers_stay_finite_outside_the_bloom_range() {
    // In range: the same integers bloom has always used, and the same 7 weights at sigma 1.
    assert_eq!(gaussian_radius(0.25), 1);
    assert_eq!(gaussian_radius(1.0), 3);
    assert_eq!(gaussian_radius(4.0), 12);
    let weights = gaussian_kernel(1.0, 3);
    assert_eq!(weights.len(), 7);
    let mut sum = 0.0f64;
    let mut expect = Vec::new();
    for i in -3..=3 {
        let x = i as f64;
        let g = (-0.5 * x * x).exp();
        expect.push(g);
        sum += g;
    }
    for (got, e) in weights.iter().zip(expect) {
        let rel = (*got as f64 - e / sum).abs() / (e / sum);
        assert!(rel < 1.0e-6, "in-range weight {got} vs {}", e / sum);
    }
    // Outside the range: no panic, no NaN, no i32::MAX radius.
    assert_eq!(gaussian_radius(0.0), 0);
    assert_eq!(gaussian_radius(-2.0), 0);
    assert_eq!(gaussian_radius(f32::NAN), 0);
    let huge = gaussian_radius(1.0e20);
    assert!(huge > 0 && huge <= 64, "huge sigma radius {huge}");
    assert!(gaussian_radius(f32::INFINITY) <= 64);
    let capped = gaussian_kernel(1.0e20, i32::MAX);
    assert_eq!(capped.len(), 64 * 2 + 1);
    assert!(capped.iter().all(|w| w.is_finite() && *w >= 0.0));
    assert!((capped.iter().sum::<f32>() - 1.0).abs() < 1.0e-5);
    let degenerate = gaussian_kernel(0.0, 0);
    assert_eq!(degenerate, vec![1.0]);
    assert_eq!(gaussian_kernel(f32::NAN, 3), vec![1.0]);
    assert_eq!(gaussian_kernel(1.0, -5), vec![1.0]);
    assert_eq!(gaussian_kernel(1.0, i32::MIN), vec![1.0]);
}
