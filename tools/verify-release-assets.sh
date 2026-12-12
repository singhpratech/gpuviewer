#!/bin/sh
# Verify a directory of gpuviewer release assets: every expected file is present, every
# SHA256SUMS-* file checks out, and every package/archive CONTAINS the whole product
# (gpuviewer + gpuviewer-tray + gpuviewer-gui), with no NVIDIA package dependency.
#
#   tools/verify-release-assets.sh [--only-present] <dir> <version>
#
# release.yml's verify-assets job downloads the draft's assets and runs this strictly.
# --only-present (local smoke tests): skip assets that are absent from <dir> — e.g. the
# Windows zip on a Linux box — instead of failing on them.
#
# The archive NAMES are the stable contract (install.sh, install.ps1, the Homebrew tap's
# bump workflow and the AUR/winget drafts all resolve them): adding binaries changed what
# is INSIDE the archives, never their names, so the expected list stays at 9.
#
# Same companion rule as package-archive.sh / make-appimage.sh: a missing
# gpuviewer-tray/gpuviewer-gui is a loud warning locally and FATAL when $CI is set.
set -eu

REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
only_present=0
if [ "${1:-}" = "--only-present" ]; then
  only_present=1
  shift
fi
DIR="${1:?usage: tools/verify-release-assets.sh [--only-present] <dir> <version>}"
V="${2:?usage: tools/verify-release-assets.sh [--only-present] <dir> <version>}"
DIR=$(CDPATH= cd -- "$DIR" && pwd)

in_ci() {
  case "${CI:-}" in
    "" | false | 0) return 1 ;;
    *) return 0 ;;
  esac
}

nerr=0
err() {
  # GitHub annotates ::error:: lines; harmless noise locally.
  if in_ci; then echo "::error::$*"; else echo "FAIL: $*" >&2; fi
  nerr=$((nerr + 1))
}
ok() { echo "ok:   $*"; }
# ok_if_clean BEFORE MSG — print MSG only if no error was raised since nerr was BEFORE.
ok_if_clean() { if [ "$nerr" -eq "$1" ]; then ok "$2"; fi; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# expect_in LISTING ASSET PATH... — each PATH must be a line of the LISTING file.
# Companion binaries (gpuviewer-tray*, gpuviewer-gui*) follow the local-warn/CI-fail rule.
expect_in() {
  listing="$1"
  asset="$2"
  shift 2
  for want in "$@"; do
    if grep -Fxq -- "$want" "$listing"; then
      continue
    fi
    case "$want" in
      *gpuviewer-tray* | *gpuviewer-gui*)
        if ! in_ci; then
          echo "WARNING: $asset lacks $want (fatal under CI=true)" >&2
          continue
        fi
        ;;
    esac
    err "$asset does not contain $want"
  done
}

# no_nvidia_dep ASSET TEXT — the deb/rpm must not depend on any NVIDIA package: the
# dlopen'd libnvidia-ml.so.1 is optional by design (CLAUDE.md, Packaging & release).
no_nvidia_dep() {
  if printf '%s\n' "$2" | grep -iq nvidia; then
    err "$1 declares an NVIDIA dependency — never add one: $(printf '%s' "$2" | tr '\n' ' ')"
  fi
}

# Linux and Windows ship for x86_64 and ARM64 (aarch64); macOS for Apple Silicon.
LINUX_TARGETS="x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu"
WIN_TARGETS="x86_64-pc-windows-msvc aarch64-pc-windows-msvc"
MAC=aarch64-apple-darwin

# deb_arch/rpm_arch TARGET — the arch tokens cargo-deb and cargo-generate-rpm (and the
# AppImage name, which uses the rpm spelling) give a Linux target.
deb_arch() { case "$1" in x86_64-*) echo amd64 ;; *) echo arm64 ;; esac; }
rpm_arch() { case "$1" in x86_64-*) echo x86_64 ;; *) echo aarch64 ;; esac; }

