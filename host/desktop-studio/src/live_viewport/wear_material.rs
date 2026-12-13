//! Import tagged texture-author maps into a Studio path-tracing scene.
use gpu::rt_types::{
    GpuAddressMode, GpuRtMaterial, GpuTextureDesc, GpuTextureFilter, GpuTextureFormat, RtScene,
};

/// Append an opaque metallic/roughness material and return its scene ID.
/// Albedo alpha is retained in the atlas. Normal and packed ORM data are linear.
/// Validate the entire bundle before adding any texture to the scene.
pub fn add_wear_material(
    scene: &mut RtScene,
    manifest: &str,
    albedo: &[u8],
    orm: &[u8],
    normal: &[u8],
) -> Result<u32, String> {
    let maps = texture_author::export::decode_wear_bundle(manifest, albedo, orm, normal)
        .map_err(|e| e.to_string())?;
    let mut add = |data: &[u8], format| {
        scene
            .add_texture_rgba8(
                GpuTextureDesc {
                    width: maps.width,
                    height: maps.height,
                    format,
                    filter: GpuTextureFilter::Trilinear,
                    address_u: GpuAddressMode::Clamp,
                    address_v: GpuAddressMode::Clamp,
                    generate_mipmaps: true,
                },
                data,
            )
            .map_err(|e| e.to_string())
    };
    let base = add(&maps.albedo, GpuTextureFormat::Rgba8Srgb)?;
    let packed = add(&maps.orm, GpuTextureFormat::Rgba8Unorm)?;
    let normal = add(&maps.normal, GpuTextureFormat::Rgba8Unorm)?;
    Ok(scene.add_material(
        GpuRtMaterial::metallic_roughness([1.0; 3], 1.0, 1.0)
            .with_albedo_tex(base)
            .with_orm_packed(packed)
            .with_normal_tex(normal, 1.0),
    ))
}
