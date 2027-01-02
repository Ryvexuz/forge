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


class OtherPlatformTests(unittest.TestCase):
    ENTRY = """
[[packages]]
id = "sound"
version = "1"
platform = "windows-x86_64"
license = "Zlib"
linkage = "dynamic-permissive"
optional = {optional}
url = "https://example.invalid/sound.zip"
sha256 = "{sha}"
rel_dir = "shared/native/sound-1"
license_files = ["LICENSE.txt"]
required_paths = ["sound.dll"]
"""

    def packages(self, platform, optional="true", sha="0123456789abcdef" * 4):
        real = Path(__file__).parents[1]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "native").mkdir()
            (root / "forge.toml").write_bytes((real / "forge.toml").read_bytes())
            manifest = (real / "native/manifest.toml").read_text(encoding="utf-8")
            (root / "native/manifest.toml").write_text(
                manifest + self.ENTRY.format(optional=optional, sha=sha), encoding="utf-8"
            )
            data = native.verify_manifest(root, target_platform=platform)
            return {pkg.id for pkg in data.packages}

    def test_an_optional_package_is_left_out_where_it_does_not_apply(self):
        self.assertIn("sound", self.packages("windows-x86_64"))
        linux = self.packages("linux-x86_64")
        self.assertNotIn("sound", linux)
        self.assertIn("oidn", linux)

    def test_a_required_package_must_cover_every_platform(self):
        with self.assertRaisesRegex(native.NativeDepsError, "does not match"):
            self.packages("linux-x86_64", optional="false")

    def test_a_bad_entry_fails_even_where_it_does_not_apply(self):
        with self.assertRaisesRegex(native.NativeDepsError, "sha256"):
            self.packages("linux-x86_64", sha="nothex")


class RestrictedFixtureTests(unittest.TestCase):
    LICENSE = "Pixar-USD-Kitchen-Asset-EULA-NonCommercial"

    def test_kitchen_set_is_optional_on_every_platform(self):
        root = Path(__file__).parents[1]
        for platform in ("windows-x86_64", "linux-x86_64"):
            data = native.verify_manifest(root, target_platform=platform)
            kitchen = next(pkg for pkg in data.packages if pkg.id == "openusd-fixtures")
            self.assertEqual(kitchen.license, self.LICENSE)
            self.assertTrue(kitchen.optional)

    def test_restricted_test_data_must_be_optional_and_unlinked(self):
        native.validate_license_and_linkage("kitchen", self.LICENSE, "header-only", optional=True)
        for linkage, optional in (("header-only", False), ("dynamic-permissive", True)):
            with self.assertRaisesRegex(native.NativeDepsError, "restricted test-data license"):
                native.validate_license_and_linkage("kitchen", self.LICENSE, linkage, optional=optional)


if __name__ == "__main__":
    unittest.main()
