# Stage 12: pipeline and performance

The pass is one command: model the nose (stage 5), crash that body (stage 6), render it with the viewport (stage 9; the stage 4 rasterizer is not in this repo), and write an MP4, from a studio session (stage 11).

```
cargo run --offline -- pipeline --body scenarios/validation_wall.bsn --out out --steps 5 --extrude 0.05 --fps 10 --dt 0.001 --substeps 10 --gravity 0
```

That writes `out/skin.bsm` and `out/crash.mp4` and prints `model_ms`, `sim_ms`, `render_ms`, and `encode_ms`. The camera is fixed: eye (0, 1.2, 8), target (0.5, 1.2, 0), up (0, 1, 0), 50° vertical field, 64×64 unless `--width` and `--height` say otherwise. Defaults for an omitted `--dt`, `--substeps`, or `--gravity` are `Config::default` (0.01 s, 10, 9.81 m/s²). `examples/pipeline_bench.rs` repeats the validation-wall case and prints medians.

Phase medians, release, 3 runs, 20 steps, this machine:

```
{"runs":3,"steps":20,"model_ms":0.356,"sim_ms":1.240,"render_ms":0.127,"encode_ms":47.513}
```

Encode is the slow step. It is one ffmpeg `libx264` process. Changing the preset would change the file bytes, so it was left as it is. Model, the step, and the point render are each under 2 ms on this case.

## The car step

`examples/profile_step.rs`, release, 5 runs, before this pass (the 3.6 run: `pad_and_wall.bsn` + `pad_lap.input`, 72 s, 72000 substeps):

| phase | ms | share |
| --- | --- | --- |
| solver step | 106.87 | 33.1% |
| apply_yield + apply_unload | 75.46 | 23.4% |
| Car::pre_step | 54.27 | 16.8% |
| first-contact + check | 49.12 | 15.2% |
| Car::post_step | 21.04 | 6.5% |
| collide | 9.04 | 2.8% |
| real `Sim::advance` loop | 319.64 | |

The solver's share is the square root in the beam force. The force is `k (len - rest) + c v_rel` along the beam, and `len` is that square root. Dropping it changes the force. A cache of the yield shortcut's squared band was timed on the same profile and did not move the yield share, so it was not kept. `clearly_within` already skips the square root for a beam that is safely inside its yield band.

## The settle report

The settle loop asked for every beam length twice per substep: once for the energy and once for the strain peak. Those now share one length. The energy additions are the same ones, in the same order. The strain fold is still `max_strain_unbroken`, including its NaN rule (`f64::max` would drop a NaN).

Paired release runs of `bench --runs 9 --case settle`, old binary then new, eight times, nothing else in between. Medians in ms:

| | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| before | 7.503 | 7.828 | 7.532 | 6.795 | 6.909 | 6.962 | 7.169 | 7.220 |
| after | 5.837 | 5.807 | 5.855 | 5.914 | 5.896 | 6.254 | 5.910 | 5.788 |

The median of the eight befores is 7.195 ms. The median of the eight afters is 5.876 ms. Every pair is faster. That is the settle case in `docs/BENCH.md` (the default cube, 10 s). A reuse buffer for the broken-beam list was timed on the `break` case and stayed inside the noise, so the list is still built the way it was.

## What did not move

Accent 7504 was not used to tune anything here. Rio 7751 was not read. The frozen Stage 6 margins are the ones already in the tree: delta-v 6%, peak 18%, peak time 22 ms, duration 10%, OLC 15%, static crush 20%. The cube path with no broken beam still hands the solver the same beam slice.

Gaps from running the pipeline are ranked in `IDEAS.md`.
