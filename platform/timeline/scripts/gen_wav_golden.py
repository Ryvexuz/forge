#!/usr/bin/env python3
"""16-bit PCM WAV golden via the stdlib wave module.

    python -I scripts/gen_wav_golden.py

Eight mono samples at 48_000 Hz. Each sample is round-half-even of
sin(2π * 440 * k / 48000) * 32767, which is Python 3 round().
"""

import math
import struct
import wave
from pathlib import Path


def main():
    out = Path(__file__).resolve().parents[1] / "tests" / "fixtures" / "golden_s16_mono_8.wav"
    frames = bytearray()
    for k in range(8):
        x = math.sin(2.0 * math.pi * 440.0 * k / 48000.0)
        s = int(round(max(-1.0, min(1.0, x)) * 32767.0))
        frames += struct.pack("<h", s)
    with wave.open(str(out), "w") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(48000)
        w.writeframes(frames)
    print(f"wrote {out} ({out.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
