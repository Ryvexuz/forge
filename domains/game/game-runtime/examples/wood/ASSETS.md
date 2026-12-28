# Where everything comes from

Leaves, bark, stone and ground are scans from [ambientCG](https://ambientcg.com), under
[CC0 1.0](https://docs.ambientcg.com/license/), which asks for nothing. Each is at `https://ambientcg.com/view?id=` and
its name; the leaves were taken from the 2K JPG packs and all else from the 1K ones.

| Files | Scan |
|---|---|
| `scans/oak` | `LeafSet016` |
| `scans/birch` | `LeafSet014` |
| `scans/hazel` | `LeafSet024` |
| `scans/fir` | `LeafSet019` |
| `scans/oak_bark` | `Bark012` |
| `scans/birch_bark` | `Bark007` |
| `scans/pine_bark` | `Bark014` |
| `scans/stone` | `Rock034` |
| `textures/turf` | `Ground037` |
| `textures/litter` | `ScatteredLeaves009` |
| `textures/earth` | `Ground071` |

`take_scans.py` cuts the leaves out one by one, lays a part of the shade in the gaps over the colours and makes
everything smaller. It is only needed again for other scans.

The rest is our own and comes out of numbers: the shapes of all plants, stones, twigs and fallen leaves, the ferns and the flowers from
`make_plants.py`, the mushroom, the ground and the level from `make_wood.py`.
