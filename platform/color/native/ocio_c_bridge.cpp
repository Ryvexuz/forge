// Thin, exception-safe C-ABI bridge around OpenColorIO 2.6.0 (`OCIO_NAMESPACE`).
// Every extern "C" entrypoint catches all C++ exceptions into a thread-local
// error buffer (`bsw_ocio_last_error`) and returns explicit status codes.

#include <OpenColorIO/OpenColorIO.h>

#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <exception>
#include <limits>
#include <memory>
#include <string>

namespace OCIO = OCIO_NAMESPACE;

#if defined(_WIN32)
#define BSW_OCIO_API extern "C" __declspec(dllexport)
#else
#define BSW_OCIO_API extern "C" __attribute__((visibility("default")))
#endif

namespace {

enum BswOcioStatus : int32_t {
    BSW_OCIO_OK = 0,
    BSW_OCIO_ERR_INVALID_ARG = 1,
    BSW_OCIO_ERR_MISSING_FILE = 2,
    BSW_OCIO_ERR_OCIO = 3,
    BSW_OCIO_ERR_INTERNAL = 4,
};

constexpr size_t kMaxPathBytes = 4096;
constexpr int64_t kMaxImageDim = 16384;
constexpr uint64_t kMaxBufferPixels = 67108864ULL;

thread_local std::string g_last_error;

void clear_error() noexcept {
    g_last_error.clear();
}

void set_error(const char* msg) noexcept {
    try {
        g_last_error.assign(msg ? msg : "unknown error");
    } catch (...) {
        // Never allow allocation errors while recording an error message to escape C ABI.
    }
}

bool validate_nonempty_cstr(const char* s, size_t max_len, const char* label) noexcept {
    if (!s || s[0] == '\0') {
        set_error(label ? label : "null or empty string argument");
        return false;
    }
    const size_t len = strnlen(s, max_len + 1);
    if (len > max_len) {
        set_error("string argument exceeds maximum bounded length");
        return false;
    }
    for (size_t i = 0; i < len; ++i) {
        const unsigned char ch = static_cast<unsigned char>(s[i]);
        if (ch < 0x20 || ch == 0x7F) {
            set_error("string argument contains forbidden control character");
            return false;
        }
    }
    return true;
}

bool validate_bounded_path(const char* path) noexcept {
    if (!validate_nonempty_cstr(path, kMaxPathBytes, "path must not be null or empty")) {
        return false;
    }
    // Reject UNC network prefixes (`\\server\share` or `//server/share`).
    if ((path[0] == '\\' && path[1] == '\\') || (path[0] == '/' && path[1] == '/')) {
        set_error("UNC paths are rejected by OCIO bridge");
        return false;
    }
    // Reject any `..` traversal segment.
    const char* p = path;
    while (*p != '\0') {
        while (*p == '/' || *p == '\\') {
            ++p;
        }
        if (*p == '\0') {
            break;
        }
        const char* seg_start = p;
        while (*p != '\0' && *p != '/' && *p != '\\') {
            ++p;
        }
        const size_t seg_len = static_cast<size_t>(p - seg_start);
        if (seg_len == 2 && seg_start[0] == '.' && seg_start[1] == '.') {
            set_error("parent directory traversal (`..`) is rejected by OCIO bridge");
            return false;
        }
    }
    return true;
}

bool map_direction(int32_t direction, OCIO::TransformDirection* out_dir) noexcept {
    if (direction == 0) {
        *out_dir = OCIO::TRANSFORM_DIR_FORWARD;
        return true;
    }
    if (direction == 1) {
        *out_dir = OCIO::TRANSFORM_DIR_INVERSE;
        return true;
    }
    set_error("invalid transform direction (expected 0=forward or 1=inverse)");
    return false;
}

bool map_interpolation(int32_t interp, OCIO::Interpolation* out_interp) noexcept {
    switch (interp) {
        case 0:
            *out_interp = OCIO::INTERP_DEFAULT;
            return true;
        case 1:
            *out_interp = OCIO::INTERP_NEAREST;
            return true;
        case 2:
            *out_interp = OCIO::INTERP_LINEAR;
            return true;
        case 3:
            *out_interp = OCIO::INTERP_TETRAHEDRAL;
            return true;
        case 4:
            *out_interp = OCIO::INTERP_BEST;
            return true;
        default:
            set_error("invalid LUT interpolation mode");
            return false;
    }
}

bool map_exposure_style(int32_t style, OCIO::ExposureContrastStyle* out_style) noexcept {
    switch (style) {
        case 0:
            *out_style = OCIO::EXPOSURE_CONTRAST_LINEAR;
            return true;
        case 1:
            *out_style = OCIO::EXPOSURE_CONTRAST_VIDEO;
            return true;
        case 2:
            *out_style = OCIO::EXPOSURE_CONTRAST_LOGARITHMIC;
            return true;
        default:
            set_error("invalid ExposureContrastStyle");
            return false;
    }
}

template <typename Fn>
int32_t guard_call(Fn&& fn) noexcept {
    clear_error();
    try {
        return fn();
    } catch (const OCIO::ExceptionMissingFile& e) {
        set_error(e.what());
        return BSW_OCIO_ERR_MISSING_FILE;
    } catch (const OCIO::Exception& e) {
        set_error(e.what());
        return BSW_OCIO_ERR_OCIO;
    } catch (const std::exception& e) {
        set_error(e.what());
        return BSW_OCIO_ERR_INTERNAL;
    } catch (...) {
        set_error("unknown C++ exception in OpenColorIO bridge");
        return BSW_OCIO_ERR_INTERNAL;
    }
}

}  // namespace

