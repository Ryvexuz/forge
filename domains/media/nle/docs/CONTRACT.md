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
