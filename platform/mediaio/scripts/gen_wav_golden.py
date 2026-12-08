"""Generate independent WAV golden fixtures using Python stdlib `wave` and `struct` only.

Sample formulas (run once, output committed alongside script):
1. golden_s16_stereo_48k.wav: 48,000 Hz, 2 channels, s16 little-endian, 960 frames:
   ch0[i] = round(16000.0 * sin(2*pi * 440.0 * i / 48000.0))
   ch1[i] = ((i * 313) % 40001) - 20000
2. golden_u8_mono_44k.wav: 44,100 Hz, 1 channel, u8 unsigned PCM, 512 frames:
   ch0[i] = (i * 7 + (i // 8) * 19) % 256
"""

import math
from pathlib import Path
import struct
import wave


def write_wav(path: Path, channels: int, sampwidth: int, framerate: int, payload: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), "wb") as wf:
        wf.setnchannels(channels)
        wf.setsampwidth(sampwidth)
        wf.setframerate(framerate)
        wf.writeframesraw(payload)


def main() -> None:
    out_dir = Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "wav"

    frames_s16 = bytearray()
    for i in range(960):
        ch0 = int(round(16000.0 * math.sin(2.0 * math.pi * 440.0 * i / 48000.0)))
        ch1 = ((i * 313) % 40001) - 20000
        frames_s16.extend(struct.pack("<hh", ch0, ch1))
    write_wav(out_dir / "golden_s16_stereo_48k.wav", 2, 2, 48000, bytes(frames_s16))

    frames_u8 = bytes(((i * 7 + (i // 8) * 19) % 256) for i in range(512))
    write_wav(out_dir / "golden_u8_mono_44k.wav", 1, 1, 44100, frames_u8)


if __name__ == "__main__":
    main()
