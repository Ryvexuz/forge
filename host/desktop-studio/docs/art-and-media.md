# Paint a texture, inspect a scene and deliver a cut

Choose a studio in the top row. **FILES** or **F9** shows its jobs and file actions. At path prompts, **Down** opens the file list, **Enter** accepts and **Esc** backs out one level.

For commands, press **Ctrl+Shift+P**, type the command name and press **Enter**. For `query viewport`, choose `query` first, then enter `viewport` at the argument prompt. Run each script from a fresh folder containing copies of your inputs. Relative paths start there. Double-quote paths with spaces. On Windows use `broadsword-studio.exe`.

## Paint at the size you want to keep

1. In **IMAGE**, choose **IMPORT** before adding layers. Try a 128 × 128 PNG. The first import sets the size. Transparent areas reveal **Base**, a scaled copy of the 64 × 64 paint canvas. Later imports use the retained size, even with layers hidden. Match it to avoid clipping.
2. Choose **+LYR**, click **COLOR** to cycle colors and drag in the square at left. The **-** and **+** buttons resize the brush. **ERS** toggles the eraser. Select layers with **<** and **>**. Click **VIS** or **HID** to compare.
3. **Ctrl+Z** and **Ctrl+Y** step through strokes and imports. The `image_import_undo` command removes the latest imported layer including its paint. Save with **Ctrl+Shift+S**. Reopen the `.bssession` with **Ctrl+O** and check visibility.

**LYR** switches between layers and the small canvas. Using it before **IMPORT** creates a 256 × 256 document. Watch for **SCALED PREVIEW**. Click **CH:ALBEDO** to cycle previews. **NORMAL** and **ORM** estimate detail from brightness.

| Goal | Control and result |
| --- | --- |
| Copy visible layers to the small canvas | **SYNC -> 64x64** |
| Save a small texture | **PNG** writes `hero_albedo.png` in scratch. **F9 → Export Image PNG** lets you choose a path. Both sync active layers first and save 64 × 64 pixels. |
| Check paint on a character | **3D HERO** previews it. **F9 → Export Hero GLB** creates a generated character with the small texture. |

### Bake material maps at layer resolution

Save `art.bs` beside `plate.png` and run `broadsword-studio --script art.bs`.

```text
image_import plate.png
project_save_as Cover.bssession
image_live_pbr cloth 0=albedo 1=albedo
project_save
```

Look for `albedo.png`, `normal.png`, `orm.png` and `material_set.json` under `Cover_artifacts/live/image/cloth/`. Confirm the maps match the input size. Each dimension must be a power of two from 4 through 2048. The final save keeps the project’s record of these files. In the window, wait for the bake to finish in **F9** before saving.

Layer rows show index, opacity, mask and default channel. `auto` uses the layer name. The script assigns both layers to albedo for this bake only. Baking uses retained layers even with **LYR** off, or the small canvas if no layers exist.

Albedo uses sRGB. Normal and ORM use linear data (`LIN`). ORM packs occlusion, roughness and metallic into red, green and blue. Studio reads PNG and JPEG as sRGB, applying supported EXIF orientation. It treats the first OpenEXR layer as premultiplied linear data.

