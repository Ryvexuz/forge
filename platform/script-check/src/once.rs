//! All scripts of a project, checked once.

use std::collections::BTreeMap;

use game_script::is_tool;

use crate::service::STACK;
use crate::{Checker, Problem};

/// What is wrong with some scripts, by their paths in the project. Those without problems are there with an
/// empty list. `settings` are the `.luaurc` files by their folders, which are "" or end with a slash. `tools`
/// makes what scripts in [`game_script::TOOL_FOLDER`] can use, see [`Checker::for_tools`].
///
/// It waits until all is done; [`crate::Service`] checks beside an interface.
pub fn check_once(
    scripts: &BTreeMap<String, String>,
    settings: &BTreeMap<String, String>,
    tools: impl FnOnce() -> String + Send,
) -> Result<BTreeMap<String, Vec<Problem>>, String> {
    let check = move || {
        let mut all = BTreeMap::new();
        let mut checkers = vec![(Checker::new()?, false)];
        if scripts.keys().any(|path| is_tool(path)) {
            checkers.push((Checker::for_tools(tools())?, true));
        }
        for (mut checker, tool) in checkers {
            for (folder, text) in settings {
                (checker.set_settings(folder, Some(text)))
                    .map_err(|problem| format!("{folder}.luaurc: {problem}"))?;
            }
            // Scripts for tools may use modules of the game, but not the other way around.
            for (path, text) in scripts {
                if tool || !is_tool(path) {
                    checker.set(path, Some(text));
                }
            }
            let mut checked = checker.check_all();
            checked.retain(|path, _| is_tool(path) == tool);
            all.extend(checked);
        }
        Ok(all)
    };
    // Deep scripts need more room than a thread usually has.
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(STACK);
        let thread = thread.spawn_scoped(scope, check);
        let thread = thread.map_err(|error| error.to_string())?;
        (thread.join()).unwrap_or_else(|_| Err("the checker stopped on its way".to_owned()))
    })
}
