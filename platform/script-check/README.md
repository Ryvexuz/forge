# script-check

Checks game scripts while they are written, with the type checker of Luau 0.748 itself.

- `Checker` holds the scripts and `.luaurc` files of a project. `set` gives it a new text, `check`
  tells what is wrong, and `complete`, `hover`, `signature`, `definition`, `uses` and `rename` answer
  questions about a place. Only what changed is checked again, and what requires it.
- `Service` does the same on a thread of its own. An editor gives it texts and questions and looks
  for `news` in each frame. A newer text ends the check of an older one.

Places count lines and bytes from 0. `require` finds files as the game does, by
`game_script::required_path`. The script API is `game_script::TYPE_DEFINITIONS`; its comments are the
documentation that `hover` and `complete` give. `src/luau.txt` describes what Luau brings itself.

## What counts as a mistake

Every script is solved with all types. A strict one (`--!strict`, or `"languageMode": "strict"` in a
`.luaurc`) hears of everything. Any other hears only of what is certain, because a script without
types would otherwise be full of guesses: names that do not exist, wrong things for functions of the
API and for parameters with a type, values that do not fit a declared variable. Luau's own
"nonstrict" mode finds hardly anything of this in a game script. `isCertain` in `src/shim.cpp` is the
list. `--!nocheck` leaves a script alone, and `--!nolint Name` turns off one kind of warning.

Half-written, very deep and very long scripts are normal here. A check that takes too long, needs too
much or fails in Luau ends with a problem in that script, never with a crash. `tests/broken.rs` tries.

## How it is built

`vendor/luau` is the unmodified source. `src/isolate.h` comes before every file of it and gives all
names in it another one, so that it does not meet the Luau that runs the game in the same program.
`tests/together.rs` runs both and compares what each of them knows.

```text
cargo run --release -p script-check --example check_scripts -- <project folder>…
```

prints the problems of a project and how long checks and completion take.
