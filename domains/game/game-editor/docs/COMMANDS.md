# Commands of the level editor

All that the menus, buttons, keys and properties of the level editor do to a level is a command, such
as `object.create`. There is one table of them. Luau scripts and agents call the same table, so they can
do what a person can.

A command has

- a name that stays, with a version: `object.create` means the newest one, `object.create@1` that one;
- a title and a line of help for people;
- inputs with types, units, ranges and usual values. An input that is unknown or out of its range is refused,
  and the answer says which one and why;
- an effect: it looks, shows something, changes the level, writes files, or asks the person at the screen;
- an answer with what it made or found. If it fails, nothing has changed.

One command is one step to undo. `core/reflect/src/command.rs` has the table, `src/commands` in this crate the
commands of a level, and `level-screen/src/doing.rs` those of the window. A test in `level-screen` fails when a
menu entry, a key or a button has no command, or gives it inputs that it does not take. Another one looks for
code of the screen that changes a level without a command.

## Scripts

**Tools › New Tool Script** makes a Luau script in the folder `tools/` of the project, and **Run Tool Script**
runs one. It is checked and completed while it is written, like the scripts of a game.

```lua
for i = 1, 5 do
    object.create({ name = `Post {i}`, at = { i * 3, 0, 0 }, model = { file = "models/block.glb" } })
end
print(object.list({}).count, "objects")
```

All of a script is one step to undo. If it ends with an error, nothing has changed: files that it made, brought in or
replaced are as they were, too. What it had deleted, or written with `level.save` and `file.save`, stays so. It is in the
same sandbox as the scripts of a game. It has no network and no programs, only the commands, and those stay in the
project folder. A new game has `tools/camp.luau` as an example: it makes a small level out of nothing.

- `pcall` around a command gives an error object. `tostring(why)` is its text.
- Words given to a script are in the table `arguments`, not in `...`.

A script may do more than one of a game, since somebody can stop it: 20,000,000 units of work, 96 MiB of memory, and
1,100,000 values in what it hands to one command. That is enough for all heights of the finest small ground, 1025 x 1025
points, in one go. Scripts of a game keep 200,000 units, 16 MiB and 65,536 values, and cannot change that.

**Memory of one hand-over.** Handing over those 1025 x 1025 heights took 88 MB more at its peak than the program needs
without it. The worst that was found is a million values as 540,000 tables of one number each: 570 MB more. Both limits
together bound it, as a value must have been in the 96 MiB of the script first and only 1,100,000 come out. The memory is
free again when the command is done.

## Files of the project

| Command | What it does |
|---|---|
| `file.find` | Finds files by words, as the search of the Files panel does, and says what is in them |
| `file.bring_in` | Copies models, pictures and sounds from elsewhere into the project, with what they need |
| `file.delete` | Deletes files that nothing in the project needs |
| `model.make` | Makes a model of boxes, cylinders, outlines and bodies, with doors, windows and bevelled edges |
| `file.create` | Makes a file with an editor of its own. `ready` takes a ready-made material or menu, `of` a material to go by |
| `game.export` | Writes the game into a new folder, so that others can play it |

```lua
file.create({ kind = "material", path = "materials/wall", ready = "plaster" })
model.make({ path = "models/hut", parts = {
    { size = { 4, 3, 0.3 }, at = { 0, 1.5, 0 }, look = "wall", openings = { { at = { 0, 0 }, size = { 1, 2.1 } } } },
} })
object.create({ name = "Hut", collider = { shape = "mesh" }, model = { file = "models/hut.glb",
    materials = { { on = "wall", file = "materials/wall.bsmat" } } } })
```

A `body` goes through sections, for what no box can be: the hull of a boat, a bottle, a bent roof. Each section has as many
points as the others. The ends may be a line or a point. A look with `clear` is glass:

```lua
model.make({ path = "models/boat", looks = { { name = "pane", clear = 0.75 } }, parts = {
    { form = "body", look = "hull", sections = {
        { at = -2, outline = { { 0, 0.6 }, { 0, 0.6 }, { 0, -0.2 } } },         -- the bow, an upright line
        { at = 0, outline = { { -0.7, 0.5 }, { 0.7, 0.5 }, { 0, -0.3 } } },
        { at = 2, outline = { { -0.5, 0.5 }, { 0.5, 0.5 }, { 0, -0.2 } } } } },
    { size = { 0.8, 0.5, 0.02 }, at = { 0, 0.9, 0 }, look = "pane" },
} })
```

The ready boards, stones and tiles lie as they would in the world, whatever they are on. So a beam and a post of the same
wood need two materials: the second one is `of` the first, with the value `turn` 1.

