//! Khronos glTF sample assets whose licenses allow redistribution.
//!
//! The files, the copyright, the commit and the sha256 are in `tests/fixtures/khronos/*/SOURCE.md`.
//! Both assets are CC-BY-4.0. The screenshots are the sample-viewer captures shipped with the
//! assets. This crate's picture is not claimed to match them.

use render::pbr::shade;
use render::{
    AntiAlias, Camera, Framebuffer, ImageLight, PbrLight, PbrObject, PbrScene, Renderer, Vec3,
    diff_srgb, load_gltf,
};
use std::path::PathBuf;

fn fixture(parts: &[&str]) -> Vec<u8> {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("khronos");
    for p in parts {
        path.push(p);
    }
    std::fs::read(&path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()))
}

fn rgb_pixels(bytes: &[u8]) -> (u32, u32, Vec<u32>) {
    let img = picture_ingress::decode(bytes, &picture_ingress::Limits::standard(), false)
        .expect("the screenshot is a real image");
    let rgb = img.to_rgb8();
    let (w, h) = (img.width, img.height);
    let mut px = Vec::with_capacity((w * h) as usize);
    for p in rgb.chunks_exact(3) {
        px.push(((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32);
    }
    (w, h, px)
}

fn texel(rgba: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
    let i = (y * width + x) * 4;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

#[test]
fn khronos_box_loads_and_does_not_match_the_sample_viewer_screenshot() {
    let bytes = fixture(&["Box", "Box.glb"]);
    let prims = load_gltf(&bytes).expect("Box.glb");
    assert_eq!(prims.len(), 1);
    let prim = &prims[0];
    assert_eq!(prim.mesh.triangles.len(), 12, "a cube is 12 triangles");
    assert_eq!(prim.mesh.positions.len(), 24);
    assert_eq!(prim.mesh.normals.len(), 24);
    assert!(prim.mesh.uvs.is_empty(), "Box has no texture coordinates");
    assert!(prim.material.base_color_tex.is_none());
    assert!(prim.material.metallic_roughness_tex.is_none());
    let base = prim.material.base_color;
    assert!(
        (base[0] - 0.8).abs() < 1.0e-6 && base[1] == 0.0 && base[2] == 0.0,
        "base color {base:?}"
    );
    assert_eq!(prim.material.metallic, 0.0);
    assert_eq!(
        prim.material.roughness, 1.0,
        "the file omits roughness, so the glTF default is 1"
    );
    assert_eq!(prim.material.alpha, 1.0);
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in &prim.mesh.positions {
        let w = prim.model.transform_point3(*p);
        let c = [w.x, w.y, w.z];
        for k in 0..3 {
            lo[k] = lo[k].min(c[k]);
            hi[k] = hi[k].max(c[k]);
        }
    }
    println!("Box world bounds lo {lo:?} hi {hi:?}");
    for k in 0..3 {
        let extent = hi[k] - lo[k];
        assert!(extent > 0.9 && extent < 1.1, "axis {k} extent {extent}");
        assert!(
            lo[k] > -0.6 && hi[k] < 0.6,
            "axis {k} is not a unit cube at the origin"
        );
    }

    let objects = [PbrObject {
        mesh: &prim.mesh,
        model: prim.model,
        material: prim.material.clone(),
        casts_shadow: false,
    }];
    let mut image = ImageLight::constant([0.0, 0.0, 0.0]);
    image.intensity = 0.0;
    let scene = PbrScene {
        objects: &objects,
        light: PbrLight {
            to_light: Vec3::new(0.0, 0.15, 1.0),
            color: [4.0, 4.0, 4.0],
        },
        shadow: None,
        pcf_radius: 0,
        image,
        background_srgb: 0x0020_2430,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let camera = Camera {
        position: Vec3::new(0.0, 0.0, 2.0),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 40f32.to_radians(),
        aspect: 1.0,
        near: 0.05,
        far: 20.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };
    let mut fb = Framebuffer::new(128, 128).unwrap();
    Renderer::new()
        .render_pbr(&mut fb, &camera, &scene)
        .unwrap();
    let mut again = Framebuffer::new(128, 128).unwrap();
    Renderer::new()
        .render_pbr(&mut again, &camera, &scene)
        .unwrap();
    assert_eq!(
        fb.pixels(),
        again.pixels(),
        "the Box render is deterministic"
    );

    let mut red = 0usize;
    for &p in fb.pixels() {
        let r = (p >> 16) & 255;
        let g = (p >> 8) & 255;
        let b = p & 255;
        if r > g + 30 && r > b + 30 {
            red += 1;
        }
    }
    println!("Box render pixels that are redder than green and blue: {red}");
    assert!(
        red > 200,
        "the official red dielectric should be visible, red pixels {red}"
    );

    let shot = fixture(&["Box", "screenshot.png"]);
    let (w, h, reference) = rgb_pixels(&shot);
    assert_eq!((w, h), (128, 128), "the Khronos screenshot is 128x128");
    let mut shot_red = 0usize;
    for &p in &reference {
        let r = (p >> 16) & 255;
        let g = (p >> 8) & 255;
        let b = p & 255;
        if r > 100 && r > g + 40 && r > b + 40 {
            shot_red += 1;
        }
    }
    assert!(
        shot_red > 200,
        "the fixture screenshot should be the red cube, red pixels {shot_red}"
    );
    let self_diff = diff_srgb(&reference, &reference, 128, 128).unwrap();
    assert_eq!(self_diff.mean, 0.0);
    let diff = diff_srgb(fb.pixels(), &reference, 128, 128).unwrap();
    println!(
        "Box vs Khronos sample-viewer screenshot: mean {} p99 {} max {} (channel means {:?})",
        diff.mean, diff.p99, diff.max, diff.channel_mean
    );
    // Locked to this front-view render against the sample-viewer screenshot (a three-quarter view
    // with a different light). These are the measured figures, not a floor of "mean > 2". A flat
    // red image (mean about 125) and this render with a 30×30 hole (mean about 110.5) both miss
    // them. The red-pixel count above still has to hold.
    assert_eq!(
        diff.mean, 107.56060791015625,
        "mean moved off the measured Box picture: {diff:?}"
    );
    assert_eq!(
        diff.p99, 170.0,
        "p99 moved off the measured Box picture: {diff:?}"
    );
    assert_eq!(
        diff.max, 170,
        "max moved off the measured Box picture: {diff:?}"
    );
}

#[test]
fn khronos_metal_rough_spheres_texture_runs_smooth_to_rough_and_dielectric_to_metal() {
    let bytes = fixture(&["MetalRoughSpheres", "MetalRoughSpheres.glb"]);
    let prims = load_gltf(&bytes).expect("MetalRoughSpheres.glb");
    let tris: usize = prims.iter().map(|p| p.mesh.triangles.len()).sum();
    println!(
        "MetalRoughSpheres primitives {} triangles {tris}",
        prims.len()
    );
    assert_eq!(prims.len(), 5);
    assert_eq!(tris, 501_776, "the official GLB's index buffers");
    let mat = &prims[0].material;
    assert_eq!(
        mat.metallic, 1.0,
        "the factor is 1; the texture supplies the metalness"
    );
    assert_eq!(mat.roughness, 1.0);
    assert_eq!(mat.emissive, [0.0, 0.0, 0.0]);
    let base = mat.base_color_tex.as_ref().expect("base color texture");
    let mr = mat
        .metallic_roughness_tex
        .as_ref()
        .expect("metallic-roughness texture");
    assert_eq!((base.width, base.height), (1024, 1024));
    assert_eq!((mr.width, mr.height), (1024, 1024));
    for p in &prims {
        let b = p.material.base_color_tex.as_ref().unwrap();
        let m = p.material.metallic_roughness_tex.as_ref().unwrap();
        assert_eq!(b.rgba, base.rgba);
        assert_eq!(m.rgba, mr.rgba);
    }
    // The base color in the file is a flat grey. The gold in the sample-viewer screenshot is the
    // captured environment reflecting in the metals, which this renderer does not have.
    for (x, y) in [(0, 0), (1023, 0), (0, 1023), (512, 512), (1023, 1023)] {
        let px = texel(&base.rgba, 1024, x, y);
        assert!(
            px[0] > 190 && px[0] < 220 && px[1] == px[0] && px[2] == px[0],
            "base texel {x},{y} is {px:?}"
        );
    }
    // PNG row 0 is the top. The sample-viewer screenshot labels the top Metal and the left Smooth.
    // Column 0 is a gutter (roughness 128, metal 0). The gradient used by the spheres starts inside
    // it: x=64 is smooth, x=960 is rough, y=32 is metal, y=960 is dielectric.
    let gutter = texel(&mr.rgba, 1024, 0, 0);
    assert_eq!(
        (gutter[1], gutter[2]),
        (128, 0),
        "left gutter is mid roughness and dielectric, got {gutter:?}"
    );
    let smooth_metal_px = texel(&mr.rgba, 1024, 64, 32);
    let rough_metal_px = texel(&mr.rgba, 1024, 960, 32);
    let smooth_diel_px = texel(&mr.rgba, 1024, 64, 960);
    let rough_diel_px = texel(&mr.rgba, 1024, 960, 960);
    println!(
        "MR samples smooth-metal {smooth_metal_px:?} rough-metal {rough_metal_px:?} smooth-diel {smooth_diel_px:?} rough-diel {rough_diel_px:?}"
    );
    assert!(
        smooth_metal_px[1] < 15 && smooth_metal_px[2] > 240,
        "smooth metal: {smooth_metal_px:?}"
    );
    assert!(
        rough_metal_px[1] > 240 && rough_metal_px[2] > 240,
        "rough metal: {rough_metal_px:?}"
    );
    assert!(
        smooth_diel_px[1] < 15 && smooth_diel_px[2] < 15,
        "smooth dielectric: {smooth_diel_px:?}"
    );
    assert!(
        rough_diel_px[1] > 240 && rough_diel_px[2] < 15,
        "rough dielectric: {rough_diel_px:?}"
    );
    let mid_left = texel(&mr.rgba, 1024, 64, 512);
    let mid_right = texel(&mr.rgba, 1024, 960, 512);
    assert!(
        mid_right[1] > mid_left[1] + 200,
        "roughness increases to the right"
    );
    let band = texel(&mr.rgba, 1024, 192, 32);
    assert_eq!(
        (band[1], band[2]),
        (42, 255),
        "the first non-zero roughness band is green 42 and metal, got {band:?}"
    );
    let mid_top = texel(&mr.rgba, 1024, 512, 32);
    let mid_bot = texel(&mr.rgba, 1024, 512, 960);
    assert!(
        mid_top[2] > mid_bot[2] + 200,
        "metalness is higher at the top"
    );

    let shot = fixture(&["MetalRoughSpheres", "screenshot.png"]);
    let (w, h, reference) = rgb_pixels(&shot);
    assert_eq!((w, h), (338, 329));
    assert_eq!(
        diff_srgb(&reference, &reference, w as usize, h as usize)
            .unwrap()
            .mean,
        0.0
    );
    assert!(
        reference.iter().any(|&p| p != reference[0]),
        "the screenshot is not a flat color"
    );

    let n = Vec3::new(0.0, 0.0, 1.0);
    let light = PbrLight {
        to_light: n,
        color: [1.0, 1.0, 1.0],
    };
    let mut black = ImageLight::constant([0.0, 0.0, 0.0]);
    black.intensity = 0.0;
    // Pixel centers, so the bilinear sample is that texel. Roughness 0 (x=64) makes the GGX peak
    // non-finite in f32 on this BRDF, so the brightness comparison uses the next band, green = 42.
    let uv = |x: f32, y: f32| [(x + 0.5) / 1024.0, (y + 0.5) / 1024.0];
    let smooth_metal = shade(n, n, uv(192.0, 32.0), mat, &light, 1.0, &black);
    let rough_metal = shade(n, n, uv(960.0, 32.0), mat, &light, 1.0, &black);
    println!("head-on smooth metal {smooth_metal:?} rough metal {rough_metal:?}");
    assert!(
        smooth_metal.iter().all(|c| c.is_finite()) && rough_metal.iter().all(|c| c.is_finite())
    );
    let sum = |c: [f32; 3]| c[0] + c[1] + c[2];
    assert!(
        sum(smooth_metal) > sum(rough_metal) * 5.0,
        "at the mirror direction a smooth metal from this texture is much brighter than a rough one"
    );
    let view = Vec3::new(0.7, 0.0, 0.7).normalize_recip();
    let metal_off = shade(n, view, uv(192.0, 32.0), mat, &light, 1.0, &black);
    let diel_off = shade(n, view, uv(192.0, 960.0), mat, &light, 1.0, &black);
    println!("45 degree view smooth metal {metal_off:?} smooth dielectric {diel_off:?}");
    assert!(
        sum(diel_off) > sum(metal_off) * 3.0,
        "off the specular lobe the dielectric still has diffuse and the smooth metal does not"
    );
    // Drawing all 501,776 triangles is not part of this test. The count above is the check that
    // the mesh arrived intact.
}
