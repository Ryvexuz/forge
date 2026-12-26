#!/usr/bin/env python3
"""Makes every sound and the music of the foundry: sounds/ and audio/foundry.bsbank.

    python3 make_sounds.py          all of them, with a table of how loud they are
    python3 make_sounds.py boom     only those whose name starts so

Nothing is recorded: metal is a sum of tones that die away, fire and steam are filtered noise.

Music and other long sounds are Ogg Vorbis files, a tenth of the size, and short ones WAV. The library
libsndfile of the system writes the Vorbis files.
"""

import ctypes
import ctypes.util

import json
import math
import struct
import sys
import wave
from pathlib import Path

import numpy as np

HERE = Path(__file__).parent
RATE = 24000
TAU = 2 * math.pi


# Tools. A sound is a row of numbers around 0.

def seconds(n, rate=RATE):
    return np.arange(int(n * rate)) / rate


def hiss(n, low, high, seed, rate=RATE, slope=0.0):
    """Noise between two pitches. The end fits the beginning, so it can also be a loop."""
    count = int(n * rate)
    spectrum = np.fft.rfft(np.random.default_rng(seed).standard_normal(count))
    f = np.maximum(np.fft.rfftfreq(count, 1 / rate), 1)
    gain = 1 / np.sqrt(1 + (low / f) ** 6) / np.sqrt(1 + (f / high) ** 6) * (f / 500) ** slope
    out = np.fft.irfft(spectrum * gain, count)
    return out / (np.sqrt(np.mean(out**2)) + 1e-9) * 0.25


def band(x, low, high, rate=RATE):
    count = len(x)
    f = np.maximum(np.fft.rfftfreq(count, 1 / rate), 1)
    return np.fft.irfft(np.fft.rfft(x) / np.sqrt(1 + (low / f) ** 4) / np.sqrt(1 + (f / high) ** 4), count)


def fall(t, time, rise=0.002):
    """Quickly there, then away; after `time` seconds a third is left."""
    return np.exp(-t / time) * np.clip(t / rise, 0, 1)


def metal(t, pitch, seed, time=0.3, parts=12, spread=1.0, dull=0.5):
    """A struck piece of iron."""
    dice = np.random.default_rng(seed)
    out = np.zeros_like(t)
    ratios = np.cumsum(np.concatenate([[1.0], dice.uniform(0.35, 1.25, parts - 1) * spread]))
    for k, ratio in enumerate(ratios):
        f = pitch * ratio
        if f < 10500:
            out += np.sin(TAU * f * t + dice.uniform(0, 6)) * np.exp(-t / (time / (1 + dull * k))) * dice.uniform(0.4, 1) / (1 + 0.25 * k)
    return out / 3 * np.clip(t / 0.0008, 0, 1)


def thump(t, start, end, time, bend=0.04):
    """A heavy blow: a tone that sinks."""
    pitch = end + (start - end) * np.exp(-t / bend)
    return np.sin(TAU * np.cumsum(pitch) * (t[1] - t[0])) * fall(t, time)


def saws(t, pitch, high, detune=(0.0,)):
    """Several rough voices without anything above `high`; `pitch` may change over time."""
    out = np.zeros_like(t)
    step = t[1] - t[0]
    for k, cents in enumerate(detune):
        f = pitch * 2 ** (cents / 1200)
        phase = np.cumsum(np.broadcast_to(f, t.shape)) * step + k * 0.37
        top = float(np.max(f))
        for n in range(1, max(2, int(high * 1.6 / top)) + 1):
            if top * n < 0.45 / step:
                out += np.sin(TAU * n * phase) / n / (1 + (top * n / high) ** 3)
    return out / len(detune) * 0.6


def later(x, at, whole, rate=RATE):
    out = np.zeros(int(whole * rate))
    start = int(at * rate)
    part = x[: max(0, len(out) - start)]
    out[start : start + len(part)] += part
    return out


def room(x, time=0.5, amount=0.25, seed=5, rate=RATE, round_trip=False, high=4500):
    """The hall around it. With `round_trip` the echo of the end is heard at the beginning."""
    t = seconds(time * 2.2, rate)
    echo = band(np.random.default_rng(seed).standard_normal(len(t)), 180, high, rate) * np.exp(-t / time * 2.2) * np.clip(t / 0.012, 0, 1)
    echo /= np.sqrt(np.sum(echo**2))
    count = len(x) if round_trip else len(x) + len(echo)
    if round_trip and len(echo) > count:
        echo = echo[:count]
    return np.fft.irfft(np.fft.rfft(np.pad(x, (0, count - len(x)))) * np.fft.rfft(np.pad(echo, (0, count - len(echo)))), count) * amount + np.pad(x, (0, count - len(x)))


def warm(x, drive=1.5):
    return np.tanh(x * drive) / math.tanh(drive)


# Sounds: name -> (rows, how loud the loudest moment is, in dB below full).

def rivet(k):
    t = seconds(0.42)
    body = thump(t, 210 + 12 * k, 70, 0.05, 0.02) * 1.1 + hiss(0.42, 500, 5200, k) * fall(t, 0.022) * 2.4
    return room(warm(body + metal(t, 640 + 45 * k, 40 + k, 0.10, 8) * 0.35 + hiss(0.42, 1400, 6500, 9 + k) * fall(t, 0.09) * 0.35), 0.35, 0.22)


def hit_iron(k):
    t = seconds(0.5)
    return room(metal(t, 900 + 130 * k, 60 + k, 0.16, 11) * 0.9 + hiss(0.5, 1800, 7000, k) * fall(t, 0.012) * 1.2, 0.3, 0.15)


