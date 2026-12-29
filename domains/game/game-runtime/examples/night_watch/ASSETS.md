# Where everything comes from

The watchmen and the thief have bodies, clothes, faces and movements from the
[Microsoft Rocketbox avatar library](https://github.com/microsoft/Microsoft-Rocketbox), Copyright (c) 2020 Microsoft,
under the MIT licence in `models/Rocketbox-MIT.txt`: `Security_Male_01` for `models/guard.glb` and `Male_Adult_20` for
`models/burglar.glb`. `make_people.py` makes the movements fit and puts a lamp into the hand of the watchmen. The
library asks to cite: Gonzalez-Franco et al., "The Rocketbox Library and the Utility of Freely Available Rigged
Avatars", Frontiers in Virtual Reality, 2020.

What people left lying about, in `props/`, are scans and models from [Poly Haven](https://polyhaven.com), under
[CC0](https://polyhaven.com/license), which asks for nothing. Each is at `https://polyhaven.com/a/` and its name:
`wine_barrel_01`, `wooden_crate_02`, `wooden_bucket_01`, `wooden_ladder`, `wooden_broom`, `wicker_basket_01`,
`wooden_axe`, `wooden_stool_01`, `metal_jug`. `take_props.py` of the Foundry packs the glTF downloads of 1K into one
file each, with smaller pictures for small things.

The leaves in `models/litter.glb`, the bark in `models/sticks.glb` and the tree `models/fir.glb` are scans of the wood beside
this example, whose ASSETS.md names them; `fir.glb` is a copy of `fir_small_a.glb` there. All other models and all textures in
this folder are our own, made by `make_yard.py` and `yard_buildings.py`, by `make_plants.py` of the wood and by the scripts in `platform/materials/ready`.
