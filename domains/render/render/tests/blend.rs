//! `Coverage::Blend`: true alpha blending on the software renderer, the `wgpu` renderer and the glTF
//! loader. The software checks are exact: a blended pixel is rebuilt from the same `shade` results the
//! renderer used (each layer drawn alone as an opaque surface) with the same source-over arithmetic.

use render::{
    AntiAlias, Camera, Coverage, Framebuffer, GpuPbrRenderer, HdrImage, ImageLight, Mat4, Mesh,
    PbrLight, PbrMaterial, PbrObject, PbrScene, Renderer, Vec3, diff_srgb, load_gltf,
    load_gltf_with_blending,
};

const W: usize = 48;
const H: usize = 48;
const BG: u32 = 0x0018_202C;

/// A camera-facing quad in the plane `z`, half extent `half`, with per-vertex normals.
fn quad(half: f32, z: f32) -> Mesh {
    let mut m = Mesh::default();
    m.positions = vec![
        Vec3::new(-half, -half, z),
        Vec3::new(half, -half, z),
        Vec3::new(half, half, z),
        Vec3::new(-half, half, z),
    ];
    m.normals = vec![Vec3::new(0.0, 0.0, 1.0); 4];
    m.uvs = vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    m.triangles = vec![[0, 1, 2], [0, 2, 3]];
    m
}

fn camera() -> Camera {
    Camera {
        position: Vec3::new(0.0, 0.0, 3.0),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 40f32.to_radians(),
        aspect: W as f32 / H as f32,
        near: 0.1,
        far: 50.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    }
}

fn mat(srgb: [u8; 3], roughness: f32, alpha: f32, coverage: Coverage) -> PbrMaterial {
    let mut m = PbrMaterial::dielectric(srgb, roughness);
    m.alpha = alpha;
    m.coverage = coverage;
    m
}

fn obj<'a>(mesh: &'a Mesh, material: PbrMaterial) -> PbrObject<'a> {
    PbrObject {
        mesh,
        model: Mat4::IDENTITY,
        material,
        casts_shadow: true,
    }
}

