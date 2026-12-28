-- Script API of tools: scripts that change the level that is open in the editor. They are in the
-- folder `tools` of a project. All that a script does is one step to undo, and if it ends with an
-- error, nothing has changed.
--
-- Objects are called by their numbers, files by their paths in the project. A command that is
-- refused is an error that says why. `pcall` catches it, and what the command did is taken back.

-- What the script was started with.
declare arguments: { string }

-- Runs a command by its name, which can end with a version, such as "object.create@1".
declare function command(name: string, inputs: any?): any
