#if !defined(_WIN32) && !defined(_GNU_SOURCE)
#  define _GNU_SOURCE
#endif
#define BSW_USD_BRIDGE_EXPORTS
#include "bsw_usd_c_abi.h"

#include <pxr/pxr.h>
#include <pxr/base/gf/camera.h>
#include <pxr/base/gf/matrix4d.h>
#include <pxr/base/gf/vec2f.h>
#include <pxr/base/gf/vec3f.h>
#include <pxr/base/plug/registry.h>
#include <pxr/base/tf/diagnosticMgr.h>
#include <pxr/base/tf/errorMark.h>
#include <pxr/base/tf/token.h>
#include <pxr/base/vt/array.h>
#include <pxr/base/vt/value.h>
#include <pxr/usd/sdf/assetPath.h>
#include <pxr/usd/sdf/layer.h>
#include <pxr/usd/sdf/path.h>
#include <pxr/usd/usd/prim.h>
#include <pxr/usd/usd/primRange.h>
#include <pxr/usd/usd/stage.h>
#include <pxr/usd/usd/stagePopulationMask.h>
#include <pxr/usd/usd/timeCode.h>
#include <pxr/usd/usdGeom/camera.h>
#include <pxr/usd/usdGeom/imageable.h>
#include <pxr/usd/usdGeom/mesh.h>
#include <pxr/usd/usdGeom/metrics.h>
#include <pxr/usd/usdGeom/primvar.h>
#include <pxr/usd/usdGeom/primvarsAPI.h>
#include <pxr/usd/usdGeom/tokens.h>
#include <pxr/usd/usdGeom/xformCache.h>
#include <pxr/usd/usdLux/distantLight.h>
#include <pxr/usd/usdLux/domeLight.h>
#include <pxr/usd/usdLux/lightAPI.h>
#include <pxr/usd/usdLux/rectLight.h>
#include <pxr/usd/usdLux/sphereLight.h>
#include <pxr/usd/usdShade/connectableAPI.h>
#include <pxr/usd/usdShade/material.h>
#include <pxr/usd/usdShade/materialBindingAPI.h>
#include <pxr/usd/usdShade/shader.h>
#include <pxr/usd/usdShade/tokens.h>
#include <pxr/usd/usdSkel/animQuery.h>
#include <pxr/usd/usdSkel/binding.h>
#include <pxr/usd/usdSkel/cache.h>
#include <pxr/usd/usdSkel/root.h>
#include <pxr/usd/usdSkel/skeleton.h>
#include <pxr/usd/usdSkel/skeletonQuery.h>
#include <pxr/usd/usdSkel/skinningQuery.h>
#include <pxr/usd/usdSkel/topology.h>

#include <algorithm>
#include <cmath>
#include <cstring>
#include <deque>
#include <mutex>
#include <set>
#include <sstream>
#include <string>
#include <thread>
#include <unordered_set>
#include <vector>

#if defined(_WIN32)
#  ifndef WIN32_LEAN_AND_MEAN
#    define WIN32_LEAN_AND_MEAN
#  endif
#  include <windows.h>
#else
#  include <dlfcn.h>
#  include <sys/stat.h>
#endif

PXR_NAMESPACE_USING_DIRECTIVE

namespace {

std::once_flag g_plug_init_once;

void ensure_plugins_registered() {
    std::call_once(g_plug_init_once, []() {
#if defined(_WIN32)
        HMODULE mod = nullptr;
        if (GetModuleHandleExA(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                reinterpret_cast<LPCSTR>(&ensure_plugins_registered),
                &mod) &&
            mod != nullptr) {
            char buf[MAX_PATH * 4];
            DWORD len = GetModuleFileNameA(mod, buf, static_cast<DWORD>(sizeof(buf)));
            if (len > 0 && len < sizeof(buf)) {
                std::string dir(buf, len);
                auto slash = dir.find_last_of("\\/");
                if (slash != std::string::npos) {
                    dir.resize(slash);
                    PlugRegistry::GetInstance().RegisterPlugins(dir + "\\usd");
                }
            }
        }
#else
        auto dir_exists = [](const std::string& p) -> bool {
            struct stat st {};
            return ::stat(p.c_str(), &st) == 0 && S_ISDIR(st.st_mode);
        };
        auto dirname_of = [](const std::string& p) -> std::string {
            const auto slash = p.find_last_of('/');
            return (slash == std::string::npos || slash == 0) ? std::string() : p.substr(0, slash);
        };

        std::vector<std::string> plug_paths;
        auto push_if_dir = [&](const std::string& p) {
            if (!p.empty() && dir_exists(p) &&
                std::find(plug_paths.begin(), plug_paths.end(), p) == plug_paths.end()) {
                plug_paths.push_back(p);
            }
        };

        // Locate the loaded OpenUSD runtime (`libusd_plug.so`) so plugins are discovered
        // relative to the SDK prefix even when the bridge `.so` lives in a sidecar directory
        // (e.g. `shared/native/bridges/openusd-native/`).
        Dl_info plug_info{};
        if (dladdr(reinterpret_cast<const void*>(&PlugRegistry::GetInstance), &plug_info) != 0 &&
            plug_info.dli_fname != nullptr && plug_info.dli_fname[0] != '\0') {
            const std::string lib_dir = dirname_of(plug_info.dli_fname);
            if (!lib_dir.empty()) {
                push_if_dir(lib_dir + "/usd");
                const std::string sdk_root = dirname_of(lib_dir);
                if (!sdk_root.empty()) {
                    push_if_dir(sdk_root + "/plugin/usd");
                }
            }
        }

        // Fallback: also probe beside the bridge shared library itself if plugins are co-located.
        Dl_info bridge_info{};
        if (dladdr(reinterpret_cast<const void*>(&ensure_plugins_registered), &bridge_info) != 0 &&
            bridge_info.dli_fname != nullptr && bridge_info.dli_fname[0] != '\0') {
            const std::string bridge_dir = dirname_of(bridge_info.dli_fname);
            if (!bridge_dir.empty()) {
                push_if_dir(bridge_dir + "/usd");
            }
        }

        if (!plug_paths.empty()) {
            PlugRegistry::GetInstance().RegisterPlugins(plug_paths);
        }
#endif
    });
}

char* dup_cstr(const std::string& s) {
    char* p = new char[s.size() + 1];
    std::memcpy(p, s.data(), s.size());
    p[s.size()] = '\0';
    return p;
}

class StringPool {
public:
    const char* intern(const std::string& s) {
        if (s.empty()) {
            return "";
        }
        storage_.push_back(s);
        return storage_.back().c_str();
    }

