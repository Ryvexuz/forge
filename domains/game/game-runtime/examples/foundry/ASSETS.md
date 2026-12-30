# Where everything comes from

The four workers have bodies, clothes, faces and movements from the
[Microsoft Rocketbox avatar library](https://github.com/microsoft/Microsoft-Rocketbox), Copyright (c) 2020 Microsoft,
under the MIT licence in `models/Rocketbox-MIT.txt`. `make_workers.py` changes their colours, puts packs and bands of
light on them and makes the movements fit. The library asks to cite: Gonzalez-Franco et al., "The Rocketbox Library and
the Utility of Freely Available Rigged Avatars", Frontiers in Virtual Reality, 2020.

| Worker | Avatar |
|---|---|
| `worker_1` | `Construction_Male_03` |
| `worker_2` | `Construction_Male_07` |
| `worker_3` | `Construction_Male_04` |
| `worker_4` | `Construction_Female_01` |

What people left lying about, in `props/`, are scans and models from [Poly Haven](https://polyhaven.com), under
[CC0](https://polyhaven.com/license), which asks for nothing. Each is at `https://polyhaven.com/a/` and its name:
`barrel_stove`, `WoodenTable_03`, `wooden_stool_01`, `metal_toolbox`, `bench_vice_01`, `cross_pein_hammer`,
`sledgehammer_01`, `pipe_wrench`, `small_oil_can_01`, `can_rusted`, `wooden_broom`, `wooden_ladder`,
`wooden_bucket_01`, `wooden_crate_01`. `take_props.py` of the Foundry packs the glTF downloads of 1K into one file
each, with smaller pictures for small things.

All other models, and all textures, pictures, effects, sounds and music in this folder are our own. The Python scripts
beside this file make them from nothing but numbers.

| Files | Made by |
|---|---|
| `textures/` | `make_textures.py`, `make_pictures.py`, and `make_fire.py` for `roar.png` |
| `models/worker_*.glb` | `make_workers.py`, `figures.py`, with files of Rocketbox |
| `props/` | `take_props.py`, with files of Poly Haven |
| the other `models/` | `make_models.py`, `shapes.py` |
| `effects/` | `make_effects.py` |
| `materials/` | `make_levels.py`, from those in `platform/materials/ready` |
| `sounds/`, `audio/foundry.bsbank` | `make_sounds.py` |
| `levels/*.bslevel` | `make_levels.py`, `levelfile.py` |

## Loudness

Everything from four seconds on is Ogg Vorbis, written by the libsndfile of the system, and the rest
is WAV. There are no other originals: the script makes the same files again.

Of the files, before the gains in the sound bank and the volumes in the settings. "Loudest" is the
loudest 0.4 seconds, "whole" is gated over the whole file, both after ITU-R BS.1770.
`make_sounds.py` measures and prints this table.

```
rivet_1            0.77 s  peak   -9.0 dB  loudest  -22.2  whole  -25.0 LUFS
rivet_2            0.78 s  peak   -9.0 dB  loudest  -22.4  whole  -25.1 LUFS
rivet_3            0.78 s  peak   -9.0 dB  loudest  -22.7  whole  -25.6 LUFS
rivet_4            0.77 s  peak   -9.0 dB  loudest  -22.5  whole  -25.2 LUFS
hit_iron_1         0.68 s  peak  -13.0 dB  loudest  -33.4  whole  -35.9 LUFS
hit_iron_2         0.69 s  peak  -13.0 dB  loudest  -30.5  whole  -33.0 LUFS
hit_iron_3         0.70 s  peak  -13.0 dB  loudest  -30.6  whole  -33.2 LUFS
hit_iron_4         0.66 s  peak  -13.0 dB  loudest  -29.9  whole  -32.4 LUFS
hit_stone_1        0.32 s  peak  -14.0 dB  loudest  -36.9  whole  -36.9 LUFS
hit_stone_2        0.32 s  peak  -14.0 dB  loudest  -33.9  whole  -33.9 LUFS
hit_stone_3        0.32 s  peak  -14.0 dB  loudest  -34.9  whole  -34.9 LUFS
hit_stone_4        0.32 s  peak  -14.0 dB  loudest  -37.3  whole  -37.3 LUFS
overheat_1         1.30 s  peak  -11.0 dB  loudest  -22.3  whole  -26.9 LUFS
feed_1             2.30 s  peak   -6.0 dB  loudest  -15.0  whole  -18.8 LUFS
coal_1             0.75 s  peak  -10.0 dB  loudest  -24.4  whole  -26.1 LUFS
coal_2             0.75 s  peak  -10.0 dB  loudest  -24.2  whole  -25.4 LUFS
mend_1             0.60 s  peak  -11.0 dB  loudest  -30.4  whole  -33.0 LUFS
hurt_1             0.45 s  peak   -9.0 dB  loudest  -27.0  whole  -27.0 LUFS
hurt_2             0.45 s  peak   -9.0 dB  loudest  -25.6  whole  -25.6 LUFS
hurt_3             0.45 s  peak   -9.0 dB  loudest  -26.8  whole  -26.8 LUFS
fallen_1           1.38 s  peak   -7.0 dB  loudest  -18.9  whole  -23.2 LUFS
rise_1             0.86 s  peak  -11.0 dB  loudest  -22.5  whole  -25.1 LUFS
step_1             0.22 s  peak  -20.0 dB  loudest  -40.4  whole  -40.4 LUFS
step_2             0.21 s  peak  -20.0 dB  loudest  -41.6  whole  -41.6 LUFS
step_3             0.21 s  peak  -20.0 dB  loudest  -41.4  whole  -41.4 LUFS
step_4             0.22 s  peak  -20.0 dB  loudest  -39.7  whole  -39.7 LUFS
step_5             0.22 s  peak  -20.0 dB  loudest  -40.1  whole  -40.1 LUFS
horn_1             4.38 s  peak   -8.0 dB  loudest  -17.8  whole  -19.3 LUFS
arrive_1           2.17 s  peak   -9.0 dB  loudest  -22.4  whole  -28.6 LUFS
all_clear_1        1.59 s  peak  -10.0 dB  loudest  -20.1  whole  -22.9 LUFS
card_1             0.89 s  peak  -11.0 dB  loudest  -22.7  whole  -25.9 LUFS
colossus_1         5.86 s  peak   -5.0 dB  loudest  -15.9  whole  -17.6 LUFS
saw_1              0.55 s  peak  -14.0 dB  loudest  -24.4  whole  -24.7 LUFS
wind_up_1          1.10 s  peak  -11.0 dB  loudest  -19.9  whole  -23.8 LUFS
ram_1              1.62 s  peak   -5.0 dB  loudest  -15.5  whole  -20.6 LUFS
ram_2              1.62 s  peak   -5.0 dB  loudest  -15.4  whole  -20.6 LUFS
spit_1             0.70 s  peak   -9.0 dB  loudest  -23.9  whole  -26.0 LUFS
smash_1            1.41 s  peak   -7.0 dB  loudest  -17.2  whole  -21.7 LUFS
smash_2            1.29 s  peak   -7.0 dB  loudest  -18.4  whole  -22.9 LUFS
smash_3            1.26 s  peak   -7.0 dB  loudest  -18.1  whole  -22.0 LUFS
stomp_1            0.60 s  peak  -10.0 dB  loudest  -23.9  whole  -26.2 LUFS
stomp_2            0.60 s  peak  -10.0 dB  loudest  -23.5  whole  -25.8 LUFS
stomp_3            0.60 s  peak  -10.0 dB  loudest  -23.4  whole  -25.8 LUFS
boom_1             3.68 s  peak   -4.0 dB  loudest  -12.0  whole  -18.3 LUFS
boom_2             3.68 s  peak   -4.0 dB  loudest  -12.8  whole  -19.1 LUFS
big_boom_1         6.26 s  peak   -2.5 dB  loudest  -10.5  whole  -17.0 LUFS
wall_falls_1       2.57 s  peak   -4.0 dB  loudest  -12.1  whole  -16.1 LUFS
wall_falls_2       2.62 s  peak   -4.0 dB  loudest  -12.2  whole  -17.8 LUFS
built_1            1.60 s  peak   -9.0 dB  loudest  -26.0  whole  -28.0 LUFS
steam_shot_1       0.40 s  peak  -12.0 dB  loudest  -30.3  whole  -30.3 LUFS
steam_shot_2       0.40 s  peak  -12.0 dB  loudest  -31.8  whole  -31.8 LUFS
steam_shot_3       0.40 s  peak  -12.0 dB  loudest  -29.6  whole  -29.6 LUFS
scrap_1            0.33 s  peak  -16.0 dB  loudest  -30.0  whole  -30.0 LUFS
scrap_2            0.33 s  peak  -16.0 dB  loudest  -29.9  whole  -29.9 LUFS
scrap_3            0.33 s  peak  -16.0 dB  loudest  -29.0  whole  -29.0 LUFS
splash_1           1.28 s  peak   -9.0 dB  loudest  -24.8  whole  -30.3 LUFS
bell_1             4.05 s  peak   -9.0 dB  loudest  -20.8  whole  -27.2 LUFS
furnace_hit_1      4.22 s  peak   -5.0 dB  loudest  -14.5  whole  -21.1 LUFS
warn_1             1.31 s  peak  -13.0 dB  loudest  -23.1  whole  -25.0 LUFS
furnace_low_1      5.00 s  peak  -14.0 dB  loudest  -27.1  whole  -29.0 LUFS
furnace_high_1     5.00 s  peak  -17.0 dB  loudest  -30.2  whole  -31.6 LUFS
yard_air_1         8.00 s  peak  -20.0 dB  loudest  -32.9  whole  -35.8 LUFS
won_1              5.40 s  peak   -8.0 dB  loudest  -19.0  whole  -22.9 LUFS
lost_1             6.25 s  peak   -8.0 dB  loudest  -19.3  whole  -23.6 LUFS
tick_1             0.21 s  peak  -18.0 dB  loudest  -34.4  whole  -34.4 LUFS
ui_press_1         0.20 s  peak  -16.0 dB  loudest  -32.1  whole  -32.1 LUFS
ui_move_1          0.07 s  peak  -23.0 dB  loudest  -43.2  whole  -43.2 LUFS
ui_back_1          0.20 s  peak  -17.0 dB  loudest  -32.8  whole  -32.8 LUFS
music_air         34.29 s  peak   -9.4 dB  loudest  -20.6  whole  -23.0 LUFS
music_bass        34.29 s  peak  -10.9 dB  loudest  -21.8  whole  -24.0 LUFS
music_drums       34.29 s  peak   -6.2 dB  loudest  -18.9  whole  -23.0 LUFS
music_strings     34.29 s  peak  -13.1 dB  loudest  -24.9  whole  -26.0 LUFS
music_horns       34.29 s  peak  -13.1 dB  loudest  -21.9  whole  -25.0 LUFS
all layers of the music together: peak 0.2 dB, -17.1 LUFS
```
