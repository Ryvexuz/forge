# The yardstick for the interface

Judges the toolkit under Studio's screens from outside: the real screens, the same input every
time. How to run it is at the top of `main.rs`.

- `egui/` holds what every screen looks like with egui 0.38.1, light and dark, and what a screen
  reader hears of it. `ui_yardstick pictures FOLDER TO` makes the same again and
  `ui_yardstick compare egui TO` compares. Two runs differ by one step of 255 in at most 2 of
  100,000 pixels. The effect screen writes how long it took to work something out, so that one
  label may differ.
- Previews show empty places, for these pictures are made without a graphics card.

## With egui as it comes, 31 December 2026

Ryzen with Radeon 740M and RTX 4050, release build, 1920 by 1080, all builds held still. Best of 3
to 5 runs for the time of the thread, 2 for the Radeon, 1 for the RTX and for 3840 by 2160. Frames
follow each other without a pause, so the processor runs at full speed.

### Time on the thread of the window, ms per frame

| Screen | Case | middle | 99 of 100 | worst | triangles | allocations |
|---|---|---|---|---|---|---|
| level, 3,000 objects | nothing happens | 0.98 | 1.65 | 1.77 | 0.18 | 2,055 |
| | scroll the objects | 1.19 | 1.55 | 2.28 | 0.22 | 2,051 |
| | drag a number | 1.33 | 1.72 | 2.90 | 0.22 | 2,212 |
| | type a filter | 0.81 | 0.89 | 0.99 | 0.13 | 1,662 |
| | drag a panel edge | 1.20 | 1.42 | 1.51 | 0.17 | 3,063 |
| | a menu is open | 0.97 | 1.43 | 1.81 | 0.19 | 2,040 |
| | resize | 1.34 | 1.48 | 1.55 | 0.17 | 3,616 |
| sequence, 50,000 keys | nothing happens | 1.17 | 2.16 | 2.32 | 0.43 | 6,328 |
| | scroll, all open | 1.10 | 2.10 | 2.28 | 0.37 | 6,151 |
| | drag the playhead | 1.16 | 2.23 | 2.53 | 0.41 | 7,522 |
| | curves of a role | 1.37 | 1.79 | 2.61 | 0.48 | 8,148 |
| graph, 60 states | nothing happens | 1.99 | 2.23 | 2.29 | 1.49 | 5,347 |
| | move the board | 1.84 | 2.47 | 2.53 | 1.06 | 5,496 |
| | zoom | 1.85 | 3.16 | 4.70 | 0.29 | 7,732 |
| script, 2,000 lines | typing | 0.14 | 0.22 | 0.48 | 0.04 | 737 |
| | walk with the keys | 0.63 | 1.16 | 1.21 | 0.06 | 3,609 |
| project, 100,000 files | scroll fast | 1.53 | 5.19 | 6.84 | 0.22 | 4,395 |
| | scroll all as a grid | 1.68 | 2.60 | 3.08 | 0.20 | 4,508 |
| | type a search | 0.50 | 0.94 | 1.19 | 0.20 | 1,646 |
| sound, 80 events | nothing happens | 0.82 | 1.23 | 1.28 | 0.53 | 2,311 |
| | drag a number | 1.20 | 1.40 | 1.53 | 0.66 | 6,467 |

A screen that shows 120 pictures a second has 8.3 ms for each. Memory at the end: level 87 MB,
sequence 33, graph 31, script 43, project 149, sound 29.

### Graphics card, ms per frame

| | level | sequence | graph | script | project | sound |
|---|---|---|---|---|---|---|
| Radeon 740M, 1920 by 1080 | 2.83 | 1.66 | 1.56 | 0.76 | 0.92 | 1.43 |
| Radeon 740M, 3840 by 2160 at 200% | 5.1 | 5.4 | 4.8 | | | 2.3 |
| RTX 4050, 1920 by 1080 | 0.15 | 0.09 | 0.09 | 0.04 | | 0.09 |
| RTX 4050, 3840 by 2160 at 200% | 0.50 | | 0.28 | | | |

The card rests between these frames and runs slowly, so the times of the Radeon are upper bounds:
its times for the level differ from case to case by a factor of two at 3840 by 2160.

### Frames from an event to the picture that answers it

The frame that gets the event is 1. "Last" is when the picture stands still again.

| | first | last |
|---|---|---|
| pointer on a menu or a row | 1 | 1 |
| **a menu opens** | **2** | 6 |
| press on a row, its properties show | 1 | 2 |
| a step of the wheel | 1 | 4 |
| 12 points on a touchpad | 1 | 8 |
| an edge is dragged | 1 | 1 |
| a letter in a script | 1 | the caret blinks |

From nothing to the level on the screen: 0.27 to 0.32 s on the Radeon and 0.31 to 0.63 s on the RTX
4050, 3 and 5 runs, without the first one after a pause. Most of it is the start of the driver;
fonts, theme and pipelines take 9 to 22 ms. (The first version of this yardstick connected to the
card twice and gave 0.45 and 0.75 s.) The first picture of the start page takes 3 to 13 ms, that of
the level 11 to 30 ms.

### Text and shapes against their outlines

