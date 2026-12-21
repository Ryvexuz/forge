//! IW4-D: material texture and scene object apply plans built from imported asset-gen artifacts.
//!
//! Records come from the real `ArtifactImporter::import_artifact` path (staged into a scratch
//! workspace), so every plan is checked against the digest and length the importer recorded.

mod scratch;

#[path = "../src/asset_gen/bridge.rs"]
mod asset_gen_bridge_under_test;

use std::collections::BTreeMap;
use std::fs;
use std::mem::discriminant;
use std::path::{Path, PathBuf};

use agent_api::asset_gen::{AssetGenArtifact, AssetGenArtifactKind, AssetGenJobId};
use asset_gen_bridge_under_test::{
    BridgeError, BridgeLimits, MAX_TEXTURE_DIMENSION, MaterialTextureSlot, SceneMeshFormat,
    SceneMeshSummary, ScenePlacementTransform, TextureColorSpace, plan_material_texture,
    plan_scene_object, read_staged_bytes, verify_digest,
};
use desktop_studio::asset_gen::{
    ArtifactImporter, AssetImportRecord, MAX_SAVED_ARTIFACT_BYTES, StudioImportTarget,
};
use mediaio::png::{PngColorType, encode_png_raw};

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(prefix: &str) -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            prefix,
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn artifact(kind: AssetGenArtifactKind, filename: &str, bytes: &[u8]) -> AssetGenArtifact {
    AssetGenArtifact {
        id: format!("art-{filename}"),
        kind,
        mime_type: "application/octet-stream".to_owned(),
        filename: filename.to_owned(),
        bytes: bytes.to_vec(),
        sha256_hex: String::new(),
        width: None,
        height: None,
        metadata: BTreeMap::new(),
    }
}

/// Imports through the real importer, staged under `dir` when given.
fn import(
    kind: AssetGenArtifactKind,
    filename: &str,
    bytes: &[u8],
    target: StudioImportTarget,
    dir: Option<&Path>,
) -> AssetImportRecord {
    ArtifactImporter::new()
        .import_artifact(
            &AssetGenJobId("job-iw4-d".to_owned()),
            &artifact(kind, filename, bytes),
            target,
            dir,
        )
        .expect("import succeeds")
}

fn rgba_png(width: u32, height: u32) -> (Vec<u8>, Vec<u8>) {
    let pixels: Vec<u8> = (0..width * height)
        .flat_map(|i| {
            let i = i as u8;
            [
                i.wrapping_mul(37),
                255 - i,
                i.wrapping_mul(11) ^ 0x5A,
                64 + i,
            ]
        })
        .collect();
    let png = encode_png_raw(width, height, 8, &PngColorType::Rgba, &pixels).unwrap();
    (png, pixels)
}

fn glb_bytes(version: u32) -> Vec<u8> {
    let mut json =
        br#"{"asset":{"version":"2.0"},"buffers":[{"byteLength":8}],"meshes":[{"primitives":[]}]}"#
            .to_vec();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let bin = [0_u8; 8];
    let total = 12 + 8 + json.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x004E_4942_u32.to_le_bytes());
    out.extend_from_slice(&bin);
    out
}

const OBJ: &str =
    "# quad\no quad\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvn 0 0 1\nf 1//1 2//1 3//1\nf -4 -2 -1\n";

fn limits() -> BridgeLimits {
    BridgeLimits::default()
}

#[test]
fn default_limits_match_import_cap_and_texture_edge() {
    let limits = limits();
    assert_eq!(limits.max_bytes, MAX_SAVED_ARTIFACT_BYTES);
    assert_eq!(limits.max_texture_dimension, MAX_TEXTURE_DIMENSION);
    assert_eq!(MAX_TEXTURE_DIMENSION, 8192);
}

