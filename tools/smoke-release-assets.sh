#!/bin/sh
# Run what a release ships, BEFORE it is checksummed and uploaded (Linux / macOS).
#
#   tools/smoke-release-assets.sh <dist-dir> <version> <target-triple>
#
# verify-release-assets.sh proves the assets CONTAIN the right files; this proves the
# files RUN. From the tar.gz exactly as a user unpacks it: all three binaries answer
# --version with this version, and `gpuviewer --json --once --mock --no-persist` emits a
# v1 frame. Then the one-line installer is run against these very assets, served from
# a local HTTP mirror (GPUVIEWER_BASE_URL), into a scratch prefix: the checksum must
# verify, all three binaries must land and run, and (Linux) the launcher entries must
# point at the installed paths. Linux also runs the binaries inside the .deb and the .rpm
# (payload unpacked by tools/rpm-ls.py + zstd/xz/gzip + cpio — no `rpm` on the runner)
# and the AppImage (extract-and-run: no FUSE on runners). The desktop routes (a mapped
# GUI window, the tray, the AppImage's GUI and --tray routes) are tools/smoke-launch.sh
# and tools/smoke-launch-appimage.sh, run by release.yml right after this.
#
# The installer needs a SHA256SUMS file; the release's own is written AFTER this step
# (nothing is checksummed until it ran), so the mirror gets its own copy.
set -eu

DIST="${1:?usage: tools/smoke-release-assets.sh <dist-dir> <version> <target-triple>}"
V="${2:?version}"
TARGET="${3:?target}"
REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
DIST=$(CDPATH= cd -- "$DIST" && pwd)

fail() { echo "FAIL: $*" >&2; exit 1; }
work=$(mktemp -d)
server=
cleanup() {
  [ -n "$server" ] && kill "$server" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

if command -v sha256sum >/dev/null 2>&1; then sha() { sha256sum "$@"; }; else sha() { shasum -a 256 "$@"; }; fi

# runs DIR — every shipped binary in DIR answers --version with $V; the CLI emits a frame.
runs() {
  for b in gpuviewer gpuviewer-tray gpuviewer-gui; do
    out=$("$1/$b" --version) || fail "$1/$b --version exited $?"
    [ "$out" = "$b $V" ] || fail "$1/$b --version said '$out', expected '$b $V'"
  done
  "$1/gpuviewer" --json --once --mock --no-persist > "$work/frame.ndjson" \
    || fail "$1/gpuviewer --json --once --mock --no-persist exited $?"
  grep -q '^{"v":1,"type":"frame"' "$work/frame.ndjson" || fail "no v1 frame from $1/gpuviewer"
  echo "ok: $1 — three binaries at $V, a v1 frame from the CLI"
}

# --- 1. the archive as unpacked --------------------------------------------------------
archive="gpuviewer-$V-$TARGET.tar.gz"
[ -f "$DIST/$archive" ] || fail "missing $DIST/$archive"
mkdir -p "$work/unpacked"
tar -xzf "$DIST/$archive" -C "$work/unpacked"
runs "$work/unpacked/gpuviewer-$V-$TARGET"

# --- 2. install.sh against a local mirror of these assets -----------------------------
mirror="$work/mirror"
mkdir -p "$mirror"
cp "$DIST/$archive" "$mirror/"
(cd "$mirror" && sha "$archive" > "SHA256SUMS-$TARGET")
port=$(python3 -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
python3 -I -m http.server --bind 127.0.0.1 --directory "$mirror" "$port" >"$work/http.log" 2>&1 &
server=$!
for _ in $(seq 50); do
  python3 -I -c "import urllib.request,sys; urllib.request.urlopen(sys.argv[1])" \
    "http://127.0.0.1:$port/SHA256SUMS-$TARGET" 2>/dev/null && break
  sleep 0.1
done
GPUVIEWER_BASE_URL="http://127.0.0.1:$port" GPUVIEWER_VERSION="v$V" \
  GPUVIEWER_BIN_DIR="$work/prefix/bin" XDG_DATA_HOME="$work/prefix/share" \
  sh "$REPO_ROOT/install.sh" > "$work/install.log" 2>&1 \
  || { cat "$work/install.log" >&2; fail "install.sh against the local mirror"; }
grep -q "verifying checksum" "$work/install.log" || fail "install.sh did not verify the checksum"
runs "$work/prefix/bin"
case "$TARGET" in
  *-linux-*)
    for d in gpuviewer gpuviewer-tui gpuviewer-tray; do
      f="$work/prefix/share/applications/$d.desktop"
      [ -f "$f" ] || fail "install.sh did not install $d.desktop"
      grep -q "^Exec=$work/prefix/bin/" "$f" || fail "$d.desktop Exec= does not name the installed binary"
    done
    echo "ok: install.sh installed three launchers pointing at $work/prefix/bin"
    ;;
esac

# --- 3. Linux: the .deb's and the AppImage's binaries --------------------------------
case "$TARGET" in
  x86_64-*-linux-* | aarch64-*-linux-*)
    case "$TARGET" in
      x86_64-*) debarch=amd64 rpmarch=x86_64 ;;
      *) debarch=arm64 rpmarch=aarch64 ;;
    esac
    deb="$DIST/gpuviewer_${V}-1_${debarch}.deb"
    if [ -f "$deb" ]; then
      dpkg-deb -x "$deb" "$work/deb"
      runs "$work/deb/usr/bin"
    fi
    rpm="$DIST/gpuviewer-${V}-1.${rpmarch}.rpm"
    if [ -f "$rpm" ]; then
      case "$(python3 -I "$REPO_ROOT/tools/rpm-ls.py" --compressor "$rpm")" in
        zstd) unz() { zstd -dc; } ;;
        xz | lzma) unz() { xz -dc; } ;;
        gzip) unz() { gzip -dc; } ;;
        *) fail "$rpm: unknown payload compressor" ;;
      esac
      mkdir -p "$work/rpm"
      python3 -I "$REPO_ROOT/tools/rpm-ls.py" --payload "$rpm" | unz | (cd "$work/rpm" && cpio -idm --quiet) \
        || fail "could not unpack $rpm"
      runs "$work/rpm/usr/bin"
    elif [ "${CI:-}" = true ]; then
      fail "missing $rpm"
    fi
    for img in "$DIST"/gpuviewer-"$V"-"$rpmarch".AppImage; do
      [ -f "$img" ] || continue
      chmod +x "$img"
      out=$(cd "$work" && APPIMAGE_EXTRACT_AND_RUN=1 "$img" --version) || fail "AppImage --version exited $?"
      [ "$out" = "gpuviewer $V" ] || fail "AppImage --version said '$out'"
      echo "ok: the AppImage routes --version to gpuviewer $V"
    done
    ;;
esac
echo "smoke-release-assets: OK"