def hit_stone(k):
    t = seconds(0.32)
    return hiss(0.32, 260, 3200, 20 + k) * fall(t, 0.03) * 2 + thump(t, 230, 120, 0.03) * 0.5 + hiss(0.32, 1500, 5000, 30 + k) * fall(t, 0.09, 0.02) * 0.35


def overheat():
    t = seconds(1.3)
    whistle = np.sin(TAU * np.cumsum(1250 - 420 * t / 1.3) / RATE) * 0.12
    return (hiss(1.3, 900, 6500, 3) * 1.1 + whistle) * fall(t, 0.42, 0.03)


def feed():
    t = seconds(1.6)
    roar = hiss(1.6, 60, 900, 4) * np.clip(t / 0.12, 0, 1) * np.exp(-np.maximum(t - 0.25, 0) / 0.38) * 2.2
    out = roar + later(metal(seconds(0.5), 260, 8, 0.2, 9), 0.0, 1.6) * 0.5
    for k in range(6):
        out += later(hit_stone(k) * 0.5, 0.05 + k * 0.05, 1.6)
    return room(warm(out, 1.2), 0.6, 0.25)


def coal(k):
    out = np.zeros(int(0.75 * RATE))
    t = seconds(0.3)
    scrape = later(hiss(0.3, 700, 4200, k) * np.sin(math.pi * t / 0.3) ** 2 * 0.7, 0, 0.75)
    dice = np.random.default_rng(k)
    for j in range(8):
        out += later(hit_stone(j + k) * dice.uniform(0.25, 0.6), 0.18 + dice.uniform(0, 0.28), 0.75)
    return out + scrape


def mend():
    t = seconds(0.6)
    return later(metal(t, 720, 31, 0.13, 9) * 0.8 + hiss(0.6, 300, 2500, 5) * fall(t, 0.02) * 1.2, 0, 0.6) + hiss(0.6, 2500, 7500, 6) * fall(t, 0.15, 0.03) * (0.6 + 0.4 * np.sin(TAU * 55 * t)) * 0.3


def hurt(k):
    t = seconds(0.45)
    voice = saws(t, (150 - 10 * k) * (1 - 0.35 * t / 0.45), 900, (0, 9)) * fall(t, 0.11, 0.02)
    return band(voice, 250, 1300) * 1.4 + thump(t, 160, 60, 0.07) * 0.9 + hiss(0.45, 300, 1800, k) * fall(t, 0.03)


def fallen():
    t = seconds(1.2)
    out = thump(t, 120, 45, 0.16) + band(saws(t, 135 * (1 - 0.45 * np.clip(t, 0, 1)), 700, (0, 11)), 200, 900) * fall(t, 0.25, 0.04) * 1.1
    return room(out + later(metal(seconds(0.5), 340, 5, 0.12, 8) * 0.6, 0.32, 1.2) + later(thump(seconds(0.4), 100, 50, 0.08) * 0.6, 0.30, 1.2), 0.5, 0.2)


def chime(notes, gap, time, bright=2500, whole=None):
    """Soft bars of iron, one after the other."""
    whole = whole or gap * len(notes) + time * 3
    out = np.zeros(int(whole * RATE))
    for k, note in enumerate(notes):
        t = seconds(time * 3)
        f = 440 * 2 ** (note / 12)
        tone = sum(np.sin(TAU * f * r * t) * np.exp(-t / time * d) * g for r, d, g in ((1, 1, 1), (2.0, 1.6, 0.35), (2.76, 2.6, 0.30), (5.4, 6, 0.12)) if f * r < bright * 4)
        out += later(tone * np.clip(t / 0.003, 0, 1) * 0.45, k * gap, whole)
    return out


def step(k):
    t = seconds(0.22)
    return thump(t, 130 + 9 * k, 60, 0.03, 0.015) * 0.8 + hiss(0.22, 350, 2600, 50 + k) * fall(t, 0.018) * 0.9 + later(hiss(0.1, 1200, 4500, 70 + k) * fall(seconds(0.1), 0.02, 0.008) * 0.45, 0.045 + 0.004 * k, 0.22)


def horn():
    """The steam whistle of the works: three pipes."""
    t = seconds(2.6)
    swell = np.clip(t / 0.18, 0, 1) * np.clip((2.3 - t) / 0.35, 0, 1)
    wobble = 1 + 0.004 * np.sin(TAU * 5 * t) - 0.03 * np.exp(-t / 0.12)
    out = sum(saws(t, f * wobble, 1500, (0, 6)) for f in (146.8, 220.0, 293.7)) * 0.5
    return room(band(out, 120, 1800) * swell + hiss(2.6, 700, 3500, 2) * swell * 0.22, 1.1, 0.4)


def arrive():
    t = seconds(1.4)
    out = thump(t, 75, 38, 0.3, 0.1) * 0.8 + metal(t, 190, 14, 0.4, 12) * 0.4
    for k in range(9):
        out += later(metal(seconds(0.2), 420 + 30 * (k % 3), k, 0.05, 6) * 0.35, 0.12 + k * 0.085, 1.4)
    return room(out + hiss(1.4, 500, 3000, 3) * fall(t, 0.3, 0.15) * 0.4, 0.8, 0.3)


