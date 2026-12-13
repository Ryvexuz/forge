# Node 3.16 â€” nonlinear editing

The project uses 60,000 timeline ticks per second and 30 frames per second by default. Timeline clips have half-open intervals. Source positions and timeline durations use the same tick unit. Frame lookup requires an integral, positive number of ticks per frame.

Use `add_track_kind` for explicit audio and video roles. The legacy `add_track` treats uppercase A followed by digits as an audio label. Other labels default to video. The highest active video track wins. Audio never replaces a picture.

Ripple trim, roll, split and dissolve edits preserve undo and redo snapshots. A rejected edit leaves the entire history unchanged. `set_dissolve(right, n)` uses the first n frames of the incoming shot and n unused frames from the end handle of the outgoing shot. The cut and both source windows must be frame aligned. Frame j, starting at zero, receives incoming weight (j + 1) / (n + 1). Set n to zero to remove the transition. A subsequent edit must preserve the transition and both handles.

The legacy `execute_render_queue` and `nle_check` report a lookup schedule hash. Their frame and dropped counts refer to index lookups and simulated deadlines. The ten-minute fixture visits 18,000 descriptors without encoding media. It gives no 4K export throughput or audiovisual synchronization guarantee.

## Short preview

`Preview::bind` opens an original and a smaller proxy with matching aspect ratio. Both must be local H.264 MP4 files, up to 16 MiB each, one video stream, zero-based constant frame rate, 1–120 pictures, even dimensions between 16×16 and 1280×720, YUV420p, limited BT.709 matrix and primaries, sRGB transfer. The integral fps (1–120) must map exactly to a platform timeline frame. The old Full4K and Proxy720p enum labels select tiers. The constructor dimensions determine actual resolution.

Binding checks every timestamp, duration and decoded layout. The two streams' 8×8 area-scaled YUV420p samples must agree on every frame within 8 mean absolute codes and 40 peak codes. This is an accidental mismatch check. Near-identical shots may pass. `relink_proxy` requires identical SHA-256 after moving a proxy. Use `bind` to explicitly replace a source pair.

`seek` presents the video frame containing a platform timeline time. Each clip's source duration must match its movie. Out-of-range times, gaps and stale files are errors. The player rechecks the selected file digest before using cached pixels. It caches 1–16 decoded pictures by digest, tier and source frame, re-resolves edits on every seek and composites linear-light dissolves into straight sRGB8 output.

This API uses the staged FFmpeg and FFprobe executables through the same pinned mediaio resolver as Studio. A miss decodes to the selected frame from the start. This preview is intended for short sources. Long streaming output and audio editing require separate paths.

## Offline movie delivery

`MovieQueue` renders the same active video clip and outgoing handles as the preview. It accepts even dimensions from 16×16 through 3840×2160, integer 24, 25, 30, 50 or 60 fps and up to 18,000 frames or 600 seconds, whichever comes first. Use `bind_video` once per ID with a tagged original as above. The queue keeps decoded YUV420p snapshots (512 MiB aggregate) and checks their source hashes again before rendering. It retains up to eight blended pictures. Decoding temporarily needs room for another copy of the current reel. Use `bind_pcm` once per audio ID with up to 600 seconds total of 48 kHz stereo signed 16-bit PCM. Every clip boundary, source start and duration must be frame-aligned. The source duration must match the entire asset. Exactly one audio clip and at least one video clip must cover each frame. Mix any overlapping audio upstream.

The paint callback receives platform timeline time and a private YUV420p picture after any linear-light dissolve. Its PTS is the zero-based output frame number. Preserve the dimensions, planes and PTS. Return an error to cancel. Render snapshots remain unchanged if input files are later edited.

The writer streams raw video into a single local FFmpeg process and stages PCM and MOV inside a fresh sibling directory. It caps the muxer at 3 GB, verifies continuous timestamps for every packet, decodes the video to count frames and compares every decoded PCM byte. A hard link then publishes the new .mov file without replacing an existing file. The destination filesystem must support hard links. Errors discard the private partials. Interrupted processes may leave a staging directory. Peak logical media storage during verification is the MOV plus four bytes per stereo sample. Normal verification checks video count and timing. Use an independent content comparator for shot order and color.

`movie_check` exercises this API with two tagged 16-frame 3840×2160 30 fps originals named A.mp4 and B.mp4. Supply the input directory, existing output directory and output frame count in multiples of 24. The example alternates 12-frame selections, dissolves every fifth cut starting at the first, swaps the halves of a stereo signal and stamps output ordinals into the first 240×32 luma region. The source images carry their own independent IDs. Per-frame write times include preparation, callback and pipe stalls. A slow write is an offline stall and the frame still needs to be present in the decoded movie.
