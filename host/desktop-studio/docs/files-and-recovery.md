# Files and recovery

If Studio stopped unexpectedly, start with [Recover after an interruption](#recover-after-an-interruption). For a disposable project you can use to practise, follow [Your first Broadsword Studio project](first-project.md).

## Save, open and switch projects

These are the default shortcuts. Close the command palette or F9 panel with Esc and return to **DCC** for project commands. Other editors can use these keys for their own files.

| Task | Action | Check the result |
| --- | --- | --- |
| Save | **Ctrl+S** | For an untitled project, enter a name such as `desk`. Studio adds `.bssession`. Subsequent saves update that file. Read any warnings after **Saved project**. |
| Keep a version | **Ctrl+Shift+S** | Replace the suggested path with an unused name. Save As switches future saves to the new file. The original keeps its last saved state. |
| Open | **Ctrl+O** | Enter the path to an existing session. If asked to discard changes, press Esc to go back and save them. Enter confirms the discard. |
| Start over | **Ctrl+N** | A new project is untitled. Confirm only if you want to discard the changes listed. |
| Undo or redo | **Ctrl+Z** or **Ctrl+Y** | Return to the editor and document you changed. A project save keeps the current edit history. Opening or reloading a project clears ordinary document undo and redo. Editable models can carry their own history in the session. |
| Close | Window close button | Under **Unsaved changes**, Enter or Esc keeps editing. Pressing and releasing **DISCARD AND EXIT** abandons unsaved work. Closing never saves the project for you. |

File prompts may suggest the project folder, a full file name or a scratch destination. Check the whole path before pressing Enter. A relative path starts in the folder where you launched Studio. Use Backspace to remove unwanted text. If a destination exists, a second confirmation can replace it. Press Esc to cancel, reopen the prompt and choose another name.

To check the current project, press **Ctrl+Shift+P**, type `query`, select the **query** command, press Tab and type `project`. Press Enter. Look for `path=` and `unsaved=` in the status. If a message is cut short in the editor, open **F9** for a longer status line. A selected job error can take that space. Switch to **ARTIFACTS** to see the status.

**F6** saves a named project. On an untitled project it can replace the shared scratch file `studio_quicksave.bssession` and make it the current project. **F7** reloads the current file in place, or that scratch file when untitled. It can replace unsaved edits without a general discard prompt, even in hidden tabs. Some editors intercept the keys. For example, the visible DAW workspace checks for unsaved song changes. Save the work you want to keep before reloading.

## What the session keeps

A `.bssession` holds the active Studio tab, project settings, paint and materials, image layers, DCC stage, editable model, CAD workspace, Media timeline, DAW workspace and placed takes, EDA board and grid, Geo scene, accepted Sim analysis inputs and Dev workspace. It can include an imported OBJ or GLB mesh. Keep original assets and dependencies with your project, including footage and linked material groups. Moving the session alone can break those links.

If Studio reports **The session excludes** or the close prompt still lists an editor, keep editing. Use the name in the message to find the next step.

| Name or warning | How to keep the work |
| --- | --- |
| **Imported mesh** | If the save says the mesh was omitted, keep its original `.obj` or `.glb` and a copy of the earlier session. Import it again from **DCC** under **F9** → **FILES** when needed. |
| **Model**, **DAW workspace** | Save the project for the in-session document. To update a separate file, use **F9** → **FILES** in **DCC** for **Save model as** (`.model`) or **AUDIO** for **Save song as** (`.daw`). |
| **DAW recording** | Starting, active and unplaced takes are outside the session. In the DAW workspace use **STOP REC**, or **KEEP TAKE** for a stopped take. Check for the new track and save again. If placement fails, keep Studio open while you resolve the error. |
| **Dev source** | A project save captures drafts. In **DEV**, save each edited source file with **Ctrl+S** to update it on disk. |
| **Graph draft**, **Math graph** | **Graph draft stored unassigned** means you can reopen the draft. Finish and assign it before switching projects. For a pending Math graph, use **Ctrl+Shift+P**, type `math_graph_save`, select the matching command and press Enter. Then save the project again. **Math graph captured for recovery only** describes a recovery copy. |
| **Terrain level** | Choose **DCC** → **F9** → **FILES** → **Export Level** and save a `.bslevel`. Reopen both files with `broadsword-studio --session desk.bssession --level field.bslevel`. The session keeps the biome. Terrain, dimensions, stamps, spawn and entities need the level file. |
| **EDA board** | In **EDA**, use **OPEN BOARD** for a `.bspcb2` file. [Check the active board](engineering-and-play.md#choose-the-board-before-you-route) with `query eda_doc`. The large diagram always shows the grid. **Ctrl+S** and **Ctrl+O** save and open the active board or, if none is open, the scratch grid (`eda-N.bspcb`). **Ctrl+L** and **Ctrl+Shift+L** always use the grid. |
| **Pending Sim edit**, **Pending study edit** | Wait for the calculation to finish and check that Studio applied the change. Save the accepted Sim inputs in the project or save the Study separately. |
| **Engineering study**, **Motor diagram** | In Study, **Ctrl+S** creates a scratch slot such as `study-0001.bs`. **Ctrl+O** opens the latest slot. The motor panel's **SAVE** and **OPEN** share `motor.bsg` in scratch. |

These launch options open independent editors. Add one after `broadsword-studio` or `broadsword-studio.exe`, replacing the sample name with a trusted local input. Keep each input and its output together. Studio supplies the timestamp shown as `<stamp>`.

| Launch option | Save in that editor |
| --- | --- |
| `--trails folder` | For **Habit level**, use **STOP PLAY** if needed, then **SAVE COPY**. Keep the whole numbered folder such as `trail-001` inside the trails folder, including its artwork and level. |
| `--notebook work.book` | In **Sim notebook**, **Ctrl+S** saves a sibling `sim-<stamp>.book`. |
| `--cut folder` | **Media cut** edits a Glass Orchard cut. **SAVE COPY** writes a sibling folder `cut-<stamp>`. Keep the source footage too. |
| `--mix recording.daw` | **Audio mix** edits a four-strip recording. **SAVE + RENDER** writes a sibling folder `mix-<stamp>` containing `mix.daw`, `master.wav` and stems. |

## Find a job or a missing file

Press **F9** to open **Jobs and artifacts**. Use Tab to switch between **JOBS** and **ARTIFACTS**, Up and Down to select, **R** to refresh and Esc to close. **FILES** depends on the active Studio tab. **D** runs the action under **RUN ON THIS DOCUMENT** and may ask for arguments.

* **BACKGROUND ON** and **BACKGROUND OFF** affect future supported actions. Check the text at the top of the panel. Mesh imports and other actions can have different settings.
* **Queued** waits for a worker. **Running** is in progress. **Ready** waits for Studio to apply the result. **Publishing** is committing it. **Published** means Studio applied the result. Save any resulting document edits. A worker can also finish with **Completed**.
* In **JOBS**, press **C** on a cancellable row. **Cancelling** means a request is pending. Wait for the final status before retrying. If publication started first, the job can still reach **Published**. Check the output.
* For **Discarded**, check that the intended project and inputs are still open and unchanged. For **Failed**, read the selected row's details. If a backup path is shown, preserve it before trying a fresh destination.
* In a named project, **V** checks indexed artifact paths and available hashes. Keep paths relative to the project folder intact. External media may still be offline even if every indexed artifact verifies.

## Back up and resolve a conflict

Before a major change, finish pending jobs, save the project and separate files, then copy the project folder to another location. Include any sources outside that folder. Open the backup and check a few edits and linked assets before relying on it.

If another window or program changes the project, **Ctrl+S** can report **project changed since open or save. Save a copy instead**. Press **F9** if the status line cuts off the message, then Esc to close the panel. Keep the editing window open. Press **Ctrl+Shift+S** and use Backspace to replace the suggested file name with an unused one in the same folder. Compare the two files before choosing which one to continue. Explicitly confirming replacement of the original can overwrite the other version.

## Recover after an interruption

1. Before reopening, copy the original project and all numbered siblings such as `desk.bssession.recovery-001.bssession` to a backup folder. Keep the original names there.
2. If you open the original after backing it up, check the terminal for **Recovery available** and the proposed path. Studio leaves the choice of copy to you. A failed window can also report an emergency copy named `studio-untitled.bssession.recovery-NNN.bssession` in scratch or the system temporary folder.
3. Duplicate a candidate under an unused name in the original project folder, for example `inspect.bssession`. Run `broadsword-studio --session inspect.bssession` from that folder. On Windows use `broadsword-studio.exe`. Check your latest edits, imported mesh and linked files. An older copy may still contain a mesh missing from a newer copy.
4. Save the best version under a fresh name. Reopen it and check the separate files listed above. If a copy fails to open, preserve it and try an earlier copy or your backup.

Windowed Studio attempts periodic recovery copies for **named** projects after activity. Pending paint can delay a copy. An untitled project has no periodic recovery file. Power loss, an invalid edit or a write failure can leave recent work uncovered. A normal close, explicit discard or change of project can remove this run's recovery copies.

To practise without a crash, open a disposable named project and toggle **IK** in **DCC**. Click close and leave **Unsaved changes** visible. Look beside the project for a recovery copy. Duplicate it as `inspect.bssession` before choosing **KEEP EDITING**. Save and close normally. Open `inspect.bssession` and confirm the new **IK** setting.

## Locate settings, scratch and runtime files

* The [practice launch](first-project.md#start-with-an-empty-profile) sets `BROADSWORD_STUDIO_SETTINGS` for the theme and keymap and `FORGE_SCRATCH_DIR` for scratch. Use absolute paths. Without the settings override, look under `$XDG_CONFIG_HOME/broadsword/studio.settings` or `$HOME/.config/broadsword/studio.settings` on Linux, and `%APPDATA%\broadsword\studio.settings` on Windows.
* Scratch selection checks `FORGE_SCRATCH_DIR`, `BROADSWORD_SCRATCH_DIR`, `scratch_dir` in `forge.toml`, then `CARGO_TARGET_TMPDIR`. Otherwise look for `forge-scratch` under the system temporary folder, often `/tmp` on Linux or `%TEMP%` on Windows. Move important copies to durable storage. In **DCC**, **Ctrl+L** writes `studio-level.bslevel` there and **Ctrl+Shift+L** reloads it. If Studio says **Named level unchanged**, export the named level separately.
* If a save fails, check free space, the exact path and write access. Try an unused file in a real local folder. For typed names, use plain printable ASCII if characters disappear in the Linux input field or display incorrectly.
* A project may sit below a linked folder, such as a `/home` that links to `/var/home`, and its own folder may be a link. When you open or save under a new name, Studio follows the symbolic links or Windows junctions above the file once, then shows and uses the real path. Retargeting the link afterwards does not move your work. Studio refuses a project file that is a link, links among the project's own files, and a link that later replaces part of the real path. The same applies to export folders and `--out`: links above the folder are followed, but the folder itself must not be a link.
* If the window fails to open, launch from a terminal and read the first error. Keep the installed runtime files with the executable. Linux windowing loads SDL3. Media work can require the supplied FFmpeg libraries, `ffmpeg` and `ffprobe`. CAD operations can require Open CASCADE. To launch the game or package it, keep the matching `broadsword-game` or `broadsword-game.exe` player alongside Studio. Check the installation and the paths in the error before retrying.