struct BswOcioConfig {
    OCIO::ConstConfigRcPtr ptr;
};

struct BswOcioProcessor {
    OCIO::ConstProcessorRcPtr ptr;
};

struct BswOcioCpuProcessor {
    OCIO::ConstCPUProcessorRcPtr ptr;
};

BSW_OCIO_API const char* bsw_ocio_last_error(void) {
    return g_last_error.c_str();
}

BSW_OCIO_API const char* bsw_ocio_version(void) {
    try {
        return OCIO::GetVersion();
    } catch (...) {
        return "";
    }
}

BSW_OCIO_API int32_t bsw_ocio_version_hex(void) {
    try {
        return static_cast<int32_t>(OCIO::GetVersionHex());
    } catch (...) {
        return 0;
    }
}

BSW_OCIO_API int32_t bsw_ocio_config_create_raw(BswOcioConfig** out_cfg) {
    if (!out_cfg) {
        set_error("out_cfg is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_cfg = nullptr;
    return guard_call([&]() -> int32_t {
        OCIO::ConstConfigRcPtr cfg = OCIO::Config::CreateRaw();
        if (!cfg) {
            set_error("OCIO::Config::CreateRaw returned null");
            return BSW_OCIO_ERR_OCIO;
        }
        auto holder = std::make_unique<BswOcioConfig>();
        holder->ptr = std::move(cfg);
        *out_cfg = holder.release();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_from_builtin(const char* name, BswOcioConfig** out_cfg) {
    if (!out_cfg) {
        set_error("out_cfg is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_cfg = nullptr;
    if (!validate_nonempty_cstr(name, 512, "builtin config name must not be empty")) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        OCIO::ConstConfigRcPtr cfg = OCIO::Config::CreateFromBuiltinConfig(name);
        if (!cfg) {
            set_error("OCIO::Config::CreateFromBuiltinConfig returned null");
            return BSW_OCIO_ERR_OCIO;
        }
        auto holder = std::make_unique<BswOcioConfig>();
        holder->ptr = std::move(cfg);
        *out_cfg = holder.release();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_from_file(const char* path, BswOcioConfig** out_cfg) {
    if (!out_cfg) {
        set_error("out_cfg is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_cfg = nullptr;
    if (!validate_bounded_path(path)) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        OCIO::ConstConfigRcPtr cfg = OCIO::Config::CreateFromFile(path);
        if (!cfg) {
            set_error("OCIO::Config::CreateFromFile returned null");
            return BSW_OCIO_ERR_OCIO;
        }
        auto holder = std::make_unique<BswOcioConfig>();
        holder->ptr = std::move(cfg);
        *out_cfg = holder.release();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API void bsw_ocio_config_destroy(BswOcioConfig* cfg) {
    try {
        delete cfg;
    } catch (...) {
    }
}

BSW_OCIO_API int32_t bsw_ocio_config_validate(const BswOcioConfig* cfg) {
    if (!cfg || !cfg->ptr) {
        set_error("config handle is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        cfg->ptr->validate();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_cache_id(const BswOcioConfig* cfg, const char** out_id) {
    if (!cfg || !cfg->ptr || !out_id) {
        set_error("invalid argument to get_cache_id");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_id = nullptr;
    return guard_call([&]() -> int32_t {
        *out_id = cfg->ptr->getCacheID();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_num_color_spaces(const BswOcioConfig* cfg, int32_t* out_count) {
    if (!cfg || !cfg->ptr || !out_count) {
        set_error("invalid argument to get_num_color_spaces");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_count = 0;
    return guard_call([&]() -> int32_t {
        *out_count = static_cast<int32_t>(cfg->ptr->getNumColorSpaces());
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_color_space_name(
    const BswOcioConfig* cfg,
    int32_t index,
    const char** out_name
) {
    if (!cfg || !cfg->ptr || !out_name) {
        set_error("invalid argument to get_color_space_name");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_name = nullptr;
    return guard_call([&]() -> int32_t {
        const int count = cfg->ptr->getNumColorSpaces();
        if (index < 0 || index >= count) {
            set_error("color space index out of range");
            return BSW_OCIO_ERR_INVALID_ARG;
        }
        const char* name = cfg->ptr->getColorSpaceNameByIndex(static_cast<int>(index));
        *out_name = name ? name : "";
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_num_displays(const BswOcioConfig* cfg, int32_t* out_count) {
    if (!cfg || !cfg->ptr || !out_count) {
        set_error("invalid argument to get_num_displays");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_count = 0;
    return guard_call([&]() -> int32_t {
        *out_count = static_cast<int32_t>(cfg->ptr->getNumDisplays());
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_display_name(
    const BswOcioConfig* cfg,
    int32_t index,
    const char** out_name
) {
    if (!cfg || !cfg->ptr || !out_name) {
        set_error("invalid argument to get_display_name");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_name = nullptr;
    return guard_call([&]() -> int32_t {
        const int count = cfg->ptr->getNumDisplays();
        if (index < 0 || index >= count) {
            set_error("display index out of range");
            return BSW_OCIO_ERR_INVALID_ARG;
        }
        const char* name = cfg->ptr->getDisplay(static_cast<int>(index));
        *out_name = name ? name : "";
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_default_display(const BswOcioConfig* cfg, const char** out_name) {
    if (!cfg || !cfg->ptr || !out_name) {
        set_error("invalid argument to get_default_display");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_name = nullptr;
    return guard_call([&]() -> int32_t {
        const char* name = cfg->ptr->getDefaultDisplay();
        *out_name = name ? name : "";
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_num_views(
    const BswOcioConfig* cfg,
    const char* display,
    int32_t* out_count
) {
    if (!cfg || !cfg->ptr || !out_count) {
        set_error("invalid argument to get_num_views");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (!validate_nonempty_cstr(display, 256, "display name must not be empty")) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_count = 0;
    return guard_call([&]() -> int32_t {
        *out_count = static_cast<int32_t>(cfg->ptr->getNumViews(display));
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_view_name(
    const BswOcioConfig* cfg,
    const char* display,
    int32_t index,
    const char** out_name
) {
    if (!cfg || !cfg->ptr || !out_name) {
        set_error("invalid argument to get_view_name");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (!validate_nonempty_cstr(display, 256, "display name must not be empty")) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_name = nullptr;
    return guard_call([&]() -> int32_t {
        const int count = cfg->ptr->getNumViews(display);
        if (index < 0 || index >= count) {
            set_error("view index out of range");
            return BSW_OCIO_ERR_INVALID_ARG;
        }
        const char* name = cfg->ptr->getView(display, static_cast<int>(index));
        *out_name = name ? name : "";
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_default_view(
    const BswOcioConfig* cfg,
    const char* display,
    const char** out_name
) {
    if (!cfg || !cfg->ptr || !out_name) {
        set_error("invalid argument to get_default_view");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (!validate_nonempty_cstr(display, 256, "display name must not be empty")) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_name = nullptr;
    return guard_call([&]() -> int32_t {
        const char* name = cfg->ptr->getDefaultView(display);
        *out_name = name ? name : "";
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_processor_colorspace(
    const BswOcioConfig* cfg,
    const char* src_name,
    const char* dst_name,
    BswOcioProcessor** out_proc
) {
    if (!out_proc) {
        set_error("out_proc is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_proc = nullptr;
    if (!cfg || !cfg->ptr) {
        set_error("config handle is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (!validate_nonempty_cstr(src_name, 256, "src color space name must not be empty") ||
        !validate_nonempty_cstr(dst_name, 256, "dst color space name must not be empty")) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        OCIO::ConstProcessorRcPtr proc = cfg->ptr->getProcessor(src_name, dst_name);
        if (!proc) {
            set_error("getProcessor(colorspace) returned null");
            return BSW_OCIO_ERR_OCIO;
        }
        auto holder = std::make_unique<BswOcioProcessor>();
        holder->ptr = std::move(proc);
        *out_proc = holder.release();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_processor_display_view(
    const BswOcioConfig* cfg,
    const char* src_name,
    const char* display,
    const char* view,
    int32_t direction,
    BswOcioProcessor** out_proc
) {
    if (!out_proc) {
        set_error("out_proc is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_proc = nullptr;
    if (!cfg || !cfg->ptr) {
        set_error("config handle is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (!validate_nonempty_cstr(src_name, 256, "src color space name must not be empty") ||
        !validate_nonempty_cstr(display, 256, "display name must not be empty") ||
        !validate_nonempty_cstr(view, 256, "view name must not be empty")) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    OCIO::TransformDirection dir = OCIO::TRANSFORM_DIR_FORWARD;
    if (!map_direction(direction, &dir)) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        OCIO::DisplayViewTransformRcPtr dvt = OCIO::DisplayViewTransform::Create();
        dvt->setSrc(src_name);
        dvt->setDisplay(display);
        dvt->setView(view);
        dvt->setDirection(dir);
        OCIO::ConstProcessorRcPtr proc = cfg->ptr->getProcessor(dvt);
        if (!proc) {
            set_error("getProcessor(DisplayViewTransform) returned null");
            return BSW_OCIO_ERR_OCIO;
        }
        auto holder = std::make_unique<BswOcioProcessor>();
        holder->ptr = std::move(proc);
        *out_proc = holder.release();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_processor_file_transform(
    const BswOcioConfig* cfg,
    const char* src_path,
    const char* cccid,
    int32_t interpolation,
    int32_t direction,
    BswOcioProcessor** out_proc
) {
    if (!out_proc) {
        set_error("out_proc is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_proc = nullptr;
    if (!cfg || !cfg->ptr) {
        set_error("config handle is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (!validate_bounded_path(src_path)) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (cccid && cccid[0] != '\0' && !validate_nonempty_cstr(cccid, 256, "invalid cccid")) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    OCIO::Interpolation interp = OCIO::INTERP_DEFAULT;
    if (!map_interpolation(interpolation, &interp)) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    OCIO::TransformDirection dir = OCIO::TRANSFORM_DIR_FORWARD;
    if (!map_direction(direction, &dir)) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        OCIO::FileTransformRcPtr ft = OCIO::FileTransform::Create();
        ft->setSrc(src_path);
        if (cccid && cccid[0] != '\0') {
            ft->setCCCId(cccid);
        }
        ft->setInterpolation(interp);
        ft->setDirection(dir);
        OCIO::ConstProcessorRcPtr proc = cfg->ptr->getProcessor(ft);
        if (!proc) {
            set_error("getProcessor(FileTransform) returned null");
            return BSW_OCIO_ERR_OCIO;
        }
        auto holder = std::make_unique<BswOcioProcessor>();
        holder->ptr = std::move(proc);
        *out_proc = holder.release();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_config_get_processor_exposure_contrast(
    const BswOcioConfig* cfg,
    int32_t style,
    double exposure,
    double contrast,
    double gamma,
    double pivot,
    int32_t exposure_dynamic,
    int32_t contrast_dynamic,
    int32_t gamma_dynamic,
    int32_t direction,
    BswOcioProcessor** out_proc
) {
    if (!out_proc) {
        set_error("out_proc is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_proc = nullptr;
    if (!cfg || !cfg->ptr) {
        set_error("config handle is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (!std::isfinite(exposure) || !std::isfinite(contrast) ||
        !std::isfinite(gamma) || !std::isfinite(pivot) || pivot <= 0.0) {
        set_error("non-finite ExposureContrastTransform parameter or non-positive pivot");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    OCIO::ExposureContrastStyle ec_style = OCIO::EXPOSURE_CONTRAST_LINEAR;
    if (!map_exposure_style(style, &ec_style)) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    OCIO::TransformDirection dir = OCIO::TRANSFORM_DIR_FORWARD;
    if (!map_direction(direction, &dir)) {
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        OCIO::ExposureContrastTransformRcPtr ec = OCIO::ExposureContrastTransform::Create();
        ec->setStyle(ec_style);
        ec->setExposure(exposure);
        ec->setContrast(contrast);
        ec->setGamma(gamma);
        ec->setPivot(pivot);
        if (exposure_dynamic != 0) {
            ec->makeExposureDynamic();
        }
        if (contrast_dynamic != 0) {
            ec->makeContrastDynamic();
        }
        if (gamma_dynamic != 0) {
            ec->makeGammaDynamic();
        }
        ec->setDirection(dir);
        OCIO::ConstProcessorRcPtr proc = cfg->ptr->getProcessor(ec);
        if (!proc) {
            set_error("getProcessor(ExposureContrastTransform) returned null");
            return BSW_OCIO_ERR_OCIO;
        }
        auto holder = std::make_unique<BswOcioProcessor>();
        holder->ptr = std::move(proc);
        *out_proc = holder.release();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API void bsw_ocio_processor_destroy(BswOcioProcessor* proc) {
    try {
        delete proc;
    } catch (...) {
    }
}

BSW_OCIO_API int32_t bsw_ocio_processor_get_default_cpu(
    const BswOcioProcessor* proc,
    BswOcioCpuProcessor** out_cpu
) {
    if (!out_cpu) {
        set_error("out_cpu is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_cpu = nullptr;
    if (!proc || !proc->ptr) {
        set_error("processor handle is null");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        OCIO::ConstCPUProcessorRcPtr cpu = proc->ptr->getDefaultCPUProcessor();
        if (!cpu) {
            set_error("getDefaultCPUProcessor returned null");
            return BSW_OCIO_ERR_OCIO;
        }
        auto holder = std::make_unique<BswOcioCpuProcessor>();
        holder->ptr = std::move(cpu);
        *out_cpu = holder.release();
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API void bsw_ocio_cpu_processor_destroy(BswOcioCpuProcessor* cpu) {
    try {
        delete cpu;
    } catch (...) {
    }
}

BSW_OCIO_API int32_t bsw_ocio_cpu_is_dynamic(
    const BswOcioCpuProcessor* cpu,
    int32_t* out_dynamic
) {
    if (!cpu || !cpu->ptr || !out_dynamic) {
        set_error("invalid argument to cpu_is_dynamic");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_dynamic = 1;
    return guard_call([&]() -> int32_t {
        *out_dynamic = cpu->ptr->isDynamic() ? 1 : 0;
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_cpu_is_noop(
    const BswOcioCpuProcessor* cpu,
    int32_t* out_noop
) {
    if (!cpu || !cpu->ptr || !out_noop) {
        set_error("invalid argument to cpu_is_noop");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_noop = 0;
    return guard_call([&]() -> int32_t {
        *out_noop = cpu->ptr->isNoOp() ? 1 : 0;
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_cpu_has_channel_crosstalk(
    const BswOcioCpuProcessor* cpu,
    int32_t* out_crosstalk
) {
    if (!cpu || !cpu->ptr || !out_crosstalk) {
        set_error("invalid argument to cpu_has_channel_crosstalk");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    *out_crosstalk = 0;
    return guard_call([&]() -> int32_t {
        *out_crosstalk = cpu->ptr->hasChannelCrosstalk() ? 1 : 0;
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_cpu_set_dynamic_exposure(
    BswOcioCpuProcessor* cpu,
    double exposure
) {
    if (!cpu || !cpu->ptr || !std::isfinite(exposure)) {
        set_error("invalid argument to cpu_set_dynamic_exposure");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        if (!cpu->ptr->hasDynamicProperty(OCIO::DYNAMIC_PROPERTY_EXPOSURE)) {
            set_error("CPUProcessor has no dynamic exposure property");
            return BSW_OCIO_ERR_OCIO;
        }
        OCIO::DynamicPropertyRcPtr prop = cpu->ptr->getDynamicProperty(OCIO::DYNAMIC_PROPERTY_EXPOSURE);
        OCIO::DynamicPropertyDoubleRcPtr dbl = OCIO::DynamicPropertyValue::AsDouble(prop);
        dbl->setValue(exposure);
        return BSW_OCIO_OK;
    });
}

BSW_OCIO_API int32_t bsw_ocio_cpu_apply_packed_f32(
    const BswOcioCpuProcessor* cpu,
    float* data,
    int64_t width,
    int64_t height,
    int32_t channels
) {
    if (!cpu || !cpu->ptr || !data) {
        set_error("null argument to cpu_apply_packed_f32");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (channels != 3 && channels != 4) {
        set_error("channels must be 3 (RGB) or 4 (RGBA)");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (width <= 0 || height <= 0 || width > kMaxImageDim || height > kMaxImageDim) {
        set_error("image dimensions out of bounds");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    if (width > static_cast<int64_t>(std::numeric_limits<long>::max()) ||
        height > static_cast<int64_t>(std::numeric_limits<long>::max())) {
        set_error("image dimensions exceed platform long range");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    const uint64_t pixels = static_cast<uint64_t>(width) * static_cast<uint64_t>(height);
    if (pixels > kMaxBufferPixels) {
        set_error("pixel count exceeds safety cap");
        return BSW_OCIO_ERR_INVALID_ARG;
    }
    return guard_call([&]() -> int32_t {
        const ptrdiff_t chan_stride = static_cast<ptrdiff_t>(sizeof(float));
        const ptrdiff_t x_stride = static_cast<ptrdiff_t>(channels) * chan_stride;
        const ptrdiff_t y_stride = static_cast<ptrdiff_t>(width) * x_stride;
        OCIO::PackedImageDesc img(
            static_cast<void*>(data),
            static_cast<long>(width),
            static_cast<long>(height),
            static_cast<long>(channels),
            OCIO::BIT_DEPTH_F32,
            chan_stride,
            x_stride,
            y_stride
        );
        cpu->ptr->apply(img);
        return BSW_OCIO_OK;
    });
}
