# Codec Test Fixtures Provenance

All fixtures in this directory are first-party, synthetic, Broadsword-authored media
generated locally from `mediaio::pattern::generate_yuv420_frame(256, 256, i)`
(zero third-party media).

## License & Patent Status

The fixture content is first-party, synthetic, and Broadsword-authored; the outbound
license for the fixtures is not yet chosen (Lazlo's decision, pending). The `.h264`,
`.h265`, `.mp4`, and `_hevc.mp4` files are H.264 and HEVC bitstreams — patent-encumbered
formats covered by patent pools (e.g. Via LA / Access Advance) — encoded locally by
NVIDIA NVENC from the installed driver. These fixtures are kept for decode testing only.
Bundled LGPL FFmpeg was only used to repackage the bitstreams (`-c:v copy`), never to
encode, and no GPL code is involved.

## WP-F1 Video Fixtures (Linux NVENC)

- **Generator command:** `cargo run -p mediaio --example gen_codec_fixtures -- --video`
- **Host OS:** Ubuntu 26.04.1 LTS (Linux 7.0.0-48-generic)
- **GPU:** NVIDIA GeForce RTX 4050 Laptop GPU
- **NVIDIA driver:** `595.112.07` (CUDA driver API 13.2, NVENC max API 13.0)
- **NVENC library (`DynLib::open_path`):** `/usr/lib/x86_64-linux-gnu/libnvidia-encode.so.595.112.07`
- **Encoder settings:** NVENC Preset `P4`, `HIGH_QUALITY` tuning, ConstQP `20`, Main profile (8-bit 4:2:0 NV12), `gopLength=4`, `frameIntervalP=1` (no B-frames), `30` fps, MP4 muxing via bundled LGPL `ffmpeg -c:v copy` only.
- **VA-API probe device:** `/dev/dri/renderD128` (PCI `0x1002:0x1901`), vendor `Mesa Gallium driver 26.2.4-1ubuntu1~26.04.1 for AMD Radeon 740M Graphics (radeonsi, phoenix2, ACO, DRM 3.64, 7.0.0-48-generic)`, VA-API 1.23

### Hardware Capability Caps (Live-Queried)

Fixture dimensions are sized to **`256x256`** (16-px aligned, clearing every
decoder/encoder minimum below and `mediaio::pattern::read_index`'s `162x66` minimum).

#### NVDEC (`cuvidGetDecoderCaps`, 8-bit 4:2:0)

| Codec | Supported | `nMinWidth` | `nMinHeight` | `nMaxWidth` | `nMaxHeight` |
|---|---|---:|---:|---:|---:|
| H.264 | yes | 48 | 16 | 4096 | 4096 |
| HEVC | yes | 144 | 144 | 8192 | 8192 |
| VP9 | yes | 128 | 128 | 8192 | 8192 |
| AV1 | yes | 128 | 128 | 8192 | 8192 |

#### NVENC (`NvEncGetEncodeCaps`)

| Codec | Supported | `NV_ENC_CAPS_WIDTH_MIN` | `NV_ENC_CAPS_HEIGHT_MIN` | `NV_ENC_CAPS_WIDTH_MAX` | `NV_ENC_CAPS_HEIGHT_MAX` |
|---|---|---:|---:|---:|---:|
| H.264 | yes | 145 | 49 | 4096 | 4096 |
| HEVC | yes | 129 | 33 | 8192 | 8192 |

#### VA-API (`vaQuerySurfaceAttributes` on `/dev/dri/renderD128`)

| Codec | Supported | `VASurfaceAttribMinWidth` | `VASurfaceAttribMinHeight` | `VASurfaceAttribMaxWidth` | `VASurfaceAttribMaxHeight` |
|---|---|---:|---:|---:|---:|
| H.264 | yes | 64 | 64 | 4096 | 4096 |
| HEVC | yes | 64 | 64 | 8192 | 4352 |
| VP9 | yes | 16 | 16 | 8192 | 4352 |
| AV1 | yes | 16 | 16 | 8192 | 4352 |

### Generated Files & SHA-256 Checksums

| File | Format | Dimensions | Frames | Size (bytes) | SHA-256 |
|---|---|---|---:|---:|---|
| `pattern_256x256_4f.h264` | H.264 Annex B (NVENC Main) | 256x256 | 4 | 2812 | `086dcf0463ea65538c3325844654e3279b47f6f4e1ee64434b848b4bb4331ae8` |
| `pattern_256x256_4f.h265` | HEVC Annex B (NVENC Main) | 256x256 | 4 | 4964 | `bf5088f7c99b692897dd0d8ac051ccba6ff81777ecdddd1eb582b1acb4fa7cb4` |
| `pattern_256x256_4f.mp4` | MP4 (`avc1`, stream-copy muxed from `.h264`) | 256x256 | 4 | 3675 | `4316ae4e3181ad2adc18322122aab9ab9191ccf97ebdb2627bc810b5d60d16e4` |
| `pattern_256x256_4f_hevc.mp4` | MP4 (`hvc1`, stream-copy muxed from `.h265`) | 256x256 | 4 | 5815 | `dcc9de37d50ccb2b9b29b4fbee8d59044c1125fb3b85c834510b6cb9390dce42` |

## GAP3-02 AV1 Fixtures (Linux Ada NVENC)

AV1 is royalty-free (AOMedia Patent License 1.0) and is the always-available fallback
format in `docs/DECISIONS.md` (Codecs). These fixtures carry the same first-party
`generate_yuv420_frame(256, 256, i)` content as the WP-F1 fixtures, encoded by the
GPU's NVENC AV1 engine; bundled LGPL FFmpeg only stream-copies (`-c:v copy`) the IVF
into MP4 and never encodes.

- **Generator command:** `cargo run -p mediaio --example gen_codec_fixtures -- --av1`
- **Host OS:** Ubuntu 26.04.1 LTS (Linux 7.0.0-48-generic)
- **GPU:** NVIDIA GeForce RTX 4050 Laptop GPU
- **NVIDIA driver:** `595.112.07` (CUDA driver API 13.2, NVENC max API 13.0)
- **NVENC library (`DynLib::open_path`):** `/usr/lib/x86_64-linux-gnu/libnvidia-encode.so.595.112.07`
- **Codec GUID:** `NV_ENC_CODEC_AV1_GUID` (`0a352289-0aa7-4759-862d-5d15cd16d254`) listed by `nvEncGetEncodeGUIDs` (3 codec GUIDs enumerated)
- **Profile GUID:** `NV_ENC_AV1_PROFILE_MAIN_GUID` (`5f2a39f5-f14e-4f95-9a9e-b76d568fcf97`) listed by `nvEncGetEncodeProfileGUIDs` (2 AV1 profile GUIDs enumerated)
- **Encoder settings:** NVENC Preset `P4`, `HIGH_QUALITY` tuning, ConstQP `20`, AV1 Main profile (8-bit 4:2:0 NV12), `gopLength=4`, `idrPeriod=4`, `frameIntervalP=1` (no B-frames), `repeatSeqHdr=1`, low-overhead OBU format (`outputAnnexBFormat=0`), `30` fps.
- **Containers:** IVF written by the generator (32-byte `DKIF` header, FourCC `AV01`, timebase `1/30`, one temporal unit per frame at PTS `0..3`); MP4 (`av01` + `av1C`) via bundled LGPL `ffmpeg -f ivf -c:v copy` only.
- **Bitstream check:** 4 temporal units, each opening with a temporal delimiter OBU and carrying one frame; the sequence header OBU parses as `seq_profile=0`, `max_frame_width/height=256x256`.

### AV1 Hardware Capability Caps (Live-Queried)

| Engine | Codec | Supported | Min width | Min height | Max width | Max height |
|---|---|---|---:|---:|---:|---:|
| NVENC (`NvEncGetEncodeCaps`: `NV_ENC_CAPS_WIDTH_MIN`/`HEIGHT_MIN`/`WIDTH_MAX`/`HEIGHT_MAX`) | AV1 | yes | 192 | 128 | 8192 | 8192 |
| NVDEC (`cuvidGetDecoderCaps`, 8-bit 4:2:0) | AV1 | yes | 128 | 128 | 8192 | 8192 |

### AV1 Generated Files & SHA-256 Checksums

| File | Format | Dimensions | Frames | Size (bytes) | SHA-256 |
|---|---|---|---:|---:|---|
| `pattern_256x256_4f.ivf` | IVF (`AV01`, low-overhead AV1 OBUs, NVENC Main) | 256x256 | 4 | 6389 | `f8d89e5cc7c4f3632b1854cf97507f6812c54d94e44c0746f0e9c652e96ebd0a` |
| `pattern_256x256_4f_av1.mp4` | MP4 (`av01` + `av1C`, stream-copy muxed from the IVF) | 256x256 | 4 | 7147 | `0505f2bfca837ed02f0651bfdf5949de9298ae02a344532400c670a730fd26ae` |

## WP-F2 Audio Fixtures (Windows Media Foundation)

_Pending WP-F2 on Lazlo's designated Windows 10/11 host: `sine_48khz_05s.mp4` and `sine_48khz_05s.adts` generated via `cargo run -p mediaio --example gen_codec_fixtures -- --audio`._
