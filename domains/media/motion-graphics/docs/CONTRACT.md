# Node 3.17 — Motion Graphics Contract

1. Strict `std`-only crate under `projects/forge/groups/media/motion-graphics` (ADR 0004 compliant).
2. Inventory parameters (`mograph317_*`) strictly validated.
3. Cubic Bezier easing curves (`x1, y1, x2, y2`) solve parameter `u` cleanly within `curve_tol` (`1e-6`) and reject out-of-range control `x` (`< 0` or `> 1`).
4. Bounded expression parser & evaluator enforces `max_expr_ops`, rejects unknown symbols/syntax/division by zero/non-finite outputs fail-closed, and matches analytical reference within `1e-9`.
5. Hierarchical 2D layer transforms detect cycles cleanly; shape `trim_path` and per-glyph range-selector text animators render deterministically.
