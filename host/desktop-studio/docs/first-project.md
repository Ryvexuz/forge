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
