#!/bin/sh
# Build the gpuviewer AppImage from an already-built release binary.
#
# WHY AppImage: the .deb/.rpm cover only the Debian and RHEL families. An AppImage is a
# single self-contained file that runs on any glibc->=floor distribution (Arch, openSUSE,
# Gentoo, NixOS, ...) with no package manager and no root — the distro-agnostic channel.
# It does NOT bundle glibc, so the same Ubuntu-22.04 glibc 2.35 floor as the tarball
# applies (docs/design/cross-platform.md §7). It deliberately does NOT bundle
# libnvidia-ml.so.1: that lib is dlopen'd at runtime (invisible to ldd), is host/driver
# specific, and must come from the user's system — bundling a vendor driver lib is exactly
# the soname-churn trap the project avoids. Likewise the GUI's display and graphics stack
# (X11/Wayland client libs, libxkbcommon, the Vulkan/GL driver) comes from the host
# desktop: those are driver-matched, and a bundled copy would be the wrong one.
#
# WHAT IS INSIDE: all three binaries — gpuviewer (CLI/TUI), gpuviewer-tray and
# gpuviewer-gui — routed by tools/appimage/AppRun: no arguments opens the GUI (or the TUI
# when there is no display), `--tui`/`--tray`/`--gui` pick one, any other arguments go to
# the CLI. The companions are read from the same directory as the gpuviewer binary. A
# missing companion is a loud WARNING locally but FATAL when $CI is set (GitHub Actions
# sets CI=true): a release AppImage must never silently omit the tray or the GUI.
#
# Usage:  tools/make-appimage.sh [path-to-gpuviewer-binary]
#   VERSION=<x.y.z>   override version (default: gpuviewer-tui manifest version)
#   ARCH=<x86_64|aarch64>  target arch token used in the output name and embedded runtime
#   OUT=<dir>         output directory (default: <repo>/dist)
#   APPIMAGETOOL=<f>  use this appimagetool AppImage instead of downloading (CI passes a
#                     pre-fetched, SHA-verified copy; the download path below SHA-verifies too)
#
# POSIX sh on purpose (runs the same on a minimal runner and a dev box).
set -eu

# Pinned appimagetool — a VERSIONED tag, never the rolling "continuous" build, so this
# SHA stays valid across releases (SHA-pin culture, same as the action pins in CI).
APPIMAGETOOL_VERSION=1.9.1
APPIMAGETOOL_SHA256_X86_64=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
APPIMAGETOOL_SHA256_AARCH64=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158

REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BIN="${1:-$REPO_ROOT/target/release/gpuviewer}"
ARCH="${ARCH:-$(uname -m)}"
case "$ARCH" in
  x86_64) APPIMAGETOOL_SHA256=$APPIMAGETOOL_SHA256_X86_64 ;;
  aarch64 | arm64) ARCH=aarch64; APPIMAGETOOL_SHA256=$APPIMAGETOOL_SHA256_AARCH64 ;;
  *) echo "error: no pinned appimagetool for ARCH=$ARCH (x86_64 or aarch64)" >&2; exit 1 ;;
esac
OUT="${OUT:-$REPO_ROOT/dist}"
VERSION="${VERSION:-$(cargo pkgid -p gpuviewer-tui --manifest-path "$REPO_ROOT/Cargo.toml" | sed 's/.*[@#]//')}"

ICON_PNG="$REPO_ROOT/docs/assets/icon/png/256x256/gpuviewer.png"
ICON_SVG="$REPO_ROOT/docs/assets/icon/gpuviewer.svg"

BIN_DIR=$(dirname -- "$BIN")
BUILD_HINT="cargo build --release --locked -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui"

[ -x "$BIN" ] || { echo "error: release binary not found/executable: $BIN" >&2; echo "build it first: $BUILD_HINT" >&2; exit 1; }

in_ci() {
  case "${CI:-}" in
    "" | false | 0) return 1 ;;
    *) return 0 ;;
  esac
}

# companion NAME — 0 if $BIN_DIR/NAME is packageable, 1 if it is (locally) skipped.
companion() {
  if [ -x "$BIN_DIR/$1" ]; then
    return 0
  fi
  if in_ci; then
    echo "error: $BIN_DIR/$1 is missing — a release AppImage must ship all three binaries" >&2
    echo "       (build with: $BUILD_HINT)" >&2
    exit 1
  fi
  echo "" >&2
  echo "WARNING: $BIN_DIR/$1 not found — SKIPPING it. This AppImage is INCOMPLETE." >&2
  echo "WARNING: (fatal under CI=true; fine for a local smoke test)" >&2
  echo "" >&2
  return 1
}

