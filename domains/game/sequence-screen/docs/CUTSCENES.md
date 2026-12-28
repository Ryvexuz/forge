# Making cutscenes

A cutscene is a file that ends in `.bsseq`. It says who moves where, what the camera sees, what is heard and what is
said, over time. [SEQUENCES.md](../../../../platform/sequence/docs/SEQUENCES.md) describes the file, and
[PROFESSIONALS.md](PROFESSIONALS.md) compares this editor to Unreal's Sequencer and Unity's Timeline.

## From nothing to a scene

1. In the level editor, **Create › Cutscene…** makes the file and opens it below the 3D view.
2. Select objects in the level and pick **Add › Roles for What Is Selected**. A role is a name in the cutscene; the level
   says which object plays it. So the same cutscene can be used in another level with others.
3. Put the playhead somewhere, turn on **Key What Is Moved** (R) and move something in the 3D view. A red edge around the
   view says that this becomes a key and not a change of the level.
4. **Add › Camera From This View** puts a camera where you look from now. **Add › Camera Cut** shows it from the playhead
   on. With **Look Through the Camera** (Ctrl+Shift+C) you see what players will see, and while keys are made you fly the
   camera itself.
5. Drag sounds from the project onto the timeline. Add clips to roles with a figure, lines for what is said, and marks
   for what scripts are to do.
6. Space plays it. Ctrl+S saves it.

To let a game play it, drag the file from the project into the level. The object that this makes has the cutscene: it can
start by itself, or a script starts it.

The level shows the time under the playhead, but does not change. Close the panel, or press **Stop and Put Everything
Back**, and everything is where it was. When a game is played in the editor, it begins with the level as it is.

## The parts of the window

**The list** on the left has one row for each track: those of the cutscene itself, then the roles. A click selects a
track, a double click renames a role. The number beside a curve is its value at the playhead; type or drag another one to
make a key. The three buttons at the end set a key or add something, turn the track off, and lock it. Drag roles to put
them in another order or into a folder.

**The timeline** shows clips, holds, cuts, shots, sounds, lines, marks and keys. The wheel scrolls the tracks, with Shift
it scrolls in time, and with Ctrl it zooms at the pointer. The middle button moves everything. A click on the ruler moves
the playhead; Shift and a drag there set the part to loop.

**The curves** (C) show the tracks that are selected, on top of each other. Pull keys and handles, or drag the edges of
the frame around several keys to scale them in time or in value.

**The properties** on the right show what is selected with all its numbers.

## With the mouse on the timeline

| What | How |
|---|---|
| Choose more, or take away | Shift, Ctrl, or a box from an empty place |
| Move | drag; with Alt, a copy |
| Trim | drag an edge |
| Change the speed of a clip or shot | Ctrl and drag an edge |
| Blend a clip in or out | drag the small handles at its upper corners |
| Give a clip to another role | drag it to the track of that role |
| Add a key or an item | double click on an empty place of its track |
| Open a shot | double click |
| Take back a drag | Escape before letting go |

Things snap to frames, keys, edges and the playhead. N turns that off.

**Before It** and **After It** in the properties of a clip say what the figure does up to the next clip: nothing of it,
stand still as at the edge, or go on with the clip. A line on the track shows it. **Shape of the Blend** says how a clip
comes in while the one before it goes out.

## When things meet

Under **More › When Things Meet**, one of three ways is on:

- **Overlap and Blend** (Ctrl+1): clips that overlap go over into each other. Everything else stays where it is.
- **Push What Follows Along** (Ctrl+2): everything after on the same track goes along when something is moved, trimmed or
  made faster, and what is pasted gets room.
- **Replace What Is Covered** (Ctrl+3): what is covered by something else is cut away.

**Delete and Close the Gap** (Ctrl+Delete) takes something out and moves what follows to where it was.

## Keys on the keyboard

| Time | |
|---|---|
| Space | play and pause |
| J, K, L | backwards, stand still, forwards; again for faster |
| ← → | one frame; with Shift ten |
| Home, End | the start and the end |
| , and . | the key or edge before and after; with Shift the marks |
| Page Up, Page Down | loop the shot before and after |
| I, O | loop from here, loop to here; / loops what is selected, Shift+/ everything |
| Ctrl+T | type a time |
| Ctrl+Shift+T | time code, frames or seconds |

