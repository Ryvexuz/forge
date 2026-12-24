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
