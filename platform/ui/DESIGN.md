# An interface toolkit of our own, or egui?

**egui stays.** A toolkit of our own could not be better in anything a person notices, and it would
put every screen at risk. What a person does notice can be put right in this crate, under the
screens and beside egui. The numbers are from `host/studio/examples/ui_yardstick`, whose README has
all of them.

## What there is to win

| | with egui | the best a toolkit of our own could do |
|---|---|---|
| time per frame, middle of every case | 0.1 to 2.0 ms | about half of it: the rest is our own code |
| worst frame of every case | 0.2 to 6.8 ms | the same peaks, less egui's share |
| budget at 120 pictures a second | 8.3 ms | 8.3 ms |
| from an event to its picture | the same frame, menus one later | the same frame |
| from the start to the level | 0.3 to 0.6 s, mostly the driver's start | the same |
| lines and curves against exact edges | 4 to 8% off | 0%, hardly to be seen at 100% |
| text | shaped, hinted, four places per pixel | the same with `platform/text` |
| memory | 29 to 149 MB, mostly the screens' data | a few MB less |

In the level editor 54% of the time is in `level_screen`, `game_editor` and `studio_ui`. If egui took
no time at all, the frame would take 0.5 ms and not 1.0. Nobody sees that. With nothing to show,
Studio draws no frames at all, so it costs no power either.

Against that stand 21,000 lines of this crate and 14 screens written with egui's names, and all that
egui already does and that is seen only once it is missing: input methods, screen readers, text
editing, popups inside popups, several windows, touch.

## What others do best

Read from public descriptions, and from sources only where the licence allows it.

| Toolkit | Licence | What it does best |
|---|---|---|
| egui | MIT or Apache-2.0 | screen code is plain code; a second pass where the first only measured |
| Dear ImGui | MIT | very little work per control; one buffer for all triangles |
| GPUI | Apache-2.0 | a view that did not change keeps its layout and picture; few batches |
| Flutter | BSD-3-Clause | borders that a new layout or a new picture does not cross |
| Slint | GPL, royalty-free or paid; descriptions only | draws only the parts of the window that changed |
| Clay | zlib | layout of a whole screen in microseconds, in one block of memory |
| iced, Masonry | MIT, Apache-2.0 | a tree that stays, with accessibility built in |

For comparison: [Zed gives](https://zed.dev/blog/this-month-in-gpui-2026-11) 3.9 ms for the middle
frame of its editor with GPUI. It is another program on another computer, so it only shows the size
of such numbers. Our script editor takes 0.14 ms while typing.

## The design, should it ever be needed

- Screen code stays immediate. Each control has an id; its layout, shaped text and shapes are kept
  under it with a mark of what they were made from, and are used again while the mark is the same.
- Layout goes through a screen twice within a frame, first for sizes, then for places, so nothing
  jumps and a popup is right in its first picture.
- Shapes go to the card as one small record each (rectangle with round corners and edge, line,
  curve, letter, picture), and a shader works out how much of each pixel they cover. `software.rs`
  uses the same formula, so tests see the same picture.
- Text through `platform/text`, screen readers through accesskit as now.
- It would come in under the names this crate hands on, one screen at a time behind one switch.

It becomes worth it if one of these is true: egui stops being looked after or takes a way we cannot
follow; a real screen takes more than 4 ms in the middle and most of it is egui's; or we need
something that cannot be added from outside, such as an interface inside a 3D world.

## What is put right beside egui

Best middle frame of 6 to 9 runs in turns, on the thread of the window.

| | before | after |
|---|---|---|
| a menu or list shows after | 2 frames | 1 frame (`popups.rs`); a tip has waited for the pointer to rest anyway |
| animation graph with 60 states at rest | 1.7 to 2.0 ms | 0.42 ms: the triangles of its dots are kept (`kept.rs`), a frame gets the memory of the last one (`memory.rs`), and no screen copies its document any more |
| sound bank with 80 events at rest | 0.70 ms | 0.20 ms: also the picture of a sound is kept |
| sequence with 50,000 keys at rest | 0.94 ms | 0.85 ms |
| memory asked for in a frame at rest | graph 5,329 times, sequence 6,333, sound 2,324, level 2,081 | 2,467, 2,642, 1,134, 1,870 |
| memory of the level editor with 3,000 objects | 86 MB, at most 149 | 74 MB, at most 134 |
| number fields in a narrow panel | letter and number over each other | the unit goes first, then the letter |
| panels of the level editor | kept a share of a wrong height if the files were listed in the first frame | the first frame has the heights of all others |
| packages | with `egui_extras` | without, nothing used it |

Level, script and files take as long as before, within a few percent either way; a script takes 0.007
ms more. A frame that opens a menu or a list runs the interface twice. The graph, sound and script
screens keep 4 to 12 MB more between their frames, with at most 2 MB more at their peak. Half the
limit in `memory.rs` would give a graph 9 MB back, but then the largest frames get all their memory
anew each time, which a test measures.

What still asks for memory is mostly the text of egui: each word on the screen is a new request in
every frame, though its letters are not laid out again. Keeping them beside egui is not safe, for it
can make the texture of the letters anew at any time.

What could follow, judged by the yardstick: exact edges for lines and curves through a shader of our
own in `gpu_output.rs`, if a person can tell the difference at all.

## How it looks beside DaVinci Resolve, Blender and Unreal's editor

Judged by the 34 pictures of the yardstick on 31 December 2026, the others from memory. Put right:

1. The bar over the texts broke into two lines and left a lonely "6" beside its buttons. The search
   gives way now, and how many texts there are is in a line at the bottom.
2. In the light theme buttons had the colour of the bars, so "Export…", "Time Code" and the lists
   looked like plain words. They are darker now, and a test keeps them apart.
3. A material made from another had a line "tint as Before" under each value. Now there is the same
   small button to reset it as everywhere else, and twice as many values fit.
4. Things to start from filled a column of buttons, one in each line. They follow each other now.
5. Names were cut off in narrow panels, and in wide ones their controls were far away. Names get
   more room where three numbers beside each other still fit, never more than 200 points, and some
   are shorter. Angles say "60°" and not "Height of view °".
6. The sounds were listed 1, 10, 11, 2. They are in the order people count.
7. From far away the arrows of an animation graph hid its states. They get thinner.

Still to do, as proposals:

8. **The left column of an editor inside the level editor** shows two and a half of 80 sounds,
   because its lower half always takes as much. Two tabs instead, "Contents" and "Properties", each
   with the whole height, and a click on something goes to its properties, as in Unreal's narrow
   panels. Or the column moves into the "Properties" panel at the right, which shows an object of the
   level meanwhile that nobody works on. The second saves 290 points of width as well.
9. **The start page** is two lists in an empty window. The other editors show what can be opened: a
   row of large cards, each with the last picture of the level, its name, its folder and when it was
   open, the newest first and twice as large; under it smaller cards for new projects, with a picture
   of each. At the right in small print: what is new, and the manual.
10. **An animation graph from far away** has empty boxes. Under a zoom of 60% a state could show its
   name alone, in letters that stay 10 points large and may run over the edge of the box, and
   transitions between the same two states could be one line.
