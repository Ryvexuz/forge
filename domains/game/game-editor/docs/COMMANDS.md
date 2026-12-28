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

All of a script is one step to undo. If it ends with an error, nothing has changed. It is in the same sandbox as
the scripts of a game, with the same limits on work and memory. It has no files, no network and no programs, only
the commands, and those stay in the project folder. A new game has `tools/camp.luau` as an example: it makes a
small level out of nothing.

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
forge-studio --script tools/camp.luau levels/camp.bslevel 12
```

The level is made if it is not there. The script has to write it with `level.save()`. What it prints and returns
goes to standard output. If something is wrong, that goes to standard error and the exit code is 1.

## Agents

```text
forge-studio --agent [--look-only] LEVEL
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

`run` and `script` give a picture as well if they are asked for one. With `--look-only`, no command that changes
anything is there. Nothing is written until `level.save` and `file.save`.

Without a graphics card the picture shows lines, and says so.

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
get into. No port is opened. Windows has no such sockets in the standard library of Rust, so there everybody has a copy.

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
3. Agents in an open window on Windows.
4. Pictures for an agent in a window leave out changes to large ground that are not saved.
5. Commands for the older desktop studio, whose line script stays beside this table.
