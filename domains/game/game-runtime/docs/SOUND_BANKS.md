# Sound banks

A `.bsbank` file says how a game sounds: which recording an event picks, how loud and how high, how it
fades with distance, how many may play at once, and how music follows the game. Studio edits banks
([sound-screen](../../sound-screen/src/lib.rs)), and they are JSON, so that a person or a program can write
them too. [bank.rs](../src/world/bank.rs) reads them. An unknown field is an error, which names it.

In a level: `asset main sound-bank "audio/main.bsbank"`. Every recording that a bank names has to be a `sound`
asset of the level as well. Scripts play events by name, `audio.play("step", { on = entity })`; the
[game-script README](../../../../platform/game-script/README.md) has the functions.

## Example

It uses every part once.

```json
{
  "format": "sound-bank",
  "version": 1,
  "params": [
    { "name": "danger", "min": 0, "max": 1, "default": 0 }
  ],
  "concurrency": [
    { "name": "steps", "max": 4, "rule": "stop_farthest" }
  ],
  "events": {
    "click": { "sound": "../sounds/click.wav", "bus": "interface" },
    "step": {
      "bus": "effects",
      "priority": 90,
      "concurrency": "steps",
      "virtual": "disabled",
      "volume_db": [-3, 0],
      "pitch_st": [-1, 1],
      "delay_ms": 0,
      "reverb_send": 0.2,
      "attenuation": { "type": "inverse", "ref": 3, "max": 40, "rolloff": 1 },
      "container": {
        "type": "switch",
        "state": "ground",
        "cases": {
          "stone": {
            "type": "random",
            "avoid_repeat": true,
            "children": [
              { "type": "clip", "sound": "../sounds/stone_1.wav" },
              { "type": "clip", "sound": "../sounds/stone_2.wav", "weight": 0.5, "gain_db": -2, "pitch_st": 0.5 }
            ]
          }
        },
        "default": { "type": "clip", "sound": "../sounds/dirt.wav" }
      }
    },
    "engine": {
      "loop": true,
      "virtual": "play_when_silent",
      "attenuation": { "type": "linear", "ref": 5, "max": 80 },
      "cone": { "inner": 90, "outer": 200, "outer_gain": 0.4, "outer_lpf": 1500 },
      "container": {
        "type": "layered",
        "layers": [
          { "name": "low", "sound": "../sounds/engine_low.wav" },
          { "name": "high", "gain_db": -3, "child": { "type": "clip", "sound": "../sounds/engine_high.wav", "stream": true } }
        ]
      },
      "bindings": [
        { "param": "danger", "target": "layer_blend", "layer": "high", "curve": [[0, 0], [1, 1]] },
        { "param": "danger", "target": "pitch_st", "curve": [[0, -2], [1, 3]] }
      ]
    },
    "fuse": {
      "attenuation": { "type": "curve", "points": [[0, 1], [10, 0.3], [30, 0]] },
      "container": {
        "type": "sequence",
        "children": [
          { "type": "clip", "sound": "../sounds/fuse.wav" },
          { "type": "clip", "sound": "../sounds/bang.wav" }
        ]
      }
    }
  },
  "music": {
    "segments": {
      "calm": { "bpm": 90, "time_signature": [4, 4], "sound": "../sounds/calm.wav" },
      "fight": {
        "bpm": 120,
        "layers": [
          { "name": "drums", "sound": "../sounds/drums.wav" },
          { "name": "horns", "sound": "../sounds/horns.wav", "gain": 0.8, "param": "danger", "curve": [[0.5, 0], [0.8, 1]] }
        ],
        "markers": [{ "id": 1, "frame": 96000 }]
      }
    },
    "transitions": [
      { "from": "calm", "to": "fight", "sync": "bar", "fade": 0.5, "stinger": "../sounds/hit.wav" },
      { "from": "fight", "marker": 1, "fade": 2, "bridge": { "sound": "../sounds/end.wav", "gain": 0.9 } }
    ],
    "playlists": { "evening": { "mode": "random", "segments": ["calm", "fight"] } },
    "states": { "alarm": { "segment": "fight", "params": { "danger": 0.8 } } }
  },
  "snapshots": {
    "paused": { "fade": 0.3, "buses": { "effects": { "volume": 0.2, "low_pass": 600 }, "music": { "mute": false } } }
  }
}
```

## The file

