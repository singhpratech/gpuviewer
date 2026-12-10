#!/usr/bin/env python3
"""Rewrite Formula/gpuviewer.rb for a new gpuviewer release — stdlib only.

Used by .github/workflows/bump.yml; every network fetch happens in the workflow, this
script only reads files and rewrites text, so it is unit-tested offline
(test_bump_formula.py).

    bump_formula.py current  <formula>                 print the formula's version
    bump_formula.py is-newer <tag-or-version> <version> exit 0 if the first is newer
    bump_formula.py rewrite  <formula> --version X.Y.Z --sums-dir DIR --source-sha SHA

`rewrite` takes the per-platform sha256 from the release's own SHA256SUMS-<target> files
(downloaded into DIR) — never from a re-hash of a download — and the Intel-mac source
tarball's sha256 from --source-sha (GitHub publishes no checksum for /archive/ tarballs,
so the workflow hashes it). It refuses, changing nothing, unless every url/sha256 pair
is found exactly once: a formula layout this script does not understand must fail the
bump loudly, never half-apply it.
"""

import argparse
import pathlib
import re
import sys

REPO = "singhpratech/gpuviewer"
# Prebuilt archives the formula installs, by target triple.
TARGETS = ("aarch64-apple-darwin", "x86_64-unknown-linux-gnu")

VERSION_RE = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)$")
SHA_RE = re.compile(r"^[0-9a-f]{64}$")


def parse_version(v):
    """'v0.3.0' / '0.3.0' -> (0, 3, 0). Stable X.Y.Z only: pre-releases never bump."""
    m = VERSION_RE.match(v.strip())
    if not m:
        raise ValueError(f"not a stable X.Y.Z version: {v!r}")
    return tuple(int(x) for x in m.groups())


def current_version(formula):
    m = re.search(rf"https://github\.com/{REPO}/releases/download/v([^/\"]+)/", formula)
    if not m:
        raise ValueError("no release-download url in the formula")
    return m.group(1)


def sha_from_sums(text, asset):
    """The sha256 for `asset` in a sha256sum-format file (`<hex>  <name>`, or `*<name>`)."""
    for line in text.splitlines():
        parts = line.strip().split()
        if len(parts) == 2 and parts[1].lstrip("*") == asset:
            sha = parts[0].lower()
            if not SHA_RE.match(sha):
                raise ValueError(f"malformed sha256 for {asset}: {sha!r}")
            return sha
    raise ValueError(f"{asset} is not listed in its SHA256SUMS file")


def _replace_once(formula, pattern, replacement, what):
    new, n = re.subn(pattern, replacement, formula)
    if n != 1:
        raise ValueError(f"expected exactly one {what} url/sha256 pair, found {n}")
    return new


def rewrite(formula, version, shas, source_sha):
    """Return the formula pointed at `version`. `shas` maps target triple -> sha256."""
    parse_version(version)
    for sha in list(shas.values()) + [source_sha]:
        if not SHA_RE.match(sha):
            raise ValueError(f"malformed sha256: {sha!r}")
    for target in TARGETS:
        if target not in shas:
            raise ValueError(f"no sha256 for {target}")
        url = f"https://github.com/{REPO}/releases/download/v{version}/gpuviewer-{version}-{target}.tar.gz"
        formula = _replace_once(
            formula,
            rf'url "https://github\.com/{REPO}/releases/download/v[^/"]+/gpuviewer-[^"]+-{re.escape(target)}\.tar\.gz"'
            r'(\s*\n\s*)sha256 "[0-9a-f]{64}"',
            lambda m, url=url, sha=shas[target]: f'url "{url}"{m.group(1)}sha256 "{sha}"',
            target,
        )
    src = f"https://github.com/{REPO}/archive/refs/tags/v{version}.tar.gz"
    formula = _replace_once(
        formula,
        rf'url "https://github\.com/{REPO}/archive/refs/tags/v[^"]+\.tar\.gz"'
        r'(\s*\n\s*)sha256 "[0-9a-f]{64}"',
        lambda m: f'url "{src}"{m.group(1)}sha256 "{source_sha}"',
        "source tarball",
    )
    return formula


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("current")
    c.add_argument("formula")
    n = sub.add_parser("is-newer")
    n.add_argument("candidate")
    n.add_argument("current")
    r = sub.add_parser("rewrite")
    r.add_argument("formula")
    r.add_argument("--version", required=True)
    r.add_argument("--sums-dir", required=True)
    r.add_argument("--source-sha", required=True)
    a = ap.parse_args(argv)

    if a.cmd == "current":
        print(current_version(pathlib.Path(a.formula).read_text()))
        return 0
    if a.cmd == "is-newer":
        return 0 if parse_version(a.candidate) > parse_version(a.current) else 1
    version = a.version.lstrip("v")
    shas = {}
    for target in TARGETS:
        sums = pathlib.Path(a.sums_dir) / f"SHA256SUMS-{target}"
        shas[target] = sha_from_sums(sums.read_text(), f"gpuviewer-{version}-{target}.tar.gz")
    path = pathlib.Path(a.formula)
    path.write_text(rewrite(path.read_text(), version, shas, a.source_sha.lower()))
    print(f"{path}: now gpuviewer {version}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except ValueError as e:
        print(f"error: {e}", file=sys.stderr)
        sys.exit(2)