fn scene<'a>(objects: &'a [PbrObject<'a>], aa: AntiAlias) -> PbrScene<'a> {
    PbrScene {
        objects,
        light: PbrLight {
            to_light: Vec3::new(0.3, 0.6, 0.8).normalize_recip(),
            color: [3.0, 2.9, 2.7],
        },
        shadow: None,
        pcf_radius: 0,
        image: ImageLight::procedural(),
        background_srgb: BG,
        exposure: 1.0,
        aa,
    }
}

fn hdr(objects: &[PbrObject]) -> HdrImage {
    Renderer::new()
        .render_pbr_hdr(
            W,
            H,
            &camera(),
            &scene(objects, AntiAlias::None),
            [0.0, 0.0],
        )
        .expect("render_pbr_hdr")
}

fn ldr(objects: &[PbrObject], aa: AntiAlias) -> Framebuffer {
    let mut fb = Framebuffer::new(W, H).unwrap();
    Renderer::new()
        .render_pbr(&mut fb, &camera(), &scene(objects, aa))
        .expect("render_pbr");
    fb
}

fn over(src: [f32; 3], a: f32, dst: [f32; 3]) -> [f32; 3] {
    let keep = 1.0 - a;
    [
        src[0] * a + dst[0] * keep,
        src[1] * a + dst[1] * keep,
        src[2] * a + dst[2] * keep,
    ]
}

const CENTER: usize = (H / 2) * W + W / 2;

struct Planes {
    back: Mesh,
    mid: Mesh,
    front: Mesh,
}

fn planes() -> Planes {
    Planes {
        back: quad(3.0, -1.0),
        mid: quad(0.6, 0.0),
        front: quad(0.4, 0.5),
    }
}

fn backdrop() -> PbrMaterial {
    mat([40, 160, 70], 0.6, 1.0, Coverage::Opaque)
}

#[test]
fn stacked_planes_composite_exact_source_over_in_linear_radiance() {
    let p = planes();
    let (a1, a2) = (0.35f32, 0.6f32);
    let m1 = mat([220, 40, 30], 0.4, a1, Coverage::Blend);
    let m2 = mat([30, 60, 230], 0.3, a2, Coverage::Blend);
    let as_opaque = |m: &PbrMaterial| {
        let mut m = m.clone();
        m.coverage = Coverage::Opaque;
        m
    };

    let lb = hdr(&[obj(&p.back, backdrop())]);
    let l1 = hdr(&[obj(&p.back, backdrop()), obj(&p.mid, as_opaque(&m1))]);
    let l2 = hdr(&[obj(&p.back, backdrop()), obj(&p.front, as_opaque(&m2))]);
    // Front plane listed first: a renderer that drew in scene order would get this wrong.
    let blended = hdr(&[
        obj(&p.front, m2.clone()),
        obj(&p.back, backdrop()),
        obj(&p.mid, m1.clone()),
    ]);

    let expect = over(
        l2.radiance[CENTER],
        a2,
        over(l1.radiance[CENTER], a1, lb.radiance[CENTER]),
    );
    assert_eq!(
        blended.radiance[CENTER], expect,
        "exact src-over of the stacked planes"
    );
    assert!(blended.covered[CENTER]);

    // Everywhere the two planes and the backdrop overlap, the composite is exact.
    let mut checked = 0;
    for i in 0..W * H {
        let both = l1.depth[i] < lb.depth[i] && l2.depth[i] < lb.depth[i];
        if both {
            let e = over(l2.radiance[i], a2, over(l1.radiance[i], a1, lb.radiance[i]));
            assert_eq!(blended.radiance[i], e, "pixel {i}");
            checked += 1;
        }
    }
    assert!(checked > 50, "the overlap covers {checked} pixels");

    // Depth: the blended planes write none, so the backdrop's depth survives everywhere.
    assert_eq!(
        blended.depth, lb.depth,
        "blended surfaces must not write depth"
    );
}

#[test]
fn back_to_front_order_does_not_depend_on_scene_order() {
    let p = planes();
    let m1 = mat([220, 40, 30], 0.4, 0.5, Coverage::Blend);
    let m2 = mat([30, 60, 230], 0.3, 0.45, Coverage::Blend);
    let a = hdr(&[
        obj(&p.back, backdrop()),
        obj(&p.mid, m1.clone()),
        obj(&p.front, m2.clone()),
    ]);
    let b = hdr(&[
        obj(&p.front, m2.clone()),
        obj(&p.mid, m1.clone()),
        obj(&p.back, backdrop()),
    ]);
    assert_eq!(a.radiance, b.radiance);
    assert_eq!(a.covered, b.covered);
    assert_eq!(a.depth, b.depth);
    let fa = ldr(
        &[
            obj(&p.back, backdrop()),
            obj(&p.mid, m1.clone()),
            obj(&p.front, m2.clone()),
        ],
        AntiAlias::Ssaa2,
    );
    let fb = ldr(
        &[obj(&p.front, m2), obj(&p.mid, m1), obj(&p.back, backdrop())],
        AntiAlias::Ssaa2,
    );
    assert_eq!(fa.pixels(), fb.pixels());
}

#[test]
fn opaque_in_front_occludes_a_blended_plane_and_blending_never_occludes() {
    let p = planes();
    let near = quad(0.2, 1.0);
    let m1 = mat([220, 40, 30], 0.4, 0.7, Coverage::Blend);
    let blocker = mat([200, 200, 200], 0.5, 1.0, Coverage::Opaque);
    let with = hdr(&[
        obj(&p.back, backdrop()),
        obj(&p.mid, m1),
        obj(&near, blocker.clone()),
    ]);
    let reference = hdr(&[obj(&p.back, backdrop()), obj(&near, blocker)]);
    // The opaque blocker is nearer than the blended plane: its pixel is exactly the blocker alone.
    assert_eq!(with.radiance[CENTER], reference.radiance[CENTER]);
    assert_eq!(with.depth, reference.depth);
}

#[test]
fn alpha_zero_leaves_the_picture_and_alpha_one_replaces_it() {
    let p = planes();
    let base = hdr(&[obj(&p.back, backdrop())]);
    let zero = hdr(&[
        obj(&p.back, backdrop()),
        obj(&p.mid, mat([220, 40, 30], 0.4, 0.0, Coverage::Blend)),
    ]);
    assert_eq!(zero.radiance, base.radiance, "alpha 0 changes nothing");
    assert_eq!(zero.covered, base.covered);
    assert_eq!(zero.depth, base.depth);

    let opaque = hdr(&[
        obj(&p.back, backdrop()),
        obj(&p.mid, mat([220, 40, 30], 0.4, 1.0, Coverage::Opaque)),
    ]);
    let one = hdr(&[
        obj(&p.back, backdrop()),
        obj(&p.mid, mat([220, 40, 30], 0.4, 1.0, Coverage::Blend)),
    ]);
    assert_eq!(
        one.radiance, opaque.radiance,
        "alpha 1 is the surface itself"
    );
    assert_eq!(one.depth, base.depth, "but still writes no depth");

    // Against the background, with and without supersampling.
    for aa in [AntiAlias::None, AntiAlias::Ssaa2] {
        let empty = ldr(&[], aa);
        let z = ldr(
            &[obj(&p.mid, mat([220, 40, 30], 0.4, 0.0, Coverage::Blend))],
            aa,
        );
        assert_eq!(
            z.pixels(),
            empty.pixels(),
            "{aa:?}: alpha 0 over the background is the background"
        );
        assert!(z.pixels().iter().all(|&px| px == BG));
        let o = ldr(
            &[obj(&p.mid, mat([220, 40, 30], 0.4, 1.0, Coverage::Opaque))],
            aa,
        );
        let b = ldr(
            &[obj(&p.mid, mat([220, 40, 30], 0.4, 1.0, Coverage::Blend))],
            aa,
        );
        assert_eq!(
            b.pixels(),
            o.pixels(),
            "{aa:?}: alpha 1 over the background is the opaque picture"
        );
    }
}

#[test]
fn half_alpha_over_the_background_mixes_display_bytes_by_coverage() {
    let p = planes();
    let a = 0.5f32;
    let o = ldr(
        &[obj(&p.mid, mat([220, 40, 30], 0.4, 1.0, Coverage::Opaque))],
        AntiAlias::None,
    );
    let b = ldr(
        &[obj(&p.mid, mat([220, 40, 30], 0.4, a, Coverage::Blend))],
        AntiAlias::None,
    );
    let ch = |px: u32, s: u32| ((px >> s) & 255) as f32;
    let mut mixed = 0;
    for i in 0..W * H {
        let (op, bp) = (o.pixels()[i], b.pixels()[i]);
        if op == BG {
            assert_eq!(bp, BG);
            continue;
        }
        for s in [16, 8, 0] {
            let want = (ch(op, s) * a + ch(BG, s) * (1.0 - a) + 0.5).floor();
            assert_eq!(ch(bp, s), want, "pixel {i} shift {s}");
        }
        mixed += 1;
    }
    assert!(mixed > 50);

    // HDR: blended-only pixels are covered, premultiplied over black, with no depth.
    let full = hdr(&[obj(&p.mid, mat([220, 40, 30], 0.4, 1.0, Coverage::Opaque))]);
    let half = hdr(&[obj(&p.mid, mat([220, 40, 30], 0.4, a, Coverage::Blend))]);
    assert!(half.covered[CENTER]);
    assert!(half.depth[CENTER].is_infinite());
    assert_eq!(
        half.radiance[CENTER],
        over(full.radiance[CENTER], a, [0.0; 3])
    );
}

/// Only emission: no light, no image. `shade` is then exactly the emissive radiance.
fn emissive_scene<'a>(objects: &'a [PbrObject<'a>]) -> PbrScene<'a> {
    let mut s = scene(objects, AntiAlias::None);
    s.light.color = [0.0; 3];
    s.image = ImageLight::constant([0.0; 3]);
    s.image.intensity = 0.0;
    s
}

fn emitter(e: [f32; 3], alpha: f32, coverage: Coverage) -> PbrMaterial {
    let mut m = mat([0, 0, 0], 0.5, alpha, coverage);
    m.emissive = e;
    m
}

#[test]
fn hdr_blending_conserves_linear_radiance() {
    let p = planes();
    let e = [2.5f32, 0.75, 4.0];
    let r = |objects: &[PbrObject]| {
        Renderer::new()
            .render_pbr_hdr(W, H, &camera(), &emissive_scene(objects), [0.0, 0.0])
            .unwrap()
    };
    let back = r(&[obj(&p.back, emitter(e, 1.0, Coverage::Opaque))]);
    assert_eq!(back.radiance[CENTER], e);

    // A black layer of alpha a transmits exactly (1 - a) of what is behind it, two layers the product.
    let (a1, a2) = (0.25f32, 0.6f32);
    let one = r(&[
        obj(&p.back, emitter(e, 1.0, Coverage::Opaque)),
        obj(&p.mid, emitter([0.0; 3], a1, Coverage::Blend)),
    ]);
    let t1 = 1.0 - a1;
    assert_eq!(one.radiance[CENTER], [e[0] * t1, e[1] * t1, e[2] * t1]);
    let two = r(&[
        obj(&p.front, emitter([0.0; 3], a2, Coverage::Blend)),
        obj(&p.back, emitter(e, 1.0, Coverage::Opaque)),
        obj(&p.mid, emitter([0.0; 3], a1, Coverage::Blend)),
    ]);
    let t2 = 1.0 - a2;
    assert_eq!(
        two.radiance[CENTER],
        [e[0] * t1 * t2, e[1] * t1 * t2, e[2] * t1 * t2]
    );

    // A layer with the backdrop's own radiance leaves it unchanged: nothing created or lost.
    let same = r(&[
        obj(&p.back, emitter(e, 1.0, Coverage::Opaque)),
        obj(&p.mid, emitter(e, 0.37, Coverage::Blend)),
    ]);
    for k in 0..3 {
        assert!(
            (same.radiance[CENTER][k] - e[k]).abs() <= e[k] * 1.0e-6,
            "{:?}",
            same.radiance[CENTER]
        );
    }

    // Emitted plus transmitted: the sum of the two contributions, exactly as src-over defines it.
    let g = [0.5f32, 3.0, 1.0];
    let mix = r(&[
        obj(&p.back, emitter(e, 1.0, Coverage::Opaque)),
        obj(&p.mid, emitter(g, a1, Coverage::Blend)),
    ]);
    assert_eq!(mix.radiance[CENTER], over(g, a1, e));
}

#[test]
fn blended_surfaces_cast_no_shadow() {
    let ground = quad(3.0, -1.0);
    let caster = quad(0.6, 0.0);
    let light_scene = |objects: &[PbrObject]| {
        let mut s = scene(objects, AntiAlias::None);
        s.light.to_light = Vec3::new(0.6, 0.4, 1.0).normalize_recip();
        s.shadow = Some(render::ShadowSettings {
            map_size: 256,
            focus_center: Vec3::new(0.0, 0.0, 0.0),
            focus_radius: 3.5,
            bias_const_texels: 1.5,
            bias_slope: 1.0,
            max_slope: 4.0,
        });
        Renderer::new()
            .render_pbr_hdr(W, H, &camera(), &s, [0.0, 0.0])
            .unwrap()
    };
    let lit = light_scene(&[obj(&ground, backdrop())]);
    let opaque_caster = light_scene(&[
        obj(&ground, backdrop()),
        obj(&caster, mat([200, 200, 200], 0.5, 1.0, Coverage::Opaque)),
    ]);
    let blend_caster = light_scene(&[
        obj(&ground, backdrop()),
        obj(&caster, mat([200, 200, 200], 0.5, 0.0, Coverage::Blend)),
    ]);
    // The opaque caster darkens the ground somewhere around it; the alpha-0 blended one changes nothing.
    assert_ne!(opaque_caster.radiance, lit.radiance);
    assert_eq!(blend_caster.radiance, lit.radiance);
}

#[test]
fn gltf_blend_mode_is_opt_in() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/triangle.gltf"
    ))
    .unwrap();
    let blend = text
        .replace(
            "\"pbrMetallicRoughness\": {",
            "\"alphaMode\": \"BLEND\",\n    \"pbrMetallicRoughness\": {",
        )
        .replace("[0.8, 0.1, 0.1, 1]", "[0.8, 0.1, 0.1, 0.4]");
    assert_ne!(blend, text);
    let plain = load_gltf(blend.as_bytes()).unwrap();
    assert_eq!(
        plain[0].material.coverage,
        Coverage::BlendAsOpaque,
        "load_gltf is unchanged"
    );
    let opted = load_gltf_with_blending(blend.as_bytes()).unwrap();
    assert_eq!(opted[0].material.coverage, Coverage::Blend);
    assert!((opted[0].material.alpha - 0.4).abs() < 1.0e-6);
    assert_eq!(opted[0].mesh.triangles, plain[0].mesh.triangles);

    let mask = text.replace(
        "\"pbrMetallicRoughness\": {",
        "\"alphaMode\": \"MASK\", \"alphaCutoff\": 0.3,\n    \"pbrMetallicRoughness\": {",
    );
    assert_eq!(
        load_gltf_with_blending(mask.as_bytes()).unwrap()[0]
            .material
            .coverage,
        Coverage::Mask { cutoff: 0.3 }
    );
    assert_eq!(
        load_gltf_with_blending(text.as_bytes()).unwrap()[0]
            .material
            .coverage,
        Coverage::Opaque
    );
}

