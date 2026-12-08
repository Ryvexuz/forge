# Gaps

Found by running the stage 12 pipeline (`docs/STAGE12.md`) and reading the profile of the 3.6 car step. Ranked by how directly they block the pipeline's done line: model, crash, render, export, from Studio, with no manual fix.

1. **The picture is the point viewport, not the stage 4 rasterizer.** `crash-sim pipeline` renders a white 3×3 block per node. Shaded metal, paint, glass, and rubber are not in this repo. The MP4 is that picture.
2. **Export is an ffmpeg process.** Twenty 64×64 frames cost about 48 ms, almost all of it process start and `libx264`. A preset change would change the file. There is no in-process encoder.
3. **Studio has no window.** The session is headless: a project line, a log line per step, and the viewport buffer. Agent status, a mesh panel, and a phone view are still absent.
4. **The beam force is square-root bound.** On the 72 s car run the solver is about a third of the step. The axial force needs the length. A yield-band cache did not beat the existing `clearly_within` shortcut, which already skips the square root for a beam that is safely elastic.
5. **Node 3.4 is not this pass.** Voronoi debris, handed to rigid bodies, is still the destruction node. Tearing, cutting, and force fracture are the opt-in layer underneath it.
6. **Rio 7751 stays held out.** Accent 7504 is the only calibration car. The frozen margins (delta-v 6%, peak 18%, peak time 22 ms, duration 10%, OLC 15%, static crush 20%) are not a tuning target for a performance change.
7. **Four Linux checks fail on main as well.** `follow_pair_had_impulse_before_refusal`, `pair_0_7_1_238_stays_above_the_bound`, `penetration_replay_passes_1714`, and `rear_end_replay_matches_the_network_run`. They were not loosened to make a timing change look green.
