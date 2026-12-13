use color::reference::PATCHES;
use desktop_studio::live_viewport::add_wear_material;
use gpu::compute_rt::cpu_trace_scene_with_options;
use gpu::rt_types::{
    GpuRtMaterial, GpuTextureDesc, RtCamera, RtEnvironment, RtRenderOptions, RtRenderParams,
    RtScene,
};
use texture_author::{BakeResult, FlattenedPbrMap, export_wear_bundle};

struct Bundle {
    manifest: String,
    albedo: Vec<u8>,
    orm: Vec<u8>,
    normal: Vec<u8>,
}

fn bundle(linear: Vec<[f32; 4]>) -> Bundle {
    let count = linear.len();
    let surface = FlattenedPbrMap {
        width: count,
        height: 1,
        albedo: linear,
        roughness: vec![80. / 255.; count],
        metallic: vec![150. / 255.; count],
    };
    let bake = BakeResult {
        width: count,
        height: 1,
        hit_mask: vec![true; count],
        island_ids: vec![1; count],
        material_ids: vec![1; count],
        tangent_normals: vec![[0., 0.6, 0.8]; count],
        tangent_normals_rgba8: vec![[128, 204, 230, 255]; count],
        curvature: vec![0.; count],
        ao: vec![190. / 255.; count],
        thickness: vec![0.; count],
    };
    let out = std::env::temp_dir().join(format!("studio-wear-{}-{}", std::process::id(), count));
    std::fs::create_dir(&out).unwrap();
    export_wear_bundle(&out, "Studio patches", &surface, &bake).unwrap();
    let get = |name: &str| std::fs::read(out.join(name)).unwrap();
    Bundle {
        manifest: String::from_utf8(get("material_manifest.json")).unwrap(),
        albedo: get("albedo.png"),
        orm: get("orm.png"),
        normal: get("normal.png"),
    }
}

#[test]
fn tagged_color_patches_and_transactional_rejection() {
    let data = bundle(PATCHES.map(|patch| patch.input()).to_vec());
    let mut scene = RtScene::new();
    scene.add_material(GpuRtMaterial::diffuse([0.2; 3]));
    scene
        .add_texture_rgba8(GpuTextureDesc::default(), &[0, 255, 0, 255])
        .unwrap();
    let id = add_wear_material(
        &mut scene,
        &data.manifest,
        &data.albedo,
        &data.orm,
        &data.normal,
    )
    .unwrap();
    assert_eq!(id, 1);
    let mat = scene.materials[id as usize];
    for (i, patch) in PATCHES.iter().enumerate() {
        let uv = [(i as f32 + 0.5) / PATCHES.len() as f32, 0.5];
        let rgba = scene.texture_atlas.sample_rgba(mat.albedo_tex, uv, 0.);
        for (got, v) in rgba.iter().zip(patch.input()).take(3) {
            // Texture storage clamps HDR to 1.0. One sRGB quantization step
            // has a worst-case half-width below 0.0045 in linear RGB.
            assert!((*got - v.min(1.)).abs() < 0.0045, "patch {i} {got} vs {v}");
        }
        assert!((rgba[3] - patch.alpha).abs() <= 0.5 / 255. + 1e-6);
    }
    let wrong = data.manifest.replace("linear occlusion", "sRGB occlusion");
    for (meta, orm, normal) in [
        (wrong.as_str(), &data.orm[..], &data.normal[..]),
        (data.manifest.as_str(), &data.normal[..], &data.orm[..]),
        (data.manifest.as_str(), &data.orm[..], &data.normal[..5]),
    ] {
        assert!(add_wear_material(&mut scene, meta, &data.albedo, orm, normal).is_err());
        assert_eq!((scene.materials.len(), scene.texture_atlas.len()), (2, 4));
        assert_eq!(
            scene.texture_atlas.sample_rgba(0, [0.5, 0.5], 0.),
            [0., 1., 0., 1.]
        );
    }
}