A person opens a window to choose files from anywhere. Scripts and agents get only what was named when the program was
started: `--from FOLDER` for `file.bring_in`, which can be there more than once, and `--to FOLDER` for `game.export`.
Without them both say so and do nothing.

## The level as a whole

- `level.check` reads all files and asks the game itself, without playing. What it lists would keep the game from
  starting, such as a figure whose animation needs a joint it does not have. It also names directional lights that would
  not shine.
- `script.check` checks all scripts of the project, those of the game and those in `tools/`, without running them. It says
  where a name does not exist or a type does not fit. A field too many in a table is only refused when the script runs.
- `object.change` takes `name`, `at`, `turn` and `scale` as `object.create` does, and any of the parts.
- `ground.remove` takes the ground away. `plant.clear` keeps plants off places, such as where a house stands, and
  `ground.read` lists those places as `clearings`.
- Layers and plants of the ground have names without spaces: letters, digits, `_`, `-` and `.`.

## Files with an editor of their own

Effects, minds, menus, animation graphs, materials, sound banks, cutscenes, decals, texts, scripts and the settings
of the game are read and changed with the same five commands. A place in a file is written like `emitters.Smoke.size`: an entry of a list goes
by its name, by its number from 1, or by its `id` as in `nodes.#7`. The path of the texts is `words`, with one entry
for each language. The settings are `input.toml` for the controls and `network.toml` for servers, beside the levels.
They need not be there yet, and count for games that begin after `file.save`.

| Command | What it does |
|---|---|
| `content.describe` | Says all that such a file can have, with types and usual values |
| `content.read` | Gives what is at a place, or all of it |
| `content.change` | Changes some fields. The others stay |
| `content.put` | Puts something else at a place |
| `content.add`, `content.remove` | Adds an entry, or takes one away |
| `file.create`, `file.save` | Makes a file, and writes files that were changed |
| `panel.commands`, `panel.run` | Lists what the buttons, menus and keys of the panel do, and does it |

```lua
file.create({ kind = "effect", path = "effects/fire.bsfx" })
content.change({ path = "effects/fire.bsfx", to = { warm_up = 2 } })
content.add({ path = "effects/fire.bsfx", at = "emitters", value = { name = "Smoke", rate = 20 } })
file.save()
```

The editor of the file checks each change, and refuses what it would refuse from a person. A change is a step in the
panel of that file: `level.undo` takes back only what was done to the level, and `panel.run` with `undo` is for files.
What can be in effects, minds, materials, cutscenes, decals and texts is described from the code that reads them.
For menus, sound banks and animation graphs `content.describe` gives their documents, `docs/SCREENS.md`,
`docs/SOUND_BANKS.md` and `docs/GRAPHS.md`.

## Writing down what somebody does

**Tools › Record Script** writes down what is done from then on, and makes a script of it in `tools/`. A drag, a brush
stroke or a drawn path is one command with its result. Steps that were undone are left out. What was changed in files is
written as the difference in the end. A file that the script creates must not be there yet when it runs.

The tests in `studio/tests/again.rs` make two whole games again with scripts alone, from their models, pictures, sounds
and settings, and compare them with the originals.

## Without a window

```text
forge-studio --script [--apart] [--from FOLDER]… [--to FOLDER] tools/camp.luau levels/camp.bslevel 12
```

The level is made if it is not there. The script has to write it with `level.save()`. What it prints and returns
goes to standard output. If something is wrong, that goes to standard error and the exit code is 1.

## Agents

```text
forge-studio --agent [--look-only] [--apart] [--from FOLDER]… [--to FOLDER] LEVEL
```

is a server for the Model Context Protocol on standard input and output. It opens no port. For example:

```json
{ "mcpServers": { "level": { "command": "forge-studio", "args": ["--agent", "path/to/project"] } } }
```

| Tool | What it does |
|---|---|
| `commands` | Finds commands by words, and gives the Luau types of those that are named |
| `run` | Runs one command |
| `script` | Runs a script, from its text or from `tools/`. It is the best way to make a lot |
| `look` | A picture of the level, from anywhere |
| `play` | Plays the level by instructions, as somebody at the keyboard would, and shows what the player sees |

`run` and `script` give a picture as well if they are asked for one. With `--look-only`, no command that changes
anything is there. Nothing is written until `level.save` and `file.save`.

The level and its project folder need not be there yet.

A picture has no icons of lamps and sounds and no handles in it; `view.show` with `marks` brings them back. It shows files as
they are at that moment. If something cannot be shown, that is said beside the picture. The first picture after many new
models or materials can say *The picture is not finished yet; look again*, while shaders are made.

Without a graphics card the picture shows lines, and says so.