#[test]
fn staged_png_decodes_to_exact_rgba_pixels() {
    let scratch = ScratchDir::new("iw4-d-png");
    let (png, pixels) = rgba_png(5, 3);
    let record = import(
        AssetGenArtifactKind::ImagePng,
        "albedo.png",
        &png,
        StudioImportTarget::MaterialTexture,
        Some(scratch.path()),
    );
    let staged = read_staged_bytes(&record, &limits()).unwrap();
    assert_eq!(staged, png);
    verify_digest(&record, &staged).unwrap();

    let plan =
        plan_material_texture(&record, &staged, MaterialTextureSlot::BaseColor, &limits()).unwrap();
    assert_eq!((plan.width, plan.height), (5, 3));
    assert_eq!(plan.rgba8, pixels);
    assert_eq!(plan.pixels().len(), 15);
    assert_eq!(plan.pixels()[1], [37, 254, 11 ^ 0x5A, 65]);
    assert_eq!(plan.slot, MaterialTextureSlot::BaseColor);
    assert_eq!(plan.color_space, TextureColorSpace::Srgb);
    assert_eq!(plan.artifact_id, record.artifact_id);
    assert_eq!(
        plan.asset_uri,
        "assetdb://generated/material_texture/albedo.png"
    );
    assert_eq!(plan.sha256_hex, record.sha256_hex);

    // Deterministic: the same inputs build the same plan.
    let again =
        plan_material_texture(&record, &staged, MaterialTextureSlot::BaseColor, &limits()).unwrap();
    assert_eq!(plan, again);
}

#[test]
fn rgb_png_gains_opaque_alpha_and_mask_fills_data_slot() {
    let rgb = [10_u8, 20, 30, 40, 50, 60];
    let png = encode_png_raw(2, 1, 8, &PngColorType::Rgb, &rgb).unwrap();
    let record = import(
        AssetGenArtifactKind::ImagePng,
        "canvas.png",
        &png,
        StudioImportTarget::ImageCanvas,
        None,
    );
    let plan =
        plan_material_texture(&record, &png, MaterialTextureSlot::Albedo, &limits()).unwrap();
    assert_eq!(plan.rgba8, vec![10, 20, 30, 255, 40, 50, 60, 255]);

    let grey = [0_u8, 128, 255, 7];
    let mask_png = encode_png_raw(2, 2, 8, &PngColorType::Grey, &grey).unwrap();
    let mask = import(
        AssetGenArtifactKind::MaskPng,
        "mask.png",
        &mask_png,
        StudioImportTarget::MaterialTexture,
        None,
    );
    let plan =
        plan_material_texture(&mask, &mask_png, MaterialTextureSlot::Mask, &limits()).unwrap();
    assert_eq!(plan.color_space, TextureColorSpace::Linear);
    assert_eq!(
        plan.pixels(),
        &[
            [0, 0, 0, 255],
            [128, 128, 128, 255],
            [255, 255, 255, 255],
            [7, 7, 7, 255]
        ]
    );
}

#[test]
fn sixteen_bit_png_rounds_to_nearest_rgba8() {
    // 16-bit big-endian samples: 0x8080 = 128 * 257 maps back to 128 exactly; 0x00FF rounds to 1.
    let data = [0x80, 0x80, 0x00, 0xFF, 0xFF, 0xFF, 0x00, 0x00];
    let png = encode_png_raw(1, 1, 16, &PngColorType::Rgba, &data).unwrap();
    let record = import(
        AssetGenArtifactKind::ImagePng,
        "deep.png",
        &png,
        StudioImportTarget::MaterialTexture,
        None,
    );
    let plan =
        plan_material_texture(&record, &png, MaterialTextureSlot::Roughness, &limits()).unwrap();
    assert_eq!(plan.rgba8, vec![128, 1, 255, 0]);
}

#[test]
fn glb_scene_object_plan_uses_deterministic_default_transform() {
    let scratch = ScratchDir::new("iw4-d-glb");
    let glb = glb_bytes(2);
    let record = import(
        AssetGenArtifactKind::MeshGlb,
        "model.glb",
        &glb,
        StudioImportTarget::DccScene,
        Some(scratch.path()),
    );
    let staged = read_staged_bytes(&record, &limits()).unwrap();
    let plan = plan_scene_object(&record, &staged, None, &limits()).unwrap();
    assert_eq!(plan.format, SceneMeshFormat::Glb);
    assert_eq!(plan.format.as_str(), "glb");
    assert_eq!(plan.target, StudioImportTarget::DccScene);
    assert_eq!(plan.transform, ScenePlacementTransform::IDENTITY);
    assert_eq!(plan.transform, ScenePlacementTransform::default());
    assert_eq!(
        plan.summary,
        SceneMeshSummary::Glb {
            json_chunk_len: 88,
            bin_chunk_len: 8,
            mesh_count: 1,
        }
    );
    assert_eq!(plan.source_path.as_deref(), record.saved_path.as_deref());
    assert_eq!(plan.artifact_id, record.artifact_id);
    assert_eq!(plan.asset_uri, "assetdb://generated/dcc_scene/model.glb");
    assert_eq!(plan.sha256_hex, record.sha256_hex);
    assert_eq!(
        plan.transform.to_matrix_col_major(),
        [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]
    );
    assert_eq!(
        plan,
        plan_scene_object(&record, &staged, None, &limits()).unwrap()
    );
}

