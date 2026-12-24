# Test Fixtures Provenance

All audio files in this directory were synthetically generated on 2026-12-24
from mathematical sine waves (440 Hz, 48 kHz, stereo, 0.25 s) using the
staged LGPL-2.1+ FFmpeg 9.1 binary (`$FORGE_NATIVE_ROOT/ffmpeg-lgpl-9.1/bin/ffmpeg`):

- `sine_440_stereo.flac` — raw FLAC (`-c:a flac`)
- `sine_440_stereo_vorbis.ogg` — Ogg Vorbis (`-strict -2 -c:a vorbis -b:a 128k`)
- `sine_440_stereo_opus.ogg` — Ogg Opus (`-strict -2 -c:a opus -b:a 96k`)

No third-party copyrighted audio material is included.