    const char* intern_opt(const std::string& s) {
        if (s.empty()) {
            return nullptr;
        }
        storage_.push_back(s);
        return storage_.back().c_str();
    }

private:
    std::deque<std::string> storage_;
};

struct SkelSampleStorage {
    std::vector<double> local_mats;
    std::vector<double> skel_mats;
    std::vector<double> world_mats;
    std::vector<double> skin_mats;
    std::vector<float> blend_weights;
};

struct SkeletonStorage {
    std::vector<const char*> joints;
    std::vector<int32_t> parents;
    std::vector<double> bind_mats;
    std::vector<double> rest_mats;
    std::vector<double> world_mats;
    std::vector<const char*> blend_order;
    std::vector<SkelSampleStorage> sample_bufs;
    std::vector<BswUsdSkelTimeSampleC> samples_c;
};

struct BindingStorage {
    std::vector<int32_t> joint_indices;
    std::vector<float> joint_weights;
    std::vector<const char*> joint_order;
    std::vector<const char*> blend_shapes;
};

struct MeshStorage {
    std::vector<float> points;
    std::vector<int32_t> face_counts;
    std::vector<int32_t> face_indices;
    std::vector<uint32_t> tri_indices;
    std::vector<uint32_t> tri_corners;
    std::vector<float> normals;
    std::vector<float> tri_normals;
    std::vector<float> st_uvs;
    std::vector<float> tri_uvs;
};

struct MaterialStorage {
    std::vector<BswUsdKeyValueC> mtlx_inputs;
    std::vector<BswUsdTextureRefC> mtlx_textures;
};

struct SceneStorage {
    StringPool strings;
    std::vector<const char*> comp_errors;
    std::vector<BswUsdPrimC> prims;
    std::deque<MeshStorage> mesh_bufs;
    std::vector<BswUsdMeshC> meshes;
    std::vector<BswUsdCameraC> cameras;
    std::vector<BswUsdLightC> lights;
    std::deque<MaterialStorage> mat_bufs;
    std::vector<BswUsdMaterialC> materials;
    std::deque<SkeletonStorage> skel_bufs;
    std::vector<BswUsdSkeletonC> skeletons;
    std::deque<BindingStorage> bind_bufs;
    std::vector<BswUsdSkinnedBindingC> bindings;
};

inline void mat4d_to_col_major_rows(const GfMatrix4d& m, double out[16]) {
    for (int r = 0; r < 4; ++r) {
        for (int c = 0; c < 4; ++c) {
            out[r * 4 + c] = m[c][r];
        }
    }
}

int32_t to_bsw_interp(const TfToken& interp) {
    if (interp == UsdGeomTokens->constant) return BSW_USD_INTERP_CONSTANT;
    if (interp == UsdGeomTokens->uniform) return BSW_USD_INTERP_UNIFORM;
    if (interp == UsdGeomTokens->varying) return BSW_USD_INTERP_VARYING;
    if (interp == UsdGeomTokens->vertex) return BSW_USD_INTERP_VERTEX;
    if (interp == UsdGeomTokens->faceVarying) return BSW_USD_INTERP_FACE_VARYING;
    return BSW_USD_INTERP_NONE;
}

bool decode_vec3_vt(const VtValue& val, std::vector<float>& out) {
    out.clear();
    if (val.IsEmpty()) return true;
    if (val.IsHolding<VtVec3fArray>()) {
        const auto& arr = val.UncheckedGet<VtVec3fArray>();
        out.reserve(arr.size() * 3);
        for (const auto& v : arr) {
            out.push_back(v[0]);
            out.push_back(v[1]);
            out.push_back(v[2]);
        }
        return true;
    }
    if (val.IsHolding<VtVec3dArray>()) {
        const auto& arr = val.UncheckedGet<VtVec3dArray>();
        out.reserve(arr.size() * 3);
        for (const auto& v : arr) {
            out.push_back(static_cast<float>(v[0]));
            out.push_back(static_cast<float>(v[1]));
            out.push_back(static_cast<float>(v[2]));
        }
        return true;
    }
    if (val.IsHolding<VtVec3hArray>()) {
        const auto& arr = val.UncheckedGet<VtVec3hArray>();
        out.reserve(arr.size() * 3);
        for (const auto& v : arr) {
            out.push_back(static_cast<float>(v[0]));
            out.push_back(static_cast<float>(v[1]));
            out.push_back(static_cast<float>(v[2]));
        }
        return true;
    }
    return false;
}

bool decode_vec2_vt(const VtValue& val, std::vector<float>& out) {
    out.clear();
    if (val.IsEmpty()) return true;
    if (val.IsHolding<VtVec2fArray>()) {
        const auto& arr = val.UncheckedGet<VtVec2fArray>();
        out.reserve(arr.size() * 2);
        for (const auto& v : arr) {
            out.push_back(v[0]);
            out.push_back(v[1]);
        }
        return true;
    }
    if (val.IsHolding<VtVec2dArray>()) {
        const auto& arr = val.UncheckedGet<VtVec2dArray>();
        out.reserve(arr.size() * 2);
        for (const auto& v : arr) {
            out.push_back(static_cast<float>(v[0]));
            out.push_back(static_cast<float>(v[1]));
        }
        return true;
    }
    if (val.IsHolding<VtVec2hArray>()) {
        const auto& arr = val.UncheckedGet<VtVec2hArray>();
        out.reserve(arr.size() * 2);
        for (const auto& v : arr) {
            out.push_back(static_cast<float>(v[0]));
            out.push_back(static_cast<float>(v[1]));
        }
        return true;
    }
    return false;
}

inline double orient2d(const double a[2], const double b[2], const double c[2]) {
    return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
}

inline bool point_in_tri_2d(
    const double p[2],
    const double a[2],
    const double b[2],
    const double c[2]) {
    return orient2d(a, b, p) >= -1e-12 &&
           orient2d(b, c, p) >= -1e-12 &&
           orient2d(c, a, p) >= -1e-12;
}

void emit_fan(
    const std::vector<std::pair<uint32_t, uint32_t>>& verts,
    std::vector<uint32_t>& tri_indices,
    std::vector<uint32_t>& tri_corners) {
    for (size_t i = 1; i + 1 < verts.size(); ++i) {
        tri_indices.push_back(verts[0].first);
        tri_indices.push_back(verts[i].first);
        tri_indices.push_back(verts[i + 1].first);
        tri_corners.push_back(verts[0].second);
        tri_corners.push_back(verts[i].second);
        tri_corners.push_back(verts[i + 1].second);
    }
}

void ear_clip_face(
    const std::vector<float>& points,
    const std::vector<std::pair<uint32_t, uint32_t>>& face_verts,
    std::vector<uint32_t>& tri_indices,
    std::vector<uint32_t>& tri_corners) {
    double nx = 0.0, ny = 0.0, nz = 0.0;
    const size_t count = face_verts.size();
    for (size_t i = 0; i < count; ++i) {
        const size_t ia = static_cast<size_t>(face_verts[i].first) * 3;
        const size_t ib = static_cast<size_t>(face_verts[(i + 1) % count].first) * 3;
        const double ax = points[ia], ay = points[ia + 1], az = points[ia + 2];
        const double bx = points[ib], by = points[ib + 1], bz = points[ib + 2];
        nx += (ay - by) * (az + bz);
        ny += (az - bz) * (ax + bx);
        nz += (ax - bx) * (ay + by);
    }
    const double aax = std::abs(nx), aay = std::abs(ny), aaz = std::abs(nz);
    if (aax < 1e-12 && aay < 1e-12 && aaz < 1e-12) {
        emit_fan(face_verts, tri_indices, tri_corners);
        return;
    }

    struct PolyVert {
        uint32_t vi;
        uint32_t ci;
        double xy[2];
    };
    std::vector<PolyVert> poly;
    poly.reserve(count);
    for (const auto& fv : face_verts) {
        const size_t idx = static_cast<size_t>(fv.first) * 3;
        const double x = points[idx], y = points[idx + 1], z = points[idx + 2];
        double u = 0.0, v = 0.0;
        if (aax >= aay && aax >= aaz) {
            if (nx >= 0.0) { u = y; v = z; } else { u = z; v = y; }
        } else if (aay >= aaz) {
            if (ny >= 0.0) { u = z; v = x; } else { u = x; v = z; }
        } else {
            if (nz >= 0.0) { u = x; v = y; } else { u = y; v = x; }
        }
        poly.push_back({fv.first, fv.second, {u, v}});
    }

    double area2 = 0.0;
    for (size_t i = 0; i < poly.size(); ++i) {
        const auto& p0 = poly[i].xy;
        const auto& p1 = poly[(i + 1) % poly.size()].xy;
        area2 += p0[0] * p1[1] - p1[0] * p0[1];
    }
    if (area2 < 0.0) {
        for (auto& pv : poly) {
            pv.xy[0] = -pv.xy[0];
        }
    }

    while (poly.size() > 3) {
        const size_t m = poly.size();
        bool clipped = false;
        for (size_t i = 0; i < m; ++i) {
            const size_t prev = (i + m - 1) % m;
            const size_t next = (i + 1) % m;
            if (orient2d(poly[prev].xy, poly[i].xy, poly[next].xy) <= 1e-12) {
                continue;
            }
            bool contains_other = false;
            for (size_t j = 0; j < m; ++j) {
                if (j != prev && j != i && j != next &&
                    point_in_tri_2d(poly[j].xy, poly[prev].xy, poly[i].xy, poly[next].xy)) {
                    contains_other = true;
                    break;
                }
            }
            if (contains_other) {
                continue;
            }
            tri_indices.push_back(poly[prev].vi);
            tri_indices.push_back(poly[i].vi);
            tri_indices.push_back(poly[next].vi);
            tri_corners.push_back(poly[prev].ci);
            tri_corners.push_back(poly[i].ci);
            tri_corners.push_back(poly[next].ci);
            poly.erase(poly.begin() + static_cast<ptrdiff_t>(i));
            clipped = true;
            break;
        }
        if (!clipped) {
            std::vector<std::pair<uint32_t, uint32_t>> rem;
            rem.reserve(poly.size());
            for (const auto& pv : poly) {
                rem.emplace_back(pv.vi, pv.ci);
            }
            emit_fan(rem, tri_indices, tri_corners);
            return;
        }
    }
    if (poly.size() == 3) {
        tri_indices.push_back(poly[0].vi);
        tri_indices.push_back(poly[1].vi);
        tri_indices.push_back(poly[2].vi);
        tri_corners.push_back(poly[0].ci);
        tri_corners.push_back(poly[1].ci);
        tri_corners.push_back(poly[2].ci);
    }
}

bool triangulate_mesh(
    const std::vector<float>& points,
    const std::vector<int32_t>& counts,
    const std::vector<int32_t>& indices,
    std::vector<uint32_t>& tri_indices,
    std::vector<uint32_t>& tri_corners,
    std::string& err) {
    const size_t point_count = points.size() / 3;
    int64_t expected_sum = 0;
    for (int32_t c : counts) expected_sum += c;
    if (expected_sum != static_cast<int64_t>(indices.size())) {
        std::ostringstream os;
        os << "sum of faceVertexCounts (" << expected_sum << ") != faceVertexIndices len ("
           << indices.size() << ")";
        err = os.str();
        return false;
    }
    for (int32_t idx : indices) {
        if (idx < 0 || static_cast<size_t>(idx) >= point_count) {
            std::ostringstream os;
            os << "faceVertexIndex " << idx << " out of bounds for " << point_count << " points";
            err = os.str();
            return false;
        }
    }
    size_t approx_tris = 0;
    for (int32_t c : counts) {
        if (c >= 3) approx_tris += static_cast<size_t>(c - 2);
    }
    tri_indices.reserve(approx_tris * 3);
    tri_corners.reserve(approx_tris * 3);

    size_t cursor = 0;
    for (int32_t c : counts) {
        if (c <= 0) continue;
        const size_t n = static_cast<size_t>(c);
        if (n < 3) {
            cursor += n;
            continue;
        }
        if (n == 3) {
            for (size_t k = 0; k < 3; ++k) {
                const size_t corner = cursor + k;
                tri_indices.push_back(static_cast<uint32_t>(indices[corner]));
                tri_corners.push_back(static_cast<uint32_t>(corner));
            }
            cursor += 3;
            continue;
        }
        std::vector<std::pair<uint32_t, uint32_t>> face_verts;
        face_verts.reserve(n);
        for (size_t k = 0; k < n; ++k) {
            const size_t corner = cursor + k;
            face_verts.emplace_back(static_cast<uint32_t>(indices[corner]), static_cast<uint32_t>(corner));
        }
        ear_clip_face(points, face_verts, tri_indices, tri_corners);
        cursor += n;
    }
    return true;
}

void expand_primvar(
    const std::vector<float>& vals,
    size_t stride,
    int32_t interp,
    const std::vector<int32_t>& counts,
    const std::vector<uint32_t>& tri_indices,
    const std::vector<uint32_t>& tri_corners,
    std::vector<float>& out) {
    out.clear();
    if (vals.empty() || interp == BSW_USD_INTERP_NONE) return;
    const size_t n_elems = vals.size() / stride;
    if (n_elems == 0) return;

    if (interp == BSW_USD_INTERP_CONSTANT) {
        out.reserve(tri_indices.size() * stride);
        for (size_t i = 0; i < tri_indices.size(); ++i) {
            for (size_t k = 0; k < stride; ++k) out.push_back(vals[k]);
        }
    } else if (interp == BSW_USD_INTERP_VERTEX || interp == BSW_USD_INTERP_VARYING) {
        out.reserve(tri_indices.size() * stride);
        for (uint32_t vi : tri_indices) {
            if (vi < n_elems) {
                const size_t base = static_cast<size_t>(vi) * stride;
                for (size_t k = 0; k < stride; ++k) out.push_back(vals[base + k]);
            }
        }
    } else if (interp == BSW_USD_INTERP_FACE_VARYING) {
        out.reserve(tri_corners.size() * stride);
        for (uint32_t ci : tri_corners) {
            if (ci < n_elems) {
                const size_t base = static_cast<size_t>(ci) * stride;
                for (size_t k = 0; k < stride; ++k) out.push_back(vals[base + k]);
            }
        }
    } else if (interp == BSW_USD_INTERP_UNIFORM) {
        out.reserve(tri_indices.size() * stride);
        for (size_t f = 0; f < counts.size(); ++f) {
            if (counts[f] < 3) continue;
            if (f >= n_elems) break;
            const size_t base = f * stride;
            const size_t tris = static_cast<size_t>(counts[f] - 2) * 3;
            for (size_t i = 0; i < tris; ++i) {
                for (size_t k = 0; k < stride; ++k) out.push_back(vals[base + k]);
            }
        }
    }
}

bool resolve_connected_texture(
    const UsdShadeInput& input,
    StringPool& strings,
    BswUsdTextureRefC& out_tex) {
    UsdShadeConnectableAPI source;
    TfToken source_name;
    UsdShadeAttributeType source_type;
    if (!UsdShadeConnectableAPI::GetConnectedSource(input, &source, &source_name, &source_type)) {
        return false;
    }
    UsdShadeShader tex_shader(source.GetPrim());
    if (!tex_shader) {
        return false;
    }
    TfToken shader_id;
    tex_shader.GetShaderId(&shader_id);
    if (shader_id != TfToken("UsdUVTexture") && shader_id != TfToken("image")) {
        return false;
    }
    UsdShadeInput file_in = tex_shader.GetInput(TfToken("file"));
    if (!file_in) {
        return false;
    }
    SdfAssetPath asset;
    if (!file_in.Get(&asset) || asset.GetAssetPath().empty()) {
        return false;
    }
    out_tex.asset_path = strings.intern(asset.GetAssetPath());
    out_tex.resolved_path = strings.intern_opt(asset.GetResolvedPath());
    return true;
}

BswUsdChannelVec3C read_vec3_channel(const UsdShadeShader& shader, const char* name, StringPool& strings) {
    BswUsdChannelVec3C ch{};
    ch.kind = BSW_USD_CHANNEL_UNSET;
    UsdShadeInput inp = shader.GetInput(TfToken(name));
    if (!inp) return ch;
    BswUsdTextureRefC tex{};
    if (resolve_connected_texture(inp, strings, tex)) {
        ch.kind = BSW_USD_CHANNEL_TEXTURE;
        ch.texture = tex;
        return ch;
    }
    VtValue v;
    if (inp.Get(&v) && v.IsHolding<GfVec3f>()) {
        const auto& c = v.UncheckedGet<GfVec3f>();
        ch.kind = BSW_USD_CHANNEL_VALUE;
        ch.value[0] = c[0];
        ch.value[1] = c[1];
        ch.value[2] = c[2];
    }
    return ch;
}

BswUsdChannelF32C read_f32_channel(const UsdShadeShader& shader, const char* name, StringPool& strings) {
    BswUsdChannelF32C ch{};
    ch.kind = BSW_USD_CHANNEL_UNSET;
    UsdShadeInput inp = shader.GetInput(TfToken(name));
    if (!inp) return ch;
    BswUsdTextureRefC tex{};
    if (resolve_connected_texture(inp, strings, tex)) {
        ch.kind = BSW_USD_CHANNEL_TEXTURE;
        ch.texture = tex;
        return ch;
    }
    VtValue v;
    if (inp.Get(&v)) {
        if (v.IsHolding<float>()) {
            ch.kind = BSW_USD_CHANNEL_VALUE;
            ch.value = v.UncheckedGet<float>();
        } else if (v.IsHolding<double>()) {
            ch.kind = BSW_USD_CHANNEL_VALUE;
            ch.value = static_cast<float>(v.UncheckedGet<double>());
        }
    }
    return ch;
}

void extract_material(const UsdShadeMaterial& mat, SceneStorage& store) {
    BswUsdMaterialC out{};
    out.path = store.strings.intern(mat.GetPrim().GetPath().GetString());
    store.mat_bufs.emplace_back();
    auto& mbuf = store.mat_bufs.back();

    // Try universal surface terminal first, then mtlx context
    UsdShadeShader surface = mat.ComputeSurfaceSource();
    if (surface) {
        TfToken sid;
        surface.GetShaderId(&sid);
        if (sid == TfToken("UsdPreviewSurface")) {
            out.has_preview_surface = 1;
            out.preview_shader_path = store.strings.intern(surface.GetPrim().GetPath().GetString());
            out.diffuse_color = read_vec3_channel(surface, "diffuseColor", store.strings);
            out.emissive_color = read_vec3_channel(surface, "emissiveColor", store.strings);
            out.specular_color = read_vec3_channel(surface, "specularColor", store.strings);
            out.metallic = read_f32_channel(surface, "metallic", store.strings);
            out.roughness = read_f32_channel(surface, "roughness", store.strings);
            out.clearcoat = read_f32_channel(surface, "clearcoat", store.strings);
            out.clearcoat_roughness = read_f32_channel(surface, "clearcoatRoughness", store.strings);
            out.opacity = read_f32_channel(surface, "opacity", store.strings);
            out.opacity_threshold = read_f32_channel(surface, "opacityThreshold", store.strings);
            out.ior = read_f32_channel(surface, "ior", store.strings);
            out.normal = read_vec3_channel(surface, "normal", store.strings);
            out.occlusion = read_f32_channel(surface, "occlusion", store.strings);
        } else if (sid.GetString().rfind("ND_", 0) == 0) {
            out.has_materialx = 1;
            out.mtlx_render_context = "";
            out.mtlx_shader_path = store.strings.intern(surface.GetPrim().GetPath().GetString());
            out.mtlx_shader_id = store.strings.intern(sid.GetString());
            out.mtlx_node_def = out.mtlx_shader_id;
        }
    }

    // Explicitly check "mtlx" render context
    UsdShadeShader mtlx_surface = mat.ComputeSurfaceSource(TfTokenVector{TfToken("mtlx")});
    if (mtlx_surface) {
        TfToken sid;
        mtlx_surface.GetShaderId(&sid);
        out.has_materialx = 1;
        out.mtlx_render_context = "mtlx";
        out.mtlx_shader_path = store.strings.intern(mtlx_surface.GetPrim().GetPath().GetString());
        out.mtlx_shader_id = store.strings.intern_opt(sid.GetString());
        out.mtlx_node_def = out.mtlx_shader_id;
        for (const auto& inp : mtlx_surface.GetInputs()) {
            VtValue v;
            if (inp.Get(&v)) {
                if (v.IsHolding<SdfAssetPath>()) {
                    const auto& ap = v.UncheckedGet<SdfAssetPath>();
                    if (!ap.GetAssetPath().empty()) {
                        mbuf.mtlx_textures.push_back({
                            store.strings.intern(ap.GetAssetPath()),
                            store.strings.intern_opt(ap.GetResolvedPath())
                        });
                    }
                }
                std::ostringstream os;
                os << v;
                mbuf.mtlx_inputs.push_back({
                    store.strings.intern(inp.GetBaseName().GetString()),
                    store.strings.intern(os.str())
                });
            }
        }
    }

    out.mtlx_inputs = mbuf.mtlx_inputs.data();
    out.mtlx_input_count = mbuf.mtlx_inputs.size();
    out.mtlx_textures = mbuf.mtlx_textures.data();
    out.mtlx_texture_count = mbuf.mtlx_textures.size();
    store.materials.push_back(out);
}

void extract_light_common(const UsdLuxLightAPI& api, UsdTimeCode tc, BswUsdLightC& out) {
    GfVec3f col(1.0f, 1.0f, 1.0f);
    api.GetColorAttr().Get(&col, tc);
    out.color[0] = col[0];
    out.color[1] = col[1];
    out.color[2] = col[2];
    float intensity = 1.0f;
    api.GetIntensityAttr().Get(&intensity, tc);
    out.intensity = intensity;
    float exposure = 0.0f;
    api.GetExposureAttr().Get(&exposure, tc);
    out.exposure = exposure;
    bool en_temp = false;
    api.GetEnableColorTemperatureAttr().Get(&en_temp, tc);
    out.enable_color_temperature = en_temp ? 1 : 0;
    float temp = 6500.0f;
    api.GetColorTemperatureAttr().Get(&temp, tc);
    out.color_temperature = temp;
    bool norm = false;
    api.GetNormalizeAttr().Get(&norm, tc);
    out.normalize = norm ? 1 : 0;
}

class ErrorCollector : public TfDiagnosticMgr::Delegate {
public:
    explicit ErrorCollector(std::vector<std::string>& out)
        : out_(out), owner_(std::this_thread::get_id()) {}
    void IssueError(const TfError& err) override {
        if (std::this_thread::get_id() == owner_) {
            out_.push_back(err.GetCommentary());
        }
    }
    void IssueFatalError(const TfCallContext&, const std::string& msg) override {
        if (std::this_thread::get_id() == owner_) {
            out_.push_back(msg);
        }
    }
    void IssueStatus(const TfStatus&) override {}
    void IssueWarning(const TfWarning&) override {}
private:
    std::vector<std::string>& out_;
    std::thread::id owner_;
};

} // namespace