#[test]
fn obj_scene_object_plan_honors_explicit_and_grid_transforms() {
    let record = import(
        AssetGenArtifactKind::MeshObj,
        "quad.obj",
        OBJ.as_bytes(),
        StudioImportTarget::GameAssets,
        None,
    );
    let slot = ScenePlacementTransform::grid_slot(9, 2.0).unwrap();
    assert_eq!(slot.translation, [2.0, 0.0, 2.0]);
    let plan = plan_scene_object(&record, OBJ.as_bytes(), Some(slot), &limits()).unwrap();
    assert_eq!(plan.format, SceneMeshFormat::Obj);
    assert_eq!(plan.format.as_str(), "obj");
    assert_eq!(
        plan.summary,
        SceneMeshSummary::Obj {
            vertex_count: 4,
            face_count: 2,
        }
    );
    assert_eq!(plan.transform, slot);
    assert_eq!(plan.source_path, None);

    // A 90-degree turn about +Y, given unnormalized, is normalized and maps +X to -Z.
    let half = std::f32::consts::FRAC_1_SQRT_2;
    let explicit = ScenePlacementTransform::new(
        [1.0, 2.0, 3.0],
        [0.0, 2.0 * half, 0.0, 2.0 * half],
        [2.0; 3],
    )
    .unwrap();
    assert!((explicit.rotation_xyzw[1] - half).abs() < 1e-6);
    let m = explicit.to_matrix_col_major();
    let x_axis = m[0];
    assert!(x_axis[0].abs() < 1e-6 && (x_axis[2] + 2.0).abs() < 1e-6);
    assert_eq!(m[3], [1.0, 2.0, 3.0, 1.0]);
    let plan = plan_scene_object(&record, OBJ.as_bytes(), Some(explicit), &limits()).unwrap();
    assert_eq!(plan.transform, explicit);
}

#[test]
fn hash_mismatch_fails_closed() {
    let (png, _) = rgba_png(2, 2);
    let record = import(
        AssetGenArtifactKind::ImagePng,
        "a.png",
        &png,
        StudioImportTarget::MaterialTexture,
        None,
    );
    let mut tampered = png.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    let err = verify_digest(&record, &tampered).unwrap_err();
    assert!(matches!(err, BridgeError::DigestMismatch { .. }), "{err}");
    let err = plan_material_texture(
        &record,
        &tampered,
        MaterialTextureSlot::BaseColor,
        &limits(),
    )
    .unwrap_err();
    assert!(matches!(err, BridgeError::DigestMismatch { .. }), "{err}");

    let glb = glb_bytes(2);
    let mesh = import(
        AssetGenArtifactKind::MeshGlb,
        "m.glb",
        &glb,
        StudioImportTarget::DccScene,
        None,
    );
    let mut tampered = glb.clone();
    tampered[30] ^= 1;
    let err = plan_scene_object(&mesh, &tampered, None, &limits()).unwrap_err();
    assert!(matches!(err, BridgeError::DigestMismatch { .. }), "{err}");

    // Bytes of a different length than the record are refused before hashing.
    let err = plan_scene_object(&mesh, &glb[..glb.len() - 4], None, &limits()).unwrap_err();
    assert!(
        matches!(err, BridgeError::ByteLenMismatch { recorded, actual } if recorded == glb.len() && actual == glb.len() - 4),
        "{err}"
    );
}