`play` takes one instruction on a line, such as `hold w`, `until 600 won` or `picture end.png`. `docs/WORLD.md` of the game
runtime has all of them. Reflections and bounced light follow the sun within some seconds of pictures. A walk skips from one
picture to the next, so in an evening `picture end.png after 240` shows what a player sees and `picture end.png` still has
some of the light of before. With `keep` they stay in the project as a rehearsal, which `broadsword-game --rehearse` plays again.

Steps in the panel of a file have their own undo there: an agent takes back only its own steps, as in the level.

## In a window that is open

If a window of the same user has the level open, `--agent` and `--script` work on it there. There is one level: the
person sees each change at once, and the agent sees what the person does, saved or not.

- Each command is a step that the person can undo, such as *Create Object (agent)*. An agent takes back only its own.
- What is chosen, the camera and the panels stay with the person. The agent has its own, in a copy that follows the
  window. Pictures and `level.play` are made there, so the window does not stand still for them.
- While the person drags something, the agent waits.
- A script gets 8 milliseconds of each frame, so the window goes on. Until it is done the person can look around, and
  *Stop Script* above the view ends it. Then, or if the agent is gone, it has done nothing. One command is not split:
  a slow one holds the window for as long as it takes. Models are read before the command that needs them.
- `level.save` writes all of the level, with what the person has done.
- `level.save_as`, `level.reload` and starting a game are up to the person.
- The line at the bottom says how many agents are there. **Tools › Let Agents Work Here** turns it off, and it stays off.
- When the window closes, the agent is told so once, and goes on with the level as it was saved.
- `--apart` gives a copy even so. A level that no window has open always is one.

It goes over a socket that is a file in a folder of the user (`$XDG_RUNTIME_DIR/forge-studio`), which nobody else can
get into. On Windows it is a named pipe that only the same user can open, not over the network, and whoever comes looks
first whose it is. No port is opened.

## A new command

Say in Rust what it takes and gives with `reflect!`, add it with `all.add(command(…))` in `src/commands`, and let the
menu entry call it with `.calls("name", inputs)`. Scripts, completion and agents have it then. Something that means
a change for those who call it gets a new version, and the old one stays.

## Compared with others

From their documentation, December 2026.

| | Blender | Unreal 5.9 | Here |
|---|---|---|---|
| One table for buttons, keys and scripts | Yes: [operators](https://docs.blender.org/api/current/bpy.types.Operator.html). Scripts can also change data without them | No: menus and keys have [UI commands](https://dev.epicgames.com/documentation/unreal-engine/API/Runtime/Slate/TCommands) without inputs, Python the object model, agents the [Toolset Registry](https://dev.epicgames.com/documentation/unreal-engine/unreal-mcp-in-unreal-editor) | Yes, and nothing beside it. A drag in the view is written down as the command that it comes to |
| Inputs | [Types, ranges, soft ranges, units, defaults](https://docs.blender.org/api/current/bpy.props.html). Too large becomes the largest | Types and help from Python or C++, as a JSON schema | Types, ranges, units, usual values. Too large is refused |
| When it can be used | `poll()` | `CanExecuteAction` | Yes, with the reason |
| Answer | `FINISHED` or `CANCELLED`, and messages | What the tool returns | What was made or changed, with types |
| Versions of commands | – | – | Yes |
| Undo | One step per operator, if it says `UNDO` | A script says where a [transaction](https://dev.epicgames.com/documentation/en-us/unreal-engine/scripting-the-unreal-editor-using-python) begins and ends | One step per command, and per script |
| A script that fails | – | The transaction can be cancelled | Nothing has changed |
| Without a window | [`--background --python`](https://docs.blender.org/manual/en/latest/advanced/command_line/arguments.html) | `-run=pythonscript` | `--script` |
| Language | Python with all its libraries, no sandbox | Python, no sandbox | Luau in a sandbox, with limits on time and memory |
| Agents | None in the pages above | In the editor that is open, on a local port without a password | In the window that is open, or without one, and no port |
| Extending it | Add-ons bring operators | Toolsets in Python and C++, and [skills](https://dev.epicgames.com/documentation/unreal-engine/unreal-mcp-in-unreal-editor) that tell agents how | Only in Rust |
| [Change the last one](https://docs.blender.org/manual/en/latest/interface/undo_redo.html), repeat it | Yes | – | **Missing** |
| How much there is | All of Blender | Most of the editor | The level editor |

A dash means that the pages say nothing about it.

What is missing here, the most useful first:

1. A panel to change the values of the last command, and to repeat it.
2. Commands that a project brings itself: a script of `tools/` with typed inputs, in the menu.
3. Commands for the older desktop studio, whose line script stays beside this table.
