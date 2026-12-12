"""Run with python scripts/test-desktop-version.py from the repository root."""

from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


VALIDATOR = Path(__file__).with_name("desktop-version.py").resolve()
CARGO = "gui/src-tauri/Cargo.toml"
TAURI = "gui/src-tauri/tauri.conf.json"
PACKAGE = '[package]\nversion = "0.2.1"\n'
CONFIG = '{"version":"0.2.1"}'


class DesktopVersion(unittest.TestCase):
    def check(self, cargo=PACKAGE, tauri=CONFIG, *, expected=b"0.2.1", errors=()):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / CARGO).parent.mkdir(parents=True)
            (root / CARGO).write_text(cargo, encoding="utf-8")
            (root / TAURI).write_text(tauri, encoding="utf-8")
            result = subprocess.run(
                [sys.executable, VALIDATOR], cwd=root, capture_output=True, timeout=10
            )
        if errors:
            self.assertEqual(result.returncode, 1)
            self.assertEqual(result.stdout, b"")
            self.assertNotIn(b"Traceback", result.stderr)
            for text in errors:
                self.assertIn(text.encode(), result.stderr)
            if len(errors) == 1:
                self.assertNotIn(b"mismatch", result.stderr)
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr, b"")
            self.assertEqual(result.stdout, expected)

    def test_current_release(self):
        self.check('[package]\nversion = "0.2.0"', '{"version":"0.2.0"}', expected=b"0.2.0")

    def test_matching_release_ignores_other_scopes(self):
        self.check(
            '[package]\nversion = "0.2.1" # release\n[package.metadata]\nversion = "9.9.9"',
            '{"nested":{"version":"9.9.9"},"version":"0.2.1"}',
        )

    def test_mismatch_reports_both_inputs(self):
        self.check(tauri='{"version":"0.2.0"}', errors=(CARGO, TAURI, "0.2.1", "0.2.0"))

    def test_rejects_nonstandard_json_constants_in_nested_fields(self):
        for token in ("NaN", "Infinity", "-Infinity"):
            with self.subTest(token=token):
                self.check(
                    tauri='{"version":"0.2.1","nested":{"value":' + token + '}}',
                    errors=(TAURI, token),
                )

    def test_missing_or_duplicate_version(self):
        for cargo in (
            '[package.metadata]\nversion = "0.2.1"',
            PACKAGE + "[package]",
            PACKAGE + 'version = "0.2.1"',
        ):
            with self.subTest(cargo=cargo):
                self.check(cargo=cargo, errors=(CARGO,))
        for tauri in (
            '{"nested":{"version":"0.2.1"}}',
            '{"version":42}',
            '{"version":"0.02.1"}',
            '{"version":"0.2.1","version":"0.2.1"}',
            '{"version":"0.2.0","version":"0.2.1"}',
        ):
            with self.subTest(tauri=tauri):
                self.check(tauri=tauri, errors=(TAURI,))

    def test_matching_invalid_versions(self):
        for version in ("0.02.1", "0.2", "0.2.1-rc", "0.2.１"):
            with self.subTest(version=version):
                self.check(
                    PACKAGE.replace("0.2.1", version),
                    CONFIG.replace("0.2.1", version),
                    errors=(CARGO,),
                )


if __name__ == "__main__":
    unittest.main()
