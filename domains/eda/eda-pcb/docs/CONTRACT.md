# Node 3.14 — EDA Schematic, 2-Layer PCB Router, DRC & Gerber/Excellon Contract

1. Strict `std`-only crate under `groups/eda/eda-pcb` (edition 2024, zero external dependencies, ADR 0004 compliant).
2. `broadsword.toml` inventory parameters validated strictly (`max_config_bytes`, `max_grid_nodes`, `max_ripup_passes`, `canonical_unit = "mm"`, non-negative finite tolerances).
3. Schematic & ERC (`run_erc`, `compile_netlist`): fail-closed validation of component/pin uniqueness, valid pin references, no single-pin nets, at most one `Output`/`PowerOut` driver per net, and `PowerOut` completeness for every `PowerIn` net.
4. Board placement & 2-layer A*/Lee grid router (`route_board`): enforces exact obstacle clearance against foreign pads, committed traces, vias, keepouts, and board edges, forbids crossing 45-degree diagonals, validates via drill-to-copper/drill-to-drill spacing and off-grid pad snap stubs, and performs bounded rip-up/reroute.
5. Full DRC (`run_drc`, `enforce_drc`): exact Euclidean verification of trace width, copper clearance, short circuits, drill size, annular ring, drill-to-copper/drill-to-drill spacing, keepout zones, board-edge clearance, and net connectivity (`UnroutedNet`).
6. Fabrication export & round-trip verification (`export_fab_files`, `parse_gerber_rs274x`, `parse_excellon`, `verify_fab_round_trip`): emits RS-274X top/bottom Gerber and `METRIC,TZ` Excellon drill files with independent parser verification within `coord_tol_mm`.
