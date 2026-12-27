#!/usr/bin/env python3
"""Makes the sounds of steps on the ready-made materials and of blows against them, in sounds/.

Nothing is recorded: grains, wood and metal are filtered noise and tones that die away.
"""
import math
import wave
from pathlib import Path

import numpy as np

HERE = Path(__file__).parent / "sounds"
RATE = 24000
TAU = 2 * math.pi


def time(length):
    return np.arange(int(length * RATE)) / RATE


def hiss(t, low, high, seed):
    """Noise between two pitches."""
    spectrum = np.fft.rfft(np.random.default_rng(seed).standard_normal(len(t)))
    f = np.maximum(np.fft.rfftfreq(len(t), 1 / RATE), 1)
    out = np.fft.irfft(spectrum / np.sqrt(1 + (low / f) ** 6) / np.sqrt(1 + (f / high) ** 6), len(t))
    return out / (np.sqrt(np.mean(out**2)) + 1e-9) * 0.25


def fall(t, length, rise=0.0015):
    """Quickly there, then away; after `length` seconds a third is left."""
    return np.exp(-np.maximum(t, 0) / length) * np.clip(t / rise, 0, 1)


def thump(t, start, end, length, bend=0.02):
    """A dull blow: a tone that sinks."""
    return np.sin(TAU * np.cumsum(end + (start - end) * np.exp(-t / bend)) / RATE) * fall(t, length)


def tones(t, pitches, length, seed, dull=0.4):
    """Something that rings, each higher tone shorter than the one before."""
    dice = np.random.default_rng(seed)
    out = sum(np.sin(TAU * f * t + dice.uniform(0, 6)) * fall(t, length / (1 + dull * k)) * dice.uniform(0.5, 1)
              for k, f in enumerate(pitches))
    return out / len(pitches)


def grains(t, count, spread, low, high, length, seed):
    """Many small stones that move against each other."""
    dice, out = np.random.default_rng(seed), np.zeros_like(t)
    for k in range(count):
        at = dice.gamma(2.0, spread)
        pitch = dice.uniform(low, high)
        out += np.sin(TAU * pitch * (t - at) + dice.uniform(0, 6)) * fall(t - at, length * dice.uniform(0.5, 1.5), 0.0004) * dice.uniform(0.2, 1)
    return out / math.sqrt(count)


def heel_and_toe(t, sound, gap=0.055, second=0.55):
    """A foot comes down with its heel first."""
    shift = int(gap * RATE)
    return sound + second * np.concatenate([np.zeros(shift), sound[:-shift]])


def step_stone():
    t = time(0.26)
    return heel_and_toe(t, thump(t, 160, 75, 0.022) * 0.6 + hiss(t, 500, 4200, 1) * fall(t, 0.012) * 1.3 + hiss(t, 1800, 6000, 2) * fall(t, 0.04, 0.012) * 0.25)


def step_gravel():
    t = time(0.34)
    return grains(t, 90, 0.040, 1200, 6500, 0.0035, 3) + thump(t, 120, 60, 0.03) * 0.3 + hiss(t, 900, 5000, 4) * fall(t, 0.07, 0.02) * 0.4


def step_soft():
    t = time(0.28)
    return heel_and_toe(t, thump(t, 110, 52, 0.035) * 0.9 + hiss(t, 180, 1300, 5) * fall(t, 0.035, 0.006) * 0.8, 0.07) + grains(t, 14, 0.05, 1500, 4500, 0.004, 6) * 0.12


def step_wood():
    t = time(0.32)
    return heel_and_toe(t, tones(t, (92, 178, 263, 410, 640), 0.055, 7) * 1.5 + hiss(t, 300, 2600, 8) * fall(t, 0.010) * 0.8, 0.06)


def step_metal():
    t = time(0.5)
    return heel_and_toe(t, tones(t, (210, 377, 561, 893, 1340, 2110), 0.12, 9) * 0.9 + hiss(t, 700, 5200, 10) * fall(t, 0.008) * 0.8, 0.06, 0.4)


def hit_stone():
    t = time(0.4)
    return thump(t, 260, 90, 0.03) + hiss(t, 300, 4600, 11) * fall(t, 0.028) * 2 + grains(t, 24, 0.07, 1500, 6000, 0.004, 12) * 0.4


def hit_earth():
    t = time(0.36)
    return thump(t, 150, 48, 0.05) * 1.2 + hiss(t, 120, 1500, 13) * fall(t, 0.05, 0.004) + grains(t, 20, 0.08, 1000, 4000, 0.004, 14) * 0.2


def hit_wood():
    t = time(0.4)
    return tones(t, (164, 312, 471, 742, 1190, 1660), 0.07, 15) * 1.6 + hiss(t, 400, 4200, 16) * fall(t, 0.008) * 1.4


def hit_metal():
    t = time(1.1)
    return tones(t, (318, 529, 868, 1291, 1987, 2954, 4120), 0.32, 17, 0.5) * 1.2 + hiss(t, 1200, 7000, 18) * fall(t, 0.006) * 1.2


# With how loud the loudest moment is, in dB below full.
ALL = {step_stone: -9, step_gravel: -9, step_soft: -10, step_wood: -9, step_metal: -10, hit_stone: -4, hit_earth: -4,
       hit_wood: -4, hit_metal: -5}

if __name__ == "__main__":
    HERE.mkdir(exist_ok=True)
    for make, loud in ALL.items():
        sound = make()
        # The end is silent, so that it does not click.
        sound *= np.clip((len(sound) - np.arange(len(sound))) / (0.03 * RATE), 0, 1)
        sound *= 10 ** (loud / 20) / np.abs(sound).max()
        with wave.open(str(HERE / f"{make.__name__}.wav"), "wb") as out:
            out.setnchannels(1)
            out.setsampwidth(2)
            out.setframerate(RATE)
            noise = np.random.default_rng(1).uniform(-0.5, 0.5, len(sound))
            out.writeframes(np.round(sound * 32767 + noise).astype("<i2").tobytes())
