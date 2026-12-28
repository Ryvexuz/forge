#!/usr/bin/env python3
"""Makes the sounds of the landing that no other example has: python3 make_sounds.py FOLDER

Nothing is recorded: water, wind and a match are filtered noise, crickets and an engine are tones.
Long ones are Ogg Vorbis files, which the library libsndfile of the system writes, short ones WAV.
"""

import ctypes
import ctypes.util
import sys
import wave
from pathlib import Path

import numpy as np

RATE = 24000
TAU = 2 * np.pi


def times(seconds):
    return np.arange(int(seconds * RATE)) / RATE


def noise(seconds, low, high, seed):
    """Noise between two pitches, whose end fits its beginning."""
    count = int(seconds * RATE)
    f = np.maximum(np.fft.rfftfreq(count, 1 / RATE), 1)
    gain = 1 / np.sqrt(1 + (low / f) ** 6) / np.sqrt(1 + (f / high) ** 6)
    out = np.fft.irfft(np.fft.rfft(np.random.default_rng(seed).standard_normal(count)) * gain, count)
    return out / np.sqrt(np.mean(out**2)) * 0.25


def around(x, at, whole):
    """Adds `x` at a time of a loop, over its end if need be."""
    out = np.zeros(int(whole * RATE))
    np.add.at(out, (int(at * RATE) + np.arange(len(x))) % len(out), x)
    return out


def water():
    """Small waves that run up a shore, and the wind behind them."""
    whole, dice = 14.0, np.random.default_rng(7)
    t = times(whole)
    out = noise(whole, 90, 420, 1) * (0.5 + 0.2 * np.sin(TAU * 2 * t / whole)) * 0.7
    for k in range(7):
        n = dice.uniform(1.8, 2.8)
        s = times(n)
        swell = np.sin(np.pi * np.clip(s / n, 0, 1) ** 0.6) ** 2
        out += around(noise(n, 250, 1900, 20 + k) * swell * dice.uniform(0.7, 1.2), k * whole / 7 + dice.uniform(-0.4, 0.4), whole)
    for k in range(46):  # Drops and small gurgles.
        s = times(0.09)
        f = dice.uniform(380, 1100)
        drop = np.sin(TAU * (f * s + f * 2.4 * s**2)) * np.exp(-s / 0.018) * np.clip(s / 0.002, 0, 1)
        out += around(drop * dice.uniform(0.03, 0.14), dice.uniform(0, whole), whole)
    return out


def wind():
    """In the tops of the trees, more and less of it."""
    whole = 16.0
    t = times(whole)
    slow = 0.55 + 0.25 * np.sin(TAU * t / whole) + 0.2 * np.sin(TAU * 3 * t / whole + 1)
    fast = 0.5 + 0.3 * np.sin(TAU * 2 * t / whole + 2) + 0.2 * np.sin(TAU * 5 * t / whole)
    return noise(whole, 120, 700, 3) * slow + noise(whole, 1200, 4200, 4) * fast * 0.45


def crickets():
    whole, dice = 9.0, np.random.default_rng(11)
    out = np.zeros(int(whole * RATE))
    for k, (pitch, every, loud) in enumerate([(4150, 0.75, 0.5), (4480, 0.9, 0.3), (3900, 1.0, 0.22), (4700, 0.6, 0.12)]):
        for j in range(round(whole / every)):
            for i in range(3):
                s = times(0.036)
                chirp = np.sin(TAU * pitch * s) * np.sin(np.pi * s / 0.036) ** 2
                out += around(chirp * loud * dice.uniform(0.8, 1), j * every + k * 0.21 + i * 0.05, whole)
    return out + noise(whole, 2500, 5500, 12) * 0.02


def engine():
    """An old diesel: blows of eleven a second and what they shake."""
    whole = 4.0
    t, out, dice = times(whole), np.zeros(int(whole * RATE)), np.random.default_rng(5)
    for k in range(44):
        s = times(0.16)
        blow = np.sin(TAU * (92 * s - 120 * s**2)) * np.exp(-s / 0.04) + noise(0.16, 120, 900, 60 + k % 4) * np.exp(-s / 0.02) * 1.2
        out += around(blow * np.clip(s / 0.003, 0, 1) * (1 if k % 4 else 1.35) * dice.uniform(0.9, 1.05), k / 11, whole)
    return out + 0.16 * np.sin(TAU * 44 * t) + noise(whole, 200, 1500, 70) * 0.18


def match():
    """Struck, then it catches, and the lamp takes it over."""
    t = times(1.1)
    strike = noise(1.1, 2200, 8000, 8) * np.exp(-(((t - 0.07) / 0.05) ** 2)) * 1.6
    flare = noise(1.1, 500, 5200, 9) * np.clip((t - 0.12) / 0.05, 0, 1) * np.exp(-np.maximum(t - 0.17, 0) / 0.2) * 1.8
    glass = sum(np.sin(TAU * f * t) for f in (2350, 3710)) * np.clip((t - 0.62) / 0.001, 0, 1) * np.exp(-np.maximum(t - 0.62, 0) / 0.05) * 0.1
    return strike + flare + glass


SOUNDS = {"water_1.ogg": (water, -9), "wind_1.ogg": (wind, -11), "crickets_1.ogg": (crickets, -13), "engine_1.ogg": (engine, -5), "match_1.wav": (match, -4)}


class Info(ctypes.Structure):
    _fields_ = [("frames", ctypes.c_int64), *((name, ctypes.c_int) for name in ("samplerate", "channels", "format", "sections", "seekable"))]


def write_ogg(path, samples):
    lib = ctypes.CDLL(ctypes.util.find_library("sndfile"))
    lib.sf_open.restype = ctypes.c_void_p
    lib.sf_write_short.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int64]
    lib.sf_close.argtypes = [ctypes.c_void_p]
    info = Info(samplerate=RATE, channels=1, format=0x200000 | 0x0060)
    file = lib.sf_open(str(path).encode(), 0x20, ctypes.byref(info))
    assert file, f"libsndfile does not write {path}"
    for start in range(0, len(samples), 4096):
        part = np.ascontiguousarray(samples[start : start + 4096])
        lib.sf_write_short(file, part.ctypes.data_as(ctypes.c_void_p), len(part))
    lib.sf_close(file)


def main():
    folder = Path(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).parent.parent / "sounds")
    for name, (make, loud) in SOUNDS.items():
        x = make()
        x = np.round(x / np.max(np.abs(x)) * 10 ** (loud / 20) * 32767).astype("<i2")
        if name.endswith(".ogg"):
            write_ogg(folder / name, x)
        else:
            with wave.open(str(folder / name), "wb") as out:
                out.setnchannels(1), out.setsampwidth(2), out.setframerate(RATE)
                out.writeframes(x.tobytes())
        print(f"{name:16} {len(x) / RATE:5.1f} s  {(folder / name).stat().st_size:7} bytes")


main()