fn render(mut scene: RtScene, id: u32) -> Vec<[f32; 4]> {
    scene.add_quad(
        [-2., -2., 0.],
        [2., -2., 0.],
        [2., 2., 0.],
        [-2., 2., 0.],
        id,
    );
    let lamp = scene.add_material(GpuRtMaterial::emissive([12.; 3]));
    scene.add_quad(
        [-0.4, 0.3, 1.],
        [-0.4, 1.3, 1.],
        [0.6, 1.3, 1.],
        [0.6, 0.3, 1.],
        lamp,
    );
    scene.ensure_bvh_built().unwrap();
    let cam = RtCamera::look_at(
        [0., 0., 2.],
        [0.; 3],
        [0., 1., 0.],
        26f32.to_radians(),
        0.,
        2.,
    );
    let opts = RtRenderOptions {
        params: RtRenderParams {
            width: 12,
            height: 12,
            samples_per_dispatch: 16,
            max_bounces: 2,
            ..Default::default()
        },
        readback_display: false,
        ..Default::default()
    };
    cpu_trace_scene_with_options(
        &mut scene,
        &cam,
        &RtEnvironment::default(),
        None,
        None,
        &opts,
    )
    .unwrap()
    .hdr_rgba32f
    .unwrap()
}

fn reference(
    rgb: [f32; 3],
    roughness: u8,
    metallic: u8,
    occlusion: u8,
    normal: bool,
) -> Vec<[f32; 4]> {
    let mut scene = RtScene::new();
    let mut add = |rgba: [u8; 4]| {
        scene
            .add_texture_rgba8(GpuTextureDesc::default(), &rgba)
            .unwrap()
    };
    let ao = add([occlusion, 0, 0, 255]);
    let mut mat = GpuRtMaterial::metallic_roughness(
        rgb,
        f32::from(metallic) / 255.,
        f32::from(roughness) / 255.,
    )
    .with_ao_tex(ao, 1.);
    if normal {
        mat = mat.with_normal_tex(add([128, 204, 230, 255]), 1.);
    }
    let id = scene.add_material(mat);
    render(scene, id)
}

#[test]
fn imported_channels_match_independent_material_in_linear_light() {
    // Fixed sRGB codes and a separately bound AO map avoid sharing the import path.
    let srgb = [0.2_f32, 0.6, 0.8];
    let linear = srgb.map(|x| ((x + 0.055) / 1.055).powf(2.4));
    let data = bundle(vec![[linear[0], linear[1], linear[2], 1.]]);
    let mut scene = RtScene::new();
    let id = add_wear_material(
        &mut scene,
        &data.manifest,
        &data.albedo,
        &data.orm,
        &data.normal,
    )
    .unwrap();
    let got = render(scene, id);
    let peak = |other: Vec<[f32; 4]>| {
        assert_eq!(other.len(), 144);
        assert!(got.iter().chain(&other).flatten().all(|x| x.is_finite()));
        got.iter()
            .zip(other)
            .flat_map(|(x, y)| (0..3).map(move |i| (x[i] - y[i]).abs()))
            .reduce(f32::max)
            .unwrap()
    };
    assert_eq!(got.len(), 144);
    let correct = peak(reference(linear, 80, 150, 190, true));
    let wrong_gamma = peak(reference(srgb, 80, 150, 190, true));
    let swapped = peak(reference(linear, 150, 80, 190, true));
    let no_normal = peak(reference(linear, 80, 150, 190, false));
    let no_ao = peak(reference(linear, 80, 150, 255, true));
    println!(
        "peak RGB error {correct} wrong_gamma={wrong_gamma} swapped={swapped} no_normal={no_normal} no_ao={no_ao}"
    );
    assert!(correct <= 2e-5 && wrong_gamma > 0.01 && swapped > 0.01 && no_normal > 0.01);
    assert!(no_ao > 0.01);
}
