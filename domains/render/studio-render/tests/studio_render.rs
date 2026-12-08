use std::f32::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use path_tracer::studio::ToneMapOp;
use png::{BitDepth, ColorType, Decoder};
use scene::character::{
    AreaLightSpec, AtlasRegionId, BoneSpec, CharacterBundle, HairDrapeMode, HairStrand,
    HairStrandSet, MaterialKind, MaterialSpec, PanelSpec, PhysicsRole, PoseSpec,
    SettledPanelSnapshot, SkeletonAsset, StudioLightingSpec, SubMesh, TextureAsset, TurnaroundRig,
    CameraSpec,
};
use studio_render::{
    CropRect, SharedBundleAssets, StudioRenderConfig, build_panel_scene, compute_panel_layouts,
    render_turnaround_to_png,
};

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "studio_render_test_{}_{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test temp dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn decode_png_rgb8(path: &Path) -> (u32, u32, ColorType, BitDepth, Vec<u8>) {
    let file = fs::File::open(path).expect("open rendered PNG");
    let decoder = Decoder::new(file);
    let mut reader = decoder.read_info().expect("read PNG info");
    let mut buf = vec![0_u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("decode PNG frame");
    buf.truncate(info.buffer_size());
    (info.width, info.height, info.color_type, info.bit_depth, buf)
}

#[allow(clippy::too_many_arguments)]
fn make_uv_sphere_submesh(
    name: &str,
    center: [f32; 3],
    radius: f32,
    stacks: usize,
    slices: usize,
    material_id: u32,
    atlas_region: AtlasRegionId,
    physics_role: PhysicsRole,
    sss_group_id: u32,
) -> SubMesh {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut tangents = Vec::new();
    let mut indices = Vec::new();

    for i in 0..=stacks {
        let v = (i as f32) / (stacks as f32);
        let phi = v * PI;
        for j in 0..=slices {
            let u = (j as f32) / (slices as f32);
            let theta = u * 2.0 * PI;
            let nx = phi.sin() * theta.cos();
            let ny = phi.cos();
            let nz = phi.sin() * theta.sin();
            positions.push([
                center[0] + radius * nx,
                center[1] + radius * ny,
                center[2] + radius * nz,
            ]);
            normals.push([nx, ny, nz]);
            uvs.push([u, v]);
            tangents.push([-theta.sin(), 0.0, theta.cos(), 1.0]);
        }
    }

    let stride = slices + 1;
    for i in 0..stacks {
        for j in 0..slices {
            let i00 = (i * stride + j) as u32;
            let i10 = ((i + 1) * stride + j) as u32;
            let i11 = ((i + 1) * stride + j + 1) as u32;
            let i01 = (i * stride + j + 1) as u32;
            if i > 0 {
                indices.push([i00, i01, i11]);
            }
            if i + 1 < stacks {
                indices.push([i00, i11, i10]);
            }
        }
    }

    let v_count = positions.len();
    SubMesh {
        name: name.to_string(),
        material_id,
        atlas_region,
        physics_role,
        layer_id: 0,
        sss_group_id,
        positions,
        normals,
        uvs,
        tangents,
        indices,
        skin_indices: vec![[0, 0, 0, 0]; v_count],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; v_count],
        pin_weights: vec![1.0; v_count],
        seam_edges: Vec::new(),
        tet_elements: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn make_quad_submesh(
    name: &str,
    p: [[f32; 3]; 4],
    n: [f32; 3],
    t: [f32; 4],
    material_id: u32,
    atlas_region: AtlasRegionId,
    physics_role: PhysicsRole,
    layer_id: u8,
) -> SubMesh {
    SubMesh {
        name: name.to_string(),
        material_id,
        atlas_region,
        physics_role,
        layer_id,
        sss_group_id: 0,
        positions: p.to_vec(),
        normals: vec![n; 4],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        tangents: vec![t; 4],
        indices: vec![[0, 1, 2], [0, 2, 3]],
        skin_indices: vec![[0, 0, 0, 0]; 4],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; 4],
        pin_weights: vec![0.0; 4],
        seam_edges: vec![[0, 1]],
        tet_elements: Vec::new(),
    }
}

