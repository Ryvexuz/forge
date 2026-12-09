#ifndef BSW_USD_C_ABI_H
#define BSW_USD_C_ABI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_WIN32)
#  if defined(BSW_USD_BRIDGE_EXPORTS)
#    define BSW_USD_API __declspec(dllexport)
#  else
#    define BSW_USD_API __declspec(dllimport)
#  endif
#else
#  define BSW_USD_API __attribute__((visibility("default")))
#endif

#define BSW_USD_C_ABI_VERSION UINT32_C(1)

typedef enum BswUsdStatus {
    BSW_USD_OK = 0,
    BSW_USD_ERR_INVALID_ARG = 1,
    BSW_USD_ERR_ABI_MISMATCH = 2,
    BSW_USD_ERR_OPEN_FAILED = 3,
    BSW_USD_ERR_SCHEMA = 4,
    BSW_USD_ERR_TOPOLOGY = 5,
    BSW_USD_ERR_INTERNAL = 6
} BswUsdStatus;

typedef enum BswUsdInterpolation {
    BSW_USD_INTERP_NONE = -1,
    BSW_USD_INTERP_CONSTANT = 0,
    BSW_USD_INTERP_UNIFORM = 1,
    BSW_USD_INTERP_VARYING = 2,
    BSW_USD_INTERP_VERTEX = 3,
    BSW_USD_INTERP_FACE_VARYING = 4
} BswUsdInterpolation;

typedef enum BswUsdChannelKind {
    BSW_USD_CHANNEL_UNSET = 0,
    BSW_USD_CHANNEL_VALUE = 1,
    BSW_USD_CHANNEL_TEXTURE = 2
} BswUsdChannelKind;

typedef enum BswUsdCameraProjection {
    BSW_USD_CAM_PERSPECTIVE = 0,
    BSW_USD_CAM_ORTHOGRAPHIC = 1
} BswUsdCameraProjection;

typedef enum BswUsdLightKind {
    BSW_USD_LIGHT_RECT = 0,
    BSW_USD_LIGHT_DISTANT = 1,
    BSW_USD_LIGHT_DOME = 2,
    BSW_USD_LIGHT_SPHERE = 3
} BswUsdLightKind;

typedef struct BswUsdBackendInfoC {
    uint32_t abi_version;
    uint32_t pxr_version; /* e.g. 2608 for 0.26.8 */
    const char* sdk_name;
    const char* sdk_version;
    uint8_t supports_materialx;
    uint8_t supports_hydra;
    uint8_t supports_plugin_discovery;
    uint8_t reserved;
} BswUsdBackendInfoC;

typedef struct BswUsdLoadOptionsC {
    uint32_t abi_version;
    uint8_t has_time_code;
    double time_code;
    uint8_t load_payloads;
    uint8_t traverse_instance_proxies;
    uint8_t extract_skel_time_samples;
    const char* const* population_mask;
    size_t population_mask_count;
} BswUsdLoadOptionsC;

typedef struct BswUsdStageMetricsC {
    const char* root_layer_id;
    const char* default_prim;
    const char* up_axis;
    uint8_t has_meters_per_unit;
    double meters_per_unit;
    uint8_t has_time_range;
    double start_time_code;
    double end_time_code;
    double time_codes_per_second;
    const char* const* composition_errors;
    size_t composition_error_count;
} BswUsdStageMetricsC;

typedef struct BswUsdPrimC {
    const char* path;
    const char* name;
    const char* parent_path;
    const char* type_name;
    uint8_t is_instance;
    uint8_t is_instance_proxy;
    uint8_t visible;
    double local_transform[16]; /* column-vector row-major [row*4 + col] */
    double world_transform[16]; /* column-vector row-major [row*4 + col] */
} BswUsdPrimC;

typedef struct BswUsdMeshC {
    const char* path;
    double world_transform[16];
    uint8_t visible;
    uint8_t double_sided;
    const char* orientation;
    const char* material_path;
    const float* points; /* 3 floats per point */
    size_t point_count;
    const int32_t* face_vertex_counts;
    size_t face_count;
    const int32_t* face_vertex_indices;
    size_t face_index_count;
    const uint32_t* triangle_indices;
    const uint32_t* triangle_corner_indices;
    size_t triangle_index_count;
    int32_t normals_interp;
    const float* normals; /* 3 floats per normal */
    size_t normal_count;
    const float* triangle_corner_normals; /* 3 floats * triangle_index_count when present */
    size_t triangle_corner_normal_count;
    int32_t st_interp;
    const float* st_uvs; /* 2 floats per uv */
    size_t st_uv_count;
    const float* triangle_corner_uvs; /* 2 floats * triangle_index_count when present */
    size_t triangle_corner_uv_count;
} BswUsdMeshC;

typedef struct BswUsdCameraC {
    const char* path;
    double world_transform[16];
    uint8_t visible;
    int32_t projection; /* BswUsdCameraProjection */
    float focal_length;
    float horizontal_aperture;
    float vertical_aperture;
    float horizontal_aperture_offset;
    float vertical_aperture_offset;
    float f_stop;
    float focus_distance;
    float near_clip;
    float far_clip;
} BswUsdCameraC;

