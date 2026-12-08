#ifndef BROADSWORD_PLUGIN_H
#define BROADSWORD_PLUGIN_H

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define BS_ABI_MAJOR 1u
#define BS_ABI_MINOR 0u

#define BS_OK 0
#define BS_ERR_INVALID_ARG -1
#define BS_ERR_ABI_MAJOR_MISMATCH -2
#define BS_ERR_STRUCT_TOO_SMALL -3
#define BS_ERR_INVALID_HEADER -4
#define BS_ERR_INTERNAL -5

/* Owned byte buffer returned by plugin callbacks and released via free_buf. */
typedef struct BsBuf {
    uint8_t *ptr; /* Pointer to heap bytes allocated by the plugin. */
    size_t len;   /* Valid byte length in the buffer. */
    size_t cap;   /* Allocated capacity in bytes. */
} BsBuf;

/* Host table passed by plugin_host into bs_plugin_entry. */
typedef struct BsHostV1 {
    uint32_t abi_major;   /* Host ABI major version (1). */
    uint32_t abi_minor;   /* Host ABI minor version (0). */
    uint32_t struct_size; /* sizeof(BsHostV1). */
    uint32_t reserved;    /* Must be 0. */
    void *ctx;            /* Opaque host context pointer passed back to send/log. */
    int32_t (*send)(void *ctx, const uint8_t *bytes, size_t len); /* Send panel protocol message to shell/core. */
    void (*log)(void *ctx, uint32_t level, const uint8_t *msg, size_t len); /* Emit diagnostic log line. */
} BsHostV1;

/* Plugin table filled by bs_plugin_entry. */
typedef struct BsPluginV1 {
    uint32_t abi_major;   /* Plugin ABI major version (must equal host major). */
    uint32_t abi_minor;   /* Plugin ABI minor version. */
    uint32_t struct_size; /* sizeof(BsPluginV1). */
    uint32_t reserved;    /* Must be 0. */
    void *ctx;            /* Opaque plugin context pointer passed to plugin callbacks. */
    int32_t (*describe)(void *ctx, BsBuf *out); /* Write Register protocol message into out. */
    int32_t (*call)(void *ctx, const uint8_t *bytes, size_t len, BsBuf *out); /* Handle HostCall protocol message. */
    void (*free_buf)(void *ctx, BsBuf *buf); /* Release a BsBuf populated by describe or call. */
    void (*shutdown)(void *ctx); /* Clean up plugin context before unload. */
} BsPluginV1;

/* Required DLL entry point exported by every Broadsword C ABI plugin. */
int32_t bs_plugin_entry(const BsHostV1 *host, BsPluginV1 *out);

#ifdef __cplusplus
}
#endif

#endif /* BROADSWORD_PLUGIN_H */
