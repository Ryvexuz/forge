# Threads

Everything that computes uses the crate `threads`. It holds two pools of threads, each made once,
when somebody first needs it.

| Pool | Threads | For |
| --- | --- | --- |
| `Pool::shared()` | one less than the processor can run at once; in games and the level editor one less than it has cores | what a frame waits for, and what a tool computes |
| `Pool::beside()` | a third, 1 to 4 | what may take longer than a frame while a game runs |

The shared pool is Rayon's global one. Libraries that use Rayon without asking, such as Rapier, land
there too, so that a program has one set of threads and not one for each library. The one thread less
leaves the main thread, which draws, a place of its own. `FORGE_THREADS=6` gives it another number, to
measure with.

Many processors run two threads on each core. Both together get more done, but each takes longer. A
tool gains from that. A step of a game does not: it is over when the last piece is, and most
pieces take microseconds. Programs that have to be done with a frame in time therefore begin their `main`
with `threads::for_frames()`. Measured on a Ryzen with 6 cores and 12 threads that other programs kept
busy, all versions in turns. A step takes this share of the time it took when physics, navigation and the
job system had threads of their own, as the median of 16 rounds with 5 threads and of 10 with the others:

| | 4 | 5 | 6 | 8 | 11 |
| --- | --- | --- | --- | --- | --- |
| 200 walkers that think | 0.95 | 0.84 | 0.88 | 1.11 | 1.10 |
| 200 walkers with a script | 1.04 | 0.94 | 0.98 | 1.21 | 1.09 |
| The fourth wave of Foundry | 0.87 | 0.85 | 0.96 | 1.04 | 0.86 |

Single rounds differ a lot: 5 threads were faster than before in 34 of 48. Tools gain from more threads:

| | 5 | 6 | 11 |
| --- | --- | --- | --- |
| Pure arithmetic, times one thread | 4.0 | 4.7 | 6.8 |
| Taking noise out of a picture, ms | 152 | 157 | 135 |

## Which one

Threads that load begin with `spawn_beside`. On those `Pool::shared()` means the pool beside it, and
so do `threads::each` and `threads::scope`. The same code for breaking a model or building a surface
therefore keeps away from the frame when it is loading that asks for it.

This matters because a thread that waits for a piece of its work does other work of its pool
meanwhile. If a frame shared its pool with loading, a wait of a few microseconds could end up in half
a second of unpacking a picture.

Neither pool is for waiting. Reading files, talking to other programs or computers, playing sound and
work that waits for others with a barrier each have a thread of their own.

## The same results

No result may depend on how many threads there are, or replays and games over a network go apart.

- `each`, `map` and `parallel_reduce` give or add up the results in the order of the items.
- Whoever adds up floating-point numbers in pieces must cut the pieces the same way for any number of
  threads.
- Work changes only what is its own. What concerns others is noted and done afterwards, in order.

To test that, compare `Pool::one()` with `Pool::new(4)`. What takes a `Pool`, such as
`GameOptions::pool`, takes those as well.

## What there is

| | |
| --- | --- |
| `each(count, work)` | the results of `work(0)`, `work(1)` and so on |
| `map(items, work)` | the same for things that are used up |
| `change(items, grain, work)` | changes every item in place, at least `grain` of them on a thread |
| `join(a, b)` | two things beside each other |
| `scope(..)` | work of different kinds that may borrow |
| `run(work)` | runs it in the pool, for parallel iterators in it: `threads::prelude` has those |
| `parallel_for`, `parallel_reduce` | say which piece panicked, instead of panicking |
| `TaskGraph` | tasks that wait for others |

`cargo run --release -p threads --example speedup` shows how much faster work gets with more threads.
