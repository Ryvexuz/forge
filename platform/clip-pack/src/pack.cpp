// What lib.rs needs of the Animation Compression Library, without exceptions and C++ types.

#include <acl/compression/compress.h>
#include <acl/compression/track_array.h>
#include <acl/core/ansi_allocator.h>
#include <acl/decompression/decompress.h>

#include <cstdint>
#include <utility>

namespace {

acl::ansi_allocator allocator;

// Writes ten numbers for each joint: place, turn, size.
struct writer : acl::track_writer {
    double* out;

    void RTM_SIMD_CALL write_translation(uint32_t joint, rtm::vector4f_arg0 value) {
        put3(joint * 10, value);
    }
    void RTM_SIMD_CALL write_rotation(uint32_t joint, rtm::quatf_arg0 value) {
        float parts[4];
        rtm::quat_store(value, parts);
        for (int i = 0; i < 4; ++i) {
            out[joint * 10 + 3 + i] = parts[i];
        }
    }
    void RTM_SIMD_CALL write_scale(uint32_t joint, rtm::vector4f_arg0 value) {
        put3(joint * 10 + 7, value);
    }

private:
    void RTM_SIMD_CALL put3(uint32_t at, rtm::vector4f_arg0 value) {
        float parts[3];
        rtm::vector_store3(value, parts);
        for (int i = 0; i < 3; ++i) {
            out[at + i] = parts[i];
        }
    }
};

}  // namespace

extern "C" {

// `values` has ten numbers per joint for the first moment, then for the next, and so on. Returns null
// and says why in `problem`, which is never freed.
void* clip_pack_new(uint32_t joints, const int32_t* parents, const float* reach, float precision,
                    uint32_t moments, float rate, const float* values, uint32_t* size,
                    const char** problem) {
    acl::track_array_vqvf raw(allocator, joints);
    for (uint32_t joint = 0; joint < joints; ++joint) {
        acl::track_desc_transformf desc;
        desc.output_index = joint;
        desc.parent_index =
            parents[joint] < 0 ? acl::k_invalid_track_index : static_cast<uint32_t>(parents[joint]);
        desc.precision = precision;
        desc.shell_distance = reach[joint];
        auto track = acl::track_vqvf::make_reserve(desc, allocator, moments, rate);
        for (uint32_t moment = 0; moment < moments; ++moment) {
            const float* v = values + (static_cast<size_t>(moment) * joints + joint) * 10;
            track[moment] = rtm::vqv_set(rtm::quat_load(v + 3), rtm::vector_load3(v),
                                         rtm::vector_load3(v + 7));
        }
        raw[joint] = std::move(track);
    }
    // Whoever plays a clip knows itself whether it loops.
    raw.set_looping_policy(acl::sample_looping_policy::clamp);
    acl::compression_settings settings = acl::get_default_compression_settings();
    acl::output_stats stats;
    acl::compressed_tracks* packed = nullptr;
    const acl::error_result result =
        acl::compress_track_list(allocator, raw, settings, packed, stats);
    if (result.any() || packed == nullptr) {
        *problem = result.c_str();
        return nullptr;
    }
    *size = packed->get_size();
    return packed;
}

void clip_pack_free(void* packed, uint32_t size) { allocator.deallocate(packed, size); }

// `out` has room for ten numbers per joint.
void clip_pack_sample(const void* packed, float seconds, double* out) {
    acl::decompression_context<acl::default_transform_decompression_settings> context;
    if (!context.initialize(*static_cast<const acl::compressed_tracks*>(packed))) {
        return;
    }
    context.seek(seconds, acl::sample_rounding_policy::none);
    writer into;
    into.out = out;
    context.decompress_tracks(into);
}

}  // extern "C"
