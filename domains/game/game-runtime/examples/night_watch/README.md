# Night watch

Three watchmen go about a walled yard by lamplight, and somebody comes for the chest in its middle. It shows
[characters that decide by themselves](../../docs/WORLD.md#characters-that-decide): what they do is a
[mind](minds/watchman.bsmind) without a line of script for it, and what they see and hear are their senses.

    broadsword-game --level levels/yard.bslevel

W, A, S and D or the left stick sneak, Shift runs, which can be heard, and the mouse or the right stick turns
the view. The left button throws a pebble. Whoever hears it fall goes there to have a look. Take the chest
and get back out through the gate.

    broadsword-game --level levels/yard.bslevel --rehearse rehearsals/caught.txt

Open `minds/watchman.bsmind` in Studio while the level plays to see what each watchman is at and what they
know.

[make_yard.py](make_yard.py) writes the models and the level, with the buildings of [yard_buildings.py](yard_buildings.py). The people are from
[make_people.py](make_people.py), see [ASSETS.md](ASSETS.md).