// ---- GPU parity ---------------------------------------------------------------------------------

fn gpu() -> Option<GpuPbrRenderer> {
    match GpuPbrRenderer::new() {
        Ok(g) => Some(g),
        Err(e) => {
            // Only a machine with no adapter at all (not even a software one) gets here.
            eprintln!("skipping GPU blend parity: no wgpu adapter ({e})");
            None
        }
    }
}

fn near(a: [f32; 3], b: [f32; 3], rel: f32) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() <= rel * a[k].abs().max(b[k].abs()).max(1.0e-3))
}

#[test]
fn gpu_blended_planes_match_cpu() {
    let Some(gpu) = gpu() else { return };
    let p = planes();
    let m1 = mat([220, 40, 30], 0.4, 0.35, Coverage::Blend);
    let m2 = mat([30, 60, 230], 0.3, 0.6, Coverage::Blend);
    let (w, h) = (W as u32, H as u32);
    let objects = [
        obj(&p.front, m2.clone()),
        obj(&p.back, backdrop()),
        obj(&p.mid, m1.clone()),
    ];
    let reversed = [
        obj(&p.mid, m1.clone()),
        obj(&p.back, backdrop()),
        obj(&p.front, m2.clone()),
    ];
    for aa in [AntiAlias::None, AntiAlias::Ssaa2] {
        let s = scene(&objects, aa);
        let cpu = ldr(&objects, aa);
        let g = gpu.render_pbr(&s, &camera(), w, h).unwrap();
        let diff = diff_srgb(cpu.pixels(), g.pixels(), W, H).unwrap();
        assert!(
            diff.mean <= 2.0 && diff.p99 <= 16.0,
            "{aa:?}: GPU blend diverged from CPU: {diff:?} ({})",
            gpu.adapter_summary()
        );
        let g2 = gpu
            .render_pbr(&scene(&reversed, aa), &camera(), w, h)
            .unwrap();
        assert_eq!(
            g.pixels(),
            g2.pixels(),
            "{aa:?}: GPU result depends on scene order"
        );
    }

    let s = scene(&objects, AntiAlias::None);
    let cpu = hdr(&objects);
    let g = gpu.render_pbr_hdr(&s, &camera(), w, h).unwrap();
    assert_eq!(g.covered, cpu.covered, "coverage parity");
    assert!(
        near(g.radiance[CENTER], cpu.radiance[CENTER], 0.03),
        "gpu {:?} cpu {:?}",
        g.radiance[CENTER],
        cpu.radiance[CENTER]
    );
    assert!(
        (g.depth[CENTER] - cpu.depth[CENTER]).abs() < 2.0e-3,
        "backdrop depth survives on the GPU"
    );
}