| Keys and items | |
|---|---|
| S | key everything of the selected role; Shift+W, E, R only position, turn, size |
| R | key what is moved |
| 1 2 3 4 | smooth, linear, hold, by hand; 5 levels handles, 6 joins them |
| Ctrl+/ | split |
| Ctrl+, and Ctrl+. | begin here, end here |
| Alt+← → | move by a frame; with Shift by ten |
| Ctrl+M | move by an amount that is typed |
| [ and ] | select the one before and after; with Ctrl everything before and after |
| M, Shift+M | a mark for scripts, a note for people |

| View | |
|---|---|
| F, A | show what is selected, show everything |
| + and − | closer, farther |
| C | curves |
| Shift+H, L, S | turn a track off, lock it, show only this role |

Every command is also in a menu, and everything that can be seen on the timeline has a name for screen readers.

## What the level shows

- Places are next to the object that has the cutscene. Move that object, and the scene moves with it.
- Something with no keys for an axis stays as the level has it.
- Who holds on to a joint goes with it, as in the game.
- Values that can have a track are those that the game can change:
  - `visible` hides an object and everything below it
  - `light`, `light.color`, `light.intensity`, `light.range` for a lamp
  - `tint` and `glow` for a model
  - `effect`, `effect.amount`, `effect.size`, `effect.speed`, `effect.color`, `effect.opacity` for particles
  - `camera.fov`, `camera.focus` and `camera.stop` for a camera: its field of view, how many metres away it is sharp, or 0
    for everywhere, and how wide the lens is open. `shape.NAME` and `graph.NAME` for a figure
  - `property.NAME` for scripts, which shows nothing here

  Colours have a colour field in the properties, and `visible`, `light` and `effect` a switch. Both make keys at the
  playhead. The keys of a switch hold until the next one.
- Fade, bars and lines show while you look through the camera of the cutscene.
- A line, and the name of who says it, can be a [text of the game's languages](../../../../platform/words/docs/WORDS.md):
  **Text Key** and **Name Key** in the properties choose one. The timeline then shows the key, and the 3D view the line in
  the **Player's Language** of the level.
- Sounds that come from a role are heard from there, by whoever looks at the level or by the camera of the cutscene.
  Echoes and walls in between are left to the game.

## How fast it is

Measured with `examples/sequence_bench.rs` on a cutscene of 200 roles with 48,600 keys, a file of 3.2 MB, in a window of
1920 × 1080 points. A number is a whole frame of the panel on one thread, without drawing its triangles. It is a release
build on a laptop (Ryzen 7 7445HS) that built other things at the same time, on 25 December 2026. Each cell has the
lowest and the highest of three runs.

| | Middle, ms | 99 of 100, ms | Slowest, ms |
|---|---|---|---|
| First frames | 3.9 to 8.7 |  | 9.2 to 13.4 |
| Nothing happens | 5.2 to 5.4 | 8.4 to 8.9 | 8.8 to 9.7 |
| The pointer goes over the tracks | 4.4 to 5.5 | 7.1 to 9.5 | 9.4 to 10.6 |
| Scrolling through the tracks | 5.0 to 5.5 | 7.5 to 9.8 | 8.7 to 12.7 |
| Zooming in and out | 2.3 to 2.4 | 4.0 to 6.7 | 6.4 to 7.3 |
| Opening all tracks | 2.5 to 2.9 |  | 3.9 to 6.8 |
| Scrolling with all tracks open | 2.7 to 3.9 | 4.5 to 9.1 | 5.6 to 20.6 |
| Playing | 2.8 to 5.1 | 4.5 to 10.9 | 4.8 to 18.2 |
| Dragging the playhead | 2.2 to 5.9 | 4.2 to 7.8 | 4.8 to 9.6 |
| Choosing everything | 3.0 to 17.4 |  | 7.6 to 39.0 |
| Moving everything by a frame | 14.1 to 29.8 | 17.8 to 43.3 | 20.3 to 47.3 |
| Undoing and redoing that | 4.6 to 10.0 | 7.2 to 14.0 | 7.7 to 14.1 |
| Opening the curves of everything | 11.9 to 29.2 |  | 15.1 to 31.4 |
| The curves of everything | 13.2 to 21.4 | 18.6 to 35.1 | 20.8 to 37.2 |
| Nothing chosen | 12.3 to 17.2 | 15.0 to 21.1 | 15.1 to 23.3 |

A frame at 60 pictures a second has 16.7 ms. Only what touches all 48,600 keys at once goes over that often. Scrolling
and playing had a single frame over it in one run each. Opening the file took 25 to 42 ms.

Saving took 0.8 to 4.5 s, and the window waits for it. That was the disk: it was so busy that writing 3.2 MB of
nothing and waiting until they are safe took 2.2 to 6.9 s in the same minutes.
