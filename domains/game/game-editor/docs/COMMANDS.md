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

Without a window:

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
anything is there. Nothing is written until `level.save`. The agent works on its own copy of the level: a window
that has the same level open sees the changes when they are saved.

Without a graphics card the picture shows lines, and says so.

## A new command

Say in Rust what it takes and gives with `reflect!`, add it with `all.add(command(…))` in `src/commands`, and let the
menu entry call it with `.calls("name", inputs)`. Scripts, completion and agents have it then. Something that means
a change for those who call it gets a new version, and the old one stays.

## Compared with others

From their documentation, December 2026.

| | Blender | Unreal 5.9 | Here |
|---|---|---|---|
| One table for buttons, keys and scripts | Yes: [operators](https://docs.blender.org/api/current/bpy.types.Operator.html). Scripts can also change data without them | No: menus and keys have [UI commands](https://dev.epicgames.com/documentation/unreal-engine/API/Runtime/Slate/TCommands) without inputs, Python the object model, agents the [Toolset Registry](https://dev.epicgames.com/documentation/unreal-engine/unreal-mcp-in-unreal-editor) | Yes, and nothing beside it. Dragging in the view is the exception |
| Inputs | [Types, ranges, soft ranges, units, defaults](https://docs.blender.org/api/current/bpy.props.html). Too large becomes the largest | Types and help from Python or C++, as a JSON schema | Types, ranges, units, usual values. Too large is refused |
| When it can be used | `poll()` | `CanExecuteAction` | Yes, with the reason |
| Answer | `FINISHED` or `CANCELLED`, and messages | What the tool returns | What was made or changed, with types |
| Versions of commands | – | – | Yes |
| Undo | One step per operator, if it says `UNDO` | A script says where a [transaction](https://dev.epicgames.com/documentation/en-us/unreal-engine/scripting-the-unreal-editor-using-python) begins and ends | One step per command, and per script |
| A script that fails | – | The transaction can be cancelled | Nothing has changed |
| Without a window | [`--background --python`](https://docs.blender.org/manual/en/latest/advanced/command_line/arguments.html) | `-run=pythonscript` | `--script` |
| Language | Python with all its libraries, no sandbox | Python, no sandbox | Luau in a sandbox, with limits on time and memory |
| Agents | None in the pages above | In the editor that is open, on a local port without a password | Its own process, no port |
| Extending it | Add-ons bring operators | Toolsets in Python and C++, and [skills](https://dev.epicgames.com/documentation/unreal-engine/unreal-mcp-in-unreal-editor) that tell agents how | Only in Rust |
| [Change the last one](https://docs.blender.org/manual/en/latest/interface/undo_redo.html), repeat it | Yes | – | **Missing** |
| How much there is | All of Blender | Most of the editor | The level editor |

A dash means that the pages say nothing about it.

What is missing here, the most useful first:

1. Agents in the window that is open, so that a person can watch and take turns.
2. A panel to change the values of the last command, and to repeat it.
3. Commands that a project brings itself: a script of `tools/` with typed inputs, in the menu.
4. A list of what was run, to copy into a script.
5. Commands for cutscenes, animation graphs, materials, effects and menus. Their panels change files of their own,
   not the level.
6. Commands for the older desktop studio, whose line script stays beside this table.