#[test]
fn wrong_target_kind_or_slot_fails_closed() {
    let (png, _) = rgba_png(2, 2);
    let glb = glb_bytes(2);

    // A mesh imported into the DCC scene cannot feed a material slot.
    let mesh = import(
        AssetGenArtifactKind::MeshGlb,
        "m.glb",
        &glb,
        StudioImportTarget::DccScene,
        None,
    );
    let err =
        plan_material_texture(&mesh, &glb, MaterialTextureSlot::BaseColor, &limits()).unwrap_err();
    assert!(
        matches!(
            err,
            BridgeError::WrongTarget {
                target: StudioImportTarget::DccScene,
                ..
            }
        ),
        "{err}"
    );

    // An image imported into the DCC scene is the right target but the wrong kind for a mesh.
    let image_in_scene = import(
        AssetGenArtifactKind::ImagePng,
        "i.png",
        &png,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&image_in_scene, &png, None, &limits()).unwrap_err();
    assert!(
        matches!(
            err,
            BridgeError::WrongKind {
                kind: AssetGenArtifactKind::ImagePng,
                ..
            }
        ),
        "{err}"
    );

    // A mesh imported as a CAD reference is not a scene object.
    let cad = import(
        AssetGenArtifactKind::MeshGlb,
        "c.glb",
        &glb,
        StudioImportTarget::CadReference,
        None,
    );
    let err = plan_scene_object(&cad, &glb, None, &limits()).unwrap_err();
    assert!(matches!(err, BridgeError::WrongTarget { .. }), "{err}");

    // A mask may fill data slots only.
    let mask = import(
        AssetGenArtifactKind::MaskPng,
        "m.png",
        &png,
        StudioImportTarget::MaterialTexture,
        None,
    );
    let err =
        plan_material_texture(&mask, &png, MaterialTextureSlot::BaseColor, &limits()).unwrap_err();
    assert_eq!(
        err,
        BridgeError::SlotKindMismatch {
            slot: MaterialTextureSlot::BaseColor,
            kind: AssetGenArtifactKind::MaskPng,
        }
    );

    // A metadata record in the media library is the wrong target; raw RGBA is the wrong kind.
    let meta = import(
        AssetGenArtifactKind::MetadataJson,
        "meta.json",
        b"{}",
        StudioImportTarget::MediaLibrary,
        None,
    );
    let err =
        plan_material_texture(&meta, b"{}", MaterialTextureSlot::Mask, &limits()).unwrap_err();
    assert!(matches!(err, BridgeError::WrongTarget { .. }), "{err}");
    let rgba_record = import(
        AssetGenArtifactKind::ImageRgba,
        "raw.rgba",
        &[0; 16],
        StudioImportTarget::MaterialTexture,
        None,
    );
    let err = plan_material_texture(&rgba_record, &[0; 16], MaterialTextureSlot::Mask, &limits())
        .unwrap_err();
    assert!(
        matches!(
            err,
            BridgeError::WrongKind {
                kind: AssetGenArtifactKind::ImageRgba,
                ..
            }
        ),
        "{err}"
    );
}

#[test]
fn oversized_files_and_textures_fail_closed() {
    // One byte above the default import cap.
    let big = vec![b'v'; MAX_SAVED_ARTIFACT_BYTES + 1];
    let record = import(
        AssetGenArtifactKind::MeshObj,
        "big.obj",
        &big,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, &big, None, &limits()).unwrap_err();
    assert_eq!(
        err,
        BridgeError::TooLarge {
            len: MAX_SAVED_ARTIFACT_BYTES + 1,
            max: MAX_SAVED_ARTIFACT_BYTES,
        }
    );

    // A staged file above a tighter cap is refused before it is read.
    let scratch = ScratchDir::new("iw4-d-big");
    let (png, _) = rgba_png(4, 4);
    let staged = import(
        AssetGenArtifactKind::ImagePng,
        "big.png",
        &png,
        StudioImportTarget::MaterialTexture,
        Some(scratch.path()),
    );
    let tight = BridgeLimits {
        max_bytes: png.len() - 1,
        ..limits()
    };
    let err = read_staged_bytes(&staged, &tight).unwrap_err();
    assert!(matches!(err, BridgeError::TooLarge { .. }), "{err}");
    let err =
        plan_material_texture(&staged, &png, MaterialTextureSlot::Albedo, &tight).unwrap_err();
    assert!(matches!(err, BridgeError::TooLarge { .. }), "{err}");

    // Texture edges above the dimension limit are refused before decoding.
    let small_edge = BridgeLimits {
        max_texture_dimension: 3,
        ..limits()
    };
    let err =
        plan_material_texture(&staged, &png, MaterialTextureSlot::Albedo, &small_edge).unwrap_err();
    assert_eq!(
        err,
        BridgeError::DimensionsOutOfBounds {
            width: 4,
            height: 4,
            max: 3,
        }
    );
}

