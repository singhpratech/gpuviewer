#!/bin/sh
# Build the Linux / macOS release tar.gz from already-built release binaries.
#
#   tools/package-archive.sh <target-triple> [bin-dir]
#
#   bin-dir           where the release binaries are (default: <repo>/target/release)
#   VERSION=<x.y.z>   override version (default: gpuviewer-tui manifest version)
#   OUT=<dir>         output directory (default: <repo>/dist)
#
# Output: $OUT/gpuviewer-<ver>-<target>.tar.gz holding one top-level directory:
#
#   gpuviewer        the CLI + terminal UI                      (always required)
#   gpuviewer-tray   the background recorder in the tray       (companion)
#   gpuviewer-gui    the iced window app                       (companion)
#   README.md LICENSE-MIT LICENSE-APACHE
#   THIRD-PARTY-NOTICES.txt  every dependency's license text      (from $BIN_DIR, see below)
#   OFL.txt                  the license of the fonts gpuviewer-gui embeds
#   share/applications/*.desktop, share/icons/hicolor/...      (Linux targets)
#   INSTALL-macos.txt                                           (macOS targets)
#
# The archive NAME never changes with its contents, so release.yml's verify-assets list,
# install.sh, the Homebrew tap and the AUR draft all keep resolving it.
#
# A missing companion binary is a loud WARNING on a dev box (the GUI crate may not be in
# your checkout yet) but FATAL when $CI is set (GitHub Actions sets CI=true): a release
# must never silently ship without the tray or the GUI.
#
# THIRD-PARTY-NOTICES.txt is read from beside the binaries ($BIN_DIR), where release.yml
# writes it per target (`python3 tools/third-party-notices.py <target> <bin-dir>/...`):
# the MIT/BSD/Apache/Zlib/OFL licenses of the crates compiled in require their notices
# to travel with the binaries. Missing = the same rule as a companion (fatal under CI).
#
# POSIX sh on purpose (runs the same on the ubuntu/macos runners and a dev box).
set -eu

REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
TARGET="${1:?usage: tools/package-archive.sh <target-triple> [bin-dir]}"
BIN_DIR="${2:-$REPO_ROOT/target/release}"
OUT="${OUT:-$REPO_ROOT/dist}"
VERSION="${VERSION:-$(cargo pkgid -p gpuviewer-tui --manifest-path "$REPO_ROOT/Cargo.toml" | sed 's/.*[@#]//')}"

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
    echo "error: $BIN_DIR/$1 is missing — a release must ship all three binaries" >&2
    echo "       (build with: cargo build --release --locked -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui)" >&2
    exit 1
  fi
  echo "" >&2
  echo "WARNING: $BIN_DIR/$1 not found — SKIPPING it. This archive is INCOMPLETE." >&2
  echo "WARNING: (fatal under CI=true; fine for a local smoke test)" >&2
  echo "" >&2
  return 1
}

[ -x "$BIN_DIR/gpuviewer" ] || {
  echo "error: release binary not found/executable: $BIN_DIR/gpuviewer" >&2
  echo "build it first: cargo build --release --locked -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui" >&2
  exit 1
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
name="gpuviewer-${VERSION}-${TARGET}"
dir="$work/$name"
mkdir -p "$dir"

install -m 0755 "$BIN_DIR/gpuviewer" "$dir/gpuviewer"
for b in gpuviewer-tray gpuviewer-gui; do
  if companion "$b"; then
    install -m 0755 "$BIN_DIR/$b" "$dir/$b"
  fi
done
for f in README.md LICENSE-MIT LICENSE-APACHE; do
  install -m 0644 "$REPO_ROOT/$f" "$dir/$f"
done
install -m 0644 "$REPO_ROOT/crates/gui/fonts/OFL.txt" "$dir/OFL.txt"
if [ -f "$BIN_DIR/THIRD-PARTY-NOTICES.txt" ]; then
  install -m 0644 "$BIN_DIR/THIRD-PARTY-NOTICES.txt" "$dir/THIRD-PARTY-NOTICES.txt"
elif in_ci; then
  echo "error: $BIN_DIR/THIRD-PARTY-NOTICES.txt is missing — a release must carry its dependencies' licenses" >&2
  echo "       (write it with: python3 tools/third-party-notices.py $TARGET $BIN_DIR/THIRD-PARTY-NOTICES.txt)" >&2
  exit 1
else
  echo "WARNING: $BIN_DIR/THIRD-PARTY-NOTICES.txt not found — this archive lacks the third-party notices (fatal under CI=true)" >&2
fi

case "$TARGET" in
  *-linux-*)
    # Launcher entries + icons in the same hicolor layout the deb/rpm install, so a user
    # (or the AUR PKGBUILD) can copy share/ into ~/.local/share or /usr/share as-is.
    mkdir -p "$dir/share/applications" "$dir/share/icons/hicolor/scalable/apps"
    for d in gpuviewer gpuviewer-tui gpuviewer-tray; do
      install -m 0644 "$REPO_ROOT/docs/packaging/$d.desktop" "$dir/share/applications/$d.desktop"
    done
    install -m 0644 "$REPO_ROOT/docs/assets/icon/gpuviewer.svg" \
      "$dir/share/icons/hicolor/scalable/apps/gpuviewer.svg"
    for n in 16 32 48 64 128 256 512; do
      mkdir -p "$dir/share/icons/hicolor/${n}x${n}/apps"
      install -m 0644 "$REPO_ROOT/docs/assets/icon/png/${n}x${n}/gpuviewer.png" \
        "$dir/share/icons/hicolor/${n}x${n}/apps/gpuviewer.png"
    done
    ;;
  *-apple-darwin)
    install -m 0644 "$REPO_ROOT/docs/packaging/INSTALL-macos.txt" "$dir/INSTALL-macos.txt"
    ;;
  *)
    echo "error: tools/package-archive.sh builds Linux/macOS tarballs; $TARGET is neither (Windows ships a zip from release.yml)" >&2
    exit 1
    ;;
esac

mkdir -p "$OUT"
# COPYFILE_DISABLE: macOS bsdtar would otherwise add AppleDouble ._* entries for any
# extended attribute on the inputs (ignored by GNU tar).
COPYFILE_DISABLE=1 tar -C "$work" -czf "$OUT/$name.tar.gz" "$name"
echo "built: $OUT/$name.tar.gz"
tar -tzf "$OUT/$name.tar.gz" | grep -v '/$' | sed 's/^/  /'
