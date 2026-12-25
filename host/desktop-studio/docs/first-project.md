# Your first Broadsword Studio project

Save a character setting and a timeline edit, reopen them, then try a background mesh import. The first two exercises use the starter scene. Keep the practice files in a new local folder so you can see what Studio writes.

## Start with an empty profile

Use an installed copy of Broadsword Studio with its runtime files and a desktop display. Run these commands in a fresh terminal. If Studio is outside your search path, substitute the full path to the executable in each launch command. In PowerShell, put `&` before a quoted executable path. Run `broadsword-studio --help` to check which executable you have.

Choose a different folder name if `studio-first` already exists. The commands below keep the settings file and scratch outputs for this terminal together in the practice folder.

**Linux, Bash**

```bash
mkdir "$HOME/studio-first"
cd "$HOME/studio-first"
export BROADSWORD_STUDIO_SETTINGS="$PWD/studio.settings"
export FORGE_SCRATCH_DIR="$PWD/scratch"
mkdir "$FORGE_SCRATCH_DIR"
broadsword-studio
```

**Windows, PowerShell**

```powershell
$demo = Join-Path $HOME "studio-first"
New-Item -ItemType Directory -Path $demo
Set-Location -LiteralPath $demo
$env:BROADSWORD_STUDIO_SETTINGS = Join-Path $demo "studio.settings"
$env:FORGE_SCRATCH_DIR = Join-Path $demo "scratch"
New-Item -ItemType Directory -Path $env:FORGE_SCRATCH_DIR
broadsword-studio.exe
```

Look for **Broadsword Studio** with **DCC** active. The tabs across the top are **DCC**, **IMAGE**, **CAD**, **MEDIA**, **AUDIO**, **SIM**, **DEV**, **EDA** and **GEO**. They share one project. The controls and the meaning of some shortcuts change with the active editor.

## Make an edit and check the close guard

1. In **DCC**, find **IK: ON** next to **SCRUB +**. Click it once. **IK: OFF** means foot placement using inverse kinematics is disabled.
2. Click **IMAGE**, then **DCC**. The button should still read **IK: OFF**.
3. Click the window's close button. Under **Unsaved changes**, look for **DCC stage**. Choose **KEEP EDITING** or press Enter. **DISCARD AND EXIT** would abandon the unsaved change.
4. In **DCC**, press **Ctrl+S**. The untitled project opens **Save project as**. Type `desk` and press Enter. Look for **Saved project** and check that `desk.bssession` appears in `studio-first`. If asked to overwrite a file, press Esc and choose an unused name.

The file field appends characters. Backspace removes the last one. Press Down to browse, use the arrow keys and press Enter to choose a file, then Enter again to submit the path. Esc closes the list first. A second Esc cancels the prompt. Use short names with plain letters for this exercise. If you see a suggestion, type just the missing part or erase it before entering a different path.

## Edit a second document