[ -f "$ICON_PNG" ] || { echo "error: icon missing: $ICON_PNG" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
appdir="$work/gpuviewer.AppDir"

# --- Assemble the AppDir -----------------------------------------------------------------
mkdir -p \
  "$appdir/usr/bin" \
  "$appdir/usr/share/applications" \
  "$appdir/usr/share/icons/hicolor/256x256/apps" \
  "$appdir/usr/share/icons/hicolor/scalable/apps"

install -m 0755 "$BIN" "$appdir/usr/bin/gpuviewer"
has_gui=0
for b in gpuviewer-tray gpuviewer-gui; do
  if companion "$b"; then
    install -m 0755 "$BIN_DIR/$b" "$appdir/usr/bin/$b"
    if [ "$b" = gpuviewer-gui ]; then has_gui=1; fi
  fi
done

# AppRun: the entry point and router (no args -> GUI, --tui/--tray/--gui, other args ->
# CLI). A committed file, not a heredoc, so crates/tui/tests/packaging.rs can run it.
install -m 0755 "$REPO_ROOT/tools/appimage/AppRun" "$appdir/AppRun"

# The licenses that must travel with the binaries: the fonts gpuviewer-gui embeds, and
# every compiled-in crate's notice (written beside the binaries by release.yml; missing
# is fatal under CI, like a companion binary).
mkdir -p "$appdir/usr/share/doc/gpuviewer"
for f in README.md LICENSE-MIT LICENSE-APACHE; do
  install -m 0644 "$REPO_ROOT/$f" "$appdir/usr/share/doc/gpuviewer/$f"
done
install -m 0644 "$REPO_ROOT/crates/gui/fonts/OFL.txt" "$appdir/usr/share/doc/gpuviewer/OFL.txt"
if [ -f "$BIN_DIR/THIRD-PARTY-NOTICES.txt" ]; then
  install -m 0644 "$BIN_DIR/THIRD-PARTY-NOTICES.txt" "$appdir/usr/share/doc/gpuviewer/THIRD-PARTY-NOTICES.txt"
elif in_ci; then
  echo "error: $BIN_DIR/THIRD-PARTY-NOTICES.txt is missing — a release must carry its dependencies' licenses" >&2
  exit 1
else
  echo "WARNING: $BIN_DIR/THIRD-PARTY-NOTICES.txt not found — this AppImage lacks the third-party notices" >&2
fi

# Desktop entry: a CLEAN copy (no leading comments) so appimagetool's desktop-file
# validation is happy. It launches the AppImage with no arguments, which AppRun turns into
# the GUI — so Terminal=false. Only a local GUI-less build falls back to a terminal entry.
# Icon= is the basename of the icon file at the AppDir root (AppImage convention).
if [ "$has_gui" = 1 ]; then
  desktop_body='[Desktop Entry]
Type=Application
Name=gpuviewer
GenericName=GPU Monitor
Comment=GPU task manager that remembers: history, narrated events, per-process telemetry
Exec=gpuviewer
Icon=gpuviewer
Terminal=false
Categories=System;Monitor;
StartupWMClass=gpuviewer-gui'
else
  desktop_body='[Desktop Entry]
Type=Application
Name=gpuviewer
Comment=GPU task manager that remembers, in the terminal: history, narrated events, per-process telemetry
Exec=gpuviewer
Icon=gpuviewer
Terminal=true
Categories=System;Monitor;'
fi
printf '%s\n' "$desktop_body" > "$appdir/gpuviewer.desktop"
printf '%s\n' "$desktop_body" > "$appdir/usr/share/applications/gpuviewer.desktop"

# Icon at AppDir root (the file appimagetool turns into .DirIcon) + hicolor copies.
cp "$ICON_PNG" "$appdir/gpuviewer.png"
cp "$ICON_PNG" "$appdir/usr/share/icons/hicolor/256x256/apps/gpuviewer.png"
[ -f "$ICON_SVG" ] && cp "$ICON_SVG" "$appdir/usr/share/icons/hicolor/scalable/apps/gpuviewer.svg"

# --- Obtain appimagetool (SHA-verified) --------------------------------------------------
if [ -n "${APPIMAGETOOL:-}" ]; then
  tool="$APPIMAGETOOL"
else
  tool="$work/appimagetool.AppImage"
  url="https://github.com/AppImage/appimagetool/releases/download/${APPIMAGETOOL_VERSION}/appimagetool-${ARCH}.AppImage"
  echo "downloading appimagetool ${APPIMAGETOOL_VERSION} ($ARCH)..."
  curl -fsSL "$url" -o "$tool"
  got=$(sha256sum "$tool" | awk '{print $1}')
  if [ "$got" != "$APPIMAGETOOL_SHA256" ]; then
    echo "error: appimagetool SHA256 mismatch" >&2
    echo "  expected $APPIMAGETOOL_SHA256" >&2
    echo "  got      $got" >&2
    exit 1
  fi
  chmod +x "$tool"
fi

# --- Build the AppImage ------------------------------------------------------------------
mkdir -p "$OUT"
output="$OUT/gpuviewer-${VERSION}-${ARCH}.AppImage"
# --appimage-extract-and-run: appimagetool is itself an AppImage; this avoids needing FUSE
# on the build host (GitHub runners have no FUSE). ARCH must be exported for the embedded
# runtime selection. --no-appstream: we ship no AppStream metainfo (yet), and the
# appstreamcli validator is not guaranteed present on the runner.
echo "packaging $output ..."
ARCH="$ARCH" "$tool" --appimage-extract-and-run --no-appstream "$appdir" "$output"
chmod +x "$output"

echo "built: $output ($(stat -c%s "$output" 2>/dev/null || stat -f%z "$output") bytes)"
