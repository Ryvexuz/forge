# Version 2 levels

[world](../src/world/mod.rs) plays the levels that
[LEVEL2.md](../../../../core/live-link/docs/LEVEL2.md) describes, with their own models, sounds and
[scripts](../../../../platform/game-script/README.md). The campaign in
[play.rs](../src/play.rs) does not use it. A `.bslevel` that starts with `BSLEVEL 2` comes here,
older ones go to the campaign.

```text
broadsword-game --level game/levels/gate.bslevel                       play in a window
broadsword-game --level game/levels/gate.bslevel --slot second         continue another saved game
broadsword-game --level game/levels/gate.bslevel --smoke-frames 300    check without a window
broadsword-game --level game/levels/gate.bslevel --export out/game     write a package
broadsword-game --level game/levels/gate.bslevel --language de         play in German
broadsword-game --level game/levels/gate.bslevel --check-words         look for mistakes in texts
broadsword-game --level game/levels/gate.bslevel --host                play and let others join
broadsword-game --level game/levels/gate.bslevel --server              let others join, no window
broadsword-game --level game/levels/gate.bslevel --join <address>      play in the game of another
```

[NETWORK.md](NETWORK.md) explains playing together, [STREAMING.md](STREAMING.md) levels that are
loaded in parts.

[key_and_door](../../../../platform/game-script/examples/key_and_door) is a complete example.

## Folders

Asset paths start at the project folder. That is the one around `levels`, or the level's own folder
if it is not called `levels`. The other version 2 levels in the same folder are the ones that
`game.load_level("name")` can open. A level loads only if every asset is there with the size and hash
that the level lists. After changing files without the level editor, this brings all levels of the
folder up to date:

    broadsword-game --level levels/gate.bslevel --refresh

## Steps and frames

Steps last 1/60 s. In each, input is sampled, physics moves, scripts run, and then a level change is
carried out. A frame can take several steps, or none. It is drawn between the last two steps, and
`frame_update` sees the same places. What `frame_update` moves is for the eye only: colliders stay,
the change comes on top of what the steps do and does not stop it, the other players and saved games do not
get it, and the checksum of the game leaves it out, so the frame rate does not change what happens. A
computer that would need more than eight steps in a frame plays in slow motion instead.

## Bodies

| In the level | In [game-physics](../../../../platform/game-physics/src/lib.rs) |
|---|---|
| `static`, `dynamic MASS`, `sensor` | the same |
| `kinematic` | moves by its velocity, or to where a script or its parent puts it, and pushes others |
| `character MASS` | a capsule that stays upright, climbs steps and rides platforms |

Setting the velocity of a character walks it. The height part counts too: more than before is a jump
or a ladder, while the old value, `entity.velocity.y`, leaves falling to physics. On the ground, 0
does the same. A character that changes its size keeps its feet where they are.
Children go with their parents, except `dynamic` ones, which only start there.

## Animation

`model hero animation "idle"` repeats a clip of the model. That needs no skeleton: whatever nodes the
clips of a glTF file move, such as doors or wheels, move in the game, and so do shapes of faces (morph
targets). `model hero graph moves` follows an animation graph instead: an asset of the kind `animation`, a JSON file with the ending `.bsanim`.
Scripts say what is going on, and the graph decides which clips play and how they go over into each
other.

```json
{ "format": "animation-graph", "version": 1,
  "parameters": [
    { "name": "speed", "type": "float", "smoothing_hz": 4 },
    { "name": "jump", "type": "trigger" } ],
  "clips": [
    { "name": "idle" },
    { "name": "walk", "events": [{ "name": "step", "time": 0.1 }, { "name": "step", "time": 0.46 }] },
    { "name": "run", "events": [{ "name": "step", "time": 0.05 }, { "name": "step", "time": 0.3 }] },
    { "name": "jump", "looping": false } ],
  "blend_spaces": [{ "name": "moves", "axes": ["speed"], "samples": [
    { "clip": "idle", "at": [0] }, { "clip": "walk", "at": [1.5] }, { "clip": "run", "at": [5] } ] }],
  "machines": [{ "name": "body", "entry": "ground",
    "states": [
      { "name": "ground", "blend_space": "moves" }, { "name": "jump", "clip": "jump" } ],
    "transitions": [
      { "from": "ground", "to": "jump", "duration": 0.1,
        "when": [{ "param": "jump", "op": "triggered" }] },
      { "from": "jump", "to": "ground", "exit_time": 0.9, "duration": 0.2 } ] }],
  "layers": [{ "name": "base", "machine": "body" }] }
```

```lua
function control()
    entity:animate("speed", vector.magnitude(entity.velocity))
    if input.pressed("jump") then entity:animate("jump") end     -- no value: a trigger
end
function on_event(name, data)
    if name == "animation" and data.name == "step" and data.weight > 0.5 then audio.play("step") end
end
```

- States hold a clip, a blend space over one or two values, or another machine. Later layers go on
  top of the first, for all joints or by a `mask`. The fields are those of
  [graph_def.rs](../../../../platform/animation-core/src/graph_def.rs).
- Clips are those of the model. `"file": "../moves/run.glb"` takes one from another model, by the
  path from the folder of the graph, and `"clip": "Run_F"` names it if it is called differently
  there. That file has to be an asset of the level too; the editor adds it with the graph. A clip
  for another skeleton is converted when the level loads: joints with the same names, whatever the
  capitals, `_` and a prefix like `mixamorig:`, turn alike, sizes and units may differ, and one
  figure may rest with its arms out and the other with its arms down. `"joints": { "Pelvis": "hips" }`
  at the top of the graph pairs names that differ, theirs first.
- A graph that does not fit a model it is used with is refused when the level loads, also in prefabs.
- `entity:play_animation` plays a clip over the graph, such as a hit. Without `loop` the graph takes
  over again at the end of the clip, otherwise at `entity:stop_animation()`.
- With `"root_motion": { "joint": "hips" }` the figure stays in place, and
  `entity:animation_motion()` says how fast its clips would carry it, for the script to set
  `entity.velocity`. It is one step old.