Difference in percent of full ink, over the pixels with ink, at 100 / 125 / 150 / 200%.

| | on black | on white |
|---|---|---|
| usual text | 32 / 18 / 19 / 20 | 25 / 10 / 12 / 15 |
| small text | 18 / 24 / 18 / 17 | 8 / 17 / 12 / 11 |
| heading | 18 / 19 / 17 / 14 | 12 / 15 / 12 / 10 |
| code | 29 / 22 / 21 / 17 | 21 / 14 / 12 / 11 |

Most of this is on purpose: egui moves outlines up and down to whole pixels, which makes letters
crisper than they truly are (the `grey` column), and makes light text on dark heavier.

| | middle | worst pixel |
|---|---|---|
| thin lines and curves | 4 to 8 | 50, at their ends only |
| discs from 8 up, triangles | 1 to 2 | 5 to 22 |
| disc of 3.5 | 5 to 9 | 13 to 27 |
| rings | 2 to 5 | 5 to 12 |
| rounded rectangle, rounded frame | 2, 5 to 7 | 22 to 38, in the corners |

egui lays the stroke of a circle around its radius and not on it; the yardstick takes it at that.

### Whose time it is

Share of the samples of a profiler; memory work counts for whoever asked for it.

| | our own code | egui and its text |
|---|---|---|
| level | 54% | 46% |
| sequence | 46% | 53% |
| script | 23% | 74% |

## With what studio-ui puts right beside egui, 31 December 2026

Before and after in turns, 6 to 9 runs, best of each. `platform/ui/DESIGN.md` says what was done.

| Screen | Case | middle | worst |
|---|---|---|---|
| graph | nothing happens | 2.03 → 0.51 | 2.31 → 0.57 |
| | drag a state | 2.03 → 0.57 | 2.60 → 1.31 |
| | move the board | 1.79 → 0.96 | 2.25 → 1.24 |
| | zoom | 1.77 → 1.80 | 4.17 → 3.63 |
| sound | nothing happens | 0.70 → 0.47 | 0.84 → 0.55 |
| | drag a number | 1.02 → 0.67 | 1.26 → 0.84 |
| | playing | 0.92 → 0.46 | 1.08 → 0.52 |
| level | nothing happens | 0.85 → 0.90 | 1.10 → 1.07 |
| | drag a number | 0.98 → 0.93 | 2.16 → 2.10 |
| | drag a panel edge | 1.15 → 1.10 | 1.53 → 1.23 |
| sequence | nothing happens | 0.91 → 0.92 | 1.82 → 1.82 |
| | scroll, all open | 0.86 → 0.87 | 1.83 → 2.04 |
| script | typing | 0.14 → 0.14 | 0.20 → 0.22 |
| project | scroll fast | 1.06 → 1.04 | 1.74 → 1.75 |
| | pointer over files, a tip opens | 0.34 → 0.34 | 0.43 → 0.69 |

Memory at the end, and at most, in MB: level 86, 149 → 74, 134; project 146, 156 → 59, 148;
sequence 33, 48 → 32, 47; graph 31, 37 → 37, 37; sound 29, 32 → 33, 33; script 41, 51 → 53, 53.
The end of the project screen differs from run to run by as much as that.

A menu opens in frame 1 and not 2. The pictures are the same but for number fields in narrow
panels, whose letter and number lay over each other: `script-125` and `sound-150` in `egui/` are
the new ones.

## With less asked for in each frame, later on 31 December 2026

Before (6e9cd063) and after in turns, 5 to 16 runs, best of each. The other agents built meanwhile, so
the worst frames of level and sequence say little.

| Screen | Case | middle | worst | allocations |
|---|---|---|---|---|
| sound | nothing happens | 0.47 → 0.20 | 0.69 → 0.24 | 2,324 → 1,134 |
| | drag a number | 0.68 → 0.41 | 0.89 → 0.60 | 6,480 → 5,286 |
| graph | nothing happens | 0.51 → 0.42 | 0.61 → 0.55 | 5,329 → 2,467 |
| | zoom | 1.75 → 1.68 | 3.72 → 3.60 | 7,739 → 4,876 |
| sequence | nothing happens | 0.94 → 0.85 | 2.82 → 2.17 | 6,333 → 2,642 |
| | playing | 0.94 → 0.85 | 3.09 → 4.48 | 7,690 → 4,043 |
| level | nothing happens | 0.82 → 0.79 | 2.65 → 1.66 | 2,081 → 1,870 |
| | drag a number | 0.87 → 0.88 | 2.70 → 2.92 | 2,222 → 2,028 |
| project | scroll fast | 1.06 → 1.09 | 1.85 → 2.18 | 4,197 → 4,339 |
| | pointer over files, a tip opens | 0.34 → 0.34 | 0.70 → 0.40 | 1,793 → 2,205 |
| script | typing | 0.14 → 0.15 | 0.22 → 0.22 | 738 → 737 |

Memory is as before. All pictures but those of the start page in the dark changed, for the reasons in
`platform/ui/DESIGN.md` under "How it looks"; `egui/` has the new ones. The effect
screen writes how long its particles took, so its two pictures can differ in that number.
