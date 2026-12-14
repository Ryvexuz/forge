# Author a playable Habit level from a text brief

Run these commands from Broadsword with fresh output names. Both examples use the public editor API. The standalone player verifies that the packaged level can finish using the stored controls.

    cargo run --offline --locked -j 1 --manifest-path projects/forge/Cargo.toml -p game-editor --example brief_level -- projects/forge/domains/game/game-editor/examples/brief_level/valley.txt scratch/valley-source
    cargo run --offline --locked -j 1 --manifest-path projects/forge/Cargo.toml -p game-editor --bin habit-player -- pack scratch/valley-source scratch/valley
    scratch/valley/habit-player.exe --replay scratch/valley-run

Try [Rain Cove](cove.txt) with new output paths for a two-crystal course played in the opposite world direction. Movement is camera-relative. The player initially faces the first crystal, so both courses use forward input. The editable file is level.habit. The source folder also holds the hero texture, geometry, controls, silent backing track and checksums. Pickup and completion sounds come from the game.

## Brief language

Use one case-sensitive instruction per line. Coordinates are ground X and Z in metres within ±46. Object names use ASCII letters, digits, underscores and hyphens. The title can also contain spaces. All edits precede playback.

| Request | Effect |
|---|---|
| Create River Path | Start a new project. Must come first. |
| Start at 0 16 | Place the single runner spawn called start. |
| Paint hero 2299aa | Use a solid RGB hex color. The default is 30aabb. |
| Line 3 crystals from 0 8 to 0 -10 | Place an evenly spaced row called crystal-1 through crystal-3. |
| Place crystal Ice at 0 2 | Add a named collectible. |
| Place prop Gate at 8 6 | Add a prop. |
| Move Ice to 0 1 | Move an existing object. |
| Hill at 9 2 radius 5 height 2 | Raise the terrain in metres. |
| Sprint after 1 | Unlock sprint at this score. Default 1. Zero enables sprint immediately. |
| Play sprint for 150 ticks | Request movement at 60 ticks per second. Other directions are forward, backward, left and right. Sprint requests forward movement with Shift. |

The planner accepts up to 16 KiB of ASCII, 64 objects, 128 commands including expanded placements, and 3,600 input ticks. A host can lower these limits with its command and entity budgets. The brief cannot grant permissions or name an output path. Unsupported operations and incomplete routes fail before publication. The client reopens the saved project and checks the canonical text and pickup ticks. A storage failure can leave partial output. The manifest is written last.

This is a local, deterministic text planner for Habit. The desktop command registry and remote services are separate interfaces.