#[test]
fn truncated_png_and_glb_fail_closed() {
    let (png, _) = rgba_png(4, 4);
    let cut = &png[..png.len() - 20];
    let record = import(
        AssetGenArtifactKind::ImagePng,
        "cut.png",
        cut,
        StudioImportTarget::MaterialTexture,
        None,
    );
    let err =
        plan_material_texture(&record, cut, MaterialTextureSlot::BaseColor, &limits()).unwrap_err();
    assert!(
        matches!(err, BridgeError::Truncated { format: "PNG", .. }),
        "{err}"
    );

    let glb = glb_bytes(2);
    let cut = &glb[..glb.len() - 4];
    let record = import(
        AssetGenArtifactKind::MeshGlb,
        "cut.glb",
        cut,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, cut, None, &limits()).unwrap_err();
    assert!(
        matches!(err, BridgeError::Truncated { format: "GLB", .. }),
        "{err}"
    );

    let header_only = &glb[..8];
    let record = import(
        AssetGenArtifactKind::MeshGlb,
        "hdr.glb",
        header_only,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, header_only, None, &limits()).unwrap_err();
    assert!(
        matches!(err, BridgeError::Truncated { format: "GLB", .. }),
        "{err}"
    );
}

#[test]
fn invalid_magic_version_and_structure_fail_closed() {
    let (png, _) = rgba_png(2, 2);
    let mut bad_png = png.clone();
    bad_png[1] = b'X';
    let record = import(
        AssetGenArtifactKind::ImagePng,
        "bad.png",
        &bad_png,
        StudioImportTarget::MaterialTexture,
        None,
    );
    let err = plan_material_texture(&record, &bad_png, MaterialTextureSlot::BaseColor, &limits())
        .unwrap_err();
    assert_eq!(err, BridgeError::InvalidMagic { format: "PNG" });

    let mut bad_glb = glb_bytes(2);
    bad_glb[..4].copy_from_slice(b"GLTF");
    let record = import(
        AssetGenArtifactKind::MeshGlb,
        "bad.glb",
        &bad_glb,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, &bad_glb, None, &limits()).unwrap_err();
    assert_eq!(err, BridgeError::InvalidMagic { format: "GLB" });

    // OBJ text masquerading as GLB fails the magic check too.
    let record = import(
        AssetGenArtifactKind::MeshGlb,
        "obj.glb",
        OBJ.as_bytes(),
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, OBJ.as_bytes(), None, &limits()).unwrap_err();
    assert_eq!(err, BridgeError::InvalidMagic { format: "GLB" });

    let v1 = glb_bytes(1);
    let record = import(
        AssetGenArtifactKind::MeshGlb,
        "v1.glb",
        &v1,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, &v1, None, &limits()).unwrap_err();
    assert_eq!(
        err,
        BridgeError::UnsupportedVersion {
            format: "GLB",
            version: 1,
        }
    );

    // A length header shorter than the stream is malformed, not truncated.
    let mut short_header = glb_bytes(2);
    let declared = (short_header.len() as u32 - 4).to_le_bytes();
    short_header[8..12].copy_from_slice(&declared);
    let record = import(
        AssetGenArtifactKind::MeshGlb,
        "len.glb",
        &short_header,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, &short_header, None, &limits()).unwrap_err();
    assert!(
        matches!(err, BridgeError::Malformed { format: "GLB", .. }),
        "{err}"
    );

    // Binary bytes in an OBJ are not OBJ text.
    let nul_obj = b"v 0 0 0\0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
    let record = import(
        AssetGenArtifactKind::MeshObj,
        "nul.obj",
        nul_obj,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, nul_obj, None, &limits()).unwrap_err();
    assert_eq!(err, BridgeError::InvalidMagic { format: "OBJ" });

    let not_utf8 = b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3 \xFF\n";
    let record = import(
        AssetGenArtifactKind::MeshObj,
        "latin.obj",
        not_utf8,
        StudioImportTarget::DccScene,
        None,
    );
    let err = plan_scene_object(&record, not_utf8, None, &limits()).unwrap_err();
    assert_eq!(err, BridgeError::InvalidMagic { format: "OBJ" });

    for (name, body) in [
        ("empty.obj", "# nothing here\n"),
        ("noface.obj", "v 0 0 0\nv 1 0 0\nv 0 1 0\n"),
        ("dangling.obj", "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 4\n"),
        ("zero.obj", "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 0 1 2\n"),
        ("nan.obj", "v 0 0 nan\nv 1 0 0\nv 0 1 0\nf 1 2 3\n"),
    ] {
        let record = import(
            AssetGenArtifactKind::MeshObj,
            name,
            body.as_bytes(),
            StudioImportTarget::DccScene,
            None,
        );
        let err = plan_scene_object(&record, body.as_bytes(), None, &limits()).unwrap_err();
        assert!(
            matches!(err, BridgeError::Malformed { format: "OBJ", .. }),
            "{name}: {err}"
        );
    }
}

