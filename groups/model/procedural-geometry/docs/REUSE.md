# Node 3.6 Building Reuse Procedure (Human Check `reuse-human`)

1. Run: `build/bin/broadsword.exe run procedural-geometry -- cargo run --offline --release --example node36_check -- --case reuse-human`
2. Inspect the generated artifacts under `scratch/node36-reuse/`:
   - `building_default.obj` & `building_default_attrs.txt`
   - `building_variant.obj` & `building_variant_attrs.txt`
   - `parameter_manifest.txt`
3. Verify that editing `width`, `floors`, and `material_tag` on the reloaded asset changes geometry dimensions, box counts, and face attributes cleanly without touching internal graph nodes.
4. Record Lazlo's explicit verdict separately; command exit code alone never grants human approval.
