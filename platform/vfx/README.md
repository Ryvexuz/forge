# vfx

Particle effects for games: fire, smoke, sparks, dust, rain, magic. It reads effect files, moves
the particles and hands them out for drawing. It draws nothing itself.

- [docs/EFFECTS.md](docs/EFFECTS.md) describes effect files.
- [examples/effects](examples/effects) has a campfire, sparks, an explosion, rain, dust and magic to start from.
- `Running::step` goes on by a fixed step. The same steps and the same seed give the same particles.
- `Batch::draw`, `Batch::trails` and `Batch::lamps` hand out what to draw, at any moment between the
  last two steps.
- `cargo run --release -p vfx --example vfx_bench` measures 100,000 particles.

Levels use effects through [game-runtime](../../domains/game/game-runtime/docs/WORLD.md).
