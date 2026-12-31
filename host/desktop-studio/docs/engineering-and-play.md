# Engineering and play in Desktop Studio

Before you export, identify the object you want to keep. Several independent documents can be open in the same window. Start with the row that matches your goal.

| Goal | Work here | Keep this |
| --- | --- | --- |
| Edit a solid and compare two dimensions | CAD Studio, **NEW PART** | A Studio project with the editable part, plus separate STEP or DXF exports |
| Compare a rail under load | CAD Studio, **STUDY** | A binary Study file (`.bs`) or a text profile link (`.bseng`) |
| Check a beam or an imported volume mesh | Sim and Analysis Studio | The beam settings, or the original mesh with its units, and the run reports |
| Connect two headers | EDA Studio, upper grid | A grid board (`.bspcb`) |
| Place components and inspect routed nets | EDA Studio, **NEW BOARD** | A board document (`.bspcb2`) and a separate review folder |
| Keep a terrain edit and spawn | Geo Studio and the level editor | A level (`.bslevel`) alongside the project and original map |
| Play a saved collection route with its art and sound | `broadsword-studio --trails` | A numbered trail folder, its audio source and a separate player folder |

## Running the examples

Use a fresh writable folder and run the commands from that folder. The examples assume the named tools are on your search path. You can substitute full executable paths, including `.exe` on Windows. Keep installed libraries and sibling programs together. Windowed controls require a working desktop backend. Ctrl+Shift+P opens the command palette. F9 shows jobs and artifacts. The command-line checks below run independently of physical input or speaker tests.

A text block headed by a script filename contains one Studio command per line. Save it as UTF-8, then run `broadsword-studio --script filename.bs`. A successful script prints `script_ok` and the available query results. An error can leave earlier commands committed. Inspect files before retrying and give new exports fresh names. Use a separate file for each example. The rail editor also uses the extension `.bs` for a **binary** file. Open that file with `study_open` or `--engineering`.

Save a named project before producing live reports. For example, `bench.bssession` places these reports under `bench_artifacts/live/`. A save reminder in the run reply applies at that point in the script. Use `project_save` after a successful run to retain its artifact index and check for the final project name in the reply. Keep the companion folder with the session. For quick files, you can set `FORGE_SCRATCH_DIR` to an absolute folder before starting Studio. Other scratch locations in search order include `BROADSWORD_SCRATCH_DIR`, the configured scratch directory, `CARGO_TARGET_TMPDIR` and `forge-scratch` under the system temporary folder. Move important copies to durable storage.

## Export the intended solid

**For an editable part**, use a build with the native Open CASCADE (OCCT) bridge and its matching libraries. A project can retain a deferred part and report its dimensions while native evaluation is unavailable. Restore that runtime before editing, exporting STEP or evaluating the solid.

1. In CAD Studio choose **NEW PART**. Press Ctrl+U to clear the suggested argument, type `occt_chamfered_block` and press Enter. An existing open part must be closed first. Save it before confirming a discard.
2. Choose **EDIT DIM** and read the dimension keys in millimetres. Press Ctrl+U, type `h 217.375` and press Enter.
3. Press Ctrl+Shift+P, type `cad_dimensions` and press Enter. If the CAD panel cuts off the result, press Ctrl+Shift+P again. The bottom of the palette shows the full reply ending in `h=217.375`. Press Esc to return to CAD.
4. Use **UNDO**, check the height, then **REDO** and check again. On the default part the height goes back to about 140 mm, then returns to 217.375 mm. Preset changes have a separate history. The explicit commands `cad_undo` and `cad_redo` target the part.
5. Choose **SAVE PART AS STEP** for the solid in STEP AP214, or **SAVE PART AS DXF** for top, front and right projections in DXF R12. Save the project separately for future feature edits. Reopen the STEP in a reader and measure the Z extent in millimetres.

`block.bs` reproduces the edit, exports the part and runs a comparison under load.

```text
switch_mode cad
cad_new occt_chamfered_block
cad_dimensions
cad_edit h 217.375
cad_dimensions
cad_part_export_step block.step
project_save_as bench.bssession
cad_live_fem block steel fix=z_min z_max=500:0:0 cells=10
project_save
```

`cad_part_export_step` expects an existing parent and an unused filename. The part inherits the panel's dimensions when created. Panel dimensions start in metres with Y up, then map to CAD millimetres with Z up. Converting a stored value can produce `140.00000059604645` mm. Use the exact reported number to reproduce it. Entering `140` can commit a different value and clear redo.

This example should export ten faces and report `source=open_cad_part` and `mesh_kind=voxel`. The load example clamps the minimum Z side and applies **500 N total along +X** over the maximum Z side. `cells` sets the resolution along the longest axis. Read `bench_artifacts/live/cad/block/block.cad_solid_fem.json`. Compare the part ID, exact volume, voxel volume error, loads and reactions before using the displacement estimate. For this model the X reaction should be near −500 N. The reply's `volume_error=0.0152` is a fraction, about 1.52%. Repeat at another resolution with a different run name. Thin features can disappear in the approximation. Stair steps can move a stress peak as you refine the mesh. This calculation supplies no safety factor.

**For the preset**, the **SOLID** name, **CYCLE** and **FILLET** controls select the panel example. **STEP**, **STL**, **GCODE** and **IMPORT CAD -> VISBUFFER** use that example even with an edited part open. The quick exports can replace `<solid>.step`, `<solid>.stl` and `<solid>.nc` in scratch. The STL writes the display mesh's metre coordinates without a unit declaration. Check the scale in the reader. The sample bundle from `--export-deliverables` also uses the preset.