- A state can find its movement by itself in long recordings, by what fits best to how the figure stands and to where it is
  to go. This is known as motion matching. The clips need no names for what happens in them, only starts, stops, turns and
  walking about at different speeds, with the way that the actor went in the root joint:

  ```json
  "root_motion": { "joint": "hips" },
  "searches": [{ "name": "on foot", "clips": ["take 1", "take 2"], "joints": ["foot_l", "foot_r"],
                 "velocity": ["x", "z"], "turn": "turn" }],
  "machines": [{ "name": "body", "entry": "moves", "states": [{ "name": "moves", "search": "on foot" }] }]
  ```

  Scripts set the numbers `x` and `z`, how fast it is to go in its own space, and `turn`, how many degrees it is to turn
  from where it looks, and move the entity as `entity:animation_motion()` says. `"path"` is how much the way counts against
  the pose (1), `"half_life"` in how many seconds it is half way to a new speed (0.15), `"every"` how often it looks
  (0.1 s), `"blend"` how long the old movement fades (0.25 s), and `"steer"` by how many degrees a second its turns are
  corrected (25). A look through an hour of recordings takes about 0.1 ms, and a step of a figure with 65 joints about 0.03 ms.
  With `"mirrored": true` it looks through each clip with left and right exchanged as well, so half an hour of recordings is
  as good as an hour.
- `"mirror": true` in an entry of `clips` exchanges left and right: `{ "name": "dodge right", "clip": "dodge left", "mirror": true }`.
  It takes no more memory than the clip itself. Joints know their other side by names like `hand_l` and `hand_r`, `Arm.L`,
  `LeftFoot` or `lShin`, and the shapes of a face do too. What other names there are goes into the graph as
  `"sides": { "bone 7": "bone 3" }`. A sword that hangs on the right hand alone stays in the right hand. Events are as the
  entry has them, and those of a search with `mirrored` change sides by the same names: `step_l` is `step_r` then.
- A clip in which somebody climbs a wall fits one height. A graph can name a stretch of it, and a script says where that ends:

  ```json
  "root_motion": { "joint": "hips", "vertical": true },
  "warps": [{ "name": "ledge", "clip": "climb", "from": 0.3, "to": 0.9, "joint": "hand_r" }]
  ```

  ```lua
  entity:warp("ledge", hit.point, 90)  -- the hand is there after 0.9 s, and the figure looks along -x
  entity.velocity = entity:animation_motion()
  ```

  This is known as motion warping. `animation_motion` then leads there: more height comes while the clip rises, more width
  while it goes along, and more turn while it turns. Without `joint` the figure itself arrives, which is where its entity
  is. The place counts once, and a script can say it anew in every step for something that moves. A stretch should end
  before the state fades into another one, and its clip cannot loop.
- Clips with a key in every moment are packed when the model loads, so that the skin is at most a tenth of a millimetre from
  where it was. An hour of recordings of a figure with 65 joints takes 35 MB instead of 277, and is packed in 3 seconds with
  half of the processor. What moves the figure itself, shapes, and clips with keys at uneven times or fewer than 24 stay
  as they are in the file.
- A shape counts as a joint called `shape NAME` that hangs on the joint that holds most of what it
  moves. So a layer with a `mask` for the head has the face too, and one for `shape smile` nothing
  else. Clips for another figure bring along the shapes that both have. `entity:set_shape("smile", 0.8)`
  goes before what clips do, for all parts of the model with that shape, until it is `nil`.
- `"feet": [{ "joint": "foot_l" }, { "joint": "foot_r" }]` puts feet on the ground where it is not
  level: on steps and slopes each goes up or down by up to `"reach"`, 0.4 m unless said otherwise,
  the two joints above it bend, and the hips sink. A figure stands on the lower end of the
  character that it belongs to, or else on its own place. In the air the clips alone count. It changes the
  picture only, not where the figure is.
- `"dangle": [{ "joint": "cape" }, { "joint": "ponytail", "hertz": 2 }]` lets a joint and all that hang on it swing by
  themselves: capes, hair, tails, straps. They lag behind, fly in the wind of the level with its gusts, and slide off the
  limbs of the figure, which are those that it falls with. Somebody who stands still looks as in the file. `"hertz"` is how
  often in a second it would swing back to where the clip has it (1, and 0 is as loose as a rope), `"damping"` how
  quickly that calms down (0.2), `"gravity"` how much it feels its weight (1), `"air"` how much the air takes it along
  (1), and `"radius"` how thick it is in metres (0.02). This too is only in the picture: things fastened to such a joint
  are drawn with it, and in the game they are where the clip has it. 20 such joints cost about 0.02 ms per figure.
- Studio edits these files: open one from Project Files, or press Make Graph… in the properties of an
  object with an animated model. States and transitions are drawn, a figure follows the graph while
  it changes, and `"at": [x, y]` in a state is where it is drawn.
- Graphs move in steps, and pictures lie between two of them. Events come to `on_event` in the next
  step.
- `entity:go_limp()` lets a figure fall. Its limbs are made when the model loads: joints that hold
  hardly any skin, such as fingers, belong to the limb above them. Up to 24 limbs are bodies with joints between
  them; the pose follows the limbs, and joints without one keep the angle they had. A body that lies still
  sleeps and costs next to nothing. Characters walk through bodies, and everything else hits them.
  Bodies stay as they lie in saved games and in parts of the level that sleep.
