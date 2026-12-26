# Playing together

How games made with `game_runtime::world` are played by several people. The first part lists what
other engines offer and what game makers rely on there, the second part says how it works here.
For scripts, the [README of `game-script`](../../../../platform/game-script/README.md) has the
reference.

## What professionals rely on

From the documentation of Unreal Engine 5, Unity Netcode for Entities and Godot 4, read in December
2026. The pages on Valve's wiki turn automatic readers away, so what is said about Source comes from
search results that quote them.

| What | Unreal | Unity Netcode | Godot | Source |
|---|---|---|---|---|
| One program plays alone, hosts with a window, serves without one, or joins | Net modes: standalone, listen server, dedicated server, client | Client and server worlds, both in one process if wanted | `multiplayer_peer` as server or client | Listen and dedicated servers |
| The server decides | Actors replicate from the server only | Ghosts: the server has the truth | The authority of a node, by default the server | Yes |
| Values that follow the server, with a call when they change | Replicated properties, `RepNotify` | Ghost fields | `MultiplayerSynchronizer` | Networked variables |
| Calls between computers | Server, Client and NetMulticast; reliable or not; `WithValidation` | RPCs, reliable | `@rpc` with `any_peer` or `authority`, reliable, unreliable, ordered | Events, commands |
| Whose object it is | The owning connection decides who may call the server and where client calls go | `GhostOwner` | `set_multiplayer_authority` | The player's own entity |
| Not everything for everybody | Relevancy: distance, owner, own rules; dormancy | Relevancy sets, importance by distance | `visibility_filter` | Potentially visible sets |
| Room in packets goes to what matters | `NetPriority`, waiting raises it | Importance, waiting raises it; one packet per snapshot | – | Rate limits |
| Own character without delay | `CharacterMovementComponent`: saved moves, correction, replay | Predicted ghosts, rollback, smoothing of errors | Left to the game | Prediction, smoothing of errors |
| Others smoothly | Smoothing between updates | Interpolated ghosts some ticks behind | Left to the game | Interpolation, 100 ms by default |
| Fair hits | Left to the game | History of collision worlds | Left to the game | Up to 1 s back in time |
| Bad networks on purpose | Emulation: delay, variance, loss, duplicates, order | Network simulator | – | `net_fakelag`, `net_fakeloss` |

From this follows what has to be there: hosting and joining without another program, a server that
never trusts clients, snapshots with priorities, prediction and correction for characters, checked
calls, a look into the past for hits, and a bad network to try it all.

## Transport

The crate [`platform/game-net`](../../../../platform/game-net/src/lib.rs) moves messages. It wraps
QUIC (`quinn-proto`), the protocol below HTTP/3, over UDP:

- **Encrypted** with TLS 1.3. A server has an Ed25519 key instead of a certificate. An address of the
  form `host:port#key` makes sure that this very server answers. Without the key the line is
  encrypted too, but somebody in the middle could pretend to be the server.
- **No packets for wrong addresses.** Before a server remembers anything about somebody new, they
  have to send back a small token, which only arrives if the address is really theirs.
- **Channels.** Four reliable ones that each keep their order and do not hold each other up, and an
  unreliable one that cuts long messages into parts.
- **Limits.** The number of players, the length of messages, what waits for a slow player (more
  ends the connection), and how much a player may send. Broken messages end the connection.
- **A bad network on purpose.** `SimNet` is a whole network in memory for tests and `Shaped` makes a
  real line worse, both with delay, jitter, loss, duplicates and changed order from a seed.

### Why QUIC and not renet

`renet` is the usual choice for games in Rust. Both carried the same traffic between a server and 64
clients on this laptop (Ryzen, 12 threads, one used): 60 inputs of 40 bytes and 6 reliable messages
of 30 bytes a second per client, and 30 snapshots of 1,000 bytes a second to each.