**Keep machining examples in software.** Preset G-code uses a dimensional outline and conditional pocket. A fillet change can leave the path unchanged. The backplot checks a limited model of the stock and tool motion. It cannot establish remaining material everywhere, fixture clearance or suitability for a machine. Studio has no general open-part machining command.

## Compare a rail, its analysis and the moving body

In CAD choose **STUDY** and **NEW RAIL**. Edit length, depth, height and load with the adjacent controls. Wait for the new revision before reading the analysis. **MATERIAL** and **SUPPORT** change the case. **PLAY**, **STEP**, **WALK** and **RESET** operate the level preview. **QUICK SAVE** writes the next `study-0001.bs` style file in scratch. **QUICK OPEN** selects the highest numbered copy. **BACK TO CAD** returns to the ordinary panel.

`rail-script.bs` writes a named Study.

```text
switch_mode cad
study_new
study_edit 1600 90 130 1.25 cantilever steel
study_save rail.bs
study_step 1
query study
```

Then run `broadsword-studio --engineering rail.bs --headless`. Expect `profile=box`, `mass_kg=146.952` and STEP and analysis digests. Compare the hashes to the script reply. The generation and geometry revision are different counters. Reopening reconstructs the authored body and spawn. The running tick is transient.

- Rail dimensions are X length, Y depth and Z height in mm. The FEM model uses metres with Y up and a downward load in kN. The level places the body by its centre in metres.
- `cantilever` clamps the left face and distributes the load over the right face. `pin-roller` uses a midspan line load across the top. The rectangular Study uses quadratic tetrahedra. Treat stress and any strength ratio as preview values.
- **CAM** opens the rectangular simulation. **EXPORT SIM** writes a new `study-simulation-…` folder in scratch. It contains `study.bs`, `part.step`, `drawing.svg`, `simulation.nc.txt` and `manifest.txt`. With the same revision and offset active, `study_cam_verify folder` compares the saved set. **LEVEL** returns to the preview. A new geometry revision requires a new simulation.

For a **profile link**, save the following text as `arm.bseng`. The box and angle profiles use **length, height, depth** in mm, with thickness last for the angle. The tube takes length, outer diameter and wall thickness. Each line ends in material and load in kN. Placement is in metres and the upward impulse is in N·s.

```text
bseng 1
part arm
placement 0.5 1.8 1.25
impulse 12.96
rev box 1000 80 120 aluminum 0.75
rev l_bracket 800 100 60 10 steel 1.5
rev hollow_tube 1200 60 5 steel 1.0
```

Run `broadsword-studio --engineering arm.bseng --headless`. Expect `generation=3 profile=hollow_tube`. Compare `cad_sha256` against `fem_source_sha256` and `level_source_sha256`, then `fem_sha256` against `level_fem_sha256`. This checks which revision the analysis and level consumed. In CAD, `study_link arm.bseng`, `study_link_reload` and `study_link_query` let you check an external revision. A rejected reload leaves the previous accepted result on screen. Correct the file and reload before comparing. Use `study_link_close` to release the link.

## Read a beam or mesh result

### Compare beam resolutions

