"""Adversarial controls for native inventory and Cargo run boundaries."""

import importlib.util
import json
from pathlib import Path
import unittest

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("check_native_suites", HERE / "check_native_suites.py")
native = importlib.util.module_from_spec(spec)
spec.loader.exec_module(native)

PLUGIN = ("audio-dsp", "plugin")
PATH = HERE.parent / "build/debug/build/audio-dsp/b689bc546985ea46/out/plugin-b689bc546985ea46.exe"
RUN = f"     Running tests/plugin.rs ({PATH})"
COUNT = "running 8 tests"
OK = "test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s"


def parse(*lines):
    return native.summaries(lines, {PATH.resolve(): PLUGIN}, {PLUGIN: 8})


class NativeChecks(unittest.TestCase):
    def test_checked_in_inventory_and_mutations(self):
        rows = json.loads((HERE.parent / "native/integration_suites.json").read_bytes())
        required = native.inventory(rows)
        self.assertEqual(required[PLUGIN], 8)
        self.assertEqual(required["desktop-studio", "debug_panel"], 3)
        self.assertEqual(required["debugger-profiler", "rust_debug"], 6)
        rest = [r for r in rows if tuple(r[:2]) != PLUGIN]
        for bad in [rest, rows + rows[:1], rows + [["--option", "other", 1]],
                    rest + [["audio-dsp", "other", 8]],
                    rest + [["audio-dsp", "plugin", 5]], rest + [["audio-dsp", "plugin", True]]]:
            with self.subTest(last=bad[-1]), self.assertRaises(ValueError):
                native.inventory(bad)

    def test_one_complete_run_with_unrelated_unit_and_doc_tests(self):
        unit = "Running unittests src/lib.rs (build/debug/deps/other.exe)"
        doc = "   Doc-tests audio_dsp"
        empty = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
        result = parse(unit, "running 0 tests", empty, RUN, COUNT, OK, doc, "running 0 tests", empty)
        self.assertEqual(result, {PLUGIN: 8})

    def test_duplicate_overwrite_and_unlabelled_carryover(self):
        for lines in [
            [RUN, COUNT, OK, RUN, COUNT, OK],
            [RUN, COUNT, OK, OK],
            [RUN, COUNT, RUN, COUNT, OK],
            [RUN, COUNT, OK.replace("0 ignored", "1 ignored"), RUN, COUNT, OK],
            [RUN, COUNT, OK.replace("0 filtered", "1 filtered"), OK],
            [RUN, COUNT, "   Doc-tests audio_dsp", OK],
            [RUN, COUNT, "Running unittests src/lib.rs (build/debug/other.exe)", OK],
            [RUN.replace(str(PATH), str(HERE / PATH.name)), COUNT, OK, RUN, COUNT, OK],
        ]:
            with self.subTest(lines=lines), self.assertRaises(ValueError):
                parse(*lines)

    def test_compiler_executable_must_be_a_declared_output(self):
        root = HERE.parent
        plugin = root / "domains/audio/audio-dsp/tests/plugin.rs"
        manifest = plugin.parent.parent / "Cargo.toml"
        target = {"kind": ["test"], "test": True, "name": "plugin", "src_path": str(plugin)}
        package = {"id": "opaque", "name": "audio-dsp", "manifest_path": str(manifest),
                   "targets": [target]}
        metadata = {"workspace_root": str(root), "target_directory": str(HERE),
                    "workspace_members": ["opaque"], "packages": [package]}
        # The substituted path exists under the target root but is from a different output.
        artifact = {"reason": "compiler-artifact", "package_id": "opaque",
                    "manifest_path": str(manifest), "profile": {"test": True}, "target": target,
                    "filenames": [str(HERE / "check_native_suites.py")], "executable": __file__}
        with self.assertRaisesRegex(ValueError, "declared output"):
            native.artifacts(metadata, [json.dumps(artifact)], {PLUGIN: 8})

    def test_mislabeled_and_contradictory_test_lines(self):
        names = [f"test plugin_case_{i} ... ok" for i in range(8)]
        # libav can write stderr between libtest's prefix and the final ok.
        result = parse(RUN, COUNT, *names[:-1], "test decode ... [matroska,webm] warning",
                       "Truncating packet of size 12914 to 18", "ok", OK)
        self.assertEqual(result, {PLUGIN: 8})
        for bad in ["ignored", "ignored, optional", "FAILED", "skipped"]:
            with self.subTest(outcome=bad), self.assertRaises(ValueError):
                parse(RUN, COUNT, *names[:-1], "test plugin_case_7 ... " + bad, OK)
        with self.assertRaises(ValueError):
            parse(RUN.replace("tests/plugin.rs", "tests/other.rs"), COUNT, OK)

    def test_filtered_measured_ignored_and_malformed_counts(self):
        for summary in [OK.replace("0 " + what, "1 " + what)
                        for what in ("failed", "ignored", "measured", "filtered")]:
            with self.subTest(summary=summary), self.assertRaises(ValueError):
                parse(RUN, COUNT, summary)
        for lines in [[RUN], [RUN, OK], [COUNT, OK], [RUN, "running 9 tests", OK],
                      [RUN, COUNT, COUNT, OK], [RUN, COUNT, OK + " 1 skipped"],
                      [RUN, COUNT, OK.replace("ok.", "FAILED.")],
                      [RUN, "running 5 tests", OK.replace("8 passed", "5 passed")]]:
            with self.subTest(lines=lines), self.assertRaises(ValueError):
                parse(*lines)


if __name__ == "__main__":
    unittest.main()
