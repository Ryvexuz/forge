# Decals

A `.bsdecal` file is JSON. What has its usual value can be left out.

```json
{
  "format": "decal",
  "version": 1,
  "color": "../textures/bullet_holes.png",
  "normal": "../textures/bullet_holes_normal.png",
  "grid": [2, 2],
  "size": [0.12, 0.12],
  "size_spread": 0.2,
  "turned": true,
  "seconds": 60,
  "most": 200
}
```

| Field | Usual | Meaning |
|---|---|---|
| `color`, `normal`, `surface`, `glow` | none | Pictures, by their path from the folder of the file. The opacity of `color` is that of the whole mark. `surface` has roughness in green and metal in blue, as in glTF. With other pictures but no `color` the colour below stays, for dents and wet ground. Without any picture the tint fills the mark |
| `grid` | `[1, 1]` | Columns and rows of pictures in each file. Every mark takes one of them |
| `size` | `[1, 1]` | Width and height in metres. A track only takes the width |
| `size_spread` | 0 | 0.2 makes marks from 80 to 120 percent of `size` |
| `depth` | 0.5 | Metres that it reaches through a surface, half of them on each side. Rough ground needs more |
| `turned` | false | Each mark lies another way round |
| `tint`, `opacity` | `[1, 1, 1]`, 1 | Linear colour, times the picture |
| `metallic`, `roughness` | 0, 0.8 | What the surface becomes, or factors for the `surface` picture |
| `relief` | 1 | Strength of the `normal` picture |
| `glow_strength` | 1 | Strength of the `glow` picture |
| `angle_fade` | `[60, 80]` | Degrees between the mark and a surface at which it begins to fade, and is gone. So a mark on the floor does not run down the side of a step |
| `end_fade` | 0.2 | Share of the depth over which it fades at either end, up to 0.5 |
| `order` | 0 | Those with a higher number are on top |
| `on` | `["world", "vehicles"]` | What takes it. The third is `characters`: everything with a skeleton |
| `seconds`, `fade` | 0, 2 | How long it stays, 0 for ever, and how long it takes to go after that |
| `most` | 256 | How many there can be. The oldest makes room. At most 4096 |
| `repeat` | 1 | Metres of a track after which its picture starts again |

A mark lies in a box around its place. The picture's right is X, its down is Z, and it looks along -Y. On a
wall pictures stand upright, on the ground their top points to -Z.

A track is a band of points that grows. It is cut into pieces of about 20 metres where its picture
starts again, so that the oldest piece can go on its own and nobody sees where one ends. Points are
closer in bends. Its ends are soft.

## Ready-made decals

`READY_MADE` has bullet holes, scorch marks, tyre tracks, boot prints, cracks, a puddle and a painted
arrow, and `ReadyMade::bring` puts one into a project with its pictures. In the editor they are under
**Start From**. [make_pictures.py](../examples/make_pictures.py) draws all of their pictures, so they are
free to use.