#[test]
fn staged_reads_and_transforms_fail_closed() {
    let (png, _) = rgba_png(2, 2);
    let unstaged = import(
        AssetGenArtifactKind::ImagePng,
        "u.png",
        &png,
        StudioImportTarget::MaterialTexture,
        None,
    );
    let err = read_staged_bytes(&unstaged, &limits()).unwrap_err();
    assert_eq!(
        err,
        BridgeError::MissingStagedPath {
            artifact_id: unstaged.artifact_id.clone(),
        }
    );

    let scratch = ScratchDir::new("iw4-d-link");
    let real = scratch.path().join("real.png");
    fs::write(&real, &png).unwrap();
    let link = scratch.path().join("link.png");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let linked = AssetImportRecord {
        saved_path: Some(link),
        ..unstaged.clone()
    };
    let err = read_staged_bytes(&linked, &limits()).unwrap_err();
    assert!(matches!(err, BridgeError::StagedIo { .. }), "{err}");

    for (translation, rotation, scale) in [
        ([f32::NAN, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]),
        ([0.0; 3], [0.0; 4], [1.0; 3]),
        ([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0, 0.0, 1.0]),
        ([0.0; 3], [0.0, 0.0, 0.0, f32::INFINITY], [1.0; 3]),
    ] {
        let err = ScenePlacementTransform::new(translation, rotation, scale).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidTransform { .. }), "{err}");
    }
    assert!(ScenePlacementTransform::grid_slot(1, f32::INFINITY).is_err());

    // A hand-built transform cannot bypass validation through the plan builder.
    let record = import(
        AssetGenArtifactKind::MeshObj,
        "q.obj",
        OBJ.as_bytes(),
        StudioImportTarget::DccScene,
        None,
    );
    let degenerate = ScenePlacementTransform {
        scale: [-1.0, 1.0, 1.0],
        ..ScenePlacementTransform::IDENTITY
    };
    let err = plan_scene_object(&record, OBJ.as_bytes(), Some(degenerate), &limits()).unwrap_err();
    assert!(matches!(err, BridgeError::InvalidTransform { .. }), "{err}");
}

#[test]
fn slot_names_round_trip_and_errors_stay_distinct() {
    for slot in MaterialTextureSlot::ALL {
        assert_eq!(MaterialTextureSlot::from_name(slot.as_str()), Some(slot));
        assert_eq!(slot.to_string(), slot.as_str());
    }
    assert_eq!(MaterialTextureSlot::from_name("BaseColor"), None);
    assert!(MaterialTextureSlot::Normal.accepts(AssetGenArtifactKind::MaskPng));
    assert!(!MaterialTextureSlot::Emissive.accepts(AssetGenArtifactKind::MaskPng));
    assert!(!MaterialTextureSlot::Albedo.accepts(AssetGenArtifactKind::MeshGlb));

    let errors = [
        BridgeError::WrongTarget {
            target: StudioImportTarget::DccScene,
            plan: "material texture",
        },
        BridgeError::WrongKind {
            kind: AssetGenArtifactKind::MeshObj,
            plan: "material texture",
        },
        BridgeError::SlotKindMismatch {
            slot: MaterialTextureSlot::Albedo,
            kind: AssetGenArtifactKind::MaskPng,
        },
        BridgeError::TooLarge { len: 2, max: 1 },
        BridgeError::ByteLenMismatch {
            recorded: 1,
            actual: 2,
        },
        BridgeError::DigestMismatch {
            expected: "a".into(),
            actual: "b".into(),
        },
        BridgeError::InvalidMagic { format: "PNG" },
        BridgeError::Truncated {
            format: "PNG",
            reason: "r".into(),
        },
        BridgeError::UnsupportedVersion {
            format: "GLB",
            version: 1,
        },
        BridgeError::DimensionsOutOfBounds {
            width: 0,
            height: 1,
            max: 8,
        },
        BridgeError::Malformed {
            format: "OBJ",
            reason: "r".into(),
        },
        BridgeError::InvalidTransform { reason: "r".into() },
        BridgeError::MissingStagedPath {
            artifact_id: "a".into(),
        },
        BridgeError::StagedIo {
            path: PathBuf::from("p"),
            reason: "r".into(),
        },
    ];
    let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
    for (i, a) in errors.iter().enumerate() {
        let source: &dyn std::error::Error = a;
        assert!(!source.to_string().is_empty());
        for (j, b) in errors.iter().enumerate().skip(i + 1) {
            assert_ne!(discriminant(a), discriminant(b));
            assert_ne!(messages[i], messages[j], "errors {i} and {j}");
        }
    }
}
