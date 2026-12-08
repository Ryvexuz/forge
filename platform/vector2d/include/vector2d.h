#ifndef VECTOR2D_H
#define VECTOR2D_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define V2D_OK 0
#define V2D_ERR_NULL 1
#define V2D_ERR_BUFFER_TOO_SMALL 2
#define V2D_ERR_INVALID_SCENE 3
#define V2D_ERR_INVALID_DIMS 4
#define V2D_ERR_UTF8 5
#define V2D_ERR_INTERNAL 6

int32_t v2d_render(
    const uint8_t *scene_text_ptr,
    size_t scene_text_len,
    uint32_t width,
    uint32_t height,
    uint8_t *out_rgba_ptr,
    size_t out_len
);

#ifdef __cplusplus
}
#endif

#endif /* VECTOR2D_H */