1. Select **MEDIA**. Leave playback stopped. Look for `INTRO_SHOT` on the **CLIP** line and **(4C)** for the four starter clips.
2. Click **SPLIT** once. Look for **(5C)**. Press **Ctrl+Z** in **MEDIA** to return to four clips, then **Ctrl+Y** to restore five.
3. Return to **DCC** and press **Ctrl+S**. This updates the same project. Close the window. If the unsaved list appears, choose **KEEP EDITING** and check [what still needs its own file](files-and-recovery.md#what-the-session-keeps).
4. In the same terminal run `broadsword-studio --session desk.bssession` on Linux or `broadsword-studio.exe --session desk.bssession` on Windows. Verify **IK: OFF** in **DCC** and **(5C)** in **MEDIA**. Check the file name if you see the starter state. A missing windowed `--session` path can name a new project.
5. Return to **DCC**, press **Ctrl+Shift+S** and replace the entire prefilled path with `desk-copy`. Press Enter. Confirm that both `desk.bssession` and `desk-copy.bssession` exist. Further project saves now update `desk-copy.bssession`.

Studio restores the five clips when you open the saved project. The timeline’s undo history starts fresh. Keep a named copy before making a change you may want to revisit later.

## Watch an import in F9

Use the copy for this exercise. In a plain text editor save these four lines as `plate.obj` in `studio-first`. Check the actual extension if your editor appends `.txt`.

```text
v 0 0 0
v 3 0 0
v 0 3 0
f 1 2 3
```

1. In **DCC** press **F9**. In **Jobs and artifacts**, click **BACKGROUND ON**. Check for **Background jobs on**.
2. Under **FILES**, choose **Import OBJ Mesh**. Set the file field to `plate.obj` and press Enter. Leave the file unchanged while Studio reads it.
3. Reopen **F9** if needed. Select **JOBS** and press **R** to refresh. Look for `import-plate.obj`. If you browsed for the file, **Read folder** can appear as a separate **Completed** job. A small import may reach **Published** before you see it running. **Ready** means the result is waiting for Studio to apply it.
4. After **Published**, close the panel with Esc. Click the window's close button and check that **Imported mesh** appears under **Unsaved changes**. Press Enter to keep editing, then **Ctrl+S** to save the project. Check the status for a mesh warning before continuing.
5. To compare versions, use **Ctrl+O** from **DCC**, set the field to `desk.bssession` and press Enter. Then open `desk-copy.bssession` the same way. The original should retain your stage and timeline edits. In the copy, look for **SRC TRIS: 1** in **DCC** to confirm the imported triangle. If asked to discard changes, press Esc and review them first.

See [Files and recovery](files-and-recovery.md) for backup, conflicts, job failures and recovery after an interruption.

## Save a larger project and move it to another machine

A bare name still creates a single `.bssession`. To keep the original, use
**Ctrl+Shift+S** and enter a new name ending in `.bsproject`, for example
`workshop.bsproject`. Save before importing a large image. Studio puts the
versioned project file beside an `assets` folder and checks the size and
SHA-256 of each referenced file when it reads it. Unchanged tiles, audio
blocks and other identical data can share storage across saves in that folder.

Keep the project file and its `assets` together. Editing or deleting a shared
asset can break several projects and recovery copies. A normal save leaves
older assets in place. To take only the current saved project with you, save
your edits and run the following in the project folder. Use
`broadsword-studio.exe` on Windows.

```sh
broadsword-studio --export-portable-project workshop.bsproject "Workshop copy"
```

Choose a new folder on a drive with hard-link support. Move the **whole**
exported folder, then open `workshop.bsproject` inside it with **Ctrl+O**.
Export reads the saved revision. It copies every file recorded in the
project's artifact index to the same relative path, and copies the files the
project links to into `sources`:

- footage bound to Media clips;
- the DEM of imported terrain, with the files GDAL reads beside it, such as a
  `.tfw` world file or `.aux.xml`, in a folder of its own;
- the DCC stage's rig and character files, with the textures and buffers they
  name. A file that reads others gets a folder of its own, and those keep their
  names and places inside it;
- the DCC stage's USD file, if it is one text `.usda` layer that names no other
  file.

Linked library groups (`.bsg`) used by the material, including groups inside
them, are copied beside the project file under the same names.

The exported project points at those copies by relative path, so you can move
the folder again, save it, or export it again. Your original project and files
are not changed. Two clips that play the same content share one copy. Files
that have the same name get a number, and characters Windows cannot use in a
name become `_`. Each copy's size and SHA-256 go into the artifact index, so
opening the project tells you if a copy was damaged or replaced.

Export stops and names the file if a recorded or linked file is missing,
unreadable or a link, or changes while it is copied. Footage, DEM and DCC files
may be reached through linked folders, such as a linked media drive, and so may
the project and the new folder. Inside the project folder, neither the project
file nor a recorded artifact may be a link or sit behind one. A
playlist or other list of media files is refused: bind the clip to the media
file itself. A virtual raster (`.vrt`), a DEM changed since it was imported, or
a companion file name that Windows cannot hold is refused too. So is a rig or
character that reads a file outside its own folder. A USD stage with sublayers,
references or textures is refused, as are `.usdc` and `.usdz` files, because
export cannot list everything they read.

A failed export never creates the destination folder, so you can fix the problem
and run the same command again. Export leaves the active project, recovery
copies, unreferenced assets and unrelated neighboring files behind. A linked
library group in a math graph is refused. If export reports that or a USD stage
it cannot carry, keep the originals and their dependencies together.

A Studio build from before this change cannot find the copied footage or DEM
when it opens an exported project. It does find the copied DCC files. Use the same or a newer build on the other machine.

Export preserves unknown documents as opaque data and cannot inspect
links inside them. Source editor buffers keep their text, and saving those
buffers back to source files still requires the source tree.

To return to a single file, use **Save project as** with a new
`.bssession` name. The original single-file limits apply. If the contents are
too large, keep the `.bsproject` and its assets.
