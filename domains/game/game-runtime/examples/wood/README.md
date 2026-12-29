# A walk in the wood

Hills with firs, pines, leafy trees, shrubs, ferns, nettles, flowers, stones and grass, stumps, roots, twigs, cones,
moss and fallen leaves on the ground, a path through them and a place where somebody had a fire. The level says in a few lines what grows where ([LEVEL2](../../../../../core/live-link/docs/LEVEL2.md#plants)), and none of the plants is
in it by itself.

    broadsword-game --level levels/wood.bslevel

W, A, S and D or the left stick walk, Shift runs, and the mouse or the right stick turns the head. There are five
mushrooms beside the path. The left mouse button, E or the right trigger fells the tree in front of you.

    broadsword-game --level levels/wood.bslevel --rehearse rehearsals/walk.txt
    broadsword-game --level levels/wood.bslevel --rehearse rehearsals/chop.txt

[take_trees.py](take_trees.py) makes the trees from scans with every needle, [take_models.py](take_models.py) makes
stones, ferns and shrubs from other scans, [make_plants.py](make_plants.py) grows flowers and what lies on the ground from numbers, and [make_wood.py](make_wood.py) writes the ground, the mushrooms and the level. [ASSETS.md](ASSETS.md) says where the scans
come from.
