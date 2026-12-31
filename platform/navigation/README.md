# navigation

Walkable surfaces from triangles, paths over them and crowds that keep out of each other's way.
It knows nothing about levels, physics or scripts. The [crate documentation](src/lib.rs) has an
example.

| Type | What it does |
|---|---|
| `NavMesh` | The surface for one size of agent, in tiles. `set_source`, `set_volume` and `set_link` change it, `rebuild` builds the tiles a change touched, `to_bytes` saves it |
| `NavMesh` queries | `nearest`, `find_path`, `raycast`, `random_point`, `random_reachable_point`, `random_reachable_points` |
| `Surveyor` | A rough look at a square of ground: which parts hang together, and where its sides are open |
| `Crowd` | Agents with a goal or a leader. `set_state` takes where each body is, `step` works out the velocity it wants |

A game calls, in every fixed step: move the sources that changed, `rebuild_some`, `set_state` for
every agent, `Crowd::step`, then gives each body its `state(id).wanted`.

To build beside the game, `take_jobs` takes waiting tiles out as `TileJob`s that any thread can
`build`, and `install_built` puts them in. Until a tile is back, another change to it waits.
Sorting a large piece of ground into tiles is slow as well: a `Sorter` of the mesh does it on any
thread, and `set_sorted` puts the result in, in 13 µs instead of 350 µs for two pieces of 32 m by 32 m.

A level need not build its surfaces on every start: with `keep_in`, a mesh looks each tile up in a
`TileStore` before building it, under a name worked out from all that the tile is made from,
including the source of this crate. What is found is what building would give, bit for bit; a damaged
file is built anew. `keep_changes(false)` looks up without keeping, for what only happens in play.

For ways longer than the surface that is built, `surveyor` takes what a survey needs from a mesh, to
any thread. `survey` cuts one square of the mesh's geometry and of ground that is handed in into columns,
by the rules of the tiles but of any width, and stops before polygons: what is left is which
parts hang together and the stretches of its four sides that are open. Ways of neighbouring squares
that overlap on the side they share are one way through, so a search over them plans across ground
that no tile has been built for.

`waits_between` says whether tiles of one part of the surface are still to come. On a surface that
moves along with somebody some always are, so whoever finds no way asks around that way only.

## What to know

- Triangles count counter-clockwise seen from their front. Only fronts that face up are walked on.
- Faces alone leave the inside of a closed body open, so that a high enough box has ground within
  it. Mark such a source `solid` if it is a convex body, and nothing walks inside it.
- The surface keeps the agent's radius away from walls and drops. Heights and distances are measured
  to the triangles, so who is 0.8 m wide passes every doorway of 0.9 m. A gap or a ledge that is
  narrower than `cell_size` can be missed.
- A tile that changes in play is built again in part: only the columns that the change reaches are
  worked out anew. The outlines and polygons are made again for the whole tile.
- A path is the shortest line through the polygons the search chose, which is not always the
  shortest way there is.
- Agents come no closer than their radii as long as their bodies move as they were told. Bodies
  that something else stops or pushes can overlap; the crowd then parts them.
- Not everybody in a crowd gets to the very place it was sent to. Whoever finds others of its group,
  or others who wanted to the same spot, at rest in its way has arrived beside them, but not where
  somebody still goes past.
- The same calls give the same results with any number of threads, on the same build.

## What it does not do

Jump and drop links are placed by hand, and a link is a point, with no width. There are no flying
or swimming agents and no surface that moves with a platform. Avoidance is ORCA only, without quality levels or formations.

## Measured

`nav_bench` builds a 1 km by 1 km terrain (524,000 triangles with 2,000 boxes) and times it, in release
on a 12-thread laptop. Until the end of 2026 `rerecast`, a Rust port of Recast, made the polygons; it and
our own way were timed in turns, five times each, and this is the best of each:

| | With `rerecast` | Our own |
|---|---|---|
| Full build, 4 threads | 2.11 s | 1.07 s |
| One tile built again, median | 1.13 ms | 0.45 ms |
| Saved | 3.8 MiB | 2.1 MiB |
| Loaded from that | 18 ms | 17 ms |
| Paths a second within 30 m, one thread | 16,554 | 18,336 |
| Paths a second within 300 m, one thread | 10,244 | 12,225 |
| 1,000 agents a step, one thread, median | 1.19 ms | 1.12 ms |
| 1,000 agents a step, 4 threads, median | 0.60 ms | 0.58 ms |

Recast and Detour themselves (C++, `-O3`) took 2.77 s, 1.38 ms and 3.39 ms on one thread for the first,
second and seventh row, on the same triangles and agents. That was an earlier run at a load of 7 to 9, in
which this crate with `rerecast` took 2.44 s, 1.40 ms and 1.75 ms.

`yardstick` says how good a surface is, held against the exact answer for eight small places and hills:
how much of the ground is covered, how much of the surface is false, and which ways are found.
`tests/judge.rs` keeps the small ones to that. With `rerecast` 88 to 94% of the ground on which an agent
fits was covered there, now it is 98 to 99.7%; of the ways through doors hardly wider than the agent 119
of 165 were found, now 159.

The searches of one step look at no more than `search_nodes_per_step` polygons together, and a
longer one goes on in the next step, as with Unity's `pathfindingIterationsPerFrame`. 1,000 agents
sent at once all have their paths after 155 steps; the slowest of those steps took 1.9 ms on 4
threads and 3.1 ms on one (load average 4).

`cargo run --release -p navigation --example nav_bench` runs it.