fn build_synthetic_character_bundle() -> CharacterBundle {
    let skeleton = SkeletonAsset {
        bones: vec![BoneSpec {
            name: "root".to_string(),
            parent: None,
            rest_local_pos: [0.0, 0.0, 0.0],
            rest_local_rot: [0.0, 0.0, 0.0, 1.0],
            length: 1.0,
            swing_limit_rad: [1.0, 1.0],
            twist_limit_rad: [-0.5, 0.5],
            hinge_axis: None,
            mass_kg: 55.0,
        }],
    };

    // Synthetic textures
    let mut skin_tex_data = Vec::with_capacity(16 * 16 * 3);
    for y in 0..16 {
        for x in 0..16 {
            let blush = if (5..11).contains(&x) && (5..11).contains(&y) {
                10_u8
            } else {
                0_u8
            };
            skin_tex_data.push(230);
            skin_tex_data.push(188 - blush);
            skin_tex_data.push(168 - blush);
        }
    }
    let skin_albedo = TextureAsset {
        id: "skin_albedo".to_string(),
        atlas_region: AtlasRegionId::HeadFace,
        width: 16,
        height: 16,
        channels: 3,
        is_srgb: true,
        data: skin_tex_data,
    };

    let mut cloth_nrm_data = Vec::with_capacity(16 * 16 * 3);
    for y in 0..16 {
        for x in 0..16 {
            let nx = if x == 8 { 170 } else { 128 };
            let ny = if y == 8 { 160 } else { 128 };
            cloth_nrm_data.push(nx);
            cloth_nrm_data.push(ny);
            cloth_nrm_data.push(250);
        }
    }
    let cloth_normal = TextureAsset {
        id: "cloth_normal".to_string(),
        atlas_region: AtlasRegionId::CamisoleTop,
        width: 16,
        height: 16,
        channels: 3,
        is_srgb: false,
        data: cloth_nrm_data,
    };

    let mut iris_data = Vec::with_capacity(16 * 16 * 3);
    for y in 0..16 {
        for x in 0..16 {
            let dx = (x as f32) - 7.5;
            let dy = (y as f32) - 7.5;
            let r = (dx * dx + dy * dy).sqrt();
            if r < 2.2 {
                iris_data.extend_from_slice(&[20, 22, 26]);
            } else if r < 6.5 {
                iris_data.extend_from_slice(&[82, 136, 178]);
            } else {
                iris_data.extend_from_slice(&[232, 228, 224]);
            }
        }
    }
    let iris_tex = TextureAsset {
        id: "eye_iris".to_string(),
        atlas_region: AtlasRegionId::Eyes,
        width: 16,
        height: 16,
        channels: 3,
        is_srgb: true,
        data: iris_data,
    };

    let mut lash_alpha = Vec::with_capacity(8 * 8);
    for y in 0..8 {
        for x in 0..8 {
            lash_alpha.push(if (x + y) % 2 == 0 { 230 } else { 40 });
        }
    }
    let lash_tex = TextureAsset {
        id: "lash_alpha".to_string(),
        atlas_region: AtlasRegionId::HeadFace,
        width: 8,
        height: 8,
        channels: 1,
        is_srgb: false,
        data: lash_alpha,
    };

    let materials = vec![
        // 0: SkinSss
        MaterialSpec {
            name: "skin".to_string(),
            kind: MaterialKind::SkinSss,
            base_color_linear: [0.95, 0.92, 0.90],
            roughness: 0.42,
            metallic: 0.0,
            ior: 1.40,
            transmission: 0.0,
            sss_radius_m: [0.024, 0.010, 0.006],
            sss_weight: 0.85,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.15,
            coat_roughness: 0.28,
            anisotropy: 0.0,
            albedo_tex: Some("skin_albedo".to_string()),
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 1: Cloth
        MaterialSpec {
            name: "camisole".to_string(),
            kind: MaterialKind::Cloth,
            base_color_linear: [0.82, 0.80, 0.81],
            roughness: 0.72,
            metallic: 0.0,
            ior: 1.45,
            transmission: 0.0,
            sss_radius_m: [0.0; 3],
            sss_weight: 0.0,
            sheen: 0.65,
            sheen_roughness: 0.35,
            coat_weight: 0.0,
            coat_roughness: 0.4,
            anisotropy: 0.0,
            albedo_tex: None,
            normal_tex: Some("cloth_normal".to_string()),
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 2: EyeCornea
        MaterialSpec {
            name: "cornea".to_string(),
            kind: MaterialKind::EyeCornea,
            base_color_linear: [1.0, 1.0, 1.0],
            roughness: 0.02,
            metallic: 0.0,
            ior: 1.376,
            transmission: 1.0,
            sss_radius_m: [0.0; 3],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.1,
            anisotropy: 0.0,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 3: EyeIris
        MaterialSpec {
            name: "iris".to_string(),
            kind: MaterialKind::EyeIris,
            base_color_linear: [1.0, 1.0, 1.0],
            roughness: 0.55,
            metallic: 0.0,
            ior: 1.38,
            transmission: 0.0,
            sss_radius_m: [0.0; 3],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.2,
            anisotropy: 0.0,
            albedo_tex: Some("eye_iris".to_string()),
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 4: Hair
        MaterialSpec {
            name: "blonde_hair".to_string(),
            kind: MaterialKind::Hair,
            base_color_linear: [0.65, 0.52, 0.38],
            roughness: 0.26,
            metallic: 0.0,
            ior: 1.55,
            transmission: 0.0,
            sss_radius_m: [0.0; 3],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.2,
            anisotropy: 0.0,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 5: Eyelash
        MaterialSpec {
            name: "eyelash".to_string(),
            kind: MaterialKind::Eyelash,
            base_color_linear: [0.08, 0.06, 0.05],
            roughness: 0.45,
            metallic: 0.0,
            ior: 1.5,
            transmission: 0.0,
            sss_radius_m: [0.0; 3],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.2,
            anisotropy: 0.0,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: Some("lash_alpha".to_string()),
        },
        // 6: Lip
        MaterialSpec {
            name: "lip".to_string(),
            kind: MaterialKind::Lip,
            base_color_linear: [0.70, 0.28, 0.24],
            roughness: 0.30,
            metallic: 0.0,
            ior: 1.44,
            transmission: 0.0,
            sss_radius_m: [0.015, 0.006, 0.004],
            sss_weight: 0.70,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.35,
            coat_roughness: 0.18,
            anisotropy: 0.0,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
    ];

    let head = make_uv_sphere_submesh(
        "head",
        [0.0, 1.38, 0.0],
        0.18,
        12,
        24,
        0,
        AtlasRegionId::HeadFace,
        PhysicsRole::SoftTissue,
        1,
    );
    let torso_cloth = make_quad_submesh(
        "camisole",
        [
            [-0.22, 0.75, 0.14],
            [0.22, 0.75, 0.14],
            [0.22, 1.16, 0.14],
            [-0.22, 1.16, 0.14],
        ],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        1,
        AtlasRegionId::CamisoleTop,
        PhysicsRole::ClothTop,
        2,
    );
    let eye_iris = make_quad_submesh(
        "eye_iris",
        [
            [-0.04, 1.39, 0.19],
            [0.04, 1.39, 0.19],
            [0.04, 1.45, 0.19],
            [-0.04, 1.45, 0.19],
        ],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        3,
        AtlasRegionId::Eyes,
        PhysicsRole::StaticEyeOrLash,
        0,
    );
    let eye_cornea = make_quad_submesh(
        "eye_cornea",
        [
            [-0.045, 1.385, 0.21],
            [0.045, 1.385, 0.21],
            [0.045, 1.455, 0.21],
            [-0.045, 1.455, 0.21],
        ],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        2,
        AtlasRegionId::Eyes,
        PhysicsRole::StaticEyeOrLash,
        0,
    );
    let lash = make_quad_submesh(
        "eyelash",
        [
            [-0.04, 1.455, 0.215],
            [0.04, 1.455, 0.215],
            [0.04, 1.47, 0.22],
            [-0.04, 1.47, 0.22],
        ],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        5,
        AtlasRegionId::HeadFace,
        PhysicsRole::StaticEyeOrLash,
        0,
    );

    let submeshes = vec![head, torso_cloth, eye_iris, eye_cornea, lash];

    let mut strands = Vec::new();
    for s in 0..24 {
        let x = -0.16 + 0.32 * (s as f32 / 23.0);
        let m = if s % 3 == 0 { 0.22 } else { 0.14 };
        strands.push(HairStrand {
            points: vec![
                [x, 1.56, -0.02],
                [x * 1.1, 1.42, -0.14],
                [x * 1.15, 1.24, -0.16],
            ],
            radii: vec![0.006, 0.005, 0.003],
            uvs: vec![[0.0, 0.0], [0.5, 0.0], [1.0, 0.0]],
            pin_weights: vec![1.0, 0.2, 0.0],
            braid_group: None,
            melanin: m,
            pheomelanin: 0.12,
            roughness: 0.26,
            material_id: 4,
        });
    }

    let lighting = StudioLightingSpec {
        area_lights: vec![
            AreaLightSpec {
                name: "key".to_string(),
                center: [-1.4, 2.2, 2.5],
                u_axis: [0.85, 0.0, 0.52],
                v_axis: [0.0, 1.0, 0.0],
                half_extents: [0.9, 0.9],
                color_linear: [1.0, 0.98, 0.96],
                intensity: 6.0,
            },
            AreaLightSpec {
                name: "fill".to_string(),
                center: [1.6, 1.5, 2.4],
                u_axis: [0.85, 0.0, -0.52],
                v_axis: [0.0, 1.0, 0.0],
                half_extents: [1.1, 1.1],
                color_linear: [0.95, 0.96, 1.0],
                intensity: 3.0,
            },
        ],
        backdrop_top_srgb: [189, 186, 184],
        backdrop_mid_srgb: [205, 204, 202],
        backdrop_bot_srgb: [213, 212, 210],
        floor_bounce_linear: [0.65, 0.64, 0.63],
        exposure_ev: 0.0,
    };

    let cam_dist = 3.2;
    let angles = [0.0_f64, 90.0_f64.to_radians(), 180.0_f64.to_radians(), 40.0_f64.to_radians()];
    let mut panels = Vec::with_capacity(4);
    let mut settled_panels = Vec::with_capacity(4);

    for (idx, &ang) in angles.iter().enumerate() {
        let eye = [
            cam_dist * ang.sin(),
            1.15,
            cam_dist * ang.cos(),
        ];
        panels.push(PanelSpec {
            panel_index: idx as u32,
            viewport_px: [(idx as u32) * 8192, 0, 8192, 18432],
            camera: CameraSpec {
                eye,
                target: [0.0, 1.15, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 22.0,
                near: 0.1,
                far: 50.0,
            },
            pose: PoseSpec {
                name: format!("panel_{idx}"),
                root_pos: [0.0, 0.0, 0.0],
                root_rot: [0.0, 0.0, 0.0, 1.0],
                bone_targets: Vec::new(),
            },
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::ForwardOverClavicles,
        });

        let dy = (idx as f32) * 0.003;
        let submesh_positions: Vec<Vec<[f32; 3]>> = submeshes
            .iter()
            .map(|s| {
                s.positions
                    .iter()
                    .map(|p| [p[0], p[1] - dy, p[2]])
                    .collect()
            })
            .collect();
        let submesh_normals = submeshes.iter().map(|s| s.normals.clone()).collect();
        let submesh_tangents = submeshes.iter().map(|s| s.tangents.clone()).collect();
        let strand_points: Vec<Vec<[f32; 3]>> = strands
            .iter()
            .map(|st| {
                st.points
                    .iter()
                    .map(|p| [p[0], p[1] - dy, p[2]])
                    .collect()
            })
            .collect();

        settled_panels.push(SettledPanelSnapshot {
            panel_index: idx as u32,
            bone_world_poses: vec![([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0])],
            submesh_positions,
            submesh_normals,
            submesh_tangents,
            strand_points,
        });
    }

    CharacterBundle {
        schema_version: 1,
        name: "synthetic_character".to_string(),
        skeleton,
        colliders: Vec::new(),
        submeshes,
        hair: HairStrandSet { strands },
        materials,
        textures: vec![skin_albedo, cloth_normal, iris_tex, lash_tex],
        turnaround: TurnaroundRig { panels, lighting },
        settled_panels,
    }
}

#[test]
fn adapter_materials_textures_and_settled_panel_selection() {
    let bundle = build_synthetic_character_bundle();
    bundle.validate().expect("synthetic bundle validates");

    let shared = SharedBundleAssets::from_bundle(&bundle).expect("convert textures");
    assert_eq!(shared.textures.len(), 4);

    let scene0 = build_panel_scene(&bundle, &shared, &bundle.turnaround.panels[0])
        .expect("build panel 0 scene");
    assert_eq!(scene0.materials[0].sss_group_id, 1);
    assert!(scene0.materials[0].sss_weight > 0.8);
    assert!(scene0.materials[0].coat_weight > 0.1);
    assert!((scene0.materials[1].sheen - 0.65).abs() < 1e-6);
    assert!(scene0.materials[1].normal_tex.is_some());
    assert_eq!(scene0.materials[2].transmission, 1.0);
    assert!((scene0.materials[2].ior - 1.376).abs() < 1e-6);
    assert!(scene0.materials[4].hair_params.is_some());
    assert!(scene0.materials[5].alpha_tex.is_some());
    // Distinct melanin strands produce distinct material variants without altering base material count below 7
    assert!(scene0.materials.len() >= 8);
    assert!(scene0.bvh.hair_segments().len() == 48);

    // Panel 2 snapshot shifts vertices slightly lower than panel 0 snapshot
    let scene2 = build_panel_scene(&bundle, &shared, &bundle.turnaround.panels[2])
        .expect("build panel 2 scene");
    let min_y_0 = scene0.bvh.bounds().min.y;
    let min_y_2 = scene2.bvh.bounds().min.y;
    assert!(
        (min_y_0 - min_y_2 - 0.006).abs() < 1e-4,
        "expected panel 2 settled snapshot y shift: min_y_0={min_y_0}, min_y_2={min_y_2}"
    );

    // Fallback when settled_panels is empty
    let mut no_settled = bundle.clone();
    no_settled.settled_panels.clear();
    let fallback_scene =
        build_panel_scene(&no_settled, &shared, &no_settled.turnaround.panels[0])
            .expect("fallback to rest submeshes/hair");
    assert_eq!(
        fallback_scene.bvh.triangles().len(),
        scene0.bvh.triangles().len()
    );
}

#[test]
fn streaming_rgb8_png_roundtrip_and_backdrop_gradient() {
    let dir = TestDir::new("png_roundtrip");
    let bundle = build_synthetic_character_bundle();
    let out_png = dir.path().join("turnaround_512x256.png");

    let cfg = StudioRenderConfig {
        width: 512,
        height: 256,
        spp: 4,
        min_spp: 4,
        variance_threshold: 0.0,
        max_depth: 5,
        sss_max_steps: 24,
        tile_size: 256,
        halo_px: 16,
        denoise: true,
        tonemap: ToneMapOp::Linear,
        seed: 77,
        num_threads: 2,
        panels: vec![],
        tile_dir: Some(dir.path().join("tiles")),
        resume: false,
        crop: None,
    };

    let stats = render_turnaround_to_png(&bundle, &out_png, &cfg).expect("render PNG");
    assert_eq!(stats.out_width, 512);
    assert_eq!(stats.out_height, 256);
    assert_eq!(stats.panels_rendered, 4);

    let (w, h, ct, bd, rgb) = decode_png_rgb8(&out_png);
    assert_eq!((w, h), (512, 256));
    assert_eq!(ct, ColorType::Rgb);
    assert_eq!(bd, BitDepth::Eight);
    assert_eq!(rgb.len(), 512 * 256 * 3);

    // Verify studio cyclorama gradient top (#BDBAB8) -> mid (#CDCCCA) -> bot (#D4D4D2) in corner column x = 4
    let px = |x: usize, y: usize| -> [u8; 3] {
        let idx = (y * 512 + x) * 3;
        [rgb[idx], rgb[idx + 1], rgb[idx + 2]]
    };
    let top = px(4, 2);
    let mid = px(4, 128);
    let bot = px(4, 253);
    assert!(
        top[0] < mid[0] && mid[0] < bot[0],
        "expected monotonic backdrop gradient: top={top:?} mid={mid:?} bot={bot:?}"
    );
    assert!((i16::from(top[0]) - 189).abs() <= 2, "top={top:?}");
    assert!((i16::from(mid[0]) - 205).abs() <= 2, "mid={mid:?}");
    assert!((i16::from(bot[0]) - 213).abs() <= 2, "bot={bot:?}");

    // Zero divider line between Panel 0 (x=127) and Panel 1 (x=128) at y=10 (backdrop)
    let p_left = px(127, 10);
    let p_right = px(128, 10);
    for c in 0..3 {
        assert!(
            (i16::from(p_left[c]) - i16::from(p_right[c])).abs() <= 1,
            "unexpected panel divider seam: left={p_left:?} right={p_right:?}"
        );
    }

    // Center of Panel 0 hits character geometry and differs from backdrop
    let center_char = px(64, 110);
    assert!(
        center_char != px(4, 110),
        "expected character geometry at Panel 0 center"
    );
}

#[test]
fn zero_tile_boundary_seams_across_256_denoised_tiles() {
    let dir = TestDir::new("tile_seam");
    let mut bundle = build_synthetic_character_bundle();
    // Keep only Panel 0 so a single 512x256 viewport crosses x=256 right through the character!
    bundle.turnaround.panels.truncate(1);
    bundle.turnaround.panels[0].viewport_px = [0, 0, 512, 256];
    bundle.turnaround.panels[0].camera.fov_y_deg = 26.0;

    let tiled_png = dir.path().join("tiled_256.png");
    let single_png = dir.path().join("single_512.png");

    let tiled_cfg = StudioRenderConfig {
        width: 512,
        height: 256,
        spp: 6,
        min_spp: 6,
        variance_threshold: 0.0,
        max_depth: 5,
        sss_max_steps: 16,
        tile_size: 256,
        halo_px: 16,
        denoise: true,
        tonemap: ToneMapOp::KhronosPbrNeutral,
        seed: 2026,
        num_threads: 2,
        panels: vec![0],
        tile_dir: Some(dir.path().join("tiles_256")),
        resume: false,
        crop: None,
    };
    let single_cfg = StudioRenderConfig {
        tile_size: 512,
        tile_dir: Some(dir.path().join("tiles_512")),
        ..tiled_cfg.clone()
    };

    render_turnaround_to_png(&bundle, &tiled_png, &tiled_cfg).expect("tiled render");
    render_turnaround_to_png(&bundle, &single_png, &single_cfg).expect("single-tile render");

    let (_, _, _, _, rgb_tiled) = decode_png_rgb8(&tiled_png);
    let (_, _, _, _, rgb_single) = decode_png_rgb8(&single_png);
    assert_eq!(rgb_tiled.len(), rgb_single.len());

    let mut max_seam_delta = 0_i16;
    for y in 0..256_usize {
        for x in [255_usize, 256_usize] {
            let off = (y * 512 + x) * 3;
            for c in 0..3 {
                let d = (i16::from(rgb_tiled[off + c]) - i16::from(rgb_single[off + c])).abs();
                max_seam_delta = max_seam_delta.max(d);
            }
        }
    }
    assert_eq!(
        max_seam_delta, 0,
        "256x256 denoised tile boundary seam delta {max_seam_delta} > 0"
    );
    assert_eq!(rgb_tiled, rgb_single, "full image should match bit-for-bit");
}

#[test]
fn resume_checkpoint_produces_bit_identical_png() {
    let dir = TestDir::new("resume");
    let bundle = build_synthetic_character_bundle();

    let fresh_png = dir.path().join("fresh.png");
    let resumed_png = dir.path().join("resumed.png");
    let resume_tiles = dir.path().join("resume_tiles");

    let base_cfg = StudioRenderConfig {
        width: 256,
        height: 128,
        spp: 3,
        min_spp: 3,
        variance_threshold: 0.0,
        max_depth: 4,
        sss_max_steps: 12,
        tile_size: 64,
        halo_px: 16,
        denoise: true,
        tonemap: ToneMapOp::KhronosPbrNeutral,
        seed: 42,
        num_threads: 2,
        panels: vec![0, 1, 2, 3],
        tile_dir: Some(dir.path().join("fresh_tiles")),
        resume: false,
        crop: None,
    };

    render_turnaround_to_png(&bundle, &fresh_png, &base_cfg).expect("fresh render");

    // Step 1: render into resume_tiles (simulating completion, then simulate partial interruption)
    let partial_cfg = StudioRenderConfig {
        tile_dir: Some(resume_tiles.clone()),
        panels: vec![0, 1],
        ..base_cfg.clone()
    };
    let s1 = render_turnaround_to_png(&bundle, &resumed_png, &partial_cfg).expect("partial render");
    assert_eq!(s1.panels_rendered, 2);

    // Corrupt/unmark second tile bit in panel_0.done to simulate mid-panel crash
    let done0_path = resume_tiles.join("panel_0.done");
    let mut done0 = fs::read(&done0_path).expect("read panel_0.done");
    assert!(done0.len() > 56);
    done0[56] &= !0b0000_0010; // clear tile 1 bit
    fs::write(&done0_path, done0).expect("rewrite panel_0.done");

    // Step 2: resume full 4-panel render
    let resume_cfg = StudioRenderConfig {
        tile_dir: Some(resume_tiles),
        resume: true,
        ..base_cfg
    };
    let s2 = render_turnaround_to_png(&bundle, &resumed_png, &resume_cfg).expect("resumed render");
    assert!(s2.tiles_skipped_resume > 0, "expected resumed tiles to be skipped");
    assert!(s2.tiles_rendered > 0, "expected remaining tiles to be rendered");

    let (_, _, _, _, fresh_rgb) = decode_png_rgb8(&fresh_png);
    let (_, _, _, _, resumed_rgb) = decode_png_rgb8(&resumed_png);
    assert_eq!(
        fresh_rgb, resumed_rgb,
        "resumed render output must be bit-identical to fresh render"
    );
}

#[test]
fn scaled_4_panel_turnaround_and_crop_parity_plus_cli() {
    let dir = TestDir::new("crop_cli");
    let bundle = build_synthetic_character_bundle();
    let bschar_path = dir.path().join("char.bschar");
    bundle.save(&bschar_path).expect("save synthetic bundle");

    let layouts = compute_panel_layouts(&bundle, 400, 200).expect("layouts");
    assert_eq!(layouts.len(), 4);
    for (i, l) in layouts.iter().enumerate() {
        assert_eq!(l.x, (i as u32) * 100);
        assert_eq!(l.width, 100);
        assert_eq!(l.height, 200);
    }

    let full_png = dir.path().join("full.png");
    let crop_png = dir.path().join("crop.png");

    let full_cfg = StudioRenderConfig {
        width: 400,
        height: 200,
        spp: 3,
        min_spp: 3,
        variance_threshold: 0.0,
        max_depth: 4,
        sss_max_steps: 12,
        tile_size: 256,
        halo_px: 16,
        denoise: true,
        tonemap: ToneMapOp::KhronosPbrNeutral,
        seed: 123,
        num_threads: 2,
        panels: vec![],
        tile_dir: None,
        resume: false,
        crop: None,
    };
    render_turnaround_to_png(&bundle, &full_png, &full_cfg).expect("full render");

    let crop = CropRect {
        x: 60,
        y: 35,
        width: 110,
        height: 90,
    };

    // Exercise the actual `studio-render` CLI binary for the --crop render!
    let status = Command::new(env!("CARGO_BIN_EXE_studio_render"))
        .args([
            "--bundle",
            bschar_path.to_str().unwrap(),
            "--out",
            crop_png.to_str().unwrap(),
            "--width",
            "400",
            "--height",
            "200",
            "--spp",
            "3",
            "--denoise",
            "--tonemap",
            "khronos",
            "--seed",
            "123",
            "--threads",
            "2",
            "--max-depth",
            "4",
            "--sss-steps",
            "12",
            "--crop",
            "60,35,110,90",
        ])
        .status()
        .expect("run studio-render CLI");
    assert!(status.success(), "studio-render CLI failed: {status}");

    let (_, _, _, _, full_rgb) = decode_png_rgb8(&full_png);
    let (cw, ch, cct, cbd, crop_rgb) = decode_png_rgb8(&crop_png);
    assert_eq!((cw, ch), (crop.width, crop.height));
    assert_eq!(cct, ColorType::Rgb);
    assert_eq!(cbd, BitDepth::Eight);

    for ry in 0..crop.height as usize {
        for rx in 0..crop.width as usize {
            let fx = crop.x as usize + rx;
            let fy = crop.y as usize + ry;
            let foff = (fy * 400 + fx) * 3;
            let coff = (ry * (crop.width as usize) + rx) * 3;
            assert_eq!(
                &crop_rgb[coff..coff + 3],
                &full_rgb[foff..foff + 3],
                "crop pixel mismatch at ({rx}, {ry})"
            );
        }
    }
}
