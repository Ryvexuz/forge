"""Teaches the net of `net.py` with pictures from our own tracer alone.

    cleaning lessons LESSONS 0 400          (examples/cleaning.rs: scenes put together by chance)
    train.py LESSONS OUT [STEPS]            goes on where OUT/last.pt ends

It uses half of the graphics card at most: after each step it rests as long as the step took. Every twentieth lesson is
not learned from but asked: how far off the answers are there says whether to go on. The nine scenes of
`tests/film/stages.rs` play no part here.
"""
import math
import os
import queue
import sys
import threading
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

import net as ours

WIDE, HIGH, CROP, BATCH = 512, 288, 192, 8
SAMPLES = (1, 4, 16, 64)
SAME, OTHER, ASKED = 13, 3, 20
RATE = 4e-4


def read(path):
    return np.memmap(path, "<f2", "r")


def teaches(path, known={}):
    """Not when it is empty, all black but for a few sparks, or nothing but one wall close by."""
    if path not in known:
        known[path] = path.stat().st_size > 0
        if known[path]:
            truth = np.array(read(path)[-3 * WIDE * HIGH :], np.float32).reshape(-1, 3).mean(1)
            some = np.median(truth) > 0.02 * truth.mean() > 0
            known[path] = bool(some and np.std(np.log(truth + 1e-3 * truth.mean())) > 0.1)
    return known[path]


def open_lessons(folder):
    return [p for p in sorted(Path(folder).glob("*.f16")) if teaches(p)]


def planes(a, which, y, x, size_y, size_x):
    """One look and the truth, cut out: 16 planes."""
    n = WIDE * HIGH
    def part(at, count):
        whole = a[at * n : (at + count) * n].reshape(HIGH, WIDE, count)
        return np.array(whole[y : y + size_y, x : x + size_x], np.float32).transpose(2, 0, 1)
    at = which * SAME
    kinds = [part(at, 3), part(at + 3, 3), part(at + 6, 3), part(at + 9, 3), part(at + 12, 1)]
    return np.concatenate(kinds + [part(len(SAMPLES) * SAME, 3)])


def batch_of(lessons, dice):
    out, samples, sharp = [], [], []
    for _ in range(BATCH):
        a, clear = lessons[dice.integers(len(lessons))]
        which = int(dice.choice(len(SAMPLES), p=(0.3, 0.3, 0.25, 0.15)))
        y, x = dice.integers(HIGH - CROP + 1), dice.integers(WIDE - CROP + 1)
        p = planes(a, which, y, x, CROP, CROP)
        # Turned, mirrored, other colours, and the world the other way round.
        p = np.rot90(p, dice.integers(4), (1, 2))
        if dice.random() < 0.5:
            p = p[:, :, ::-1]
        color = dice.permutation(3)
        turn, _ = np.linalg.qr(dice.normal(size=(3, 3)))
        parts = [p[0:3][color], p[3:6][color], p[6:9][color], np.tensordot(turn, p[9:12], 1), p[12:13], p[13:16][color]]
        out.append(np.concatenate(parts).astype(np.float32))
        samples.append(SAMPLES[which])
        sharp.append(clear)
    return torch.from_numpy(np.stack(out)).pin_memory(), torch.tensor(samples, dtype=torch.float32), torch.tensor(sharp)


def batches(lessons, dice):
    """The same without end, put together beside while the card works."""
    ready = queue.Queue(3)

    def make():
        while True:
            ready.put(batch_of(lessons, dice))

    threading.Thread(target=make, daemon=True).start()
    return ready


def as_seen(x, bright):
    """What a screen shows of it, as our pictures are shown."""
    x = (x * bright).clamp(min=0)
    x = (x * (2.51 * x + 0.03) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0, 1)
    return torch.where(x <= 0.0031308, 12.92 * x, 1.055 * x.clamp(min=1e-6) ** (1 / 2.4) - 0.055)


def wrong(out, truth, jitter):
    bright = ours.exposure(truth) * jitter
    a, b = as_seen(out, bright), as_seen(truth, bright)
    total = 0
    for scale in range(3):
        edge = lambda v: torch.cat([v[..., 1:, :-1] - v[..., :-1, :-1], v[..., :-1, 1:] - v[..., :-1, :-1]], 1)
        total = total + (a - b).abs().mean() + 0.5 * (edge(a) - edge(b)).abs().mean()
        a, b = F.avg_pool2d(a, 2), F.avg_pool2d(b, 2)
    # What is too bright for the screen counts as well.
    far = (out - truth).abs() / (out.abs() + truth.abs() + 0.01 / bright)
    return total / 3 + 0.3 * far.mean()


