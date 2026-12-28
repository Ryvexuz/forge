# game-script

Gameplay scripts in [Luau](https://luau.org), sandboxed and repeatable. A game implements
`GameHost` and drives a `ScriptRuntime`. The crate knows nothing about rendering, physics or files.

- `types/forge.d.luau` lists every function scripts can use. Editors read it for completion.
- `examples/key_and_door` is a complete game of two levels with scripts, sounds and models.
  `make_models.py` in it writes the models. `tests/key_and_door.rs` plays it to a win and to both
  ways of losing.
- `HeadlessGame` is the in-memory host those tests use. `game_runtime::world` is the one that games
  run on, with physics, sound and a picture.

## A script

```lua
local settings = parameters({ speed = 2 })   -- a level can change these
local state = persist({ visits = 0 })        -- a hot reload keeps these

function fixed_update(dt)
    entity.position += entity.forward * settings.speed * dt
end

function on_trigger_enter(other)
    if other:has_tag("player") then
        state.visits += 1
        world.broadcast("visited", { count = state.visits })
    end
end
```

Each entity gets its own copy of the global variables. All entities with the same script share one
interpreter; different scripts have separate ones and talk through events and properties.
Entities find each other by tags. The level gives them, and `entity:add_tag("broken")` and
`entity:remove_tag("machine")` change them for everybody. `world.find_all` and `has_tag` know that at once,
other players with the next message, and saved games keep it. A guest's script can only do that with what is
on their own computer alone.

`require("./lib/x")` starts at the file's folder, `require("lib/x")` at the project folder. Every
module has to be in the asset table of the level. The level editor puts it there when a script that
requires it is used, saved or played.

## Scripts for the editor

`run_tool` runs a script with the commands of an editor instead of the functions of a game, in the same
sandbox and with [limits](#limits-and-errors) that are wide enough to work out a whole ground. `types/tools.d.luau` and `tool_definitions` have its types. What there is to
call is in [the commands of the level editor](../../domains/game/game-editor/docs/COMMANDS.md).

## Checking and writing

The level editor checks all scripts of a project while they are written, and lists what is wrong
under Messages before anybody plays. It does so with Luau's own type checker, which `script-check`
brings along with `types/forge.d.luau`. A game with mistakes in its scripts can still be played.

How much counts as a mistake is up to the project. A script without types gets the mistakes that are
certain: names that do not exist, functions called with the wrong things, settings of the wrong type,
values that do not fit what the script itself declares. `--!strict` in the first lines, or
`"languageMode": "strict"` in a `.luaurc` in the folder or above it, reports everything that types
can tell, such as a value that may be `nil`. `--!nocheck` turns the check off for one script.
`examples/key_and_door` is strict. The parameters of functions that the game calls, such as
`on_trigger_enter(other)`, have their types without being written down.

Scripts open in the level editor, beside the level: from Project Files, from the script of an object
in its properties, or from a mistake under Messages. New Script makes one with a commented start and
gives it to the object that is selected. Saving puts it into a game that is running. Besides the usual
keys there are F12 for where a name is made, Shift+F12 for its uses, F2 to rename a local name,
Ctrl+Space for suggestions, Ctrl+I to explain what is at the caret, F8 for the next mistake, Ctrl+D
for one more caret at the next equal text, Ctrl+Alt+Up and Down for one more above or below, Ctrl+/ for
comments and Ctrl+M to let Tab leave the text.

Other editors can do the same with the Luau Language Server. Pass `types/forge.d.luau` as definition
file:

```text
luau-lsp analyze --platform=standard --definitions=types/forge.d.luau --base-luaurc=.luaurc scripts
```

Ctrl+Shift+F searches all scripts of the project, open or not, and replaces what it found in one
go. Below each place shows what its line becomes, and a tick decides whether it does. Files that are
open and not saved are changed in the editor only. The last replacement can be taken back as a whole,
unless a file changed since. More than 5000 places are not replaced at once, and with nothing to put
there, which takes the text away, no preview shows.

Shift+Alt+F puts a script in order: how far lines stand in, the spaces between words and signs, and
empty lines. Only white space changes, which is checked before anything is written, and a script
with something left open stays as it is. Unlike StyLua it never breaks or joins lines, changes no
quotes, has no settings, and does the whole script, not a part of it and not by itself when saving.

## Looking into a running script

A click beside the number of a line, or F9, sets a breakpoint. Shift+F9 gives it a condition, such as
`other.name == "Guard"`. The menu of the text has two more: *Passes Before Breakpoint* lets the first
ones go by, and *Write Instead of Stopping* puts a line into the messages, in which `{…}` is worked
out: `speed is {entity.velocity}`. Shift+F6 or **Pause in Script** stops at whatever runs next.

A game that is played in the level editor stops in that line, in the middle of its step, and the
editor goes on: it shows the line, and under Debugger who called whom, the locals, what is declared
around the function, and the global names of the script. Tables and entities unfold. A double click
or F2 on a value changes it: what is typed is an expression, such as `health / 2`. Settings can be
changed that way too, though scripts only read them. The pointer over a name tells what it is worth
now, and expressions can be watched. F5 goes on, F10 goes to the next line, F11 into a function that
is called there and Shift+F11 out of the one it is in. Shift+F5 ends the game. **Stop at Errors**
stops where a script is about to fail. Tasks and modules stop like everything else.

While the game runs, or with **Breakpoints** pressed, the panel lists all breakpoints, with how often
scripts came by. A tick switches one off without losing it. Studio keeps them for the next time, also
after a crash, and finds their lines again if somebody changed the files meanwhile.

Breakpoints move with their lines while somebody writes, and are there again in the next game. A line
that is not saved yet has an empty circle, because the game cannot know it. A script that is saved
while it stands still is taken over when it goes on. The step goes on where it was, as if nothing had
happened: time, limits and random numbers do not count while somebody looks, unless an expression
itself changes something.

Worth knowing:

- Luau turns locals that never change into their values. A file that has a breakpoint when the game
  loads it keeps them, and runs slower. Others lack them until the game is started again.
- Luau gives each function its own copy of a local that no code ever assigns to. Changing it by hand
  changes that copy, and other functions keep the old value.
- A breakpoint on the `function` line of a function stops while the file is loaded, and not when the
  function is called.
- A condition costs about 8 µs each time the line is reached, so one in a loop with thousands of
  passes slows the game down. Without a breakpoint the Foundry plays within 2 % of a game that has no
  debugger, and within 5 % with Stop at Errors (`debugger_bench` of `game-runtime`, on a busy
  computer).
- At an error only the inner script can be looked at. It cannot go on from there.
- What a script prints in a step shows when the step is over.
- Others in the same game wait for a host that stands still, and lose it after a while.

Not there, though other editors have it: choosing which line comes next, going back in time,
breakpoints that follow a file to a new name, breakpoints on a value that changes, and debugging a
game that runs outside of the editor. While the editor is open, breakpoints in a closed script stay
at their number if another program changes the file.

This is behind the feature `debugger` of `game-script` and `game-runtime`. Build a game for players
without it: `cargo build --release -p game-runtime`. Together with the editor in one build it would
be switched on for both, and do nothing.

## Order

One fixed step, `ScriptRuntime::fixed_update`. Entities always go by ascending id.

1. Time advances. Work limits start anew.
2. New scripts load, all of them. Then `start` runs for each, or `on_return` for one that was there
   before, and then `client_start`.
3. `on_player_left` and `on_player_joined`, in the order it happened.
4. Contacts from physics: exits, then enters, then collisions, by ids. Both sides are told. Then
   `on_break` of what came apart, `on_joint_break` of joints that gave way, then `on_arrived`, `on_unreachable` and `on_link` of walkers.
5. Calls from players, then functions of screens that the player used, then events sent before this step, oldest first. Events sent during the step
   wait for the next.
6. Timers and waiting tasks that are due, by due time and then by age.
7. `fixed_update`.
8. Destroyed entities: `on_destroy` for each and its children, then the game removes them.
9. `on_net_change` for replicated values that changed, and calls for players.

`control` of each steered entity runs before physics moves, through `ScriptRuntime::control`.

One drawn frame, `ScriptRuntime::frame_update`: `frame_update` of each entity. It is for things
that are only seen or heard, such as cameras and texts. Moving an entity is allowed, because
cameras need it; the host may show places between two steps then. What a frame changes comes on top of
what the steps do, so something that a frame turns still walks. What only this computer has can be
destroyed as well. Spawning, destroying, velocities, properties, events, timers, saves and level
changes are errors there.

`world.spawn("spark", place, { lifetime = 2 })` makes something that ends by itself after two seconds of
steps, with `on_destroy`. It needs no script for that.

`entity:play_animation` can be called in every step with `loop = true`: a looping clip that already
plays goes on. Without `loop` the clip starts from its beginning each time. An entity with an
animation graph gets values with `entity:animate`, and any model with shapes, such as a smile, with
`entity:set_shape`; [WORLD.md](../../domains/game/game-runtime/docs/WORLD.md)
shows how.

`audio.play` and `audio.post` play plain sound assets or events from a level's sound banks (`.bsbank`),
at a place (`at = vec`) or following an entity (`on = entity`), with deterministic seeds for replays.
`audio.set_param` and `audio.set_state` drive curves and switch containers, `audio.stop(h, fade)` stops
with a fade, `audio.music` / `audio.stinger` / `audio.stop_music` drive interactive music (per computer
unless the server passes `everyone = true`), and `audio.bus` / `audio.snapshot` control mixer buses.

`effects.play("fire", { on = entity })` lets particles come from an entity until `effects.stop` or until
the entity is gone, and `effects.play("sparks", { at = hit.point, direction = hit.normal })` from a place.
`amount`, `size`, `speed`, `tint` and `opacity` change them, also later with
`effects.change(fire, { amount = 0.2 })`. Effects only show something, so scripts cannot ask about them.

`decals.place("hole", { at = hit.point, normal = hit.normal, on = hit.entity })` leaves a mark on what
a ray hit, and `decals.remove(mark)` lets it fade early. `decals.track("rubber")` starts a band that grows
with `decals.extend(track, at, normal, strength)` until `decals.finish(track)`, such as the tracks of a
tyre: `entity:wheels()` says where each one touches and how much it slips. Tracks are for the computer
that draws them, so they belong into `frame_update`.

`plants.near(hit.point, 1)` finds the trees and bushes that [grow](../../core/live-link/docs/LEVEL2.md#plants) there,
the nearest first, each with its `kind`, `at`, `size` and `turn`. `plants.clear(tree.at, 0.1, tree.kind)` takes that
one away and `plants.clear(camp, 8)` everything, grass as well, so that `world.spawn` can put a falling trunk in its
place. What is gone stays gone for everybody who plays along, for walkers and in saved games that keep the level.

How things look can change while the game goes on:

- `entity.visible = false` hides the entity and all that hangs on it. One with the word `hidden` in the level begins
  like that.
- `lamp:set_light({ on = true, color = vector.create(1, 0.4, 0.1), intensity = 40, range = 12 })` changes a
  light, and `lamp:light()` says what it is like now.
- `camera:set_camera({ focus = 3, stop = 1.8, fov = 40 })` changes a camera: things are sharp that many metres
  away and blurred elsewhere, or sharp everywhere with `focus = 0`. `camera:camera()` says what it is like now. A
  script that calls it in `fixed_update` with the distance to somebody keeps them in focus.
- `entity:set_tint(color)` multiplies the colours of a model, and `entity:set_glow(color)` lets its surface
  give off light. `entity:set_glow(color, { material = "barrel" })` does so with one material of the model, on
  top of what the whole has. With `{ seconds = 2 }` it gets there bit by bit from the colour of now. Saying the
  same again does not start it anew, so that may be in `fixed_update`. How strong a glow should be depends on
  the time of day; `docs/WORLD.md` of `game-runtime` has a table.
- `entity:set_material("rust")` puts a [material of nodes](../materials/docs/MATERIALS.md) on a model, and
  `entity:set_material("rust", { on = "barrel" })` in place of one of its materials. `""` is the model's own.
  `entity:set_material_value("amount", 1, { seconds = 3 })` changes a parameter of what it wears, for this
  thing alone: a number, a vector, or a list with the fourth number of a colour. Different things can wear the
  same material with different values.
- `entity:set_effect({ on = false })` changes the effect that the level gave to the entity.

What is left out of a table stays as it is, and a call without a value goes back to what the level has. What
the server's code changes, everybody sees, and saved games keep it. In `frame_update` and `on_net_change`
only this computer sees it.

`ui.show("pause", ui.column { ... }, { modal = true })` opens a menu or display made of parts, whose
functions run when the player uses it. `ui.open("pause", { resume = { on_press = go_on } })` opens one that
was made in the editor and fills in its parts by name; [SCREENS.md](../game-ui/docs/SCREENS.md) lists the parts.

A game should do this in every fixed step: record input, call `control`, move physics, call
`fixed_update` with the contacts, then carry out the level request, if any.

## What scripts do not have

A game must play the same way again from the same input, on every computer, and a level from somebody else must
not touch the player's files. So `os`, `io`, `debug`, `package`, `load`, `loadstring`, `dofile`, `getfenv`, `setfenv`,
`collectgarbage`, `newproxy`, `_G` and `math.randomseed` are `nil`. Using one says `attempt to index nil with 'clock'`
or `attempt to call a nil value`.

| Instead of | Use |
|---|---|
| `os.clock()`, `os.time()`, `tick()` | `world.time()`, seconds of the level's steps. For what is only seen, add up `dt` or `real` in `frame_update`. The time of day is not to be had |
| `wait(2)`, `spawn(f)`, `delay(2, f)` | `task.wait(2)`, `task.spawn(f)`, `task.delay(2, f)`, `task.every(2, f)` |
| `math.randomseed(n)` | Nothing. Each entity has random numbers of its own, which come from the seed of the game |
| `io.open(...)`, a file with settings or scores | `save.set` and `save.get` |
| a table of numbers in a file | A module that returns a table, with `require`. Or `param` lines in the level |
| `_G.score = 1`, something that all scripts share | A property, `world.find("Rules"):set("score", 1)`, or an event. Scripts of other files have variables of their own. Modules are shared by the entities of one script file, not by all scripts |
| `loadstring(text)` | A function in a table |
| `game.Workspace`, `Instance.new`, `script.Parent` | `world.find`, `world.spawn` with a prefab, `entity.parent`. This is Luau, not Roblox |
| pausing by hand | `game.pause()`, see below |
| `if language == "de" then` | `text.get("key")`, see below |

What is there of the language: `math`, `string`, `table`, `utf8`, `bit32`, `buffer`, `coroutine` and `vector`.

## Time, the program and the picture

These concern one computer and whoever plays there. They work in steps, in the handlers of screens and
in `frame_update`, but not in `control`.

```lua
game.pause()                        -- time stands still; game.pause(false) lets it go on
game.set_speed(0.3)                 -- slow motion, from 0.05 to 4
game.quit()                         -- ends the program, after saving

function on_quit()                  -- the player pressed Escape, or what drives the action `quit`
    if pause_menu_is_open then close_pause_menu() else open_pause_menu() end
end

local x, y = input.mouse()          -- shares of the picture from its top left corner, or nil
if x then
    local from, way = world.screen_ray(x, y)
    local hit = world.raycast(from, way, 100)
end
local x, y = world.on_screen(entity.position)               -- the other way round

local use = input.controls("use")[1]                        -- of the device that was used last
if use then show(`{use.label}: open the door`) end          -- "E: ...", or "X: ..." with a gamepad

world.picture({ exposure = 0 }, 0.5)                        -- fades to black; world.picture(nil, 0.5) back
world.picture({ warmth = -0.4, saturation = 0.6, grain = 0.3, shutter = 0.5 }) -- cold, pale and grainy, blurred in motion
```

- **`world.picture`** takes the words of [`finish`](../../core/live-link/docs/LEVEL2.md) in a level. What a call does
  not name is as the level has it.
- **`world.daylight`** moves the sun and changes the sky: `from` is the way to the sun, `color` and `strength` are
  its light, `sky` the light of the sky, then `clouds`, `ice` (thin clouds, far above the others),
  `stars` and `mist`. `moon` is the day of the month,
  `moonlight` how strong the moon shines, and `moon_from` the way to it. Without them it is as in the level, by itself a
  full moon that comes up when the sun sets. In a sky with
  [`air`](../../core/live-link/docs/LEVEL2.md) a low sun is red by itself, and it is night when it is well below the horizon.
  Leave `strength` alone there: it is the sun outside of the air, so a weaker one makes the evening sky black.
  Within `seconds` the sun goes along the shortest arc. Like `world.picture` it is about the computer that it is
  called at, and what a call does not name is as the level has it. So guests see nothing of a call in `start` or
  `fixed_update`, which only run at the server. A property that they get as well, and `frame_update`, make a day for
  everybody, also for those who come later. A saved game of a level with [`remember`](../../core/live-link/docs/LEVEL2.md)
  keeps both, the property and the light:

  ```lua
  replicate({ hours = "all" })
  function fixed_update(dt)
      entity:set("hours", (entity:get("hours") or 15) + dt / 60)      -- a minute is an hour
  end
  function frame_update()
      local turn = ((entity:get("hours") or 15) - 6) / 12 * math.pi   -- up at 6, down at 18
      world.daylight({ from = vector.create(math.cos(turn), math.sin(turn), 0.4) })
  end
  ```
- **In a pause** `fixed_update`, `control`, timers, contacts, physics, walkers, animation and particles
  wait. Screens and their handlers, events, calls, `frame_update`, `on_quit`, going to another level and
  saving go on. Sounds do too; `audio.bus` can lower them. `fixed_update` cannot end a pause, because
  it does not run.
- **`frame_update(dt, real)`** gets how far the time of the game went and how long the frame took. In a
  pause `dt` is 0. Menus and cameras that should move anyway go by `real`.
- **With several players** time belongs to nobody. `game.pause` and `game.set_speed` answer `false`
  for whoever joined a game and as long as others are in the game that one hosts. When somebody joins, a
  pause ends and time goes at its usual speed. So a pause menu asks what `game.pause()` returns, and
  says that the others play on.
- A new level begins without a pause, at the usual speed and with the usual picture.
- **Escape** ends the program unless a running script has `on_quit` or a screen takes it as its way
  back. A script that fails in `on_quit` is stopped like any other, so the next Escape works.
- **Buttons of gamepads** have the names of the one in use: `pad:south` is `A` for Xbox, `Cross` for
  PlayStation, `B` for Nintendo and `Bottom button` for one that nobody knows. It changes when the player
  takes another one, so ask when you show it, and again in `frame_update` if it stays on the screen.
  `input.gamepad()` is `"xbox"`, `"playstation"`, `"nintendo"`, `"other"` or nil. Together with `control`,
  which is the same everywhere, it chooses a picture.

## Texts in several languages

A text has a key, and each language of the game a file with a text for it: see
[WORDS.md](../words/docs/WORDS.md).

```lua
ui.text("chest", text.get("chest.found", { count = 3, what = text.get("item.coin") }))
quest:set("goal", text.get("quest.bring_key"))              -- a property, for other players too
print(text.get("item.coin"))                                -- the log has the words

ui.label { text.format("{part, number, percent}", { part = done }) }   -- 50%, 50 % or ٥٠٪

for _, language in text.languages() do                      -- a menu for it
    add_choice(language.name, function() text.set_language(language.code) end)
end
```

- **What `text.get` gives is a string that knows its key and values.** It becomes words where somebody
  reads it, so it can be joined to others, kept in a property, saved, and sent to other players: each sees
  their own language, and what is on the screen follows when the language changes.
- Do not look into it. `#`, `string.sub` and `string.upper` see the key. `text.plain` gives the finished
  words of the player here, for showing something letter by letter.
- `text.get`, `text.format` and `text.has` are the same everywhere and may decide things. `text.plain` and
  `text.language` are about one computer, so they do not work in `control` and on a server without a player.
- `text.set_language` counts for this player in all sessions. Without a code the language of the computer
  is used, and the one the game was written in if there is no text in that.
- A key without a text shows itself, and the log says so once.

## Playing together

One computer, the server, decides what happens. The others show it. Somebody who plays alone, or who
hosts a game with a window, is server and player at once, so scripts are the same in all cases, and
most mistakes already show up alone.

| Runs | Hooks |
|---|---|
| on the server | `start`, `fixed_update`, contacts, timers, `on_player_joined`, `on_player_left`, `on_destroy` |
| on the computer of every player | `client_start`, `frame_update`, `on_net_change` |
| on the server, and earlier on the computer of the owner | `control` |
| where the event was sent | `on_event`; menus send theirs on the computer that shows them, and animation graphs on every computer |

Places, turns, sizes, owners and animations of entities, and sounds and effects that server code plays,
reach the players by themselves. The rest is for scripts to say:

```lua
replicate({ health = "all", ammo = "owner" })      -- entity:get("health") works for every player

calls({
    use = {                                        -- a player asks the server
        to = "server", from = "anyone", args = { "entity" }, per_second = 4,
        run = function(from, tool) ... end,
    },
    shake = { to = "all", args = { "number" }, reliable = false, run = function(strength) ... end },
})

function control(dt)                               -- steered by the owner, without delay
    local way = vector.create(input.value("move_x"), 0, input.value("move_z"))
    entity.velocity = way * 5 + vector.create(0, entity.velocity.y, 0)
end
```

- **Owners.** `net.set_owner(entity, player)` gives an entity to a player. Its children belong to them
  too. `input` in `control` is the input of the owner. An entity without an owner is steered by the
  player at the server, if there is one.
- **`control` may run a step again** when the server saw it differently. Whatever it remembers from
  one step to the next belongs into replicated properties, which are turned back too; variables of
  the script are not. Sounds, texts, prints and animations come only once. `math.random` gives the
  same numbers on both sides. What only the server may do, such as spawning or taking health, goes
  behind `if net.is_server() then`.
  `animation_state` and `animation_motion` answer as they did in that step.
- **Calls** are refused before they reach the script if the entity has no such call, the caller is not
  the owner (unless `from = "anyone"`), an argument has another type or is not finite, or they are too
  long or too many. The values themselves are for the script to judge: a player can send any number
  and any entity. A call that fails does not stop the script. All calls of one player in a step
  together get a quarter of `work_per_step`.
- **Players' computers** cannot change what the server decides. They can spawn entities that only they
  have, such as sparks. Those have a life of their own there, with `start`, `fixed_update`, contacts, timers
  and `on_destroy`, and their scripts can change them but nothing that belongs to the server.
- **Hits.** `net.raycast` on the server finds things where the player saw them who called or whose
  entity is controlled.

### Hosting and joining

A menu does it with a few functions of `net`. They work on the computer of a player, in steps, and what
they ask for happens after the step.

```lua
local ok, why = net.host({ level = "yard", name = "Ada", players = 4 })   -- others can come in
local address, key = net.address()                                        -- "192.168.0.12:7777", "5f3c..."

local ok, why = net.join("192.168.0.12", { name = "Bo" })                 -- or "address:port#key"
local state, why = net.state()      -- "alone", "hosting", "joining", "playing" or "ended"
net.leave()                         -- alone again, in the first level of the project

for _, game in net.nearby() do      -- in the local network, for as long as somebody keeps asking
    print(game.name, game.level, game.players, game.most, game.address)
end
```

- **What goes wrong is an answer**, not an error: `false` and a reason to show. Right away if the port
  is taken, the level does not exist or the address makes no sense; later in `net.state()` if nobody
  answers or the connection ends. The reason stays until the next `net.host`, `net.join` or `net.leave`.
- **Hosting** begins the level anew, or goes to another one. Players come and go with
  `on_player_joined` and `on_player_left`. `players` counts the one here. `port` is usually 7777.
- **Joining** takes a moment. The game here goes on until the server lets the player in, so a menu can
  show that it is `"joining"`, and `net.leave()` gives up.
- **When it is over**, whoever joined from a menu is alone in the first level, whose script can show the
  reason from `net.state()`. In a game that was started with `--join` there is nothing to go back to
  by itself: it stands still, tells the player why, and is `"ended"`.
- **Saves**: `save` in the hooks of a player's computer is always the player's own file, at a server
  too. That is the place for settings and the best results of each player.
- **Not possible** in tests and rehearsals without other computers. They answer `false` and say so.

## Walking

A level with a `navigation` line has walkable ground, and an entity with a `walker` component can
be sent across it (see [the level format](../../core/live-link/docs/LEVEL2.md#navigation)). The
server walks them; players see them move.

```lua
local posts = { world.find("north"), world.find("south") }
local state = persist({ next = 1 })

local function go()
    entity:walk_to(posts[state.next])
end

function start()
    go()
end

function on_arrived()
    state.next = state.next % #posts + 1
    task.delay(2, go)
end
```

- `entity:walk_to(point or entity, {speed, arrive, size})` returns whether it could set off.
  `entity:follow(other, distance)` keeps going after `other`. `entity:stop_walking()` ends both.
- `entity.walking` is `"idle"`, `"planning"`, `"walking"`, `"arrived"`, `"unreachable"` or
  `"on_link"`, and `entity.path_left` the metres still to go.
- `on_arrived()` and `on_unreachable()` tell how a walk went. What cannot be reached now, such as
  behind a closed door, is tried again when the ground changes, until `stop_walking`.
- At a `nav-link` the game carries the walker across. A script with `on_link(from, to)` does that
  itself, for a jump with its animation or a door it opens first.
- A walker faces where it goes, until its script turns it. If its animation graph has a number
  `speed`, the walker sets it.
- `nav.path(from, to)` gives the corners of a way and whether it gets there, `nav.nearest(point,
  reach)` the closest ground, `nav.random_point(around, radius)` a place to wander to,
  `nav.raycast(from, to)` how far one can walk straight, and `nav.group(walkers, point)` sends
  several to places around a point.
- A step waits for `nav.path`, which a long way through a large level makes it feel. In a task,
  `nav.path_async(from, to)` gives the same a step or more later and holds up nothing:

  ```lua
  task.spawn(function()
      local corners, reaches = nav.path_async(entity.position, far_away)
  end)
  ```

`headless::HeadlessGame` has no ground: its walkers go straight to where they are sent.

## Minds and senses

A `mind` in the level gives a character a tree of what it does and when
([MINDS.md](../minds/docs/MINDS.md)), and `senses` let it see and hear others by their tags. What a
character knows are properties of its entity: scripts change what a mind decides by, and read what it
found out. The senses set `target`, `target_seen`, `target_at` and `heard_at`.

```lua
-- The mind has { "do": "task", "task": "strike", "with": 10 }.
function strike(damage)
    entity:play_animation("strike", { loop = false })
    task.wait(0.4)
    local target = entity:get("target")
    if not target then
        return false -- the task has failed
    end
    target:send("hurt", damage)
end

function on_event(name, data)
    if name == "sees" then
        entity:play_sound("alarm")
    end
end
```

- A task of a mind is a global function. It goes on for as long as it waits, is stopped with the node,
  and has failed if it returns `false`.
- `on_event` hears `sees`, `loses` and `forgets` with the entity, and `hears` with
  `{at = point, by = entity or nil}`.
- `entity:make_noise(metres)` and `world.noise(point, metres, {by = entity})` make a noise that
  carries so far, and half as far through something. It has nothing to do with sounds.
- `entity:notice(other)` tells a character about somebody it did not see, such as who has hit it.
- `entity:sensed()` lists who it knows of: `{entity, seen, at, ago}`.
- `entity:use_mind(name)` has it go on with another mind of the level, or with none.
  `entity:doing()` lists what its mind is at, for displays while you work on it.

## Things that break

An entity with a `breakable` line in the level comes apart where something hits it hard enough. That
needs no script. Scripts can do it too, and hear about it:

```lua
function on_break(event)
    -- position, strength in newton seconds, area in square metres, cause, and the share of all
    -- joints that have given way so far
    if event.share > 0.5 then
        world.broadcast("wall_down")
    end
end

function on_event(name)
    if name == "explode" then
        world.blast(entity.position, 6, 4000)   -- metres, newton seconds
        entity:destroy()
    end
end
```

- `entity:strike(impulse, point, reach)` hits one entity, `entity:shatter()` breaks it into all of
  its pieces and pushes them gently apart, flat things to the side where their thinnest axis points, and `world.blast(point, radius, impulse, speed)` is an explosion. It throws everything
  loose, whether it can break or not. All three take effect in the next step.
- `entity.broken` is how much has come apart, from 0 to 1, or `nil` if the entity cannot break.
- What is left stays the entity. Its position follows the largest part that is still held, or else
  the largest. Rays that hit any piece return the entity. `on_collision` comes for what still
  stands and for the largest part, not for debris.
- Something broken can move, but it cannot get another size. Debris goes away after a while.
  `entity:destroy()` takes away all of it at once.

`headless::HeadlessGame` breaks nothing.

## Pushing things

What has a `dynamic` collider falls by itself. Scripts push and turn it:

- `entity:push(impulse, at)` is a blow in newton seconds, `entity:force(force, at)` pushes in newtons for this step,
  so call it in every one: a rocket, wind, what holds a boat up. `at` is a point of the world, and pushing beside the
  middle turns the thing. Without it nothing turns.
- `entity:torque(torque)` turns it in newton metres for this step, about the axes of the world.
- `entity.spin` is how fast it turns, in radians per second about the axes of the world, and `entity.velocity` how it
  moves. Both can be set.
- `entity.mass` is in kilograms, nil for what neither falls nor walks. `entity:force(up * 9.81 * entity.mass)` holds
  something in the air.

The `falling` line of a [level](../../core/live-link/docs/LEVEL2.md) has air drag, gravity of its own, the centre of
mass and axes that it keeps to. In `control` all of this answers its owner at once, also over the network.

## Joints and vehicles

A `joint` line in the level fastens an entity to another one or to the world. Scripts can move it, ask it
and make new ones:

```lua
function on_event(name)
    if name == "open" then
        entity:set_spring(-100)         -- a door goes to 100 degrees
    elseif name == "up" then
        entity:set_motor(1.5)           -- a lift goes up by 1.5 metres per second
    elseif name == "grab" then
        hook:join({ kind = "rope", to = entity, end_at = vector.create(0, -2, 0) })
    end
end

function on_joint_break(event)
    print(event.joint.name, "gave way at", event.force, "newtons")
end
```

- `entity:join({ kind = ... })` takes `kind`, `of`, `to`, `at`, `axis`, `limits`, `swing`, `twist`,
  `motor = { speed, force }`, `spring = target` with `hertz`, `damping` and `force`, `end_at`, `length`,
  `break_force`, `break_torque` and `touch`. They mean what they do in a level. An entity has one joint. A second one
  belongs to another entity, with `of`.
- `entity:unjoin()` lets go. `on_joint_break` comes only for joints that were pulled apart.
- `entity.joint_position` is the angle or way, `entity.joint_force` what it holds.
- `entity:drive(throttle, steer, brake, hand_brake, gear)` drives a `vehicle`. The pedals stay as they are until the
  next call. In `control` it answers whoever owns the car at once, also in a game over the network.
  - `hand_brake` holds the wheels that do not steer, which lets the tail swing round.
  - Without `gear` the vehicle changes gear by itself: throttle below zero brakes it, and then drives it backwards.
    With one the driver does: -1 is backwards, 0 is none, and throttle is from 0 to 1.
- `entity.vehicle_speed` and `entity.wheels_on_ground` say how it goes. `entity.vehicle_gear` is the gear, 0 without
  any. `entity.vehicle_engine` is how fast the engine turns, up to about 1, for the pitch of its sound.
- `entity:wheels()` says how every wheel stands: `entity`, `on_ground`, `position` and `normal` of the ground below it,
  `ground` for the entity there, `load` in newtons, and `slides_along` and `slides_across` for the metres per second at
  which its tyre slides. Skid marks, smoke and squeals come from the last two:

```lua
function on_update()
    for _, wheel in car:wheels() or {} do
        local slides = math.sqrt(wheel.slides_along ^ 2 + wheel.slides_across ^ 2)
        if wheel.on_ground and slides > 2 then
            skid(wheel.position, wheel.normal, slides)
        end
    end
end
```

  It is nil for a vehicle that somebody else drives far away, of which the server only says where it is.

`headless::HeadlessGame` has no joints and no vehicles.

## Ground

What the ground is like to touch belongs to its layers in the level: friction and bounce for whatever
lies and rolls on it, grip for tyres, the sounds of steps and hits, and an effect for what flies up.
The physics follow the first three by themselves. The rest is for scripts, which find it as `material`
where a ray, a wheel or a blow meets the ground:

```lua
local hit = world.raycast(from, way, 50)
local ground = hit and hit.material
if ground and ground.dust then
    effects.play(ground.dust, { at = hit.point, direction = hit.normal })
end
```

`on_collision` has it in its `hit`, every row of `entity:wheels()` has it, and
`world.ground_material(entity.position)` tells which layer of the ground is there. Whatever wears a
[material of nodes](../materials/docs/MATERIALS.md#touch) has it too, with the name of the material, the friction
and bounce of its collider, and the grip, sounds and dust of the material: a wall, a crate or the floor of a
house. What a figure walks on, for the sound of its steps, is what a ray down from it meets:

```lua
local below = world.raycast(entity.position, vector.create(0, -1, 0), 1.5, entity)
local step = below and below.material and below.material.step
if step then audio.play(step, { at = below.point }) end
```

It is nil on what has neither, and on ground without layers. Where layers mix, it is the
one with the largest share, while friction, bounce and grip are mixed in the physics. The name of the
layer is there as well, for whatever else a game wants to know about it.

Figures walk everywhere alike: a character does not slide on ice unless a script lets it.

## Falling down

Whatever has a model with bones can fall without strength, and get up again:

```lua
function on_event(name, data)
    if name == "shot" then
        entity:go_limp({ push = data.way * 60, at = data.point })
        task.spawn(function()
            task.wait(3)
            entity:get_up({ when_free = true })     -- something may still lie on top of it
        end)
    end
end
```

- `entity:go_limp({ push = ..., at = ... })` lets it fall from the pose it is in, with the speed it has.
  `push` is a blow in newton seconds on the limb nearest to `at`, or on the whole body. On somebody who lies there
  it is another blow. The model can also be on an entity below.
- The entity goes along and is on the ground below the hips. It has no collider meanwhile: the limbs are what
  others hit. `entity.velocity` and walking do nothing. Rays, explosions and touches name the entity.
- `stiff`, from 0 to 1, is the strength that is left. The limbs pull toward what the figure plays, and clips and graphs
  go on meanwhile: at 1 somebody falls like a tree, at 0.3 they sag, and with a clip of somebody who struggles they do
  that on the ground. `soften = 2` lets the strength go in two seconds. `entity:go_limp({ stiff = 0 })` ends it at once.
  Nobody keeps their balance by this: [`balance`](#keeping-the-balance) is for those who still stand.
- `protect = true` lets somebody who falls put their hands out to where they are going to land, and hold their head
  away from there. The arms do that with up to twice the strength in `stiff`, which is 0.4 with this unless given, and
  give way in the elbows. It ends when the body lies, and `protect = false` ends it at once. Without strength nobody
  does it, so give it to who stumbles and not to who is dead.
- `entity:get_up(seconds)` puts it on its feet near to where it lies, facing the way it will stand, and goes
  back to its animation in that time, 0.5 unless said otherwise. It returns `"back"` or `"front"` for the
  side it lay on, for the right clip, or `nil` if it did not lie there or has no room to stand.
- `entity:get_up({ seconds = 0.5, when_free = true })` also waits for room: it returns `nil` at first and gets up by
  itself as soon as nothing is in the way. `entity.limp` says when. Another `entity:go_limp` ends the waiting, and
  saved games go on with it.
- Without strength, clips and graphs that are told to play meanwhile begin when it is up.

Somebody who is hit and stays on their feet gives way and comes back, on top of whatever they play:

```lua
function on_event(name, data)
    if name == "shot" then
        local hit = entity:limb_at(data.from, data.way)
        entity:flinch({ push = data.way * 40, at = hit and hit.point })
        health -= if hit and hit.limb == "head" then 100 else 30
    end
end
```

- `entity:flinch({ push, at, stiff })` turns the limb that is hit, and less and less of what it hangs on. `push` is
  as for `go_limp`: 20 to 80 newton seconds suit a grown person. `stiff` is 0.4 unless given. Knees and elbows do not
  bend the wrong way, and feet and collider stay where they are. On somebody limp it is a push.
- With `balance = true` it moves them too, see below.
- `entity:limb_at(origin, direction, distance)` returns the limb that a ray hits first as `{ limb, point, normal,
  distance }`, or `nil`. `limb` is the name of the joint. It looks at this figure only, as it is now: `world.raycast` says
  whether anything is in between. The collider of a character is wider than the figure, so a ray can hit one and
  not the other.

#### Keeping the balance

```lua
entity:flinch({ push = away * 90, at = shoulder, balance = true })
```

- A character with two legs, knees and feet then keeps its balance as people do: it leans on its feet, or steps to where
  it can come to rest, with its arms thrown out, or falls when no step gets there in time. No clip is needed, and feet that
  stand do not slide.
- Somebody of 80 kg and 1.8 m gets over 95 newton seconds whichever way they come, and falls at 130, or at 160 straight
  from behind. Small people stand less. A second push comes on top of the first. Whoever runs takes some of that along.
- `entity.unsteady` is true for the one or two seconds that it takes. Meanwhile `entity.velocity` and walkers do
  nothing, and the character goes where it stumbles. Walls stop it, and lifts take it along.
- Whoever falls is limp, with `stiff = 0.5` and `protect = true`. `entity:go_limp` changes that, and `entity:get_up` ends it.

In `headless::HeadlessGame` nobody falls.

## Carrying things

A sword in a hand, a rider on a horse, a crate that is picked up and thrown:

```lua
function on_event(name, data)
    if name == "pick up" then
        data.thing:attach_to(entity, { joint = "hand.r", position = vector.create(0, -0.1, 0) })
    elseif name == "throw" then
        data.thing:detach()
        data.thing.velocity = entity.velocity + data.way * 10
    end
end
```

- `entity:attach_to(other, { joint, position, rotation, keep, seconds })` lets an entity move along with another one, or
  with a joint of its figure. `position` and `rotation` in degrees are next to that, and nothing unless they are
  given. With `keep = true` it stays where it is and is carried from there. The model with the joint can also be
  on an entity below the other one. With `seconds = 0.2` it goes there from where it is instead of jumping, while the
  hand moves on.
- What falls or walks by itself has no body while it is carried: it weighs nothing, is in nobody's way and no ray
  hits it. `entity.velocity` says how fast it is carried, and setting it does nothing. Other colliders, such as a
  `sensor` on a blade, go along and touch what they meet. A solid one pushes, also whoever carries it.
- `entity:detach()` lets go. What falls goes on as fast as it was carried and turned. When whatever carries it
  goes away, it is let go by itself.
- `entity.carrier` is what it moves along with. `parent` and `children` do not change by any of this, so what was
  picked up is not destroyed with who has it. For something that is a child in the level, `detach` makes
  it stay behind, and `attach_to` can bring it back.
- What is carried can say where hands go, with `grip` lines in the level or its prefab (see
  [LEVEL2.md](../../core/live-link/docs/LEVEL2.md#on-a-joint)). Then `attach_to` brings the hands there as well, in
  the same seconds, and `detach` lets them go. After a fall they hold it again. A script that says
  `entity:reach` for a hand meanwhile has its way.
- `entity:joint_place("hand.r")` returns where a joint is and how it is turned, such as for a shot from a muzzle.
- What is broken, limp or part of a vehicle cannot be carried, and nothing can carry what carries it.

In a level, `parent-joint` starts things on a joint. `headless::HeadlessGame` carries nothing.

## Looking, aiming and holding on

Heads and hands can follow something, whatever the figure plays:

```lua
function on_event(name, data)
    if name == "somebody came" then
        entity:aim({ "neck", "head" }, data.who, { joint = "head" })
    elseif name == "draw" then
        data.gun:attach_to(entity, { joint = "hand.r" })
        entity:aim({ "spine", "upper_arm.r" }, data.foe, { front = vector.create(0, -1, 0), limit = 120 })
        entity:reach("hand.l", data.gun, { position = vector.create(0, 0, -0.3), rotation = vector.zero })
    elseif name == "relax" then
        entity:aim("head", nil)
        entity:reach("hand.l", nil)
    end
end
```

- `entity:aim(joints, target, { joint, position, limit, front, seconds })` turns joints until the last of them points
  at the target. Name them from the trunk outwards; they share the turn, and joints between them may be left out.
  They turn by up to `limit` degrees to each side of what the figure plays, 75 unless said otherwise. If the target passes
  behind, a head goes over to the other shoulder by the front.
- `front` is what points, in the space of the entity while the figure is as in its file. Without it that is
  the way that things face, -z. For an arm that hangs down there it is `vector.create(0, -1, 0)`.
- `entity:reach(joint, target, { joint, position, rotation, seconds })` brings a hand or a foot to the target. The two
  joints above it bend, an elbow to the side that it is bent to anyway. What is too far away is only reached for.
  With `rotation` in degrees the hand is turned like that next to the target, and without as its arm has it.
- The target is a place or an entity, and with `joint` a joint of its figure. `position` is next to that. It is
  followed until `nil` takes its place or it goes away. It can also be in the other hand of the same figure:
  both hands are on a gun or a sword in every picture.
- It gets there in `seconds`, 0.25 unless said otherwise, also from one target to the next, and comes back in as many. A
  place may be another one in each step, such as where the player looks: small moves are followed at once.
- A figure can do several of these at the same time, one of each kind for a joint. Everybody sees them, and saved
  games keep them. Somebody limp does nothing of it, and goes on when they are up again.
- What it carries, where a joint is and which limb a shot hits all go by it.

## Cutscenes

A cutscene is a [sequence](../sequence/docs/SEQUENCES.md) that belongs to an entity. In a level its line
`sequence arrival start` begins it by itself, and `role "Guard" 7` says who plays in it. A script can do the same:

```lua
function on_event(name, data)
    if name == "enter" then
        entity:play_sequence({ roles = { Hero = data.other } })
    elseif name == "open the gate" then -- A mark of the cutscene.
        world.find("Gate"):destroy()
    elseif name == "sequence_end" then
        print(data.sequence, data.finished)
    end
end

function control()
    if input.pressed("menu") and entity.sequence_time then
        entity:stop_sequence({ finish = true }) -- Skips it.
    end
end
```

- `entity:play_sequence({ sequence, from, speed, roles })` begins the one of the level, or another asset, from a time in
  seconds. An entity plays one at a time. Places in it are next to where the entity is.
- What it moves goes where it says: it does not fall, scripts and players do not move it, and others stand on it and
  are pushed by it. When it lets go, what falls or walks goes on as fast as it was moved.
- `entity.sequence_time` and `sequence_speed` can be set. At speed 0 it stands still, and below 0 it goes backwards.
  What lies between two times when it jumps does not happen, and backwards there are no sounds and marks.
- `entity:stop_sequence()` ends it and puts everything back. With `finish = true` everything is as at its end, and the
  marks that it says happen always do so.
- Its marks are events for the scripts of the entity, and of a role if the mark names one. After the last one comes
  `sequence_end`. `data.finished` is false if it was ended before.
- A saved game goes on in the middle of it. On a network the server decides, and everybody sees and hears it at the
  same time. Marks reach the scripts of every computer.

`headless::HeadlessGame` plays none.

## Paths

An entity can have a [path](../../core/live-link/docs/LEVEL2.md#paths), such as a road or a rail. Scripts can
ask where it goes and let things move along it:

```lua
local road = world.find("Country road")

function start()
    entity:ride(road, { speed = 8, at_end = "back", turned = true })
end

function on_event(name, data)
    if name == "path_end" then
        entity.ride_speed = 0 -- Waits at the stop.
        task.delay(5, function() entity.ride_speed = 8 end)
    end
end
```

- `road:path_length()` is in metres. `road:path_at(12)` gives the place after 12 of them, the way the path goes
  there, what is up, and its width. `road:path_nearest(point)` gives the distance along the path of the place
  nearest to a point, and how far that is away. They work wherever the entity with the path is, also when it moves.
- `entity:ride(path, options)` begins at the place of the path that is nearest, unless `start` says how many
  metres from its beginning. At the end of an open path it stops, or goes on `"again"` from the beginning, or
  `"back"`. `entity:stop_riding()` lets it stop where it is.
- With `near = "player"` it goes to the place next to the nearest thing with that tag, at `speed` at most, and with
  `facing` it looks at it. That is a camera on a rail. In a game for several people such a camera is the same for all of them.
  For one of each player, use `path_nearest` and `path_at` in `frame_update`.
- What has a kinematic collider carries others and pushes them. A character walks along the path on its feet, and the
  path waits for it if something holds it up. What falls by itself cannot ride.
- `entity.ride_distance` and `entity.ride_speed` can be set. Saved games keep where it is.

`headless::HeadlessGame` has no paths.

## Water

A level can have a [sea, lakes and rivers](../../core/live-link/docs/LEVEL2.md#water). Things float and characters swim
in them by themselves. A script decides how somebody swims:

```lua
function control()
    local x, z = input.value("right"), -input.value("forward")
    local up = entity.velocity.y
    if entity.swimming then
        if input.down("jump") then up = 2.5 elseif input.down("crouch") then up = -2 end
    elseif entity.grounded and input.pressed("jump") then
        up = 5
    end
    entity.velocity = vector.create(x * 5, up, z * 5)
end

function on_event(name, data)
    if name == "water_enter" and data.speed > 3 then
        effects.play("splash", entity.position)
    end
end
```

- `entity.swimming` is true for a character that water carries and that does not stand on anything. Left alone it comes
  up until its head is out. In water everybody is slower across, and is taken along where it flows.
- `entity.submerged` is the part of something that is below the surface, from 0 to 1.
- `water.at(point)` gives the surface above or below a place: `height`, `depth` (from the point up to it), `normal`,
  `flow` in metres per second, and `entity`, which is the water. It is nil where there is none. Waves count.
- The event `water_enter` comes when something that falls or walks gets into water, with `data.water` and how fast it
  was as `data.speed`, also for what is in it from the start. `water_exit` comes when it is out of it. The scripts of
  the water's entity get both too, with `data.other`. On a network they come on the server.

`headless::HeadlessGame` has no water.

## Worlds that are loaded in parts

A large level is not in memory as a whole. Entities far from every player sleep: they are not in the
world, their scripts do not run, and time stands still for them. They come back as they were.

- `entity.valid` is false for something that sleeps, `entity.asleep` is true. `world.find` and
  `world.find_all` see only what is loaded. An entity in a parameter or a variable stays the right one
  and is valid again when it is back.
- An event sent to something that sleeps waits for it, up to 16 for each entity.
- Going to sleep ends the timers and tasks of a script. Its `persist` table and its random numbers are
  kept. When it is back, the body of the script runs again and then `on_return`, if the script has it,
  or else `start`. A `start` that sets up what `persist` keeps should therefore come with an
  `on_return` that does not. `on_destroy` does not run.
- `world.load_around`, `entity:keep_loaded` and layers say what else is loaded, `world.is_loaded`
  whether it is there, and `world.preload` reads the models of something that will be spawned.

## Replays

The same scripts, seed, input values, steps and contacts give the same game with the same build of
the engine. `ScriptRuntime::checksum` shows after every step whether two runs agree. For that:

- `world.time()` counts fixed steps. There is no clock, date or file access.
- `math.random` draws from one stream per entity. `frame_update` has a stream of its own.
- Work limits count steps of the interpreter, not time. Only `max_call_time` looks at the clock. It
  is a last resort, and a replay in which it strikes is not repeatable.
- What `frame_update` moves must not decide what happens in the game, because the number of frames
  differs between computers.
- `pairs` over a table with functions, tables or entities as keys has no fixed order. Text and
  number keys do.

## Limits and errors

| Limit | Games | Tools | Counts |
|---|---|---|---|
| `memory_per_script` | 16 MiB | 96 MiB | all entities with the same script together |
| `work_per_step` | 200,000 | 20,000,000 | calls and loop passes of one entity in a step, and again in a frame; for a tool, all of it |
| `values_at_once` | 65,536 | 1,100,000 | values in the tables that one call hands over |
| `max_call_time` | 2 s | 2 s | one call; of a tool, one stretch without a safepoint to rest at |

The limits of games are `ScriptLimits::default()`, and nothing in a script or a project changes them. Those of tools
are `ScriptLimits::tools()`, which only `run_tool` is given.

A script that fails or goes over a limit is stopped for that entity, even if it catches the error
itself. The game goes on. `take_faults` and the host's log give file, line, message and stack. When
three copies of a script run out of work in one step, all copies stop.

Scripts have no files, network, processes, native modules or compiled code. [What scripts do not
have](#what-scripts-do-not-have) says what to use instead.

## Hot reload

`reload_script` replaces a script or a module. Entities keep `persist` tables, properties and random
streams. Entries that changed their type or are gone are reported. Timers end, and `on_reload` is
the place to start them again. `start` does not run a second time. If the new version does not
compile or does not load for every entity, the old one keeps running.
