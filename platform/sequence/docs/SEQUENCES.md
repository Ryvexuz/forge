# Sequences

A sequence is a cutscene, or anything else that goes by a common time: who moves where, which clips
play, what the camera shows, what is heard and what scripts are told. It is a JSON file that ends in
`.bsseq`. Times are seconds from its beginning. What has its usual value can be left out.

```json
{
  "format": "sequence", "version": 1, "length": 8, "ends": "back",
  "roles": [
    { "name": "Guard",
      "position": [[[0, 4], [5, 0]], null, -2],
      "turn": [null, [[0, 90, "hold"], [5, 180]], null],
      "clips": [
        { "at": 0, "length": 5.3, "clip": "walk", "looping": true },
        { "at": 5, "length": 3, "clip": "salute", "file": "../models/moves.glb" }
      ],
      "values": [{ "of": "light.intensity", "parts": [[[0, 0], [2, 8]]] }] },
    { "name": "Camera", "position": [0, 2, [[0, 9], [8, 6]]] }
  ],
  "cuts": [{ "at": 0, "camera": "Camera" }, { "at": 7, "blend": 1 }],
  "sounds": [{ "at": 5.2, "sound": "../sounds/boots.wav", "from": "Guard" }],
  "marks": [{ "at": 6, "name": "open the gate", "always": true }],
  "lines": [{ "at": 5.5, "length": 2, "who": "Guard", "text": "Halt!" }],
  "fade": [[0, 1], [0.5, 0]],
  "bars": 0.2
}
```

## Curves

A curve is a number, or a list of keys `[seconds, value]`. Before the first key and after the last one the value
stays. `null` is a curve without keys: that value is not up to the sequence. The third part of a key says how the curve
goes on from there:

| Third part | The curve |
|---|---|
| nothing | Smooth. It has no corners and does not swing past its keys |
| `"linear"` | Goes straight to the next key |
| `"hold"` | Stays, and jumps at the next key |
| `[a, b, c, d]` | Goes by handles: it arrives with a slope of `a` in values per second, by a handle that reaches over the share `b` of the time to the key before, and leaves with `c` and `d`. A third is the usual reach |
| `[a, b, "linear"]`, `[a, b, "hold"]` | Arrives by such a handle, and then goes straight on or stays |

A curve can go on past its keys. It is written with them as `keys`, and with `before` and `after`:

```json
{ "keys": [[0, 1], [0.5, 0, "hold"], [0.6, 1]], "after": "again" }
```

| `before`, `after` | The curve |
|---|---|
| `stay` | Has the value of the last key, as usual |
| `on` | Goes straight on, the way it goes at that key |
| `again` | Begins again and again |
| `further` | Begins again and again, each time from where it was |
| `mirror` | Goes back and forth |

## The sequence

| Field | Meaning |
|---|---|
| `length` | Seconds |
| `frames` | Frames per second that it is made in, usually 30. Editors snap to them, the game shows as many as it can |
| `ends` | `back`: everything is as it was before. `stay`: everything stays as at the end. `again`: from the beginning |
| `roles` | Who takes part |
| `cuts` | `at`, `camera` is the role whose camera shows from then on, or none for that of the game. In `blend` seconds the view goes over |
| `sounds` | `at`, `sound` is a file. `event` for one of a sound bank, `from` is a role, `start` is where in the sound it begins, `volume`, `length` with `fade` ends it early |
| `marks` | `at`, `name` is an event for scripts, `to` a role that hears it too. `always` also when it is skipped |
| `lines` | `at`, `length`, `text` on the screen, and `who` says it. Both can be `{ "key": "guard.halt" }`, a text of the game's languages, see [WORDS.md](../../words/docs/WORDS.md) |
| `shots` | `at`, `length`, `sequence` is another file that plays then, from its time `start` and with `speed` |
| `fade`, `fade_color` | How much of the picture is covered, from 0 to 1, and by which colour: red, green and blue from 0 to 1 as in colour codes |
| `bars` | How much of the picture's height the black bars take together |
| `off` | Tracks that are left out: `cuts`, `shots`, `sounds`, `marks`, `lines`, `fade`, `bars` |
| `locked`, `notes` | For editors only: tracks that are not to be changed, and remarks with `at`, `text` and `color` |

Files are named from the folder that the sequence is in.

Roles with the same name are the same in a sequence and its shots. What the outer one says about them counts, for each
axis, clip and value.

## Roles

| Field | Meaning |
|---|---|
| `name` | The level or a script says who plays it |
| `spawn` | A prefab to make when nobody does |
| `position`, `turn`, `size` | Three curves each, next to what the sequence belongs to. `turn` is in degrees around x, y and z, and can be more than a whole turn. An axis without keys stays as it was when the sequence took over. A figure whose [feet](../../../domains/game/game-runtime/docs/WORLD.md) are put on the ground keeps them there also where its path runs below it, and then goes with bent knees. The game says so in its log when that is more than 0.1 m for half a second |
| `holds` | From `at`, for `length` seconds, it moves along with the role `to`, or with a `joint` of its figure. Its position is next to that |
| `clips` | From `at`, for `length` seconds, the figure plays `clip`, of its own model or of `file`. `start` is where in the clip it begins, and it can have a `speed` and be `looping`. `blend_in` and `blend_out` are the seconds in which it takes over from what the figure does otherwise. Where two clips overlap, one goes over into the other: `blend` of the one that comes is `soft`, `even`, `early` or `late`. `before` and `after` say what the figure does from the clip before and up to the next one: `nothing` of its own, `stay` as at the edge of the clip, or `on`, with the clip going on. It goes over into the next clip in the `blend_in` of that one then |
| `values` | `of` names something that changes, with one curve for a number and three for a colour. It can be `off` or `locked` |
| `off` | Tracks that are left out: `all`, `position`, `turn`, `size`, `holds`, `clips` |
| `locked`, `folder`, `color` | For editors only: tracks that are not to be changed, the folder it is shown in, such as `Crowd/Left`, and its colour there |

## Values

What a game can change of a role:

| `of` | Curves | Meaning |
|---|---|---|
| `visible` | 1 | Whether it is seen, with all that hangs on it: 1 or 0 |
| `light`, `effect` | 1 | Whether its light shines, and whether its effect makes new particles: 1 or 0 |
| `light.intensity`, `light.range` | 1 | Of its light |
| `effect.amount`, `effect.size`, `effect.speed`, `effect.opacity` | 1 | Of its effect, as factors |
| `light.color`, `effect.color` | 3 | Red, green and blue from 0 to 1 |
| `tint`, `glow` | 3 | What the colours of its model are multiplied by, and the light that it gives off |
| `camera.fov` | 1 | Degrees from the bottom to the top of the picture |
| `shape.NAME` | 1 | How much of a shape its model shows, such as a smile |
| `graph.NAME` | 1 | A number of its animation graph. It keeps the last one |
| `property.NAME` | 1 or 3 | A value that scripts read |

While it plays, these count more than what [scripts](../../game-script/README.md) set, and leave that as it is.

## Limits

At most 2 hours, 200,000 keys, 4096 of each other kind, and 8 sequences in each other.