- With `stiff` its joints get muscles: springs toward the pose that the figure would be in, as strong as limbs of that
  size and weight need, some 100 newton metres in a knee of 70 kg. With `protect` a ray from the chest looks 0.6 seconds ahead
  along the fall, and arms and head aim for what it finds instead of the pose. In 24 falls of a Foundry worker, to eight
  sides and with 80 to 220 newton seconds, a hand was always down first, and the hardest knock on the head was 37 to
  49 % less on average. With `balance`
  [a pushed character](../../../../platform/game-script/README.md#keeping-the-balance) is a pendulum on its feet, which tells where
  a foot has to go for it to stop (the capture point), and legs are bent to get there. Physics still moves the character.
  With several players the server decides who falls, and each computer works out the steps by itself from where the
  character is. Somebody who stumbles when a game is saved goes on with that. `entity:flinch()` alone needs no bodies. Every limb
  has a spring about its joint, on top of the clips and graphs. A blow is over in about a second.
- [Heads look at things and hands hold on to them](../../../../platform/game-script/README.md#looking-aiming-and-holding-on)
  on top of all that. In each step a figure looks where its targets are after everything has moved, first for what aims,
  then for hands. A hand is put in place after feet and hips are, so it stays on a rail while its owner climbs a stair.
- [Swords, riders and crates](../../../../platform/game-script/README.md#carrying-things) go along with a joint or
  with a whole entity. After each step they are where the pose has the joint, and in each picture exactly where
  the figure is drawn. What is carried is so in saved games and in parts of the level that sleep, and is loaded where
  its carrier is. Clips go on in steps like graphs do, so a joint is in the same place at any frame rate.
- With several players each computer plays the graphs by itself, from the values the server sends.
  Events therefore happen on every computer, and a sound that one starts is heard there only.

## Cutscenes

[Scripts](../../../../platform/game-script/README.md#cutscenes) and the level say who plays in a
[sequence](../../../../platform/sequence/docs/SEQUENCES.md) and when.

- It goes on by a step before physics. What it moves is a body that nothing pushes, so a lift in a cutscene carries what
  stands on it, and a figure that is led pushes crates.
- The picture is from the camera that it cuts to. Between two steps the view is where the time of the picture is, and
  never halfway of a cut or of a place that jumps. Parts of the level around that camera are loaded.
- `fade` and `bars` are behind the menus and displays of scripts, and `lines` in front of them.
- A sound begins at its `start`. When a cutscene begins or jumps into the middle of one, what is left of it is heard,
  in the same round if it is an event that loops. While it stands still or goes backwards nothing is heard, and then it
  goes on where the cutscene is. At another speed sounds are faster and higher or slower and lower, as on a tape, so
  that words stay with the lips. Unity's Timeline does the same with the speed of a clip. In Unreal's Sequencer the play
  rate leaves sound waves as fast as they are, and they come out of step.
- A clip takes over from the graph or the clip of a figure by its weight. It can be from another model whose joints have
  the same names.
- What it can change of a role is listed with the [sequences](../../../../platform/sequence/docs/SEQUENCES.md#values).
  Everything that it changed goes back at its end, unless it `stay`s.
- What does not fit, such as a clip that a figure does not have, is said once in the log, and the rest plays.
- A role that nobody plays and that has no `spawn` is left out, with its sounds.

## Paths

What the lines of a [path](../../../../core/live-link/docs/LEVEL2.md#paths) say is made when a level is loaded.

- The ground gets its shape and layers from the roads first. Everything after that, such as colliders,
  navigation and pictures, only knows this ground. The one in the file stays as it is. A small ground gets
  a finer grid if its points are too far apart for the roads. A large one is changed tile by tile when it is read.
- A road is in pieces of up to 32 m. Each is an entity with a model that no file has, and a collider of the
  same shape. What stands along a path is an entity for each, and bent models are put together up to 32 m.
  In a world that is loaded in parts they come and go like everything else, and are part of what is drawn far away.
- Their ids are from 2,147,483,648 on, and depend only on the path they belong to, the line and the number. So
  saved games and other players find them again after somebody has changed another path.
- A prefab with a path gets a second version with the road and the row as parts of its own, up to 1,000 in all.
  `world.spawn` takes that one. In the level itself, a road moves after its path at the end of a step, if it may.
- `rides` goes on by a step before physics, after cutscenes. The server decides where everybody is.

## Water

- Before `control`, water goes where its entities are and characters learn how deep they are in it. Before physics,
  everything that falls is lifted and slowed down by it. A computer that plays steps again does the same with the
  time of each step, so that its player swims as on the server.
- The surface is worked out from the time of the level alone (`live_link::water`). Something wider than a metre lies on
  the plane that fits nine places around it best.
- At rest in still water things sleep. Waves keep what floats on them awake, but not what lies on the ground below.

## Walking

A level with a `navigation` line has surfaces for its walkers to walk on; the lines are in
[LEVEL2](../../../../core/live-link/docs/LEVEL2.md#navigation), what scripts say in the
[game-script README](../../../../platform/game-script/README.md#walking). A level without the line
builds nothing and pays nothing.

- Ground is the terrain and every static collider, and a kinematic one once it has stood still for
  10 steps, so a door that has opened is a way through. Dynamic things, characters and kinematic
  things that move are walked around, as discs.
- A whole level is built when it is entered, a level in parts where something is loaded: one square
  of terrain and, in a played game, up to 32 tiles of each size at a time on all
  threads (8 where the game waits for them). A played game cuts and builds beside the step
  and takes what is done; otherwise the game waits, so that the same input gives the same game. The
  editor's Play is a played game. A
  walker that is sent beyond what is loaded goes to the nearest loaded place on the way, and on from
  there. On large ground it knows the way further than that, see below.
- A surface is built once. Its tiles are kept with the compressed pictures of the project, in
  `.broadsword/pictures`, each named after all that it is made from, so that the next start reads them
  and a changed wall, walker or setting builds the tiles it touches anew. What only happens in play,
  such as where something has been pushed, is looked up there but not written down.
- [Large ground](STREAMING.md) has surfaces where physics has it: around players and around
  everything that stands on it, walkers included, also where nobody looks. A tile is cut into 16
  pieces beside the step, and two of them go into the surfaces per step.
- **Long ways over large ground** are planned on a rough map of all of it, so that a walker goes
  around a lake, a trench or a wall that reaches past what is loaded. The map is made of squares of at
  most 128 m, each surveyed when a search first comes to it, from the ground, its holes, what grows on
  it, the water, static colliders and kinematic ones at rest, by the rules of the surfaces but with
  columns twice as wide. The walker goes along the map as far as its surfaces are loaded, and looks
  again in every square it comes to, so nothing of a route is in a save or sent to others. Surveys are
  kept in memory until something in their square changes. In a played game searches run beside the
  step, and the walker heads straight on until the first answer is there.
  - A gap that is hardly wider than a walker may be shut on the map, which looks at the ground half as
    finely as the surfaces do. A walker then takes another way if there is one.
  - Nav links are on the map. Where one ends on ground that the map does not know, as in a part that is
    not loaded, no walker that could take it is told that there is no way.
  - A search looks at 1,024 squares at most. The walker goes to the best place it found and looks on
    from there, and is told that there is no way when that leads no closer.
- A step spends a fixed amount of work on path searches. Walkers that are all sent at once get their
  ways over the next steps, the longest waiting first, and stand until then. The ways that scripts
  wait for with `nav.path_async` have as much again.
- A walker that cannot get where it is sent goes as close as it can and stands there. While its goal
  moves about out of reach, it only moves on once that brings it half a metre closer.
- Walking runs after the graphs and before `fixed_update`, so what a script says in a step wins.
  Walkers turn where they go, unless their script has turned them, and set the number `speed` of
  their graph if it has one.
- Only the server thinks, or a local-only entity's own computer. Others see the walking as they see
  everything the server moves. Where a walker was going stays with it while its part of the world
  sleeps and in saved games.
- A character walks on the physics of the level. A kinematic walker is moved at the height of the
  surface, which follows the ground to about 10 cm.
- Nothing walks inside a box, ball or capsule. A model collider counts by its faces only, so a
  hollow house has floors, and a closed rock that is high enough has unreachable ground inside.
- The level editor shows the surfaces over its 3D view (View, Navigation), built by `NavPreview`
  beside the window: everything that is in the level from the start, also for a level in parts.
  Large ground is shown within about 100 m of what the camera looks at.
  `World::navigation_drawing` gives the surfaces, links and ways of a running game.
- Platforms that move carry no walkers, and there is no flying or swimming.

## Characters that decide

`mind` and `senses` make an entity think for itself. [MINDS.md](../../../../platform/minds/docs/MINDS.md)
has the trees and [LEVEL2.md](../../../../core/live-link/docs/LEVEL2.md) the lines.

- After the walls and before the walkers of a step, every character looks around, ten times a second and
  not all in the same step, and goes through its tree.
- What it knows are its properties. The senses set `target` (the entity it minds most), `target_seen`
  while that is in sight, `target_at` (where it was seen last) and `heard_at` (where the last noise was).
  A property that changes is looked at in the same step.
- Eyes are near the top of the collider. Somebody is in sight if a ray reaches their middle or their eyes,
  and what somebody carries or wears hides nothing.
- `go` needs a `walker` and `navigation`, `play` a figure, `task` a script with that function. What a mind
  asks for and cannot have is logged once for each character.
- While a figure lies limp or a cutscene leads it, its mind is stopped, and begins anew afterwards.
- The server thinks for what everybody sees. Guests get the walks, animations and declared properties.
- Saved games keep what is known. The tree begins from its root, and the senses look around again.
- In Studio a double click on a `.bsmind` file opens its tree beside the level, with minds to start from.
  Objects get minds and senses in the inspector. While the level plays, the tree shows what one of the
  characters is at, with what they know beside it. `World::watch_mind` gives the same to other tools.
- [night_watch](../examples/night_watch/README.md) is a small game with three of them.

## Input

`input.toml` beside the levels names the actions of a game and their controls. The top of
[input.rs](../src/world/input.rs) describes the form. Without the file these defaults hold:
`move_x`, `move_z`, `look_x`, `look_y`, `jump`, `run`, `use`, `fire`, `aim`, `pause`, `menu_up`,
`menu_down`, `menu_left`, `menu_right`, `menu_accept`, `menu_back` and `quit`. A player's own `input.toml` in the folder of the saved games
goes before the one of the game.

| Control | Names |
|---|---|
| Keys | `a` to `z`, `0` to `9`, `f1` to `f12`, `space`, `enter`, `escape`, `tab`, `backspace`, `delete`, `shift`, `ctrl`, `alt`, `left`, `right`, `up`, `down`, `home`, `end`, `page_up`, `page_down`, `minus`, `equals`, `left_bracket`, `right_bracket`, `keypad_plus`, `keypad_minus`, and only on Windows `comma` and `period` |
| Mouse | `mouse:left`, `mouse:right`, `mouse:middle`, and as movement `mouse:x`, `mouse:y`, `mouse:wheel` |
| Gamepad buttons | `pad:south` (the lower one of the four on the right), `pad:east`, `pad:west`, `pad:north`, `pad:left_shoulder`, `pad:right_shoulder`, `pad:left_stick`, `pad:right_stick`, `pad:dpad_up`, `pad:dpad_down`, `pad:dpad_left`, `pad:dpad_right`, `pad:start`, `pad:back`, `pad:guide` |
| Gamepad sticks and triggers | `pad:left_x`, `pad:left_y`, `pad:right_x`, `pad:right_y` from -1 to 1, where 1 is right and down, `pad:left_trigger`, `pad:right_trigger` from 0 to 1 |

A `-` before the name turns a control around: `move_x = ["d", "-a", "pad:left_x"]`. Rehearsals use the same names.

`input.hold_mouse(true)` hides the mouse and keeps it in the window, so that `look_x` and `look_y` never
stop at the edge of the screen. Menus and modal screens have it for as long as they are open. In
Studio, Escape gives it back until the next click into the game.

`frame_update` sees all input since the last frame, and none twice.

`input.controls("use")` gives the names of what drives an action on the device that was used last, for
hints on the screen. The controls above are places, which are the same on every gamepad. The names are those
of the gamepad that was used last:

| Control | Xbox | PlayStation | Nintendo | Any other |
|---|---|---|---|---|
| `pad:south` | A | Cross | B | Bottom button |
| `pad:east` | B | Circle | A | Right button |
| `pad:west` | X | Square | Y | Left button |
| `pad:north` | Y | Triangle | X | Top button |
| `pad:left_shoulder`, `pad:right_shoulder` | LB, RB | L1, R1 | L, R | Left shoulder, Right shoulder |
| `pad:left_trigger`, `pad:right_trigger` | LT, RT | L2, R2 | ZL, ZR | Left trigger, Right trigger |
| `pad:left_stick`, `pad:right_stick` | LS, RS | L3, R3 | Left stick button, Right stick button | the same |
| `pad:back` | View (360: Back) | Create (4: Share, 3: Select) | - | Select |
| `pad:start` | Menu (360: Start) | Options (3: Start) | + | Start |

So "accept" is A on an Xbox gamepad and B on a Nintendo one, at the same place. A game that wants A to
accept on both needs a map of its own for one of them. A GameCube controller and that of a Steam Deck have
their own names too. When the last gamepad is taken away, hints go back to the keyboard.

Which gamepad it is comes from SDL, by the numbers of its maker. This was tried with gamepads that SDL
makes up and with made-up events, not with real ones in the hand. Windows has no gamepads yet, and neither
has a game that is played inside Studio.

`quit` ends the program, unless a script has `on_quit`: then the game decides what Escape does. Closing the
window always ends it. A computer that is still joining, or whose game with others is over, has no scripts to
ask, so there it ends the program too.

## Time

`game.pause()` and `game.set_speed()` are for a player who is alone, also one who hosts and waits for others;
the [game-script README](../../../../platform/game-script/README.md#time-the-program-and-the-picture) has the
whole list of what waits in a pause and what goes on.

- Time that is slower or faster changes how many steps a frame takes, not how long a step is. A slow game
  is therefore as exact as a usual one, and pictures lie between two steps as always.
- Menus go at real time whatever the game does. Input that comes between two slow steps is for the next one.
  Input that comes in a pause is only for menus and `frame_update`.
- A new level, and somebody who joins, end both.

## Menus and displays

`ui.show` puts screens of scripts over the picture; [SCREENS.md](../../../../platform/game-ui/docs/SCREENS.md)
says how. `ui.text` and `ui.menu` are short ways to a line of text and a plain list. Pictures are textures
of the level and fonts are `font` assets. [Overlay](../src/world/overlay.rs) draws all of it.

## Languages

Texts are in `words/<language>.bswords` below the project folder, and files of a language in
`words/<language>/`; [WORDS.md](../../../../platform/words/docs/WORDS.md) describes both.
[languages.rs](../src/world/languages.rs) reads them when the project opens and changes them while the
game runs. Levels do not list them, so players of one game can have different languages.

## Saved games

`save.set` writes `saves/<slot>.bssave` in `broadsword-games/<game>` below `~/.local/share` or
`%APPDATA%`, at most once per second, before a level change and at the end. A new file replaces the
old one in one go. A damaged file, or one from another version, is refused with its path and left as
it is.

A level with `remember` goes on where it was: what moves, the sun and the sky of `world.daylight`, colours on their way to other ones, marks and
how far they have faded, animation graphs with the states that they are in and the marks that their clips
end at, how far a clip has come, blows that somebody has not got over and those who are about to lose
their balance. States that were fading into each other are over that at once. A saved game does not have
sounds, particles, tracks, what `world.picture` changed, the way grass was trodden, or hair and cloth, which begin at rest.
Waves begin anew with the time of the level.

## Drawing and sound

`Game::picture` lists what a frame shows and `Game::take_sounds` what starts, moves and stops, as
plain data. [Show](../src/world/show.rs) hands the picture to `gpu::scene`,
[Speaker](../src/world/speaker.rs) the sounds to `game-audio`. Directional lights besides the sun are
not drawn yet, with one warning per level. Nothing is drawn without
a GPU.

Scripts change lights, tints, glows, effects and whether something is seen with `entity:set_light` and the
others that the [game-script README](../../../../platform/game-script/README.md) lists. They travel and are
saved like the values of animation graphs, so whoever joins later sees them, and so does whoever
comes back to a part of the world. An entity that is not seen hides what hangs on it, still collides, and is
heard. A tag that a script gives or takes away goes the same way.

Tint and glow are of the whole model or of one material by its name in the glTF file. The material has
both: the tints are multiplied and the glows added. A colour with `seconds` is sent once, with where it
comes from and the step in which it began, and each computer works out the rest. A saved game goes on
with that.

A glow is light in the unit of the sky and the lamps. The exposure does not follow the hour, so a glow
that is loud at night is hardly seen by day, but too much of it turns pale at any hour. These
strengths are for the brightest channel, with the other two for the hue, such as
`vector.create(1, 0.15, 0.02) * strength` for hot iron. They were read from pictures of a painted
barrel under four skies:

| Time | A hint | Clearly hot, with its own hue | Pale, the surface drowns |
|---|---|---|---|
| Night | 0.05 | 0.2 to 0.6 | from 1.2 |
| Dusk | 0.15 | 0.5 to 1 | from 2 |
| Overcast day, noon | 0.2 | 0.6 to 1.2 | from 2 |

A halo around the thing begins at about 3. On dark things less is enough, bright ones need more.

## Sound banks, music, reverb zones and occlusion

Sounds are WAV, FLAC, Ogg Vorbis, Ogg Opus or MP3 files with up to eight channels. The program
decodes them itself, so nothing has to be installed on the player's computer. Loops have no gap in
any of them; an MP3 needs the tag that LAME writes for that. For music and long ambience, Vorbis and
Opus take about a fourteenth of the room of a WAV file.

A level can list JSON sound banks (`asset main sound-bank "audio/main.bsbank"`).
[SOUND_BANKS.md](SOUND_BANKS.md) describes the format and has an example. Every sound file
referenced by a bank (in events, containers, music layers, stingers or bridges) must also be a
`sound` asset of the level; missing or mismatched files are refused when the level loads. A bank
names a sound by its asset name, its path in the project or its path from the folder of the bank.

Studio makes and edits banks ([sound-screen](../../sound-screen/src/lib.rs)): *Create, Sound Bank…*
in the level editor, or a double click on the file. Events, music and mixer states can be heard while
they are changed. The level gets the sound files that a bank needs when the bank is given to an
object, and later ones when the level is saved or played.

- **Level components:** `sound ASSET ...` plays a plain sound asset; `sound BANK event "name" ...`
  (or `sound event_name ...` when the level has a sound bank) plays an event from a bank.
  `reverb sphere R ...` or `reverb box X Y Z ...` defines an environmental reverb room picked up by
  the listener.
- **Scripts:** `audio.play` and `audio.post` accept either a sound asset or a bank event name,
  optionally at a point (`at = vec`) or following an entity (`on = entity`), with initial `params`
  and `state`. `audio.set_param` and `audio.set_state` drive parameter curves and switch containers;
  `audio.stop(handle, fade)` stops with a fade in seconds; `audio.music`, `audio.stinger` and
  `audio.stop_music` control interactive music; `audio.bus` and `audio.snapshot` adjust mixer buses.
- **Occlusion:** `Speaker` casts physics rays from the listener to every 3D voice (skipping sensors
  and the voice's own entity) and applies smooth attenuation and low-pass filtering when solid
  geometry blocks line of sight.
- **Replays and multiplayer:** Random containers draw from deterministic seeds derived from the game
  seed (never the clock). Events started on the server reach every player with the same seed; a
  steering player hears theirs immediately and not twice. Music is per computer unless the server
  passes `everyone = true`. Late joiners receive ongoing loops (including looping bank events) and
  server-wide music.

## Particle effects

`effect fire` in an entity lets particles of an [effect file](../../../../platform/vfx/docs/EFFECTS.md)
come from it from the start. Its up axis is the way they fly. Scripts start and stop others with
`effects.play` and `effects.stop`. When the entity is gone, no new ones appear, and those that are out
there live on. `entity:set_effect` changes the entity's own effect and `effects.change` one that a script
started. They move in fixed steps with the level's gravity and `wind`, and hit bodies if the
effect says so. The pictures of an effect have to be assets of the level too; the editor adds them.

Studio makes and edits effects ([effect-screen](../../effect-screen/src/lib.rs)): *Create, Particle
Effect…* in the level editor, or a double click on the file. New emitters can come from ready-made
effects. The effect goes on in its panel while it is changed, standing still or moving, in wind and at
day or night. An effect file dragged into the level becomes an object, and *Effect* in the properties
of an object gives it one. In the 3D view of the level, effects go on as they do in the game, with its
wind and gravity, and hit its physics shapes. *View, Moving Effects* (V) lets their time stand still.

Effects decide nothing. Every computer moves its own particles, a dedicated server has none, and
whoever joins later sees those that go on.


## Decals

A decal is a mark that lies on whatever is there: a bullet hole, a burn, a poster, a puddle, the track of
a tyre. Its file ([format](../../../../platform/decals/docs/DECALS.md)) says which pictures it has, how
large it is, what takes it and how long it stays. The level puts one up with `decal` on an entity, which
points down at first; turned by 90 degrees about X it hangs on a wall.

Scripts leave marks with `decals.place`. A mark that says what it is `on` goes along with that and is
gone when that is destroyed. Its place is kept in the space of the entity, so it stays where it was made
when a crate falls over. Of every kind there are as many as its file allows, then the oldest makes room.

As with effects, a mark that server code makes shows for everybody, also for those who come later and
for things that come back into sight. Whoever steers sees a mark from `control` at once. Tracks belong
to one computer: scripts draw them in `frame_update` from what `entity:wheels()` or the feet of a figure
say. Marks are in saved games of a level with `remember`, tracks are not.

## Menus and displays

Studio makes and edits them ([menu-screen](../../menu-screen/src/lib.rs)): *Create, Menu or Display…* in
the level editor, or a double click on a `.bsui` file. A script opens one with `ui.open`;
[SCREENS.md](../../../../platform/game-ui/docs/SCREENS.md) has the rest.

## Materials of nodes

A `.bsmat` file ([format](../../../../platform/materials/docs/MATERIALS.md)) says what a surface looks like as nodes with
wires between them. The level puts one on a model, or in place of the material of a name:
`model crate material rusty on "Lid"`. What it is an instance of and its pictures are assets of the level as well.

Scripts put another one on with `entity:set_material`, and `entity:set_material_value("rust", 0.8, { seconds = 2 })` changes
a parameter for this thing alone. All players see that, and saved games keep it. A cutscene has the parameters as values
such as `material.rust`. A thing that needs its own numbers is drawn by itself, and those with the same ones together.

Its shaders are made on other threads. Until they are there the thing looks as it would without the material, and a
mistake is said once with the name of its node. While the game runs in Studio, what is changed in the panel of a material
shows at once, before it is saved.

## Files for scripts

A script can use only files that the level lists. Those that an object names are listed by themselves.
For menus, sounds, effects and others that only scripts name there is *Files for Scripts* in the
properties of the level (nothing selected). *Add* takes a file with everything it needs, and the text
beside it is the name that scripts use. Removing it also removes the parts that nothing else needs.

## Rehearsals

    broadsword-game --level levels/gate.bslevel --rehearse rehearsals/win.txt

plays a level by a list of instructions, without a window and as fast as the computer can. It is for
testing a game after every change, and for whoever cannot sit in front of it: a program, or a build
server. A script error or an expectation that is not met ends it with the line, the step and the
reason. The last line that it prints has a checksum of the world; the same rehearsal gives the same.
Nothing is saved. The example game has [four](../../../../platform/game-script/examples/key_and_door/rehearsals):
one that wins, one that loses and tries again, one for two players over a bad line, and one in German.

There is one instruction on a line. Quotes hold names with spaces together, and `#` begins a remark. A
step is 1/60 s.

| Instruction | What it does |
|---|---|
| `wait 60` | Plays 60 steps, which also pass in a pause of the game |
| `until 600 CHECK` | Plays until the check is true, for 600 steps at most. If the game is lost meanwhile, it gives up 300 steps later |
| `repeat 3000 until CHECK` … `end` | Does the lines between them over and over, for 3000 steps at most. See below |
| `expect CHECK` | Ends the rehearsal unless the check is true |
| `tap space` | Presses a control for a step |
| `hold w`, `hold pad:left_x -0.5`, `let go w` | Holds a control until it is let go. Between two uses of the same control at least one step passes |
| `go Player 3 -4` | Walks an entity to x and z with the left stick, straight ahead. `by camera` after it is for games in which the stick goes the way that the camera looks |
| `aim 3 1 -4`, `aim Guard`, `aim Guard 1.5` | Turns the camera with the mouse towards a place, an entity, or so many metres above one |
| `gamepad playstation` | Takes the gamepad away and connects another one, for the names of buttons: `xbox`, `xbox360`, `playstation`, `playstation4`, `playstation3`, `nintendo`, `gamecube`, `other`, or `none`. What was held on the old one is let go. Without it there is one like an Xbox gamepad |
| `look 40 -5` | Moves the mouse by pixels while the window holds it |
| `press "Try again"` | Clicks on the part of a menu that has this text or key, and waits up to 60 steps for it to appear |
| `point 640 360`, `click 640 360` | The mouse at a pixel |
| `type "Ada"` | Letters, for the text fields of menus |
| `size 1280 720` | The size of the window, for pictures and menus. 1280 × 720 unless given. Takes a step |
| `listen` | Forgets all sounds until now, for `heard` |
| `language de` | What the player reads from now on. It is the source of the texts unless given. Takes a step |
| `note Rules scrap` | Remembers what a property is now, for checks such as `Rules scrap = noted - 10` |
| `quality low` | The quality of the picture from now on: `low`, `medium`, `high` or `best`. `quality high without bloom occlusion` leaves out parts, to see what they cost: `soft-shadows`, `occlusion`, `bloom`, `lamp-shadows`, `sharp-lamps`, `simpler-models`, `bounce`, `mirrors`, `outlooks`, `mist`, `depth`, `hiding`, `focus`, `shutter`, and `large-pictures` for those of what is loaded from then on with more than 1024 pixels on a side |
| `smoothing samples` | How edges get smooth from now on: `temporal` or `samples`. `smoothing normal` is what the quality says |
| `pictures fitted` | Pictures of models only have the sizes that can be seen, as in a window, and take as little memory. `pictures whole`, as at first, keeps all sizes. Comes before the first picture |
| `gpu-time 8` | Pictures get fewer pixels when the GPU takes longer than this many milliseconds, as in a window. `gpu-time unlimited` ends that. `measure` says how many pixels are left |
| `picture gate.png` | Saves what the player would see, relative to the folder that the program was started in. Needs a GPU |
| `picture gate.png after 30` | Plays 30 steps with a picture of each, as in a window, and saves the last. With `temporal` smoothing they add up, while a plain `picture` stands alone |
| `picture gate.png navigation` | The same with the walking surface drawn over it, its links and the ways of the walkers, as the editor shows them. The name of a navigation size may follow |
| `show Player` | Prints where an entity is, and its properties. If there are several of that name, all of them |
| `measure 600` | Plays 600 steps and prints what one costs: the parts of the engine, the hooks of each script, and what the longest steps spent their time on |
| `measure 300 drawn` | Draws a picture after each step, too, and prints what the GPU takes for it and the processor to prepare it, without menus |
| `measure 100 still` | Draws the same moment again and again, to compare one quality or place with another |

A game that is changed a little takes a little longer or shorter, and then a fixed list of instructions
meets it at the wrong moment. `repeat` does not mind:

```text
# Walks around the furnace and shoots until no machine is left.
hold mouse:left
repeat 3000 until Rules left = 0
    go me 7.6 4.5 by camera
    go me 7.6 -4.5 by camera
    go me -7.4 -4.5 by camera
    go me -7.4 4.5 by camera
end
let go mouse:left
```

It looks at the check after every step and stops at once when it is true, also in the middle of a `go`
or `wait`, and before the first round. What `hold` holds stays held. If the check does not come true in
time, or the game is lost for 300 steps, the rehearsal ends there. Blocks can be in each other. Players
cannot come or go in one, and `measure` cannot be in one.

Controls have the [names that `input.toml` uses](#input). `me` as the name of an entity is the one that belongs to
the player. If several have the same name, `Crate` is the oldest of them and `Crate#2` the second oldest.

| Check | True when |
|---|---|
| `won`, `lost`, `playing` | That is how the game stands |
| `quit` | The program would end now. The rehearsal goes on |
| `level vault` | That level is being played |
| `there "Red key"`, `gone "Red key"` | There is an entity of that name, or none |
| `heard door_open` | That sound, event or music began since the last check for it, or since `listen`, and its files can be decoded and are not silent |
| `open pause`, `closed pause` | A menu or display of that name is open, or not |
| `reads locked` | The word is somewhere on the screen |
| `Player health > 20` | A property of an entity compares like that: `=`, `!=`, `>` or `<`. `x`, `y`, `z`, `speed` and `broken` (from 0 to 1) work for every entity. After `note`, `noted`, `noted + 5` and `noted - 5` are what it was then |
| `won or lost`, `gone Door or Door open = true` | One of several is true |

A rehearsal can have several players, each with a computer, a screen and a line of their own. All of it
is in memory and in step, so it is fast and the same every time.

| Instruction | What it does |
|---|---|
| `join Bo` | Somebody joins, which takes some steps |
| `Bo: go me 0 -2` | Bo does it, at Bo's computer. `picture`, `press`, `expect` and all others work there too |
| `leave Bo` | Bo leaves the game |
| `network delay=100,jitter=20,loss=5` | How bad the line is from now on, in milliseconds and percent |
| `serve` | As the first instruction: nobody plays at the computer that decides |
| `computer Bo` | Bo starts the game at another computer, alone. See below |

Lines without a name are for the first computer, which decides what happens.

`computer` is for games whose menus [host and join](../../../../platform/game-script/README.md#hosting-and-joining).
With it in a rehearsal, the first computer starts alone as well, and whoever wants company has to ask for
it in a menu. The first computer has the address `10.0.0.1`, the next ones `10.0.0.2` and so on, in the
order in which they come. A rehearsal without `join`, `serve` and `computer` has no others, and `net.host`
and `net.join` say so.

## What a game costs

    broadsword-game --level levels/gate.bslevel --stats

shows in a corner of the window how many pictures a second there are, what the GPU takes for one, and
what a step costs, with the most expensive parts and script hooks. A step has 16.7 ms, minus what
drawing needs. `measure` in a rehearsal prints all of it:

```text
600 steps: median 0.37 ms, 95 % below 0.48 ms, longest 0.75 ms
   0.140 ms  scripts
   0.109 ms  physics
   0.055 ms  scripts/guard.luau fixed_update, 1.0 calls
the longest steps:
  step 412: 0.75 ms = physics 0.31, scripts 0.24, navigation: ways and steering 0.12
```

The first lines are parts of the engine and add up to the step. Those with the name of a script belong to
`scripts`, except `frame_update`, which runs between the steps. The longest steps are numbered from
the first step that was measured; parts under 0.05 ms are left out of them. What the engine does when a script asks for
it, such as a ray, counts as time of the script. In a window the scene gets fewer pixels when the GPU takes
longer than the [player allows](#quality-of-the-picture).

Where the time of a single frame goes, on all threads and on the GPU, [Tracy shows](../../../../core/profiler/docs/PROFILING.md)
while the game runs.

## Quality of the picture

A player decides how good the picture is and how long the graphics card may take for it. The settings menu
of a game sets both, and so does the command line:

| Script | Command line | |
|---|---|---|
| `game.set_quality("medium")` | `--quality medium` | `low`, `medium`, `high` or `best`. `high` at first |
| `game.set_smoothing("samples")` | `--smoothing samples` | `temporal` or `samples`, see [below](#smooth-edges). At first, and after `nil`, the quality says it |
| `game.set_blur("motion", false)` | `--motion-blur off` | Whether what moves is blurred, where the level or a script asks for it. After `nil`, the quality says it |
| `game.set_blur("focus", false)` | `--focus-blur off` | The same for what a camera is not focused at |
| `game.set_gpu_time(12)` | `--gpu-time 12` | Milliseconds from 1 to 1000. 8 at first, which is half of the time at 60 Hz |
| `game.set_gpu_time(nil)` | `--gpu-time unlimited` | Every picture has all its pixels |

When a picture takes longer than that, the scene is drawn with fewer pixels and made larger. Menus always
have all of them.

| | low | medium | high | best |
|---|---|---|---|---|
| Shadows of the sun, texels along a side | 1024 | 1536 | 2048 | 2048 |
| They get softer with distance | – | – | yes | yes |
| Less light in corners and gaps | – | yes | yes | yes |
| Bright things shine over their edges | – | yes | yes | yes |
| Shadow maps of lamps, texels along a side | 256 | 512 | 1024 | 1024 |
| How many of those are drawn again in a picture | 2 | 6 | 24 | all |
| Blades of grass that are drawn; models of plants get simpler that much nearer | 40 % | 70 % | all | all |
| How far [simpler versions](../../../../platform/gpu/README.md#simpler-versions-of-models) of models may stray, in pixels | 2.5 | 1.5 | 1 | 0.5 |
| Longest side of a [picture](../../../../platform/gpu/README.md#ktx2-files) that is loaded from then on | 1024 | 2048 | any | any |
| What moves, and what a camera is not focused at, is blurred if a level asks for it | – | yes | yes | yes |
| A wave of Foundry on a Radeon 740M | 10.5 ms | 12.7 ms | 14.0 ms | 14.1 ms |

That is the busiest moment of [Foundry](../examples/foundry) with 1920 × 1080 pixels and no limit. At `high`,
the soft shadows take 0.6 ms of it, less light in corners 1.1 ms and shining edges 0.5 ms. A lamp only costs
more when it casts shadows, and none does there. With a limit it ends like this:

| | Pixels | The GPU took |
|---|---|---|
| `high`, 8 ms | 1152 × 648 | 7.5 ms |
| `low`, 8 ms | 1306 × 734 | 6.4 ms |
| `high`, 12 ms | 1478 × 832 | 9.5 ms |

Where the time goes at three places in that wave and in a level with almost nothing in it, in milliseconds at
`high`:

| | Front | Side | Back | Empty |
|---|---|---|---|---|
| Shadows of the sun, middle distance | 1.0 | 1.2 | 1.1 | 0.2 |
| Shadows of the sun, near | 1.2 | 1.3 | 1.3 | 0.2 |
| Depth | 1.2 | 1.0 | 1.5 | 0.0 |
| Less light in corners and gaps | 0.9 | 0.9 | 0.9 | 0.3 |
| Solid surfaces with their light | 6.5 | 4.8 | 6.1 | 0.4 |
| Particles and glass | 0.3 | 0.3 | 1.0 | – |
| From samples to pixels | 0.7 | 0.7 | 0.7 | 0.5 |
| Shining edges | 0.5 | 0.5 | 0.6 | 0.5 |
| Tone and what lies on top | 0.7 | 0.7 | 0.7 | 0.6 |
| All of it | 13.4 | 11.7 | 14.4 | 2.8 |

### Smooth edges

- `temporal` takes one sample for each pixel, in another place for each picture, and lets pictures add up. Leaves,
  needles, railings and wires get smooth without dots, and when the scene has fewer pixels than the window, it brings
  back detail that is otherwise lost. `high` and `best` start with it.
- `samples` takes four samples of the edges, and every picture stands alone. It is a little sharper while the camera
  moves, but far leaves show dots before the sky, and scenes full of leaves take the card a third longer. `low` and
  `medium` start with it.

[How it works, what it costs and how both compare](../../../../platform/gpu/README.md#smooth-edges-and-pictures-made-larger).
A game has nothing to do for it. A plain `picture` of a rehearsal has four samples, or after
`pictures fitted` what has added up over sixteen pictures of the same moment.

To measure a game of your own, use `measure` with `quality` and `gpu-time` in a [rehearsal](#rehearsals). A
graphics card lowers its clock when it has little to do, and then the same work takes about twice as long, so
only compare numbers from the same kind of run.

## Packages

A package has the levels, exactly the assets they list, the languages with their files, `input.toml`,
`network.toml` if the game has one, the program, SDL3, the licence notices and a launcher. In
`packed/` are the pictures as graphics cards keep them (BC7, BC5 and BC4), the light of sky
pictures, the sizes of decal pictures, the simpler versions of models and the walking surfaces of the
levels, so that the first start does not have to make them; the
export does that for those that nobody has seen yet, which can take minutes. A computer without a graphics card that reads compressed pictures exports without those and says so.
`export_manifest.json` lists each file with size and SHA-256. The folder can be moved. Checks without `--play` read every file and name
those that changed.