# --- 1. presence ---------------------------------------------------------------------------
expected=""
for t in $LINUX_TARGETS; do
  expected="$expected gpuviewer-$V-$t.tar.gz gpuviewer_${V}-1_$(deb_arch "$t").deb"
  expected="$expected gpuviewer-${V}-1.$(rpm_arch "$t").rpm gpuviewer-$V-$(rpm_arch "$t").AppImage SHA256SUMS-$t"
done
for t in $WIN_TARGETS; do
  expected="$expected gpuviewer-$V-$t.zip SHA256SUMS-$t"
done
expected="$expected gpuviewer-$V-$MAC.tar.gz SHA256SUMS-$MAC"
for want in $expected; do
  if [ -f "$DIR/$want" ]; then
    ok "present $want"
  elif [ "$only_present" = 1 ]; then
    echo "skip: $want (absent, --only-present)"
  else
    err "missing release asset: $want"
  fi
done

# --- 2. checksums --------------------------------------------------------------------------
for sums in "$DIR"/SHA256SUMS-*; do
  [ -f "$sums" ] || continue
  e0=$nerr
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$DIR" && sha256sum -c --quiet "$(basename "$sums")") || err "checksum mismatch in $(basename "$sums")"
  else
    (cd "$DIR" && shasum -a 256 -c --quiet "$(basename "$sums")") || err "checksum mismatch in $(basename "$sums")"
  fi
  ok_if_clean "$e0" "checksums $(basename "$sums")"
done

# --- 3. contents ---------------------------------------------------------------------------
for LINUX in $LINUX_TARGETS; do
  f="$DIR/gpuviewer-$V-$LINUX.tar.gz"
  if [ -f "$f" ]; then
    e0=$nerr
    tar -tzf "$f" > "$work/linux.lst"
    d="gpuviewer-$V-$LINUX"
    expect_in "$work/linux.lst" "$(basename "$f")" \
      "$d/gpuviewer" "$d/gpuviewer-tray" "$d/gpuviewer-gui" \
      "$d/README.md" "$d/LICENSE-MIT" "$d/LICENSE-APACHE" \
      "$d/THIRD-PARTY-NOTICES.txt" "$d/OFL.txt" \
      "$d/share/applications/gpuviewer.desktop" \
      "$d/share/applications/gpuviewer-tui.desktop" \
      "$d/share/applications/gpuviewer-tray.desktop" \
      "$d/share/icons/hicolor/scalable/apps/gpuviewer.svg" \
      "$d/share/icons/hicolor/256x256/apps/gpuviewer.png"
    ok_if_clean "$e0" "contents $(basename "$f")"
  fi
done

f="$DIR/gpuviewer-$V-$MAC.tar.gz"
if [ -f "$f" ]; then
  e0=$nerr
  tar -tzf "$f" > "$work/mac.lst"
  d="gpuviewer-$V-$MAC"
  expect_in "$work/mac.lst" "$(basename "$f")" \
    "$d/gpuviewer" "$d/gpuviewer-tray" "$d/gpuviewer-gui" \
    "$d/INSTALL-macos.txt" "$d/README.md" "$d/LICENSE-MIT" "$d/LICENSE-APACHE" \
    "$d/THIRD-PARTY-NOTICES.txt" "$d/OFL.txt"
  ok_if_clean "$e0" "contents $(basename "$f")"
fi

for WIN in $WIN_TARGETS; do
  f="$DIR/gpuviewer-$V-$WIN.zip"
  if [ -f "$f" ]; then
    e0=$nerr
    # Compress-Archive puts files at the zip root (no top-level directory) — install.ps1
    # relies on that. stdlib zipfile: no unzip dependency.
    python3 -I -c 'import sys, zipfile; print("\n".join(zipfile.ZipFile(sys.argv[1]).namelist()))' "$f" \
      | tr '\\' '/' > "$work/win.lst"
    expect_in "$work/win.lst" "$(basename "$f")" \
      gpuviewer.exe gpuviewer-tray.exe gpuviewer-gui.exe \
      README-windows.txt README.md LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt OFL.txt
    ok_if_clean "$e0" "contents $(basename "$f")"
  fi
done

