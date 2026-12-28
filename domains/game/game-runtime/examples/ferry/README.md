# The last ferry

The sun goes down over the lake, and one more ferry is due. It only lands where it sees the five lamps of the shore: by
the road, on the headland, at the landing, at the end of the spit and on the jetty. Somebody has to light them all.

    broadsword-game --level levels/landing.bslevel

W, A, S and D or the left stick walk, Shift runs, the mouse or the right stick turns the view, E lights a lamp, and
Escape pauses. Whoever comes near the old keeper gets a word of advice, and the board by the house has a map.

The level shows [an evening that a script makes](scripts/evening.luau) with `world.daylight` and
`world.picture`, from gold over red and violet to blue, [an arm that reaches for a lamp](scripts/walker.luau) with a burning
stick, a moon that is the light of the sun high up and weak, a keeper who [goes round by himself](minds/keeper.bsmind), [two endings](cutscenes) that are cutscenes,
and menus made of parts.

## Made by an agent

Nobody has edited a file of this level by hand, or used a window. A program did all of it through the commands of
`forge-studio --agent`, and looked at it through its own camera. What it did is kept in [tools](tools), in a tidy form.
In an empty folder these make the level again, in the order of their numbers:

    forge-studio --agent --from <folders with the scans, plants, people and sounds> levels/landing.bslevel

The first names the folders. The scripts, menus, cutscenes and graphs of the game went in with `content.put`, before
`7_places.luau`.
Outside of Studio, [sources/make_sounds.py](sources/make_sounds.py) makes the sounds that no other example had, and
[sources/make_pictures.py](sources/make_pictures.py) draws the map, the signs, the ruts and the ferry of the menus.

## Rehearsals

    broadsword-game --level levels/landing.bslevel --rehearse rehearsals/lands.txt

`lands.txt` runs and lights all lamps, `goes_by.txt` only one and begins anew, `keeper.txt` looks at the keeper and the pause.

Where models, pictures and sounds come from is in [ASSETS.md](ASSETS.md).
