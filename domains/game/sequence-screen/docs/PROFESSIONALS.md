# What people who make cutscenes rely on

Taken from the public documentation of the two most used tools, read in December 2026:

- **Unreal Engine, Sequencer** (dev.epicgames.com): *Sequencer Hotkeys*, *Sequencer Cinematic Toolbar*, *Sequencer
  Track List*, *Creating Animation Keyframes*, *Animation Curve Editor*
- **Unity, Timeline 1.8** (docs.unity3d.com, `com.unity.timeline@1.8`): *Timeline window*, *Edit modes*, *Blending
  clips*, *Curves view*, *Markers and signals*, *Preferences*

The last column says whether this editor has it. **Partly** and **no** say what is missing.

## Time

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Play and pause with Space, to the start and the end, a frame back and on | yes | yes | yes |
| Play backwards and faster with J, K and L | yes | no | yes |
| Loop all of it, or a range that is set with keys or on the ruler | yes | yes | yes |
| Go to the next and the previous key or edge | yes | yes | yes |
| Type a time to go there | yes | yes | yes |
| Time as time code, as frames and as seconds | yes | yes | yes |
| Frames per second of the sequence, also 23.976 and 29.97 | yes | yes | yes |
| Zoom at the pointer, scroll, show everything, show what is chosen | yes | yes | yes |
| The view follows the playhead while it plays | yes | yes | yes |
| Set the end of the sequence on the ruler | yes | yes | yes |
| Named marks on the ruler to go to | yes | yes | yes |
| Slow motion as a track | yes | no | no: a clip, a shot and the whole cutscene have a speed, but it cannot change on the way |

## Tracks

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Position, turn and size, each axis on its own | yes | yes | yes |
| Any other value of an object, such as the brightness of a lamp | yes | yes | yes |
| Clips of figures | yes | yes | yes |
| Clips on a part of the body, over others | yes | yes | no: a clip moves the whole figure. An animation graph with layers can be led by a value track |
| Move along with something else, or with a joint | yes | no | yes |
| Camera cuts, and views that go over into each other | yes | with Cinemachine | yes |
| Sounds, with their picture | yes | yes | yes |
| Events for scripts | yes | yes | yes, not sent while the editor plays, for no game runs then |
| Lines of text | yes | no | yes |
| Shots, and sequences in each other | yes | yes | yes |
| Fade and black bars | yes | no | yes |
| Folders | yes | yes | yes |
| Turn tracks off, lock them, show only some | yes | yes | yes |
| Put tracks in another order | yes | yes | yes |
| Search for tracks | yes | no | yes |
| The value at the playhead beside the name, to be changed there | yes | yes | yes |
| Things that are only there during the cutscene | yes | yes | yes |

## Clips, shots and other items

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Choose one or many: click, Shift, Ctrl, a box, everything before or after the playhead | yes | yes | yes |
| Move, trim at both ends, also to the playhead, split | yes | yes | yes |
| Copy, cut, paste at the playhead, duplicate, duplicate by dragging | yes | yes | yes |
| Snap to frames, keys, items and the playhead | yes | yes | yes |
| Move by a frame with the keyboard, and by an amount that is typed | yes | yes | yes |
| Overlapping clips go over into each other, and the overlap shows | yes | yes | yes |
| Ease in and out by dragging at the item | yes | yes | yes |
| Another shape for a blend | yes | yes | yes |
| Change the speed by dragging an edge | yes | yes | yes |
| Loops show where they begin again | yes | yes | yes |
| Push what follows along (ripple), or cut it off (replace) | no | yes | yes |
| What happens before, between and after clips | yes | yes | yes |
| Put a clip on another object | yes | yes | yes |

## Keys and curves

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Key everything, or only position, turn or size | yes | yes | yes |
| Key from where a thing stands, and on its own when it is moved | yes | yes | yes |
| Keys of all axes as one on the track above them | yes | yes | yes |
| Several curves on top of each other | yes | yes | yes |
| Smooth, linear, hold, and by hand with handles, joined or broken, also longer or shorter | yes | yes | yes |
| Flatten and straighten handles | yes | yes | yes |
| Move and scale many keys in time and in value | yes | yes | yes |
| Exact time and value of a key | yes | yes | yes |
| Add a key on a curve without changing the curve | yes | yes | yes |
| Fit into view: all, or what is chosen | yes | yes | yes |
| Curves of very different size next to each other | yes | no | yes |
| Curves that go on past their keys: straight, again, there and back | yes | yes | yes |
| Fewer keys for the same curve, and a key on each frame | yes | no | yes |
| An older curve behind the new one, to compare | yes | no | yes |
| Filters for recorded movement | yes | no | yes |

## Working with it

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Undo and redo for everything | yes | yes | yes |
| The level shows the time at the playhead, and is as before afterwards | yes | yes | yes |
| Look through the camera of the cutscene, and fly with it | yes | with Cinemachine | yes |
| Hear sounds, also while the playhead is dragged | yes | yes | yes, from the roles that they come from. Events of a sound bank only while it plays, not while dragging |
| Everything with the keyboard, and with a screen reader | partly | partly | yes |
| Write the cutscene as a video | yes | with Recorder | no |
| Exchange with other programs (FBX, EDL) | yes | with FBX Exporter | no: models with their clips come from glTF, the file itself is JSON |
| Takes, and recording what happens in the game | yes | no | no |

## What is missing

In the order in which it would help most:

1. **A track for slow motion.** The game goes on with a cutscene at one speed, also for the other players, so this
   needs a change there first.
2. **Clips on a part of the body.** The game mixes clips for the whole figure.
3. **A video of the cutscene**, and takes of what happens in a game.
4. **FBX and EDL**, to go on in other programs.