def colossus():
    t = seconds(3.0)
    growl = saws(t, 52 * (1 - 0.18 * t / 3) * (1 + 0.03 * np.sin(TAU * 7 * t)), 700, (0, 14, -11)) * np.sin(math.pi * np.clip(t / 2.7, 0, 1)) ** 0.7
    out = warm(growl * 1.6, 2) * 0.8 + hiss(3, 50, 300, 8) * np.sin(math.pi * np.clip(t / 2.7, 0, 1)) * 1.2
    return room(out + thump(t, 60, 32, 0.6, 0.2), 1.3, 0.35)


def saw():
    t = seconds(0.55)
    whine = saws(t, 310 + 90 * np.sin(math.pi * t / 0.55), 2600, (0, 17)) * (0.7 + 0.3 * np.sin(TAU * 47 * t))
    return (band(whine, 500, 3200) + hiss(0.55, 1800, 6000, 7) * 0.7) * np.sin(math.pi * t / 0.55) ** 0.6


def wind_up():
    t = seconds(1.1)
    share = t / 1.1
    out = saws(t, 55 + 95 * share**2, 1100, (0, 13)) * share**0.7 * np.clip((1.1 - t) / 0.05, 0, 1)
    clicks = sum(later(metal(seconds(0.15), 760, 3, 0.03, 5) * (0.2 + 0.04 * k), 1.0 * (1 - (1 - k / 9) ** 1.6), 1.1) for k in range(9))
    return warm(out * 1.2) * 0.7 + clicks


def ram(k):
    t = seconds(1.1)
    return room(warm(thump(t, 130, 38, 0.2, 0.05) * 1.3 + hiss(1.1, 80, 1600, k) * fall(t, 0.09) * 2.4 + metal(t, 170 + 20 * k, 22 + k, 0.3, 12) * 0.5, 1.4), 0.7, 0.25)


def spit():
    t = seconds(0.7)
    return thump(t, 95, 240, 0.09, 0.12) * 0.8 + hiss(0.7, 180, 1500, 6) * fall(t, 0.12, 0.02) * 1.8 + hiss(0.7, 1500, 5000, 8) * fall(t, 0.2, 0.04) * 0.4


def smash(k):
    out = np.zeros(int(1.2 * RATE))
    dice = np.random.default_rng(80 + k)
    for j in range(7):
        out += later(metal(seconds(0.6), dice.uniform(230, 700), 90 + j + 9 * k, 0.16, 10) * dice.uniform(0.4, 0.9), abs(dice.normal(0, 0.13)), 1.2)
    t = seconds(1.2)
    return room(warm(out * 0.7 + thump(t, 170, 55, 0.1) + hiss(1.2, 300, 5000, k) * fall(t, 0.07) * 1.6), 0.5, 0.2)


def stomp(k):
    t = seconds(0.6)
    return warm(thump(t, 88 + 6 * k, 36, 0.12, 0.03) * 1.2 + hiss(0.6, 90, 700, k) * fall(t, 0.05) * 1.6) + metal(t, 240, 16 + k, 0.08, 7) * 0.25


def boom(k, size=1.0):
    t = seconds(1.7 * size)
    n = 1.7 * size
    out = thump(t, 125 / size, 34, 0.30 * size, 0.07 * size) * 1.4
    out += hiss(n, 45, 900, 100 + k) * fall(t, 0.20 * size, 0.004) * 3.0 + hiss(n, 500, 4200, 110 + k) * fall(t, 0.06 * size) * 1.6
    out += hiss(n, 60, 420, 120 + k) * fall(t, 0.5 * size, 0.08) * 1.4
    return room(warm(out, 1.8), 0.9 * size, 0.28)


def wall_falls(k):
    out = np.zeros(int(2.2 * RATE))
    dice = np.random.default_rng(130 + k)
    for j in range(46):
        at = abs(dice.normal(0, 0.55)) + 0.02
        hit = hit_stone(j % 9 + 10 * k)
        out += later(hit * dice.uniform(0.25, 1.0) * math.exp(-at / 0.8), at, 2.2)
    t = seconds(2.2)
    return room(warm(out * 0.9 + thump(t, 95, 38, 0.25) * 1.1 + hiss(2.2, 70, 700, k) * fall(t, 0.4, 0.02) * 1.6), 0.8, 0.22)


def built():
    out = np.zeros(int(1.0 * RATE))
    for k, at in enumerate((0, 0.17, 0.31)):
        t = seconds(0.4)
        out += later(metal(t, 520 + 60 * k, 33, 0.12, 9) * 0.7 + hiss(0.4, 300, 2500, k) * fall(t, 0.015) * 1.2 + thump(t, 180, 80, 0.04) * 0.5, at, 1.0)
    return room(out + later(chime((5, 12), 0.09, 0.22) * 0.5, 0.42, 1.0), 0.5, 0.2)


def steam_shot(k):
    t = seconds(0.4)
    return thump(t, 260, 90, 0.045, 0.02) * 0.8 + hiss(0.4, 900, 6000, 140 + k) * fall(t, 0.05) * 1.5 + hiss(0.4, 2200, 7500, 150 + k) * fall(t, 0.12, 0.03) * 0.4


def scrap(k):
    return chime((12 + 2 * k, 19 + 2 * k), 0.055, 0.09) * 0.7 + later(metal(seconds(0.3), 1500, 7 + k, 0.05, 6) * 0.3, 0, 0.055 * 2 + 0.27)


def splash():
    t = seconds(1.2)
    return room(thump(t, 190, 60, 0.07) * 0.9 + hiss(1.2, 200, 1800, 5) * fall(t, 0.10) * 1.8 + hiss(1.2, 2500, 7500, 6) * fall(t, 0.38, 0.05) * 0.8, 0.4, 0.15)