typedef struct BswUsdTextureRefC {
    const char* asset_path;
    const char* resolved_path;
} BswUsdTextureRefC;

typedef struct BswUsdLightC {
    const char* path;
    double world_transform[16];
    uint8_t visible;
    int32_t kind; /* BswUsdLightKind */
    float color[3];
    float intensity;
    float exposure;
    uint8_t enable_color_temperature;
    float color_temperature;
    uint8_t normalize;
    float width;
    float height;
    float radius;
    float angle_deg;
    uint8_t treat_as_point;
    const char* texture_format;
    BswUsdTextureRefC texture_file;
} BswUsdLightC;

typedef struct BswUsdChannelVec3C {
    int32_t kind; /* BswUsdChannelKind */
    float value[3];
    BswUsdTextureRefC texture;
} BswUsdChannelVec3C;

typedef struct BswUsdChannelF32C {
    int32_t kind; /* BswUsdChannelKind */
    float value;
    BswUsdTextureRefC texture;
} BswUsdChannelF32C;

typedef struct BswUsdKeyValueC {
    const char* key;
    const char* value;
} BswUsdKeyValueC;

typedef struct BswUsdMaterialC {
    const char* path;
    uint8_t has_preview_surface;
    const char* preview_shader_path;
    BswUsdChannelVec3C diffuse_color;
    BswUsdChannelVec3C emissive_color;
    BswUsdChannelVec3C specular_color;
    BswUsdChannelF32C metallic;
    BswUsdChannelF32C roughness;
    BswUsdChannelF32C clearcoat;
    BswUsdChannelF32C clearcoat_roughness;
    BswUsdChannelF32C opacity;
    BswUsdChannelF32C opacity_threshold;
    BswUsdChannelF32C ior;
    BswUsdChannelVec3C normal;
    BswUsdChannelF32C occlusion;
    uint8_t has_materialx;
    const char* mtlx_render_context;
    const char* mtlx_shader_path;
    const char* mtlx_shader_id;
    const char* mtlx_node_def;
    const BswUsdKeyValueC* mtlx_inputs;
    size_t mtlx_input_count;
    const BswUsdTextureRefC* mtlx_textures;
    size_t mtlx_texture_count;
} BswUsdMaterialC;

typedef struct BswUsdSkelTimeSampleC {
    double time_code;
    const double* local_joint_transforms; /* joint_count * 16 */
    const double* skel_joint_transforms;  /* joint_count * 16 */
    const double* world_joint_transforms; /* joint_count * 16 */
    const double* skinning_transforms;    /* joint_count * 16 */
    size_t joint_matrix_count;
    const float* blend_shape_weights;
    size_t blend_shape_weight_count;
} BswUsdSkelTimeSampleC;

typedef struct BswUsdSkeletonC {
    const char* path;
    const char* const* joints;
    size_t joint_count;
    const int32_t* parent_indices;
    const double* bind_transforms;       /* joint_count * 16 */
    const double* rest_local_transforms; /* joint_count * 16 */
    const double* world_joint_transforms;/* joint_count * 16 */
    const char* const* blend_shape_order;
    size_t blend_shape_count;
    const BswUsdSkelTimeSampleC* time_samples;
    size_t time_sample_count;
} BswUsdSkeletonC;

typedef struct BswUsdSkinnedBindingC {
    const char* mesh_path;
    const char* skeleton_path;
    uint8_t is_rigidly_deformed;
    size_t influences_per_component;
    const int32_t* joint_indices;
    size_t joint_index_count;
    const float* joint_weights;
    size_t joint_weight_count;
    double geom_bind_transform[16];
    const char* skinning_method;
    const char* const* joint_order;
    size_t joint_order_count;
    const char* const* blend_shapes;
    size_t blend_shape_count;
} BswUsdSkinnedBindingC;

typedef struct BswUsdRenderSceneC {
    uint32_t abi_version;
    BswUsdStageMetricsC metrics;
    const BswUsdPrimC* prims;
    size_t prim_count;
    const BswUsdMeshC* meshes;
    size_t mesh_count;
    const BswUsdCameraC* cameras;
    size_t camera_count;
    const BswUsdLightC* lights;
    size_t light_count;
    const BswUsdMaterialC* materials;
    size_t material_count;
    const BswUsdSkeletonC* skeletons;
    size_t skeleton_count;
    const BswUsdSkinnedBindingC* skinned_bindings;
    size_t skinned_binding_count;
    void* opaque;
} BswUsdRenderSceneC;

BSW_USD_API uint32_t bsw_usd_abi_version(void);
BSW_USD_API BswUsdBackendInfoC bsw_usd_backend_info(void);
BSW_USD_API int32_t bsw_usd_load_render_scene(
    const char* path_utf8,
    const BswUsdLoadOptionsC* options,
    BswUsdRenderSceneC* out_scene,
    char** out_error_utf8
);
BSW_USD_API void bsw_usd_free_render_scene(BswUsdRenderSceneC* scene);
BSW_USD_API void bsw_usd_free_string(char* str);

#ifdef __cplusplus
}
#endif

#endif /* BSW_USD_C_ABI_H */
