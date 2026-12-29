# Where everything comes from

Leaves, bark and ground are scans from [ambientCG](https://ambientcg.com), under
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
| `materials/pictures/turf_ground` | `Ground037` |
| `materials/pictures/litter_ground` | `ScatteredLeaves009` |
| `materials/pictures/path_ground` | `Ground071` |

`take_scans.py` cuts the leaves out one by one, lays a part of the shade in the gaps over the colours and makes
everything smaller. The heights of the ground, which give it depth, are those of the scans. It is only needed again for other scans.

Stones, stumps, dead wood, ferns, nettles and shrubs are scans from [Poly Haven](https://polyhaven.com), under
[CC0](https://polyhaven.com/license) too. Each is at `https://polyhaven.com/a/` and its name; the pictures are those of 1K,
and of 2K for the large stone.

| Files in `models/` | Scan |
|---|---|
| `stone_low` | `boulder_01` |
| `stone_high` | `rock_moss_set_01` |
| `stone_small` | `rock_07` |
| `stump` | `tree_stump_01` |
| `trunk` | `dead_tree_trunk` |
| `roots` | `pine_roots` |
| `twigs` | `dry_branches_medium_01` |
| `fern_wide`, `fern_low` | `fern_02` |
| `shrub_a`, `shrub_b` | `searsia_lucida` |
| `nettles` | `nettle_plant` |

The trees are scans from Poly Haven under the same licence, all of 1K:

| Files in `models/` | Scan |
|---|---|
| `fir_a`, `fir_b`, `fir_c` | `fir_tree_01`; the trunk of `fir_c`, which has no coordinates there, is the same one of `pine_tree_01` |
| `fir_small_a`, `fir_small_b` | `fir_sapling_medium` |
| `pine_a`, `pine_c` | `pine_tree_01` |
| `ash_a`, `ash_b`, `ash_c` | `tree_small_02`, larger, two of them seen in a mirror or turned and all with a straighter trunk. It is no ash but passes for one from where one sees it |

`take_trees.py` finds the few twigs that each scan repeats hundreds of times, draws them into one picture with their
directions, and puts such pictures where the twigs were. A fir of four million triangles keeps its outline, colours and
how much it hides with 36,000, and has three simpler versions for the distance in its file. It needs the glTF downloads with the picture of the holes (`…_alpha.png`) beside them.

`take_models.py` picks single ones out of each scan, puts a few together and packs the numbers. It needs the glTF
downloads.

What people left lying about, in `props/`, are scans and models from [Poly Haven](https://polyhaven.com), under
[CC0](https://polyhaven.com/license), which asks for nothing. Each is at `https://polyhaven.com/a/` and its name:
`stone_fire_pit`, `wooden_stool_01`, `wooden_axe`, `wicker_basket_01`, `wooden_bucket_01`, `metal_jug`.
`take_props.py` of the Foundry packs the glTF downloads of 1K into one file each, with smaller pictures for small
things.

The rest is our own and comes out of numbers: the shapes of the fallen leaves, sticks, cones,
pebbles, cushions of moss and the flowers from `make_plants.py`, the material `moss` from `platform/materials/ready`, the mushroom, the ground and the level from `make_wood.py`.
