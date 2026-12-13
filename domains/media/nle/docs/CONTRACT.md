# Node 3.16 â€” nonlinear editing

The project uses 60,000 timeline ticks per second and 30 frames per second by default. Timeline clips have half-open intervals. Source positions and timeline durations use the same tick unit. Frame lookup requires an integral, positive number of ticks per frame.

Use `add_track_kind` for explicit audio and video roles. The legacy `add_track` treats uppercase A followed by digits as an audio label. Other labels default to video. The highest active video track wins. Audio never replaces a picture.

Ripple trim, roll, split and dissolve edits preserve undo and redo snapshots. A rejected edit leaves the entire history unchanged. `set_dissolve(right, n)` uses the first n frames of the incoming shot and n unused frames from the end handle of the outgoing shot. The cut and both source windows must be frame aligned. Frame j, starting at zero, receives incoming weight (j + 1) / (n + 1). Set n to zero to remove the transition. A subsequent edit must preserve the transition and both handles.

The legacy `execute_render_queue` and `nle_check` report a lookup schedule hash. Their frame and dropped counts refer to index lookups and simulated deadlines. The ten-minute fixture visits 18,000 descriptors without encoding media. It gives no 4K export throughput or audiovisual synchronization guarantee.
