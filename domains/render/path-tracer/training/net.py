"""The net that cleans pictures of the path tracer. It never says a colour: for each pixel it says how much
of each neighbour to take, on six scales, so that nothing appears that the tracer did not see.

Followed here: Bako and others 2017, "Kernel-Predicting Convolutional Networks for Denoising Monte Carlo
Renderings", and Vogels and others 2018, "Denoising with Kernel Prediction and Asymmetric Loss Functions"
(kernels on several scales).

The light is cleaned without the colour of the surfaces, which has its own small kernel: it is without noise
except behind a lens. `platform/mediaio/src/clean_net.rs` does the same as this file, step by step.
"""
import torch
import torch.nn as nn
import torch.nn.functional as F

LEVELS = 5
WIDTHS = (64, 96, 128, 160, 160)
KNOWN = 14
DETAIL, LAST = 16, 32
NONE = 0.03  # added to the colour of surfaces, so that black ones can be divided by


def positive(x):
    """A weight above zero out of any number, without powers of e. It gets small quickly, so that a pixel can
    leave out its neighbours."""
    x = torch.where(x > 0, 1 + x, 1 / (1 - x.clamp(max=0)))
    x = x * x
    return x * x


def squash(x):
    """Light from nothing to very bright, to between 0 and 1. Half of it is for what is darker than a wall."""
    return x / (x + 1)


def halved(x):
    return F.avg_pool2d(x, 2)


def doubled(x):
    return F.interpolate(x, scale_factor=2, mode="nearest")


class Net(nn.Module):
    def __init__(self, widths=WIDTHS):
        super().__init__()
        conv = lambda a, b, r=3: nn.Conv2d(a, b, r, padding=r // 2)
        w = widths
        self.begin = conv(4 * KNOWN, w[0])
        self.down = nn.ModuleList(conv(w[max(i - 1, 0)], w[i]) for i in range(LEVELS))
        self.up = nn.ModuleList(conv(w[i + 1] + w[i], w[i]) for i in range(LEVELS - 1))
        self.after = nn.ModuleList(conv(w[i], w[i]) for i in range(LEVELS - 1))
        # Back to full pixels, where what was told is seen once more: so thin lines are not lost.
        self.fine = conv(w[0], 4 * DETAIL, 1)
        self.last = conv(DETAIL + KNOWN, LAST)
        # For each full pixel: 25 weights for light, one for the scale below, nine for colour, one trust.
        self.say = conv(LAST, 36, 1)
        # The same for each pixel of the smaller scales: nine weights, and one for the scale below.
        self.coarse = nn.ModuleList(conv(w[i], 10, 1) for i in range(LEVELS))

    def forward(self, known):
        x = F.relu(self.begin(F.pixel_unshuffle(known, 2)))
        kept = []
        for i, step in enumerate(self.down):
            if i:
                x = F.max_pool2d(x, 2)
            x = F.relu(step(x))
            kept.append(x)
        says = [None] * LEVELS
        says[-1] = self.coarse[-1](x)
        for i in reversed(range(LEVELS - 1)):
            x = F.relu(self.up[i](torch.cat([doubled(x), kept[i]], 1)))
            x = F.relu(self.after[i](x))
            says[i] = self.coarse[i](x)
        x = torch.cat([F.pixel_shuffle(self.fine(x), 2), known], 1)
        return self.say(F.relu(self.last(x))), says


def neighbours(x, side):
    b, c, h, w = x.shape
    return F.unfold(F.pad(x, (side // 2,) * 4, mode="replicate"), side).view(b, c, side * side, h, w)


def mixed(x, weights):
    """The nine or 25 neighbours by weights that sum up to one."""
    w = positive(weights)
    w = w / w.sum(1, keepdim=True)
    return (neighbours(x, 3 if w.shape[1] == 9 else 5) * w[:, None]).sum(2)


def exposure(color):
    """How much to multiply with so that the picture is as bright as a wall in daylight. One for each."""
    light = (color * color.new_tensor([0.2126, 0.7152, 0.0722])[None, :, None, None]).sum(1, keepdim=True)
    light = F.avg_pool2d(light, 8)
    return 0.2 / torch.exp(torch.log(light + 1e-5 * light.mean((1, 2, 3), keepdim=True) + 1e-20).mean((1, 2, 3), keepdim=True))


def distance(depth):
    """The middle distance of what is seen; nothing is seen where the depth is 0."""
    seen = F.avg_pool2d((depth > 0).float(), 8)
    far = F.avg_pool2d(depth, 8) / seen.clamp(min=1 / 128)
    some = (seen > 0).float()
    logs = (torch.log(far.clamp(min=1e-6)) * some).sum((1, 2, 3), keepdim=True)
    return torch.exp(logs / some.sum((1, 2, 3), keepdim=True).clamp(min=1))


def prepare(first, second, albedo, normal, depth, samples, sharp):
    """What the net is told. `samples` is one number for each picture, and `sharp` is 1 where no lens makes colours
    and normals noisy, else 0."""
    color = 0.5 * (first + second)
    bright = exposure(color)
    light = color / (albedo + NONE)
    grey = lambda c: c.mean(1, keepdim=True)
    a, b = grey(first), grey(second)
    apart = (a - b).abs() / (a + b + 0.02 / bright)
    far = depth / (depth + distance(depth))
    many = torch.log2(samples)[:, None, None, None].expand_as(far) / 8
    sharp = sharp[:, None, None, None].expand_as(far)
    known = torch.cat([squash(light * bright), squash(grey(color) * bright), apart, albedo, normal, far, many, sharp], 1)
    return known, light


def clean(net, first, second, albedo, normal, depth, samples, sharp):
    """Sides must be multiples of 32 pixels."""
    known, light = prepare(first, second, albedo, normal, depth, samples, sharp)
    fine, says = net(known)
    fine, says = fine.float(), [s.float() for s in says]
    trust = positive(fine[:, 35:36])
    scales, weight = [light], trust
    for _ in range(LEVELS):
        less = halved(weight)
        scales.append(halved(scales[-1] * weight) / less)
        weight = less
    out = mixed(scales[LEVELS], says[LEVELS - 1][:, :9])
    for own, says in zip(reversed(scales[:LEVELS]), [*reversed(says[:-1]), fine]):
        # First what is seen on this scale and on the one below together, then the kernel: so the squares
        # of the scale below do not show.
        near = 25 if says is fine else 9
        part = share(says[:, near : near + 1])
        out = mixed(part * own + (1 - part) * doubled(out), says[:, :near])
    return out * (mixed(albedo, fine[:, 26:35]) + NONE)


def share(x):
    """Between 0 and 1."""
    w = positive(x)
    return w / (w + 1)
