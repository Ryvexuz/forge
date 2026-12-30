# Foundry

One to four people keep a furnace burning while machines come over the yard. Every wave is worse
than the last. A game made only of files and Luau scripts; no line of the engine is changed for it.

## Start

From this folder, with the program `broadsword-game`:

```sh
broadsword-game --level levels/menu.bslevel                             # alone
broadsword-game --level levels/day.bslevel --host --name Bo             # play, and let others join; prints the address
broadsword-game --level levels/day.bslevel --server --listen 0.0.0.0:7777   # a server; it prints its address
broadsword-game --level levels/day.bslevel --join ADDRESS --name Ada    # everybody who joins it
broadsword-game --level levels/menu.bslevel --export NEW_FOLDER         # a package that runs anywhere
```

"Play together" in the title does the same from the menu: host a shift, pick a game in the local
network or type an address. The pause menu of whoever hosts shows the address.

`levels/night.bslevel` is the second level: seven waves, two of them with a colossus.

## Play

| | Keyboard and mouse | Gamepad (names of an Xbox one) |
|---|---|---|
| Walk, look | WASD, mouse | sticks |
| Shoot | left button | right trigger |
| Use, hold | E | west (X) |
| Run, jump | Shift, Space | left bumper, south (A) |
| Choose a card | C | north (Y) |
| Pause | Escape or P | Start |

- **Fire.** Coal from the heap in the yard keeps the furnace hot. A hot fire makes rivets and steam
  guns stronger. As it gets cold the steam guns slow down, and stop when it is out; the furnace cracks,
  and cold iron cannot be mended. Hands that carry coal cannot shoot.
- **Walls.** Machines take the open gates or break brick walls, and so do your rivets. A hole is a
  new way in. Barricades can close the gates.
- **Scrap** from broken machines and crates pays for walls (10), barricades (15), steam guns (70, then
  60 and 90 to make one stronger) and iron for the furnace (10, and some of its heat). Barrels blow up.
- **Between waves** everybody picks one of three cards. The bell calls the next wave early, for scrap.
- **Machines.** The scrapper saws whatever is next to it. The breaker walks up to a wall and rams it.
  The spitter keeps away and throws slag. The colossus smashes everything, walls too.

The best result of each level, the grade and the settings are kept in saved games. "Help with aiming" has three steps.

## How it is made

Everything except the scripts and rehearsals comes out of Python (numpy, Pillow). After a change run
the script that makes it, then `make_levels.py`, because levels hold the size and hash of every file.

| Script | Makes |
|---|---|
| `make_textures.py`, `make_pictures.py` | surfaces, sky; logo, icons, screen edges |
| `make_models.py` (with `shapes.py`) | glTF models with joints and animations |
| `make_workers.py` (with `figures.py`) | the workers, from files of the Rocketbox library that it names |
| `make_fire.py` | the simulated flames of the furnace |
| `make_effects.py` | particle effects |
| `make_sounds.py` | sounds, five layers of music, the sound bank |
| `make_levels.py` (with `levelfile.py`) | the three levels |

`scripts/rules.luau` runs the waves and has the values everybody sees, `machine.luau` thinks for
machines, `worker.luau` is a player, `display.luau` draws what is on the screen, and all numbers of the
game are in `scripts/lib/plan.luau`. `scripts/lib/company.luau` hosts and joins. Where the files and sounds come from: `ASSETS.md`.

What people hold are entities of their own. `worker.luau` hangs the rivet gun on the joint `gun` and the
hod with coal on `load` (`entity:attach_to`), and both hands hold on to the `grip` lines of their prefabs. The
clips move these two joints, never the hands. Chest and head follow the view (`entity:aim`). Whoever
goes down lets go of everything, falls with `entity:go_limp`, and gets up from there (`entity:get_up`).
Machines flinch at a rivet, and broken ones fall over, lie there glowing for a moment and burst.
Meanwhile they have the tag `broken` instead of `machine` (`entity:add_tag`), so nobody aims at them.

The barrel of the gun is a material of its name, and only that gets hot (`rivet_gun.luau`). How hot
something is goes over the network; every computer makes its own glow of it in `frame_update`.

## Rehearsals

```sh
broadsword-game --level levels/day.bslevel --rehearse rehearsals/coal.txt
```

| Level | Rehearsals |
|---|---|
| `day` | `coal`, `walls`, `yard`, `fall`, `breaker`, `gamepad`, `together` (two players), `lose` |
| `night` | `mend` |
| `menu` | `menus`, `company` (hosting and joining from the menu), `win` (six waves), `win_night` (seven waves), `camp` (nobody fetches coal, and that must lose) |
