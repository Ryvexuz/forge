# Animation graphs

A `.bsanim` file says how a figure moves: which clips it has, how they blend, and when it goes from one
movement to the next. Studio edits graphs, and they are JSON, so that a person or a program can write them
too. [graph_def.rs](../src/graph_def.rs) reads them. An unknown field is an error, which names it.

Things are called by their names. Those of parameters, clips, blend spaces, searches, machines and layers
are each their own.

## Example

It uses every field once.

```json
{
  "format": "animation-graph",
  "version": 1,
  "parameters": [
    { "name": "speed", "type": "float", "default": 0, "smoothing_hz": 4 },
    { "name": "side", "type": "float" },
    { "name": "turn", "type": "float" },
    { "name": "armed", "type": "bool", "default": false },
    { "name": "jump", "type": "trigger" }
  ],
  "clips": [
    { "name": "idle" },
    {
      "name": "walk", "file": "walks.glb", "clip": "Walk_Loop", "looping": true, "mirror": false,
      "events": [{ "name": "step", "time": 0.1 }],
      "sync_markers": [{ "name": "left", "time": 0 }]
    },
    { "name": "vault", "looping": false }
  ],
  "blend_spaces": [
    {
      "name": "ground", "axes": ["speed"],
      "samples": [{ "clip": "idle", "at": [0] }, { "clip": "walk", "at": [1.5] }]
    }
  ],
  "searches": [
    {
      "name": "roam", "clips": ["idle", "walk"], "mirrored": true, "joints": ["foot_l", "foot_r"],
      "velocity": ["side", "speed"], "turn": "turn",
      "path": 1, "half_life": 0.15, "every": 0.1, "blend": 0.25, "steer": 25
    }
  ],
  "warps": [{ "name": "ledge", "clip": "vault", "from": 0.2, "to": 0.6, "joint": "hand_r" }],
  "machines": [
    {
      "name": "body", "entry": "ground",
      "states": [
        { "name": "ground", "blend_space": "ground", "speed": 1, "speed_param": "speed", "at": [0, 0] },
        { "name": "jump", "clip": "vault" },
        { "name": "roam", "search": "roam" },
        { "name": "deep", "machine": "arms" }
      ],
      "transitions": [
        {
          "from": "*", "to": "jump",
          "when": [{ "param": "jump", "op": "triggered" }, { "param": "speed", "op": ">", "value": 1 }],
          "priority": 0, "duration": 0.2, "blend": "crossfade", "ease": "sine_in_out",
          "interruptible": true, "sync": false
        },
        { "from": "jump", "to": "ground", "exit_time": 0.9, "blend": "inertial", "ease": [0.4, 0, 0.2, 1] }
      ]
    },
    { "name": "arms", "entry": "aim", "states": [{ "name": "aim", "clip": "idle" }], "transitions": [] }
  ],
  "layers": [
    { "name": "base", "machine": "body" },
    {
      "name": "arms", "machine": "arms", "mode": "additive", "reference": "clip_start", "weight": 1,
      "weight_param": "speed", "mask": [{ "joint": "spine", "weight": 1, "descendants": true }]
    }
  ],
  "root_motion": { "joint": "hips", "vertical": false, "rotation": true },
  "feet": [{ "joint": "foot_l", "reach": 0.4 }],
  "dangle": [
    { "joint": "hair", "hertz": 1, "damping": 0.2, "gravity": 1, "air": 1, "radius": 0.02 }
  ],
  "joints": { "mixamorig:Hips": "hips" },
  "sides": { "WingA": "WingB" }
}
```

## Fields

| | |
|---|---|
| `parameters` | What scripts set. A `float` with `smoothing_hz` follows softly, which is for blend spaces and weights. A `trigger` stays set until a transition takes it, and has no `default` |
| `clips` | `file` is a model from the folder of the graph, without one that of the figure; `clip` is the name in that file, if it is another. `mirror` exchanges left and right. Clips with the same `sync_markers` stay in step |
| `blend_spaces` | One or two float parameters as `axes`, and clips with a number for each of them |
| `searches` | Motion matching: finds by itself what fits. `velocity` are the parameters for where it goes along x and z in m/s, `turn` for the degrees still to turn. `path` is how much the way counts against the pose, `every` the seconds between two looks, `steer` the degrees in a second that are added at most |
| `warps` | A stretch of a clip at whose end the figure, or the `joint`, is where the game says |
| `machines` | States and how it goes from one to the next. Each state has exactly one of `clip`, `blend_space`, `search` and `machine`. `at` is only where the editor draws it |
| `transitions` | `from` is a state or `"*"` for any. All of `when` has to hold: `>`, `>=`, `<`, `<=`, `==` and `!=` have a `value`, `is_true`, `is_false` and `triggered` have none. `exit_time` is the share of the source that has to be over. A lower `priority` comes first |
| `blend`, `ease` | `crossfade` or `inertial`; `linear`, `quad_`, `cubic_` or `sine_` with `in`, `out` or `in_out`, or `[x1, y1, x2, y2]` as in CSS |
| `layers` | The first is the base, the others go on top. `mode` is `override` or `additive`, which has `clip_start` or `rest_pose` as its `reference`. Without a `mask` it is for all joints |
| `root_motion` | The joint whose movement moves the object |
| `feet` | Joints that stand on ground that is not level, and how far up and down they go in metres |
| `dangle` | Joints that swing by themselves: hair, tails, capes |
| `joints`, `sides` | Names in other files and their own, and joints with their other sides, where the names do not say it |