| | `quinn-proto` 0.11.19 with `game-net` | `renet` 2.0.1 with `renetcode` 2.0.0 |
|---|---|---|
| Time of the server per step, median (95 %) | 0.10–0.18 ms (0.24–0.36 ms) | 0.44–0.50 ms (0.69–0.86 ms) |
| Bytes per second to a client, from it | 31,300 and 4,300 | 32,700 and 5,500 |
| Age of reliable messages at 100 ± 20 ms and 5 % loss, median, 95 %, 99 % | 117, 333, 383–400 ms | 117, 383, 417 ms |
| Encryption by address alone | Yes, with a new key for each connection | Only with tokens from a second service |
| A connected client that sends nonsense | The connection ends | A part number that is too high ends the whole server (index out of bounds), and 20 MB of empty messages took 300 MB of memory |

The table is from December 2026 and a benchmark outside of this repository.

## How it works

The code is in [world/net](../src/world/net/mod.rs). One end is `Server`, the other `Client`. A game
that is played alone has neither and pays nothing.

### Hosting and joining

```text
broadsword-game --level game/levels/gate.bslevel --host --name Ada      play, and let others join
broadsword-game --level game/levels/gate.bslevel --server               serve without a window
broadsword-game --level game/levels/gate.bslevel --join 192.0.2.7:7777#5f3c... --name Bo
```

