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
| Play and pause with Space, to the start and the end, a frame back and on | yes | yes | |
| Play backwards and faster with J, K and L | yes | no | |
| Loop all of it, or a range that is set with keys or on the ruler | yes | yes | |
| Go to the next and the previous key or edge | yes | yes | |
| Type a time to go there | yes | yes | |
| Time as time code, as frames and as seconds | yes | yes | |
| Frames per second of the sequence, also 23.976 and 29.97 | yes | yes | |
| Zoom at the pointer, scroll, show everything, show what is chosen | yes | yes | |
| The view follows the playhead while it plays | yes | yes | |
| Set the end of the sequence on the ruler | yes | yes | |
| Named marks on the ruler to go to | yes | yes | |
| Slow motion as a track | yes | no | |

## Tracks

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Position, turn and size, each axis on its own | yes | yes | |
| Any other value of an object, such as the brightness of a lamp | yes | yes | |
| Clips of figures | yes | yes | |
| Clips on a part of the body, over others | yes | yes | |
| Move along with something else, or with a joint | yes | no | |
| Camera cuts, and views that go over into each other | yes | with Cinemachine | |
| Sounds, with their picture | yes | yes | |
| Events for scripts | yes | yes | |
| Lines of text | yes | no | |
| Shots, and sequences in each other | yes | yes | |
| Fade and black bars | yes | no | |
| Folders | yes | yes | |
| Turn tracks off, lock them, show only some | yes | yes | |
| Put tracks in another order | yes | yes | |
| Search for tracks | yes | no | |
| The value at the playhead beside the name, to be changed there | yes | yes | |
| Things that are only there during the cutscene | yes | yes | |

## Clips, shots and other items

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Choose one or many: click, Shift, Ctrl, a box, everything before or after the playhead | yes | yes | |
| Move, trim at both ends, also to the playhead, split | yes | yes | |
| Copy, cut, paste at the playhead, duplicate, duplicate by dragging | yes | yes | |
| Snap to frames, keys, items and the playhead | yes | yes | |
| Move by a frame with the keyboard, and by an amount that is typed | yes | yes | |
| Overlapping clips go over into each other, and the overlap shows | yes | yes | |
| Ease in and out by dragging at the item | yes | yes | |
| Another shape for a blend | yes | yes | |
| Change the speed by dragging an edge | yes | yes | |
| Loops show where they begin again | yes | yes | |
| Push what follows along (ripple), or cut it off (replace) | no | yes | |
| What happens before, between and after clips | yes | yes | |
| Put a clip on another object | yes | yes | |

## Keys and curves

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Key everything, or only position, turn or size | yes | yes | |
| Key from where a thing stands, and on its own when it is moved | yes | yes | |
| Keys of all axes as one on the track above them | yes | yes | |
| Several curves on top of each other | yes | yes | |
| Smooth, linear, hold, and by hand with handles, joined or broken, also longer or shorter | yes | yes | |
| Flatten and straighten handles | yes | yes | |
| Move and scale many keys in time and in value | yes | yes | |
| Exact time and value of a key | yes | yes | |
| Add a key on a curve without changing the curve | yes | yes | |
| Fit into view: all, or what is chosen | yes | yes | |
| Curves of very different size next to each other | yes | no | |
| Curves that go on past their keys: straight, again, there and back | yes | yes | |
| Fewer keys for the same curve, and a key on each frame | yes | no | |
| An older curve behind the new one, to compare | yes | no | |
| Filters for recorded movement | yes | no | |

## Working with it

| What | Sequencer | Timeline | Here |
|---|---|---|---|
| Undo and redo for everything | yes | yes | |
| The level shows the time at the playhead, and is as before afterwards | yes | yes | |
| Look through the camera of the cutscene, and fly with it | yes | with Cinemachine | |
| Hear sounds, also while the playhead is dragged | yes | yes | |
| Everything with the keyboard, and with a screen reader | partly | partly | |
| Write the cutscene as a video | yes | with Recorder | |
| Exchange with other programs (FBX, EDL) | yes | with FBX Exporter | |
| Takes, and recording what happens in the game | yes | no | |