| Field | What it is |
|---|---|
| `format`, `version` | `"sound-bank"` and 1 |
| `params` | Numbers that scripts set with `audio.set_param`: `name`, `min` (0), `max` (1), `default` (`min`) |
| `concurrency` | Groups of events that share a number of voices: `name`, `max`, `rule` |
| `events` | By name, see below |
| `music`, `snapshots` | See below |

In brackets is what holds without the field. A recording is named by its asset name, its path in the project,
or its path from the folder of the bank. `rule` is `stop_oldest` (usual), `stop_quietest`, `stop_farthest`,
`stop_lowest_priority` or `reject_new`. A curve is a list of up to 16 points `[value, result]` with rising
values, straight in between and level outside.

## Events

An event has a `container`, or just a `sound`. All else can be left out:

| Field | What it is |
|---|---|
| `bus` | `effects` (usual), `music`, `voice`, `interface` or `master` |
| `priority` | 0 to 255 (128). Low ones go first when there are too many voices |
| `concurrency` | The name of a group |
| `volume_db`, `pitch_st`, `delay_ms` | Decibels, semitones and milliseconds: a number, or `[from, to]` for a new one each time |
| `loop` | `true`, or `[start, end]` in frames of the recording |
| `virtual` | What happens to a voice that nobody can hear: `disabled` ends it (usual), `play_when_silent` lets its time go on, `restart_on_resume` begins it anew |
| `attenuation` | How it fades with distance. Without it, it is as loud everywhere |
| `cone` | Louder in front: angles `inner` and `outer` in degrees, and outside of them `outer_gain` and a low-pass at `outer_lpf` hertz |
| `reverb_send` | How much of it goes into the room, 0 to 1 (0) |
| `bindings` | Parameters that change it while it plays: `param`, `target`, `curve` |

- **Attenuation:** `inverse` is like in nature: full up to `ref` metres (1), then falling, steeper with
  `rolloff` (1), silent from `max` (100). `linear` falls evenly from `ref` (1) to `max` (30). `curve` has `points`
  of metres and loudness.
- **Targets of bindings:** `volume_db`, `pitch_st`, `low_pass_hz`, or `layer_blend`, which is how loud the layer named by `layer`
  is, from 0 to 1.

### Containers

Each has a `type`, and they go into each other, eight deep.

| `type` | Plays | Fields |
|---|---|---|
| `clip` | a recording | `sound`, `weight` in a random container (1), `gain_db` (0), `pitch_st` (0), `stream` for long ones (`false`) |
| `random` | one of its `children` | `avoid_repeat` never takes the same twice in a row (`true`) |
| `sequence` | the next of its `children` each time | |
| `layered` | all `layers` together | each with `name`, `gain_db` (0), and a `child` container or a `sound` |
| `switch` | the case of a state | `state`, `cases` by value, and `default`. Scripts choose with `audio.set_state("ground", "stone")` |

## Music

`audio.music(name)` starts a state, a playlist or a segment. All that is there at once keeps the beat.

- **`segments`** go round and round. `bpm` (120), `time_signature` (`[4, 4]`), a `sound` or several `layers` that play together, and
  `length_frames`, which is otherwise the length of the first layer. A layer has `name`, `sound`, `gain` (1), and `param` with a `curve` if a
  parameter decides how loud it is. `markers` have an `id` and a `frame`. Frames are those of the engine, 48,000 a second.
- **`transitions`** say how one segment follows another. Without `from` or `to` they hold for all. `sync` is when:
  `immediate`, `beat`, `bar` (usual) or `grid`, with `grid` parts to a beat (4). Or it is `marker`, the `id` of one. `fade` is in
  seconds (0), `stinger` is played over it, `bridge` between the two, and `match_position` goes on at
  the same place in the new segment.
- **`playlists`** have `segments` and a `mode`: `loop` (usual), `sequential` once, or `random`.
- **`states`** name a `segment` or a `playlist`, and `params` to set with it.

## Snapshots

`audio.snapshot(name)` moves the mixer there in `fade` seconds (0.25). For each of the `buses`: `volume` (1 is as recorded), `mute`,
`low_pass` in hertz or `null` for none, and `reverb_send`. What it does not say stays, so a game
needs one that leads back.

## Limits

1,024 events, 256 parameters, 64 groups, 64 children to a container, 256 segments and 128 snapshots in a bank. An event name may be in
only one of the banks of a level.