A menu does the same while the program runs, with `net.host`, `net.join` and `net.leave` of the
[script API](../../../../platform/game-script/README.md#hosting-and-joining). Whoever joins like that
stays in their own game until the server lets them in, and is back in the first level of the project
when it is over.

Together with `--smoke-frames`, `--host` and `--join` play without a window, in real time, for that
many frames after the game has begun. That is for tests that nobody watches: the program fails if a
script does, if it does not get in within a minute, or if the connection ends.

To try a game with several players alone and without windows, let a
[rehearsal](WORLD.md#rehearsals) `join` them.

`--host` and `--server` print the address for `--join` and listen at `0.0.0.0:7777` unless `--listen`
says otherwise. Exported games take the same options. Typing `stop` ends a server and says goodbye;
players of a server that is just killed notice after about two seconds, and after 10 if its whole
computer is gone. `--net-sim
delay=100,jitter=20,loss=5` makes the line of a game worse in both directions, in milliseconds and
percent; `duplicate` and `reorder` exist as well.

The first start writes `server.key` and `player.key` into the folder of the saved games, readable for
this user only. A game with `--smoke-frames` makes new ones and writes nothing. The first is what the key in the address belongs to, the second lets a player come
back as the same one. Players on one computer need different names.

A server compares the level of a player with its own by a hash over the level and all its assets. If
they differ, the player hears it. Levels are not sent over the line.

`network.toml` beside the levels sets the limits of a game:

| Key | Usual | Meaning |
|---|---|---|
| `max_players` | 16 | up to 256, with the one at the server |
| `snapshots_per_second` | 30 | 5, 6, 10, 12, 15, 20, 30 or 60 |
| `kilobytes_per_second` | 64 | most that one player gets in snapshots |
| `distance` | all, or the `reach` of a level in parts | metres beyond which entities are not sent |
| `rewind_ms` | 400 | how far back shots may look |
| `rejoin_seconds` | 30 | how long the things of a lost player wait |

### Finding games

`net.nearby` lists the copies of a game that are hosted in the local network. The program asks
everybody there once a second, by broadcast to port 7777, for as long as a script keeps asking, and a
hosted game answers from its own socket with the name of the player, the level, the number of players
and its key. So only games at the usual port are found, `hidden = true` keeps one out of the list, and
nothing leaves the local network. An answer is never longer than the question and there are at most 50
in a second. Whoever answers in the network of a stranger may lie, as with any address from there.

### Saved games

Each program writes only its own saved game. The server keeps what its scripts save and what a level
with `remember` is like. `save.set` in a script that runs for the player of a joined computer goes into
the player's own file, so settings are the same everywhere; what their own world is like stays as it
is.

### What exists where

- The server has everything and decides everything. A client has the level as it starts in the file
  and changes it to what the server says.
- Entities come and go in groups: an entity without a parent with all that hangs on it. Entities of
  the level are there from the start, copies of prefabs when the server has sent them. A group that
  is too far away or not for this player is taken away and comes back later. A group of somebody's
  own is always there.
- A property is sent if the script lists it in `replicate`, to all or to the owner only. What is for
  the owner only never leaves the server for others.
- In a level with [parts](STREAMING.md) the server has what is around all players.
- What a client spawns or shows by itself, such as sparks and texts, stays there.
- Bodies that fall (`dynamic`) belong to the server. What a player pushes also falls on the player's
  own computer, see [below](#things-that-players-push).
- Only the server decides what [breaks](../../../../core/live-link/docs/LEVEL2.md#breaking). It says which
  joints have given way, which takes one or two bytes for each, and the computers of players break the
  same ones, with dust and sound. The 100 largest loose parts of a thing go where the server says.
  Crumbs, which are smaller than a cube of 25 cm, fall on each computer by themselves. Characters walk
  over them, so that nobody stumbles over something that others do not have. Whoever comes later finds
  the holes and the large parts, but no crumbs.
- The server lets [figures fall](../../../../platform/game-script/README.md#falling-down) and sends where
  their limbs are while they move, so that a body lies in the same place for everybody. The own figure of a
  player falls when the server says so, and does not follow the controls until it is up again.
  A blow that somebody [takes standing](../../../../platform/game-script/README.md#falling-down) is sent once, and each
  computer shows it by itself.
- What something is [carried](../../../../platform/game-script/README.md#carrying-things) by comes from the server.
  Each computer then moves it with the figure it shows, so it never leaves the hand, and nothing is
  sent for it on the way. `attach_to` and `detach` in `control` wait for the server.
- Cutscenes come from the server as who plays which one since when. Each computer moves the roles and shows the
  picture by itself at the time that it shows, so they go smoothly on a bad line. Whoever joins in the middle sees it
  from there. While a cutscene shows its own cameras, its roles are sent to everybody, however far away.
  Nobody predicts what it moves.
- Texts from [`text.get`](../../../../platform/words/docs/WORDS.md) go on their way as a key with values, in
  properties, calls and cutscenes alike. Each computer shows them in the language of its own player.

### Time

Both sides count the same steps of 1/60 s. A client plays its steps ahead of the server, so that
its input arrives just in time, and shows everything of others a little behind, so that the next
snapshot is there before it is needed. How much depends on the line: the clock remembers the worst of
the last 4 seconds and runs up to 5 % faster or 1 % slower to get there. Over 100 ± 20 ms with 5 %
loss a client is 17 to 19 steps ahead and shows the others 4 to 6 steps behind the newest snapshot.

### Snapshots

- A snapshot has only what differs from the newest state that this client has confirmed, entity by
  entity. Lost packets are not repeated; the next one has what is still missing.
- What begins to move comes with how long it stood still, again and again until the client has
  confirmed that. So it starts from rest there too, also if the first packets are lost.
- Places are rounded to 1/512 m. A turn takes 12 bits, or 32 if it is not upright. What nothing
  moved costs nothing.
- If not everything fits, urgency decides: it grows with every snapshot that something waits, faster
  for near things and those with a higher `priority`. What the player steers is always in.

### Prediction

`control` of an entity runs on the server and, without waiting, on the computer of its owner. With
each snapshot the server says exactly how such an entity moved. If that is within 5 mm and 5 cm/s of
what happened here in the same step, nothing happens. If not, the entity goes back to what the server
said, all steps since then are played again, with others where they were shown at each step, and the
picture slides to the new place instead of jumping. On moving platforms the place on the platform is
compared, because the platform is shown late.

Input of a step that comes too late is replaced by that of the step before.

### Things that players push

A crate moves on the screen of whoever pushes it in the same step as they touch it. For this, up to 16
bodies fall on the player's computer as well, ahead of the server like the own character: those that
stand within 1.5 m of the character, those that it touches, and those next to one of them that moves.
Both computers then calculate the same push for the same step.

The server says in every snapshot how such bodies move, about 20 bytes for each that moves and 5 for
each that rests. If place, turn, speed and spin are within 2 cm, 2°, 25 cm/s and 0.5 rad/s of what
happened here, nothing happens. If not, the body is corrected together with the character: put where the
server had it, with all steps since then played again. The picture slides and turns to the new place,
half of the way in four steps.

- What somebody else moves is shown like everything of others, a little late, so that a crate stays in
  front of whoever pushes it. Only once the own character touches it does it fall here.
- It goes back to the server when it rests where the server has it and the character is more than 3 m
  away, or when the server has said nothing about it for three quarters of a second.
- A body with a script that has `fixed_update` or `control` is left to the server, because nobody else
  knows what the script will do. A script that throws a body now and then is fine: that is corrected.
- So is what is broken, carried, held by a joint or in a cutscene.

Measured with 100 ± 20 ms each way and 5 % loss, December 2026, in the tests of
[pushing](../tests/world/net/pushing.rs), debug build:

| | |
| --- | --- |
| The crate moves after the touch, for whoever pushes it | 1 step |
| The same at the server | 12 steps |
| Corrections while a crate of 20 kg is pushed for two seconds and slides on | 2 of 59 comparisons, the largest 4.0 cm |
| The same with three crates in a row | 1 of 485, the largest 1.3 cm |
| A ball that is kicked and rolls 20 m to a wall | none of 387 |
| The server throws the crate aside at 4 m/s meanwhile | 1 correction of 9.8 cm |
| How much more a crate jerks from frame to frame than it does at the server | less than 1 cm |

### Driving

A body that falls and has `control` is calculated ahead like a character: a car with `entity:drive`, a ball or a
boat with `entity.velocity`. So a car answers the wheel in the same step. The server says in every snapshot exactly
how it moves, where its pedals are, how fast its wheels turn and which gear is in, at most 94 bytes. What the car pushes falls on the player's computer as well,
from further away the faster it is, also cars in which nobody sits.

Cars that others drive near to the player's are calculated ahead too, up to 12 of them from 60 m on, or everybody
would see themselves metres in front: at 100 km/h and 100 ms to the server that is a lead of ten metres. What the
others do in the meantime nobody knows, so their cars go on with the pedals and the gear as they last were. If the server says
that one is more than 10 cm, 2°, 0.5 m/s or 0.3 rad/s off, all of that is played again with the new pedals, and the
picture slides there. `net.raycast` looks for these cars, and for whoever sits in them, where they are when the shot
falls, because that is where the shooter sees them.

- This goes for `vehicle`s that are driven in `control` or by events. One with a script that has `fixed_update` is
  shown late, like everything of others.
- A car that a joint holds, such as one with a trailer, is left to the server.
- Whoever walks sees all cars late. So does everybody who only looks on.

Measured with 100 ± 20 ms each way and 5 % loss, December 2026, in the tests of
[driving](../tests/world/net/driving.rs):

| | |
| --- | --- |
| A car answers the pedal, for whoever drives it | 3 steps, which is how long it takes to move 1 cm |
| The same at the server | 15 steps |
| Corrections in 20 s with up to 91 km/h over bumps and a ramp | none in 582 comparisons |
| The same into a parked car that hits another | 3, of 4 cm at most, and 1 of those cars |
| Through a wall of 12 crates at 50 km/h | none of the car, 5 in 601 comparisons of the crates, 10 cm at most |
| Another car with gears next to the own at 85 km/h, straight on | 2 cm from where it is at the server |
| The same while both weave | 28 cm; 20 corrections in 266 comparisons, 54 cm at most |
| The same while one hits the other | 8 cm |
| Shots at the other car at that speed | 39 of 40 hit |

### Hits

`net.raycast` on the server puts everything else where the shooter saw it: the server knows which
moment was on the screen for each command, and has the places of the last steps. A call carries the
step in which it was made and runs together with the command of that step, or, if it comes late, is
told how late it is. Nobody looks further back than `rewind_ms`.

### Bad players

Everything from a player is read with limits and compared with what they may do before a script sees
it. They have no message that sets a place or a property. Keys and sticks end at 1. Calls have to be
declared, with types, length, rate and whether only the owner may call; all calls of a player together
are limited to 240 a second and to a share of the work of scripts. Whoever sends too much that is
wrong is thrown out. Commands that wait, calls that wait, unconfirmed packets and seats all have an
upper end.

What a player can still do is what programs can do for them: aim well, react at once, and read
everything that is sent to them. `visible_to` and `distance` keep back what they should not know.

## Numbers

December 2026, Ryzen laptop, release build, one thread, everything in one process on a simulated line
of 50 ± 10 ms with 1 % loss. 100 things move without a pause, every player walks, and everybody sees
everything: `cargo run --release -p game-runtime --example net_bench`.

| Players | Snapshots | Step of the server, median (95 %) | To each player | From each player |
|---|---|---|---|---|
| 0 | – | 0.28 ms (0.57) | – | – |
| 1 | 30/s | 0.17 ms (0.58) | 27.4 kB/s | 3.5 kB/s |
| 16 | 20/s | 0.80 ms (1.49) | 20.8 kB/s | 3.4 kB/s |
| 16 | 30/s | 0.89 ms (1.80) | 30.6 kB/s | 3.5 kB/s |
| 64 | 20/s | 3.82 ms (5.84) | 29.3 kB/s | 3.5 kB/s |
| 64 | 30/s | 7.35 ms (9.01) | 43.0 kB/s | 3.6 kB/s |
| 96 | 30/s | 8.96 ms (13.51) | 50.7 kB/s | 3.6 kB/s |
| 128 | 30/s | 12.20 ms (15.66) | 58.4 kB/s | 3.6 kB/s |

A step may take 16.7 ms, so 128 players are the most that this computer serves in the worst case,
where nothing is out of sight. `distance` and `visible_to` lower both columns. The numbers of players
are the server's work only; the scripts of a real game come on top.

Over 100 ± 20 ms with 5 % loss, from the tests in [tests/world/net](../tests/world/net):

| | |
|---|---|
| Walking, turning and jumping on the ground, over a step and along a wall, 30 s | no correction in 885 comparisons |
| Standing and walking on a platform that moves at up to 3 m/s | no correction in 405 comparisons |
| Three players who run into each other, a crate and platforms at 5 m/s, 30 s each | 4 to 43 corrections in 911 to 938 comparisons, 9 to 31 cm on average, 1.8 m at most (a jump that did not happen) |
| Three walkers on [large ground](STREAMING.md) that loads at other times for everybody, at up to 10 m/s for 50 s, also in a level in parts | never more than 8.4 cm beside the way they went at the server; 1 correction of a player in 2,496 comparisons |
| Something at a steady 3 m/s, seen from a client | 4.98 to 5.13 cm in every step instead of 5 |
| 100 shots at something half a metre wide at 6 m/s | 91 hit; 99 over 50 ± 10 ms; 1 to 4 without looking back |

## Not there yet

- Prediction of parts: a loose piece of something broken that a player pushes moves on their screen
  after the way to the server and back. Whole things answer at once.
- Two players who push the same crate at once see it corrected again and again, because each sees the
  other late.
- What others drive without wheels, such as boats, is shown late. So is a car with a trailer for whoever drives it.
- Voice, matchmaking beyond the local network, and ways through home routers. Whoever hosts at home for
  others outside has to open the UDP port.
- Taking over the server when the host leaves.