extern "C" {

BSW_USD_API uint32_t bsw_usd_abi_version(void) {
    return BSW_USD_C_ABI_VERSION;
}

BSW_USD_API BswUsdBackendInfoC bsw_usd_backend_info(void) {
    ensure_plugins_registered();
    BswUsdBackendInfoC info{};
    info.abi_version = BSW_USD_C_ABI_VERSION;
    info.pxr_version = PXR_VERSION;
#if defined(_WIN32)
    info.sdk_name = "Pixar OpenUSD C++ (conda-forge win-64)";
#elif defined(__linux__)
    info.sdk_name = "Pixar OpenUSD C++ (linux-x86_64)";
#elif defined(__APPLE__)
    info.sdk_name = "Pixar OpenUSD C++ (macos)";
#else
    info.sdk_name = "Pixar OpenUSD C++";
#endif
    info.sdk_version = "26.08";
    info.supports_materialx = 1;
    info.supports_hydra = 1;
    info.supports_plugin_discovery = 1;
    return info;
}

BSW_USD_API int32_t bsw_usd_load_render_scene(
    const char* path_utf8,
    const BswUsdLoadOptionsC* options,
    BswUsdRenderSceneC* out_scene,
    char** out_error_utf8) {
    if (out_error_utf8) *out_error_utf8 = nullptr;
    if (!path_utf8 || !options || !out_scene) {
        if (out_error_utf8) *out_error_utf8 = dup_cstr("null pointer passed to bsw_usd_load_render_scene");
        return BSW_USD_ERR_INVALID_ARG;
    }
    if (options->abi_version != BSW_USD_C_ABI_VERSION) {
        if (out_error_utf8) *out_error_utf8 = dup_cstr("C ABI version mismatch");
        return BSW_USD_ERR_ABI_MISMATCH;
    }

    ensure_plugins_registered();
    std::memset(out_scene, 0, sizeof(*out_scene));

    std::vector<std::string> diag_errors;
    ErrorCollector collector(diag_errors);
    TfDiagnosticMgr::GetInstance().AddDelegate(&collector);

    UsdStage::InitialLoadSet load_set =
        options->load_payloads ? UsdStage::LoadAll : UsdStage::LoadNone;

    UsdStageRefPtr stage;
    if (options->population_mask && options->population_mask_count > 0) {
        UsdStagePopulationMask mask;
        for (size_t i = 0; i < options->population_mask_count; ++i) {
            if (options->population_mask[i]) {
                mask.Add(SdfPath(options->population_mask[i]));
            }
        }
        stage = UsdStage::OpenMasked(path_utf8, mask, load_set);
    } else {
        stage = UsdStage::Open(path_utf8, load_set);
    }

    if (!stage) {
        TfDiagnosticMgr::GetInstance().RemoveDelegate(&collector);
        std::string msg = "failed to open USD stage: ";
        msg += path_utf8;
        if (!diag_errors.empty()) {
            msg += " (" + diag_errors[0] + ")";
        }
        if (out_error_utf8) *out_error_utf8 = dup_cstr(msg);
        return BSW_USD_ERR_OPEN_FAILED;
    }

    auto* store = new SceneStorage();
    const UsdTimeCode tc =
        options->has_time_code ? UsdTimeCode(options->time_code) : UsdTimeCode::Default();

    UsdGeomXformCache xform_cache(tc);
    UsdShadeMaterialBindingAPI::BindingsCache binding_cache;
    UsdShadeMaterialBindingAPI::CollectionQueryCache coll_cache;

    std::unordered_set<std::string> seen_materials;
    std::vector<UsdSkelRoot> skel_roots;
    std::vector<UsdSkelSkeleton> standalone_skels;

    const Usd_PrimFlagsPredicate predicate = options->traverse_instance_proxies
        ? UsdTraverseInstanceProxies()
        : Usd_PrimFlagsPredicate(UsdPrimDefaultPredicate);

    for (const UsdPrim& prim : stage->Traverse(predicate)) {
        const std::string ppath = prim.GetPath().GetString();
        bool resets = false;
        const GfMatrix4d local_m = xform_cache.GetLocalTransformation(prim, &resets);
        const GfMatrix4d world_m = xform_cache.GetLocalToWorldTransform(prim);
        bool visible = true;
        if (UsdGeomImageable img{prim}) {
            visible = img.ComputeVisibility(tc) != UsdGeomTokens->invisible;
        }
        std::string parent_s;
        if (UsdPrim parent = prim.GetParent()) {
            const std::string ps = parent.GetPath().GetString();
            if (ps != "/") parent_s = ps;
        }

        BswUsdPrimC pc{};
        pc.path = store->strings.intern(ppath);
        pc.name = store->strings.intern(prim.GetName().GetString());
        pc.parent_path = store->strings.intern_opt(parent_s);
        pc.type_name = store->strings.intern(prim.GetTypeName().GetString());
        pc.is_instance = prim.IsInstance() ? 1 : 0;
        pc.is_instance_proxy = prim.IsInstanceProxy() ? 1 : 0;
        pc.visible = visible ? 1 : 0;
        mat4d_to_col_major_rows(local_m, pc.local_transform);
        mat4d_to_col_major_rows(world_m, pc.world_transform);
        store->prims.push_back(pc);

        if (UsdGeomMesh umesh{prim}) {
            store->mesh_bufs.emplace_back();
            auto& mbuf = store->mesh_bufs.back();

            VtValue pts_val;
            umesh.GetPointsAttr().Get(&pts_val, tc);
            decode_vec3_vt(pts_val, mbuf.points);

            VtIntArray counts_arr, indices_arr;
            umesh.GetFaceVertexCountsAttr().Get(&counts_arr, tc);
            umesh.GetFaceVertexIndicesAttr().Get(&indices_arr, tc);
            mbuf.face_counts.assign(counts_arr.begin(), counts_arr.end());
            mbuf.face_indices.assign(indices_arr.begin(), indices_arr.end());

            std::string topo_err;
            if (!triangulate_mesh(mbuf.points, mbuf.face_counts, mbuf.face_indices,
                                  mbuf.tri_indices, mbuf.tri_corners, topo_err)) {
                TfDiagnosticMgr::GetInstance().RemoveDelegate(&collector);
                delete store;
                if (out_error_utf8) *out_error_utf8 = dup_cstr(topo_err);
                return BSW_USD_ERR_TOPOLOGY;
            }

            int32_t normals_interp = BSW_USD_INTERP_NONE;
            UsdAttribute norm_attr = umesh.GetNormalsAttr();
            if (norm_attr && norm_attr.HasAuthoredValue()) {
                normals_interp = to_bsw_interp(umesh.GetNormalsInterpolation());
                VtValue nv;
                norm_attr.Get(&nv, tc);
                decode_vec3_vt(nv, mbuf.normals);
            } else {
                UsdGeomPrimvarsAPI pv_api(prim);
                if (UsdGeomPrimvar pv = pv_api.FindPrimvarWithInheritance(TfToken("normals"))) {
                    normals_interp = to_bsw_interp(pv.GetInterpolation());
                    VtValue nv;
                    pv.ComputeFlattened(&nv, tc);
                    decode_vec3_vt(nv, mbuf.normals);
                }
            }
            expand_primvar(mbuf.normals, 3, normals_interp, mbuf.face_counts,
                           mbuf.tri_indices, mbuf.tri_corners, mbuf.tri_normals);

            int32_t st_interp = BSW_USD_INTERP_NONE;
            UsdGeomPrimvarsAPI pv_api(prim);
            for (const char* uv_name : {"st", "uv"}) {
                if (UsdGeomPrimvar pv = pv_api.FindPrimvarWithInheritance(TfToken(uv_name))) {
                    st_interp = to_bsw_interp(pv.GetInterpolation());
                    VtValue uvv;
                    pv.ComputeFlattened(&uvv, tc);
                    decode_vec2_vt(uvv, mbuf.st_uvs);
                    break;
                }
            }
            expand_primvar(mbuf.st_uvs, 2, st_interp, mbuf.face_counts,
                           mbuf.tri_indices, mbuf.tri_corners, mbuf.tri_uvs);

            bool dbl = false;
            umesh.GetDoubleSidedAttr().Get(&dbl, tc);
            TfToken orient_tok;
            umesh.GetOrientationAttr().Get(&orient_tok, tc);
            const std::string orient_s = orient_tok.IsEmpty() ? "rightHanded" : orient_tok.GetString();

            std::string mat_path_s;
            if (UsdShadeMaterial bound = UsdShadeMaterialBindingAPI(prim).ComputeBoundMaterial(
                    &binding_cache, &coll_cache, UsdShadeTokens->allPurpose)) {
                mat_path_s = bound.GetPrim().GetPath().GetString();
                if (seen_materials.insert(mat_path_s).second) {
                    extract_material(bound, *store);
                }
            }

            BswUsdMeshC mc{};
            mc.path = pc.path;
            mat4d_to_col_major_rows(world_m, mc.world_transform);
            mc.visible = pc.visible;
            mc.double_sided = dbl ? 1 : 0;
            mc.orientation = store->strings.intern(orient_s);
            mc.material_path = store->strings.intern_opt(mat_path_s);
            mc.points = mbuf.points.data();
            mc.point_count = mbuf.points.size() / 3;
            mc.face_vertex_counts = mbuf.face_counts.data();
            mc.face_count = mbuf.face_counts.size();
            mc.face_vertex_indices = mbuf.face_indices.data();
            mc.face_index_count = mbuf.face_indices.size();
            mc.triangle_indices = mbuf.tri_indices.data();
            mc.triangle_corner_indices = mbuf.tri_corners.data();
            mc.triangle_index_count = mbuf.tri_indices.size();
            mc.normals_interp = normals_interp;
            mc.normals = mbuf.normals.data();
            mc.normal_count = mbuf.normals.size() / 3;
            mc.triangle_corner_normals = mbuf.tri_normals.data();
            mc.triangle_corner_normal_count = mbuf.tri_normals.size() / 3;
            mc.st_interp = st_interp;
            mc.st_uvs = mbuf.st_uvs.data();
            mc.st_uv_count = mbuf.st_uvs.size() / 2;
            mc.triangle_corner_uvs = mbuf.tri_uvs.data();
            mc.triangle_corner_uv_count = mbuf.tri_uvs.size() / 2;
            store->meshes.push_back(mc);
        }

        if (UsdShadeMaterial mat{prim}) {
            if (seen_materials.insert(ppath).second) {
                extract_material(mat, *store);
            }
        }

        if (UsdGeomCamera ucam{prim}) {
            GfCamera cam = ucam.GetCamera(tc);
            BswUsdCameraC cc{};
            cc.path = pc.path;
            mat4d_to_col_major_rows(world_m, cc.world_transform);
            cc.visible = pc.visible;
            cc.projection = (cam.GetProjection() == GfCamera::Orthographic)
                ? BSW_USD_CAM_ORTHOGRAPHIC : BSW_USD_CAM_PERSPECTIVE;
            cc.focal_length = cam.GetFocalLength();
            cc.horizontal_aperture = cam.GetHorizontalAperture();
            cc.vertical_aperture = cam.GetVerticalAperture();
            cc.horizontal_aperture_offset = cam.GetHorizontalApertureOffset();
            cc.vertical_aperture_offset = cam.GetVerticalApertureOffset();
            cc.f_stop = cam.GetFStop();
            cc.focus_distance = cam.GetFocusDistance();
            const GfRange1f clip = cam.GetClippingRange();
            cc.near_clip = clip.GetMin();
            cc.far_clip = clip.GetMax();
            store->cameras.push_back(cc);
        }

        if (UsdLuxRectLight rl{prim}) {
            BswUsdLightC lc{};
            lc.path = pc.path;
            mat4d_to_col_major_rows(world_m, lc.world_transform);
            lc.visible = pc.visible;
            lc.kind = BSW_USD_LIGHT_RECT;
            extract_light_common(UsdLuxLightAPI(prim), tc, lc);
            rl.GetWidthAttr().Get(&lc.width, tc);
            rl.GetHeightAttr().Get(&lc.height, tc);
            SdfAssetPath ap;
            if (rl.GetTextureFileAttr().Get(&ap, tc) && !ap.GetAssetPath().empty()) {
                lc.texture_file.asset_path = store->strings.intern(ap.GetAssetPath());
                lc.texture_file.resolved_path = store->strings.intern_opt(ap.GetResolvedPath());
            }
            store->lights.push_back(lc);
        } else if (UsdLuxDistantLight dl{prim}) {
            BswUsdLightC lc{};
            lc.path = pc.path;
            mat4d_to_col_major_rows(world_m, lc.world_transform);
            lc.visible = pc.visible;
            lc.kind = BSW_USD_LIGHT_DISTANT;
            extract_light_common(UsdLuxLightAPI(prim), tc, lc);
            dl.GetAngleAttr().Get(&lc.angle_deg, tc);
            store->lights.push_back(lc);
        } else if (UsdLuxDomeLight dome{prim}) {
            BswUsdLightC lc{};
            lc.path = pc.path;
            mat4d_to_col_major_rows(world_m, lc.world_transform);
            lc.visible = pc.visible;
            lc.kind = BSW_USD_LIGHT_DOME;
            extract_light_common(UsdLuxLightAPI(prim), tc, lc);
            SdfAssetPath ap;
            if (dome.GetTextureFileAttr().Get(&ap, tc) && !ap.GetAssetPath().empty()) {
                lc.texture_file.asset_path = store->strings.intern(ap.GetAssetPath());
                lc.texture_file.resolved_path = store->strings.intern_opt(ap.GetResolvedPath());
            }
            TfToken tfmt;
            if (dome.GetTextureFormatAttr().Get(&tfmt, tc) && !tfmt.IsEmpty()) {
                lc.texture_format = store->strings.intern(tfmt.GetString());
            }
            store->lights.push_back(lc);
        } else if (UsdLuxSphereLight sl{prim}) {
            BswUsdLightC lc{};
            lc.path = pc.path;
            mat4d_to_col_major_rows(world_m, lc.world_transform);
            lc.visible = pc.visible;
            lc.kind = BSW_USD_LIGHT_SPHERE;
            extract_light_common(UsdLuxLightAPI(prim), tc, lc);
            sl.GetRadiusAttr().Get(&lc.radius, tc);
            bool pt = false;
            sl.GetTreatAsPointAttr().Get(&pt, tc);
            lc.treat_as_point = pt ? 1 : 0;
            store->lights.push_back(lc);
        }

        if (UsdSkelRoot root{prim}) skel_roots.push_back(root);
        if (UsdSkelSkeleton skel{prim}) standalone_skels.push_back(skel);
    }

    UsdSkelCache skel_cache;
    std::unordered_set<std::string> seen_skels;
    auto push_skeleton = [&](const UsdSkelSkeleton& skel_prim) {
        const std::string spath = skel_prim.GetPath().GetString();
        if (!seen_skels.insert(spath).second) return;
        UsdSkelSkeletonQuery sq = skel_cache.GetSkelQuery(skel_prim);
        if (!sq) return;
        store->skel_bufs.emplace_back();
        auto& sbuf = store->skel_bufs.back();
        for (const auto& j : sq.GetJointOrder()) {
            sbuf.joints.push_back(store->strings.intern(j.GetString()));
        }
        const auto& topo = sq.GetTopology();
        for (size_t i = 0; i < topo.GetNumJoints(); ++i) {
            sbuf.parents.push_back(topo.GetParent(i));
        }
        VtMatrix4dArray bind_mats, rest_mats, world_mats;
        if (skel_prim.GetBindTransformsAttr().Get(&bind_mats)) {
            sbuf.bind_mats.resize(bind_mats.size() * 16);
            for (size_t i = 0; i < bind_mats.size(); ++i) {
                mat4d_to_col_major_rows(bind_mats[i], &sbuf.bind_mats[i * 16]);
            }
        }
        if (skel_prim.GetRestTransformsAttr().Get(&rest_mats)) {
            sbuf.rest_mats.resize(rest_mats.size() * 16);
            for (size_t i = 0; i < rest_mats.size(); ++i) {
                mat4d_to_col_major_rows(rest_mats[i], &sbuf.rest_mats[i * 16]);
            }
        }
        if (sq.ComputeJointWorldTransforms(&world_mats, &xform_cache)) {
            sbuf.world_mats.resize(world_mats.size() * 16);
            for (size_t i = 0; i < world_mats.size(); ++i) {
                mat4d_to_col_major_rows(world_mats[i], &sbuf.world_mats[i * 16]);
            }
        }
        if (options->extract_skel_time_samples) {
            if (UsdSkelAnimQuery aq = sq.GetAnimQuery()) {
                for (const auto& bs : aq.GetBlendShapeOrder()) {
                    sbuf.blend_order.push_back(store->strings.intern(bs.GetString()));
                }
                std::vector<double> ts, bts;
                aq.GetJointTransformTimeSamples(&ts);
                aq.GetBlendShapeWeightTimeSamples(&bts);
                std::set<double> times(ts.begin(), ts.end());
                times.insert(bts.begin(), bts.end());
                for (double t : times) {
                    sbuf.sample_bufs.emplace_back();
                    auto& sb = sbuf.sample_bufs.back();
                    UsdTimeCode stc(t);
                    UsdGeomXformCache sxc(stc);
                    VtMatrix4dArray lm, sm, wm, skm;
                    if (sq.ComputeJointLocalTransforms(&lm, stc)) {
                        sb.local_mats.resize(lm.size() * 16);
                        for (size_t i = 0; i < lm.size(); ++i) mat4d_to_col_major_rows(lm[i], &sb.local_mats[i * 16]);
                    }
                    if (sq.ComputeJointSkelTransforms(&sm, stc)) {
                        sb.skel_mats.resize(sm.size() * 16);
                        for (size_t i = 0; i < sm.size(); ++i) mat4d_to_col_major_rows(sm[i], &sb.skel_mats[i * 16]);
                    }
                    if (sq.ComputeJointWorldTransforms(&wm, &sxc)) {
                        sb.world_mats.resize(wm.size() * 16);
                        for (size_t i = 0; i < wm.size(); ++i) mat4d_to_col_major_rows(wm[i], &sb.world_mats[i * 16]);
                    }
                    if (sq.ComputeSkinningTransforms(&skm, stc)) {
                        sb.skin_mats.resize(skm.size() * 16);
                        for (size_t i = 0; i < skm.size(); ++i) mat4d_to_col_major_rows(skm[i], &sb.skin_mats[i * 16]);
                    }
                    VtFloatArray bw;
                    if (aq.ComputeBlendShapeWeights(&bw, stc)) {
                        sb.blend_weights.assign(bw.begin(), bw.end());
                    }
                    BswUsdSkelTimeSampleC sc{};
                    sc.time_code = t;
                    sc.local_joint_transforms = sb.local_mats.data();
                    sc.skel_joint_transforms = sb.skel_mats.data();
                    sc.world_joint_transforms = sb.world_mats.data();
                    sc.skinning_transforms = sb.skin_mats.data();
                    sc.joint_matrix_count = lm.size();
                    sc.blend_shape_weights = sb.blend_weights.data();
                    sc.blend_shape_weight_count = sb.blend_weights.size();
                    sbuf.samples_c.push_back(sc);
                }
            }
        }
        BswUsdSkeletonC sc{};
        sc.path = store->strings.intern(spath);
        sc.joints = sbuf.joints.data();
        sc.joint_count = sbuf.joints.size();
        sc.parent_indices = sbuf.parents.data();
        sc.bind_transforms = sbuf.bind_mats.data();
        sc.rest_local_transforms = sbuf.rest_mats.data();
        sc.world_joint_transforms = sbuf.world_mats.data();
        sc.blend_shape_order = sbuf.blend_order.data();
        sc.blend_shape_count = sbuf.blend_order.size();
        sc.time_samples = sbuf.samples_c.data();
        sc.time_sample_count = sbuf.samples_c.size();
        store->skeletons.push_back(sc);
    };

    for (const auto& root : skel_roots) {
        skel_cache.Populate(root, predicate);
        std::vector<UsdSkelBinding> bindings;
        skel_cache.ComputeSkelBindings(root, &bindings, predicate);
        for (const auto& b : bindings) {
            push_skeleton(b.GetSkeleton());
            const std::string spath = b.GetSkeleton().GetPath().GetString();
            for (const auto& sq : b.GetSkinningTargets()) {
                store->bind_bufs.emplace_back();
                auto& bbuf = store->bind_bufs.back();
                VtIntArray ji;
                VtFloatArray jw;
                if (auto p = sq.GetJointIndicesPrimvar()) p.ComputeFlattened(&ji, tc);
                if (auto p = sq.GetJointWeightsPrimvar()) p.ComputeFlattened(&jw, tc);
                bbuf.joint_indices.assign(ji.begin(), ji.end());
                bbuf.joint_weights.assign(jw.begin(), jw.end());
                VtTokenArray jo, bs;
                if (sq.GetJointOrder(&jo)) {
                    for (const auto& t : jo) bbuf.joint_order.push_back(store->strings.intern(t.GetString()));
                }
                if (sq.GetBlendShapeOrder(&bs)) {
                    for (const auto& t : bs) bbuf.blend_shapes.push_back(store->strings.intern(t.GetString()));
                }
                BswUsdSkinnedBindingC bc{};
                bc.mesh_path = store->strings.intern(sq.GetPrim().GetPath().GetString());
                bc.skeleton_path = store->strings.intern(spath);
                bc.is_rigidly_deformed = sq.IsRigidlyDeformed() ? 1 : 0;
                bc.influences_per_component = static_cast<size_t>(sq.GetNumInfluencesPerComponent());
                bc.joint_indices = bbuf.joint_indices.data();
                bc.joint_index_count = bbuf.joint_indices.size();
                bc.joint_weights = bbuf.joint_weights.data();
                bc.joint_weight_count = bbuf.joint_weights.size();
                mat4d_to_col_major_rows(sq.GetGeomBindTransform(tc), bc.geom_bind_transform);
                bc.skinning_method = store->strings.intern(sq.GetSkinningMethod().GetString());
                bc.joint_order = bbuf.joint_order.data();
                bc.joint_order_count = bbuf.joint_order.size();
                bc.blend_shapes = bbuf.blend_shapes.data();
                bc.blend_shape_count = bbuf.blend_shapes.size();
                store->bindings.push_back(bc);
            }
        }
    }
    for (const auto& skel : standalone_skels) {
        push_skeleton(skel);
    }

    TfDiagnosticMgr::GetInstance().RemoveDelegate(&collector);

    for (const auto& ce : stage->GetCompositionErrors()) {
        if (ce) {
            store->comp_errors.push_back(store->strings.intern(ce->ToString()));
        }
    }
    for (const auto& de : diag_errors) {
        store->comp_errors.push_back(store->strings.intern(de));
    }

    out_scene->abi_version = BSW_USD_C_ABI_VERSION;
    out_scene->metrics.root_layer_id = store->strings.intern(stage->GetRootLayer()->GetIdentifier());
    out_scene->metrics.default_prim = stage->HasDefaultPrim()
        ? store->strings.intern(stage->GetDefaultPrim().GetName().GetString())
        : nullptr;
    TfToken up = UsdGeomGetStageUpAxis(stage);
    out_scene->metrics.up_axis = store->strings.intern_opt(up.GetString());
    if (UsdGeomStageHasAuthoredMetersPerUnit(stage)) {
        out_scene->metrics.has_meters_per_unit = 1;
        out_scene->metrics.meters_per_unit = UsdGeomGetStageMetersPerUnit(stage);
    }
    if (stage->HasAuthoredTimeCodeRange()) {
        out_scene->metrics.has_time_range = 1;
        out_scene->metrics.start_time_code = stage->GetStartTimeCode();
        out_scene->metrics.end_time_code = stage->GetEndTimeCode();
        out_scene->metrics.time_codes_per_second = stage->GetTimeCodesPerSecond();
    }
    out_scene->metrics.composition_errors = store->comp_errors.data();
    out_scene->metrics.composition_error_count = store->comp_errors.size();

    out_scene->prims = store->prims.data();
    out_scene->prim_count = store->prims.size();
    out_scene->meshes = store->meshes.data();
    out_scene->mesh_count = store->meshes.size();
    out_scene->cameras = store->cameras.data();
    out_scene->camera_count = store->cameras.size();
    out_scene->lights = store->lights.data();
    out_scene->light_count = store->lights.size();
    out_scene->materials = store->materials.data();
    out_scene->material_count = store->materials.size();
    out_scene->skeletons = store->skeletons.data();
    out_scene->skeleton_count = store->skeletons.size();
    out_scene->skinned_bindings = store->bindings.data();
    out_scene->skinned_binding_count = store->bindings.size();
    out_scene->opaque = store;

    return BSW_USD_OK;
}

BSW_USD_API void bsw_usd_free_render_scene(BswUsdRenderSceneC* scene) {
    if (!scene) return;
    auto* store = static_cast<SceneStorage*>(scene->opaque);
    delete store;
    std::memset(scene, 0, sizeof(*scene));
}

BSW_USD_API void bsw_usd_free_string(char* str) {
    delete[] str;
}

} // extern "C"
