# Test Fixtures Provenance

All audio files in this directory were synthetically generated on 2026-12-24
from mathematical sine waves (440 Hz, 48 kHz, stereo, 0.25 s) using the
staged LGPL-2.1+ FFmpeg 9.1 binary (`$FORGE_NATIVE_ROOT/ffmpeg-lgpl-9.1/bin/ffmpeg`):

- `sine_440_stereo.flac` — raw FLAC (`-c:a flac`)
- `sine_440_stereo_vorbis.ogg` — Ogg Vorbis (`-strict -2 -c:a vorbis -b:a 128k`)
- `sine_440_stereo_opus.ogg` — Ogg Opus (`-strict -2 -c:a opus -b:a 96k`)

Made on 2026-12-25 from tones and noise computed for them, to compare the formats with each other
and to check the order of the speakers:

- `tune.flac`, `tune_vorbis.ogg`, `tune_opus.ogg` — the same 96,123 frames of stereo at 48 kHz,
  encoded by libFLAC, libvorbis and libopus through GStreamer
- `tune.mp3` — the same, encoded by LAME with its tag, which says what to leave out at the ends
- `six_vorbis.ogg`, `six_opus.ogg` — half a second of 5.1, with a tone of its own for every speaker
- `noise.flac` — 13,000 frames of loud noise, whose packets hardly get smaller
- `broken_vorbis.ogg` — one of the above with a few bytes changed at random

No third-party copyrighted audio material is included.
