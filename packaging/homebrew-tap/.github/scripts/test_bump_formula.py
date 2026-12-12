"""Offline tests for bump_formula.py, run against the tap's REAL formula.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'
"""

import pathlib
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import bump_formula as bf  # noqa: E402

FORMULA = pathlib.Path(__file__).resolve().parents[2] / "Formula" / "gpuviewer.rb"
A = "a" * 64
B = "b" * 64
C = "c" * 64


class Versions(unittest.TestCase):
    def test_parse_accepts_tags_and_bare_versions(self):
        self.assertEqual(bf.parse_version("v0.3.0"), (0, 3, 0))
        self.assertEqual(bf.parse_version("0.10.2"), (0, 10, 2))

    def test_prereleases_and_junk_are_refused(self):
        for bad in ("v0.3.0-rc1", "0.3", "latest", ""):
            with self.assertRaises(ValueError):
                bf.parse_version(bad)

    def test_ordering_is_numeric_not_lexical(self):
        self.assertGreater(bf.parse_version("0.10.0"), bf.parse_version("0.9.9"))

    def test_current_version_reads_the_release_url(self):
        self.assertRegex(bf.current_version(FORMULA.read_text()), r"^\d+\.\d+\.\d+$")


class Sums(unittest.TestCase):
    TEXT = (
        f"{A}  gpuviewer-0.3.0-x86_64-unknown-linux-gnu.tar.gz\n"
        f"{B}  gpuviewer_0.3.0-1_amd64.deb\n"
        f"{C.upper()} *gpuviewer-0.3.0-aarch64-apple-darwin.tar.gz\n"
    )

    def test_picks_the_named_asset_only(self):
        self.assertEqual(bf.sha_from_sums(self.TEXT, "gpuviewer-0.3.0-x86_64-unknown-linux-gnu.tar.gz"), A)
        # binary-mode marker and uppercase hex (Get-FileHash style) are normalised
        self.assertEqual(bf.sha_from_sums(self.TEXT, "gpuviewer-0.3.0-aarch64-apple-darwin.tar.gz"), C)

    def test_missing_asset_fails(self):
        with self.assertRaises(ValueError):
            bf.sha_from_sums(self.TEXT, "gpuviewer-0.3.0-x86_64.AppImage")

    def test_malformed_hash_fails(self):
        with self.assertRaises(ValueError):
            bf.sha_from_sums("deadbeef  x.tar.gz\n", "x.tar.gz")


class Rewrite(unittest.TestCase):
    SHAS = {"aarch64-apple-darwin": A, "x86_64-unknown-linux-gnu": B}

    def test_rewrites_every_platform_and_nothing_else(self):
        old = FORMULA.read_text()
        new = bf.rewrite(old, "9.8.7", self.SHAS, C)
        base = "https://github.com/singhpratech/gpuviewer"
        self.assertIn(
            f'url "{base}/releases/download/v9.8.7/gpuviewer-9.8.7-aarch64-apple-darwin.tar.gz"', new
        )
        self.assertIn(
            f'url "{base}/releases/download/v9.8.7/gpuviewer-9.8.7-x86_64-unknown-linux-gnu.tar.gz"', new
        )
        self.assertIn(f'url "{base}/archive/refs/tags/v9.8.7.tar.gz"', new)
        for sha in (A, B, C):
            self.assertEqual(new.count(f'sha256 "{sha}"'), 1)
        self.assertEqual(bf.current_version(new), "9.8.7")
        # Only url/sha256 lines changed.
        changed = [(o, n) for o, n in zip(old.splitlines(), new.splitlines()) if o != n]
        self.assertEqual(len(old.splitlines()), len(new.splitlines()))
        self.assertEqual(len(changed), 6)
        for o, n in changed:
            self.assertRegex(o.strip(), r'^(url|sha256) "')
            self.assertRegex(n.strip(), r'^(url|sha256) "')

    def test_rewrite_is_idempotent(self):
        once = bf.rewrite(FORMULA.read_text(), "9.8.7", self.SHAS, C)
        self.assertEqual(bf.rewrite(once, "9.8.7", self.SHAS, C), once)

    def test_unknown_layout_fails_instead_of_half_applying(self):
        broken = FORMULA.read_text().replace("x86_64-unknown-linux-gnu", "x86_64-linux")
        with self.assertRaises(ValueError):
            bf.rewrite(broken, "9.8.7", self.SHAS, C)

    def test_missing_platform_sha_fails(self):
        with self.assertRaises(ValueError):
            bf.rewrite(FORMULA.read_text(), "9.8.7", {"aarch64-apple-darwin": A}, C)


class Cli(unittest.TestCase):
    SCRIPT = str(pathlib.Path(bf.__file__))

    def run_cli(self, *args):
        return subprocess.run([sys.executable, "-I", self.SCRIPT, *args], capture_output=True, text=True)

    def test_is_newer_exit_codes(self):
        self.assertEqual(self.run_cli("is-newer", "v0.3.0", "0.2.2").returncode, 0)
        self.assertEqual(self.run_cli("is-newer", "v0.2.2", "0.2.2").returncode, 1)
        self.assertEqual(self.run_cli("is-newer", "v0.2.1", "0.2.2").returncode, 1)
        self.assertEqual(self.run_cli("is-newer", "nightly", "0.2.2").returncode, 2)

    def test_rewrite_end_to_end_from_sums_files(self):
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)
            formula = d / "gpuviewer.rb"
            formula.write_text(FORMULA.read_text())
            (d / "SHA256SUMS-aarch64-apple-darwin").write_text(
                f"{A}  gpuviewer-1.0.0-aarch64-apple-darwin.tar.gz\n"
            )
            (d / "SHA256SUMS-x86_64-unknown-linux-gnu").write_text(
                f"{B}  gpuviewer-1.0.0-x86_64-unknown-linux-gnu.tar.gz\n"
                f"{C}  gpuviewer_1.0.0-1_amd64.deb\n"
            )
            r = self.run_cli("rewrite", str(formula), "--version", "v1.0.0", "--sums-dir", str(d), "--source-sha", C)
            self.assertEqual(r.returncode, 0, r.stderr)
            text = formula.read_text()
            self.assertEqual(bf.current_version(text), "1.0.0")
            self.assertIn(f'sha256 "{A}"', text)
            self.assertIn(f'sha256 "{B}"', text)

    def test_rewrite_with_a_missing_sums_entry_leaves_the_formula_untouched(self):
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)
            formula = d / "gpuviewer.rb"
            formula.write_text(FORMULA.read_text())
            (d / "SHA256SUMS-aarch64-apple-darwin").write_text("")
            (d / "SHA256SUMS-x86_64-unknown-linux-gnu").write_text(
                f"{B}  gpuviewer-1.0.0-x86_64-unknown-linux-gnu.tar.gz\n"
            )
            r = self.run_cli("rewrite", str(formula), "--version", "1.0.0", "--sums-dir", str(d), "--source-sha", C)
            self.assertEqual(r.returncode, 2)
            self.assertEqual(formula.read_text(), FORMULA.read_text())


if __name__ == "__main__":
    unittest.main()
