#!/usr/bin/env python3
"""Write THIRD-PARTY-NOTICES.txt for one release target.

    python3 tools/third-party-notices.py <target-triple> [out-file]

Every crate compiled into the three shipped binaries (gpuviewer, gpuviewer-tray,
gpuviewer-gui) for <target-triple> — normal dependencies only, resolved by
`cargo metadata --filter-platform <target> --locked`, so a Linux archive does not
list the Windows crates and vice versa — with its name, version, declared license
expression, repository, and the full text of every license/notice file the crate
ships (LICENSE*, LICENCE*, COPYING*, NOTICE*, UNLICENSE*, COPYRIGHT*). Identical
texts are printed once and referenced by every crate that ships them.

MIT, BSD, Apache-2.0 §4, Zlib, ISC and the OFL all require the notice to travel
with binary redistributions; this file is how it does. Two non-crate components are
added by hand: SQLite (compiled in by libsqlite3-sys's `bundled` feature — public
domain, no notice required, named for honesty) and the Fira fonts embedded in
gpuviewer-gui (SIL OFL 1.1, whose text also ships beside this file as OFL.txt).

A crate that declares a license but ships no license file is listed with
"(no license file in the published crate)" — never silently dropped. Stdlib only.
"""
import hashlib
import json
import os
import subprocess
import sys

ROOTS = ("gpuviewer-tui", "gpuviewer-tray", "gpuviewer-gui")
OURS = ROOTS + ("gpuviewer-core", "gpuviewer-history", "gpuviewer-ipc")
PREFIXES = ("license", "licence", "copying", "notice", "unlicense", "copyright")
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def metadata(target):
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked",
         "--filter-platform", target],
        cwd=REPO, check=True, stdout=subprocess.PIPE).stdout
    return json.loads(out)


def shipped_packages(meta):
    """Package ids reachable from the three binaries through NORMAL dependencies."""
    by_name = {p["name"]: p["id"] for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    seen, stack = set(), [by_name[r] for r in ROOTS]
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    pkgs = {p["id"]: p for p in meta["packages"]}
    return [pkgs[i] for i in seen if pkgs[i]["name"] not in OURS]


def license_files(pkg):
    root = os.path.dirname(pkg["manifest_path"])
    found = []
    for name in sorted(os.listdir(root)):
        path = os.path.join(root, name)
        if os.path.isfile(path) and name.lower().startswith(PREFIXES):
            found.append(path)
    if pkg.get("license_file"):
        lf = os.path.join(root, pkg["license_file"])
        if os.path.isfile(lf) and lf not in found:
            found.append(lf)
    return found


MIT_TEMPLATE = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""


def spdx_ids(expr):
    """The license identifiers of an SPDX-ish expression ("MIT OR Apache-2.0", "MIT/Apache-2.0")."""
    words = expr.replace("/", " OR ").replace("(", " ").replace(")", " ").split()
    return sorted({w for w in words if w not in ("OR", "AND", "WITH")}) or ["unknown"]


def spdx_text(ident):
    """Standard text for a declared identifier: Apache-2.0 is the repo's own LICENSE-APACHE
    (the unmodified Apache text), MIT the standard grant (copyright holders are the crate's
    authors, named in its repository); anything else points at the SPDX page."""
    if ident == "Apache-2.0":
        with open(os.path.join(REPO, "LICENSE-APACHE"), encoding="utf-8") as fh:
            return fh.read().strip()
    if ident == "MIT":
        return "MIT License (copyright the crate's authors)\n\n" + MIT_TEMPLATE
    return f"See https://spdx.org/licenses/{ident}.html for the full text of {ident}."


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    target = sys.argv[1]
    out = sys.argv[2] if len(sys.argv) > 2 else os.path.join(REPO, "THIRD-PARTY-NOTICES.txt")
    pkgs = sorted(shipped_packages(metadata(target)), key=lambda p: (p["name"], p["version"]))

    texts = {}      # sha -> (label, text)
    entries = []
    for p in pkgs:
        refs = []
        for f in license_files(p):
            with open(f, "rb") as fh:
                raw = fh.read()
            text = raw.decode("utf-8", "replace").replace("\r\n", "\n").strip()
            sha = hashlib.sha256(text.encode()).hexdigest()[:12]
            texts.setdefault(sha, (f"{p['name']} {p['version']}: {os.path.basename(f)}", text))
            refs.append(f"[{sha}] {os.path.basename(f)}")
        entries.append((p, refs))

    fira = os.path.join(REPO, "crates", "gui", "fonts", "OFL.txt")
    with open(fira, encoding="utf-8") as fh:
        ofl = fh.read().replace("\r\n", "\n").strip()
    ofl_sha = hashlib.sha256(ofl.encode()).hexdigest()[:12]
    texts.setdefault(ofl_sha, ("Fira Sans / Fira Mono: OFL.txt", ofl))

    lines = [
        "THIRD-PARTY NOTICES for gpuviewer, gpuviewer-tray and gpuviewer-gui",
        f"target: {target}",
        "",
        "gpuviewer itself is MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE). The binaries",
        "in this archive also contain the open-source components below; each is used under",
        "its own license, reproduced in full in the second part of this file.",
        "",
        "Not Rust crates:",
        "- SQLite (compiled in through libsqlite3-sys's bundled build) — public domain;",
        "  https://sqlite.org/copyright.html",
        f"- Fira Sans SemiBold, Fira Mono Regular/Medium (embedded in gpuviewer-gui) —",
        f"  SIL Open Font License 1.1, text [{ofl_sha}] below and in OFL.txt",
        "",
        f"Rust crates ({len(entries)}):",
        "",
    ]
    missing_ids = set()
    for p, refs in entries:
        lines.append(f"{p['name']} {p['version']} — {p.get('license') or 'license not declared'}")
        if p.get("repository"):
            lines.append(f"  {p['repository']}")
        if refs:
            lines.extend(f"  license text {r}" for r in refs)
        else:
            ids = spdx_ids(p.get("license") or "")
            lines.append("  (no license file in the published crate; the standard text of its")
            lines.append("   declared license: " + ", ".join(f"[{i}]" for i in ids) + ")")
            missing_ids.update(ids)
        lines.append("")
    lines += ["", "=" * 78, "LICENSE TEXTS", "=" * 78, ""]
    for sha, (label, text) in sorted(texts.items(), key=lambda kv: kv[1][0]):
        lines += [f"----- [{sha}] first shipped by {label} " + "-" * 8, "", text, ""]
    for i in sorted(missing_ids):
        lines += [f"----- [{i}] standard text " + "-" * 8, "", spdx_text(i), ""]
    with open(out, "w", encoding="utf-8", newline="\n") as fh:
        fh.write("\n".join(lines) + "\n")
    print(f"wrote {out}: {len(entries)} crates, {len(texts)} distinct license texts")


if __name__ == "__main__":
    main()
