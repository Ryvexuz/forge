"""Exercise native staging with a real Python interpreter in the package."""

import importlib.util
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import venv


spec = importlib.util.spec_from_file_location("native_deps", Path(__file__).with_name("native_deps.py"))
native = importlib.util.module_from_spec(spec)
spec.loader.exec_module(native)


class HealthCheckTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.staging = Path(tmp.name) / "staging"
        self.target = Path(tmp.name) / "installed"
        venv.EnvBuilder(symlinks=False).create(self.staging)
        self.python = "Scripts/python.exe" if os.name == "nt" else "bin/python"
        (self.staging / "probe.py").write_text("value = 42\n", encoding="utf-8")

    def package(self, code):
        return native.PackageSpec(
            id="probe", version="1", license="MIT", linkage="tool-process",
            url="https://example.invalid/probe.zip", sha256="0" * 64, rel_dir="installed",
            strip_prefix="", broadsword_key="", license_files=(), required_paths=("probe.py",),
            health_checks=((self.python, "-S", "-c", code),),
        )

    def test_import_leaves_staged_tree_and_parent_environment_unchanged(self):
        pkg = self.package("import probe; assert probe.value == 42")
        with patch.dict(os.environ, PYTHONDONTWRITEBYTECODE="", PYTHONPYCACHEPREFIX=""):
            native._atomic_swap_with_rollback(self.staging, self.target, pkg)
            self.assertEqual(os.environ["PYTHONDONTWRITEBYTECODE"], "")
        self.assertFalse((self.target / "__pycache__").exists())
        self.assertEqual(native._receipt_state(self.target, pkg), "staged")

    def test_explicit_bytecode_write_still_blocks_install(self):
        pkg = self.package("import py_compile; py_compile.compile('probe.py', doraise=True)")
        with patch.dict(os.environ, PYTHONPYCACHEPREFIX=""):
            with self.assertRaisesRegex(native.NativeDepsError, r"unexpected staged file: __pycache__/probe\..*\.pyc"):
                native._atomic_swap_with_rollback(self.staging, self.target, pkg)
        self.assertFalse(self.target.exists())


if __name__ == "__main__":
    unittest.main()
