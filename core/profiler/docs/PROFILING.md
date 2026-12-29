# Seeing where the time of a frame goes

`--stats` and `measure` ([what a game costs](../../../domains/game/game-runtime/docs/WORLD.md#what-a-game-costs))
give averages. To see single frames, all threads and the GPU next to each other while the game runs,
build it with the feature `tracy` and connect [Tracy](https://github.com/wolfpld/tracy):

    cargo run --release -p game-runtime --features tracy --bin broadsword-game -- --level levels/gate.bslevel
    cargo run --release -p studio --features tracy

Then start Tracy's own program **0.15.0** and press Connect. Another version does not understand this
one. Without a window, `tracy-capture -o game.tracy -s 10` from the same release records ten seconds
into a file that the program opens later.

The program listens on this computer only, and only records while Tracy is connected: it can run for
hours before. Do not give a build with `tracy` to players.

## What is in it

- **Frames.** A frame is a picture on the screen, or one that `measure … drawn` makes in a rehearsal. The second row of frames, `step`, has the steps of the
  game, 60 a second.
- **Zones** on the main thread: `game`, with every `step` in it, and in that `scripts`, `minds`, `physics`
  (with `characters`, `bodies` and `crowd`), `cutscenes`, `feet`, `particles` and so on. After that come
  `models and pictures`, and `scene` with `what to draw`, `passes` and `hand over`.
- **GPU.** The row `scene` has the passes under the names that `measure` uses. They need a graphics card that
  can tell the time; `measure` says so when it cannot. Tracy is told of them a few frames later, and puts
  them where they belong. For that the renderer asks the GPU for its time when Tracy connects, which can
  take a third of a second. A message in the recording says how exact that is: several milliseconds when
  another program keeps the GPU busy. How long a pass takes does not depend on it.
- **Threads** by name: `compute 0` and up are the [shared pool](../../threads/docs/POOLS.md), `beside 0` and
  up load things. A `walkable tile` on one of them is ground that is made walkable.
- **Memory** of the program itself, and how many `entities` there are.

## Without Tracy

With the feature `sums` the program adds up what each zone took and how much memory it asked for, and
`measure` in a rehearsal prints that for each picture (or each step, when nothing is drawn):

    cargo build --release -p game-runtime --features sums --bin broadsword-game

Zones within others stand below them, further to the right. Opening a zone costs about a tenth of a
microsecond more than nothing here, so tiny ones look larger than they are.

## More zones

    fn step_doors(&mut self) {
        profiler::zone!("doors");               // until the end of the block
        let near = profiler::open!("who is near");
        …
        near.end();                             // or until here
        profiler::plot!("doors", self.doors.len());
    }

A crate needs only `profiler = { path = … }` for that. The features of the program decide whether it
counts. Without `tracy` the macros stand for nothing: `plot!` does not even work out its number, and Tracy's
client is not built.

A zone costs some nanoseconds while Tracy records. Put them around what takes microseconds, not into the
innermost loop. Those of one thread have to end in the opposite order.
