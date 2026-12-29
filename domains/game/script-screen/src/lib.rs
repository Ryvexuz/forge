//! Scripts of a game, checked and written beside its level.
//!
//! [`Scripts`] checks all scripts of a project while they change. [`ScriptScreen`] is the editor
//! for one of them. [`DebugPanel`] shows what a script of a running game has in its hands while it
//! stands still.

use std::path::Path;

mod colors;
mod debugging;
mod document;
mod editing;
mod find;
mod format;
mod popups;
mod project;
mod screen;
mod search;
mod stops;
mod text;
mod view;

pub use debugging::{DebugPanel, Halt, Question, Tell, Wanted};
pub use format::format;
pub use game_script::debug::Shown;
pub use project::{Scripts, check_all, is_error};
pub use screen::{ScriptScreen, Wish};
pub use script_check::{Place, Problem, Range, Severity};
pub use search::{Found, Search};
pub use stops::{Breakpoint, Standing, Stops};
pub use text::Edit;

/// The ending of script files.
pub const ENDING: &str = "luau";

/// What a new script says.
const START: &str = "\
-- Settings that every object can have its own values for. They show in its properties.
local settings = parameters({ speed = 1 })

-- Called once, when the object is there.
function start()
end

-- Called 60 times a second. `dt` is the time since the last call, in seconds.
function fixed_update(dt)
    -- Turns the object around: take the two dashes away and play.
    -- entity.rotation += vector.create(0, 90 * settings.speed * dt, 0)
end
";

/// What a new script for tools says.
const START_TOOL: &str = "\
-- A tool: it works on the level that is open, with the commands of the editor. All that it does is
-- one step to undo, and if it ends with an error, nothing has changed.

-- Ten lamps in a circle.
for i = 1, 10 do
    local turn = math.rad(36 * i)
    object.create({
        name = `Lamp {i}`,
        at = vector.create(math.cos(turn), 0, math.sin(turn)) * 8 + vector.create(0, 2, 0),
        light = { range = 6 },
    })
end
print(object.list({ name = \"Lamp\" }).count, \"lamps are there\")
";

/// Writes a new script for tools. An existing file is not replaced.
pub fn create_tool(root: &Path, path: &str) -> Result<(), String> {
    write_new(root, path, START_TOOL)
}

/// Writes a new script with a few words about how to begin. An existing file is not replaced.
pub fn create(root: &Path, path: &str) -> Result<(), String> {
    write_new(root, path, START)
}

fn write_new(root: &Path, path: &str, text: &str) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("`{path}` cannot be made: {e}"))?;
    }
    studio_ui::document::write(&file, text)
}