In Sim and Analysis Studio choose **CYCLE** to find **CANTILEVER_BEAM**, **SIMPLY_SUPPORTED** or **COMBINED_CANTILEVER**. Adjust **LOAD** in kN and **E** (Young's modulus) in GPa. On the supported case, **LINE** and **L/4 STRIP** switch between a line and a centred strip one quarter of the span wide. Check the label after switching. Run the **+ DB** button, then **CHECK MESH**. The one-dimensional preview and the three-dimensional Tet10 solve have different assumptions. The plotted colours show relative stress.

To compare the same beam twice in a fresh project, run `beam.bs`.

```text
switch_mode sim
project_save_as beam.bssession
sim_live_case coarse
sim_live_case refined check_mesh
project_save
```

Compare `beam_artifacts/live/sim/coarse/beam_solution.json` with `sim/refined/beam_solution.json` under the same live directory. Read the case and loads in each report. The main displacement and stress fields describe the **base mesh**. The reply uses mm and MPa. Check the suffixes on stored quantities such as `max_von_mises_pa`.

| `mesh_convergence_status` | What the comparison established |
| --- | --- |
| `unchecked` | Only the base solve was requested. |
| `unconverged` | A change was undefined, exceeded the tolerance or the peak moved. Inspect the load and support regions. |
| `converged` | At twice the resolution the peak stayed in place and peak and RMS stress, maximum vertical displacement and mean loaded displacement agreed within 1%. Look under `refinement` for the finer results. |

Expect `unchecked` followed by `unconverged` for the default cantilever. In this example the peak moved and changed from about 86.2 to 89.2 MPa, even though the maximum deflection changed by less than 1%. Compare `max_von_mises_pa` at the top level and inside `refinement` in the second file. The script succeeded because both solves ran.

**Stress and safety factor remain unverified in all three cases.** A project reload can restore inputs and an analytical preview. Keep the reports for the particular solve. The **MOTOR** diagram, **RUN SUITE** examples and Matrix Lang notebook have their own inputs. Open a local notebook with `broadsword-studio --notebook case.book`, use **RUN ALL**, and use **SAVE COPY** for a new `sim-….book` beside it. **FEM** returns to the beam.

### Check the imported mesh and the selected faces

**MSH** opens the file prompt. Confirm the unit in the follow-up arguments. The suggested `unit=mm` would shrink a mesh authored in metres by a factor of 1,000. Supply `unit=m` or `unit=mm` explicitly. Use a connected volume of four-node linear tetrahedra (Gmsh type 4) in Gmsh ASCII 2.2 or 4.1. The importer accepts up to 64 MiB and the study allows 65,536 degrees of freedom.

With a source checkout, copy `domains/sim/fem/tests/fixtures/l_bracket.msh` into your working folder. Run `mesh.bs` or follow the windowed steps below in a fresh folder.

```text
switch_mode sim
project_save_as mesh.bssession
sim_live_msh bracket l_bracket.msh steel unit=m fix=x_min x_max=0:-250:0
project_save
```

1. In Sim and Analysis Studio save the project as `mesh.bssession`. Choose **MSH**, enter `l_bracket.msh` and press Enter.
2. Check for 396 tetrahedra and 432 degrees of freedom at the bottom of the palette. Press Ctrl+U to clear the suggested arguments. Type `bracket l_bracket.msh steel unit=m fix=x_min x_max=0:-250:0` and press Enter.
3. Open F9 and look for **live-msh-bracket** marked **Published** with two artifacts. Save the project again. The beam preview can still show about 86 MPa for its own case. The bracket result in the report should be about 4.06 MPa peak element stress and 0.0054 mm maximum displacement.

Look in `mesh_artifacts/live/msh/bracket/` for `bracket.msh_study.json` and `bracket.msh_study.vtk`. Match `source_sha256` to the mesh file. The supplied bracket gives 396 tetrahedra and 432 degrees of freedom. Confirm the metre input, a clamped minimum X side, a −250 N total Y force on the maximum X side and an opposing reaction near +250 N. Check which exterior faces were selected. The command uses bounding-box sides (`x_min` through `z_max`) and discards named physical groups. If a side misses the intended patch, stop and revise the model. VTK displacement is in m and element stress in Pa. Tet4 stress is constant within an element. The peak depends on the mesh and the report gives no safety factor.

## Choose the board before you route

**HEADER CONTINUITY / 2 LAYERS** always shows the two-header grid (39.10 × 23.86 mm), even when an authored board is open. The diagram shows both layers from above with +Y up. In the small editor grid, +Y points down.

To check the authored board, press Ctrl+Shift+P, type `query`, press Tab, type `eda_doc` and press Enter. Look for the board name and size in the status line. If you see `BSPCB2 none`, use **OPEN BOARD** for a `.bspcb2` file or **NEW BOARD** to create one.

In EDA, Ctrl+S and Ctrl+O save and open the authored board when one is active. With no authored board they save and open the scratch grid. Ctrl+L and Ctrl+Shift+L always target the grid.

**Treat both boards as illustrative.** The generated `0603`, `0805`, `1206` and `SMD2` names can all produce the same pad pair. Verify package drawings, pin numbering, layer orientation and clearances independently. Passing the software checks leaves component fit, circuit behaviour and fabrication suitability open.

### Check the two-header grid

The upper EDA panel has a 16 × 10 grid. **VCC TOP** replaces the direct connection on row 2 and **GND BOTTOM** replaces the one on row 7. **DRC** checks this grid. **QUICK SAVE** and **QUICK OPEN** use `eda-….bspcb` in scratch. **BUNDLE** writes a grid review. In a fresh folder, `grid.bs` gives the outputs explicit names.

```text
switch_mode eda
eda_route vcc top
eda_route gnd bottom
eda_drc
query eda
eda_save headers.bspcb
eda_export header-review
eda_verify header-review
```

Expect `HEADER2` and `drc=0`. Inspect `board.bspcb`, `top.gbr`, `bottom.gbr`, `outline.gbr`, `holes.drl`, `acceptance.txt` and `manifest.txt` in `header-review`. If a trace is incomplete, repair the lane and run DRC again.

### Route and reopen an authored board

Choose **NEW BOARD** below the grid. Press Ctrl+U to clear the suggested `board 60 40`, type `sensor 60 40` and press Enter. Check `query eda_doc` for `BSPCB2 name=sensor size=60.0x40.0mm`.

The following `sensor.bs` script starts from the same new board. To continue by hand, use **ADD PART**, **PLACE** and **ADD NET** twice each. Clear each suggestion with Ctrl+U and type only the arguments after the command name. Dimensions and coordinates are in mm. Orthogonal rotations are 0, 90, 180 or 270 degrees. The final placement argument selects `top` or `bottom`.

Run `eda_doc_erc` from the command palette, then click **ROUTE** and **BOARD DRC**. Check `query eda_doc` again. Use **SAVE AS** to write `sensor.bspcb2`. In a file prompt, use Backspace to edit the suggested path.

```text
switch_mode eda
eda_doc_new sensor 60 40
eda_doc_add_comp R1 0805 10k 1 2
eda_doc_add_comp R2 0805 22k 1 2
eda_doc_place R1 15 20 0 top
eda_doc_place R2 40 20 0 top
eda_doc_add_net MID R1.2 R2.1
eda_doc_add_net LOOP R1.1 R2.2
eda_doc_erc
eda_doc_route
eda_doc_drc
query eda_doc
eda_doc_save sensor.bspcb2
eda_doc_export sensor-review
eda_doc_verify sensor-review
```

Expect two placements, two nets, six traces, no vias, `erc=ok` and `drc=0`. ERC checks the schematic. DRC checks routing and board constraints. Moving or rotating a part can invalidate its routes. Reroute and check again. **OPEN BOARD** reads the saved document. Use `project_save_as` when you want a named Studio project.

**GERBER** uses the authored board when one is open and falls back to the grid otherwise. Confirm `query eda_doc` names your board first. The explicit `eda_doc_export` requires an open document and a new folder. Look for `board.bspcb2`, nine Gerber X2 layers, `drills_pth.drl`, `drills_npth.drl`, `bom.csv`, `centroid.csv` and `manifest.txt`. Compare the saved board with the exported board. `eda_doc_verify` checks files and their internal consistency. It cannot validate the footprint library.

For a comparative heat estimate, run `heat-study.bs` after `sensor.bs`.

```text
switch_mode eda
eda_doc_open sensor.bspcb2
project_save_as heat.bssession
eda_live_thermal left R1=0.6:0.6 R2=0.02:0.6 @MID=0.1 @LOOP=0
eda_live_thermal right R1=0.02:0.6 R2=0.6:0.6 @MID=0.1 @LOOP=0
project_save
```

Component arguments give watts and height in mm. Supply each component. Net arguments give amperes. Omitted net currents default to zero. Compare `thermal_hotspots.json` and `drc_report.json` under `heat_artifacts/live/eda/left/` and `right/`. Check that both `board_sha256` values in the script reply match the saved `sensor.bspcb2`. Each exported `board.json` includes the chosen loads and has its own digest. Under `power_w` check `components` (0.620 W) and `total` (about 0.62044 W including trace heating). Look for the hot region to move from R1 toward R2.

**Both runs should report `passed=false`.** Routing, current capacity and enclosure checks pass in this example. The temperature check fails, with modelled peaks near 152 °C. This two-dimensional estimate assigns the full specified current to **every** segment of each net, assumes no branch-current solution and omits heat transfer through vias.

## Keep the map origin with the terrain

### Work with your own raster

Save the current level first. In Geo Studio choose **IMPORT** and select a GeoTIFF elevation raster. This path needs the native GDAL and PROJ libraries and their data. Check the reported coordinate reference system (CRS), grid size and height assumption. **OVERLAY** (or **FILES** → **Add Geo overlay**) lets you add an OpenStreetMap (`.osm`), GeoJSON or GeoPackage file onto the open imported terrain; a damaged, empty or non-overlapping file reports an error and leaves the open map unchanged. **REAL GEOTIFF** loads a bundled example dataset on disk. Its mountain names and geographic frame accompany synthetic data.

With imported terrain open, **SHEET** lets you set a custom map title, subtitle, data credit and export resolution (300 dpi by default; when no custom title is set, Studio uses the open project or scene name). **EXPORT PRINT MAP (.SVG + .PNG)** asks for a destination path and writes both an A4 Landscape SVG in physical millimetres (with all lettering stored as Inter vector outlines) and a companion anti-aliased PNG at the chosen resolution using the imported terrain and its deduplicated overlays. The sheet includes a stated paper size, a true 1:N scale matching the drawn scale bar and page millimetres, labelled major contours, a legend for the classes drawn, a WGS84 graticule grid, a north arrow and a data credit line. Any file write failure is reported instead of ignored.

The importer uses raw metres. An absent unit is labelled as an assumption. A declared unit such as feet, a scale other than 1 or a nonzero offset calls for an independently prepared metre raster. Keep the original and document the conversion. The diagnostic raw and calibrated ranges do not imply that a conversion was applied.

The game handoff resamples the outer cell centres onto **65 × 65 samples** with the longer horizontal side fitted to 96 m and the shorter side scaled to preserve the raster's aspect ratio (recorded as `world_size_z` in `BSLEVEL 1` for non-square terrain; older saved square levels open unchanged). In the game, X runs east, increasing Z runs south and Y carries elevation with zero datum offset. Missing grid samples can be filled from neighbours. Keep the raster, its reference information and the project alongside the exported level. `BSLEVEL 1` alone cannot reconstruct the survey frame.

### Check an export against a known file

For a source example, copy `domains/geo/gis-core/test_data/mt_rainier_patch_utm10n.tif` into your working folder. Run `map.bs` in a fresh session.

```text
switch_mode geo
project_save_as map.bssession
geo_live_terrain ridge mt_rainier_patch_utm10n.tif
project_save
```

Under `map_artifacts/live/geo/ridge/` expect `ridge_terrain.obj`, `ridge_relief.png`, `ridge_profile.csv` and `ridge_metadata.json`. The example raster has 65 × 65 cells, 30 m spacing and CRS `EPSG:32610`. Check a 1,920 m span between the first and last sample centres in the mesh. The OBJ uses local X east, Y north and Z up, with the southwest sample at horizontal (0, 0). The source file's lower-left outer corner is (595600, 5181050) m. Add half a cell on each axis to locate that first centre in the map frame.

This live export requires a supported projected metre grid with square pixels, 2 to 256 cells per edge and no NODATA holes. An import that works for the game can therefore fail here. Explicitly naming a TIFF selects it for that run only. Expect `identity=file` and compare `source_sha256` in the reply with the original TIFF. With no path, `geo_live_terrain ridge` first uses a remembered import if present. Check `identity` in the reply.

- `cache` means the imported snapshot. It can still work with the source offline.
- `verified` means a reopened file agrees with its saved reference. `legacy_unverified` means an older reference lacks the original digest.
- If the source changed, restore the original bytes or import the intended replacement and save again. An F7 result marked `refreshed` still needs reimport to update the saved reference.

### Recognise the two synthetic examples

**PRESET** and **ELEV SCALE** control a generated landscape. **APPLY DEM -> TERRAIN + BSLEVEL** replaces the level from that preset (clearing any open imported print map) and writes `geo-terrain.bslevel` in scratch. With no imported terrain open, **EXPORT CONTOUR MAP (.SVG)** writes `<preset>_map.svg` from the preset. The map generator uses a 33 × 33 grid with 30 m cells and a synthetic geographic anchor.

With **no** remembered import and no filename, `geo_live_terrain` uses a different 33 × 33 generator with 10 m spacing. Look for `origin=synthetic` and `cellsize_m=10`. Its projected anchor is illustrative. Changing the relief scale leaves the horizontal spacing alone. Read each saved artifact's own spacing, including older outputs.

## Test a level and save the right copy

Use this text as `crossing.bslevel` for the following checks.

```text
BSLEVEL 1
world,crossing,96,10,0,1,12
entity,1,spawn,entry,0,1,12,0,0
entity,2,crystal,exit,0,1,-12,0,0
entity,3,prop,post,0,1,0,0,0
entity,4,drone,watch,24,1,-27,0,5
```

The world row gives the name, field width, height scale and spawn XYZ. Each entity has a unique positive ID, type, name, XYZ, yaw and speed. A level can also contain a biome, sampled heights and brush stamps. This example has no sampled heights. The world spawn can be separate from a marker in an imported level. An independent spawn stays independent when you edit the marker. A fresh Studio level starts from its first spawn marker or the ground at the centre.

1. Run `broadsword-studio --level crossing.bslevel` and choose Geo Studio. With the terrain visible and no text prompt open, **B** cycles **ORBIT**, **SCULPT**, **CRYSTAL**, **DRONE**, **SPAWN** and **PROP**. Click terrain to place the selected object. **S** toggles sculpting. Use the left button to raise and the right button to lower.
2. **P** starts or stops the general Studio playtest. Use W/X for forward/back and A/D to strafe relative to the camera. You can also start with `broadsword-studio --level crossing.bslevel --play`. This preview checks pickups within 3 m in the horizontal plane. It can pass through a prop that stops the runtime player.
3. Stop play. Use **FILES** → **Export Level** to choose `crossing-edit.bslevel`. Reopen it with `--level` and compare the spawn, entities and edited ground. A project save or recovery session omits the general level. Save the level separately.
4. In the terrain editor Ctrl+L writes `studio-level.bslevel` in scratch and Ctrl+Shift+L loads that slot. A first quick copy can become the saved level. Quick copies leave a different named file untouched. **F5** launches the sibling `broadsword-game` with a separate scratch play copy. If launch fails, Studio reports where it wrote the copy.

Studio previews 128 × 128 cells with a procedural base scale of 14. The standalone runner uses 64 × 64 and a base scale of 10. Both use a 96 m field even when other dimensions are retained in a file. A stored sampled grid provides shared ground data, subject to resampling. Legacy stamps can saturate heights at −8 or 36 m. Studio refuses a new brush footprint if an affected out-of-range sample would jump to a limit. Preserve the original and check the whole footprint before retrying.

## Choose how to run the game

| Route | What to look for |
| --- | --- |
| Image and Texture Studio, **GAME VIEW** | The paint revision on a dedicated runner. Painting here tests appearance independently of the terrain editor. |
| `broadsword-game --level crossing.bslevel` | Interactive movement and prop contact. Use WASD, Shift to sprint, Space to jump, Q/E to turn, R to reset, M for mute and Esc to exit. The loose file can reload while playing. With no arguments or `--campaign` the game opens its three-stage campaign. Press N to cycle between stages. |
| `dcc_live_bundle` | A navigation snapshot and recorded simulation check for a supported level. |
| **PKG GAME [F8]** or `--package-game` | A folder with assets, the player and a launcher that opens the level. |
| **EXPORT GAME** in Habit | A playable collection route with a saved input recording and pinned artwork. |

In the standalone game, follow the diamond on the compass toward the nearest remaining crystal. The distance measures horizontal separation in metres. A crystal on a ledge can still require a jump. The clock holds the time of the last pickup after **MISSION COMPLETE**. Press **R** to retry the same route. In the campaign, **N** also lets you switch stages before finishing one.

The chase camera shortens its reach at a ridge and eases back as the ground clears. It checks terrain along the sightline. A tree or building can still hide the runner. Turn the camera to regain a clear view. The distant hills, grasses and loose stones are scenery. The level boundary and collision surfaces stay tied to the authored play area.

With the loose level, approach the post and walk around it to the crystal. The runner accelerates, follows ground, resolves collisions and uses a 2.4 m three-dimensional collection radius. A general level missing crystals or patrols can receive defaults. Patrol speed has a 3.5 m/s floor and navigation may clear corridors. Check actual movement, contact and score separately from preview.

For an automatic check run `broadsword-game --campaign --smoke-frames 120`. Read the score, distance, moving drones and window backend. `headless` means the test used no visible window. Replacing `--campaign` with `--level crossing.bslevel` can fail with `crystal score 0 < 1` because automatic movement can stall at the post. The manifest check below only requires some movement and rendered geometry. It can pass with zero pickups.

For a repeatable rendering comparison, build the `campaign_frames` example in the `game-runtime` crate with the release profile. Run it with a new output directory as its only argument. It walks, jumps and turns through each biome, then reports the median, 95th percentile and slowest of 60 software renders at 1280 × 720 per stage. Compare the nine PNGs at the same frame numbers. Timings exclude simulation, setup, PNG encoding and window presentation. Measure input latency and display timing separately on the target machine.

### Inspect a live bundle

Save `bundle.bs` and run `broadsword-studio --level crossing.bslevel --script bundle.bs`.

```text
project_save_as crossing.bssession
dcc_live_bundle crossing 24
project_save
```

In `crossing_artifacts/live/game/crossing/` compare the spawn, coordinates and four entities in `level.bslevel` with the input. Studio writes decimal values to six places, so the file digest can change. Use `bundle_manifest.json` to check the exported files and `replay_report.json` to inspect the run. `runtime.bswgame` contains a flat runtime snapshot and navigation. `input_tape.bswtape` records the separate runner built from the level. The 24 ticks here exercise forward input. Look for `nav_reachable=true`, `bit_exact_match=true`, about 6.56 m of player movement and a final Z near 5.44 m. This route requires one matching spawn marker and **rejects sampled heightfields**. Keep your sampled level intact and use the loose level route for it.

A matching replay checksum has limited scope. Entity allocation after deletions can differ after restoring a snapshot. State deltas omit world settings such as gravity and navigation. Keep the source level and inputs for a fresh run.

### Move and check a generic package

Use a matching `broadsword-game` beside Studio. Choose **FILES** → **Export game to folder** in Geo or DCC and select a new or empty directory. **F8** targets `studio_game_pkg` in scratch. The command palette and scripts use `package_game folder`. The standalone command is `broadsword-studio --level crossing.bslevel --package-game crossing-game`. For a silent check, save `silent.bssession` with `BSSESSION 1` on the first line and `audio_muted=1,1,1,1` on the next. Add `--session silent.bssession` to the command. This writes a WAV with silent samples. Use a new folder to keep an earlier package. In the window check F9 for completion. A background job can reflect an earlier captured scene, so compare the exported level with your latest edit.

**Check the selected mesh before sharing.** A visible imported GLB travels byte for byte, including hidden nodes and embedded extras. An OBJ conversion uses zero UVs. With no selected import the exporter builds the painted character. The WAV comes from the pattern. The session included here contains settings only. Inspect `assets/` for `level.bslevel`, `hero_character.glb`, `hero_albedo.png`, `soundtrack.wav` and `session.bssession`. Also check `export_manifest.json`, `PACKAGE_MANIFEST.txt`, the executable and the launcher. Check for `is_authored_scene` set to true and `is_demo_fallback` set to false. In the exported level confirm the width of 96 m, height scale of 10 and spawn (0, 1, 12). Older builds could replace that scale with the preview value of 14.

Move the complete folder and run its launcher from another directory. On Linux use `./crossing-game/launch_playtest.sh`. In PowerShell use `.\crossing-game\launch_playtest.bat`. The launcher checks every packaged file and opens the level for play. Add `--smoke-frames 60` to run an automatic check without a window instead. Older packages always ran an eight-frame check. You can also run `broadsword-game --manifest crossing-game/export_manifest.json --smoke-frames 60` with a matching trusted player. Expect `manifest_verified=true`, `level=crossing`, four entities and asset hashes. Restore a missing or changed file from the same export or rebuild into another folder.

The automatic check decodes the GLB, PNG and WAV and steps the level. The game window plays the exported level with the built-in runner and sound effects. It does not show the packaged GLB or play the packaged WAV yet. Check the window, input and sound on the destination system.

On Linux the package includes `libSDL3.so.0` and `SDL3-LICENSE.txt`, and the launcher uses that copy. The other PC needs no SDL3 installed. It still needs a desktop session, x86-64 and a C library at least as new as the one the player was built with. If Studio cannot find SDL3 while exporting, the export message says so and the other PC must supply SDL3.

## Finish and move a Habit trail

### Save a short run

Create a local folder named `trail-folder`. Start with `broadsword-studio --trails trail-folder`. This opens a blank editor. **OPEN LAST** reads the highest numbered `trail-###` and checks its contents. A damaged latest copy needs attention even when earlier copies are intact. Entering from Image and Texture Studio via **GAME VIEW** and **LEVEL EDITOR** without `--trails` uses temporary scratch storage and leaves persistent game export unavailable.

1. Choose **BACK TO PREVIEW**. Use **NODE+** to apply the material graph, or paint the runner and commit it with **DB**. Return through **LEVEL EDITOR**. Toggle **GAME VIEW** on if the editor button is hidden.
2. Choose **SPAWN** and click five cells below the central cross. Check X 0 m and Z 10 m. Choose **CRYSTAL** and click the centre. The 2 m grid runs from −44 to +44 m. North is −Z. Leave room to walk between the two marks.
3. Choose **PLAY**. Hold W or use **STEP FORWARD** to reach the crystal. Expect **Crystals 1/1** and a completion message. Use **STOP PLAY**, then **SAVE COPY**. Look for `trail-folder/trail-001/` containing `level.habit`, `art.bssession`, `hashes.txt` and `run.txt`. You can also save an unfinished field. It needs a spawn and at least one reachable crystal. A copy without a completed recording lacks `run.txt`.
4. Reopen the folder and choose **OPEN LAST**. Check **RUN SAVED** and **ARTWORK PINNED**. For longer courses use WASD to move, Q/E to turn, Space to jump and Shift to sprint after the first crystal. M mutes monitoring. Complete the course within 3,600 ticks at 60 Hz.

**Controller support depends on where you play.** In the Studio trail editor on Windows, Pad 1 means the first XInput controller. Use the left stick or D-pad, A to jump, B to sprint and the shoulders to turn. On Linux use the keyboard or **STEP FORWARD** in this editor. The separate game window can receive SDL3 controller events on Linux. There the south button jumps, the west button sprints and the shoulders turn. Test the actual controller before relying on the button labels.

The first play or save pins the runner artwork. Later changes to the canvas leave that runner alone. A saved copy retains supported self-contained material graphs. For a linked graph, look for the message that Studio saved pixels. Keep the original project and material library to edit the graph. The trail artwork file has a 128 KiB limit.

Use **PROP**, **RAISE 0.5 M** and **ERASE** to change the route. Each grid cell takes one mark and the grid accepts 64 marks. Placing a spawn in another free cell moves it. **UNDO** and **REDO** cover placements and edits to biome, prefabs, rules and effects. A change invalidates the completed run even after undo. Replay and save a new copy, or reopen the saved trail to recover its verified recording.

### Verify the standalone player

1. Put your existing `master.wav` in `trail-folder/` beside the numbered directories. Use a regular stereo PCM16 WAV at 44.1 or 48 kHz, up to 60 seconds. The 48 kHz route needs native FFmpeg for resampling. The editor can monitor effects alone. Export requires the master.
2. With a matching `habit-player` installed beside Studio, stop play, save the completed run and choose **EXPORT GAME**. For slot 001 expect `game-001`. A changed trail, different latest slot or change during packing can interrupt export. Review the files, then use **OPEN LAST** to refresh the saved copy. If the game folder already exists, use **SAVE COPY** for another slot.
3. Move the complete game directory. Check for the player, `level.habit`, `hero.rgba`, `hero.pin`, `geometry.mesh`, `controls.txt`, `music.s16le` and `manifest.sha256`. Use your trusted installed player to run `habit-player --verify game-001` from the new parent directory. Verification compares the included player with the installed executable and replays the controls.
4. Run `./game-001/habit-player --replay capture` on Linux or `.\game-001\habit-player.exe --replay capture` in PowerShell. Use an unused capture directory. Compare `score=1/1`, pickup ticks, total ticks and position to the verification reply. Check `first.bgra` and `final.bgra` as 1280 × 720 BGRA frames. `mix.s16le` is raw stereo PCM at 44.1 kHz with 735 stereo frames per tick. A short master loops. Run the included player without arguments for interactive play.

**Keep the formats separate.** `habit-player pack SOURCE NEW_DIR` takes prepared portable inputs, such as those from the [brief example](../../../domains/game/game-editor/examples/brief_level/README.md). A numbered Studio trail is an editor save. The automation tools `habit.build_level` and `habit.playtest_level` use their own brief directory with a playable `level.bslevel`, `level.habit`, hero pixels and recorded input.

## Compare a timed drive and a two-car run

Use `crash-race-cli` for the following terminal checks. Some diagnostic messages use the name `crash-sim`. From `domains/physics/crash-sim/scenarios/` copy `car_basic.bsn` and `tracks/oval.track` into your working folder. The car file contains wheels and named front and rear groups. The track file provides the centreline and lap gates.

### Prepare the input

Use LF line endings, including on Windows. A row holds time in seconds, throttle, brake and steering. Begin at zero seconds and increase the time on every row. Use −1 to 1 for throttle and steering and 0 to 1 for brake. The two-car modes need control values expressible in thousandths.

Save `host.input`.

```text
0 0.5 0 0
3.50 0 0 0
6 0 0 0
```

Save `guest.input`.

```text
0 0 0 0
0.20 0.45 0 0
3.70 0 0 0
6 0 0 0
```

### Run and inspect the two results

```console
crash-race-cli --body car_basic.bsn --track oval.track --grid-slot 1 --grid-gap 10 --input host.input
crash-race-cli --body car_basic.bsn --track oval.track --grid-gap 10 --duration 6 --input host.input --input2 guest.input --net-delay 6 --net-hash-every 100
```

The single car starts in slot 1 with a 10 m grid gap and runs to the last timestamp. Check the track name, final position, `laps_valid`, `laps_invalid` and `best_lap_s`. In this short drive expect zero valid laps and a final X near 14.92 m. To stream the same inputs from standard input, replace `--input host.input` with `--live` and close the stream at the end. Add `--trajectory-v2` for time and position rows per node. Omit `--duration` in this mode.

The second command runs **both cars locally**. Over six seconds it advances 600 ticks at 100 Hz, with six ticks of input delay. Look for six `hash tick=` lines from tick 99 through tick 599, then a final state for each car. Repeat unchanged and compare the hashes. Next change the guest's throttle to zero and run again. Car 2 should stay near X −30 m, compared with about −0.62 m on the first run. The input delay also explains why the paired car 1 can differ from the single drive.

### Choose another race mode

- **Local two-process check.** In each process start from the second command, remove `--input2 guest.input` and add `--net-timeout 5 --net-connect-timeout 5 --net-seed 42`. Add `--host 127.0.0.1:0` on the host. Start the guest promptly with `--input guest.input` in place of `--input host.input` and `--join` followed by the host's announced address and port. Match all six hashes against the local run. A timeout or disagreement can stop the race at the last confirmed interval. Loopback tests leave Internet gameplay untested.
- **AI drivers.** Use `--body` and `--track` with `--ai` (1 to 3 cars), `--laps` (1 to 10), `--time-limit` in seconds, `--grid-gap` in metres and `--ai-params` with a driver parameter file. `--save-inputs` takes a filename prefix. Choose a fresh prefix. A successful race requires every car to finish and zero wall and near-contact substeps. For one lap, copy `sprint/ai.params` from the scenarios directory, keeping the subdirectory. Run `crash-race-cli --body car_basic.bsn --track oval.track --ai 1 --laps 1 --time-limit 60 --grid-gap 8 --ai-params sprint/ai.params --save-inputs driver`. Expect one valid lap, `finished=1` and `driver1.input`.
- **Menu.** Run `crash-race-cli --shell --data menu --today 2026-01-15 --shell-car car_basic.bsn --shell-track oval.track`. The separate `crash-shell` accepts the same menu arguments, including `--shell`. Use one event per line, such as `up`, `down`, `select`, `back`, `pause` or `finished none`. Press Enter after each of three `select` lines to reach `action start_race`. This hands the selection to a caller. The menu can store `settings.txt` and `best.save` under `menu/`. For the separate automation interface see `crash-race-cli agent --help`.
- **Player against AI.** The standalone programs `sprint` and `pass` run short races from the front and rear respectively. `heat` counts laps. `derby` uses a walled arena. Supply `--body`, `--ai`, `--ai-params`, `--duration` and either `--input` or `--live`. In these programs live input is **three** values per observation, `throttle brake steer`, without a timestamp. Use `--track` and `--grid-gap` for the track programs, plus `--laps` for `heat`. Use `--arena` for `derby`.

For the four player programs, copy the matching scenarios subdirectory. Use `--body car_basic.bsn`, the row's `--ai`, `--duration` and `--input` values, and `--ai-params` followed by the subdirectory's `ai.params` file. The first three rows also need `--track oval.track --grid-gap 8`.

| Program | `--ai` | `--duration` (s) | `--input` | Extra arguments | Inspect |
| --- | --- | --- | --- | --- | --- |
| `sprint` | 2 | 8 | `sprint/throttle.input` | None | Progress, speed and contacts |
| `pass` | 1 | 10 | `pass/late.input` | None | Front and rear progress and track position |
| `heat` | 2 | 6 | `heat/brake.input` | `--laps 1` | The flag can end a run without a valid lap |
| `derby` | 3 | 3 | `derby/player.input` | `--arena derby/arena.bsn` | Crumple, broken beams and elimination |

These runs produce text and numerical results. The separate track mesh generator can build infinite barrier planes. The default race does not use that mesh. A timed centreline crossing gives no evidence of contact with finite roadside walls.

## Read the physics demonstrations

Run `physics.bs` to inspect the built-in scenes. The words `contacts`, `block`, `plume`, `oval` and `export` name outputs. For example, the race demonstration uses its built-in course even when `oval.track` is present.

```text
project_save_as physics.bssession
physics_sandbox contacts 60
destruction_fracture_bridge block
fluid_sim_bridge plume smoke
crash_race_bridge oval
crash_io_bridge export
project_save
```

The sandbox returns a report at `physics://sandbox/contacts/report.json` in the asset database. Check 60 steps, 143 contacts and the hash of quantized state. For the other commands, resolve the reported paths under `physics_artifacts/`.

| Folder | What to check |
| --- | --- |
| `fracture/` | Compare the preview with the report. Expect eight chunks, six islands, zero reported mass error and `settled=true`. A second argument after the name changes impact speed in m/s. |
| `fluid/` | Inspect the plume preview, metrics and divergence check. Expect eight steps over 0.16 s. For a different example use a fresh name and choose `fire`, `flip` or `sph`. The latter two are dam breaks. |
| `race/oval/` | Compare `race_telemetry.json`, `race_summary.png` and `delivery_manifest.json`. Expect four cars and two incidents. Cars follow a speed profile along the centreline. Scripted incidents use a barrier impact model. `replay_exact` compares telemetry from two runs. |
| `crash_io/` | Inspect the `.bsn` body, `.rpl` replay, trajectory CSV, deformed glTF and verification report. Expect 12 nodes, 42 beams and 26 samples. Body text round-trip and simulated replay are separate comparisons. |

The provider examples also have distinct scopes. `builtin_pgs` and `rigid_bodies` perform a rigid-body drop. `nedo_soft_body` runs a cloth example. `pure_xpbd` checks a profile. None of these actions automatically simulates an arbitrary open part or game scene.

**Treat crash results as experimental.** Repeatability checks software behaviour. Physical accuracy needs separate evidence for the exact model, input, time step and measured quantity. The [reference pulses](../../../domains/physics/crash-sim/validation/README.md) use test A (7504) for calibration and test B (7751) as a check. B has already been examined. In the [recorded node-beam comparison](../../../domains/physics/crash-sim/validation/CALIBRATION.md) the B score was 0.4244, a failure. The [M5 study](../../../domains/physics/crash-sim/docs/STAGE6-M4-M5.md) found no passing grid point on A. Halving the time step changed the reported pulse duration by about 67.5% against a 2% criterion. Those findings belong to those models. A replay match, a different solver's test or a race result cannot establish vehicle safety or design fitness.

## Rename and check unused code

In the Dev workspace, save your work, put the cursor on a function, struct or method name and select **REVIEW RENAME**. Type the current name, then the new one. Studio asks rust-analyzer which uses belong to that item and shows each change before writing. It works in the background and shows its progress; **ESC** cancels, and a file saved while it runs refuses the preview. If a use cannot be checked, the rename is refused and says why.

A large workspace needs several gigabytes. When too little memory is free, Studio does not start rust-analyzer, or stops it, and says so. Close other programs and try again.

Install it with `rustup component add rust-analyzer rust-src`. Without rust-analyzer, Studio says the rename is unverified. Pressing ENTER again builds a syntax-only preview that matches by name. It can list unrelated locals and methods, so check every line.

**DEAD CODE (WORKSPACE)** builds the workspace in the background and lists unused items with file and line. **JMP** opens the first one. Use it only on code you trust, because build scripts and proc macros run.

