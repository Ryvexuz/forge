#ifndef BROADSWORDS_MEDIAIO_H
#define BROADSWORDS_MEDIAIO_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define MEDIAIO_OK 0
#define MEDIAIO_ERR_NULL_PTR -1
#define MEDIAIO_ERR_ZERO_LEN -2
#define MEDIAIO_ERR_BUFFER_TOO_SMALL -3
#define MEDIAIO_ERR_INVALID_FORMAT -4
#define MEDIAIO_ERR_LIMITS_EXCEEDED -5
#define MEDIAIO_ERR_UNSUPPORTED -6
#define MEDIAIO_ERR_INTERNAL_PANIC -7

/* Decodes a PNG byte buffer into caller-supplied tightly packed RGBA8 (`width * height * 4`).
 * Always sets `*out_width`, `*out_height`, and `*out_required_len` when header parsing succeeds.
 * Returns MEDIAIO_OK on success or a negative MEDIAIO_ERR_* code. */
int32_t mediaio_png_decode_rgba8(
    const uint8_t *png_ptr,
    size_t png_len,
    uint32_t max_width,
    uint32_t max_height,
    uint8_t *out_rgba,
    size_t out_rgba_cap,
    uint32_t *out_width,
    uint32_t *out_height,
    size_t *out_required_len);

/* Encodes tightly packed RGBA8 pixels as a PNG byte stream into `out_png`. */
int32_t mediaio_png_encode_rgba8(
    const uint8_t *rgba_ptr,
    size_t rgba_len,
    uint32_t width,
    uint32_t height,
    uint8_t *out_png,
    size_t out_png_cap,
    size_t *out_png_len);

/* Encodes interleaved 16-bit signed PCM samples into a canonical 44-byte RIFF WAV buffer. */
int32_t mediaio_wav_encode_i16(
    const int16_t *samples_ptr,
    size_t sample_count,
    uint32_t sample_rate,
    uint16_t channels,
    uint8_t *out_wav,
    size_t out_wav_cap,
    size_t *out_wav_len);

/* Decodes a canonical PCM WAV byte buffer into interleaved int16 samples. */
int32_t mediaio_wav_decode_i16(
    const uint8_t *wav_ptr,
    size_t wav_len,
    uint32_t max_channels,
    uint32_t max_sample_rate,
    uint64_t max_frames,
    int16_t *out_samples,
    size_t out_samples_cap,
    uint32_t *out_sample_rate,
    uint16_t *out_channels,
    size_t *out_sample_count);

/* Writes the detected H.264 codec backend name/version UTF-8 string (NUL-terminated) into `out_buf`. */
int32_t mediaio_h264_version(
    char *out_buf,
    size_t out_cap,
    size_t *out_len);

#ifdef __cplusplus
}
#endif

#endif
