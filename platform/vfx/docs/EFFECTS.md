# Effect files

An effect is a `.bsfx` file of JSON, at most 1 MiB. Metres, seconds and degrees throughout. Colours
are linear and may be brighter than 1. What has its usual value can be left out, and a field that is
not known is an error.

```json
{
  "format": "particle-effect",
  "version": 1,
  "warm_up": 2,
  "emitters": [
    {
      "name": "flame",
      "rate": 40,
      "life": [0.4, 0.9],
      "shape": { "kind": "cone", "angle": 10, "radius": 0.2 },
      "speed": [1, 2],
      "drag": 1,
      "turbulence": { "speed": 0.5, "size": 0.4, "drift": 1 },
      "size": [0.3, 0.5],
      "size_over": [[0, 0.3], [0.3, 1], [1, 0.1]],
      "color": [1, 0.35, 0.08, 1],
      "glow": 8,
      "look": { "blend": "add", "soft": 0.2 },
      "lamp": { "intensity": 3, "range": 6, "most": 1 }
    }
  ]
}
```

`warm_up` is how long the effect has already been going when it is first seen, up to 30.
Numbers marked *range* can also be `[low, high]`, and each particle gets one in between. Curves are a
number or points `[when, value]` with `when` from 0 to 1, colour curves points
`[when, red, green, blue, opacity]`.

## Emitters

| Field | Usual | |
|---|---|---|
| `name` | | needed, and different for each |
| `after` | | starts where particles of another emitter `ended` or `hit` something: `{ "emitter", "when", "count": range, "inherit" }`. Without it, by the next six |
| `delay` | 0 | wait before the first round |
| `seconds`, `looping` | 1, true | length of a round, and whether another one follows |
| `rate`, `rate_over` | 10, 1 | particles per second, and a curve over the round that multiplies it |
| `per_metre` | 0 | particles for each metre that the emitter moves |
| `bursts` | | `[{ "at": 0, "count": range }]` in each round |
| `most` | 1000 | no new ones while there are this many, up to 200,000 |
| `shape` | cone | `cone` (`angle` 15, `radius` 0) upwards, `sphere` (`radius` 0, `shell`) outwards, `box` (`size` [1, 1, 1]) upwards, `ring` (`radius` 1, `width` 0) outwards |
| `local` | false | particles move along with the emitter |
| `life` | 1 | range |
| `speed` | 1 | range, away from the shape |
| `velocity` | 0 | three ranges on top, along the emitter's x, y and z |
| `inherit` | 0 | share of the emitter's own velocity |
| `gravity` | 0 | share of the level's gravity. Below zero rises |
| `drag` | 0 | how quickly the air takes it along, per second |
| `wind` | 1 | share of the level's wind. Needs drag |
| `turbulence` | | `{ "speed", "size": 1, "drift": 0 }`: swirling air. Needs drag |
| `swirl` | | `{ "around": 0, "inwards": 0 }`: acceleration around and towards the emitter's up axis |
| `hits` | | `{ "bounce": 0.3, "friction": 0.2, "wear": 0, "radius": 0.5 }`: stops at the ground and at bodies. `wear` is the share of life that each hit takes, `radius` the distance for a size of 1 |
| `size`, `size_over` | 0.1, 1 | width as a range, and a curve over the life |
| `aspect` | 1 | height for a width of 1 |
| `angle`, `spin` | 0 | ranges |
| `color`, `color_over` | white, fading out | one colour or two to mix, and a colour curve over the life |
| `glow` | 1 | multiplies red, green and blue |
| `look` | | see below |
| `trail` | | a ribbon: `{ "seconds": 0.5, "points": 12, "width_over", "color_over", "look", "alone": false }` |
| `lamp` | | `{ "intensity": 1, "range": 3, "most": 4 }`: the brightest particles light their surroundings |

## Look

| Field | Usual | |
|---|---|---|
| `picture` | | path from the folder of the effect. Without it, a soft round dot |
| `grid` | [1, 1] | columns and rows of images in the picture |
| `frames` | `"life"` | once through the images over the life, `"any"` for one of them, or images per second |
| `blend` | `"alpha"` | or `"add"`, `"premultiplied"` |
| `facing` | camera | `{ "kind": "camera" }`, `upright` with `foot`, the share of its height that is below its place (0.5), `flat`, or `velocity` with `stretch`, the extra metres for each metre per second |
| `lit` | 0 | 0 shows the colour as it is, 1 lights it like a puff of smoke |
| `soft` | 0 | fades over this distance where it meets a surface |
| `shadows` | false | kept for later: the renderer does not draw shadows of particles yet |

## How it moves

In each step of `t` seconds a particle's velocity `v` becomes
`air + (v - air) * exp(-drag * t) + gravity * t`, where `air` is the wind and the turbulence at its
place, and it moves by the mean of the old and the new `v`. Random numbers depend only on the seed,
the number of the particle and what they are for ([random.rs](../src/random.rs)), and the turbulence
is a fixed grid that repeats ([noise.rs](../src/noise.rs)), so a shader can do exactly the same.