def parts(p):
    return p[:, 0:3], p[:, 3:6], p[:, 6:9], p[:, 9:12], p[:, 12:13]


def ask(model, lessons, device):
    model.eval()
    sums = np.zeros(len(SAMPLES))
    with torch.no_grad():
        for a, clear in lessons:
            for which, samples in enumerate(SAMPLES):
                p = torch.from_numpy(planes(a, which, 0, 0, HIGH, WIDE))[None].to(device)
                p = F.pad(p, (0, 0, 0, -HIGH % 32), mode="replicate")
                with torch.autocast("cuda", torch.float16):
                    out = ours.clean(model, *parts(p), torch.tensor([float(samples)], device=device), torch.tensor([clear], device=device))
                bright = ours.exposure(p[:, 13:16])
                sums[which] += (as_seen(out, bright) - as_seen(p[:, 13:16], bright)).abs()[..., :HIGH, :].mean().item()
    model.train()
    return sums / max(len(lessons), 1)


def main():
    folder, to = sys.argv[1], Path(sys.argv[2])
    steps = int(sys.argv[3]) if len(sys.argv) > 3 else 100_000
    to.mkdir(parents=True, exist_ok=True)
    device = torch.device("cuda")
    torch.cuda.set_per_process_memory_fraction(0.4)
    torch.manual_seed(1)
    model = ours.Net().to(device, memory_format=torch.channels_last)
    better = torch.optim.AdamW(model.parameters(), RATE, betas=(0.9, 0.99), weight_decay=1e-4)
    slope = lambda s: min(1.0, (s + 1) / 500) * (0.02 + 0.98 * 0.5 * (1 + math.cos(math.pi * min(s / steps, 1.0))))
    pace = torch.optim.lr_scheduler.LambdaLR(better, slope)
    scaler = torch.amp.GradScaler()
    # The mean of the last weights answers more calmly than the last ones themselves.
    calm = {k: v.detach().clone() for k, v in model.state_dict().items()}
    at = 0
    if (to / "last.pt").exists():
        old = torch.load(to / "last.pt", map_location=device, weights_only=True)
        model.load_state_dict(old["model"]), better.load_state_dict(old["better"]), scaler.load_state_dict(old["scaler"])
        calm, at = old["calm"], old["at"]
        for _ in range(at):
            pace.step()
    dice = np.random.default_rng(1000 + at)
    lens = (Path(folder) / "lens.txt").read_text().split()
    all = [(read(p), float(p.stem not in lens)) for p in open_lessons(folder)]
    learned = [a for i, a in enumerate(all) if i % ASKED]
    asked = [a for i, a in enumerate(all) if i % ASKED == 0]
    ready = batches(learned, dice)
    sums, count, begun = 0.0, 0, time.time()
    while at < steps:
        p, samples, sharp = ready.get()
        start = time.time()
        p, samples, sharp = p.to(device, non_blocking=True), samples.to(device), sharp.to(device)
        with torch.autocast("cuda", torch.float16):
            out = ours.clean(model, *parts(p), samples, sharp)
        jitter = torch.exp(torch.randn(BATCH, 1, 1, 1, device=device) * 0.5)
        loss = wrong(out.float(), p[:, 13:16], jitter)
        better.zero_grad(set_to_none=True)
        scaler.scale(loss).backward()
        scaler.unscale_(better)
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        scaler.step(better)
        scaler.update()
        pace.step()
        sums, count, at = sums + loss.item(), count + 1, at + 1
        keep = min(0.999, (at + 1) / (at + 10))
        with torch.no_grad():
            for k, v in model.state_dict().items():
                calm[k].lerp_(v, 1 - keep)
        # At most a second: it may have stood still in between while somebody else measured.
        time.sleep(min(time.time() - start, 1.0))
        if at % 1000 == 0 or at == steps:
            now = {k: v.clone() for k, v in model.state_dict().items()}
            model.load_state_dict(calm)
            answers = ask(model, asked, device)
            model.load_state_dict(now)
            state = dict(model=now, better=better.state_dict(), scaler=scaler.state_dict(), calm=calm, at=at)
            torch.save(state, to / "part.pt")
            os.replace(to / "part.pt", to / "last.pt")
            said = " ".join(f"{v:.4f}" for v in answers)
            print(f"{at} learned {sums / count:.4f} asked {said} ({len(learned)} lessons, {time.time() - begun:.0f} s)", flush=True)
            sums, count = 0.0, 0


main()