#[test]
fn gpu_blend_edge_alphas_and_conservation() {
    let Some(gpu) = gpu() else { return };
    let p = planes();
    let (w, h) = (W as u32, H as u32);

    // Alpha 0 over the background: exactly the background.
    let objects = [obj(&p.mid, mat([220, 40, 30], 0.4, 0.0, Coverage::Blend))];
    for aa in [AntiAlias::None, AntiAlias::Ssaa2] {
        let fb = gpu
            .render_pbr(&scene(&objects, aa), &camera(), w, h)
            .unwrap();
        assert!(fb.pixels().iter().all(|&px| px == BG), "{aa:?}");
    }
    // Alpha 1 over the background: the opaque picture, within the GPU tolerance.
    let o = [obj(&p.mid, mat([220, 40, 30], 0.4, 1.0, Coverage::Opaque))];
    let b = [obj(&p.mid, mat([220, 40, 30], 0.4, 1.0, Coverage::Blend))];
    let fo = gpu
        .render_pbr(&scene(&o, AntiAlias::None), &camera(), w, h)
        .unwrap();
    let fbl = gpu
        .render_pbr(&scene(&b, AntiAlias::None), &camera(), w, h)
        .unwrap();
    let diff = diff_srgb(fo.pixels(), fbl.pixels(), W, H).unwrap();
    assert!(diff.max <= 2, "{diff:?}");

    // Emission only: a black layer transmits (1 - a) on the GPU too.
    let e = [2.5f32, 0.75, 4.0];
    let a1 = 0.25f32;
    let objects = [
        obj(&p.back, emitter(e, 1.0, Coverage::Opaque)),
        obj(&p.mid, emitter([0.0; 3], a1, Coverage::Blend)),
    ];
    let g = gpu
        .render_pbr_hdr(&emissive_scene(&objects), &camera(), w, h)
        .unwrap();
    let want = [e[0] * (1.0 - a1), e[1] * (1.0 - a1), e[2] * (1.0 - a1)];
    assert!(
        near(g.radiance[CENTER], want, 2.0e-3),
        "gpu {:?} want {want:?}",
        g.radiance[CENTER]
    );
    let objects = [
        obj(&p.back, emitter(e, 1.0, Coverage::Opaque)),
        obj(&p.mid, emitter([0.0; 3], 0.0, Coverage::Blend)),
    ];
    let g = gpu
        .render_pbr_hdr(&emissive_scene(&objects), &camera(), w, h)
        .unwrap();
    assert!(
        near(g.radiance[CENTER], e, 2.0e-3),
        "alpha 0 on the GPU: {:?}",
        g.radiance[CENTER]
    );
}
