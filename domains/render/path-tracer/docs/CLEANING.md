# How noise is cleaned out of film pictures

Intel's Open Image Denoise 2.5.1 cleans film jobs wherever it is there. Our own net (`mediaio::clean_net` on the
processor, `gpu::clean_net` on the graphics card) does it where Intel's is not there, fails to run, or is not
worth its start in a small picture; and always with `--denoiser own`. It took the place of the joint a-trous
filter there, which stays only for those who ask for it by name.

## Why Intel's stays the first choice

Ours was to replace it only if at least as good. It is faster and level by FLIP, but further off in how bright
things are, and by eye it is worse in the hall, the dark room, glass and hair at four samples: blotches in
deep shade and noise that stays between hairs.

Nine scenes of `tests/film/stages.rs`, 960x540, 31 December 2026, from `examples/cleaning.rs`. None of them was
learned from, but they did help to choose between eight shapes of the net. Smaller is better.

| Mean of nine scenes | 1 sample | 4 | 16 | 64 |
|---|---|---|---|---|
| FLIP: noisy | 0.335 | 0.231 | 0.150 | 0.096 |
| a-trous filter | 0.267 | 0.168 | 0.105 | 0.066 |
| Intel's | 0.118 | 0.078 | 0.056 | 0.042 |
| Intel's as film jobs use it, with details put back | 0.123 | 0.076 | 0.053 | 0.041 |
| **ours** | **0.107** | **0.077** | **0.054** | **0.040** |
| Off by (part of the brightness): a-trous filter | 0.361 | 0.203 | 0.109 | 0.062 |
| Intel's | 0.095 | 0.066 | 0.050 | 0.039 |
| Intel's as film jobs use it | 0.124 | 0.071 | 0.049 | 0.037 |
| **ours** | **0.102** | **0.072** | **0.051** | **0.039** |

Each scene, the better of Intel's two / ours:

| FLIP | 1 sample | 4 | 16 | 64 |
|---|---|---|---|---|
| room | 0.093 / 0.089 | 0.070 / 0.068 | 0.052 / 0.048 | 0.040 / 0.038 |
| hall | 0.196 / 0.207 | 0.138 / 0.152 | 0.100 / 0.112 | 0.075 / 0.080 |
| helmet | 0.045 / 0.044 | 0.031 / 0.028 | 0.024 / 0.019 | 0.017 / 0.014 |
| cloth | 0.086 / 0.091 | 0.057 / 0.062 | 0.039 / 0.042 | 0.027 / 0.027 |
| hair | 0.091 / 0.093 | 0.065 / 0.064 | 0.049 / 0.051 | 0.036 / 0.041 |
| glass | 0.096 / 0.092 | 0.064 / 0.069 | 0.048 / 0.047 | 0.039 / 0.035 |
| page | 0.058 / 0.052 | 0.036 / 0.031 | 0.025 / 0.021 | 0.017 / 0.015 |
| dark | 0.259 / 0.212 | 0.147 / 0.171 | 0.101 / 0.111 | 0.084 / 0.089 |
| person | 0.089 / 0.082 | 0.058 / 0.052 | 0.039 / 0.035 | 0.027 / 0.022 |

| Off by | 1 sample | 4 | 16 | 64 |
|---|---|---|---|---|
| room | 0.058 / 0.061 | 0.041 / 0.044 | 0.030 / 0.032 | 0.024 / 0.026 |
| hall | 0.182 / 0.216 | 0.131 / 0.154 | 0.094 / 0.111 | 0.072 / 0.082 |
| helmet | 0.034 / 0.038 | 0.024 / 0.024 | 0.017 / 0.017 | 0.013 / 0.013 |
| cloth | 0.085 / 0.100 | 0.057 / 0.067 | 0.038 / 0.045 | 0.027 / 0.029 |
| hair | 0.081 / 0.090 | 0.068 / 0.071 | 0.053 / 0.056 | 0.038 / 0.043 |
| glass | 0.065 / 0.071 | 0.043 / 0.050 | 0.034 / 0.036 | 0.029 / 0.030 |
| page | 0.054 / 0.063 | 0.038 / 0.037 | 0.025 / 0.023 | 0.015 / 0.015 |
| dark | 0.190 / 0.175 | 0.119 / 0.138 | 0.097 / 0.101 | 0.089 / 0.091 |
| person | 0.093 / 0.104 | 0.062 / 0.062 | 0.042 / 0.039 | 0.027 / 0.024 |

Ours is better for text (`page`), people and hard metal (`helmet`), and in the mean at a single sample.

At 1920x1080 on a Ryzen 7 7445HS with six threads, runs in turns: ours 0.79 to 0.82 s at best and 0.80 to 0.84 s in
the middle, with 1.6 GB of memory; Intel's 0.99 and 0.99 to 1.01 s, with 1.7 GB. While other programs kept the
processor busy it was the other way round, 1.15 to 1.27 against 1.03 to 1.08 s at best. With its details put back,
as film jobs use it, Intel's takes 2.2 s, and the a-trous filter 1.3 to 1.5 s. On an RTX 4050 ours takes 0.35 s.

## The net

`training/net.py` says what it does, step by step; `clean_net.rs` and `clean_net.wgsl` do the same. It never says a
colour: for each pixel it says how much of its neighbours to take, on six scales, so nothing appears that the
tracer did not see. It wants the samples in two halves, since how far those are apart tells how much noise there
is. So a film job is traced in two parts wherever our net may be needed.

What was tried, each in a short training of 5,000 steps: said directly, colours were more than twice as far off as
with weights (stopped after 2,000 steps, and only one way of writing them was tried); a small correction on top of the mixed
picture and two layers for each scale brought nothing. Weights that get small quickly brought most, then 25
instead of nine of them in the full picture, a last step at full size, a wider net, and a word on whether there
is a lens.

## How the weights were made

`platform/mediaio/src/clean_net.bin` holds 2,247,382 weights of two bytes, learned on 31 December 2026 on an RTX 4050 in three
hours. They come from pictures of our own tracer alone, no other pictures and no other net:

```text
cleaning lessons LESSONS 0 193                  (examples/cleaning.rs: scenes put together by chance)
python train.py LESSONS OUT 60000               (training/, with what requirements.txt names)
python pack.py OUT/last.pt clean_net.bin
```

150 of the 193 lessons were fit to learn from, and eight of those were only asked. The last 20,000 steps made
only what was learned from a little better, and nothing else: more steps are not what is missing.