for LINUX in $LINUX_TARGETS; do
  f="$DIR/gpuviewer_${V}-1_$(deb_arch "$LINUX").deb"
  if [ -f "$f" ]; then
    e0=$nerr
    if command -v dpkg-deb >/dev/null 2>&1; then
      dpkg-deb -c "$f" | awk '{print $NF}' | sed 's#^\./#/#' > "$work/deb.lst"
      expect_in "$work/deb.lst" "$(basename "$f")" \
        /usr/bin/gpuviewer /usr/bin/gpuviewer-tray /usr/bin/gpuviewer-gui \
        /usr/share/applications/gpuviewer.desktop \
        /usr/share/applications/gpuviewer-tui.desktop \
        /usr/share/applications/gpuviewer-tray.desktop \
        /usr/share/icons/hicolor/scalable/apps/gpuviewer.svg \
        /usr/share/doc/gpuviewer/THIRD-PARTY-NOTICES.txt /usr/share/doc/gpuviewer/OFL.txt
      no_nvidia_dep "$(basename "$f")" "$(dpkg-deb -f "$f" Depends Recommends Pre-Depends 2>/dev/null || true)"
      ok_if_clean "$e0" "contents $(basename "$f")"
    elif in_ci; then
      err "dpkg-deb not available to inspect $(basename "$f")"
    else
      echo "WARNING: dpkg-deb not installed — not inspecting $(basename "$f")" >&2
    fi
  fi

  f="$DIR/gpuviewer-${V}-1.$(rpm_arch "$LINUX").rpm"
  if [ -f "$f" ]; then
    e0=$nerr
    python3 -I "$REPO_ROOT/tools/rpm-ls.py" "$f" > "$work/rpm.lst" || err "could not read $(basename "$f")"
    expect_in "$work/rpm.lst" "$(basename "$f")" \
      /usr/bin/gpuviewer /usr/bin/gpuviewer-tray /usr/bin/gpuviewer-gui \
      /usr/share/applications/gpuviewer.desktop \
      /usr/share/applications/gpuviewer-tui.desktop \
      /usr/share/applications/gpuviewer-tray.desktop \
      /usr/share/icons/hicolor/scalable/apps/gpuviewer.svg \
      /usr/share/doc/gpuviewer/THIRD-PARTY-NOTICES.txt /usr/share/doc/gpuviewer/OFL.txt
    no_nvidia_dep "$(basename "$f")" "$(python3 -I "$REPO_ROOT/tools/rpm-ls.py" --requires "$f")"
    ok_if_clean "$e0" "contents $(basename "$f")"
  fi

  f="$DIR/gpuviewer-$V-$(rpm_arch "$LINUX").AppImage"
  if [ -f "$f" ]; then
    e0=$nerr
    case "$(uname -s)-$(uname -m)" in
      "Linux-$(rpm_arch "$LINUX")")
        # The type-2 runtime extracts without FUSE. Run from a scratch cwd: it writes
        # ./squashfs-root.
        chmod +x "$f"
        (cd "$work" && "$f" --appimage-extract >/dev/null) || err "could not extract $(basename "$f")"
        (cd "$work/squashfs-root" && find . \( -type f -o -type l \) | sed 's#^\./##') > "$work/appimage.lst"
        expect_in "$work/appimage.lst" "$(basename "$f")" \
          AppRun gpuviewer.desktop usr/bin/gpuviewer usr/bin/gpuviewer-tray usr/bin/gpuviewer-gui \
          usr/share/doc/gpuviewer/THIRD-PARTY-NOTICES.txt usr/share/doc/gpuviewer/OFL.txt
        if ! grep -q -- '--tray' "$work/squashfs-root/AppRun" 2>/dev/null; then
          err "$(basename "$f"): AppRun is not the routing launcher from tools/appimage/AppRun"
        fi
        ok_if_clean "$e0" "contents $(basename "$f")"
        ;;
      *) echo "WARNING: cannot extract an $(rpm_arch "$LINUX") AppImage on $(uname -s)-$(uname -m) — not inspecting it" >&2 ;;
    esac
  fi
done

if [ "$nerr" -ne 0 ]; then
  echo "release assets for $V: FAILED (see above)" >&2
  exit 1
fi
echo "release assets for $V: all checks passed"