Convert other formats first. If import or save fails, try a smaller image. Limits include 4096 pixels per side, 64 layers and 256 occupied pixel tiles of 256 × 256 pixels across the stack. In a `.bssession`, studio documents share an 8 MiB encoded budget. For larger editable images, [save a `.bsproject`](first-project.md#save-a-larger-project-and-move-it-to-another-machine) before importing. Image dimensions, layers and tile counts still apply.

## Check the object and lighting

**DCC → IMPORT** opens a GLB. **F9 → Import OBJ Mesh** loads OBJ geometry. **OPEN** and **SAVE AS** handle editable `.model` files. Try **NEW BUILDING** and **SHOW MODEL** for a generated building.

Read the GLB import notice. You see the first primitive of the first mesh in local metres. Studio reads triangles, positions, normals and vertex RGB, supplying missing normals and colors. It omits scene transforms, instances, other primitives, authored UVs, textures, materials and animation.

Keep the source. Studio accepts GLBs up to 128 MiB. A project embeds the original GLB bytes as base64 or OBJ vertices and faces when they fit. If Save reports an omitted mesh, reimport on reopen or simplify the asset.

For the levels of a game, bring models into the project instead: **Bring In Files…** in **Project**, or drop the files on the window. FBX and OBJ become GLB on the way, with skeletons, movements, materials and pictures, and Studio says what did not come along. When the original changes later, select the file and choose **Bring In Again**: the new version takes the place of the old one in every level, and Undo brings the old one back. With nothing selected, the details list everything that has changed outside of the project. [Models from other programs](../../../platform/model-import/README.md) lists what is read.

1. Close overlays. **F** resets the camera. **T** toggles path tracing. **C** cycles **BEAUTY**, **ALBEDO** and **NORMAL**. Check **ACES2.0** or **FILMIC**, exposure and sample count in the **PATHTRACED** header. **E** raises exposure by 0.25 EV and **Shift+E** lowers it.
2. Check `query viewport`. It reports the tracer’s scene. Tracing without a project mesh shows a built-in showcase. `scene=none` can appear while CPU Preview shows your mesh. In path tracing, left-click with the orbit tool to check the picked name and ID.
3. In **F9**, **EXR LIGHT** loads a linear panorama up to 4096 × 2048 and 128 MiB. Use **DEFAULT LIGHT** to reset.
4. With a mesh, hero or model visible, **IMAGE MAT** reads visible layers named for normal, roughness, metallic and coat using generated coordinates. Other layers contribute roughness and metallic defaults. Painted albedo stays separate. **LOOKDEV MAT** takes the material of the stage part with the most indices. Both commands apply one material across the scene. Reset with **DEFAULT MAT**.

A notice above the statistics identifies GPU single-pass or CPU fallback. Mesh tracing requires a GPU viewport. In CPU Preview, keep working with tracing off. Simplify meshes over 500,000 triangles or your adapter’s lower limit.

The background still API accepts a frozen tracing scene without a project mesh. In lit Beauty Preview it accepts an editable model or bare terrain and uses diffuse shading with averaged face colors. Imported meshes, heroes and instances fall outside this route.

### Check the DCC stage separately

**SCRUB +** advances the rig. **USD INSP** checks the named stage or tries a sample from the Forge source tree if unnamed. Read the DCC status below the buttons. `proxy` marks generated rig geometry and `material proxy` indicates substitute shading. For `missing` or `changed`, restore the originals and reopen.

**LOOKDEV** renders the selected stage subject to `dcc_stage_lookdev.png` in scratch at up to 128 × 128, one sample per pixel.

## Save a take and export sound

1. In **AUDIO → DAW V2**, choose **F9 → Import WAV**. Try short speech in mono or stereo PCM at 8, 16, 24 or 32 bits, or 32-bit float, up to 384 kHz. Imports start at zero and convert to 48 kHz stereo PCM16. Check each track with **NEXT TRACK**, **MUTE TRK**, **-3 DB** and **+3 DB**.
2. **PLAY OFFLINE** processes one second without a device. **PLAY LIVE** uses SDL on Linux and WinMM on Windows. Windows playback position is estimated. Run `query daw` after startup. `playback=starting` can change to `playback=failed` with a device error. Check the default output or export a WAV.
3. On Linux, **RECORD** captures from the playhead. Watch for elapsed time. Use **STOP REC** or **KEEP TAKE** when offered. Check for lost frames or early termination before switching songs. On Windows, import a WAV.
4. Choose **F9 → Save song as** for a `.daw`. **Export master WAV** writes the mix. **Export stems to folder** writes `master.wav`, individual stems and `song.daw` into a new folder. Wait for any running bounce.

**WAV -> DB** stores the Audio pattern internally. **BOUNCE WAV** stores the DAW master internally. **SCAN CLAP** loads plug-in binaries. Use it only for plug-ins you trust.

**If Save Project reports an embedding error**, keep the song open. Standalone songs allow ten minutes and 160 MiB. Embedding allows 2 MiB of song bytes, about 10.9 seconds of total stereo source audio before metadata. A 12-second take exceeds it. Save a separate `.daw`, verify it in a second Studio window, choose **BACK TO PATTERN** in the first window, then save the remaining project. **F9 → Open song** restores the separate file.

## Bind picture and sound to a cut

In **MEDIA**, select a clip with **CLIP>** and choose **IMPORT**. Video fits the first picture stream on black. Bind sound separately to an audio clip, even from the same file. Use **-** and **+** beside **LEN** and **DB** for duration and gain. Trim to 0.5–12 seconds. **SPLIT** preserves the source position. Short sources hold the last picture or fall silent.

The default streaming preview is 768 × 432 at 24 fps. Use SDR footage. Untagged video defaults to limited-range BT.709 except MJPEG, which defaults to full-range BT.601. Studio refuses PQ and HLG video. If a video clip reports that it has no decodable picture track, check that you selected a video file.

Check the bound count in the footer. Unbound clips use generated pictures or tones. Projects remember paths. A missing source can still count as bound and stop a short export even when it falls outside the requested range. Run `media_footage` and check each path. Restore offline files or bind replacements and resave. Rebinding starts at the file’s beginning.

### Check three frames before a full export

Use two local SDR videos and two WAVs. Choose a first shot and voice recording with distinctive content around half a second. Save `cut.bs` and run `broadsword-studio --script cut.bs`. Use Studio’s FFmpeg tools with `libopenh264` and `ffprobe`.

```text
media_bind 1 shot.mp4
media_bind 2 wide.mp4
media_bind 3 voice.wav
media_bind 4 tail.wav
media_footage
project_save_as Cut.bssession
media_deliver check-pcm.mov 12 15
media_deliver check-aac.mp4 12 15
```

On a fresh timeline the second shot enters at 4.5 seconds and the second audio clip at 11 seconds. Both files should show `shot.mp4` with `voice.wav` at −4 dB. The range starts at 0.5 seconds and ends just before frame 15.

Inspect `check-pcm.manifest.json` and `check-aac.manifest.json`. Expect `frame_count` of 3, `audio_sample_count` of 6,000 stereo frames at 48 kHz and a duration of 0.125 seconds for each stream. The manifest names come from the movie names without extensions, so use different stems. Omit both frame numbers for the full edit.

| Choose | Result |
| --- | --- |
| **MP4** or **MP4 AS** | Two-second 1280 × 720 viewport reel from the playhead, 30 frames at 15 fps. The Audio pattern starts at zero with 22,050 Hz stereo AAC. **MP4 AS** lets you choose the path. |
| `media_deliver` | Timeline cut and clip mix, 3840 × 2160 H.264 at 24 fps, limited-range BT.709. MOV carries PCM16 and MP4 carries AAC at a target of 256 kbit/s. This route omits the workspace grade, display transform and title. |
| `media_live_delivery reel` | Open `Cut.bssession`, run the command, wait for completion in **F9** and save. The program must last 1–120 seconds and have measurable sound. The contact sheet includes the grade, display transform and any visible title set through the workspace API. |
| **EDL AS** | Edit list. Bound footage preserves source offsets at the workspace rate. A fully generated list uses 30 fps. |

For `media_live_delivery reel`, check `Cut_artifacts/live/media/reel/` for `reel.edl`, `reel_mix.wav`, `reel_poster.png` and `reel_delivery.json`. The mix targets −23 LUFS with a true-peak ceiling of −1 dBTP. Check the measured loudness and `peak_limited` in the JSON.

On failure, keep any reported recovery copy and retry with fresh destinations. Files written by earlier script lines remain on disk.

**REOPEN CUT** and **REOPEN MIX** return to separate editors. `--cut` takes a trusted Glass Orchard folder containing `01.mp4` through `07.mp4`, `opening.title`, `score.daw` and `cut.txt`. `--mix` takes an insert-free local `.daw` up to 34 MiB with strips KCK, SNR, BAS and LED in that order.
