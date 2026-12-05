# Command & Undo System

`Command<D>` (`apply`, `undo`, `try_merge`) and `History<D>` with bounded capacity, consecutive-edit merging (with merge barrier across undo/redo), and transactional groups (`begin_group`, `commit_group`, `abort_group`).

Tests in `tests/undo.rs`:
- `ten_thousand_random_edits_full_undo_and_redo`: 10,000 seeded edits, full undo verified byte-identical at every boundary back to start, followed by full redo verified byte-identical to end.
- `mixed_undo_redo_walk_matches_model`: 5 seeds × 4,000 random steps against a reference model.
- `group_abort_merge_barrier_and_cap_checks`: capacity, merge barrier, redo clear, and group rollback.
