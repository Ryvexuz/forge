# A walk in the wood

Hills with oaks, birches, pines, bushes, ferns, nettles, flowers, stones and grass, stumps, roots, twigs, cones,
moss and fallen leaves on the ground, a path through them and a place where somebody had a fire. The level says in a few lines what grows where ([LEVEL2](../../../../../core/live-link/docs/LEVEL2.md#plants)), and none of the plants is
in it by itself.

    broadsword-game --level levels/wood.bslevel

W, A, S and D or the left stick walk, Shift runs, and the mouse or the right stick turns the head. There are five
mushrooms beside the path. The left mouse button, E or the right trigger fells the tree in front of you.

    broadsword-game --level levels/wood.bslevel --rehearse rehearsals/walk.txt
    broadsword-game --level levels/wood.bslevel --rehearse rehearsals/chop.txt

[make_plants.py](make_plants.py) grows the trees and flowers from numbers and lays scanned leaves and bark on them,
[take_models.py](take_models.py) makes the rest from scans of whole things, and [make_wood.py](make_wood.py) writes the ground, the mushrooms and the level. [ASSETS.md](ASSETS.md) says where the scans
come from.