def bell():
    t = seconds(3.4)
    f = 392.0
    out = sum(np.sin(TAU * f * r * t + r) * np.exp(-t / d) * g for r, d, g in ((0.5, 1.6, 0.5), (1, 1.2, 0.8), (1.19, 0.9, 0.5), (1.5, 0.7, 0.35), (2, 0.6, 0.6), (2.62, 0.35, 0.3), (3.0, 0.3, 0.25), (4.1, 0.16, 0.2), (5.4, 0.09, 0.15)))
    return room(out * np.clip(t / 0.002, 0, 1) * 0.4 + hiss(3.4, 1500, 5000, 1) * fall(t, 0.008) * 0.6, 1.0, 0.2)


def furnace_hit():
    t = seconds(1.8)
    return room(warm(thump(t, 105, 40, 0.3, 0.05) * 1.3 + metal(t, 118, 19, 0.7, 14, 1.2, 0.3) * 0.9 + hiss(1.8, 200, 2500, 3) * fall(t, 0.03) * 1.5), 1.1, 0.35)


def warn():
    t = seconds(0.9)
    beat = sum(np.exp(-((t - at) / 0.09) ** 4) for at in (0.13, 0.43))
    return room(band(saws(t, np.where(t < 0.3, 330.0, 277.2), 1500, (0, 7)), 250, 1700) * beat, 0.4, 0.2)


def furnace_loop(kind):
    n = 5.0
    t = seconds(n)
    if kind == "low":
        slow = 1 + 0.25 * np.sin(TAU * t * 2 / n * 2) + 0.15 * np.sin(TAU * t * 9 / n + 1)
        return hiss(n, 38, 210, 1) * slow + np.sin(TAU * 44 * t) * 0.10 + np.sin(TAU * 88 * t) * 0.05
    crackle = np.zeros(int(n * RATE))
    dice = np.random.default_rng(6)
    for _ in range(70):
        at = dice.uniform(0, n - 0.1)
        crackle += later(hiss(0.05, 1200, 5000, int(at * 1e4)) * fall(seconds(0.05), 0.005) * dice.uniform(0.2, 1.4), at, n)
    return hiss(n, 180, 1500, 2) * (1 + 0.3 * np.sin(TAU * t * 7 / n) + 0.2 * np.sin(TAU * t * 16 / n)) + crackle * 0.6


def yard_air():
    """Wind over the roofs, with engines far away."""
    n = 8.0
    t = seconds(n)
    wind = hiss(n, 150, 620, 11) * (1 + 0.45 * np.sin(TAU * t / n) + 0.25 * np.sin(TAU * t * 3 / n + 2))
    works = hiss(n, 40, 130, 12) * (0.7 + 0.3 * np.maximum(0, np.sin(TAU * t * 12 / n)) ** 3)
    return wind * 0.6 + works


# Music: 16 bars at 112 beats a minute in D minor. The layers begin together and the fight adds them.

BEAT = 60 / 112
BARS = 16
CHORDS = [("D", (0, 3, 7)), ("D", (0, 3, 7)), ("Bb", (-4, 0, 3)), ("Bb", (-4, 0, 3)), ("G", (-2, 3, 5)), ("G", (-2, 3, 7)), ("A", (-5, -1, 2)), ("A", (-5, -1, 4))]
ROOT = {"D": 0, "Bb": -4, "G": -7, "A": -5}


def note(half):
    """Half tones from the D above the middle of the bass."""
    return 146.83 * 2 ** (half / 12)


class Track:
    """A loop: what rings over the end is heard at the beginning."""

    def __init__(self, rate):
        self.rate = rate
        self.data = np.zeros(int(round(BARS * 4 * BEAT * rate)))

    def add(self, beat, x):
        start = int(round(beat * BEAT * self.rate)) % len(self.data)
        x = x[: len(self.data)]
        first = min(len(x), len(self.data) - start)
        self.data[start : start + first] += x[:first]
        self.data[: len(x) - first] += x[first:]

    def time(self, beats, ring=0.0):
        return seconds(beats * BEAT + ring, self.rate)


def music_air():
    track = Track(16000)
    for bar in range(0, BARS, 2):
        _, chord = CHORDS[bar % 8]
        t = track.time(8, 2.0)
        swell = np.clip(t / 1.4, 0, 1) * np.clip((8 * BEAT + 1.6 - t) / 1.8, 0, 1)
        for half in chord:
            track.add(bar * 4, saws(t, note(half), 620 + 260 * np.sin(bar), (0, 8, -7)) * swell * 0.30)
        track.add(bar * 4, np.sin(TAU * note(ROOT[CHORDS[bar % 8][0]] - 12) * t) * swell * 0.28)
    # A small tune on bars of iron, with much room.
    tune = [(0, 12), (3, 15), (4, 14), (7, 10), (8, 12), (16, 15), (19, 19), (20, 17), (23, 15), (24, 14), (32, 12), (35, 15), (36, 14), (39, 17), (40, 15), (48, 14), (51, 11), (52, 9), (56, 11), (60, 7)]
    for beat, half in tune:
        t = track.time(1, 2.6)
        f = note(half + 12)
        track.add(beat, (np.sin(TAU * f * t) + 0.3 * np.sin(TAU * f * 2.76 * t) * np.exp(-t * 5) + 0.25 * np.sin(TAU * f * 2 * t)) * fall(t, 0.75, 0.006) * 0.16)
    return room(track.data, 2.2, 0.55, rate=track.rate, round_trip=True, high=3000), track.rate


def music_bass():
    track = Track(12000)
    for bar in range(BARS):
        root = ROOT[CHORDS[bar % 8][0]] - 12
        for k, half in enumerate((0, 0, 12, 0, 0, 12, 0, 7 if bar % 2 else 0)):
            t = track.time(0.5, 0.05)
            f = note(root + half)
            track.add(bar * 4 + k * 0.5, warm(saws(t, f, 520 * np.exp(-0.2 * k), (0, 5)) * 1.3 + np.sin(TAU * f * t) * 0.6) * fall(t, 0.17, 0.005) * np.clip((t[-1] - t) / 0.03, 0, 1) * (0.62 if k % 4 else 0.8))
    return track.data, track.rate


def music_drums():
    track = Track(22050)
    r = track.rate

    def noise(n, low, high, seed):
        return hiss(n, low, high, seed, r)
    t = seconds(0.35, r)
    kick = warm(thump(t, 150, 46, 0.11, 0.025) * 1.3)
    clank = metal(t, 310, 44, 0.09, 10) * 0.5 + noise(0.35, 700, 5500, 4) * fall(t, 0.05) * 1.3
    t2 = seconds(0.12, r)
    chain = [noise(0.12, 4200, 8800, 5 + k) * fall(t2, 0.018 + 0.03 * (k == 2)) for k in range(4)]
    tom = [thump(t, 200 - 30 * k, 80 - 9 * k, 0.12, 0.04) for k in range(3)]
    for bar in range(BARS):
        for at in ((0, 1.5, 2, 3.25) if bar % 2 else (0, 0.75, 2, 2.5)):
            track.add(bar * 4 + at, kick * (0.85 if at in (0, 2) else 0.55))
        for at in (1, 3):
            track.add(bar * 4 + at, clank * 0.75)
        for k in range(16):
            track.add(bar * 4 + k * 0.25, chain[k % 4] * (0.34 if k % 4 == 2 else 0.17))
        if bar % 4 == 3:
            for k in range(6):
                track.add(bar * 4 + 2.5 + k * 0.25, tom[k // 2] * (0.4 + 0.07 * k))
    return room(track.data, 0.7, 0.16, rate=r, round_trip=True), r


def music_strings():
    track = Track(22050)
    for bar in range(BARS):
        chord = CHORDS[bar % 8][1]
        steps = (chord[0], chord[2], chord[1] + 12, chord[2], chord[0] + 12, chord[2], chord[1] + 12, chord[2])
        for k in range(16):
            t = track.time(0.25, 0.06)
            f = note(steps[k % 8] + 12)
            loud = 0.34 if k % 4 == 0 else 0.21
            track.add(bar * 4 + k * 0.25, saws(t, f, 2300, (0, 9, -8)) * fall(t, 0.09, 0.008) * np.clip((t[-1] - t) / 0.02, 0, 1) * loud)
    return room(band(track.data, 220, 3600, track.rate), 0.9, 0.3, rate=track.rate, round_trip=True), track.rate


def music_horns():
    track = Track(16000)
    lines = [(0, 3, 0), (3, 1, 3), (4, 3, 2), (7, 1, -2), (8, 4, 3), (12, 2, 0), (14, 2, -4), (16, 3, 3), (19, 1, 5), (20, 3, 7), (23, 1, 5), (24, 4, 4), (28, 4, -1),
             (32, 3, 0), (35, 1, 3), (36, 3, 7), (39, 1, 5), (40, 4, 8), (44, 4, 3), (48, 3, 10), (51, 1, 8), (52, 4, 7), (56, 4, 4), (60, 4, 7)]
    for beat, long, half in lines:
        t = track.time(long, 0.25)
        end = np.clip((long * BEAT + 0.12 - t) / 0.2, 0, 1)
        blow = np.clip(t / 0.05, 0, 1) * (0.75 + 0.25 * np.exp(-t / 0.2)) * end
        for shift, gain in ((0, 0.42), (-12, 0.34), (7 if half in (0, 3, 5) else -5, 0.16)):
            track.add(beat, warm(saws(t, note(half + shift) * (1 - 0.02 * np.exp(-t / 0.03)), 1150, (0, 6)) * 1.3) * blow * gain)
    return room(band(track.data, 70, 2600, track.rate), 1.5, 0.35, rate=track.rate, round_trip=True), track.rate


def many(make, count, *more):
    return [make(k, *more) for k in range(count)]


def ending(good):
    if good:
        t = seconds(3.6)
        out = chime((5, 9, 12, 17), 0.16, 0.7, whole=3.6) * 0.6
        for at, notes in ((0.0, (3, 7, 10)), (0.75, (5, 9, 12))):
            for half in notes:
                s = seconds(2.4 if at else 0.7)
                out += later(saws(s, note(half), 1300, (0, 7)) * np.clip(s / 0.04, 0, 1) * np.clip((s[-1] - s) / (1.2 if at else 0.1), 0, 1) * 0.32, at, 3.6)
        return room(out, 1.4, 0.3)
    out = np.zeros(int(4.0 * RATE))
    for at, notes in ((0.0, (0, 3, 7)), (0.9, (-1, 3, 6)), (1.8, (-5, 0, 3))):
        for half in notes:
            s = seconds(2.1 if at > 1 else 1.0)
            out += later(saws(s, note(half - 12), 700, (0, 9)) * np.clip(s / 0.06, 0, 1) * np.clip((s[-1] - s) / (1.4 if at > 1 else 0.2), 0, 1) * 0.42, at, 4.0)
    return room(out + thump(seconds(4.0), 70, 32, 0.9, 0.2) * 0.7, 1.6, 0.35)


def ui(kind):
    if kind == "press":
        return chime((7, 14), 0.045, 0.05) * 0.8 + later(metal(seconds(0.12), 1100, 3, 0.02, 5) * 0.3, 0, 0.24)
    if kind == "back":
        return chime((9, 2), 0.05, 0.05) * 0.8
    if kind == "tick":
        return chime((0,), 0.0, 0.07)
    return chime((12,), 0.0, 0.022) * 0.6


SOUNDS = {
    "rivet": (lambda: many(rivet, 4), -9), "hit_iron": (lambda: many(hit_iron, 4), -13), "hit_stone": (lambda: many(hit_stone, 4), -14),
    "overheat": (lambda: [overheat()], -11), "feed": (lambda: [feed()], -6), "coal": (lambda: many(coal, 2), -10),
    "mend": (lambda: [mend()], -11), "hurt": (lambda: many(hurt, 3), -9), "fallen": (lambda: [fallen()], -7),
    "rise": (lambda: [chime((0, 7, 12), 0.1, 0.22)], -11), "step": (lambda: many(step, 5), -20), "horn": (lambda: [horn()], -8),
    "arrive": (lambda: [arrive()], -9), "all_clear": (lambda: [chime((5, 9, 12, 17), 0.13, 0.4)], -10), "card": (lambda: [chime((5, 12, 17), 0.07, 0.25)], -11),
    "colossus": (lambda: [colossus()], -5), "saw": (lambda: [saw()], -14), "wind_up": (lambda: [wind_up()], -11), "ram": (lambda: many(ram, 2), -5),
    "spit": (lambda: [spit()], -9), "smash": (lambda: many(smash, 3), -7), "stomp": (lambda: many(stomp, 3), -10),
    "boom": (lambda: many(boom, 2), -4), "big_boom": (lambda: [boom(7, 1.7)], -2.5), "wall_falls": (lambda: many(wall_falls, 2), -4),
    "built": (lambda: [built()], -9), "steam_shot": (lambda: many(steam_shot, 3), -12), "scrap": (lambda: many(scrap, 3), -16),
    "splash": (lambda: [splash()], -9), "bell": (lambda: [bell()], -9), "furnace_hit": (lambda: [furnace_hit()], -5), "warn": (lambda: [warn()], -13),
    "furnace_low": (lambda: [furnace_loop("low")], -14), "furnace_high": (lambda: [furnace_loop("high")], -17), "yard_air": (lambda: [yard_air()], -20),
    "won": (lambda: [ending(True)], -8), "lost": (lambda: [ending(False)], -8), "tick": (lambda: [ui("tick")], -18),
    "ui_press": (lambda: [ui("press")], -16), "ui_move": (lambda: [ui("move")], -23), "ui_back": (lambda: [ui("back")], -17),
}
# Long and dark: nothing is lost with half of the rows.
DARK = ("colossus", "horn", "big_boom", "furnace_low", "furnace_hit", "yard_air", "won", "lost", "wall_falls", "ram", "boom")
LOOPS = ("furnace_low", "furnace_high", "yard_air")
# Seconds from which on a sound is compressed.
LONG = 4.0
MUSIC = {"air": (music_air, -23), "bass": (music_bass, -24), "drums": (music_drums, -23), "strings": (music_strings, -26), "horns": (music_horns, -25)}


def loudness(x, rate):
    """LUFS (ITU-R BS.1770) of the loudest 0.4 seconds and of all of it, for one channel."""
    f = np.maximum(np.fft.rfftfreq(len(x), 1 / rate), 1e-3)
    s = 1j * f
    shelf = (1.585 * s**2 + 1.258 * 1681.97 / 0.7071 * s + 1681.97**2) / (s**2 + 1681.97 / 0.7071 * s + 1681.97**2)
    high = s**2 / (s**2 + 38.13 / 0.5 * s + 38.13**2)
    y = np.fft.irfft(np.fft.rfft(x) * shelf * high, len(x)) ** 2
    size, hop = int(0.4 * rate), int(0.1 * rate)
    blocks = np.array([np.sum(y[k : k + size]) / size for k in range(0, max(1, len(y) - size + 1), hop)])
    level = lambda p: -0.691 + 10 * math.log10(p + 1e-12)
    loud = blocks[[level(b) > -70 for b in blocks]]
    if len(loud):
        loud = loud[loud > np.mean(loud) / 10]
    return level(np.max(blocks)), level(np.mean(loud)) if len(loud) else -99


def write_wave(path, x, rate):
    noise = np.random.default_rng(1).uniform(-0.5, 0.5, len(x))
    with wave.open(str(path), "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(rate)
        out.writeframes(np.round(x * 32767 + noise).astype("<i2").tobytes())


class SoundInfo(ctypes.Structure):
    """SF_INFO of libsndfile."""
    _fields_ = [("frames", ctypes.c_int64)] + [(name, ctypes.c_int) for name in ("samplerate", "channels", "format", "sections", "seekable")]


def write_vorbis(path, x, rate, quality=0.5):
    lib = ctypes.CDLL(ctypes.util.find_library("sndfile") or "libsndfile.so.1")
    lib.sf_open.restype = ctypes.c_void_p
    lib.sf_open.argtypes = [ctypes.c_char_p, ctypes.c_int, ctypes.POINTER(SoundInfo)]
    lib.sf_command.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, ctypes.c_int]
    lib.sf_writef_float.restype = ctypes.c_int64
    lib.sf_writef_float.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int64]
    lib.sf_close.argtypes = [ctypes.c_void_p]
    write, ogg_vorbis, set_quality = 0x20, 0x200060, 0x1300
    info = SoundInfo(samplerate=rate, channels=1, format=ogg_vorbis)
    file = lib.sf_open(str(path).encode(), write, ctypes.byref(info))
    if not file:
        raise SystemExit(f"libsndfile cannot write {path}")
    quality = ctypes.c_double(quality)
    lib.sf_command(file, set_quality, ctypes.byref(quality), ctypes.sizeof(quality))
    rows = np.ascontiguousarray(x, dtype=np.float32)
    # The library has too little room for the whole of a long sound at once.
    done = sum(lib.sf_writef_float(file, rows[k : k + 1024].ctypes.data, len(rows[k : k + 1024])) for k in range(0, len(rows), 1024))
    lib.sf_close(file)
    if done != len(rows):
        raise SystemExit(f"{path}: only {done} of {len(rows)} rows are written")
    path.write_bytes(same_number(path.read_bytes()))


def same_number(data):
    """An Ogg file with 1 for the random number of its stream, so that the same sound is the same file."""
    out, at = bytearray(data), 0
    while at < len(out):
        assert out[at : at + 4] == b"OggS"
        count = out[at + 26]
        end = at + 27 + count + sum(out[at + 27 : at + 27 + count])
        out[at + 14 : at + 18], out[at + 22 : at + 26] = struct.pack("<I", 1), bytes(4)
        check = 0
        for byte in out[at:end]:
            check = (check << 8 & 0xFFFFFFFF) ^ CHECKS[check >> 24 ^ byte]
        out[at + 22 : at + 26] = struct.pack("<I", check)
        at = end
    return bytes(out)


def check_of(byte):
    value = byte << 24
    for _ in range(8):
        value = (value << 1 ^ (0x04C11DB7 if value >> 31 else 0)) & 0xFFFFFFFF
    return value


CHECKS = [check_of(byte) for byte in range(256)]


def store(name, x, rate, loop, peak=None, lufs=None):
    x = x - np.mean(x)
    if name[:-2] in DARK:
        x = x[: len(x) // 2 * 2]
        x = np.fft.irfft(np.fft.rfft(x)[: len(x) // 4 + 1], len(x) // 2) / 2
        rate //= 2
    if not loop:
        end = np.nonzero(np.abs(x) > np.max(np.abs(x)) * 0.002)[0][-1]
        x = x[: end + 1].copy()
        fade = min(len(x) // 4, int(0.02 * rate))
        x[-fade:] *= np.linspace(1, 0, fade)
    x = x / np.max(np.abs(x)) * 10 ** (peak / 20) if peak is not None else x * 10 ** ((lufs - loudness(x, rate)[1]) / 20)
    top = np.max(np.abs(x))
    if top > 0.98:
        raise SystemExit(f"{name}: {top:.2f} is over the top")
    for old in (HERE / "sounds").glob(f"{name}.*"):
        old.unlink()
    if len(x) / rate >= LONG:
        write_vorbis(HERE / "sounds" / f"{name}.ogg", x, rate)
    else:
        write_wave(HERE / "sounds" / f"{name}.wav", x, rate)
    short, whole = loudness(x, rate)
    print(f"{name:16} {len(x) / rate:6.2f} s  peak {20 * math.log10(top):6.1f} dB  loudest {short:6.1f}  whole {whole:6.1f} LUFS")
    return x


# The bank.

def bank():
    def files(name):
        return [f"../sounds/{path.name}" for path in sorted((HERE / "sounds").glob(f"{name}_[0-9].*"))]

    def event(name, near, far, group, priority=128, volume=0, wide=1.0, bus="effects", files_of=None, **more):
        """`near` metres: full loudness; `far`: silent. Without `far` it is heard everywhere."""
        names = files(files_of or name)
        assert names, name
        out = {"bus": bus, "priority": priority, "volume_db": volume, "pitch_st": [-wide, wide] if wide else 0, "concurrency": group}
        if far:
            out["attenuation"] = {"type": "inverse", "ref": near, "max": far, "rolloff": 1.0}
            out["virtual"] = "disabled"
        if len(names) == 1:
            out["sound"] = names[0]
        else:
            out["container"] = {"type": "random", "avoid_repeat": True, "children": [{"type": "clip", "sound": n} for n in names]}
        out.update(more)
        return out

    events = {
        "rivet": event("rivet", 6, 70, "shots", 150), "steam_shot": event("steam_shot", 5, 60, "shots", 120),
        "hit_iron": event("hit_iron", 6, 50, "hits", 90), "hit_stone": event("hit_stone", 5, 40, "hits", 70),
        "overheat": event("overheat", 5, 40, "work", 190, wide=0.3), "feed": event("feed", 7, 60, "work", 190, wide=0.5), "coal": event("coal", 4, 30, "work", 150),
        "mend": event("mend", 5, 40, "work", 140), "built": event("built", 6, 50, "work", 170, wide=0.3), "card": event("card", 5, None, "calls", 200, wide=0, bus="interface"),
        "hurt": event("hurt", 5, 40, "voices", 190), "fall": event("fallen", 6, 50, "voices", 200, wide=0.4), "rise": event("rise", 6, 50, "voices", 200, wide=0),
        "step": event("step", 3, 24, "steps", 40, wide=1.4, volume=[-3, 0]), "stomp": event("stomp", 6, 50, "steps", 80, wide=1.2, volume=[-2, 0]),
        "horn": event("horn", 40, None, "calls", 240, wide=0), "arrive": event("arrive", 12, 90, "calls", 160), "all_clear": event("all_clear", 10, None, "calls", 230, wide=0),
        "colossus": event("colossus", 16, 120, "calls", 240, wide=0.3), "won": event("won", 10, None, "calls", 250, wide=0), "lost": event("lost", 10, None, "calls", 250, wide=0),
        "warn": event("warn", 10, None, "calls", 220, wide=0, bus="interface"),
        "saw": event("saw", 5, 45, "machines", 110, wide=1.5), "wind_up": event("wind_up", 8, 60, "machines", 180, wide=0.4), "ram": event("ram", 9, 80, "machines", 190),
        "spit": event("spit", 7, 60, "machines", 150), "splash": event("splash", 7, 60, "machines", 150),
        "smash": event("smash", 7, 70, "bangs", 160), "boom": event("boom", 10, 100, "bangs", 200), "big_boom": event("big_boom", 16, 140, "bangs", 230, wide=0.3),
        "wall_falls": event("wall_falls", 10, 90, "bangs", 190), "furnace_hit": event("furnace_hit", 14, 120, "bangs", 225, wide=0.4),
        "scrap": event("scrap", 4, 25, "small", 100, wide=0.5), "tick": event("tick", 5, None, "small", 120, wide=0, bus="interface"),
        "bell": event("bell", 14, 120, "calls", 210, wide=0.1),
        "ui_press": event("ui_press", 5, None, "small", 200, wide=0, bus="interface"), "ui_move": event("ui_move", 5, None, "small", 100, wide=0, bus="interface"),
        "ui_back": event("ui_back", 5, None, "small", 200, wide=0, bus="interface"),
        "yard_air": {"bus": "effects", "priority": 60, "loop": True, "virtual": "play_when_silent", "sound": files("yard_air")[0]},
        # The fire roars more the hotter it is.
        "furnace": {
            "bus": "effects", "priority": 130, "loop": True, "virtual": "play_when_silent",
            "attenuation": {"type": "inverse", "ref": 5, "max": 60, "rolloff": 1.0},
            "container": {"type": "layered", "layers": [{"name": "low", "sound": files("furnace_low")[0]}, {"name": "high", "sound": files("furnace_high")[0]}]},
            "bindings": [
                {"param": "heat", "target": "layer_blend", "layer": "high", "curve": [[0, 0], [0.3, 0.25], [1, 1]]},
                {"param": "heat", "target": "volume_db", "curve": [[0, -14], [0.25, -5], [1, 0]]},
            ],
        },
    }
    groups = {"shots": (8, "stop_oldest"), "hits": (6, "stop_quietest"), "work": (5, "stop_oldest"), "voices": (4, "stop_oldest"), "steps": (10, "stop_farthest"),
              "calls": (4, "stop_lowest_priority"), "machines": (8, "stop_farthest"), "bangs": (6, "stop_quietest"), "small": (5, "stop_oldest")}
    when = {"air": [[0, 1], [0.6, 0.8], [1, 0.55]], "bass": [[0, 0], [0.12, 0], [0.3, 1], [1, 1]], "drums": [[0, 0], [0.25, 0], [0.45, 0.8], [1, 1]],
            "strings": [[0, 0], [0.45, 0], [0.65, 1], [1, 1]], "horns": [[0, 0], [0.68, 0], [0.88, 1], [1, 1]]}
    whole = {
        "format": "sound-bank", "version": 1,
        "params": [{"name": "danger", "min": 0, "max": 1, "default": 0}, {"name": "heat", "min": 0, "max": 1, "default": 0.7}],
        "concurrency": [{"name": n, "max": m, "rule": r} for n, (m, r) in groups.items()],
        "events": events,
        "music": {"segments": {"works": {"bpm": 112, "time_signature": [4, 4], "layers": [
            {"name": n, "sound": f"../sounds/music_{n}.ogg", "gain": 1.0, "param": "danger", "curve": when[n]} for n in MUSIC]}}},
        "snapshots": {"normal": {"fade": 0.4, "buses": {"effects": {"volume": 1.0}}}},
    }
    (HERE / "audio" / "foundry.bsbank").write_text(json.dumps(whole, indent=1) + "\n")


if __name__ == "__main__":
    wanted = tuple(sys.argv[1:]) or ("",)
    for name, (make, peak) in SOUNDS.items():
        if name.startswith(wanted):
            for old in (HERE / "sounds").glob(f"{name}_[0-9].*"):
                old.unlink()
            for k, x in enumerate(make()):
                store(f"{name}_{k + 1}", x, RATE, name in LOOPS, peak=peak)
    layers = []
    for name, (make, lufs) in MUSIC.items():
        if f"music_{name}".startswith(wanted):
            x, rate = make()
            x = store(f"music_{name}", x, rate, True, lufs=lufs)
            layers.append(np.interp(np.arange(0, len(x), rate / RATE), np.arange(len(x)), x))
    if len(layers) == len(MUSIC):
        size = min(map(len, layers))
        whole = sum(x[:size] for x in layers)
        print(f"all layers of the music together: peak {20 * math.log10(np.max(np.abs(whole))):.1f} dB, {loudness(whole, RATE)[1]:.1f} LUFS")
    bank()
